#[cfg(debug_assertions)]
mod mock_bridge;
mod sidecar;

use std::sync::{Arc, Mutex};
use std::thread;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use wechat_tool_core::{
    AppSnapshotView, BatchController, BatchEngine, ConflictResolution, LocalStore, NextSendStep,
    WeChatBridge,
};

use crate::sidecar::PythonSidecarBridge;

const BATCH_EVENT_NAME: &str = "batch-updated";

struct AppState {
    engine: Arc<Mutex<BatchEngine>>,
    controller: Arc<BatchController>,
    bridge: Arc<dyn WeChatBridge>,
}

#[derive(Debug, Clone, Serialize)]
struct ImportJsonResponse {
    snapshot: AppSnapshotView,
    ignored_state_fields_count: usize,
}

fn lock_engine<'a>(
    engine: &'a Mutex<BatchEngine>,
) -> Result<std::sync::MutexGuard<'a, BatchEngine>, String> {
    engine
        .lock()
        .map_err(|_| "内部状态锁异常，请重启应用".to_string())
}

fn select_bridge(resource_dir: Option<std::path::PathBuf>) -> Arc<dyn WeChatBridge> {
    #[cfg(debug_assertions)]
    {
        if std::env::var("WECHAT_TOOL_MOCK").as_deref() == Ok("1") {
            return Arc::new(mock_bridge::DevMockBridge);
        }
    }
    Arc::new(PythonSidecarBridge::new(resource_dir))
}

#[tauri::command]
fn load_app_state(state: State<'_, AppState>) -> Result<AppSnapshotView, String> {
    let engine = lock_engine(&state.engine)?;
    Ok(engine.snapshot_view())
}

#[tauri::command]
async fn probe_environment(state: State<'_, AppState>) -> Result<AppSnapshotView, String> {
    let engine = Arc::clone(&state.engine);
    let bridge = Arc::clone(&state.bridge);
    tauri::async_runtime::spawn_blocking(move || {
        // Perform bridge I/O OUTSIDE the engine lock.
        let (env, status) = bridge.probe().map_err(|e| e.to_string())?;
        let mut guard = lock_engine(&engine)?;
        guard.apply_probe_result(env, status);
        Ok(guard.snapshot_view())
    })
    .await
    .map_err(|e| format!("后台任务失败: {}", e))?
}

