use serde::{Deserialize, Serialize};

use crate::models::{AccountStatus, ContactRecord, EnvironmentInfo, RecipientKind};

/// Structured JSON-lines requests written to the Python sidecar's stdin.
/// No shell execution, no network ports, one JSON object per line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarRequest {
    pub request_id: String,
    #[serde(flatten)]
    pub command: SidecarCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum SidecarCommand {
    Probe,
    GetAccount,
    GetContacts,
    SendMessage {
        expected_account: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_account_id: Option<String>,
        kind: RecipientKind,
        target_id: String,
        target_name: String,
        message: String,
        #[serde(default)]
        dry_run: bool,
    },
    Shutdown,
}

/// Structured JSON-lines responses read from the Python sidecar's stdout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarResponse {
    pub request_id: String,
    #[serde(flatten)]
    pub payload: SidecarPayload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SidecarPayload {
    Probe {
        environment: EnvironmentInfo,
        account_status: AccountStatus,
    },
    Account {
        account_status: AccountStatus,
    },
    Contacts {
        account_status: AccountStatus,
        contacts: Vec<ContactRecord>,
        #[serde(default)]
        warnings: Vec<String>,
    },
    SendResult {
        outcome: SidecarSendOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Ack,
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidecarSendOutcome {
    Submitted,
    Skipped,
    Paused,
    Unknown,
}
