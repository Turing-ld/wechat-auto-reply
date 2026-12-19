use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const CONTACTS_SCHEMA_VERSION: u32 = 1;
pub const TASK_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipientKind {
    Friend,
    Group,
}

impl RecipientKind {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Friend => "好友",
            Self::Group => "群聊",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipientSource {
    Wechat,
    ImportJson,
    Paste,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactRecord {
    pub kind: RecipientKind,
    pub id: String,
    #[serde(default)]
    pub identity_verified: bool,
    #[serde(default)]
    pub remark: String,
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub altname: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl ContactRecord {
    pub fn display_name(&self) -> String {
        let remark = self.remark.trim();
        if !remark.is_empty() {
            return remark.to_string();
        }
        let nickname = self.nickname.trim();
        if !nickname.is_empty() {
            return nickname.to_string();
        }
        self.id.trim().to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmatchedAltname {
    pub kind: RecipientKind,
    pub original_id: String,
    #[serde(default)]
    pub remark: String,
    #[serde(default)]
    pub nickname: String,
    pub altname: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountContacts {
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub contacts: Vec<ContactRecord>,
    #[serde(default)]
    pub pending_review: Vec<UnmatchedAltname>,
}

impl AccountContacts {
    pub fn new(account: impl Into<String>, account_id: Option<String>) -> Self {
        Self {
            account: account.into(),
            account_id,
            updated_at: None,
            contacts: Vec::new(),
            pending_review: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactsFile {
    pub version: u32,
    #[serde(default)]
    pub accounts: BTreeMap<String, AccountContacts>,
}

impl Default for ContactsFile {
    fn default() -> Self {
        Self {
            version: CONTACTS_SCHEMA_VERSION,
            accounts: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecipient {
    pub row_id: String,
    pub kind: RecipientKind,
    pub id: String,
    #[serde(default)]
    pub identity_verified: bool,
    #[serde(default)]
    pub target_confirmed: bool,
    #[serde(default)]
    pub remark: String,
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub altname: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambiguous_reason: Option<String>,
    pub source: RecipientSource,
}

impl DraftRecipient {
    pub fn target_name(&self) -> String {
        let remark = self.remark.trim();
        if !remark.is_empty() {
            return remark.to_string();
        }
        let nickname = self.nickname.trim();
        if !nickname.is_empty() {
            return nickname.to_string();
        }
        self.id.trim().to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    AltnameConflict,
    AmbiguousTarget,
    DuplicateUnverified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingConflict {
    pub conflict_id: String,
    pub conflict_kind: ConflictKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_row_id: Option<String>,
    pub candidate_kind: RecipientKind,
    pub candidate_id: String,
    pub candidate_remark: String,
    pub candidate_nickname: String,
    #[serde(default)]
    pub candidate_tags: Vec<String>,
    pub existing_altname: String,
    pub incoming_altname: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    KeepExisting,
    UseIncoming,
    AddAsSeparate,
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskItemStatus {
    Pending,
    Sending,
    Submitted,
    Skipped,
    Unknown,
    Stopped,
}

impl TaskItemStatus {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Pending => "待发送",
            Self::Sending => "发送中",
            Self::Submitted => "已提交",
            Self::Skipped => "已跳过",
            Self::Unknown => "待核对",
            Self::Stopped => "已停止",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchState {
    Ready,
    Running,
    Paused,
    Stopped,
    Completed,
}

impl BatchState {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Ready => "待启动",
            Self::Running => "执行中",
            Self::Paused => "已暂停",
            Self::Stopped => "已停止",
            Self::Completed => "已完成",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecipient {
    pub kind: RecipientKind,
    pub id: String,
    pub name: String,
    pub altname: String,
    pub message: String,
    pub status: TaskItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub version: u32,
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub template: String,
    pub recipients: Vec<TaskRecipient>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_state: Option<BatchState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl TaskSnapshot {
    pub fn effective_state(&self) -> BatchState {
        if let Some(state) = self.batch_state {
            return state;
        }
        if self.recipients.is_empty() {
            return BatchState::Ready;
        }
        if self.recipients.iter().any(|r| r.status == TaskItemStatus::Sending) {
            return BatchState::Paused;
        }
        if self.recipients.iter().all(|r| r.status == TaskItemStatus::Pending) {
            return BatchState::Ready;
        }
        if self.recipients.iter().any(|r| r.status == TaskItemStatus::Pending) {
            return BatchState::Paused;
        }
        if self.recipients.iter().any(|r| r.status == TaskItemStatus::Stopped) {
            return BatchState::Stopped;
        }
        BatchState::Completed
    }

    pub fn summary(&self) -> TaskSummary {
        let mut summary = TaskSummary::default();
        summary.total = self.recipients.len();
        for item in &self.recipients {
            match item.status {
                TaskItemStatus::Pending => summary.pending += 1,
                TaskItemStatus::Sending => summary.sending += 1,
                TaskItemStatus::Submitted => summary.submitted += 1,
                TaskItemStatus::Skipped => summary.skipped += 1,
                TaskItemStatus::Unknown => summary.unknown += 1,
                TaskItemStatus::Stopped => summary.stopped += 1,
            }
        }
        summary.unsent = summary.pending + summary.skipped + summary.stopped;
        summary
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub total: usize,
    pub pending: usize,
    pub sending: usize,
    pub submitted: usize,
    pub skipped: usize,
    pub unknown: usize,
    pub stopped: usize,
    pub unsent: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewIssue {
    Unchecked,
    MissingAltname,
    AmbiguousTarget,
    UnverifiedIdentity,
    EmptyMessage,
    MessageTooLong { length: usize, limit: usize },
    DuplicateNameConflict,
}

impl PreviewIssue {
    pub fn label_zh(&self) -> String {
        match self {
            Self::Unchecked => "未勾选".to_string(),
            Self::MissingAltname => "缺少代称，待填写或取消勾选".to_string(),
            Self::AmbiguousTarget => "目标不明确或存在重名，待核对".to_string(),
            Self::UnverifiedIdentity => "会话身份未核实，待核对".to_string(),
            Self::EmptyMessage => "替换后的消息为空或全空白".to_string(),
            Self::MessageTooLong { length, limit } => {
                format!("消息长度 {} 超过 {} 个字符上限", length, limit)
            }
            Self::DuplicateNameConflict => "与当前名单中的其他好友或群聊重名，待核对".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientPreviewRow {
    pub row_id: String,
    pub kind: RecipientKind,
    pub id: String,
    #[serde(default)]
    pub identity_verified: bool,
    #[serde(default)]
    pub target_confirmed: bool,
    pub remark: String,
    pub nickname: String,
    pub altname: String,
    pub tags: Vec<String>,
    pub selected: bool,
    pub ready: bool,
    pub highlight_missing_altname: bool,
    pub highlight_error: bool,
    pub rendered_message: Option<String>,
    pub char_count: usize,
    pub issue: Option<PreviewIssue>,
    pub issue_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchPreview {
    pub uses_altname: bool,
    pub template_empty: bool,
    pub total_count: usize,
    pub selected_count: usize,
    pub ready_count: usize,
    pub excluded_count: usize,
    pub blocking_errors: Vec<String>,
    pub can_confirm: bool,
    pub rows: Vec<RecipientPreviewRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageWarning {
    pub file_name: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStatus {
    pub logged_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub desktop_locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentInfo {
    pub platform: String,
    pub mode: String,
    pub pyweixin_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pyweixin_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wechat_version: Option<String>,
    #[serde(default)]
    pub verified_capabilities: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSnapshotView {
    pub account_status: AccountStatus,
    pub environment: EnvironmentInfo,
    pub template: String,
    pub recipients: Vec<DraftRecipient>,
    pub preview: BatchPreview,
    pub conflicts: Vec<PendingConflict>,
    pub unmatched_altnames: Vec<UnmatchedAltname>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_task: Option<TaskSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_task_summary: Option<TaskSummary>,
    pub requires_resume_confirmation: bool,
    pub is_running: bool,
    pub warnings: Vec<StorageWarning>,
}
