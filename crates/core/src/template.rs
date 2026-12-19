use std::collections::{HashMap, HashSet};

use crate::models::{
    BatchPreview, DraftRecipient, PendingConflict, PreviewIssue, RecipientKind,
    RecipientPreviewRow,
};

pub const ALTNAME_PLACEHOLDER: &str = "{altname}";
pub const MAX_MESSAGE_CHARS: usize = 1999;

/// Returns true if the template contains the literal `{altname}` placeholder.
pub fn template_uses_altname(template: &str) -> bool {
    template.contains(ALTNAME_PLACEHOLDER)
}

/// Performs a single-pass literal replacement of every `{altname}` with the trimmed `altname`.
///
/// Using `str::replace` scans `template` once from left to right and copies `trimmed` verbatim,
/// so even if `trimmed` itself contains `{altname}`, it will never be recursively expanded.
pub fn render_message(template: &str, altname: &str) -> String {
    if !template_uses_altname(template) {
        return template.to_string();
    }
    let trimmed = altname.trim();
    template.replace(ALTNAME_PLACEHOLDER, trimmed)
}

/// Validates a rendered message against whitespace-only and Unicode scalar value length rules.
pub fn validate_rendered_message(rendered: &str) -> Result<usize, PreviewIssue> {
    if rendered.trim().is_empty() {
        return Err(PreviewIssue::EmptyMessage);
    }
    let length = rendered.chars().count();
    if length > MAX_MESSAGE_CHARS {
        return Err(PreviewIssue::MessageTooLong {
            length,
            limit: MAX_MESSAGE_CHARS,
        });
    }
    Ok(length)
}

/// Computes all duplicate or cross-kind display-name collisions across the FULL recipient list
/// (not just selected rows), because WeChat UI search locates conversations by display name.
pub fn find_duplicate_name_reasons(recipients: &[DraftRecipient]) -> HashMap<String, String> {
    let mut name_to_rows: HashMap<String, Vec<RecipientKind>> = HashMap::new();
    for row in recipients {
        let name = row.target_name().trim().to_string();
        if !name.is_empty() {
            name_to_rows.entry(name).or_default().push(row.kind);
        }
    }
    let mut reasons = HashMap::new();
    for (name, kinds) in name_to_rows {
        if kinds.len() <= 1 {
            continue;
        }
        let unique_kinds: HashSet<RecipientKind> = kinds.into_iter().collect();
        let reason = if unique_kinds.len() > 1 {
            format!("「{}」在名单中同时存在好友与群聊，请核对避免误发", name)
        } else {
            format!("名单中存在多个名为「{}」的会话，请核对唯一标识", name)
        };
        reasons.insert(name, reason);
    }
    reasons
}

