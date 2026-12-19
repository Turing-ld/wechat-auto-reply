use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use crate::models::{
    ConflictKind, ContactRecord, DraftRecipient, PendingConflict, RecipientKind, RecipientSource,
    UnmatchedAltname,
};

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("JSON 解析失败: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("导入 JSON 顶层必须是数组，或包含 recipients/contacts 数组字段的对象")]
    UnsupportedRootShape,
    #[error("第 {index} 项不是有效的对象")]
    InvalidItemShape { index: usize },
    #[error("第 {index} 项包含不允许的字段 `{field}`（仅允许联系人数据字段）")]
    ForbiddenField { index: usize, field: String },
    #[error("第 {index} 项的字段 `{field}` 格式不正确: {detail}")]
    InvalidFieldValue {
        index: usize,
        field: String,
        detail: String,
    },
    #[error("第 {index} 项缺少可用的名称（remark/name/nickname/id 至少一项非空）")]
    MissingName { index: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportCandidate {
    pub kind: RecipientKind,
    pub id: String,
    pub identity_verified: bool,
    pub remark: String,
    pub nickname: String,
    pub altname: String,
    pub tags: Vec<String>,
    pub source: RecipientSource,
}

impl ImportCandidate {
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportParseResult {
    pub candidates: Vec<ImportCandidate>,
    pub ignored_state_fields_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    pub recipients: Vec<DraftRecipient>,
    pub conflicts: Vec<PendingConflict>,
    pub merged_duplicates: usize,
    pub added_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshMergeResult {
    pub contacts: Vec<ContactRecord>,
    pub pending_review: Vec<UnmatchedAltname>,
    pub retained_altnames: usize,
}

const ALLOWED_DATA_FIELDS: &[&str] = &[
    "kind",
    "id",
    "identity_verified",
    "name",
    "remark",
    "nickname",
    "altname",
    "tag",
    "tags",
];

// Fields from exported task files or third-party lists that carry execution state:
// per PLAN.md, ignore imported send status and final text, then regenerate preview.
const IGNORED_STATE_FIELDS: &[&str] = &["status", "message", "reason", "result", "error"];

/// Parses pasted plain-text recipient names (one per line).
/// Groups must be explicitly marked using prefixes such as `群:`, `群：`, `群聊:`, `群聊：`,
/// `[群]`, or `group:`.
pub fn parse_paste_list(text: &str) -> Vec<ImportCandidate> {
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let (kind, rest) = if let Some(stripped) = strip_group_prefix(line) {
            (RecipientKind::Group, stripped.trim())
        } else {
            (RecipientKind::Friend, line)
        };
        if rest.is_empty() {
            continue;
        }
        // Optional `名称,代称` or `名称\t代称` is deliberately NOT guessed on comma
        // because WeChat remark names can contain commas. Tab separates remark and altname.
        let (remark, altname) = match rest.split_once('\t') {
            Some((left, right)) => (left.trim(), right.trim()),
            None => (rest, ""),
        };
        if remark.is_empty() {
            continue;
        }
        out.push(ImportCandidate {
            kind,
            id: String::new(),
            identity_verified: false,
            remark: remark.to_string(),
            nickname: String::new(),
            altname: altname.to_string(),
            tags: Vec::new(),
            source: RecipientSource::Paste,
        });
    }
    out
}

fn strip_group_prefix(line: &str) -> Option<&str> {
    for prefix in ["群聊:", "群聊：", "群:", "群：", "[群]", "group:", "GROUP:"] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Some(rest);
        }
    }
    None
}

/// Strictly parses imported JSON.
/// - Allows only known contact data fields.
/// - Explicitly ignores imported execution-state fields (`status`, `message`, `reason`, `result`, `error`).
/// - Rejects any other unknown field (e.g. `command`, `exec`, `script`).
pub fn parse_import_json(raw: &str) -> Result<ImportParseResult, ImportError> {
    let root: Value = serde_json::from_str(raw)?;
    let items = match root {
        Value::Array(arr) => arr,
        Value::Object(mut obj) => {
            // Allow task.json / contacts-like wrapper objects while rejecting unknown top-level keys.
            let mut extracted = None;
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "version" | "account" | "template" | "recipients" | "contacts"
                ) {
                    return Err(ImportError::ForbiddenField {
                        index: 0,
                        field: key.clone(),
                    });
                }
            }
            if let Some(Value::Array(arr)) = obj.remove("recipients") {
                extracted = Some(arr);
            } else if let Some(Value::Array(arr)) = obj.remove("contacts") {
                extracted = Some(arr);
            }
            extracted.ok_or(ImportError::UnsupportedRootShape)?
        }
        _ => return Err(ImportError::UnsupportedRootShape),
    };

    let mut result = ImportParseResult::default();
    for (idx, item) in items.into_iter().enumerate() {
        let index = idx + 1;
        let obj = match item {
            Value::Object(map) => map,
            _ => return Err(ImportError::InvalidItemShape { index }),
        };

        for key in obj.keys() {
            if IGNORED_STATE_FIELDS.contains(&key.as_str()) {
                result.ignored_state_fields_count += 1;
            } else if !ALLOWED_DATA_FIELDS.contains(&key.as_str()) {
                return Err(ImportError::ForbiddenField {
                    index,
                    field: key.clone(),
                });
            }
        }

        let kind = match obj.get("kind") {
            None | Some(Value::Null) => RecipientKind::Friend,
            Some(val) => serde_json::from_value::<RecipientKind>(val.clone()).map_err(|e| {
                ImportError::InvalidFieldValue {
                    index,
                    field: "kind".to_string(),
                    detail: e.to_string(),
                }
            })?,
        };

        let id = opt_string(&obj, "id", index)?;
        // Never trust `identity_verified` from untrusted external JSON; validate type only,
        // and require matching an already-verified WeChat contact during merge.
        if let Some(val) = obj.get("identity_verified") {
            if !val.is_null() && !val.is_boolean() {
                return Err(ImportError::InvalidFieldValue {
                    index,
                    field: "identity_verified".to_string(),
                    detail: "必须是布尔值".to_string(),
                });
            }
        }
        let identity_verified = false;

        let remark = {
            let r = opt_string(&obj, "remark", index)?;
            if !r.is_empty() {
                r
            } else {
                opt_string(&obj, "name", index)?
            }
        };
        let nickname = opt_string(&obj, "nickname", index)?;
        let altname = opt_string(&obj, "altname", index)?;
        let tags = parse_tags(&obj, index)?;

        if remark.trim().is_empty() && nickname.trim().is_empty() && id.trim().is_empty() {
            return Err(ImportError::MissingName { index });
        }

        result.candidates.push(ImportCandidate {
            kind,
            id: id.trim().to_string(),
            identity_verified,
            remark: remark.trim().to_string(),
            nickname: nickname.trim().to_string(),
            altname: altname.trim().to_string(),
            tags,
            source: RecipientSource::ImportJson,
        });
    }

    Ok(result)
}

