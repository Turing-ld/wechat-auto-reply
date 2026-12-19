//! Dev-only mock bridge compiled strictly under `#[cfg(debug_assertions)]` and activated
//! ONLY when `WECHAT_TOOL_MOCK=1` is set explicitly. Never included in release builds.

use std::thread;
use std::time::Duration;

use wechat_tool_core::{
    AccountStatus, BridgeError, BridgeSendOutcome, ContactRecord, EnvironmentInfo, RecipientKind,
    SendRequest, WeChatBridge,
};

pub struct DevMockBridge;

impl DevMockBridge {
    fn account(&self) -> AccountStatus {
        AccountStatus {
            logged_in: true,
            account: Some("开发模拟账号".to_string()),
            account_id: Some("mock-acct-1".to_string()),
            desktop_locked: false,
            detail: Some("WECHAT_TOOL_MOCK=1（仅开发调试，不会实际发送微信消息）".to_string()),
        }
    }
}

impl WeChatBridge for DevMockBridge {
    fn probe(&self) -> Result<(EnvironmentInfo, AccountStatus), BridgeError> {
        Ok((
            EnvironmentInfo {
                platform: std::env::consts::OS.to_string(),
                mode: "dev-mock".to_string(),
                pyweixin_available: false,
                pyweixin_version: None,
                python_version: None,
                wechat_version: None,
                verified_capabilities: vec!["mock_queue_only".to_string()],
                warnings: vec![
                    "当前处于 WECHAT_TOOL_MOCK=1 模拟模式，不会调用微信或真实发送消息".to_string(),
                ],
            },
            self.account(),
        ))
    }

    fn check_account(&self) -> Result<AccountStatus, BridgeError> {
        Ok(self.account())
    }

    fn fetch_contacts(
        &self,
    ) -> Result<(AccountStatus, Vec<ContactRecord>, Vec<String>), BridgeError> {
        Ok((
            self.account(),
            vec![
                ContactRecord {
                    kind: RecipientKind::Friend,
                    id: "example-1".to_string(),
                    identity_verified: true,
                    remark: "张三".to_string(),
                    nickname: "阳光".to_string(),
                    altname: "".to_string(),
                    tags: vec!["朋友".to_string()],
                },
                ContactRecord {
                    kind: RecipientKind::Friend,
                    id: "example-2".to_string(),
                    identity_verified: true,
                    remark: "李四".to_string(),
                    nickname: "Breeze".to_string(),
                    altname: "".to_string(),
                    tags: vec!["同事".to_string()],
                },
                ContactRecord {
                    kind: RecipientKind::Friend,
                    id: "example-3".to_string(),
                    identity_verified: true,
                    remark: "王五".to_string(),
                    nickname: "Terry".to_string(),
                    altname: "".to_string(),
                    tags: vec!["同学".to_string()],
                },
            ],
            vec!["已加载模拟联系人（开发调试模式）".to_string()],
        ))
    }

    fn send_message(&self, request: SendRequest) -> BridgeSendOutcome {
        thread::sleep(Duration::from_millis(300));
        if request.target_id == "example-3" {
            return BridgeSendOutcome::Skipped {
                reason: "模拟检测到输入框已有草稿，已跳过且未清空".to_string(),
            };
        }
        BridgeSendOutcome::Submitted
    }
}
