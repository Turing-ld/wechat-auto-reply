# Python Sidecar (`wechat_bridge.py`)

本地 stdio JSON-lines 子进程，封装 `Hello-Mr-Crab/pywechat` 的 `pyweixin` 模块。不开放任何网络端口，日志仅输出到 `stderr`，主应用关闭或 `stdin` EOF 时自动退出。

## 协议命令

请求（每行一个 UTF-8 JSON 对象）：

- `{"request_id": "...", "cmd": "probe"}`：检查平台、Python、`pyweixin` 与微信版本及当前账号状态。
- `{"request_id": "...", "cmd": "get_account"}`：检测桌面是否锁定与当前登录账号。
- `{"request_id": "...", "cmd": "get_contacts"}`：通过 `Contacts.get_friends_detail(close_weixin=False)` 读取通讯录。仅在存在唯一非空微信号时标记 `identity_verified: true`。
- `{"request_id": "...", "cmd": "send_message", "expected_account": "...", "expected_account_id": "...", "kind": "friend", "target_id": "...", "target_name": "...", "message": "...", "dry_run": false}`：单条发送。先检查长度（`<= 1999` 字符）、非空白、锁屏、账号一致性、会话核对与草稿检测，通过后调用 `Messages.send_messages_to_friend(..., messages=[message], clear=False, close_weixin=False)`。
- `{"request_id": "...", "cmd": "shutdown"}`：返回 `ack` 并退出进程。

## Windows 阶段 1 验证（实机必做）

`pyweixin_adapter.py` 默认将 `target_and_draft_check_verified = False`，在未完成 Windows 实机核对前会保护性返回 `paused`，不会盲发或清空草稿。

1. 在 Windows 10/11 安装 Python 3.10+ 并登录桌面微信（4.1.6+）。
2. 安装依赖并记录实际验证通过的精确版本号：
   ```powershell
   python -m venv .venv
   .\.venv\Scripts\python -m pip install -r sidecar\requirements.txt
   .\.venv\Scripts\python -m pip freeze > sidecar\requirements.lock.txt
   ```
3. 运行只读检查：
   ```powershell
   .\.venv\Scripts\python sidecar\verify_windows.py --dump-contacts
   ```
4. 在 `pyweixin_adapter.py` 的 `_verify_target_and_draft` 中补齐并实机验证以下 4 项：
   - 同名好友区分；
   - 好友与群聊重名区分；
   - 输入框已有草稿时返回 `("skip", reason)` 且不清空、不拼接；
   - 窗口切换 / 最小化 / 锁屏时返回 `("pause", reason)`。
5. 仅对明确选定的测试会话试发，确认正常后将 `target_and_draft_check_verified` 改为 `True`；若要启用群聊发送，需额外在 Windows 实机验证群聊定位与发送方式后再将 `group_send_verified` 改为 `True`。

## 打包为 Tauri 2 Sidecar

在 Windows 上安装 PyInstaller 并执行：

```powershell
pwsh sidecar/build_sidecar.ps1
```

产物会输出到 `src-tauri/binaries/wechat-bridge-<target-triple>.exe`，随后即可用 `tauri build --config src-tauri/tauri.windows.conf.json` 打包。Rust 宿主在 Windows 上会将子进程绑定到 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Job Object，确保 `--onefile` 解包后的子进程树在超时或主应用退出时一并终止，不留残留进程。

## 跨平台协议测试

在 macOS / Linux / Windows 均可运行（不依赖微信或 Windows）：

```bash
python3.11 -m unittest discover -s sidecar -v
```