fn opt_string(
    map: &serde_json::Map<String, Value>,
    field: &str,
    index: usize,
) -> Result<String, ImportError> {
    match map.get(field) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(ImportError::InvalidFieldValue {
            index,
            field: field.to_string(),
            detail: "必须是字符串".to_string(),
        }),
    }
}

fn parse_tags(
    map: &serde_json::Map<String, Value>,
    index: usize,
) -> Result<Vec<String>, ImportError> {
    let mut tags = Vec::new();
    if let Some(val) = map.get("tag") {
        match val {
            Value::Null => {}
            Value::String(s) => {
                let t = s.trim();
                if !t.is_empty() {
                    tags.push(t.to_string());
                }
            }
            _ => {
                return Err(ImportError::InvalidFieldValue {
                    index,
                    field: "tag".to_string(),
                    detail: "必须是字符串".to_string(),
                })
            }
        }
    }
    if let Some(val) = map.get("tags") {
        match val {
            Value::Null => {}
            Value::Array(_) => {
                let list: Vec<String> = Vec::<String>::deserialize(val).map_err(|e| {
                    ImportError::InvalidFieldValue {
                        index,
                        field: "tags".to_string(),
                        detail: e.to_string(),
                    }
                })?;
                for item in list {
                    let t = item.trim();
                    if !t.is_empty() && !tags.iter().any(|existing| existing == t) {
                        tags.push(t.to_string());
                    }
                }
            }
            Value::String(s) => {
                for part in s.split([',', '，']) {
                    let t = part.trim();
                    if !t.is_empty() && !tags.iter().any(|existing| existing == t) {
                        tags.push(t.to_string());
                    }
                }
            }
            _ => {
                return Err(ImportError::InvalidFieldValue {
                    index,
                    field: "tags".to_string(),
                    detail: "必须是字符串或字符串数组".to_string(),
                })
            }
        }
    }
    Ok(tags)
}

