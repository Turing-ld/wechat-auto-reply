use std::fs;
use std::sync::{Arc, Mutex};

use tempfile::tempdir;
use wechat_tool_core::{
    AccountStatus, BatchController, BatchEngine, BatchState, BridgeError, BridgeSendOutcome,
    ContactRecord, EnvironmentInfo, LocalStore, RecipientKind, SendRequest, TaskItemStatus,
    TaskSnapshot, WeChatBridge,
};

struct MockBridge {
    account: Mutex<AccountStatus>,
    contacts: Mutex<Vec<ContactRecord>>,
    sent: Mutex<Vec<SendRequest>>,
    script: Mutex<Vec<BridgeSendOutcome>>,
    on_send: Mutex<Option<Box<dyn Fn(&SendRequest) + Send + Sync>>>,
    fail_check_after: Mutex<Option<usize>>,
    check_calls: Mutex<usize>,
}

impl MockBridge {
    fn new(account_name: &str, account_id: &str) -> Arc<Self> {
        Arc::new(Self {
            account: Mutex::new(AccountStatus {
                logged_in: true,
                account: Some(account_name.to_string()),
                account_id: Some(account_id.to_string()),
                desktop_locked: false,
                detail: None,
            }),
            contacts: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
            script: Mutex::new(Vec::new()),
            on_send: Mutex::new(None),
            fail_check_after: Mutex::new(None),
            check_calls: Mutex::new(0),
        })
    }

    fn set_contacts(&self, list: Vec<ContactRecord>) {
        *self.contacts.lock().unwrap() = list;
    }

    fn set_script(&self, outcomes: Vec<BridgeSendOutcome>) {
        *self.script.lock().unwrap() = outcomes;
    }

    fn set_account(&self, status: AccountStatus) {
        *self.account.lock().unwrap() = status;
    }

    fn sent_calls(&self) -> Vec<SendRequest> {
        self.sent.lock().unwrap().clone()
    }
}

impl WeChatBridge for MockBridge {
    fn probe(&self) -> Result<(EnvironmentInfo, AccountStatus), BridgeError> {
        Ok((
            EnvironmentInfo {
                platform: "test".to_string(),
                mode: "mock".to_string(),
                pyweixin_available: true,
                pyweixin_version: Some("mock".to_string()),
                python_version: Some("3.11".to_string()),
                wechat_version: Some("4.1.6".to_string()),
                verified_capabilities: vec!["mock".to_string()],
                warnings: vec![],
            },
            self.account.lock().unwrap().clone(),
        ))
    }

    fn check_account(&self) -> Result<AccountStatus, BridgeError> {
        let mut count = self.check_calls.lock().unwrap();
        *count += 1;
        if let Some(limit) = *self.fail_check_after.lock().unwrap() {
            if *count > limit {
                return Err(BridgeError::DesktopLocked);
            }
        }
        Ok(self.account.lock().unwrap().clone())
    }

    fn fetch_contacts(
        &self,
    ) -> Result<(AccountStatus, Vec<ContactRecord>, Vec<String>), BridgeError> {
        Ok((
            self.account.lock().unwrap().clone(),
            self.contacts.lock().unwrap().clone(),
            Vec::new(),
        ))
    }

    fn send_message(&self, request: SendRequest) -> BridgeSendOutcome {
        if let Some(cb) = self.on_send.lock().unwrap().as_ref() {
            cb(&request);
        }
        self.sent.lock().unwrap().push(request);
        let mut script = self.script.lock().unwrap();
        if script.is_empty() {
            BridgeSendOutcome::Submitted
        } else {
            script.remove(0)
        }
    }
}

fn sample_contacts() -> Vec<ContactRecord> {
    vec![
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "c1".to_string(),
            identity_verified: true,
            remark: "张三".to_string(),
            nickname: "阳光".to_string(),
            altname: "".to_string(),
            tags: vec!["朋友".to_string()],
        },
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "c2".to_string(),
            identity_verified: true,
            remark: "李四".to_string(),
            nickname: "Breeze".to_string(),
            altname: "".to_string(),
            tags: vec!["同事".to_string()],
        },
    ]
}

