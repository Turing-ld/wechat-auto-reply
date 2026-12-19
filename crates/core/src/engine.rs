use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::Utc;
use thiserror::Error;
use uuid::Uuid;

use crate::import::{
    merge_candidates, merge_refreshed_contacts, parse_import_json, parse_paste_list, ImportError,
};
use crate::models::{
    AccountContacts, AccountStatus, AppSnapshotView, BatchState, ConflictKind, ConflictResolution,
    ContactRecord, ContactsFile, DraftRecipient, EnvironmentInfo, PendingConflict, RecipientKind,
    RecipientSource, StorageWarning, TaskItemStatus, TaskRecipient, TaskSnapshot,
    UnmatchedAltname, CONTACTS_SCHEMA_VERSION, TASK_SCHEMA_VERSION,
};
use crate::storage::{
    FileLoadStatus, LocalStore, StorageError, CONTACTS_FILE_NAME, TASK_FILE_NAME,
};
use crate::template::{
    build_preview, find_duplicate_name_reasons, render_message, validate_rendered_message,
};

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("桥接调用失败: {0}")]
    Failed(String),
    #[error("桌面已锁定")]
    DesktopLocked,
    #[error("微信未登录或无法确认账号")]
    NotLoggedIn,
    #[error("当前平台不支持 pyweixin 自动化")]
    UnsupportedPlatform,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendRequest {
    pub expected_account: String,
    pub expected_account_id: Option<String>,
    pub kind: RecipientKind,
    pub target_id: String,
    pub target_name: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSend {
    pub index: usize,
    pub request: SendRequest,
}

#[derive(Debug, Clone)]
pub enum NextSendStep {
    Send(PreparedSend),
    Finished(AppSnapshotView),
}

/// Outcome returned by a single-item send invocation.
///
/// Safety contract:
/// - `Paused` may ONLY be returned when the adapter guarantees no send action was triggered.
/// - If a timeout or unexpected failure happens after send might have started, return `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeSendOutcome {
    Submitted,
    Skipped { reason: String },
    Paused { reason: String },
    Unknown { reason: String },
}