#[tauri::command]
async fn refresh_contacts(state: State<'_, AppState>) -> Result<AppSnapshotView, String> {
    let engine = Arc::clone(&state.engine);
    let bridge = Arc::clone(&state.bridge);
    tauri::async_runtime::spawn_blocking(move || {
        // Perform bridge I/O OUTSIDE the engine lock.
        let (status, contacts, warnings) = bridge.fetch_contacts().map_err(|e| e.to_string())?;
        let mut guard = lock_engine(&engine)?;
        guard
            .apply_refreshed_contacts(status, contacts, warnings)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("后台任务失败: {}", e))?
}

#[tauri::command]
fn set_template(state: State<'_, AppState>, template: String) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    Ok(guard.set_template(template))
}

#[tauri::command]
fn toggle_recipient(
    state: State<'_, AppState>,
    row_id: String,
    selected: bool,
) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard
        .toggle_recipient(&row_id, selected)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_all_selected(state: State<'_, AppState>, selected: bool) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    Ok(guard.set_all_selected(selected))
}

#[tauri::command]
fn confirm_recipient_target(
    state: State<'_, AppState>,
    row_id: String,
) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard
        .confirm_recipient_target(&row_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn remove_recipient(state: State<'_, AppState>, row_id: String) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard.remove_recipient(&row_id).map_err(|e| e.to_string())
}

#[tauri::command]
fn update_altname(
    state: State<'_, AppState>,
    row_id: String,
    altname: String,
) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard
        .update_altname(&row_id, altname)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn import_paste(state: State<'_, AppState>, raw_text: String) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard.import_paste(&raw_text).map_err(|e| e.to_string())
}

#[tauri::command]
fn import_json_text(
    state: State<'_, AppState>,
    raw_json: String,
) -> Result<ImportJsonResponse, String> {
    let mut guard = lock_engine(&state.engine)?;
    let (snapshot, ignored_state_fields_count) =
        guard.import_json(&raw_json).map_err(|e| e.to_string())?;
    Ok(ImportJsonResponse {
        snapshot,
        ignored_state_fields_count,
    })
}

#[tauri::command]
fn resolve_conflict(
    state: State<'_, AppState>,
    conflict_id: String,
    resolution: ConflictResolution,
) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard
        .resolve_conflict(&conflict_id, resolution)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn bind_unmatched_altname(
    state: State<'_, AppState>,
    original_id: String,
    altname: String,
    target_row_id: Option<String>,
) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard
        .bind_unmatched_altname(&original_id, &altname, target_row_id.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn confirm_batch(state: State<'_, AppState>) -> Result<AppSnapshotView, String> {
    let engine = Arc::clone(&state.engine);
    let bridge = Arc::clone(&state.bridge);
    tauri::async_runtime::spawn_blocking(move || {
        // Fetch live account OUTSIDE the engine mutex.
        let live_status = bridge.check_account().map_err(|e| e.to_string())?;
        let mut guard = lock_engine(&engine)?;
        guard
            .confirm_batch_with_account(live_status)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("后台任务失败: {}", e))?
}

/// Starts or resumes the single active batch on a dedicated background thread.
/// ZERO bridge I/O (`check_account` / `send_message`) runs while holding the engine mutex,
/// so `pause_batch`, `stop_batch`, and live UI edits never block.
#[tauri::command]
async fn start_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    resume_confirmed: bool,
) -> Result<AppSnapshotView, String> {
    if !state.controller.try_begin_run() {
        return Err("当前已有批次正在执行，请勿重复启动".to_string());
    }

    let engine = Arc::clone(&state.engine);
    let controller = Arc::clone(&state.controller);
    let bridge = Arc::clone(&state.bridge);

    let initial_snapshot = tauri::async_runtime::spawn_blocking({
        let engine = Arc::clone(&engine);
        let controller = Arc::clone(&controller);
        let bridge = Arc::clone(&bridge);
        move || {
            let live_status = match bridge.check_account() {
                Ok(s) => s,
                Err(err) => {
                    if let Ok(mut guard) = lock_engine(&engine) {
                        let _ = guard.finalize_run();
                    } else {
                        controller.end_run();
                    }
                    return Err(err.to_string());
                }
            };
            let mut guard = match lock_engine(&engine) {
                Ok(g) => g,
                Err(err) => {
                    controller.end_run();
                    return Err(err);
                }
            };
            match guard.begin_run_with_account(live_status, resume_confirmed) {
                Ok(snap) => Ok(snap),
                Err(err) => {
                    let _ = guard.finalize_run();
                    Err(err.to_string())
                }
            }
        }
    })
    .await
    .map_err(|e| {
        controller.end_run();
        format!("后台任务失败: {}", e)
    })??;

    let _ = app.emit(BATCH_EVENT_NAME, &initial_snapshot);

    thread::spawn(move || {
        let run_result: Result<(), String> = (|| {
            loop {
                // Fast pre-check under lock (stop/pause/pending) before any bridge I/O.
                let pre_finished = {
                    let mut guard = lock_engine(&engine)?;
                    guard.check_pre_step().map_err(|e| e.to_string())?
                };
                if let Some(snap) = pre_finished {
                    let _ = app.emit(BATCH_EVENT_NAME, &snap);
                    return Ok(());
                }

                // Re-check account OUTSIDE the engine mutex so pause/stop remain instant.
                let acct_check = bridge.check_account();
                let next_step = {
                    let mut guard = lock_engine(&engine)?;
                    guard
                        .prepare_next_send_with_account(acct_check)
                        .map_err(|e| e.to_string())?
                };

                match next_step {
                    NextSendStep::Finished(snap) => {
                        let _ = app.emit(BATCH_EVENT_NAME, &snap);
                        return Ok(());
                    }
                    NextSendStep::Send(prepared) => {
                        if let Ok(guard) = lock_engine(&engine) {
                            let _ = app.emit(BATCH_EVENT_NAME, &guard.snapshot_view());
                        }
                        // Execute send OUTSIDE the engine mutex.
                        let outcome = bridge.send_message(prepared.request);
                        let (snap, should_continue) = {
                            let mut guard = lock_engine(&engine)?;
                            guard
                                .commit_send_outcome(prepared.index, outcome)
                                .map_err(|e| e.to_string())?
                        };
                        let _ = app.emit(BATCH_EVENT_NAME, &snap);
                        if !should_continue {
                            return Ok(());
                        }
                    }
                }
            }
        })();

        if let Err(err) = run_result {
            tracing::error!("batch runner exited with error: {err}");
        }
        // Finalize atomically under the engine lock so any late `stop_batch` is applied
        // before `running` becomes `false`.
        if let Ok(mut guard) = lock_engine(&engine) {
            let final_snap = guard.finalize_run();
            let _ = app.emit(BATCH_EVENT_NAME, &final_snap);
        } else {
            controller.end_run();
        }
    });

    Ok(initial_snapshot)
}

#[tauri::command]
fn pause_batch(state: State<'_, AppState>) -> Result<AppSnapshotView, String> {
    // Flip atomic flag immediately, then synchronize under the fast engine lock.
    if state.controller.is_running() {
        state.controller.request_pause();
    }
    let mut guard = lock_engine(&state.engine)?;
    Ok(guard.request_pause())
}

#[tauri::command]
fn stop_batch(state: State<'_, AppState>) -> Result<AppSnapshotView, String> {
    if state.controller.is_running() {
        state.controller.request_stop();
    }
    let mut guard = lock_engine(&state.engine)?;
    guard.request_stop().map_err(|e| e.to_string())
}

#[tauri::command]
fn clear_task(state: State<'_, AppState>) -> Result<AppSnapshotView, String> {
    let mut guard = lock_engine(&state.engine)?;
    guard.clear_task().map_err(|e| e.to_string())
}

pub fn run() {
    let app = tauri::Builder::default()
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let resource_dir = app.path().resource_dir().ok();

            let controller = BatchController::new();
            let store = LocalStore::new(data_dir);
            let engine = Arc::new(Mutex::new(BatchEngine::load(store, Arc::clone(&controller))));
            let bridge = select_bridge(resource_dir);

            app.manage(AppState {
                engine,
                controller,
                bridge,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_app_state,
            probe_environment,
            refresh_contacts,
            set_template,
            toggle_recipient,
            set_all_selected,
            confirm_recipient_target,
            remove_recipient,
            update_altname,
            import_paste,
            import_json_text,
            resolve_conflict,
            bind_unmatched_altname,
            confirm_batch,
            start_batch,
            pause_batch,
            stop_batch,
            clear_task,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Tauri application");

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::Exit) {
            if let Some(state) = app_handle.try_state::<AppState>() {
                state.controller.request_pause();
                state.bridge.shutdown();
            }
        }
    });
}
