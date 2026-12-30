use crate::ipc::{self, IpcEvent, IpcRequest, IpcResponse};
use crate::models::{
    sanitize_error_message, sort_vocabulary_by_hits, AppConfig, AppInfo, AsrProviderKind,
    ConnectionTestResult, CorrectionApplyMode, CorrectionRule, CorrectionRuleSource,
    CorrectionRuleStatus, DaemonPhase, DaemonStatus, FailedRecording, HistoryEntry, HistoryPage,
    HistoryQuery, PendingUpdateInfo, PendingVocabularyWord, PlaygroundResult, RemoteReleaseInfo,
    RetryFailedResult, SoundCue, SuppressedCorrection, SuppressedVocabularyWord, UpdateCheckResult,
    UserStats, APP_VERSION,
};
use crate::pricing::{self, PricingLedgerSnapshot};
use crate::storage::{self, Storage};
use crate::updater;
use base64::Engine;
use chrono::Local;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tokio_util::sync::CancellationToken;

pub const EVENT_STATUS_CHANGED: &str = "tosay://status-changed";
pub const EVENT_HISTORY_ADDED: &str = "tosay://history-added";
pub const EVENT_STATS_UPDATED: &str = "tosay://stats-updated";
pub const EVENT_CORRECTIONS_UPDATED: &str = "tosay://corrections-updated";
pub const EVENT_SUPPRESSED_CORRECTIONS_UPDATED: &str = "tosay://suppressed-corrections-updated";
pub const EVENT_VOCABULARY_UPDATED: &str = "tosay://vocabulary-updated";
pub const EVENT_PENDING_VOCABULARY_UPDATED: &str = "tosay://pending-vocabulary-updated";
pub const EVENT_SUPPRESSED_VOCABULARY_UPDATED: &str = "tosay://suppressed-vocabulary-updated";
pub const EVENT_LEARNING_APPLIED: &str = "tosay://learning-applied";
pub const EVENT_CONFIG_RELOADED: &str = "tosay://config-reloaded";
pub const EVENT_FAILED_RECORDINGS_UPDATED: &str = "tosay://failed-recordings-updated";
pub const EVENT_UPDATE_AVAILABLE: &str = "tosay://update-available";
pub const EVENT_UPDATE_DOWNLOAD_PROGRESS: &str = "tosay://update-download-progress";

struct UiState {
    storage: Arc<Storage>,
    cancel: CancellationToken,
}

/// Entry point for On-Demand UI Mode (`ToSay.exe --ui`).
/// Enforces single UI window instance, starts Tauri v2 desktop app, bridges daemon IPC events,
/// and exits cleanly when the window is closed so Windows reclaims 100% of WebView2 memory.
pub fn run_ui() {
    let storage = match Storage::open_default() {
        Ok(s) => Arc::new(s),
        Err(err) => {
            eprintln!("Failed to initialize ToSay storage: {err}");
            return;
        }
    };
    storage.init_logging("tosay-ui");
    if !storage::is_qa_isolated() {
        updater::cleanup_stale_updater_artifacts();
    }

    #[cfg(windows)]
    let _instance_guard = match UiSingleInstanceGuard::acquire() {
        Some(guard) => guard,
        None => {
            tracing::info!("Existing ToSay UI window brought to foreground; exiting duplicate --ui.");
            return;
        }
    };

    let cancel = CancellationToken::new();
    let state = UiState {
        storage: Arc::clone(&storage),
        cancel: cancel.clone(),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            if storage::is_qa_isolated() {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.set_title(storage::active_ui_window_title());
                }
            }
            let handle = app.handle().clone();
            let bridge_cancel = cancel.clone();
            let bridge_storage = Arc::clone(&storage);
            tauri::async_runtime::spawn(async move {
                run_ipc_event_bridge(handle, bridge_storage, bridge_cancel).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_daemon_status,
            get_app_info,
            get_config,
            save_config,
            set_launch_at_startup,
            set_polish_enabled,
            set_asr_provider,
            get_prompt,
            save_prompt,
            reset_default_prompt,
            get_vocabulary,
            save_vocabulary,
            delete_vocabulary_word,
            get_pending_vocabulary,
            accept_pending_vocabulary_word,
            reject_pending_vocabulary_word,
            get_suppressed_vocabulary,
            remove_suppressed_vocabulary_word,
            clear_suppressed_vocabulary,
            get_corrections,
            save_corrections,
            add_correction,
            delete_correction,
            toggle_correction,
            set_correction_mode,
            promote_correction_candidate,
            get_suppressed_corrections,
            remove_suppressed_correction,
            clear_suppressed_corrections,
            undo_learning,
            get_stats,
            get_history,
            get_inbox,
            resolve_inbox,
            get_draft,
            draft_action,
            delete_history_entry,
            get_failed_recordings,
            get_failed_recording_audio,
            retry_failed_recording,
            delete_failed_recording,
            clear_failed_recordings,
            copy_text,
            test_polish,
            test_asr_connection,
            test_llm_connection,
            list_input_devices,
            preview_sound,
            open_data_dir,
            open_external_url,
            check_pending_update,
            check_remote_update,
            download_remote_update,
            apply_pending_update,
            get_pricing_ledger,
            recalculate_costs,
        ])
        .build(tauri::generate_context!());

    match app {
        Ok(app) => {
            app.run(|app_handle, event| {
                if let RunEvent::Exit = event {
                    if let Some(state) = app_handle.try_state::<UiState>() {
                        state.cancel.cancel();
                    }
                }
            });
        }
        Err(err) => {
            tracing::error!("Failed to launch ToSay UI: {}", sanitize_error_message(&err.to_string()));
        }
    }
}

