use wechat_tool_core::{
    build_preview,
    import::{merge_candidates, merge_refreshed_contacts, parse_import_json, parse_paste_list},
    render_message, ContactRecord, DraftRecipient, PreviewIssue, RecipientKind, RecipientSource,
    MAX_MESSAGE_CHARS,
};

fn make_row(
    row_id: &str,
    kind: RecipientKind,
    id: &str,
    verified: bool,
    remark: &str,
    nickname: &str,
    altname: &str,
    selected: bool,
) -> DraftRecipient {
    DraftRecipient {
        row_id: row_id.to_string(),
        kind,
        id: id.to_string(),
        identity_verified: verified,
        target_confirmed: verified,
        remark: remark.to_string(),
        nickname: nickname.to_string(),
        altname: altname.to_string(),
        tags: Vec::new(),
        selected,
        ambiguous_reason: None,
        source: RecipientSource::Wechat,
    }
}

#[test]
fn plan_table_preview_matches_spec() {
    let rows = vec![
        make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "阳光", "xx", true),
        make_row("r2", RecipientKind::Friend, "id-2", true, "李四", "Breeze", "李老师", true),
        make_row("r3", RecipientKind::Friend, "id-3", true, "王五", "Terry", "", true),
    ];
    let preview = build_preview(&rows, "{altname}，新年快乐", &[]);
    assert!(preview.uses_altname);
    assert!(!preview.can_confirm);
    assert_eq!(preview.selected_count, 3);
    assert_eq!(preview.ready_count, 2);

    assert_eq!(preview.rows[0].rendered_message.as_deref(), Some("xx，新年快乐"));
    assert_eq!(preview.rows[1].rendered_message.as_deref(), Some("李老师，新年快乐"));
    assert!(preview.rows[2].highlight_missing_altname);
    assert_eq!(preview.rows[2].issue, Some(PreviewIssue::MissingAltname));
    assert_eq!(preview.rows[2].rendered_message, None);

    // Unchecking 王五 allows confirmation without falling back to nickname or remark.
    let mut fixed = rows;
    fixed[2].selected = false;
    let preview_ok = build_preview(&fixed, "{altname}，新年快乐", &[]);
    assert!(preview_ok.can_confirm);
    assert_eq!(preview_ok.ready_count, 2);
    assert_eq!(preview_ok.excluded_count, 1);
}

#[test]
fn single_pass_literal_replacement_and_repeated_placeholder() {
    // Repeated placeholders are replaced once each.
    assert_eq!(
        render_message("{altname}你好，{altname}！", "  李老师  "),
        "李老师你好，李老师！"
    );
    // An altname containing `{altname}` must NOT be recursively expanded.
    assert_eq!(render_message("Hi {altname}!", "{altname}"), "Hi {altname}!");
    // No placeholder keeps original template verbatim even with empty altname.
    assert_eq!(render_message("新年快乐！\n🎉", ""), "新年快乐！\n🎉");
}

#[test]
fn template_without_placeholder_allows_empty_altname() {
    let rows = vec![
        make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "阳光", "", true),
        make_row("r2", RecipientKind::Friend, "id-2", true, "李四", "Breeze", "", true),
    ];
    let preview = build_preview(&rows, "大家新年快乐！", &[]);
    assert!(!preview.uses_altname);
    assert!(preview.can_confirm);
    assert_eq!(preview.rows[0].rendered_message.as_deref(), Some("大家新年快乐！"));
    assert_eq!(preview.rows[1].rendered_message.as_deref(), Some("大家新年快乐！"));
}

#[test]
fn blank_altname_and_whitespace_only_message_rejected() {
    let rows = vec![
        make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "阳光", "   \t  ", true),
    ];
    let p1 = build_preview(&rows, "{altname}，你好", &[]);
    assert!(!p1.can_confirm);
    assert_eq!(p1.rows[0].issue, Some(PreviewIssue::MissingAltname));

    let rows_empty_template = vec![
        make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "阳光", "张哥", true),
    ];
    let p2 = build_preview(&rows_empty_template, "   \n  ", &[]);
    assert!(!p2.can_confirm);
    assert_eq!(p2.rows[0].issue, Some(PreviewIssue::EmptyMessage));
}