pub trait WeChatBridge: Send + Sync {
    fn probe(&self) -> Result<(EnvironmentInfo, AccountStatus), BridgeError>;
    fn check_account(&self) -> Result<AccountStatus, BridgeError>;
    fn fetch_contacts(&self) -> Result<(AccountStatus, Vec<ContactRecord>, Vec<String>), BridgeError>;
    fn send_message(&self, request: SendRequest) -> BridgeSendOutcome;
    fn shutdown(&self) {}
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("本地存储错误: {0}")]
    Storage(#[from] StorageError),
    #[error("导入错误: {0}")]
    Import(#[from] ImportError),
    #[error("桥接错误: {0}")]
    Bridge(#[from] BridgeError),
    #[error("当前已有批次正在执行，请勿重复启动")]
    BatchAlreadyRunning,
    #[error("已存在未完成或含待核对项的本地批次，请先核对并清除后再新建")]
    ActiveTaskExists,
    #[error("没有可执行的本地批次")]
    NoActiveTask,
    #[error("当前没有可继续发送的待处理项")]
    NoPendingItems,
    #[error("微信未登录，无法确认当前账号")]
    WeChatNotLoggedIn,
    #[error("桌面已锁定，请解锁后再继续")]
    DesktopLocked,
    #[error("无法继续：当前账号与任务锁定账号不一致（{detail}）")]
    AccountMismatch { detail: String },
    #[error("恢复任务前需要重新核对账号与收件人名单并勾选确认")]
    ResumeConfirmationRequired,
    #[error("当前预览未通过校验：{reasons}")]
    ValidationFailed { reasons: String },
    #[error("无法核对确认目标：{0}")]
    TargetCannotConfirm(String),
    #[error("未找到对应的联系人行: {0}")]
    RowNotFound(String),
    #[error("未找到对应的冲突项: {0}")]
    ConflictNotFound(String),
    #[error("未找到对应的待核对旧代称")]
    UnmatchedNotFound,
}

#[derive(Debug, Default)]
pub struct BatchController {
    running: AtomicBool,
    pause_requested: AtomicBool,
    stop_requested: AtomicBool,
}

impl BatchController {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn try_begin_run(&self) -> bool {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.pause_requested.store(false, Ordering::SeqCst);
            self.stop_requested.store(false, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub fn end_run(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.pause_requested.store(false, Ordering::SeqCst);
        self.stop_requested.store(false, Ordering::SeqCst);
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn request_pause(&self) {
        self.pause_requested.store(true, Ordering::SeqCst);
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
    }

    pub fn pause_requested(&self) -> bool {
        self.pause_requested.load(Ordering::SeqCst)
    }

    pub fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountCheck {
    Match,
    Mismatch { detail: String },
}

pub fn verify_account_match(
    expected_account: &str,
    expected_account_id: Option<&str>,
    current: &AccountStatus,
) -> AccountCheck {
    if !current.logged_in {
        return AccountCheck::Mismatch {
            detail: "当前微信未登录".to_string(),
        };
    }
    if current.desktop_locked {
        return AccountCheck::Mismatch {
            detail: "桌面当前已锁定".to_string(),
        };
    }
    let Some(cur_name) = current.account.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return AccountCheck::Mismatch {
            detail: "无法读取当前微信账号信息".to_string(),
        };
    };

    match (
        expected_account_id.map(str::trim).filter(|s| !s.is_empty()),
        current.account_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(exp_id), Some(cur_id)) => {
            if exp_id == cur_id {
                AccountCheck::Match
            } else {
                AccountCheck::Mismatch {
                    detail: format!("账号标识变化（期望 {}，当前 {}）", exp_id, cur_id),
                }
            }
        }
        (Some(_), None) | (None, Some(_)) => AccountCheck::Mismatch {
            detail: format!(
                "账号唯一标识无法完整核对（期望账号 {}，当前账号 {}）",
                expected_account, cur_name
            ),
        },
        (None, None) => {
            if expected_account.trim() == cur_name {
                AccountCheck::Match
            } else {
                AccountCheck::Mismatch {
                    detail: format!(
                        "当前账号为「{}」，与锁定账号「{}」不一致",
                        cur_name, expected_account
                    ),
                }
            }
        }
    }
}

fn account_storage_key(account: &str, account_id: Option<&str>) -> String {
    if let Some(id) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        format!("id:{}", id)
    } else {
        format!("name:{}", account.trim())
    }
}

fn gen_id(prefix: &str) -> String {
    format!("{}-{}", prefix, Uuid::new_v4().simple())
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

pub struct BatchEngine {
    store: LocalStore,
    contacts_file: ContactsFile,
    active_task: Option<TaskSnapshot>,
    requires_resume_confirmation: bool,
    account_status: AccountStatus,
    environment: EnvironmentInfo,
    template: String,
    recipients: Vec<DraftRecipient>,
    conflicts: Vec<PendingConflict>,
    warnings: Vec<StorageWarning>,
    controller: Arc<BatchController>,
}

impl BatchEngine {
    pub fn load(mut store: LocalStore, controller: Arc<BatchController>) -> Self {
        let mut warnings = Vec::new();

        let contacts_file = match store.load_contacts() {
            FileLoadStatus::Missing => ContactsFile::default(),
            FileLoadStatus::Loaded(data) => data,
            FileLoadStatus::Corrupted { path, message } => {
                warnings.push(StorageWarning {
                    file_name: CONTACTS_FILE_NAME.to_string(),
                    message: format!("联系人文件已损坏，已保留原件 ({}): {}", path.display(), message),
                });
                ContactsFile::default()
            }
            FileLoadStatus::UnsupportedVersion {
                path,
                found_version,
                expected_version,
            } => {
                warnings.push(StorageWarning {
                    file_name: CONTACTS_FILE_NAME.to_string(),
                    message: format!(
                        "联系人文件版本 {} 不受支持（仅支持 {}），已保留原件 ({})",
                        found_version,
                        expected_version,
                        path.display()
                    ),
                });
                ContactsFile::default()
            }
        };

        let mut active_task = None;
        let mut requires_resume_confirmation = false;

        match store.load_task() {
            FileLoadStatus::Missing => {}
            FileLoadStatus::Loaded(mut task) => {
                // Recovery rule: never auto-start on load; convert leftover `sending` to `unknown`.
                let mut recovered_unknown = 0usize;
                for item in &mut task.recipients {
                    if item.status == TaskItemStatus::Sending {
                        item.status = TaskItemStatus::Unknown;
                        item.reason = Some(
                            "应用重启或异常中断时仍处于发送中，结果待微信核对，不会自动重发"
                                .to_string(),
                        );
                        recovered_unknown += 1;
                    }
                }
                let has_pending = task
                    .recipients
                    .iter()
                    .any(|r| r.status == TaskItemStatus::Pending);

                if recovered_unknown > 0 {
                    if has_pending {
                        task.batch_state = Some(BatchState::Paused);
                        task.pause_reason = Some(format!(
                            "检测到 {} 项中断遗留为发送中，已标记待核对并暂停（需重新核对后继续）",
                            recovered_unknown
                        ));
                    } else {
                        task.batch_state = Some(BatchState::Completed);
                        task.pause_reason = Some(format!(
                            "检测到 {} 项中断遗留为发送中，已标记待核对（无剩余待发项，请前往微信核对）",
                            recovered_unknown
                        ));
                    }
                    task.updated_at = Some(now_iso());
                    if let Err(err) = store.save_task(&task) {
                        warnings.push(StorageWarning {
                            file_name: TASK_FILE_NAME.to_string(),
                            message: format!("恢复状态写回失败: {}", err),
                        });
                    }
                } else if has_pending && task.batch_state == Some(BatchState::Running) {
                    task.batch_state = Some(BatchState::Paused);
                    task.pause_reason =
                        Some("应用已重启，队列已暂停，需核对账号和名单后继续".to_string());
                    task.updated_at = Some(now_iso());
                    if let Err(err) = store.save_task(&task) {
                        warnings.push(StorageWarning {
                            file_name: TASK_FILE_NAME.to_string(),
                            message: format!("恢复状态写回失败: {}", err),
                        });
                    }
                }

                if has_pending {
                    requires_resume_confirmation = true;
                }
                active_task = Some(task);
            }
            FileLoadStatus::Corrupted { path, message } => {
                warnings.push(StorageWarning {
                    file_name: TASK_FILE_NAME.to_string(),
                    message: format!("任务文件已损坏，已保留原件 ({}): {}", path.display(), message),
                });
            }
            FileLoadStatus::UnsupportedVersion {
                path,
                found_version,
                expected_version,
            } => {
                warnings.push(StorageWarning {
                    file_name: TASK_FILE_NAME.to_string(),
                    message: format!(
                        "任务文件版本 {} 不受支持（仅支持 {}），已保留原件 ({})",
                        found_version,
                        expected_version,
                        path.display()
                    ),
                });
            }
        }

        Self {
            store,
            contacts_file,
            active_task,
            requires_resume_confirmation,
            account_status: AccountStatus {
                logged_in: false,
                account: None,
                account_id: None,
                desktop_locked: false,
                detail: Some("尚未检测微信状态".to_string()),
            },
            environment: EnvironmentInfo {
                platform: std::env::consts::OS.to_string(),
                mode: "uninitialized".to_string(),
                pyweixin_available: false,
                pyweixin_version: None,
                python_version: None,
                wechat_version: None,
                verified_capabilities: Vec::new(),
                warnings: Vec::new(),
            },
            template: String::new(),
            recipients: Vec::new(),
            conflicts: Vec::new(),
            warnings,
            controller,
        }
    }

    pub fn controller(&self) -> Arc<BatchController> {
        Arc::clone(&self.controller)
    }

    pub fn snapshot_view(&self) -> AppSnapshotView {
        let preview = build_preview(&self.recipients, &self.template, &self.conflicts);
        let active_task_summary = self.active_task.as_ref().map(|t| t.summary());
        AppSnapshotView {
            account_status: self.account_status.clone(),
            environment: self.environment.clone(),
            template: self.template.clone(),
            recipients: self.recipients.clone(),
            preview,
            conflicts: self.conflicts.clone(),
            unmatched_altnames: self.current_unmatched_altnames(),
            active_task: self.active_task.clone(),
            active_task_summary,
            requires_resume_confirmation: self.requires_resume_confirmation,
            is_running: self.controller.is_running(),
            warnings: self.warnings.clone(),
        }
    }

    pub fn has_pending_items(&self) -> bool {
        self.active_task
            .as_ref()
            .map(|t| t.recipients.iter().any(|r| r.status == TaskItemStatus::Pending))
            .unwrap_or(false)
    }

    pub fn probe_environment(
        &mut self,
        bridge: &dyn WeChatBridge,
    ) -> Result<AppSnapshotView, EngineError> {
        let (env, status) = bridge.probe()?;
        self.apply_probe_result(env, status);
        Ok(self.snapshot_view())
    }

    pub fn apply_probe_result(&mut self, env: EnvironmentInfo, status: AccountStatus) {
        self.environment = env;
        self.update_account_status(status);
    }

    pub fn set_account_status_for_test(&mut self, status: AccountStatus) {
        self.update_account_status(status);
    }

    fn update_account_status(&mut self, status: AccountStatus) {
        let prev_key = self.current_account_key();
        self.account_status = status;
        let next_key = self.current_account_key();

        // Whenever switching accounts (or logging out), ALWAYS reload ONLY that account's
        // stored contacts so altnames and draft rows can never leak across accounts.
        if prev_key != next_key {
            self.load_drafts_for_current_account(false);
        }
    }

    fn current_account_key(&self) -> Option<String> {
        if !self.account_status.logged_in {
            return None;
        }
        let account = self.account_status.account.as_deref()?.trim();
        if account.is_empty() {
            return None;
        }
        Some(account_storage_key(
            account,
            self.account_status.account_id.as_deref(),
        ))
    }

    fn current_unmatched_altnames(&self) -> Vec<UnmatchedAltname> {
        let Some(key) = self.current_account_key() else {
            return Vec::new();
        };
        self.contacts_file
            .accounts
            .get(&key)
            .map(|a| a.pending_review.clone())
            .unwrap_or_default()
    }

    fn load_drafts_for_current_account(&mut self, preserve_same_account_state: bool) {
        let prev_selected_ids: HashSet<(RecipientKind, String)> = if preserve_same_account_state {
            self.recipients
                .iter()
                .filter(|r| r.selected && r.identity_verified)
                .map(|r| (r.kind, r.id.clone()))
                .collect()
        } else {
            HashSet::new()
        };

        let preserved_manual_rows: Vec<DraftRecipient> = if preserve_same_account_state {
            self.recipients
                .iter()
                .filter(|r| r.source != RecipientSource::Wechat)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        if !preserve_same_account_state {
            self.conflicts.clear();
        }

        let Some(key) = self.current_account_key() else {
            self.recipients.clear();
            self.conflicts.clear();
            return;
        };
        let Some(stored) = self.contacts_file.accounts.get(&key) else {
            self.recipients = preserved_manual_rows;
            return;
        };

        let mut loaded: Vec<DraftRecipient> = stored
            .contacts
            .iter()
            .map(|c| {
                let selected = c.identity_verified
                    && prev_selected_ids.contains(&(c.kind, c.id.clone()));
                DraftRecipient {
                    row_id: gen_id("row"),
                    kind: c.kind,
                    id: c.id.clone(),
                    identity_verified: c.identity_verified,
                    target_confirmed: c.identity_verified,
                    remark: c.remark.clone(),
                    nickname: c.nickname.clone(),
                    altname: c.altname.clone(),
                    tags: c.tags.clone(),
                    selected,
                    ambiguous_reason: None,
                    source: RecipientSource::Wechat,
                }
            })
            .collect();

        // Append preserved manual/group rows from the same account unless their verified (kind, id)
        // now exists in the refreshed WeChat contacts list.
        for manual in preserved_manual_rows {
            let duplicate_verified = !manual.id.trim().is_empty()
                && loaded
                    .iter()
                    .any(|r| r.identity_verified && r.kind == manual.kind && r.id == manual.id);
            if !duplicate_verified {
                loaded.push(manual);
            }
        }

        self.recipients = loaded;
    }

    pub fn refresh_contacts(
        &mut self,
        bridge: &dyn WeChatBridge,
    ) -> Result<AppSnapshotView, EngineError> {
        let (status, refreshed, bridge_warnings) = bridge.fetch_contacts()?;
        self.apply_refreshed_contacts(status, refreshed, bridge_warnings)
    }

    pub fn apply_refreshed_contacts(
        &mut self,
        status: AccountStatus,
        refreshed: Vec<ContactRecord>,
        bridge_warnings: Vec<String>,
    ) -> Result<AppSnapshotView, EngineError> {
        // Replace stale `pyweixin` warnings while retaining file-protection warnings.
        self.warnings.retain(|w| w.file_name != "pyweixin");
        for msg in bridge_warnings {
            if !self.warnings.iter().any(|w| w.file_name == "pyweixin" && w.message == msg) {
                self.warnings.push(StorageWarning {
                    file_name: "pyweixin".to_string(),
                    message: msg,
                });
            }
        }

        if !status.logged_in {
            self.update_account_status(status);
            return Err(EngineError::WeChatNotLoggedIn);
        }
        let account_name = status
            .account
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or(EngineError::WeChatNotLoggedIn)?;
        let account_id = status.account_id.clone();
        let key = account_storage_key(&account_name, account_id.as_deref());
        let same_account = self.current_account_key().as_deref() == Some(key.as_str());

        let (old_contacts, old_pending) = self
            .contacts_file
            .accounts
            .get(&key)
            .map(|a| (a.contacts.clone(), a.pending_review.clone()))
            .unwrap_or_default();

        let merged = merge_refreshed_contacts(&old_contacts, &old_pending, refreshed);
        let mut entry = AccountContacts::new(account_name, account_id);
        entry.updated_at = Some(now_iso());
        entry.contacts = merged.contacts;
        entry.pending_review = merged.pending_review;

        // Transactional write: stage on clone and persist BEFORE mutating in-memory state.
        let mut staged_file = self.contacts_file.clone();
        staged_file.version = CONTACTS_SCHEMA_VERSION;
        staged_file.accounts.insert(key, entry);
        self.store.save_contacts(&staged_file)?;

        self.contacts_file = staged_file;
        self.account_status = status;
        self.load_drafts_for_current_account(same_account);
        Ok(self.snapshot_view())
    }

    pub fn set_template(&mut self, template: String) -> AppSnapshotView {
        self.template = template;
        self.snapshot_view()
    }

    pub fn toggle_recipient(
        &mut self,
        row_id: &str,
        selected: bool,
    ) -> Result<AppSnapshotView, EngineError> {
        let row = self
            .recipients
            .iter_mut()
            .find(|r| r.row_id == row_id)
            .ok_or_else(|| EngineError::RowNotFound(row_id.to_string()))?;
        row.selected = selected;
        Ok(self.snapshot_view())
    }

    pub fn set_all_selected(&mut self, selected: bool) -> AppSnapshotView {
        for row in &mut self.recipients {
            row.selected = selected;
        }
        self.snapshot_view()
    }

    /// Marks an unverified pasted/imported/group recipient row as manually reviewed and
    /// confirmed by the user, provided it has no duplicate display-name collision in the list.
    /// Does NOT set `identity_verified = true` so `contacts.json` never falsely trusts it as
    /// a verified WeChat ID.
    pub fn confirm_recipient_target(
        &mut self,
        row_id: &str,
    ) -> Result<AppSnapshotView, EngineError> {
        let dup_reasons = find_duplicate_name_reasons(&self.recipients);
        let idx = self
            .recipients
            .iter()
            .position(|r| r.row_id == row_id)
            .ok_or_else(|| EngineError::RowNotFound(row_id.to_string()))?;

        let name = self.recipients[idx].target_name().trim().to_string();
        if name.is_empty() {
            return Err(EngineError::TargetCannotConfirm("收件人名称为空".to_string()));
        }
        if let Some(reason) = dup_reasons.get(&name) {
            return Err(EngineError::TargetCannotConfirm(reason.clone()));
        }

        self.recipients[idx].target_confirmed = true;
        self.recipients[idx].ambiguous_reason = None;
        Ok(self.snapshot_view())
    }

    /// Removes a recipient row from the working draft list (does not delete `contacts.json`).
    pub fn remove_recipient(&mut self, row_id: &str) -> Result<AppSnapshotView, EngineError> {
        let idx = self
            .recipients
            .iter()
            .position(|r| r.row_id == row_id)
            .ok_or_else(|| EngineError::RowNotFound(row_id.to_string()))?;
        self.recipients.remove(idx);
        Ok(self.snapshot_view())
    }

    /// Updates a recipient's altname inline and immediately auto-saves to `contacts.json`
    /// when a current account is logged in and the contact has a verified unique identity.
    /// Transactional: if disk save fails, in-memory state is NOT mutated.
    /// Does NOT touch any already-confirmed `active_task`!
    pub fn update_altname(
        &mut self,
        row_id: &str,
        altname: String,
    ) -> Result<AppSnapshotView, EngineError> {
        let trimmed = altname.trim().to_string();
        let idx = self
            .recipients
            .iter()
            .position(|r| r.row_id == row_id)
            .ok_or_else(|| EngineError::RowNotFound(row_id.to_string()))?;

        let row_snapshot = self.recipients[idx].clone();

        if row_snapshot.identity_verified {
            if let Some(key) = self.current_account_key() {
                let mut staged = self.contacts_file.clone();
                let account_name = self.account_status.account.clone().unwrap_or_default();
                let account_id = self.account_status.account_id.clone();
                let entry = staged
                    .accounts
                    .entry(key)
                    .or_insert_with(|| AccountContacts::new(account_name, account_id));
                entry.updated_at = Some(now_iso());

                if let Some(existing) = entry.contacts.iter_mut().find(|c| {
                    c.identity_verified && c.kind == row_snapshot.kind && c.id == row_snapshot.id
                }) {
                    existing.altname = trimmed.clone();
                    existing.remark = row_snapshot.remark;
                    existing.nickname = row_snapshot.nickname;
                    existing.tags = row_snapshot.tags;
                } else {
                    entry.contacts.push(ContactRecord {
                        kind: row_snapshot.kind,
                        id: row_snapshot.id,
                        identity_verified: true,
                        remark: row_snapshot.remark,
                        nickname: row_snapshot.nickname,
                        altname: trimmed.clone(),
                        tags: row_snapshot.tags,
                    });
                }
                staged.version = CONTACTS_SCHEMA_VERSION;
                self.store.save_contacts(&staged)?;
                self.contacts_file = staged;
            }
        }

        self.recipients[idx].altname = trimmed;
        Ok(self.snapshot_view())
    }

    pub fn import_paste(&mut self, raw_text: &str) -> Result<AppSnapshotView, EngineError> {
        let candidates = parse_paste_list(raw_text);
        let report = merge_candidates(&self.recipients, &self.conflicts, candidates, gen_id);
        self.recipients = report.recipients;
        self.conflicts = report.conflicts;
        Ok(self.snapshot_view())
    }

    pub fn import_json(&mut self, raw_json: &str) -> Result<(AppSnapshotView, usize), EngineError> {
        let parsed = parse_import_json(raw_json)?;
        let ignored = parsed.ignored_state_fields_count;
        let report = merge_candidates(&self.recipients, &self.conflicts, parsed.candidates, gen_id);
        self.recipients = report.recipients;
        self.conflicts = report.conflicts;
        Ok((self.snapshot_view(), ignored))
    }

    pub fn resolve_conflict(
        &mut self,
        conflict_id: &str,
        resolution: ConflictResolution,
    ) -> Result<AppSnapshotView, EngineError> {
        let pos = self
            .conflicts
            .iter()
            .position(|c| c.conflict_id == conflict_id)
            .ok_or_else(|| EngineError::ConflictNotFound(conflict_id.to_string()))?;
        let conflict = self.conflicts[pos].clone();

        // Execute any fallible write BEFORE removing the conflict from `self.conflicts`.
        match resolution {
            ConflictResolution::KeepExisting | ConflictResolution::Discard => {}
            ConflictResolution::UseIncoming => {
                if let Some(target_row_id) = &conflict.target_row_id {
                    let new_alt = conflict.incoming_altname.clone();
                    if self.recipients.iter().any(|r| r.row_id == *target_row_id) {
                        let _ = self.update_altname(target_row_id, new_alt)?;
                    }
                }
            }
            ConflictResolution::AddAsSeparate => {
                let id = if conflict.candidate_id.trim().is_empty() {
                    format!("unverified-{}", gen_id("tmp"))
                } else {
                    conflict.candidate_id.clone()
                };
                self.recipients.push(DraftRecipient {
                    row_id: gen_id("row"),
                    kind: conflict.candidate_kind,
                    id,
                    identity_verified: false,
                    target_confirmed: false,
                    remark: conflict.candidate_remark,
                    nickname: conflict.candidate_nickname,
                    altname: conflict.incoming_altname,
                    tags: conflict.candidate_tags,
                    selected: false,
                    ambiguous_reason: match conflict.conflict_kind {
                        ConflictKind::AmbiguousTarget => {
                            Some("存在重名或类型冲突，请核对目标".to_string())
                        }
                        ConflictKind::DuplicateUnverified | ConflictKind::AltnameConflict => None,
                    },
                    source: RecipientSource::ImportJson,
                });
            }
        }

        self.conflicts.remove(pos);
        Ok(self.snapshot_view())
    }

    pub fn bind_unmatched_altname(
        &mut self,
        original_id: &str,
        altname: &str,
        target_row_id: Option<&str>,
    ) -> Result<AppSnapshotView, EngineError> {
        let Some(key) = self.current_account_key() else {
            return Err(EngineError::WeChatNotLoggedIn);
        };
        let pos = self
            .contacts_file
            .accounts
            .get(&key)
            .and_then(|a| {
                a.pending_review
                    .iter()
                    .position(|p| p.original_id == original_id && p.altname == altname)
            })
            .ok_or(EngineError::UnmatchedNotFound)?;

        // Stage both target altname update and pending_review removal atomically in one save.
        let mut staged = self.contacts_file.clone();
        let trimmed = altname.trim().to_string();
        let mut target_idx = None;

        if let Some(row_id) = target_row_id {
            let idx = self
                .recipients
                .iter()
                .position(|r| r.row_id == row_id)
                .ok_or_else(|| EngineError::RowNotFound(row_id.to_string()))?;
            let target = &self.recipients[idx];
            if target.identity_verified {
                if let Some(acct) = staged.accounts.get_mut(&key) {
                    if let Some(existing) = acct.contacts.iter_mut().find(|c| {
                        c.identity_verified && c.kind == target.kind && c.id == target.id
                    }) {
                        existing.altname = trimmed.clone();
                    }
                }
            }
            target_idx = Some(idx);
        }

        if let Some(acct) = staged.accounts.get_mut(&key) {
            acct.pending_review.remove(pos);
            acct.updated_at = Some(now_iso());
        }
        staged.version = CONTACTS_SCHEMA_VERSION;
        self.store.save_contacts(&staged)?;

        self.contacts_file = staged;
        if let Some(idx) = target_idx {
            self.recipients[idx].altname = trimmed;
        }
        Ok(self.snapshot_view())
    }

    /// Locks the current validated preview into `task.json` without starting sending yet.
    pub fn confirm_batch(
        &mut self,
        bridge: &dyn WeChatBridge,
    ) -> Result<AppSnapshotView, EngineError> {
        let live_status = bridge.check_account()?;
        self.confirm_batch_with_account(live_status)
    }

    pub fn confirm_batch_with_account(
        &mut self,
        live_status: AccountStatus,
    ) -> Result<AppSnapshotView, EngineError> {
        if self.controller.is_running() {
            return Err(EngineError::BatchAlreadyRunning);
        }
        if let Some(task) = &self.active_task {
            let has_protected_items = task.recipients.iter().any(|r| {
                matches!(
                    r.status,
                    TaskItemStatus::Pending | TaskItemStatus::Sending | TaskItemStatus::Unknown
                )
            });
            if has_protected_items {
                return Err(EngineError::ActiveTaskExists);
            }
        }

        let prev_key = self.current_account_key();
        if !live_status.logged_in {
            self.update_account_status(live_status);
            return Err(EngineError::WeChatNotLoggedIn);
        }
        if live_status.desktop_locked {
            self.account_status = live_status;
            return Err(EngineError::DesktopLocked);
        }
        let account = live_status
            .account
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or(EngineError::WeChatNotLoggedIn)?;
        let live_key = account_storage_key(&account, live_status.account_id.as_deref());
        if let Some(prev) = prev_key {
            if prev != live_key {
                let prev_name = self.account_status.account.clone().unwrap_or_default();
                self.update_account_status(live_status);
                return Err(EngineError::AccountMismatch {
                    detail: format!(
                        "确认前微信账号已从「{}」切换为「{}」，名单已重新加载，请重新预览确认",
                        prev_name, account
                    ),
                });
            }
        }
        // Keep the exact previewed recipients intact when confirming under the first detected account
        // or the same account. (Account A -> logged out already cleared Account A's drafts.)
        self.account_status = live_status.clone();

        let preview = build_preview(&self.recipients, &self.template, &self.conflicts);
        if !preview.can_confirm {
            return Err(EngineError::ValidationFailed {
                reasons: preview.blocking_errors.join("；"),
            });
        }

        let locked_recipients: Vec<TaskRecipient> = self
            .recipients
            .iter()
            .filter(|r| r.selected)
            .map(|r| {
                let altname = r.altname.trim().to_string();
                let message = render_message(&self.template, &altname);
                TaskRecipient {
                    kind: r.kind,
                    id: r.id.clone(),
                    name: r.target_name(),
                    altname,
                    message,
                    status: TaskItemStatus::Pending,
                    reason: None,
                }
            })
            .collect();

        let task = TaskSnapshot {
            version: TASK_SCHEMA_VERSION,
            account,
            account_id: live_status.account_id,
            template: self.template.clone(),
            recipients: locked_recipients,
            batch_state: Some(BatchState::Ready),
            pause_reason: None,
            updated_at: Some(now_iso()),
        };

        self.store.save_task(&task)?;
        self.active_task = Some(task);
        self.requires_resume_confirmation = false;
        Ok(self.snapshot_view())
    }

    /// Validates account and transitions the locked task to `Running`.
    /// Callers running from multiple threads should fetch `initial_status` OUTSIDE the engine
    /// mutex and call `begin_run_with_account`, then `prepare_next_send_with_account` and
    /// `commit_send_outcome`, ending with `finalize_run` under the lock.
    pub fn begin_run(
        &mut self,
        bridge: &dyn WeChatBridge,
        resume_confirmed: bool,
    ) -> Result<AppSnapshotView, EngineError> {
        let initial_status = bridge.check_account()?;
        self.begin_run_with_account(initial_status, resume_confirmed)
    }

    pub fn begin_run_with_account(
        &mut self,
        initial_status: AccountStatus,
        resume_confirmed: bool,
    ) -> Result<AppSnapshotView, EngineError> {
        let Some(mut task) = self.active_task.clone() else {
            return Err(EngineError::NoActiveTask);
        };

        let has_pending = task
            .recipients
            .iter()
            .any(|r| r.status == TaskItemStatus::Pending);
        if !has_pending {
            return Err(EngineError::NoPendingItems);
        }
        if self.requires_resume_confirmation && !resume_confirmed {
            return Err(EngineError::ResumeConfirmationRequired);
        }

        // Always update via `update_account_status` so an account switch never leaves stale
        // drafts from the previous account in memory.
        self.update_account_status(initial_status.clone());
        if let AccountCheck::Mismatch { detail } = verify_account_match(
            &task.account,
            task.account_id.as_deref(),
            &initial_status,
        ) {
            task.batch_state = Some(BatchState::Paused);
            task.pause_reason = Some(format!("启动前账号核对未通过，已暂停：{}", detail));
            task.updated_at = Some(now_iso());
            let _ = self.store.save_task(&task);
            self.active_task = Some(task);
            self.requires_resume_confirmation = true;
            return Err(EngineError::AccountMismatch { detail });
        }

        self.requires_resume_confirmation = false;
        task.batch_state = Some(BatchState::Running);
        task.pause_reason = None;
        task.updated_at = Some(now_iso());
        self.store.save_task(&task)?;
        self.active_task = Some(task);
        Ok(self.snapshot_view())
    }

    /// Checks stop/pause flags and whether any `Pending` item remains BEFORE performing any
    /// external `bridge.check_account()` I/O. Returns `Some(Finished)` if the loop should stop
    /// immediately without touching WeChat.
    pub fn check_pre_step(&mut self) -> Result<Option<AppSnapshotView>, EngineError> {
        let Some(mut task) = self.active_task.clone() else {
            return Err(EngineError::NoActiveTask);
        };

        let has_pending = task
            .recipients
            .iter()
            .any(|r| r.status == TaskItemStatus::Pending);

        if !has_pending {
            task.batch_state = Some(BatchState::Completed);
            task.pause_reason = None;
            task.updated_at = Some(now_iso());
            self.store.save_task(&task)?;
            self.active_task = Some(task);
            return Ok(Some(self.snapshot_view()));
        }

        if self.controller.stop_requested() {
            self.mark_remaining_stopped(&mut task)?;
            return Ok(Some(self.snapshot_view()));
        }
        if self.controller.pause_requested() {
            task.batch_state = Some(BatchState::Paused);
            task.pause_reason = Some("用户已暂停队列".to_string());
            task.updated_at = Some(now_iso());
            self.store.save_task(&task)?;
            self.active_task = Some(task);
            return Ok(Some(self.snapshot_view()));
        }

        Ok(None)
    }

    pub fn prepare_next_send(
        &mut self,
        bridge: &dyn WeChatBridge,
    ) -> Result<NextSendStep, EngineError> {
        if let Some(finished) = self.check_pre_step()? {
            return Ok(NextSendStep::Finished(finished));
        }
        let check_result = bridge.check_account();
        self.prepare_next_send_with_account(check_result)
    }

    /// Validates a freshly checked account status (fetched outside any engine lock), skips any
    /// defensively invalid messages, atomically writes `sending` to `task.json`, and returns
    /// the next `PreparedSend` (or `Finished`).
    pub fn prepare_next_send_with_account(
        &mut self,
        check_result: Result<AccountStatus, BridgeError>,
    ) -> Result<NextSendStep, EngineError> {
        if let Some(finished) = self.check_pre_step()? {
            return Ok(NextSendStep::Finished(finished));
        }

        let Some(mut task) = self.active_task.clone() else {
            return Err(EngineError::NoActiveTask);
        };

        match check_result {
            Ok(status) => {
                self.update_account_status(status.clone());
                if let AccountCheck::Mismatch { detail } =
                    verify_account_match(&task.account, task.account_id.as_deref(), &status)
                {
                    task.batch_state = Some(BatchState::Paused);
                    task.pause_reason = Some(format!("账号或桌面状态变化，已暂停：{}", detail));
                    task.updated_at = Some(now_iso());
                    self.store.save_task(&task)?;
                    self.active_task = Some(task);
                    self.requires_resume_confirmation = true;
                    return Ok(NextSendStep::Finished(self.snapshot_view()));
                }
            }
            Err(err) => {
                task.batch_state = Some(BatchState::Paused);
                task.pause_reason = Some(format!("无法核对账号或桌面状态，已暂停：{}", err));
                task.updated_at = Some(now_iso());
                self.store.save_task(&task)?;
                self.active_task = Some(task);
                self.requires_resume_confirmation = true;
                return Ok(NextSendStep::Finished(self.snapshot_view()));
            }
        }

        loop {
            if self.controller.stop_requested() {
                let has_pending = task
                    .recipients
                    .iter()
                    .any(|r| r.status == TaskItemStatus::Pending);
                if has_pending {
                    self.mark_remaining_stopped(&mut task)?;
                } else {
                    task.batch_state = Some(BatchState::Completed);
                    task.pause_reason = None;
                    task.updated_at = Some(now_iso());
                    self.store.save_task(&task)?;
                    self.active_task = Some(task);
                }
                return Ok(NextSendStep::Finished(self.snapshot_view()));
            }
            if self.controller.pause_requested() {
                task.batch_state = Some(BatchState::Paused);
                task.pause_reason = Some("用户已暂停队列".to_string());
                task.updated_at = Some(now_iso());
                self.store.save_task(&task)?;
                self.active_task = Some(task);
                return Ok(NextSendStep::Finished(self.snapshot_view()));
            }

            // Only process `pending` items. Never retry `sending`, `unknown`, `skipped`,
            // `submitted`, or `stopped`.
            let Some(idx) = task
                .recipients
                .iter()
                .position(|r| r.status == TaskItemStatus::Pending)
            else {
                task.batch_state = Some(BatchState::Completed);
                task.pause_reason = None;
                task.updated_at = Some(now_iso());
                self.store.save_task(&task)?;
                self.active_task = Some(task);
                return Ok(NextSendStep::Finished(self.snapshot_view()));
            };

            // Defensive validation of locked message text before sending.
            if let Err(issue) = validate_rendered_message(&task.recipients[idx].message) {
                task.recipients[idx].status = TaskItemStatus::Skipped;
                task.recipients[idx].reason = Some(issue.label_zh());
                task.updated_at = Some(now_iso());
                self.store.save_task(&task)?;
                self.active_task = Some(task.clone());
                continue;
            }

            // Critical invariant from PLAN.md: write `sending` atomically to disk BEFORE
            // calling the WeChat bridge. If writing fails, pause immediately and do not send.
            task.recipients[idx].status = TaskItemStatus::Sending;
            task.recipients[idx].reason = None;
            task.batch_state = Some(BatchState::Running);
            task.updated_at = Some(now_iso());
            if let Err(err) = self.store.save_task(&task) {
                task.recipients[idx].status = TaskItemStatus::Pending;
                task.batch_state = Some(BatchState::Paused);
                task.pause_reason = Some(format!("写入 task.json 失败，已立即暂停: {}", err));
                self.active_task = Some(task);
                self.requires_resume_confirmation = true;
                return Err(EngineError::Storage(err));
            }
            self.active_task = Some(task.clone());

            let req = SendRequest {
                expected_account: task.account.clone(),
                expected_account_id: task.account_id.clone(),
                kind: task.recipients[idx].kind,
                target_id: task.recipients[idx].id.clone(),
                target_name: task.recipients[idx].name.clone(),
                message: task.recipients[idx].message.clone(),
            };
            return Ok(NextSendStep::Send(PreparedSend { index: idx, request: req }));
        }
    }

    /// Commits the outcome of a prepared send item and returns `(snapshot, should_continue)`.
    pub fn commit_send_outcome(
        &mut self,
        index: usize,
        outcome: BridgeSendOutcome,
    ) -> Result<(AppSnapshotView, bool), EngineError> {
        let Some(mut task) = self.active_task.clone() else {
            return Err(EngineError::NoActiveTask);
        };
        let mut should_continue = true;

        match outcome {
            BridgeSendOutcome::Submitted => {
                task.recipients[index].status = TaskItemStatus::Submitted;
                task.recipients[index].reason = None;
                task.updated_at = Some(now_iso());
                if let Err(err) = self.store.save_task(&task) {
                    task.batch_state = Some(BatchState::Paused);
                    task.pause_reason = Some(format!("已提交但写入状态失败，已暂停: {}", err));
                    self.active_task = Some(task);
                    self.requires_resume_confirmation = true;
                    return Err(EngineError::Storage(err));
                }
            }
            BridgeSendOutcome::Skipped { reason } => {
                task.recipients[index].status = TaskItemStatus::Skipped;
                task.recipients[index].reason = Some(reason);
                task.updated_at = Some(now_iso());
                if let Err(err) = self.store.save_task(&task) {
                    task.batch_state = Some(BatchState::Paused);
                    task.pause_reason = Some(format!("写入跳过状态失败，已暂停: {}", err));
                    self.active_task = Some(task);
                    self.requires_resume_confirmation = true;
                    return Err(EngineError::Storage(err));
                }
            }
            BridgeSendOutcome::Paused { reason } => {
                // Safe only because bridge guarantees no send action was fired before returning Paused.
                task.recipients[index].status = TaskItemStatus::Pending;
                task.recipients[index].reason = Some(reason.clone());
                task.batch_state = Some(BatchState::Paused);
                task.pause_reason = Some(reason);
                task.updated_at = Some(now_iso());
                self.store.save_task(&task)?;
                self.requires_resume_confirmation = true;
                should_continue = false;
            }
            BridgeSendOutcome::Unknown { reason } => {
                task.recipients[index].status = TaskItemStatus::Unknown;
                task.recipients[index].reason = Some(reason.clone());
                let has_pending = task
                    .recipients
                    .iter()
                    .any(|r| r.status == TaskItemStatus::Pending);
                task.batch_state = Some(if has_pending {
                    BatchState::Paused
                } else {
                    BatchState::Completed
                });
                task.pause_reason = Some(format!(
                    "发送超时或结果待核对，已暂停（不会自动重试）：{}",
                    reason
                ));
                task.updated_at = Some(now_iso());
                self.store.save_task(&task)?;
                if has_pending {
                    self.requires_resume_confirmation = true;
                }
                should_continue = false;
            }
        }

        self.active_task = Some(task);
        Ok((self.snapshot_view(), should_continue))
    }

    /// Atomically applies any late `stop_requested` flag and clears the running lock.
    /// Must be called while holding the engine mutex so `stop_batch` can never race with `end_run`.
    pub fn finalize_run(&mut self) -> AppSnapshotView {
        if self.controller.stop_requested() {
            if let Some(mut task) = self.active_task.clone() {
                if task
                    .recipients
                    .iter()
                    .any(|r| r.status == TaskItemStatus::Pending)
                {
                    let _ = self.mark_remaining_stopped(&mut task);
                }
            }
        }
        self.controller.end_run();
        self.snapshot_view()
    }

    /// Runs (or resumes) the currently locked `task.json` sequentially, emitting a snapshot
    /// after every state transition.
    pub fn run_active_batch(
        &mut self,
        bridge: &dyn WeChatBridge,
        resume_confirmed: bool,
        mut on_update: impl FnMut(&AppSnapshotView),
    ) -> Result<AppSnapshotView, EngineError> {
        if !self.controller.try_begin_run() {
            return Err(EngineError::BatchAlreadyRunning);
        }
        let result = (|| -> Result<AppSnapshotView, EngineError> {
            let started = self.begin_run(bridge, resume_confirmed)?;
            on_update(&started);
            loop {
                match self.prepare_next_send(bridge)? {
                    NextSendStep::Finished(snapshot) => return Ok(snapshot),
                    NextSendStep::Send(prepared) => {
                        on_update(&self.snapshot_view());
                        let outcome = bridge.send_message(prepared.request);
                        let (snap, should_continue) =
                            self.commit_send_outcome(prepared.index, outcome)?;
                        on_update(&snap);
                        if !should_continue {
                            return Ok(snap);
                        }
                    }
                }
            }
        })();
        let final_view = self.finalize_run();
        on_update(&final_view);
        result.map(|_| final_view)
    }

    fn mark_remaining_stopped(&mut self, task: &mut TaskSnapshot) -> Result<(), EngineError> {
        for item in &mut task.recipients {
            if item.status == TaskItemStatus::Pending {
                item.status = TaskItemStatus::Stopped;
                item.reason = Some("用户停止剩余任务".to_string());
            }
        }
        task.batch_state = Some(BatchState::Stopped);
        task.pause_reason = Some("用户停止剩余任务（已提交项无法撤回）".to_string());
        task.updated_at = Some(now_iso());
        self.store.save_task(&task)?;
        self.active_task = Some(task.clone());
        self.requires_resume_confirmation = false;
        Ok(())
    }

    pub fn request_pause(&mut self) -> AppSnapshotView {
        if self.controller.is_running() {
            self.controller.request_pause();
        } else if let Some(mut task) = self.active_task.clone() {
            if task
                .recipients
                .iter()
                .any(|r| r.status == TaskItemStatus::Pending)
            {
                task.batch_state = Some(BatchState::Paused);
                task.pause_reason = Some("用户已暂停队列".to_string());
                task.updated_at = Some(now_iso());
                if self.store.save_task(&task).is_ok() {
                    self.active_task = Some(task);
                }
            }
        }
        self.snapshot_view()
    }

    pub fn request_stop(&mut self) -> Result<AppSnapshotView, EngineError> {
        if self.controller.is_running() {
            self.controller.request_stop();
            return Ok(self.snapshot_view());
        }
        if let Some(mut task) = self.active_task.clone() {
            let has_pending = task
                .recipients
                .iter()
                .any(|r| r.status == TaskItemStatus::Pending);
            if has_pending {
                self.mark_remaining_stopped(&mut task)?;
            }
        }
        Ok(self.snapshot_view())
    }

    /// Clears only `task.json` while preserving `contacts.json` and all saved altnames.
    pub fn clear_task(&mut self) -> Result<AppSnapshotView, EngineError> {
        if self.controller.is_running() {
            return Err(EngineError::BatchAlreadyRunning);
        }
        self.store.clear_task()?;
        self.active_task = None;
        self.requires_resume_confirmation = false;
        Ok(self.snapshot_view())
    }
}