async fn run_ipc_event_bridge(
    handle: AppHandle,
    storage: Arc<Storage>,
    cancel: CancellationToken,
) {
    use tokio::time::{sleep, Duration};

    loop {
        if cancel.is_cancelled() {
            break;
        }
        #[cfg(windows)]
        {
            let h = handle.clone();
            let st = Arc::clone(&storage);
            let res = ipc::subscribe_events(ipc::active_pipe_name(), cancel.clone(), move |event| match event
            {
                IpcEvent::StatusChanged { status } => {
                    let _ = h.emit(EVENT_STATUS_CHANGED, status);
                }
                IpcEvent::PhaseChanged { .. } => {
                    // Refresh status via event on phase transitions when needed
                }
                IpcEvent::DraftChanged { draft } => {
                    let _ = h.emit("tosay://draft-changed", draft);
                }
                IpcEvent::HistoryAdded { entry, pasted } => {
                    let _ = h.emit(EVENT_HISTORY_ADDED, RetryFailedResult { entry, pasted });
                }
                IpcEvent::StatsUpdated { stats } => {
                    let _ = h.emit(EVENT_STATS_UPDATED, stats);
                }
                IpcEvent::CorrectionsUpdated { rules } => {
                    let _ = h.emit(EVENT_CORRECTIONS_UPDATED, rules);
                }
                IpcEvent::SuppressedCorrectionsUpdated { items } => {
                    let _ = h.emit(EVENT_SUPPRESSED_CORRECTIONS_UPDATED, items);
                }
                IpcEvent::VocabularyUpdated { words } => {
                    let _ = h.emit(EVENT_VOCABULARY_UPDATED, words);
                }
                IpcEvent::PendingVocabularyUpdated { items } => {
                    let _ = h.emit(EVENT_PENDING_VOCABULARY_UPDATED, items);
                }
                IpcEvent::SuppressedVocabularyUpdated { items } => {
                    let _ = h.emit(EVENT_SUPPRESSED_VOCABULARY_UPDATED, items);
                }
                IpcEvent::LearningApplied {
                    batch_id,
                    summary,
                    added_words,
                    candidate_words,
                    learned_rules,
                    candidate_rules,
                    disabled_rules,
                    rules_added,
                    words_added,
                } => {
                    let _ = h.emit(
                        EVENT_LEARNING_APPLIED,
                        serde_json::json!({
                            "batch_id": batch_id,
                            "summary": summary,
                            "added_words": added_words,
                            "candidate_words": candidate_words,
                            "learned_rules": learned_rules,
                            "candidate_rules": candidate_rules,
                            "disabled_rules": disabled_rules,
                            "rules_added": rules_added,
                            "words_added": words_added,
                        }),
                    );
                }
                IpcEvent::ConfigReloaded => {
                    let _ = h.emit(EVENT_CONFIG_RELOADED, ());
                }
                IpcEvent::FailedRecordingsUpdated { items } => {
                    let _ = h.emit(EVENT_FAILED_RECORDINGS_UPDATED, items);
                }
                IpcEvent::UpdateAvailable { update } => {
                    let _ = h.emit(EVENT_UPDATE_AVAILABLE, update);
                }
                IpcEvent::DaemonStopping => {
                    if let Ok(status) = offline_daemon_status(&st) {
                        let _ = h.emit(EVENT_STATUS_CHANGED, status);
                    }
                }
            })
            .await;

            if res.is_err() && !cancel.is_cancelled() {
                if let Ok(status) = offline_daemon_status(&storage) {
                    let _ = handle.emit(EVENT_STATUS_CHANGED, status);
                }
            }
        }

        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = sleep(Duration::from_secs(2)) => {}
        }
    }
}