/// Merges imported candidates into the current draft list following PLAN.md rules:
/// - Merge ONLY when both rows have verified unique identities pointing to the exact same
///   `(kind, id)` conversation AND their altnames do not conflict.
/// - Never overwrite an existing non-empty `altname` automatically; report a conflict instead.
/// - Duplicate names without verified unique IDs, or friend/group sharing a name, stay unmerged
///   and produce a conflict / ambiguity marker for user review.
pub fn merge_candidates(
    existing: &[DraftRecipient],
    existing_conflicts: &[PendingConflict],
    candidates: Vec<ImportCandidate>,
    mut next_id: impl FnMut(&str) -> String,
) -> MergeReport {
    let mut recipients = existing.to_vec();
    let mut conflicts = existing_conflicts.to_vec();
    let mut merged_duplicates = 0usize;
    let mut added_count = 0usize;

    for cand in candidates {
        // 1. Exact conversation match against an ALREADY-VERIFIED WeChat contact in `recipients`:
        // same `(kind, id)` where the existing row is verified and candidate supplies the same non-empty id.
        let cand_id = cand.id.trim();
        if !cand_id.is_empty() {
            if let Some(pos) = recipients.iter().position(|r| {
                r.identity_verified && r.kind == cand.kind && r.id == cand_id
            }) {
                let row = &mut recipients[pos];
                let existing_alt = row.altname.trim().to_string();
                let incoming_alt = cand.altname.trim().to_string();

                if !incoming_alt.is_empty()
                    && !existing_alt.is_empty()
                    && existing_alt != incoming_alt
                {
                    conflicts.push(PendingConflict {
                        conflict_id: next_id("conflict"),
                        conflict_kind: ConflictKind::AltnameConflict,
                        target_row_id: Some(row.row_id.clone()),
                        candidate_kind: cand.kind,
                        candidate_id: cand.id,
                        candidate_remark: cand.remark,
                        candidate_nickname: cand.nickname,
                        candidate_tags: cand.tags,
                        existing_altname: existing_alt,
                        incoming_altname: incoming_alt,
                        reason: "同一会话的导入代称与现有代称冲突，请选择保留哪个".to_string(),
                    });
                } else {
                    // Existing altname is never overwritten; if existing is empty and incoming
                    // provides one, keep incoming. If equal (or incoming empty), merge cleanly.
                    if existing_alt.is_empty() && !incoming_alt.is_empty() {
                        row.altname = incoming_alt;
                    }
                    if row.remark.trim().is_empty() && !cand.remark.trim().is_empty() {
                        row.remark = cand.remark;
                    }
                    if row.nickname.trim().is_empty() && !cand.nickname.trim().is_empty() {
                        row.nickname = cand.nickname;
                    }
                    for tag in cand.tags {
                        if !row.tags.iter().any(|t| t == &tag) {
                            row.tags.push(tag);
                        }
                    }
                    merged_duplicates += 1;
                }
                continue;
            }
        }

        // 2. Check display-name collision when we cannot prove it is the exact same verified chat.
        let cand_name = cand.display_name();
        let matching_positions: Vec<usize> = recipients
            .iter()
            .enumerate()
            .filter(|(_, r)| r.target_name() == cand_name)
            .map(|(i, _)| i)
            .collect();

        if !matching_positions.is_empty() {
            // Multiple existing rows match this name, or kind differs, or existing row isn't verified.
            if matching_positions.len() > 1 {
                conflicts.push(PendingConflict {
                    conflict_id: next_id("conflict"),
                    conflict_kind: ConflictKind::AmbiguousTarget,
                    target_row_id: None,
                    candidate_kind: cand.kind,
                    candidate_id: cand.id,
                    candidate_remark: cand.remark,
                    candidate_nickname: cand.nickname,
                    candidate_tags: cand.tags,
                    existing_altname: String::new(),
                    incoming_altname: cand.altname,
                    reason: format!("存在 {} 个同名联系人或群聊「{}」，无法自动合并", matching_positions.len(), cand_name),
                });
                continue;
            }

            let existing_row = &recipients[matching_positions[0]];
            if existing_row.kind != cand.kind {
                conflicts.push(PendingConflict {
                    conflict_id: next_id("conflict"),
                    conflict_kind: ConflictKind::AmbiguousTarget,
                    target_row_id: Some(existing_row.row_id.clone()),
                    candidate_kind: cand.kind,
                    candidate_id: cand.id,
                    candidate_remark: cand.remark,
                    candidate_nickname: cand.nickname,
                    candidate_tags: cand.tags,
                    existing_altname: existing_row.altname.clone(),
                    incoming_altname: cand.altname,
                    reason: format!("「{}」同时存在{}与{}，需人工核对", cand_name, existing_row.kind.label_zh(), cand.kind.label_zh()),
                });
                continue;
            }

            // Same kind and same single name, but unverified identity: do NOT auto-merge.
            conflicts.push(PendingConflict {
                conflict_id: next_id("conflict"),
                conflict_kind: ConflictKind::DuplicateUnverified,
                target_row_id: Some(existing_row.row_id.clone()),
                candidate_kind: cand.kind,
                candidate_id: cand.id,
                candidate_remark: cand.remark,
                candidate_nickname: cand.nickname,
                candidate_tags: cand.tags,
                existing_altname: existing_row.altname.clone(),
                incoming_altname: cand.altname,
                reason: format!("导入项「{}」缺少已核实的唯一会话标识，未自动合并，请核对", cand_name),
            });
            continue;
        }

        // 3. No exact match and no name collision: add as a new unverified row awaiting user
        // confirmation (`target_confirmed = false`). Duplicate-name checks run live in build_preview.
        let id = if cand.id.trim().is_empty() {
            format!("unverified-{}", next_id("tmp"))
        } else {
            cand.id
        };
        recipients.push(DraftRecipient {
            row_id: next_id("row"),
            kind: cand.kind,
            id,
            identity_verified: false,
            target_confirmed: false,
            remark: cand.remark,
            nickname: cand.nickname,
            altname: cand.altname,
            tags: cand.tags,
            selected: false,
            ambiguous_reason: None,
            source: cand.source,
        });
        added_count += 1;
    }

    MergeReport {
        recipients,
        conflicts,
        merged_duplicates,
        added_count,
    }
}