#[test]
fn confirm_locks_preview_and_post_confirm_altname_edit_does_not_affect_task() {
    let dir = tempdir().unwrap();
    let store = LocalStore::new(dir.path());
    let controller = BatchController::new();
    let bridge = MockBridge::new("示例账号", "acct-1");
    bridge.set_contacts(sample_contacts());

    let mut engine = BatchEngine::load(store, controller);
    engine.refresh_contacts(bridge.as_ref()).unwrap();

    let view = engine.snapshot_view();
    let r1 = view.recipients[0].row_id.clone();
    let r2 = view.recipients[1].row_id.clone();

    engine.update_altname(&r1, "xx".to_string()).unwrap();
    engine.update_altname(&r2, "李老师".to_string()).unwrap();
    engine.toggle_recipient(&r1, true).unwrap();
    engine.toggle_recipient(&r2, true).unwrap();
    engine.set_template("{altname}，新年快乐".to_string());

    engine.confirm_batch(bridge.as_ref()).unwrap();

    // Edit altname in contacts.json AFTER confirmation.
    engine.update_altname(&r1, "改动后的代称".to_string()).unwrap();
    engine.set_template("{altname}，改动后的模板".to_string());

    // Restart engine from disk to verify recovery uses locked text & requires resume confirm.
    drop(engine);
    let mut reloaded = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    let rv = reloaded.snapshot_view();
    assert!(rv.requires_resume_confirmation);
    assert_eq!(rv.active_task.as_ref().unwrap().recipients[0].message, "xx，新年快乐");

    // Resume without confirmation must fail.
    assert!(reloaded.run_active_batch(bridge.as_ref(), false, |_| {}).is_err());
    assert!(bridge.sent_calls().is_empty());

    // Resume with confirmation sends the locked preview text verbatim.
    let done = reloaded.run_active_batch(bridge.as_ref(), true, |_| {}).unwrap();
    let sent = bridge.sent_calls();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].message, "xx，新年快乐");
    assert_eq!(sent[1].message, "李老师，新年快乐");
    assert_eq!(done.active_task_summary.unwrap().submitted, 2);

    // Clear task preserves contacts.json altnames.
    reloaded.clear_task().unwrap();
    assert!(!dir.path().join("task.json").exists());
    assert!(dir.path().join("contacts.json").exists());
    let contacts_raw = fs::read_to_string(dir.path().join("contacts.json")).unwrap();
    assert!(contacts_raw.contains("改动后的代称"));
}