#[test]
fn unicode_scalar_limit_1999_boundary_with_emoji_and_cjk() {
    let prefix = "祝你";
    let emoji = "🎉"; // 1 Unicode scalar value, 4 UTF-8 bytes, 2 UTF-16 code units
    let exact_1999 = format!("{}{}", prefix, emoji.repeat(MAX_MESSAGE_CHARS - prefix.chars().count()));
    assert_eq!(exact_1999.chars().count(), 1999);

    let rows = vec![make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "", "x", true)];
    let ok_preview = build_preview(&rows, &exact_1999, &[]);
    assert!(ok_preview.can_confirm);
    assert_eq!(ok_preview.rows[0].char_count, 1999);

    // Expanding `{altname}` pushes 1999 -> 2000 and must be rejected.
    let template = format!("{}{}", "{altname}", "你".repeat(1998));
    let rows_overflow = vec![make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "", "李四", true)];
    let err_preview = build_preview(&rows_overflow, &template, &[]);
    assert!(!err_preview.can_confirm);
    assert!(matches!(
        err_preview.rows[0].issue,
        Some(PreviewIssue::MessageTooLong { length: 2000, limit: 1999 })
    ));
}

#[test]
fn duplicate_selected_names_and_same_altname_rules() {
    // Different friends MAY share the exact same altname.
    let shared_alt = vec![
        make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "", "老师", true),
        make_row("r2", RecipientKind::Friend, "id-2", true, "李四", "", "老师", true),
    ];
    assert!(build_preview(&shared_alt, "{altname}好", &[]).can_confirm);

    // Two friends with identical remark name must be blocked EVEN IF only one is selected,
    // because WeChat UI search locates conversations by display name.
    let dup_name_one_selected = vec![
        make_row("r1", RecipientKind::Friend, "id-1", true, "张三", "", "老张", true),
        make_row("r2", RecipientKind::Friend, "id-2", true, "张三", "", "小张", false),
    ];
    let p_one = build_preview(&dup_name_one_selected, "{altname}好", &[]);
    assert!(!p_one.can_confirm);
    assert_eq!(p_one.rows[0].issue, Some(PreviewIssue::DuplicateNameConflict));

    // Friend and group sharing the same name must also be blocked even when only one is selected.
    let friend_vs_group = vec![
        make_row("r1", RecipientKind::Friend, "id-1", true, "产品部", "", "产品同学", true),
        make_row("r2", RecipientKind::Group, "g-1", true, "产品部", "", "大家", false),
    ];
    let p_fg = build_preview(&friend_vs_group, "{altname}好", &[]);
    assert!(!p_fg.can_confirm);
    assert_eq!(p_fg.rows[0].issue, Some(PreviewIssue::DuplicateNameConflict));
}

#[test]
fn external_json_cannot_spoof_identity_verified() {
    let raw = r#"[{"kind": "friend", "id": "spoofed-id", "identity_verified": true, "name": "陌生人", "altname": "测试"}]"#;
    let parsed = parse_import_json(raw).unwrap();
    assert!(!parsed.candidates[0].identity_verified);

    let mut seq = 0usize;
    let report = merge_candidates(&[], &[], parsed.candidates, |p| {
        seq += 1;
        format!("{p}-{seq}")
    });
    assert!(!report.recipients[0].identity_verified);
    assert!(!report.recipients[0].target_confirmed);
}

