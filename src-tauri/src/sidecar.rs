use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, TryLockError};
use std::thread;
use std::time::Duration;

use uuid::Uuid;
use wechat_tool_core::{
    AccountStatus, BridgeError, BridgeSendOutcome, ContactRecord, EnvironmentInfo, SendRequest,
    SidecarCommand, SidecarPayload, SidecarRequest, SidecarResponse, SidecarSendOutcome,
    WeChatBridge,
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const ACCOUNT_TIMEOUT: Duration = Duration::from_secs(15);
const CONTACTS_TIMEOUT: Duration = Duration::from_secs(180);
const SEND_TIMEOUT: Duration = Duration::from_secs(45);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Kill handle decoupled from the stdio request mutex so `shutdown()` can terminate an in-flight
/// child process tree immediately without blocking on a 45s/180s request timeout.
struct ProcessKiller {
    pid: u32,
    #[cfg(windows)]
    job_handle: Option<usize>,
}

impl ProcessKiller {
    fn attach(child: &Child) -> Self {
        let pid = child.id();
        #[cfg(windows)]
        let job_handle = attach_windows_kill_on_close_job(child);
        Self {
            pid,
            #[cfg(windows)]
            job_handle,
        }
    }

    fn terminate_tree(&mut self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            if let Some(raw) = self.job_handle.take() {
                unsafe {
                    let h = raw as HANDLE;
                    let _ = TerminateJobObject(h, 1);
                    let _ = CloseHandle(h);
                }
                return;
            }
            let _ = Command::new("taskkill")
                .args(["/PID", &self.pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(unix)]
        {
            let _ = Command::new("kill")
                .args(["-9", &self.pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl Drop for ProcessKiller {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
            if let Some(raw) = self.job_handle.take() {
                unsafe {
                    // With JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, closing the job handle
                    // also guarantees the entire child tree exits.
                    let _ = CloseHandle(raw as HANDLE);
                }
            }
        }
    }
}

#[cfg(windows)]
fn attach_windows_kill_on_close_job(child: &Child) -> Option<usize> {
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok_set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok_set == 0 {
            let _ = CloseHandle(job);
            return None;
        }
        let proc_handle = child.as_raw_handle() as HANDLE;
        let ok_assign = AssignProcessToJobObject(job, proc_handle);
        if ok_assign == 0 {
            let _ = CloseHandle(job);
            return None;
        }
        Some(job as usize)
    }
}

struct RunningSidecar {
    child: Child,
    stdin: ChildStdin,
    stdout_rx: Receiver<Result<String, String>>,
}

impl RunningSidecar {
    fn terminate(&mut self, killer: &Mutex<Option<ProcessKiller>>) {
        if let Ok(mut guard) = killer.lock() {
            if let Some(mut handle) = guard.take() {
                handle.terminate_tree();
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct PythonSidecarBridge {
    io_lock: Mutex<Option<RunningSidecar>>,
    killer: Mutex<Option<ProcessKiller>>,
    shutting_down: AtomicBool,
    resource_dir: Option<PathBuf>,
}

impl PythonSidecarBridge {
    pub fn new(resource_dir: Option<PathBuf>) -> Self {
        Self {
            io_lock: Mutex::new(None),
            killer: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
            resource_dir,
        }
    }

    fn resolve_launch_command(&self) -> Result<(PathBuf, Vec<String>), BridgeError> {
        let sidecar_names: &[&str] = if cfg!(windows) {
            &["wechat-bridge.exe", "wechat-bridge-x86_64-pc-windows-msvc.exe"]
        } else {
            &["wechat-bridge"]
        };

        // 1. Prefer bundled externalBin executable next to the Tauri binary.
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(dir) = exe_path.parent() {
                for name in sidecar_names {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        return Ok((candidate, Vec::new()));
                    }
                }
            }
        }

        // 2. Fallback to Python running `sidecar/wechat_bridge.py` in dev/local setups.
        let script_path = self.find_bridge_script().ok_or_else(|| {
            BridgeError::Failed(
                "未找到 wechat-bridge 可执行文件或 sidecar/wechat_bridge.py".to_string(),
            )
        })?;

        let python_bin = self.resolve_python_bin(&script_path);
        Ok((
            python_bin,
            vec![script_path.to_string_lossy().to_string()],
        ))
    }

    fn resolve_python_bin(&self, script_path: &Path) -> PathBuf {
        if let Ok(explicit) = std::env::var("WECHAT_TOOL_PYTHON") {
            if !explicit.trim().is_empty() {
                return PathBuf::from(explicit);
            }
        }
        // Prefer local project `.venv` over system `python` (avoids Windows Store stub).
        if let Some(repo_root) = script_path.parent().and_then(|p| p.parent()) {
            let venv_py = if cfg!(windows) {
                repo_root.join(".venv").join("Scripts").join("python.exe")
            } else {
                repo_root.join(".venv").join("bin").join("python")
            };
            if venv_py.is_file() {
                return venv_py;
            }
        }
        if cfg!(windows) {
            PathBuf::from("python")
        } else {
            PathBuf::from("python3")
        }
    }

    fn find_bridge_script(&self) -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Some(res) = &self.resource_dir {
            candidates.push(res.join("sidecar").join("wechat_bridge.py"));
            candidates.push(res.join("wechat_bridge.py"));
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("sidecar").join("wechat_bridge.py"));
            if let Some(parent) = cwd.parent() {
                candidates.push(parent.join("sidecar").join("wechat_bridge.py"));
            }
        }
        if let Ok(exe_path) = std::env::current_exe() {
            let mut cur: Option<&Path> = exe_path.parent();
            for _ in 0..5 {
                if let Some(dir) = cur {
                    candidates.push(dir.join("sidecar").join("wechat_bridge.py"));
                    cur = dir.parent();
                } else {
                    break;
                }
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    fn spawn_sidecar(&self) -> Result<RunningSidecar, BridgeError> {
        let (program, args) = self.resolve_launch_command()?;
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|err| {
            BridgeError::Failed(format!(
                "启动本地 Python 子进程失败 ({}): {}",
                program.display(),
                err
            ))
        })?;

        let process_killer = ProcessKiller::attach(&child);
        if let Ok(mut kguard) = self.killer.lock() {
            *kguard = Some(process_killer);
        }

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| BridgeError::Failed("无法获取子进程 stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| BridgeError::Failed("无法获取子进程 stdout".to_string()))?;
        let stderr = child.stderr.take();

        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(content) => {
                        if tx.send(Ok(content)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err.to_string()));
                        break;
                    }
                }
            }
        });

        if let Some(err_stream) = stderr {
            thread::spawn(move || {
                let reader = BufReader::new(err_stream);
                for line in reader.lines().map_while(Result::ok) {
                    tracing::warn!(target: "wechat_sidecar", "{line}");
                }
            });
        }

        Ok(RunningSidecar {
            child,
            stdin,
            stdout_rx: rx,
        })
    }

    fn call(
        &self,
        command: SidecarCommand,
        timeout: Duration,
    ) -> Result<SidecarPayload, CallFailure> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(CallFailure::Transport("应用正在退出，已拒绝启动子进程".to_string()));
        }

        let mut guard = self
            .io_lock
            .lock()
            .map_err(|_| CallFailure::Transport("子进程锁状态异常".to_string()))?;

        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(CallFailure::Transport("应用正在退出，已中止子进程调用".to_string()));
        }

        if guard.is_none() {
            let spawned = self
                .spawn_sidecar()
                .map_err(|e| CallFailure::Transport(e.to_string()))?;
            *guard = Some(spawned);
        }

        let proc = guard.as_mut().expect("checked Some above");
        let request_id = Uuid::new_v4().to_string();
        let req = SidecarRequest {
            request_id: request_id.clone(),
            command,
        };
        let mut encoded = serde_json::to_vec(&req)
            .map_err(|e| CallFailure::Transport(format!("请求序列化失败: {}", e)))?;
        encoded.push(b'\n');

        if let Err(err) = proc.stdin.write_all(&encoded).and_then(|_| proc.stdin.flush()) {
            let mut dead = guard.take().expect("present");
            dead.terminate(&self.killer);
            return Err(CallFailure::Transport(format!("写入子进程失败: {}", err)));
        }

        let line = match proc.stdout_rx.recv_timeout(timeout) {
            Ok(Ok(l)) => l,
            Ok(Err(err)) => {
                let mut dead = guard.take().expect("present");
                dead.terminate(&self.killer);
                return Err(CallFailure::Transport(format!("读取子进程输出失败: {}", err)));
            }
            Err(RecvTimeoutError::Timeout) => {
                let mut dead = guard.take().expect("present");
                dead.terminate(&self.killer);
                return Err(CallFailure::Timeout(format!(
                    "子进程超过 {} 秒未响应，已强制结束进程树",
                    timeout.as_secs()
                )));
            }
            Err(RecvTimeoutError::Disconnected) => {
                let mut dead = guard.take().expect("present");
                dead.terminate(&self.killer);
                return Err(CallFailure::Transport("子进程已退出".to_string()));
            }
        };

        let resp: SidecarResponse = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(err) => {
                let mut dead = guard.take().expect("present");
                dead.terminate(&self.killer);
                return Err(CallFailure::Transport(format!("子进程返回非法 JSON: {}", err)));
            }
        };

        if resp.request_id != request_id {
            let mut dead = guard.take().expect("present");
            dead.terminate(&self.killer);
            return Err(CallFailure::Transport("子进程响应 ID 不匹配".to_string()));
        }

        Ok(resp.payload)
    }

    fn shutdown_inner(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);

        match self.io_lock.try_lock() {
            Ok(mut guard) => {
                let Some(RunningSidecar {
                    mut child,
                    mut stdin,
                    stdout_rx,
                }) = guard.take()
                else {
                    if let Ok(mut kg) = self.killer.lock() {
                        if let Some(mut handle) = kg.take() {
                            handle.terminate_tree();
                        }
                    }
                    return;
                };

                let req = SidecarRequest {
                    request_id: Uuid::new_v4().to_string(),
                    command: SidecarCommand::Shutdown,
                };
                if let Ok(mut encoded) = serde_json::to_vec(&req) {
                    encoded.push(b'\n');
                    let _ = stdin.write_all(&encoded).and_then(|_| stdin.flush());
                    let _ = stdout_rx.recv_timeout(SHUTDOWN_TIMEOUT);
                }
                drop(stdin);
                let mut exited = false;
                for _ in 0..10 {
                    if let Ok(Some(_)) = child.try_wait() {
                        exited = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                if exited {
                    if let Ok(mut kg) = self.killer.lock() {
                        let _ = kg.take();
                    }
                } else {
                    if let Ok(mut kg) = self.killer.lock() {
                        if let Some(mut handle) = kg.take() {
                            handle.terminate_tree();
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            Err(TryLockError::WouldBlock) => {
                // A request is currently in-flight (`recv_timeout`). Terminate the process tree
                // immediately without blocking the Exit handler for 45s-180s.
                if let Ok(mut kg) = self.killer.lock() {
                    if let Some(mut handle) = kg.take() {
                        handle.terminate_tree();
                    }
                }
            }
            Err(TryLockError::Poisoned(_)) => {
                if let Ok(mut kg) = self.killer.lock() {
                    if let Some(mut handle) = kg.take() {
                        handle.terminate_tree();
                    }
                }
            }
        }
    }
}

enum CallFailure {
    Transport(String),
    Timeout(String),
}

impl Drop for PythonSidecarBridge {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

impl WeChatBridge for PythonSidecarBridge {
    fn probe(&self) -> Result<(EnvironmentInfo, AccountStatus), BridgeError> {
        match self.call(SidecarCommand::Probe, PROBE_TIMEOUT) {
            Ok(SidecarPayload::Probe {
                environment,
                account_status,
            }) => Ok((environment, account_status)),
            Ok(SidecarPayload::Error { message, .. }) => Err(BridgeError::Failed(message)),
            Ok(_) => Err(BridgeError::Failed("probe 返回类型异常".to_string())),
            Err(CallFailure::Timeout(msg) | CallFailure::Transport(msg)) => {
                Err(BridgeError::Failed(msg))
            }
        }
    }

    fn check_account(&self) -> Result<AccountStatus, BridgeError> {
        match self.call(SidecarCommand::GetAccount, ACCOUNT_TIMEOUT) {
            Ok(SidecarPayload::Account { account_status }) => Ok(account_status),
            Ok(SidecarPayload::Error { message, .. }) => Err(BridgeError::Failed(message)),
            Ok(_) => Err(BridgeError::Failed("get_account 返回类型异常".to_string())),
            Err(CallFailure::Timeout(msg) | CallFailure::Transport(msg)) => {
                Err(BridgeError::Failed(msg))
            }
        }
    }

    fn fetch_contacts(
        &self,
    ) -> Result<(AccountStatus, Vec<ContactRecord>, Vec<String>), BridgeError> {
        match self.call(SidecarCommand::GetContacts, CONTACTS_TIMEOUT) {
            Ok(SidecarPayload::Contacts {
                account_status,
                contacts,
                warnings,
            }) => Ok((account_status, contacts, warnings)),
            Ok(SidecarPayload::Error { message, .. }) => Err(BridgeError::Failed(message)),
            Ok(_) => Err(BridgeError::Failed("get_contacts 返回类型异常".to_string())),
            Err(CallFailure::Timeout(msg) | CallFailure::Transport(msg)) => {
                Err(BridgeError::Failed(msg))
            }
        }
    }

    fn send_message(&self, request: SendRequest) -> BridgeSendOutcome {
        let cmd = SidecarCommand::SendMessage {
            expected_account: request.expected_account,
            expected_account_id: request.expected_account_id,
            kind: request.kind,
            target_id: request.target_id,
            target_name: request.target_name,
            message: request.message,
            dry_run: false,
        };
        match self.call(cmd, SEND_TIMEOUT) {
            Ok(SidecarPayload::SendResult { outcome, reason }) => match outcome {
                SidecarSendOutcome::Submitted => BridgeSendOutcome::Submitted,
                SidecarSendOutcome::Skipped => BridgeSendOutcome::Skipped {
                    reason: reason.unwrap_or_else(|| "已跳过".to_string()),
                },
                SidecarSendOutcome::Paused => BridgeSendOutcome::Paused {
                    reason: reason.unwrap_or_else(|| "桥接层已暂停".to_string()),
                },
                SidecarSendOutcome::Unknown => BridgeSendOutcome::Unknown {
                    reason: reason.unwrap_or_else(|| "发送结果未知，请前往微信核对".to_string()),
                },
            },
            Ok(SidecarPayload::Error { message, .. }) => BridgeSendOutcome::Unknown {
                reason: format!("子进程返回错误，结果待核对：{}", message),
            },
            Ok(_) => BridgeSendOutcome::Unknown {
                reason: "send_message 返回类型异常，结果待核对".to_string(),
            },
            Err(CallFailure::Timeout(msg)) => BridgeSendOutcome::Unknown {
                reason: format!("{}；请前往微信确认该条是否已发出，不会自动重发", msg),
            },
            Err(CallFailure::Transport(msg)) => BridgeSendOutcome::Unknown {
                reason: format!("子进程通信中断（{}），结果待核对，不会自动重发", msg),
            },
        }
    }

    fn shutdown(&self) {
        self.shutdown_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_python_sidecar_probe_and_clean_shutdown() {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let bridge = PythonSidecarBridge::new(Some(repo_root));
        let (env, acct) = bridge.probe().expect("sidecar probe should succeed");
        assert_eq!(env.mode, "sidecar-pyweixin");
        assert!(!acct.logged_in); // non-Windows test host
        bridge.shutdown();
        // After shutdown, further calls must fail fast without respawning.
        assert!(bridge.probe().is_err());
    }
}