#[test]
fn sending_written_to_disk_before_bridge_call_and_restart_turns_sending_into_unknown() {
    let dir = tempdir().unwrap();
    let task_path = dir.path().join("task.json");
    let bridge = MockBridge::new("示例账号", "acct-1");
    bridge.set_contacts(sample_contacts());

    let observed_status = Arc::new(Mutex::new(None));
    let observed_clone = Arc::clone(&observed_status);
    let task_path_clone = task_path.clone();
    *bridge.on_send.lock().unwrap() = Some(Box::new(move |_| {
        let raw = fs::read_to_string(&task_path_clone).unwrap();
        let disk_task: TaskSnapshot = serde_json::from_str(&raw).unwrap();
        *observed_clone.lock().unwrap() = Some(disk_task.recipients[0].status);
    }));

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    let view = engine.snapshot_view();
    let r1 = view.recipients[0].row_id.clone();
    engine.update_altname(&r1, "xx".to_string()).unwrap();
    engine.toggle_recipient(&r1, true).unwrap();
    engine.set_template("{altname}，新年快乐".to_string());
    engine.confirm_batch(bridge.as_ref()).unwrap();

    // Simulate timeout returning Unknown (single recipient -> no pending left -> Completed).
    bridge.set_script(vec![BridgeSendOutcome::Unknown {
        reason: "调用超时".to_string(),
    }]);
    let after = engine.run_active_batch(bridge.as_ref(), false, |_| {}).unwrap();
    assert_eq!(*observed_status.lock().unwrap(), Some(TaskItemStatus::Sending));
    assert_eq!(after.active_task.as_ref().unwrap().recipients[0].status, TaskItemStatus::Unknown);
    assert_eq!(after.active_task.as_ref().unwrap().effective_state(), BatchState::Completed);

    // Must refuse to overwrite a task containing an unreviewed `Unknown` item.
    assert!(engine.confirm_batch(bridge.as_ref()).is_err());

    // Manually simulate crash leaving item 0 in `sending` and item 1 in `pending`.
    let crashed_task = TaskSnapshot {
        version: 1,
        account: "示例账号".to_string(),
        account_id: Some("acct-1".to_string()),
        template: "{altname}，新年快乐".to_string(),
        recipients: vec![
            wechat_tool_core::TaskRecipient {
                kind: RecipientKind::Friend,
                id: "c1".to_string(),
                name: "张三".to_string(),
                altname: "xx".to_string(),
                message: "xx，新年快乐".to_string(),
                status: TaskItemStatus::Sending,
                reason: None,
            },
            wechat_tool_core::TaskRecipient {
                kind: RecipientKind::Friend,
                id: "c2".to_string(),
                name: "李四".to_string(),
                altname: "李老师".to_string(),
                message: "李老师，新年快乐".to_string(),
                status: TaskItemStatus::Pending,
                reason: None,
            },
        ],
        batch_state: Some(BatchState::Running),
        pause_reason: None,
        updated_at: None,
    };
    fs::write(&task_path, serde_json::to_string_pretty(&crashed_task).unwrap()).unwrap();

    let mut restarted = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    let rv = restarted.snapshot_view();
    assert_eq!(rv.active_task.as_ref().unwrap().recipients[0].status, TaskItemStatus::Unknown);
    assert_eq!(rv.active_task.as_ref().unwrap().recipients[1].status, TaskItemStatus::Pending);
    assert!(rv.requires_resume_confirmation);

    // Resuming sends ONLY item 1 (pending) and NEVER retries item 0 (unknown).
    bridge.sent.lock().unwrap().clear();
    let resumed = restarted.run_active_batch(bridge.as_ref(), true, |_| {}).unwrap();
    let sent = bridge.sent_calls();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].target_id, "c2");
    assert_eq!(resumed.active_task.as_ref().unwrap().recipients[0].status, TaskItemStatus::Unknown);
    assert_eq!(resumed.active_task.as_ref().unwrap().recipients[1].status, TaskItemStatus::Submitted);
}

#[test]
fn pause_stop_account_switch_and_duplicate_run_rejected() {
    let dir = tempdir().unwrap();
    let controller = BatchController::new();
    let bridge = MockBridge::new("账号A", "acct-a");
    bridge.set_contacts(sample_contacts());

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), Arc::clone(&controller));
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    let view = engine.snapshot_view();
    let r1 = view.recipients[0].row_id.clone();
    let r2 = view.recipients[1].row_id.clone();
    engine.update_altname(&r1, "A".to_string()).unwrap();
    engine.update_altname(&r2, "B".to_string()).unwrap();
    engine.toggle_recipient(&r1, true).unwrap();
    engine.toggle_recipient(&r2, true).unwrap();
    engine.set_template("{altname}你好".to_string());
    engine.confirm_batch(bridge.as_ref()).unwrap();

    // Duplicate launch rejection while controller is already marked running.
    assert!(controller.try_begin_run());
    assert!(engine.run_active_batch(bridge.as_ref(), false, |_| {}).is_err());
    controller.end_run();

    // Request pause right after first item finishes.
    let ctl_clone = Arc::clone(&controller);
    *bridge.on_send.lock().unwrap() = Some(Box::new(move |_| {
        ctl_clone.request_pause();
    }));
    let paused = engine.run_active_batch(bridge.as_ref(), false, |_| {}).unwrap();
    assert_eq!(bridge.sent_calls().len(), 1);
    assert_eq!(paused.active_task.as_ref().unwrap().effective_state(), BatchState::Paused);
    assert_eq!(paused.active_task.as_ref().unwrap().recipients[0].status, TaskItemStatus::Submitted);
    assert_eq!(paused.active_task.as_ref().unwrap().recipients[1].status, TaskItemStatus::Pending);

    // Account switch blocks resuming.
    bridge.set_account(AccountStatus {
        logged_in: true,
        account: Some("账号B".to_string()),
        account_id: Some("acct-b".to_string()),
        desktop_locked: false,
        detail: None,
    });
    *bridge.on_send.lock().unwrap() = None;
    assert!(engine.run_active_batch(bridge.as_ref(), true, |_| {}).is_err());
    assert_eq!(bridge.sent_calls().len(), 1);

    // Stopping marks remaining pending as Stopped while keeping submitted intact.
    let stopped = engine.request_stop().unwrap();
    assert_eq!(stopped.active_task.as_ref().unwrap().recipients[0].status, TaskItemStatus::Submitted);
    assert_eq!(stopped.active_task.as_ref().unwrap().recipients[1].status, TaskItemStatus::Stopped);
    assert_eq!(stopped.active_task.as_ref().unwrap().effective_state(), BatchState::Stopped);
}