#[test]
fn refresh_contacts_preserves_only_uniquely_verified_ids_and_never_uses_order_or_name() {
    let old = vec![
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "wx-1".to_string(),
            identity_verified: true,
            remark: "张三".to_string(),
            nickname: "阳光".to_string(),
            altname: "张总".to_string(),
            tags: vec![],
        },
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "wx-old".to_string(),
            identity_verified: true,
            remark: "王五".to_string(),
            nickname: "Terry".to_string(),
            altname: "老王".to_string(),
            tags: vec![],
        },
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "dup-id".to_string(),
            identity_verified: true,
            remark: "赵六".to_string(),
            nickname: "".to_string(),
            altname: "赵哥".to_string(),
            tags: vec![],
        },
    ];

    // Reordered list: wx-1 moved to second, remark changed; wx-old missing while another friend
    // took remark "王五" and nickname "Terry" with a NEW id; dup-id appears twice.
    let refreshed = vec![
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "wx-new-wang".to_string(),
            identity_verified: true,
            remark: "王五".to_string(),
            nickname: "Terry".to_string(),
            altname: "".to_string(),
            tags: vec![],
        },
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "wx-1".to_string(),
            identity_verified: true,
            remark: "张三-新备注".to_string(),
            nickname: "阳光".to_string(),
            altname: "".to_string(),
            tags: vec![],
        },
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "dup-id".to_string(),
            identity_verified: true,
            remark: "赵六A".to_string(),
            nickname: "".to_string(),
            altname: "".to_string(),
            tags: vec![],
        },
        ContactRecord {
            kind: RecipientKind::Friend,
            id: "dup-id".to_string(),
            identity_verified: true,
            remark: "赵六B".to_string(),
            nickname: "".to_string(),
            altname: "".to_string(),
            tags: vec![],
        },
    ];

    let result = merge_refreshed_contacts(&old, &[], refreshed);
    assert_eq!(result.retained_altnames, 1);
    assert_eq!(result.contacts[0].altname, ""); // must NOT inherit "老王" by remark/nickname/position
    assert_eq!(result.contacts[1].altname, "张总"); // preserved strictly by unique id wx-1
    assert_eq!(result.contacts[2].altname, ""); // duplicate id rejected
    assert_eq!(result.contacts[3].altname, "");
    assert_eq!(result.pending_review.len(), 2);
    assert!(result.pending_review.iter().any(|p| p.original_id == "wx-old" && p.altname == "老王"));
    assert!(result.pending_review.iter().any(|p| p.original_id == "dup-id" && p.altname == "赵哥"));
}

#[test]
fn import_json_ignores_state_fields_and_rejects_unknown_fields() {
    let raw = r#"{
        "version": 1,
        "account": "示例账号",
        "template": "ignore me",
        "recipients": [
            { "kind": "friend", "id": "f1", "name": "张三", "altname": "xx", "message": "旧文本", "status": "submitted" },
            { "kind": "group", "id": "g1", "name": "项目群", "tags": ["工作"] }
        ]
    }"#;
    let parsed = parse_import_json(raw).expect("valid import json");
    assert_eq!(parsed.ignored_state_fields_count, 2);
    assert_eq!(parsed.candidates.len(), 2);
    assert_eq!(parsed.candidates[0].altname, "xx");
    assert_eq!(parsed.candidates[1].kind, RecipientKind::Group);

    let malicious = r#"[{"kind": "friend", "id": "f1", "name": "张三", "command": "rm -rf /"}]"#;
    assert!(parse_import_json(malicious).is_err());
}

#[test]
fn import_dedup_and_conflict_rules() {
    let mut seq = 0usize;
    let mut next_id = |prefix: &str| {
        seq += 1;
        format!("{}-{}", prefix, seq)
    };

    let existing = vec![
        make_row("r1", RecipientKind::Friend, "f1", true, "张三", "", "老张", false),
    ];

    // Same verified id + identical altname merges cleanly; different altname conflicts without overwrite.
    let same_ok = parse_import_json(r#"[{"kind":"friend","id":"f1","name":"张三","altname":"老张"}]"#).unwrap();
    let r_ok = merge_candidates(&existing, &[], same_ok.candidates, &mut next_id);
    assert_eq!(r_ok.merged_duplicates, 1);
    assert_eq!(r_ok.conflicts.len(), 0);
    assert_eq!(r_ok.recipients.len(), 1);
    assert_eq!(r_ok.recipients[0].altname, "老张");

    let conflict_json = parse_import_json(r#"[{"kind":"friend","id":"f1","name":"张三","altname":"张总"}]"#).unwrap();
    let r_conf = merge_candidates(&existing, &[], conflict_json.candidates, &mut next_id);
    assert_eq!(r_conf.conflicts.len(), 1);
    assert_eq!(r_conf.recipients[0].altname, "老张"); // existing preserved!

    // Paste list marks groups explicitly and does not auto-merge unverified duplicate names.
    let pasted = parse_paste_list("张三\n群:张三\n群聊:项目组\t项目组");
    let r_paste = merge_candidates(&existing, &[], pasted, &mut next_id);
    assert!(r_paste.conflicts.len() >= 2);
    assert!(r_paste.recipients.iter().any(|r| r.kind == RecipientKind::Group && r.remark == "项目组" && r.altname == "项目组"));
}