fn offline_daemon_status(storage: &Storage) -> Result<DaemonStatus, String> {
    let cfg = storage.load_config().map_err(|e| e.to_string())?;
    let stats = storage.load_stats().unwrap_or_default();
    let pending_failed_count = storage.list_failed_recordings().map(|v| v.len()).unwrap_or(0);
    let (today_chars, today_recordings) = stats.today_summary();
    Ok(DaemonStatus {
        running: false,
        version: APP_VERSION.to_string(),
        phase: DaemonPhase::Idle,
        active_asr_provider: cfg.asr.active_provider,
        active_asr_model: cfg.active_asr_model().to_string(),
        asr_ready: cfg.has_ready_asr(),
        polish_enabled: cfg.llm.enabled,
        sounds_enabled: cfg.sounds.enabled,
        data_dir: storage.data_dir().to_string_lossy().into_owned(),
        is_portable: storage.is_portable(),
        today_chars,
        today_recordings,
        last_latency_ms: None,
        last_error: None,
        pending_failed_count,
    })
}

async fn notify_daemon_reload() {
    let _ = ipc::send_request(&IpcRequest::ReloadConfig).await;
}

// ---------------------------------------------------------------------------
// Tauri Commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn get_daemon_status(state: State<'_, UiState>) -> Result<DaemonStatus, String> {
    match ipc::send_request(&IpcRequest::GetStatus).await {
        Ok(IpcResponse::Status { status }) => Ok(status),
        _ => offline_daemon_status(&state.storage),
    }
}

#[tauri::command]
async fn get_app_info(state: State<'_, UiState>) -> Result<AppInfo, String> {
    Ok(state.storage.app_info())
}

#[tauri::command]
async fn get_config(state: State<'_, UiState>) -> Result<AppConfig, String> {
    let mut cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    if !storage::is_qa_isolated() {
        cfg.general.launch_at_startup = storage::is_launch_at_startup_enabled();
    }
    Ok(cfg)
}

#[tauri::command]
async fn save_config(state: State<'_, UiState>, config: AppConfig) -> Result<AppConfig, String> {
    storage::sync_launch_at_startup(config.general.launch_at_startup)
        .map_err(|e| format!("更新开机自动启动失败：{}", sanitize_error_message(&e.to_string())))?;
    state
        .storage
        .save_config(&config)
        .map_err(|e| sanitize_error_message(&e.to_string()))?;
    notify_daemon_reload().await;
    let mut saved = state
        .storage
        .load_config()
        .map_err(|e| sanitize_error_message(&e.to_string()))?;
    if !storage::is_qa_isolated() {
        saved.general.launch_at_startup = storage::is_launch_at_startup_enabled();
    }
    Ok(saved)
}

#[tauri::command]
async fn set_launch_at_startup(
    state: State<'_, UiState>,
    enabled: bool,
) -> Result<bool, String> {
    storage::sync_launch_at_startup(enabled)
        .map_err(|e| format!("设置开机自动启动失败：{}", sanitize_error_message(&e.to_string())))?;
    let actual = if storage::is_qa_isolated() {
        enabled
    } else {
        storage::is_launch_at_startup_enabled()
    };
    let mut cfg = state
        .storage
        .load_config()
        .map_err(|e| sanitize_error_message(&e.to_string()))?;
    cfg.general.launch_at_startup = actual;
    state
        .storage
        .save_config(&cfg)
        .map_err(|e| sanitize_error_message(&e.to_string()))?;
    notify_daemon_reload().await;
    Ok(actual)
}