#[test]
fn corrupted_and_unknown_version_files_are_preserved_untouched() {
    let dir = tempdir().unwrap();
    let contacts_path = dir.path().join("contacts.json");
    let task_path = dir.path().join("task.json");

    fs::write(&contacts_path, "{broken json").unwrap();
    fs::write(&task_path, r#"{"version": 99, "account": "a", "template": "x", "recipients": []}"#).unwrap();

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    let view = engine.snapshot_view();
    assert_eq!(view.warnings.len(), 2);

    // Clearing task must refuse to delete unknown-version task.json.
    assert!(engine.clear_task().is_err());
    assert_eq!(fs::read_to_string(&contacts_path).unwrap(), "{broken json");
    assert!(fs::read_to_string(&task_path).unwrap().contains("\"version\": 99"));

    // Refreshing contacts must refuse to overwrite corrupted contacts.json.
    let bridge = MockBridge::new("账号A", "acct-a");
    bridge.set_contacts(sample_contacts());
    assert!(engine.refresh_contacts(bridge.as_ref()).is_err());
    assert_eq!(fs::read_to_string(&contacts_path).unwrap(), "{broken json");
}

#[test]
fn switching_accounts_never_leaks_altnames() {
    let dir = tempdir().unwrap();
    let bridge = MockBridge::new("账号A", "acct-a");
    bridge.set_contacts(sample_contacts());

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    let r1 = engine.snapshot_view().recipients[0].row_id.clone();
    engine.update_altname(&r1, "A专属代称".to_string()).unwrap();

    // Switch to account B which has the same contact ID `c1`!
    bridge.set_account(AccountStatus {
        logged_in: true,
        account: Some("账号B".to_string()),
        account_id: Some("acct-b".to_string()),
        desktop_locked: false,
        detail: None,
    });
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    let b_view = engine.snapshot_view();
    assert_eq!(b_view.recipients[0].altname, "");
}

#[test]
fn plan_example_task_json_deserializes_directly() {
    let dir = tempdir().unwrap();
    let example = r#"{
  "version": 1,
  "account": "示例账号",
  "template": "{altname}，新年快乐",
  "recipients": [
    { "kind": "friend", "id": "example-1", "name": "张三", "altname": "xx", "message": "xx，新年快乐", "status": "pending" },
    { "kind": "friend", "id": "example-2", "name": "李四", "altname": "李老师", "message": "李老师，新年快乐", "status": "pending" }
  ]
}"#;
    fs::write(dir.path().join("task.json"), example).unwrap();

    let engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    let view = engine.snapshot_view();
    assert!(view.warnings.is_empty());
    assert!(view.requires_resume_confirmation);
    assert_eq!(view.active_task.as_ref().unwrap().recipients.len(), 2);
}