/// Builds a live preview for every row in `recipients`, enforcing all plan validation rules:
/// - No fallback to nickname or remark when `{altname}` is used and `altname` is empty/whitespace.
/// - Single-pass literal replacement.
/// - Whitespace-only rendered message rejected.
/// - Rendered message > 1999 Unicode scalar values rejected.
/// - Unconfirmed imported/pasted targets, ambiguous targets, unresolved conflicts, and
///   full-list duplicate display names (including friend/group name clashes) rejected.
pub fn build_preview(
    recipients: &[DraftRecipient],
    template: &str,
    conflicts: &[PendingConflict],
) -> BatchPreview {
    let uses_altname = template_uses_altname(template);
    let template_empty = template.trim().is_empty();
    let duplicate_name_reasons = find_duplicate_name_reasons(recipients);

    let mut rows = Vec::with_capacity(recipients.len());
    let mut selected_count = 0usize;
    let mut ready_count = 0usize;
    let mut excluded_count = 0usize;
    let mut blocking_errors = Vec::new();

    for row in recipients {
        let trimmed_altname = row.altname.trim();
        let target_name = row.target_name().trim().to_string();
        let dup_reason = duplicate_name_reasons.get(&target_name).cloned();
        let needs_target_confirm = !row.identity_verified && !row.target_confirmed;

        if !row.selected {
            excluded_count += 1;
            let (rendered_message, char_count) = if !template_empty
                && (!uses_altname || !trimmed_altname.is_empty())
            {
                let msg = render_message(template, trimmed_altname);
                let len = msg.chars().count();
                (Some(msg), len)
            } else {
                (None, 0)
            };

            let (issue, issue_text, highlight_error) = if let Some(reason) = dup_reason {
                (
                    Some(PreviewIssue::DuplicateNameConflict),
                    Some(format!("未勾选（{}）", reason)),
                    false,
                )
            } else if needs_target_confirm {
                (
                    Some(PreviewIssue::UnverifiedIdentity),
                    Some("未勾选（未通过通讯录核实，发送前需核对确认）".to_string()),
                    false,
                )
            } else {
                (
                    Some(PreviewIssue::Unchecked),
                    Some(PreviewIssue::Unchecked.label_zh()),
                    false,
                )
            };

            rows.push(RecipientPreviewRow {
                row_id: row.row_id.clone(),
                kind: row.kind,
                id: row.id.clone(),
                identity_verified: row.identity_verified,
                target_confirmed: row.target_confirmed,
                remark: row.remark.clone(),
                nickname: row.nickname.clone(),
                altname: row.altname.clone(),
                tags: row.tags.clone(),
                selected: false,
                ready: false,
                highlight_missing_altname: false,
                highlight_error,
                rendered_message,
                char_count,
                issue,
                issue_text,
            });
            continue;
        }

        selected_count += 1;

        if let Some(reason) = dup_reason {
            rows.push(RecipientPreviewRow {
                row_id: row.row_id.clone(),
                kind: row.kind,
                id: row.id.clone(),
                identity_verified: row.identity_verified,
                target_confirmed: row.target_confirmed,
                remark: row.remark.clone(),
                nickname: row.nickname.clone(),
                altname: row.altname.clone(),
                tags: row.tags.clone(),
                selected: true,
                ready: false,
                highlight_missing_altname: uses_altname && trimmed_altname.is_empty(),
                highlight_error: true,
                rendered_message: None,
                char_count: 0,
                issue: Some(PreviewIssue::DuplicateNameConflict),
                issue_text: Some(reason),
            });
            continue;
        }

        if let Some(reason) = &row.ambiguous_reason {
            rows.push(RecipientPreviewRow {
                row_id: row.row_id.clone(),
                kind: row.kind,
                id: row.id.clone(),
                identity_verified: row.identity_verified,
                target_confirmed: row.target_confirmed,
                remark: row.remark.clone(),
                nickname: row.nickname.clone(),
                altname: row.altname.clone(),
                tags: row.tags.clone(),
                selected: true,
                ready: false,
                highlight_missing_altname: uses_altname && trimmed_altname.is_empty(),
                highlight_error: true,
                rendered_message: None,
                char_count: 0,
                issue: Some(PreviewIssue::AmbiguousTarget),
                issue_text: Some(reason.clone()),
            });
            continue;
        }

        if needs_target_confirm {
            let issue = PreviewIssue::UnverifiedIdentity;
            rows.push(RecipientPreviewRow {
                row_id: row.row_id.clone(),
                kind: row.kind,
                id: row.id.clone(),
                identity_verified: row.identity_verified,
                target_confirmed: row.target_confirmed,
                remark: row.remark.clone(),
                nickname: row.nickname.clone(),
                altname: row.altname.clone(),
                tags: row.tags.clone(),
                selected: true,
                ready: false,
                highlight_missing_altname: uses_altname && trimmed_altname.is_empty(),
                highlight_error: true,
                rendered_message: None,
                char_count: 0,
                issue: Some(issue),
                issue_text: Some("未通过微信通讯录核实，请人工核对目标并点击「核对确认」".to_string()),
            });
            continue;
        }

        if uses_altname && trimmed_altname.is_empty() {
            let issue = PreviewIssue::MissingAltname;
            let text = issue.label_zh();
            rows.push(RecipientPreviewRow {
                row_id: row.row_id.clone(),
                kind: row.kind,
                id: row.id.clone(),
                identity_verified: row.identity_verified,
                target_confirmed: row.target_confirmed,
                remark: row.remark.clone(),
                nickname: row.nickname.clone(),
                altname: row.altname.clone(),
                tags: row.tags.clone(),
                selected: true,
                ready: false,
                highlight_missing_altname: true,
                highlight_error: true,
                rendered_message: None,
                char_count: 0,
                issue: Some(issue),
                issue_text: Some(text),
            });
            continue;
        }

        let rendered = render_message(template, trimmed_altname);
        match validate_rendered_message(&rendered) {
            Ok(char_count) => {
                ready_count += 1;
                rows.push(RecipientPreviewRow {
                    row_id: row.row_id.clone(),
                    kind: row.kind,
                    id: row.id.clone(),
                    identity_verified: row.identity_verified,
                    target_confirmed: row.target_confirmed,
                    remark: row.remark.clone(),
                    nickname: row.nickname.clone(),
                    altname: row.altname.clone(),
                    tags: row.tags.clone(),
                    selected: true,
                    ready: true,
                    highlight_missing_altname: false,
                    highlight_error: false,
                    rendered_message: Some(rendered),
                    char_count,
                    issue: None,
                    issue_text: None,
                });
            }
            Err(issue) => {
                let char_count = rendered.chars().count();
                let text = issue.label_zh();
                rows.push(RecipientPreviewRow {
                    row_id: row.row_id.clone(),
                    kind: row.kind,
                    id: row.id.clone(),
                    identity_verified: row.identity_verified,
                    target_confirmed: row.target_confirmed,
                    remark: row.remark.clone(),
                    nickname: row.nickname.clone(),
                    altname: row.altname.clone(),
                    tags: row.tags.clone(),
                    selected: true,
                    ready: false,
                    highlight_missing_altname: false,
                    highlight_error: true,
                    rendered_message: Some(rendered),
                    char_count,
                    issue: Some(issue),
                    issue_text: Some(text),
                });
            }
        }
    }

    if template_empty {
        blocking_errors.push("消息模板不能为空或全空白".to_string());
    }
    if selected_count == 0 {
        blocking_errors.push("请至少勾选一位收件人".to_string());
    }
    if !conflicts.is_empty() {
        blocking_errors.push(format!(
            "仍有 {} 项导入或重名冲突待核对",
            conflicts.len()
        ));
    }

    let missing_count = rows
        .iter()
        .filter(|r| r.selected && matches!(r.issue, Some(PreviewIssue::MissingAltname)))
        .count();
    if missing_count > 0 {
        blocking_errors.push(format!(
            "有 {} 位已勾选收件人缺少代称，请补填或取消勾选",
            missing_count
        ));
    }

    let ambiguous_count = rows
        .iter()
        .filter(|r| {
            r.selected
                && matches!(
                    r.issue,
                    Some(PreviewIssue::AmbiguousTarget)
                        | Some(PreviewIssue::DuplicateNameConflict)
                        | Some(PreviewIssue::UnverifiedIdentity)
                )
        })
        .count();
    if ambiguous_count > 0 {
        blocking_errors.push(format!(
            "有 {} 位已勾选收件人存在重名或目标未核对，请先核对确认",
            ambiguous_count
        ));
    }

    let invalid_msg_count = rows
        .iter()
        .filter(|r| {
            r.selected
                && matches!(
                    r.issue,
                    Some(PreviewIssue::EmptyMessage) | Some(PreviewIssue::MessageTooLong { .. })
                )
        })
        .count();
    if invalid_msg_count > 0 {
        blocking_errors.push(format!(
            "有 {} 位已勾选收件人的最终消息为空或超过 {} 个字符",
            invalid_msg_count, MAX_MESSAGE_CHARS
        ));
    }

    let can_confirm =
        blocking_errors.is_empty() && selected_count > 0 && ready_count == selected_count;

    BatchPreview {
        uses_altname,
        template_empty,
        total_count: recipients.len(),
        selected_count,
        ready_count,
        excluded_count,
        blocking_errors,
        can_confirm,
        rows,
    }
}
