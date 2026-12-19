use std::collections::HashMap;

use leptos::html::Textarea;
use leptos::prelude::*;
use leptos::task::spawn_local;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use wechat_tool_core::{
    build_preview, AppSnapshotView, BatchPreview, BatchState, ConflictResolution, DraftRecipient,
    RecipientKind, RecipientPreviewRow, RecipientSource, TaskItemStatus, ALTNAME_PLACEHOLDER,
    MAX_MESSAGE_CHARS,
};

use crate::state::{
    BindUnmatchedArgs, EmptyArgs, ImportJsonArgs, ImportJsonResult, ImportPasteArgs,
    ResolveConflictArgs, RowIdArgs, SelectAllArgs, StartBatchArgs, TemplateArgs,
    ToggleRecipientArgs, UpdateAltnameArgs,
};
use crate::tauri_ipc::{invoke, listen_json};

#[component]
pub fn App() -> impl IntoView {
    let snapshot = RwSignal::new(Option::<AppSnapshotView>::None);
    let busy = RwSignal::new(false);
    let error_banner = RwSignal::new(Option::<String>::None);
    let info_banner = RwSignal::new(Option::<String>::None);

    let show_paste = RwSignal::new(false);
    let paste_text = RwSignal::new(String::new());
    let show_json = RwSignal::new(false);
    let json_text = RwSignal::new(String::new());
    let resume_checked = RwSignal::new(false);

    let template_draft = RwSignal::new(String::new());
    let template_seq = RwSignal::new(0u64);
    let template_ref = NodeRef::<Textarea>::new();

    // Per-row local draft text while editing so spaces/IME composition stay intact,
    // plus monotonic per-row IPC sequence counters to ignore stale out-of-order responses.
    let local_altnames = RwSignal::new(HashMap::<String, String>::new());
    let altname_seqs = RwSignal::new(HashMap::<String, u64>::new());
    let unmatched_selections = RwSignal::new(HashMap::<String, String>::new());

    // Initial load + subscribe to live batch updates. Never auto-triggers sending.
    Effect::new(move |_| {
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("load_app_state", &EmptyArgs {}).await {
                Ok(view) => {
                    template_draft.set(view.template.clone());
                    snapshot.set(Some(view));
                }
                Err(err) => error_banner.set(Some(err)),
            }
            let _ = listen_json::<AppSnapshotView>("batch-updated", move |updated| {
                snapshot.set(Some(updated));
            })
            .await;
        });
    });

    // Authoritative live preview computed directly via shared `wechat_tool_core::build_preview`,
    // incorporating any in-progress local altname & template edits without waiting for IPC.
    let live_preview = Memo::new(move |_| -> Option<BatchPreview> {
        let snap = snapshot.get()?;
        let overrides = local_altnames.get();
        let tmpl = template_draft.get();
        let merged_recipients: Vec<DraftRecipient> = snap
            .recipients
            .iter()
            .map(|r| {
                let mut cloned = r.clone();
                if let Some(raw) = overrides.get(&r.row_id) {
                    cloned.altname = raw.clone();
                }
                cloned
            })
            .collect();
        Some(build_preview(&merged_recipients, &tmpl, &snap.conflicts))
    });

    let row_ids = Memo::new(move |_| -> Vec<String> {
        snapshot
            .get()
            .map(|s| s.recipients.iter().map(|r| r.row_id.clone()).collect())
            .unwrap_or_default()
    });

    let sync_template_to_backend = move |value: String| {
        let next_seq = template_seq.get_untracked().wrapping_add(1);
        template_seq.set(next_seq);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("set_template", &TemplateArgs { template: value })
                .await
            {
                Ok(view) => {
                    if template_seq.get_untracked() == next_seq {
                        snapshot.set(Some(view));
                    }
                }
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    let sync_altname_to_backend = move |row_id: String, value: String, clear_override_on_done: bool| {
        let mut next_seq = 1u64;
        altname_seqs.update(|map| {
            let entry = map.entry(row_id.clone()).or_insert(0);
            *entry = entry.wrapping_add(1);
            next_seq = *entry;
        });
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>(
                "update_altname",
                &UpdateAltnameArgs {
                    row_id: row_id.clone(),
                    altname: value,
                },
            )
            .await
            {
                Ok(view) => {
                    let is_latest = altname_seqs
                        .get_untracked()
                        .get(&row_id)
                        .copied()
                        .unwrap_or(0)
                        == next_seq;
                    if is_latest {
                        snapshot.set(Some(view));
                        if clear_override_on_done {
                            local_altnames.update(|m| {
                                m.remove(&row_id);
                            });
                        }
                    }
                }
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    let on_probe = move |_| {
        busy.set(true);
        error_banner.set(None);
        info_banner.set(None);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("probe_environment", &EmptyArgs {}).await {
                Ok(view) => {
                    local_altnames.set(HashMap::new());
                    template_draft.set(view.template.clone());
                    snapshot.set(Some(view));
                    info_banner.set(Some("已完成环境与账号状态检测".to_string()));
                }
                Err(err) => error_banner.set(Some(err)),
            }
            busy.set(false);
        });
    };

    let on_refresh_contacts = move |_| {
        busy.set(true);
        error_banner.set(None);
        info_banner.set(None);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("refresh_contacts", &EmptyArgs {}).await {
                Ok(view) => {
                    local_altnames.set(HashMap::new());
                    template_draft.set(view.template.clone());
                    snapshot.set(Some(view));
                    info_banner.set(Some(
                        "通讯录已刷新（仅在账号与唯一标识匹配时保留旧代称，已保留同账号手工项）"
                            .to_string(),
                    ));
                }
                Err(err) => error_banner.set(Some(err)),
            }
            busy.set(false);
        });
    };

    let on_template_input = move |ev| {
        let value = event_target_value(&ev);
        template_draft.set(value.clone());
        sync_template_to_backend(value);
    };

    let on_insert_altname = move |_| {
        let current = template_draft.get_untracked();
        let (start, end) = if let Some(el) = template_ref.get() {
            let s = el
                .selection_start()
                .ok()
                .flatten()
                .unwrap_or(current.encode_utf16().count() as u32) as usize;
            let e = el.selection_end().ok().flatten().unwrap_or(s as u32) as usize;
            (utf16_offset_to_byte(&current, s), utf16_offset_to_byte(&current, e))
        } else {
            (current.len(), current.len())
        };
        let mut next = String::with_capacity(current.len() + ALTNAME_PLACEHOLDER.len());
        next.push_str(&current[..start]);
        next.push_str(ALTNAME_PLACEHOLDER);
        next.push_str(&current[end..]);
        let cursor_utf16 = (current[..start].encode_utf16().count()
            + ALTNAME_PLACEHOLDER.encode_utf16().count()) as u32;

        template_draft.set(next.clone());
        if let Some(el) = template_ref.get() {
            el.set_value(&next);
            let _ = el.focus();
            let _ = el.set_selection_range(cursor_utf16, cursor_utf16);
        }
        sync_template_to_backend(next);
    };

    let on_import_paste = move |_| {
        let raw_text = paste_text.get_untracked();
        if raw_text.trim().is_empty() {
            return;
        }
        error_banner.set(None);
        info_banner.set(None);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("import_paste", &ImportPasteArgs { raw_text }).await
            {
                Ok(view) => {
                    snapshot.set(Some(view));
                    paste_text.set(String::new());
                    show_paste.set(false);
                    info_banner.set(Some(
                        "已导入粘贴名单；未从通讯录核实的条目需点击「核对确认」后再发送"
                            .to_string(),
                    ));
                }
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    let on_import_json = move |_| {
        let raw_json = json_text.get_untracked();
        if raw_json.trim().is_empty() {
            return;
        }
        error_banner.set(None);
        info_banner.set(None);
        spawn_local(async move {
            match invoke::<_, ImportJsonResult>("import_json_text", &ImportJsonArgs { raw_json })
                .await
            {
                Ok(res) => {
                    snapshot.set(Some(res.snapshot));
                    json_text.set(String::new());
                    show_json.set(false);
                    let note = if res.ignored_state_fields_count > 0 {
                        format!(
                            "已导入 JSON（已忽略 {} 个发送状态/历史文本字段，已重新生成预览）",
                            res.ignored_state_fields_count
                        )
                    } else {
                        "已导入 JSON 名单".to_string()
                    };
                    info_banner.set(Some(note));
                }
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    let on_confirm = move |_| {
        busy.set(true);
        error_banner.set(None);
        info_banner.set(None);
        let pending_alts = local_altnames.get_untracked();
        let current_template = template_draft.get_untracked();
        spawn_local(async move {
            // Flush any still-focused altname drafts and latest template before locking snapshot.
            for (rid, val) in pending_alts {
                if let Err(err) = invoke::<_, AppSnapshotView>(
                    "update_altname",
                    &UpdateAltnameArgs {
                        row_id: rid,
                        altname: val,
                    },
                )
                .await
                {
                    error_banner.set(Some(err));
                    busy.set(false);
                    return;
                }
            }
            local_altnames.set(HashMap::new());
            if let Err(err) = invoke::<_, AppSnapshotView>(
                "set_template",
                &TemplateArgs {
                    template: current_template,
                },
            )
            .await
            {
                error_banner.set(Some(err));
                busy.set(false);
                return;
            }

            match invoke::<_, AppSnapshotView>("confirm_batch", &EmptyArgs {}).await {
                Ok(view) => {
                    resume_checked.set(false);
                    snapshot.set(Some(view));
                    info_banner.set(Some(
                        "已锁定收件人目标和最终文本，可点击「开始发送」执行".to_string(),
                    ));
                }
                Err(err) => error_banner.set(Some(err)),
            }
            busy.set(false);
        });
    };

    let on_start = move |_| {
        let resume_confirmed = resume_checked.get_untracked();
        error_banner.set(None);
        info_banner.set(None);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>(
                "start_batch",
                &StartBatchArgs { resume_confirmed },
            )
            .await
            {
                Ok(view) => {
                    resume_checked.set(false);
                    snapshot.set(Some(view));
                }
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    let on_pause = move |_| {
        error_banner.set(None);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("pause_batch", &EmptyArgs {}).await {
                Ok(view) => snapshot.set(Some(view)),
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    let on_stop = move |_| {
        error_banner.set(None);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("stop_batch", &EmptyArgs {}).await {
                Ok(view) => snapshot.set(Some(view)),
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    let on_clear_task = move |_| {
        error_banner.set(None);
        info_banner.set(None);
        spawn_local(async move {
            match invoke::<_, AppSnapshotView>("clear_task", &EmptyArgs {}).await {
                Ok(view) => {
                    resume_checked.set(false);
                    snapshot.set(Some(view));
                    info_banner.set(Some("已清除本地任务（通讯录代称已保留）".to_string()));
                }
                Err(err) => error_banner.set(Some(err)),
            }
        });
    };

    view! {
        <main class="app-shell">
            <header class="app-header">
                <div class="header-title">
                    <h1>"微信批量发送工具 · 本地 v0.1"</h1>
                    <p class="header-subtitle">
                        "单页完成名单选择、代称填充、逐人预览确认与逐个发送 · 全程本机运行，不连接任何外部服务器"
                    </p>
                </div>
                <div class="header-status">
                    {move || {
                        snapshot.get().map(|s| {
                            let acct_badge = if s.account_status.desktop_locked {
                                view! { <span class="badge danger">"桌面已锁定"</span> }.into_any()
                            } else if s.account_status.logged_in {
                                let name = s.account_status.account.unwrap_or_else(|| "已登录".to_string());
                                view! { <span class="badge ok">{format!("当前账号：{}", name)}</span> }.into_any()
                            } else {
                                view! { <span class="badge warn">"微信未登录"</span> }.into_any()
                            };
                            let mode_label = format!("模式：{}", s.environment.mode);
                            view! {
                                {acct_badge}
                                <span class="badge">{mode_label}</span>
                            }
                        })
                    }}
                    <button on:click=on_probe disabled=move || busy.get()>"检测微信状态"</button>
                </div>
            </header>

            {move || error_banner.get().map(|msg| view! { <div class="banner error">{msg}</div> })}
            {move || info_banner.get().map(|msg| view! { <div class="banner info">{msg}</div> })}

            {move || {
                snapshot.get().map(|s| {
                    let has_warnings = !s.warnings.is_empty() || !s.environment.warnings.is_empty();
                    has_warnings.then(|| {
                        let items: Vec<String> = s
                            .warnings
                            .iter()
                            .map(|w| format!("[{}] {}", w.file_name, w.message))
                            .chain(s.environment.warnings.iter().cloned())
                            .collect();
                        view! {
                            <div class="banner warn">
                                <strong>"状态与文件提示"</strong>
                                <ul>
                                    {items.into_iter().map(|t| view! { <li>{t}</li> }).collect_view()}
                                </ul>
                            </div>
                        }
                    })
                })
            }}

            // Step 1: 名单
            <section class="card">
                <div class="card-header">
                    <h2 class="card-title">
                        <span class="step-badge">"1"</span>
                        "名单"
                    </h2>
                    <div class="toolbar">
                        <button on:click=on_refresh_contacts disabled=move || busy.get()>
                            "刷新通讯录"
                        </button>
                        <button on:click=move |_| {
                            spawn_local(async move {
                                if let Ok(v) = invoke::<_, AppSnapshotView>("set_all_selected", &SelectAllArgs { selected: true }).await {
                                    snapshot.set(Some(v));
                                }
                            });
                        }>"全选"</button>
                        <button on:click=move |_| {
                            spawn_local(async move {
                                if let Ok(v) = invoke::<_, AppSnapshotView>("set_all_selected", &SelectAllArgs { selected: false }).await {
                                    snapshot.set(Some(v));
                                }
                            });
                        }>"全不选"</button>
                        <button on:click=move |_| show_paste.update(|v| *v = !*v)>"粘贴备注名"</button>
                        <button on:click=move |_| show_json.update(|v| *v = !*v)>"导入 JSON"</button>
                    </div>
                </div>

                {move || show_paste.get().then(|| view! {
                    <div class="import-panel">
                        <div class="meta-note">
                            "每行一个备注名；群聊请明确标注前缀（如「群:项目组」或「[群] 项目组」）；可选用 Tab 分隔备注与代称。"
                        </div>
                        <textarea
                            placeholder="张三\n李四\t李老师\n群:产品交流群"
                            prop:value=move || paste_text.get()
                            on:input=move |ev| paste_text.set(event_target_value(&ev))
                        />
                        <div class="toolbar">
                            <button class="primary" on:click=on_import_paste>"导入粘贴名单"</button>
                            <button on:click=move |_| show_paste.set(false)>"收起"</button>
                        </div>
                    </div>
                })}

                {move || show_json.get().then(|| view! {
                    <div class="import-panel">
                        <div class="meta-note">
                            "仅接受联系人数据字段（kind/id/remark/name/nickname/altname/tag/tags）；自动忽略发送状态与最终文本，拒绝未知字段。"
                        </div>
                        <textarea
                            class="code"
                            placeholder=r#"[{"kind":"friend","id":"example-1","name":"张三","altname":"xx"}]"#
                            prop:value=move || json_text.get()
                            on:input=move |ev| json_text.set(event_target_value(&ev))
                        />
                        <div class="toolbar">
                            <button class="primary" on:click=on_import_json>"导入 JSON"</button>
                            <button on:click=move |_| show_json.set(false)>"收起"</button>
                        </div>
                    </div>
                })}

                {move || {
                    let conflicts = snapshot.get().map(|s| s.conflicts).unwrap_or_default();
                    (!conflicts.is_empty()).then(|| view! {
                        <div class="review-box">
                            <strong>{format!("待核对的导入/重名冲突（{} 项）", conflicts.len())}</strong>
                            {conflicts.into_iter().map(|c| {
                                let id_keep = c.conflict_id.clone();
                                let id_use = c.conflict_id.clone();
                                let id_sep = c.conflict_id.clone();
                                let title = format!(
                                    "[{}] {} / {}",
                                    c.candidate_kind.label_zh(),
                                    c.candidate_remark,
                                    c.candidate_nickname
                                );
                                let detail = format!(
                                    "{}（现有代称：{}；导入代称：{}）",
                                    c.reason,
                                    if c.existing_altname.is_empty() { "未填" } else { &c.existing_altname },
                                    if c.incoming_altname.is_empty() { "未填" } else { &c.incoming_altname }
                                );
                                let can_use_incoming = c.target_row_id.is_some() && !c.incoming_altname.is_empty();
                                view! {
                                    <div class="review-item">
                                        <div>
                                            <div><strong>{title}</strong></div>
                                            <div class="meta-note">{detail}</div>
                                        </div>
                                        <div class="toolbar">
                                            <button on:click=move |_| {
                                                let cid = id_keep.clone();
                                                spawn_local(async move {
                                                    match invoke::<_, AppSnapshotView>("resolve_conflict", &ResolveConflictArgs { conflict_id: cid, resolution: ConflictResolution::KeepExisting }).await {
                                                        Ok(v) => snapshot.set(Some(v)),
                                                        Err(e) => error_banner.set(Some(e)),
                                                    }
                                                });
                                            }>"保留现有"</button>
                                            {can_use_incoming.then(|| view! {
                                                <button on:click=move |_| {
                                                    let cid = id_use.clone();
                                                    spawn_local(async move {
                                                        match invoke::<_, AppSnapshotView>("resolve_conflict", &ResolveConflictArgs { conflict_id: cid, resolution: ConflictResolution::UseIncoming }).await {
                                                            Ok(v) => snapshot.set(Some(v)),
                                                            Err(e) => error_banner.set(Some(e)),
                                                        }
                                                    });
                                                }>"采用导入代称"</button>
                                            })}
                                            <button on:click=move |_| {
                                                let cid = id_sep.clone();
                                                spawn_local(async move {
                                                    match invoke::<_, AppSnapshotView>("resolve_conflict", &ResolveConflictArgs { conflict_id: cid, resolution: ConflictResolution::AddAsSeparate }).await {
                                                        Ok(v) => snapshot.set(Some(v)),
                                                        Err(e) => error_banner.set(Some(e)),
                                                    }
                                                });
                                            }>"作为独立项保留"</button>
                                        </div>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    })
                }}

                {move || {
                    let s = snapshot.get();
                    let unmatched = s.as_ref().map(|v| v.unmatched_altnames.clone()).unwrap_or_default();
                    let options: Vec<(String, String)> = s
                        .as_ref()
                        .map(|v| {
                            v.recipients
                                .iter()
                                .filter(|r| r.identity_verified)
                                .map(|r| (r.row_id.clone(), format!("{} ({})", r.target_name(), r.id)))
                                .collect()
                        })
                        .unwrap_or_default();
                    (!unmatched.is_empty()).then(|| view! {
                        <div class="review-box">
                            <strong>{format!("刷新后未自动匹配的旧代称（{} 项，请人工核对）", unmatched.len())}</strong>
                            {unmatched.into_iter().map(|u| {
                                let item_key = format!("{}::{}", u.original_id, u.altname);
                                let key_sel = item_key.clone();
                                let key_change = item_key.clone();
                                let key_bind = item_key.clone();
                                let oid_bind = u.original_id.clone();
                                let alt_bind = u.altname.clone();
                                let oid_drop = u.original_id.clone();
                                let alt_drop = u.altname.clone();
                                let opts = options.clone();
                                view! {
                                    <div class="review-item">
                                        <div>
                                            <div><strong>{format!("代称「{}」 · 原备注「{}」 · 原 ID {}", u.altname, u.remark, u.original_id)}</strong></div>
                                            <div class="meta-note">{u.reason}</div>
                                        </div>
                                        <div class="toolbar">
                                            <select
                                                prop:value=move || unmatched_selections.get().get(&key_sel).cloned().unwrap_or_default()
                                                on:change=move |ev| {
                                                    let el: HtmlSelectElement = event_target(&ev);
                                                    let val = el.value();
                                                    unmatched_selections.update(|m| {
                                                        m.insert(key_change.clone(), val);
                                                    });
                                                }
                                            >
                                                <option value="">"选择要关联的联系人"</option>
                                                {opts.into_iter().map(|(rid, label)| view! {
                                                    <option value=rid>{label}</option>
                                                }).collect_view()}
                                            </select>
                                            <button on:click=move |_| {
                                                let target = unmatched_selections
                                                    .get_untracked()
                                                    .get(&key_bind)
                                                    .cloned()
                                                    .unwrap_or_default();
                                                if target.is_empty() { return; }
                                                let oid = oid_bind.clone();
                                                let alt = alt_bind.clone();
                                                let k = key_bind.clone();
                                                spawn_local(async move {
                                                    match invoke::<_, AppSnapshotView>("bind_unmatched_altname", &BindUnmatchedArgs { original_id: oid, altname: alt, target_row_id: Some(target) }).await {
                                                        Ok(v) => {
                                                            unmatched_selections.update(|m| { m.remove(&k); });
                                                            snapshot.set(Some(v));
                                                        }
                                                        Err(e) => error_banner.set(Some(e)),
                                                    }
                                                });
                                            }>"关联"</button>
                                            <button class="ghost" on:click=move |_| {
                                                let oid = oid_drop.clone();
                                                let alt = alt_drop.clone();
                                                spawn_local(async move {
                                                    match invoke::<_, AppSnapshotView>("bind_unmatched_altname", &BindUnmatchedArgs { original_id: oid, altname: alt, target_row_id: None }).await {
                                                        Ok(v) => snapshot.set(Some(v)),
                                                        Err(e) => error_banner.set(Some(e)),
                                                    }
                                                });
                                            }>"丢弃"</button>
                                        </div>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    })
                }}

                <div class="table-wrap">
                    <table>
                        <thead>
                            <tr>
                                <th>"勾选"</th>
                                <th>"备注"</th>
                                <th>"昵称"</th>
                                <th>"代称（自动保存）"</th>
                                <th>"标签"</th>
                            </tr>
                        </thead>
                        <tbody>
                            {move || {
                                let loaded = snapshot.get().is_some();
                                let empty = row_ids.get().is_empty();
                                if !loaded {
                                    Some(view! {
                                        <tr><td colspan="5" class="empty-state">"正在读取本地状态…"</td></tr>
                                    }.into_any())
                                } else if empty {
                                    Some(view! {
                                        <tr><td colspan="5" class="empty-state">
                                            "暂无联系人。请点击「刷新通讯录」，或使用「粘贴备注名 / 导入 JSON」添加。"
                                        </td></tr>
                                    }.into_any())
                                } else {
                                    None
                                }
                            }}
                            <For
                                each=move || row_ids.get()
                                key=|id| id.clone()
                                children=move |row_id| {
                                    let composing = RwSignal::new(false);

                                    let row_data = Memo::new({
                                        let row_id = row_id.clone();
                                        move |_| -> Option<(DraftRecipient, Option<RecipientPreviewRow>)> {
                                            let snap = snapshot.get()?;
                                            let draft = snap.recipients.iter().find(|r| r.row_id == row_id)?.clone();
                                            let prev = live_preview.get().and_then(|p| {
                                                p.rows.into_iter().find(|r| r.row_id == row_id)
                                            });
                                            Some((draft, prev))
                                        }
                                    });

                                    let rid_chk = row_id.clone();
                                    let rid_val = row_id.clone();
                                    let rid_in = row_id.clone();
                                    let rid_comp_end = row_id.clone();
                                    let rid_blur = row_id.clone();
                                    let rid_clr = row_id.clone();
                                    let rid_confirm = row_id.clone();
                                    let rid_remove = row_id.clone();

                                    view! {
                                        <tr class=move || {
                                            match row_data.get().and_then(|(_, p)| p) {
                                                Some(p) if p.highlight_missing_altname => "row-missing",
                                                Some(p) if p.highlight_error => "row-error",
                                                _ => "",
                                            }
                                        }>
                                            <td>
                                                <input
                                                    type="checkbox"
                                                    prop:checked=move || row_data.get().map(|(d, _)| d.selected).unwrap_or(false)
                                                    on:change=move |ev| {
                                                        let el: HtmlInputElement = event_target(&ev);
                                                        let rid = rid_chk.clone();
                                                        let sel = el.checked();
                                                        spawn_local(async move {
                                                            match invoke::<_, AppSnapshotView>("toggle_recipient", &ToggleRecipientArgs { row_id: rid, selected: sel }).await {
                                                                Ok(v) => snapshot.set(Some(v)),
                                                                Err(e) => error_banner.set(Some(e)),
                                                            }
                                                        });
                                                    }
                                                />
                                            </td>
                                            <td>
                                                <div>
                                                    <span>{move || row_data.get().map(|(d, _)| d.remark).unwrap_or_default()}</span>
                                                    {move || {
                                                        row_data.get().and_then(|(d, _)| {
                                                            (d.kind == RecipientKind::Group).then(|| view! {
                                                                <span class="badge info" style="margin-left:6px">"群聊"</span>
                                                            })
                                                        })
                                                    }}
                                                    {move || {
                                                        row_data.get().and_then(|(d, _)| {
                                                            (!d.identity_verified && !d.target_confirmed).then(|| {
                                                                let rid = rid_confirm.clone();
                                                                view! {
                                                                    <button
                                                                        class="ghost"
                                                                        style="margin-left:6px;color:var(--primary)"
                                                                        on:click=move |_| {
                                                                            let rid = rid.clone();
                                                                            error_banner.set(None);
                                                                            spawn_local(async move {
                                                                                match invoke::<_, AppSnapshotView>("confirm_recipient_target", &RowIdArgs { row_id: rid }).await {
                                                                                    Ok(v) => snapshot.set(Some(v)),
                                                                                    Err(e) => error_banner.set(Some(e)),
                                                                                }
                                                                            });
                                                                        }
                                                                    >"核对确认"</button>
                                                                }
                                                            })
                                                        })
                                                    }}
                                                    {move || {
                                                        row_data.get().and_then(|(d, _)| {
                                                            (d.source != RecipientSource::Wechat).then(|| {
                                                                let rid = rid_remove.clone();
                                                                view! {
                                                                    <button
                                                                        class="ghost"
                                                                        style="margin-left:4px"
                                                                        on:click=move |_| {
                                                                            let rid = rid.clone();
                                                                            spawn_local(async move {
                                                                                match invoke::<_, AppSnapshotView>("remove_recipient", &RowIdArgs { row_id: rid }).await {
                                                                                    Ok(v) => snapshot.set(Some(v)),
                                                                                    Err(e) => error_banner.set(Some(e)),
                                                                                }
                                                                            });
                                                                        }
                                                                    >"移除"</button>
                                                                }
                                                            })
                                                        })
                                                    }}
                                                </div>
                                                {move || {
                                                    row_data.get().and_then(|(_, p)| p).and_then(|p| {
                                                        p.highlight_error.then(|| p.issue_text.map(|t| view! {
                                                            <div class="meta-note" style="color:var(--danger)">{t}</div>
                                                        }))
                                                    })
                                                }}
                                            </td>
                                            <td>{move || row_data.get().map(|(d, _)| d.nickname).unwrap_or_default()}</td>
                                            <td>
                                                <div class="altname-cell">
                                                    <input
                                                        type="text"
                                                        class=move || {
                                                            if row_data.get().and_then(|(_, p)| p).map(|p| p.highlight_missing_altname).unwrap_or(false) {
                                                                "altname-input missing"
                                                            } else {
                                                                "altname-input"
                                                            }
                                                        }
                                                        placeholder="（未填）"
                                                        prop:value=move || {
                                                            if let Some(local) = local_altnames.get().get(&rid_val).cloned() {
                                                                local
                                                            } else {
                                                                row_data.get().map(|(d, _)| d.altname).unwrap_or_default()
                                                            }
                                                        }
                                                        on:compositionstart=move |_| composing.set(true)
                                                        on:compositionend=move |ev| {
                                                            composing.set(false);
                                                            let val = event_target_value(&ev);
                                                            local_altnames.update(|m| { m.insert(rid_comp_end.clone(), val.clone()); });
                                                            sync_altname_to_backend(rid_comp_end.clone(), val, false);
                                                        }
                                                        on:input=move |ev| {
                                                            let val = event_target_value(&ev);
                                                            local_altnames.update(|m| { m.insert(rid_in.clone(), val.clone()); });
                                                            if !composing.get_untracked() {
                                                                sync_altname_to_backend(rid_in.clone(), val, false);
                                                            }
                                                        }
                                                        on:blur=move |ev| {
                                                            composing.set(false);
                                                            let val = event_target_value(&ev);
                                                            sync_altname_to_backend(rid_blur.clone(), val, true);
                                                        }
                                                    />
                                                    <button
                                                        class="ghost"
                                                        on:click=move |_| {
                                                            local_altnames.update(|m| { m.remove(&rid_clr); });
                                                            sync_altname_to_backend(rid_clr.clone(), String::new(), true);
                                                        }
                                                    >"清空"</button>
                                                </div>
                                            </td>
                                            <td>
                                                {move || {
                                                    row_data
                                                        .get()
                                                        .map(|(d, _)| d.tags)
                                                        .unwrap_or_default()
                                                        .into_iter()
                                                        .map(|t| view! { <span class="tag-chip">{t}</span> })
                                                        .collect_view()
                                                }}
                                            </td>
                                        </tr>
                                    }
                                }
                            />
                        </tbody>
                    </table>
                </div>
            </section>

            // Step 2: 文案
            <section class="card">
                <div class="card-header">
                    <h2 class="card-title">
                        <span class="step-badge">"2"</span>
                        "文案"
                    </h2>
                    <div class="toolbar">
                        <button on:click=on_insert_altname>"插入代称 {altname}"</button>
                        {move || {
                            let len = template_draft.get().chars().count();
                            let uses = template_draft.get().contains(ALTNAME_PLACEHOLDER);
                            view! {
                                <span class="badge">{if uses { "使用代称变量" } else { "固定文本（代称可留空）" }}</span>
                                <span class="meta-note">{format!("模板 {} / {} 字符", len, MAX_MESSAGE_CHARS)}</span>
                            }
                        }}
                    </div>
                </div>
                <textarea
                    node_ref=template_ref
                    placeholder="例如：{altname}，新年快乐！支持换行、中文和表情 🎉"
                    prop:value=move || template_draft.get()
                    on:input=on_template_input
                />
                <div class="meta-note">
                    "对每个 {altname} 执行一次字面替换，不会借用昵称或备注；超过 1999 个 Unicode 字符的最终消息会被拒绝。"
                </div>
            </section>

            // Step 3: 确认
            <section class="card">
                <div class="card-header">
                    <h2 class="card-title">
                        <span class="step-badge">"3"</span>
                        "确认与逐人预览"
                    </h2>
                    <div class="toolbar">
                        <button
                            class="primary"
                            disabled=move || {
                                let can_confirm = live_preview
                                    .get()
                                    .map(|p| p.can_confirm)
                                    .unwrap_or(false);
                                let blocked_by_task = snapshot
                                    .get()
                                    .map(|s| {
                                        s.is_running
                                            || s.active_task.as_ref().map(|t| {
                                                t.recipients.iter().any(|r| {
                                                    matches!(
                                                        r.status,
                                                        TaskItemStatus::Pending
                                                            | TaskItemStatus::Sending
                                                            | TaskItemStatus::Unknown
                                                    )
                                                })
                                            }).unwrap_or(false)
                                    })
                                    .unwrap_or(true);
                                !can_confirm || blocked_by_task || busy.get()
                            }
                            on:click=on_confirm
                        >
                            "确认并锁定发送内容"
                        </button>
                    </div>
                </div>

                {move || {
                    let s = snapshot.get()?;
                    let preview = live_preview.get()?;
                    let acct = s.account_status.account.unwrap_or_else(|| "未登录".to_string());
                    let selected_rows: Vec<RecipientPreviewRow> = preview
                        .rows
                        .iter()
                        .filter(|r| r.selected)
                        .cloned()
                        .collect();
                    let excluded_rows: Vec<RecipientPreviewRow> = preview
                        .rows
                        .iter()
                        .filter(|r| !r.selected)
                        .cloned()
                        .collect();

                    Some(view! {
                        <div class="toolbar meta-note">
                            <span>{format!("当前账号：{}", acct)}</span>
                            <span>{format!("· 已勾选 {} 人", preview.selected_count)}</span>
                            <span>{format!("· 可发送 {} 人", preview.ready_count)}</span>
                            <span>{format!("· 排除 {} 人", preview.excluded_count)}</span>
                        </div>
                        {(!preview.blocking_errors.is_empty()).then(|| view! {
                            <div class="banner error">
                                <strong>"尚不能确认启动："</strong>
                                <ul>
                                    {preview.blocking_errors.into_iter().map(|e| view! { <li>{e}</li> }).collect_view()}
                                </ul>
                            </div>
                        })}
                        <div class="table-wrap">
                            <table>
                                <thead>
                                    <tr>
                                        <th>"备注"</th>
                                        <th>"昵称"</th>
                                        <th>"代称"</th>
                                        <th>"发送预览"</th>
                                    </tr>
                                </thead>
                                <tbody>
                                    {selected_rows.into_iter().map(|r| {
                                        let row_class = if r.highlight_missing_altname {
                                            "row-missing"
                                        } else if r.highlight_error {
                                            "row-error"
                                        } else {
                                            ""
                                        };
                                        let alt_disp = if r.altname.trim().is_empty() {
                                            "（未填）".to_string()
                                        } else {
                                            r.altname
                                        };
                                        let preview_node = if let Some(msg) = r.rendered_message {
                                            let count_note = format!("{} / {}", r.char_count, MAX_MESSAGE_CHARS);
                                            let err_note = r.issue_text;
                                            view! {
                                                <div>
                                                    <div class="preview-text">{msg}</div>
                                                    <div class="meta-note">
                                                        {count_note}
                                                        {err_note.map(|t| view! { <span style="color:var(--danger);margin-left:8px">{t}</span> })}
                                                    </div>
                                                </div>
                                            }.into_any()
                                        } else {
                                            view! {
                                                <span style="color:var(--danger)">{r.issue_text.unwrap_or_else(|| "无法预览".to_string())}</span>
                                            }.into_any()
                                        };
                                        view! {
                                            <tr class=row_class>
                                                <td>{r.remark}</td>
                                                <td>{r.nickname}</td>
                                                <td>{alt_disp}</td>
                                                <td>{preview_node}</td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
                        </div>
                        {(!excluded_rows.is_empty()).then(|| view! {
                            <details class="banner">
                                <summary>{format!("已排除的收件人及原因（{} 人）", excluded_rows.len())}</summary>
                                <ul>
                                    {excluded_rows.into_iter().map(|r| {
                                        let label = if !r.remark.trim().is_empty() {
                                            r.remark
                                        } else if !r.nickname.trim().is_empty() {
                                            r.nickname
                                        } else {
                                            r.id
                                        };
                                        let reason = r.issue_text.unwrap_or_else(|| "未勾选".to_string());
                                        view! { <li>{format!("[{}] {} — {}", r.kind.label_zh(), label, reason)}</li> }
                                    }).collect_view()}
                                </ul>
                            </details>
                        })}
                        <div class="meta-note">
                            "确认后将锁定每个人的目标和最终文本；此后修改通讯录代称只影响新任务。打开文件或恢复应用不会自动触发发送。"
                        </div>
                    })
                }}
            </section>

            // Step 4: 执行
            <section class="card">
                <div class="card-header">
                    <h2 class="card-title">
                        <span class="step-badge">"4"</span>
                        "执行队列"
                    </h2>
                    {move || {
                        snapshot.get().and_then(|s| s.active_task.map(|task| {
                            let state = task.effective_state();
                            let badge_class = match state {
                                BatchState::Running => "badge info",
                                BatchState::Completed => "badge ok",
                                BatchState::Paused => "badge warn",
                                BatchState::Stopped => "badge danger",
                                BatchState::Ready => "badge",
                            };
                            view! {
                                <div class="toolbar">
                                    <span class=badge_class>{state.label_zh()}</span>
                                    <span class="meta-note">{format!("锁定账号：{}", task.account)}</span>
                                </div>
                            }
                        }))
                    }}
                </div>

                {move || {
                    let Some(s) = snapshot.get() else {
                        return view! { <div class="empty-state">"等待加载"</div> }.into_any();
                    };
                    let Some(task) = s.active_task else {
                        return view! {
                            <div class="empty-state">"尚未确认本地批次。请先完成上方第 1-3 步并点击「确认并锁定发送内容」。"</div>
                        }.into_any();
                    };
                    let state = task.effective_state();
                    let has_pending = task.recipients.iter().any(|r| r.status == TaskItemStatus::Pending);
                    let need_confirm = s.requires_resume_confirmation;
                    let is_running = s.is_running;
                    let start_label = if matches!(state, BatchState::Ready) && !need_confirm {
                        "开始发送"
                    } else {
                        "继续发送"
                    };

                    // Keep `resume_checked.get()` inside the button/checkbox closures ONLY so
                    // toggling the checkbox never tears down the execution table DOM.
                    view! {
                        <div class="toolbar">
                            <button
                                class="primary"
                                disabled=move || is_running || !has_pending || (need_confirm && !resume_checked.get())
                                on:click=on_start
                            >
                                {start_label}
                            </button>
                            <button disabled=move || !is_running on:click=on_pause>"暂停"</button>
                            <button
                                class="danger"
                                disabled=move || !is_running && !has_pending
                                on:click=on_stop
                            >"停止剩余任务"</button>
                        </div>

                        {task.pause_reason.map(|reason| view! {
                            <div class="banner warn">{format!("暂停/状态说明：{}", reason)}</div>
                        })}

                        {need_confirm.then(|| view! {
                            <label class="checkbox-row banner warn">
                                <input
                                    type="checkbox"
                                    prop:checked=move || resume_checked.get()
                                    on:change=move |ev| {
                                        let el: HtmlInputElement = event_target(&ev);
                                        resume_checked.set(el.checked());
                                    }
                                />
                                "我已重新核对当前微信账号及下方待发送名单（仅继续「待发送」项，不会自动重试「待核对」项）"
                            </label>
                        })}

                        <div class="meta-note">
                            "提示：已提交的消息无法通过停止按钮撤回；执行期间建议保持桌面解锁并避免同时操作微信。"
                        </div>

                        <div class="table-wrap">
                            <table>
                                <thead>
                                    <tr>
                                        <th>"目标"</th>
                                        <th>"确认时代称"</th>
                                        <th>"最终消息"</th>
                                        <th>"状态"</th>
                                        <th>"说明"</th>
                                    </tr>
                                </thead>
                                <tbody>
                                    {task.recipients.into_iter().map(|item| {
                                        let status_class = match item.status {
                                            TaskItemStatus::Submitted => "badge ok",
                                            TaskItemStatus::Sending => "badge info",
                                            TaskItemStatus::Unknown => "badge warn",
                                            TaskItemStatus::Skipped | TaskItemStatus::Stopped => "badge danger",
                                            TaskItemStatus::Pending => "badge",
                                        };
                                        let kind_label = item.kind.label_zh();
                                        view! {
                                            <tr>
                                                <td>{format!("[{}] {}", kind_label, item.name)}</td>
                                                <td>{item.altname}</td>
                                                <td class="preview-text">{item.message}</td>
                                                <td><span class=status_class>{item.status.label_zh()}</span></td>
                                                <td class="meta-note">{item.reason.unwrap_or_default()}</td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
                        </div>
                    }.into_any()
                }}
            </section>

            // Step 5: 完成与清除
            <section class="card">
                <div class="card-header">
                    <h2 class="card-title">
                        <span class="step-badge">"5"</span>
                        "完成与清理"
                    </h2>
                    <button
                        disabled=move || {
                            let s = snapshot.get();
                            let has_task = s.as_ref().and_then(|v| v.active_task.as_ref()).is_some();
                            let running = s.map(|v| v.is_running).unwrap_or(false);
                            !has_task || running
                        }
                        on:click=on_clear_task
                    >"清除本地任务（保留代称）"</button>
                </div>
                {move || {
                    let summary = snapshot.get().and_then(|s| s.active_task_summary).unwrap_or_default();
                    view! {
                        <div class="summary-grid">
                            <div class="summary-box ok">
                                <div class="label">"已提交（不承诺已收到）"</div>
                                <div class="value">{summary.submitted}</div>
                            </div>
                            <div class="summary-box">
                                <div class="label">"未发送（待发送/跳过/停止）"</div>
                                <div class="value">{summary.unsent}</div>
                                <div class="meta-note">
                                    {format!("待发 {} · 跳过 {} · 停止 {}", summary.pending, summary.skipped, summary.stopped)}
                                </div>
                            </div>
                            <div class="summary-box warn">
                                <div class="label">"待核对（unknown）"</div>
                                <div class="value">{summary.unknown}</div>
                            </div>
                        </div>
                        <div class="meta-note">
                            "本地 task.json 与 contacts.json 明文保存名单和文案，不含登录凭据或聊天记录。若要重发，请重新选择目标并预览确认。"
                        </div>
                    }
                }}
            </section>
        </main>
    }
}

fn utf16_offset_to_byte(s: &str, utf16_offset: usize) -> usize {
    let mut u16_count = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_count >= utf16_offset {
            return byte_idx;
        }
        u16_count += ch.len_utf16();
    }
    s.len()
}