#[test]
fn write_failure_before_send_pauses_immediately_without_calling_bridge() {
    let dir = tempdir().unwrap();
    let bridge = MockBridge::new("账号A", "acct-a");
    bridge.set_contacts(sample_contacts());

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    let r1 = engine.snapshot_view().recipients[0].row_id.clone();
    engine.update_altname(&r1, "张哥".to_string()).unwrap();
    engine.toggle_recipient(&r1, true).unwrap();
    engine.set_template("{altname}你好".to_string());
    engine.confirm_batch(bridge.as_ref()).unwrap();

    // Force `save_task` to fail by replacing `task.json` with a directory or removing write perms.
    let task_path = dir.path().join("task.json");
    fs::remove_file(&task_path).unwrap();
    fs::create_dir(&task_path).unwrap();

    let err = engine.run_active_batch(bridge.as_ref(), false, |_| {});
    assert!(err.is_err());
    assert!(bridge.sent_calls().is_empty());
}

#[test]
fn mid_batch_account_switch_clears_old_drafts_and_requires_resume_confirm() {
    let dir = tempdir().unwrap();
    let bridge = MockBridge::new("账号A", "acct-a");
    bridge.set_contacts(sample_contacts());

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    let view = engine.snapshot_view();
    let r1 = view.recipients[0].row_id.clone();
    let r2 = view.recipients[1].row_id.clone();
    engine.update_altname(&r1, "A专属".to_string()).unwrap();
    engine.update_altname(&r2, "A专属2".to_string()).unwrap();
    engine.toggle_recipient(&r1, true).unwrap();
    engine.toggle_recipient(&r2, true).unwrap();
    engine.set_template("{altname}你好".to_string());
    engine.confirm_batch(bridge.as_ref()).unwrap();

    // Switch to Account B right after item 0 sends.
    let bridge_clone = Arc::clone(&bridge);
    *bridge.on_send.lock().unwrap() = Some(Box::new(move |_| {
        bridge_clone.set_account(AccountStatus {
            logged_in: true,
            account: Some("账号B".to_string()),
            account_id: Some("acct-b".to_string()),
            desktop_locked: false,
            detail: None,
        });
    }));

    let paused = engine.run_active_batch(bridge.as_ref(), false, |_| {}).unwrap();
    assert_eq!(paused.active_task.as_ref().unwrap().effective_state(), BatchState::Paused);
    assert!(paused.requires_resume_confirmation);
    // Account A's drafts MUST NOT remain visible under Account B!
    assert!(paused.recipients.is_empty());

    // Switching back to Account A still requires resume confirmation before continuing.
    *bridge.on_send.lock().unwrap() = None;
    bridge.set_account(AccountStatus {
        logged_in: true,
        account: Some("账号A".to_string()),
        account_id: Some("acct-a".to_string()),
        desktop_locked: false,
        detail: None,
    });
    assert!(engine.run_active_batch(bridge.as_ref(), false, |_| {}).is_err());
    let resumed = engine.run_active_batch(bridge.as_ref(), true, |_| {}).unwrap();
    assert_eq!(resumed.active_task_summary.unwrap().submitted, 2);
}

#[test]
fn late_stop_before_finalize_run_marks_remaining_stopped() {
    let dir = tempdir().unwrap();
    let controller = BatchController::new();
    let bridge = MockBridge::new("账号A", "acct-a");
    bridge.set_contacts(sample_contacts());

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), Arc::clone(&controller));
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    let view = engine.snapshot_view();
    let r1 = view.recipients[0].row_id.clone();
    let r2 = view.recipients[1].row_id.clone();
    engine.update_altname(&r1, "A".to_string()).unwrap();
    engine.update_altname(&r2, "B".to_string()).unwrap();
    engine.toggle_recipient(&r1, true).unwrap();
    engine.toggle_recipient(&r2, true).unwrap();
    engine.set_template("{altname}你好".to_string());
    engine.confirm_batch(bridge.as_ref()).unwrap();

    // Simulate item 0 timing out (Unknown, should_continue=false) while user clicks Stop right
    // before `finalize_run` releases the running lock.
    assert!(controller.try_begin_run());
    engine.begin_run(bridge.as_ref(), false).unwrap();
    let step = engine.prepare_next_send(bridge.as_ref()).unwrap();
    let wechat_tool_core::NextSendStep::Send(prepared) = step else {
        panic!("expected Send");
    };
    let (_, should_continue) = engine
        .commit_send_outcome(
            prepared.index,
            BridgeSendOutcome::Unknown {
                reason: "超时".to_string(),
            },
        )
        .unwrap();
    assert!(!should_continue);

    // Late Stop arrives before finalize_run!
    controller.request_stop();
    let finalized = engine.finalize_run();
    assert!(!finalized.is_running);
    assert_eq!(finalized.active_task.as_ref().unwrap().recipients[0].status, TaskItemStatus::Unknown);
    assert_eq!(finalized.active_task.as_ref().unwrap().recipients[1].status, TaskItemStatus::Stopped);
    assert_eq!(finalized.active_task.as_ref().unwrap().effective_state(), BatchState::Stopped);
}