#[tauri::command]
async fn set_polish_enabled(
    state: State<'_, UiState>,
    enabled: bool,
) -> Result<DaemonStatus, String> {
    if let Ok(IpcResponse::Status { status }) =
        ipc::send_request(&IpcRequest::SetPolishEnabled { enabled }).await
    {
        return Ok(status);
    }
    let mut cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    cfg.llm.enabled = enabled;
    state.storage.save_config(&cfg).map_err(|e| e.to_string())?;
    offline_daemon_status(&state.storage)
}

#[tauri::command]
async fn set_asr_provider(
    state: State<'_, UiState>,
    provider: AsrProviderKind,
) -> Result<DaemonStatus, String> {
    if let Ok(IpcResponse::Status { status }) =
        ipc::send_request(&IpcRequest::SetAsrProvider { provider }).await
    {
        return Ok(status);
    }
    let mut cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    cfg.asr.active_provider = provider;
    state.storage.save_config(&cfg).map_err(|e| e.to_string())?;
    offline_daemon_status(&state.storage)
}

#[tauri::command]
async fn get_prompt(state: State<'_, UiState>) -> Result<String, String> {
    state.storage.load_prompt().map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_prompt(state: State<'_, UiState>, content: String) -> Result<(), String> {
    state
        .storage
        .save_prompt(&content)
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(())
}

#[tauri::command]
async fn reset_default_prompt(state: State<'_, UiState>) -> Result<String, String> {
    let prompt = state
        .storage
        .reset_default_prompt()
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(prompt)
}

#[tauri::command]
async fn get_vocabulary(state: State<'_, UiState>) -> Result<Vec<String>, String> {
    state.storage.load_vocabulary().map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_vocabulary(
    state: State<'_, UiState>,
    words: Vec<String>,
) -> Result<Vec<String>, String> {
    let saved = state
        .storage
        .save_vocabulary(&words)
        .map_err(|e| e.to_string())?;
    // Manual vocabulary saves override suppression & clear matching pending entries.
    for w in &saved {
        let _ = state.storage.remove_suppressed_vocabulary(w);
        let _ = state.storage.remove_pending_vocabulary_word(w);
    }
    notify_daemon_reload().await;
    Ok(saved)
}

#[tauri::command]
async fn delete_vocabulary_word(
    state: State<'_, UiState>,
    word: String,
) -> Result<Vec<String>, String> {
    let saved = state
        .storage
        .delete_vocabulary_word(&word)
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(saved)
}

#[tauri::command]
async fn get_pending_vocabulary(
    state: State<'_, UiState>,
) -> Result<Vec<PendingVocabularyWord>, String> {
    state
        .storage
        .load_pending_vocabulary()
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn accept_pending_vocabulary_word(
    state: State<'_, UiState>,
    word: String,
) -> Result<Vec<String>, String> {
    let (vocab, _) = state
        .storage
        .accept_pending_vocabulary_word(&word)
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(vocab)
}

#[tauri::command]
async fn reject_pending_vocabulary_word(
    state: State<'_, UiState>,
    word: String,
) -> Result<Vec<PendingVocabularyWord>, String> {
    let (pending, _) = state
        .storage
        .reject_pending_vocabulary_word(&word)
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(pending)
}

#[tauri::command]
async fn get_suppressed_vocabulary(
    state: State<'_, UiState>,
) -> Result<Vec<SuppressedVocabularyWord>, String> {
    state
        .storage
        .load_suppressed_vocabulary()
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn remove_suppressed_vocabulary_word(
    state: State<'_, UiState>,
    word: String,
) -> Result<Vec<SuppressedVocabularyWord>, String> {
    let items = state
        .storage
        .remove_suppressed_vocabulary(&word)
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(items)
}

#[tauri::command]
async fn clear_suppressed_vocabulary(state: State<'_, UiState>) -> Result<(), String> {
    state
        .storage
        .clear_suppressed_vocabulary()
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(())
}

#[tauri::command]
async fn get_corrections(state: State<'_, UiState>) -> Result<Vec<CorrectionRule>, String> {
    state.storage.load_corrections().map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_corrections(
    state: State<'_, UiState>,
    rules: Vec<CorrectionRule>,
) -> Result<Vec<CorrectionRule>, String> {
    let saved = state
        .storage
        .save_corrections(&rules)
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(saved)
}

#[tauri::command]
async fn add_correction(
    state: State<'_, UiState>,
    wrong: String,
    correct: String,
    context_before: Option<String>,
    context_after: Option<String>,
    apply_mode: Option<CorrectionApplyMode>,
) -> Result<CorrectionRule, String> {
    let wrong_t = wrong.trim();
    let correct_t = correct.trim();
    if wrong_t.is_empty() || correct_t.is_empty() {
        return Err("原词与纠正词均不能为空".to_string());
    }
    if wrong_t == correct_t {
        return Err("原词与纠正词不能相同".to_string());
    }
    let (rule, _, _) = state
        .storage
        .upsert_correction_rule_with_options(
            wrong_t,
            correct_t,
            context_before.as_deref().unwrap_or(""),
            context_after.as_deref().unwrap_or(""),
            CorrectionRuleSource::Manual,
            apply_mode.unwrap_or(CorrectionApplyMode::HardReplace),
            CorrectionRuleStatus::Active,
        )
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(rule)
}

#[tauri::command]
async fn delete_correction(state: State<'_, UiState>, id: String) -> Result<bool, String> {
    let deleted = state
        .storage
        .delete_correction_rule(&id)
        .map_err(|e| e.to_string())?;
    if deleted {
        notify_daemon_reload().await;
    }
    Ok(deleted)
}

#[tauri::command]
async fn toggle_correction(
    state: State<'_, UiState>,
    id: String,
    enabled: bool,
) -> Result<Option<CorrectionRule>, String> {
    let updated = state
        .storage
        .toggle_correction_rule(&id, enabled)
        .map_err(|e| e.to_string())?;
    if updated.is_some() {
        notify_daemon_reload().await;
    }
    Ok(updated)
}

#[tauri::command]
async fn set_correction_mode(
    state: State<'_, UiState>,
    id: String,
    apply_mode: CorrectionApplyMode,
) -> Result<Option<CorrectionRule>, String> {
    let updated = state
        .storage
        .set_correction_rule_mode(&id, apply_mode)
        .map_err(|e| e.to_string())?;
    if updated.is_some() {
        notify_daemon_reload().await;
    }
    Ok(updated)
}

#[tauri::command]
async fn promote_correction_candidate(
    state: State<'_, UiState>,
    id: String,
) -> Result<Option<CorrectionRule>, String> {
    let updated = state
        .storage
        .promote_correction_candidate(&id)
        .map_err(|e| e.to_string())?;
    if updated.is_some() {
        notify_daemon_reload().await;
    }
    Ok(updated)
}

#[tauri::command]
async fn get_suppressed_corrections(
    state: State<'_, UiState>,
) -> Result<Vec<SuppressedCorrection>, String> {
    state
        .storage
        .load_suppressed_corrections()
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn remove_suppressed_correction(
    state: State<'_, UiState>,
    wrong: String,
    correct: String,
) -> Result<Vec<SuppressedCorrection>, String> {
    let items = state
        .storage
        .remove_suppressed_correction(&wrong, &correct)
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(items)
}

#[tauri::command]
async fn clear_suppressed_corrections(state: State<'_, UiState>) -> Result<(), String> {
    state
        .storage
        .clear_suppressed_corrections()
        .map_err(|e| e.to_string())?;
    notify_daemon_reload().await;
    Ok(())
}

#[tauri::command]
async fn undo_learning(batch_id: String) -> Result<bool, String> {
    let trimmed = batch_id.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    match ipc::send_request(&IpcRequest::UndoLearning {
        batch_id: trimmed.to_string(),
    })
    .await
    {
        Ok(IpcResponse::Bool { value }) => Ok(value),
        Ok(IpcResponse::Ok) => Ok(true),
        Ok(IpcResponse::Error { message }) => Err(message),
        Ok(_) => Ok(false),
        Err(err) => Err(format!(
            "后台守护进程未响应，无法撤销：{}",
            sanitize_error_message(&err.to_string())
        )),
    }
}

#[tauri::command]
async fn get_stats(state: State<'_, UiState>) -> Result<UserStats, String> {
    state.storage.load_stats().map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_inbox(state: State<'_, UiState>) -> Result<Vec<HistoryEntry>, String> {
    state.storage.inbox_entries().map_err(|e| e.to_string())
}

#[tauri::command]
async fn resolve_inbox(state: State<'_, UiState>, ids: Vec<String>) -> Result<(), String> {
    state.storage.resolve_inbox(&ids).map_err(|e| e.to_string())
}

async fn request_draft(req: IpcRequest) -> Result<crate::models::DictationDraft, String> {
    match ipc::send_request(&req).await {
        Ok(IpcResponse::Draft { draft }) => Ok(draft),
        Ok(IpcResponse::Error { message }) => Err(message),
        _ => Err("无法连接 ToSay 后台，请先启动应用".into()),
    }
}

#[tauri::command]
async fn get_draft() -> Result<crate::models::DictationDraft, String> {
    request_draft(IpcRequest::GetDraft).await
}

#[tauri::command]
async fn draft_action(action: crate::models::DraftAction) -> Result<crate::models::DictationDraft, String> {
    request_draft(IpcRequest::DraftAction { action }).await
}

#[tauri::command]
async fn get_history(
    state: State<'_, UiState>,
    query: HistoryQuery,
) -> Result<HistoryPage, String> {
    state
        .storage
        .query_history(&query)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_history_entry(state: State<'_, UiState>, id: String) -> Result<bool, String> {
    state
        .storage
        .delete_history_entry(&id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_failed_recordings(
    state: State<'_, UiState>,
) -> Result<Vec<FailedRecording>, String> {
    if let Ok(IpcResponse::FailedRecordings { items }) =
        ipc::send_request(&IpcRequest::ListFailedRecordings).await
    {
        return Ok(items);
    }
    state
        .storage
        .list_failed_recordings()
        .map_err(|e| sanitize_error_message(&e.to_string()))
}

#[tauri::command]
async fn get_failed_recording_audio(
    state: State<'_, UiState>,
    id: String,
) -> Result<String, String> {
    let bytes = state
        .storage
        .load_failed_recording_wav_bytes(&id)
        .map_err(|e| sanitize_error_message(&e.to_string()))?
        .ok_or_else(|| "音频文件不存在或已被清理".to_string())?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:audio/wav;base64,{encoded}"))
}

#[tauri::command]
async fn retry_failed_recording(
    app: AppHandle,
    state: State<'_, UiState>,
    id: String,
    provider: Option<AsrProviderKind>,
) -> Result<RetryFailedResult, String> {
    match ipc::send_request(&IpcRequest::RetryFailedRecording {
        id: id.clone(),
        provider,
    })
    .await
    {
        Ok(IpcResponse::RetryResult { result }) => return Ok(*result),
        Ok(IpcResponse::Error { message }) => return Err(message),
        Ok(_) => return Err("后台守护进程返回异常响应".to_string()),
        Err(_) => {
            // Daemon offline fallback: execute recovery directly in UI process so users can
            // still recover saved failed recordings even when daemon isn't running.
        }
    }

    let (meta, captured) = state
        .storage
        .load_failed_recording(&id)
        .map_err(|e| sanitize_error_message(&e.to_string()))?
        .ok_or_else(|| "该条失败录音已不存在或已被清理".to_string())?;

    let cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    let prompt = state
        .storage
        .load_prompt()
        .unwrap_or_else(|_| storage::DEFAULT_PROMPT.to_string());
    let vocab = state.storage.load_vocabulary().unwrap_or_default();
    let stats = state.storage.load_stats().unwrap_or_default();
    let ranked_vocab = sort_vocabulary_by_hits(&vocab, &stats.vocabulary_hits);
    let corrections = state.storage.load_corrections().unwrap_or_default();
    let cancel = CancellationToken::new();

    let asr_res = match crate::asr::transcribe_for_recovery(
        &captured,
        &cfg,
        &ranked_vocab,
        provider,
        cancel.clone(),
        |_| {},
    )
    .await
    {
        Ok(res) => res,
        Err(fail_err) => {
            let msg = fail_err.user_message();
            let _ = state
                .storage
                .update_failed_recording_attempt(&id, fail_err.attempted_providers, &msg);
            if let Ok(items) = state.storage.list_failed_recordings() {
                let _ = app.emit(EVENT_FAILED_RECORDINGS_UPDATED, items);
            }
            return Err(msg);
        }
    };

    if asr_res.raw_text.trim().is_empty() {
        return Err("未识别到有效语音内容".to_string());
    }

    let should_polish = !meta.force_raw
        && cfg.llm.enabled
        && asr_res.raw_text.trim().chars().count() >= cfg.llm.min_chars;

    let llm_res = if should_polish {
        Some(
            crate::llm::polish_streaming(
                &asr_res.raw_text,
                &prompt,
                &cfg,
                &ranked_vocab,
                &corrections,
                cancel,
                |_| {},
            )
            .await,
        )
    } else {
        None
    };

    let (final_text, polished, llm_provider, llm_model, llm_latency_ms, llm_usage, fallback_reason) =
        match llm_res {
            Some(llm) => (
                llm.final_text,
                llm.polished,
                Some(llm.provider),
                Some(llm.model),
                Some(llm.latency_ms),
                llm.usage,
                llm.fallback_reason,
            ),
            None => {
                let output = if cfg.correction.apply_enabled && !corrections.is_empty() {
                    crate::llm::apply_correction_rules(&asr_res.raw_text, &corrections)
                } else {
                    asr_res.raw_text.clone()
                };
                (output, false, None, None, None, None, None)
            }
        };

    write_clipboard_text(&final_text)?;

    let note = if let Some(from) = asr_res.fallback_from {
        format!(
            "补救自失败录音（{} → {}）",
            from.short_name_zh(),
            asr_res.provider.short_name_zh()
        )
    } else {
        "补救自失败录音".to_string()
    };

    let entry = HistoryEntry {
        delivery: Some(crate::models::HistoryDelivery::Copied),
        composed: false,
        id: uuid::Uuid::new_v4().to_string(),
        timestamp: Local::now().to_rfc3339(),
        target_app: meta.target_app,
        audio_duration_ms: captured.duration_ms,
        asr_provider: asr_res.provider,
        asr_model: asr_res.model,
        asr_usage: asr_res.usage,
        asr_latency_ms: asr_res.latency_ms,
        raw_text: asr_res.raw_text,
        polished,
        llm_provider,
        llm_model,
        llm_latency_ms,
        llm_usage,
        final_text,
        fallback_reason,
        asr_fallback_note: Some(note),
    };

    let updated_stats = state
        .storage
        .record_history_and_stats_with_vocab(
            &entry,
            false,
            &ranked_vocab,
            &cfg.pricing,
            cfg.history.max_entries,
        )
        .map_err(|err| {
            tracing::error!("Failed saving recovery history: {err}");
            "已复制，历史保存失败，录音已保留".to_string()
        })?;
    if let Some(updated_stats) = updated_stats {
        let _ = app.emit(EVENT_STATS_UPDATED, updated_stats);
    }
    let _ = state.storage.delete_failed_recording(&id);
    if let Ok(items) = state.storage.list_failed_recordings() {
        let _ = app.emit(EVENT_FAILED_RECORDINGS_UPDATED, items);
    }
    let result = RetryFailedResult {
        entry,
        pasted: false,
    };
    let _ = app.emit(EVENT_HISTORY_ADDED, &result);
    Ok(result)
}

#[tauri::command]
async fn delete_failed_recording(state: State<'_, UiState>, id: String) -> Result<bool, String> {
    if let Ok(IpcResponse::Bool { value }) =
        ipc::send_request(&IpcRequest::DeleteFailedRecording { id: id.clone() }).await
    {
        return Ok(value);
    }
    state
        .storage
        .delete_failed_recording(&id)
        .map_err(|e| sanitize_error_message(&e.to_string()))
}

#[tauri::command]
async fn clear_failed_recordings(state: State<'_, UiState>) -> Result<usize, String> {
    if let Ok(IpcResponse::Count { value }) =
        ipc::send_request(&IpcRequest::ClearFailedRecordings).await
    {
        return Ok(value);
    }
    state
        .storage
        .clear_failed_recordings()
        .map_err(|e| sanitize_error_message(&e.to_string()))
}

#[tauri::command]
async fn copy_text(text: String) -> Result<(), String> {
    write_clipboard_text(&text)
}

#[tauri::command]
async fn test_polish(
    state: State<'_, UiState>,
    raw_text: String,
    prompt_override: Option<String>,
) -> Result<PlaygroundResult, String> {
    let cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    let prompt = match prompt_override {
        Some(p) => p,
        None => state.storage.load_prompt().map_err(|e| e.to_string())?,
    };
    let vocab = state.storage.load_vocabulary().unwrap_or_default();
    let stats = state.storage.load_stats().unwrap_or_default();
    let ranked_vocab = crate::models::sort_vocabulary_by_hits(&vocab, &stats.vocabulary_hits);
    let corrections = state.storage.load_corrections().unwrap_or_default();
    crate::llm::test_polish_with_rules(&raw_text, &prompt, &cfg, &ranked_vocab, &corrections)
        .await
        .map_err(|e| sanitize_error_message(&e))
}

#[tauri::command]
async fn test_asr_connection(
    state: State<'_, UiState>,
    provider: AsrProviderKind,
) -> Result<ConnectionTestResult, String> {
    let cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    Ok(crate::asr::test_connection(provider, &cfg).await)
}

#[tauri::command]
async fn test_llm_connection(state: State<'_, UiState>) -> Result<ConnectionTestResult, String> {
    let cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    Ok(crate::llm::test_connection(&cfg).await)
}

#[tauri::command]
async fn list_input_devices() -> Result<Vec<String>, String> {
    Ok(crate::audio::list_input_devices())
}

#[tauri::command]
async fn preview_sound(state: State<'_, UiState>, cue: SoundCue) -> Result<(), String> {
    let cfg = state.storage.load_config().map_err(|e| e.to_string())?;
    crate::audio::play_sound_cue(cue, &cfg.sounds);
    Ok(())
}

#[tauri::command]
async fn open_data_dir(state: State<'_, UiState>) -> Result<(), String> {
    storage::open_folder_in_explorer(state.storage.data_dir()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_external_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| "无效的链接地址".to_string())?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err("仅允许打开安全的 HTTPS 外部链接".to_string());
    }
    open_url_in_browser(parsed.as_str())
}

#[tauri::command]
async fn check_pending_update() -> Result<Option<PendingUpdateInfo>, String> {
    Ok(updater::check_pending_update())
}

#[tauri::command]
async fn check_remote_update() -> Result<UpdateCheckResult, String> {
    let result = updater::check_remote_release_update().await;
    let _ = ipc::send_request(&IpcRequest::CheckUpdate).await;
    Ok(result)
}

#[tauri::command]
async fn download_remote_update(
    app: AppHandle,
    release: RemoteReleaseInfo,
) -> Result<PendingUpdateInfo, String> {
    let emitter = app.clone();
    let staged = updater::download_and_stage_remote_release(&release, move |progress| {
        let _ = emitter.emit(EVENT_UPDATE_DOWNLOAD_PROGRESS, progress);
    })
    .await?;
    let _ = ipc::send_request(&IpcRequest::CheckUpdate).await;
    let _ = app.emit(EVENT_UPDATE_AVAILABLE, Some(staged.clone()));
    Ok(staged)
}

#[tauri::command]
async fn apply_pending_update(app: AppHandle) -> Result<(), String> {
    let _info = updater::spawn_apply_pending_update(true)?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
async fn get_pricing_ledger() -> Result<PricingLedgerSnapshot, String> {
    Ok(pricing::get_pricing_ledger_snapshot())
}

#[tauri::command]
async fn recalculate_costs(state: State<'_, UiState>) -> Result<UserStats, String> {
    if let Ok(IpcResponse::Ok) = ipc::send_request(&IpcRequest::RecalculateCosts).await {
        return state.storage.load_stats().map_err(|e| e.to_string());
    }
    state
        .storage
        .recalculate_costs_from_ledger()
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Minimal Win32 helpers for UI process (clipboard + single-instance guard)
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn open_url_in_browser(url: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = format!("{url}\0").encode_utf16().collect();
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        return Err("无法调用默认浏览器打开链接".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_url_in_browser(_url: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn write_clipboard_text(text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return Err("无法打开系统剪贴板".to_string());
        }

        let result = (|| -> Result<(), String> {
            let _ = EmptyClipboard();
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                return Err("GlobalLock failed".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0))
                .map_err(|e| format!("SetClipboardData failed: {e}"))?;
            Ok(())
        })();

        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn write_clipboard_text(_text: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
struct UiSingleInstanceGuard {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl UiSingleInstanceGuard {
    fn acquire() -> Option<Self> {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
        };

        let mutex_name: Vec<u16> = format!("{}\0", storage::active_ui_mutex_name())
            .encode_utf16()
            .collect();
        let title: Vec<u16> = format!("{}\0", storage::active_ui_window_title())
            .encode_utf16()
            .collect();

        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
                    if !hwnd.0.is_null() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
                return None;
            }
            Some(Self { handle })
        }
    }
}

#[cfg(windows)]
impl Drop for UiSingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}