/// Refreshes the stored contact list for a SINGLE verified WeChat account.
///
/// Strictly preserves `altname` associations ONLY when BOTH:
/// - the stored contact and refreshed contact belong to this same account (guaranteed by caller)
/// - both have `identity_verified == true`, identical `(kind, id)`, and the ID is unique in both
///   old and incoming lists.
///
/// Unmatched non-empty old altnames are kept in `pending_review` and NEVER auto-applied by
/// nickname, remark, or list position.
pub fn merge_refreshed_contacts(
    old_contacts: &[ContactRecord],
    old_pending_review: &[UnmatchedAltname],
    refreshed: Vec<ContactRecord>,
) -> RefreshMergeResult {
    let mut old_id_counts: HashMap<(RecipientKind, &str), usize> = HashMap::new();
    for c in old_contacts {
        if c.identity_verified && !c.id.trim().is_empty() {
            *old_id_counts.entry((c.kind, c.id.trim())).or_insert(0) += 1;
        }
    }

    let mut new_id_counts: HashMap<(RecipientKind, String), usize> = HashMap::new();
    for c in &refreshed {
        if c.identity_verified && !c.id.trim().is_empty() {
            *new_id_counts.entry((c.kind, c.id.trim().to_string())).or_insert(0) += 1;
        }
    }

    let mut old_unique_by_key: HashMap<(RecipientKind, &str), &ContactRecord> = HashMap::new();
    for c in old_contacts {
        let id = c.id.trim();
        if c.identity_verified && !id.is_empty() && old_id_counts.get(&(c.kind, id)) == Some(&1) {
            old_unique_by_key.insert((c.kind, id), c);
        }
    }

    let mut matched_old_keys: HashSet<(RecipientKind, String)> = HashSet::new();
    let mut retained_altnames = 0usize;
    let mut merged_contacts = Vec::with_capacity(refreshed.len());

    for mut incoming in refreshed {
        let id = incoming.id.trim().to_string();
        let is_unique_incoming = incoming.identity_verified
            && !id.is_empty()
            && new_id_counts.get(&(incoming.kind, id.clone())) == Some(&1);

        if is_unique_incoming {
            if let Some(old) = old_unique_by_key.get(&(incoming.kind, id.as_str())) {
                matched_old_keys.insert((incoming.kind, id.clone()));
                if !old.altname.trim().is_empty() {
                    incoming.altname = old.altname.trim().to_string();
                    retained_altnames += 1;
                }
            }
        }
        incoming.id = id;
        incoming.remark = incoming.remark.trim().to_string();
        incoming.nickname = incoming.nickname.trim().to_string();
        incoming.altname = incoming.altname.trim().to_string();
        merged_contacts.push(incoming);
    }

    let mut pending_review = old_pending_review.to_vec();
    for old in old_contacts {
        let trimmed_alt = old.altname.trim();
        if trimmed_alt.is_empty() {
            continue;
        }
        let id = old.id.trim();
        let key = (old.kind, id.to_string());
        if matched_old_keys.contains(&key) {
            continue;
        }
        let reason = if !old.identity_verified || id.is_empty() {
            "原联系人缺少已核实的唯一标识，无法自动匹配".to_string()
        } else if old_id_counts.get(&(old.kind, id)).copied().unwrap_or(0) > 1 {
            "原联系人标识重复，无法唯一核实".to_string()
        } else if new_id_counts.get(&(old.kind, id.to_string())).copied().unwrap_or(0) > 1 {
            "刷新后的通讯录中存在重复标识，无法唯一核实".to_string()
        } else {
            "刷新通讯录后未找到匹配的唯一标识，旧代称已保留待核对".to_string()
        };

        let already_listed = pending_review.iter().any(|p| {
            p.kind == old.kind && p.original_id == id && p.altname == trimmed_alt
        });
        if !already_listed {
            pending_review.push(UnmatchedAltname {
                kind: old.kind,
                original_id: id.to_string(),
                remark: old.remark.clone(),
                nickname: old.nickname.clone(),
                altname: trimmed_alt.to_string(),
                reason,
            });
        }
    }

    RefreshMergeResult {
        contacts: merged_contacts,
        pending_review,
        retained_altnames,
    }
}