#[test]
fn paste_group_can_be_confirmed_preserved_on_refresh_and_transactional_writes_rollback() {
    let dir = tempdir().unwrap();
    let bridge = MockBridge::new("账号A", "acct-a");
    bridge.set_contacts(sample_contacts());

    let mut engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    engine.refresh_contacts(bridge.as_ref()).unwrap();

    // Paste a group chat and a remark that collides with existing friend.
    engine.import_paste("群:项目群\t项目组").unwrap();
    let v1 = engine.snapshot_view();
    let group_row = v1
        .recipients
        .iter()
        .find(|r| r.kind == RecipientKind::Group && r.remark == "项目群")
        .unwrap()
        .row_id
        .clone();
    engine.toggle_recipient(&group_row, true).unwrap();
    engine.set_template("{altname}好".to_string());

    // Blocked until user explicitly confirms target.
    assert!(!engine.snapshot_view().preview.can_confirm);
    engine.confirm_recipient_target(&group_row).unwrap();
    assert!(engine.snapshot_view().preview.can_confirm);

    // Refreshing contacts on the SAME account preserves the pasted group row.
    engine.refresh_contacts(bridge.as_ref()).unwrap();
    assert!(engine
        .snapshot_view()
        .recipients
        .iter()
        .any(|r| r.kind == RecipientKind::Group && r.remark == "项目群" && r.target_confirmed));

    // Transactional rollback: if contacts.json write fails, in-memory altname stays unchanged.
    let contacts_path = dir.path().join("contacts.json");
    let before_view = engine.snapshot_view();
    let friend_row = before_view
        .recipients
        .iter()
        .find(|r| r.id == "c1")
        .unwrap()
        .row_id
        .clone();
    fs::remove_file(&contacts_path).unwrap();
    fs::create_dir(&contacts_path).unwrap();
    assert!(engine.update_altname(&friend_row, "不应残留".to_string()).is_err());
    let after_fail = engine.snapshot_view();
    let c1_after = after_fail.recipients.iter().find(|r| r.id == "c1").unwrap();
    assert_eq!(c1_after.altname, "");
}

#[test]
fn crash_recovery_with_only_sending_item_marks_completed_not_paused() {
    let dir = tempdir().unwrap();
    let crashed = TaskSnapshot {
        version: 1,
        account: "账号A".to_string(),
        account_id: Some("acct-a".to_string()),
        template: "hi".to_string(),
        recipients: vec![wechat_tool_core::TaskRecipient {
            kind: RecipientKind::Friend,
            id: "c1".to_string(),
            name: "张三".to_string(),
            altname: "".to_string(),
            message: "hi".to_string(),
            status: TaskItemStatus::Sending,
            reason: None,
        }],
        batch_state: Some(BatchState::Running),
        pause_reason: None,
        updated_at: None,
    };
    fs::write(dir.path().join("task.json"), serde_json::to_string_pretty(&crashed).unwrap()).unwrap();

    let engine = BatchEngine::load(LocalStore::new(dir.path()), BatchController::new());
    let view = engine.snapshot_view();
    let task = view.active_task.unwrap();
    assert_eq!(task.recipients[0].status, TaskItemStatus::Unknown);
    assert_eq!(task.effective_state(), BatchState::Completed);
    assert!(!view.requires_resume_confirmation);
}
