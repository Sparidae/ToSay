mod draft;
use draft::DraftSession;
use crate::models::{DraftAction, HistoryDelivery};
use crate::asr::AsrSession;
use crate::audio::{ArmedRecording, ArmedStart, CaptureError, CaptureResult, WarmMicManager};
use crate::ipc::{self, IpcEvent, IpcRequest, IpcResponse};
use crate::models::{
    sanitize_error_message, sort_vocabulary_by_hits, AppConfig, AsrProviderKind, AsrResult,
    CorrectionApplyMode, CorrectionRule, CorrectionRuleSource, CorrectionRuleStatus, DaemonPhase,
    DaemonStatus, FailedRecording, HistoryEntry, InjectOutcome, LearningBatch, LlmResult,
    PendingUpdateInfo, RetryFailedResult, SoundCue, SuppressedCorrection, UserStats, APP_VERSION,
};
use crate::storage::{self, Storage};
use crate::win32::hotkey::{phase_to_u8, HotkeyAction, HotkeyEngine};
use crate::win32::inject;
use crate::win32::overlay::{
    asr_provider_overlay_label, OverlayAction, OverlayHandle, OverlayState, PendingCapsule,
    PendingStage,
};
use crate::win32::tray::{self, DaemonSingleInstanceGuard, TrayCommand, TrayHandle, TraySnapshot};
use crate::win32::watcher;
use chrono::Local;
use notify::{EventKind, RecursiveMode, Watcher};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, Notify};
use tokio_util::sync::CancellationToken;

/// The microphone has one owner. Stopped recordings keep their original position until
/// their paste (including clipboard restoration) finishes or the segment is discarded.
#[derive(Debug)]
struct PendingDictation {
    id: u64,
    started_at: Instant,
    stage: PendingStage,
    cancel: CancellationToken,
    use_raw: CancellationToken,
    output: Option<DictationOutput>,
}

#[derive(Debug)]
struct DictationOutput {
    audio_duration_ms: u64,
    asr: AsrResult,
    llm: Option<LlmResult>,
    asr_fallback_note: Option<String>,
    target: inject::TargetWindowInfo,
}

impl DictationOutput {
    // Recheck under the queue lock so a simultaneous completion never beats a requested skip.
    fn select_raw(&mut self) {
        if let Some(llm) = self.llm.as_mut() {
            llm.final_text.clone_from(&self.asr.raw_text);
            llm.polished = false;
            llm.fallback_reason = Some("已跳过润色".into());
        }
    }
}

#[derive(Debug)]
pub struct DictationStateMachine {
    phase: DaemonPhase,
    next_session_id: u64,
    active_session_id: Option<u64>,
    epoch: u64,
    pending: VecDeque<PendingDictation>,
    retry_raw: Option<CancellationToken>,
}

impl Default for DictationStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl DictationStateMachine {
    pub fn new() -> Self {
        Self {
            phase: DaemonPhase::Idle,
            next_session_id: 1,
            active_session_id: None,
            epoch: 0,
            pending: VecDeque::new(),
            retry_raw: None,
        }
    }

    pub fn phase(&self) -> DaemonPhase {
        if self.phase != DaemonPhase::Idle {
            return self.phase;
        }
        if self.polishing_id().is_some() {
            DaemonPhase::Polishing
        } else if self.transcribing_id().is_some() {
            DaemonPhase::Transcribing
        } else if !self.pending.is_empty() {
            DaemonPhase::Injecting
        } else {
            DaemonPhase::Idle
        }
    }

    fn polishing_id(&self) -> Option<u64> {
        self.pending.iter().find(|job| {
            matches!(job.stage, PendingStage::Polishing(_)) && !job.use_raw.is_cancelled()
        }).map(|job| job.id)
    }

    fn transcribing_id(&self) -> Option<u64> {
        self.pending.iter().find(|job| matches!(job.stage, PendingStage::Transcribing(_)))
            .map(|job| job.id)
    }

    fn enqueue(&mut self, id: u64, provider: AsrProviderKind, cancel: CancellationToken) -> CancellationToken {
        self.finish_session(id);
        let use_raw = cancel.child_token();
        self.pending.push_back(PendingDictation {
            id,
            started_at: Instant::now(),
            stage: PendingStage::Transcribing(asr_provider_overlay_label(provider)),
            use_raw: use_raw.clone(),
            cancel,
            output: None,
        });
        use_raw
    }

    fn use_raw(&self, id: u64) {
        if let Some(job) = self.pending.iter().find(|job| job.id == id
            && matches!(job.stage, PendingStage::Polishing(_) | PendingStage::Ready)) {
            job.use_raw.cancel();
        }
    }

    fn take_ready(&mut self) -> Option<(u64, DictationOutput, CancellationToken)> {
        if self.active_session_id.is_some() {
            return None;
        }
        let job = self.pending.front_mut()?;
        let mut output = job.output.take()?;
        if job.use_raw.is_cancelled() {
            output.select_raw();
        }
        job.stage = PendingStage::Injecting;
        Some((job.id, output, job.cancel.clone()))
    }

    fn remove_pending(&mut self, id: u64) -> bool {
        let Some(i) = self.pending.iter().position(|job| job.id == id) else {
            return false;
        };
        if let Some(job) = self.pending.remove(i) {
            job.cancel.cancel();
        }
        true
    }

    pub fn active_session_id(&self) -> Option<u64> {
        self.active_session_id
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn start_recording(&mut self) -> Option<u64> {
        if !matches!(self.phase, DaemonPhase::Idle | DaemonPhase::Error) {
            return None;
        }
        let id = self.next_session_id;
        self.next_session_id = self.next_session_id.saturating_add(1);
        self.active_session_id = Some(id);
        self.phase = DaemonPhase::Recording;
        Some(id)
    }

    pub fn stop_recording_to_transcribing(&mut self) -> Option<u64> {
        if self.phase != DaemonPhase::Recording {
            return None;
        }
        let id = self.active_session_id?;
        self.phase = DaemonPhase::Transcribing;
        Some(id)
    }

    /// Starts a recovery transcription session for a previously failed recording (skips Recording).
    pub fn start_retrying(&mut self) -> Option<u64> {
        if !matches!(self.phase(), DaemonPhase::Idle | DaemonPhase::Error) {
            return None;
        }
        let id = self.next_session_id;
        self.next_session_id = self.next_session_id.saturating_add(1);
        self.active_session_id = Some(id);
        self.phase = DaemonPhase::Transcribing;
        Some(id)
    }

    pub fn enter_polishing(&mut self, session_id: u64) -> bool {
        if self.phase == DaemonPhase::Transcribing && self.active_session_id == Some(session_id) {
            self.phase = DaemonPhase::Polishing;
            true
        } else {
            false
        }
    }

    pub fn enter_injecting(&mut self, session_id: u64) -> bool {
        if matches!(self.phase, DaemonPhase::Transcribing | DaemonPhase::Polishing)
            && self.active_session_id == Some(session_id)
        {
            self.phase = DaemonPhase::Injecting;
            true
        } else {
            false
        }
    }

    /// Releases the foreground slot. Submitted segments keep their own state.
    pub fn finish_session(&mut self, session_id: u64) -> bool {
        if self.active_session_id != Some(session_id) {
            return false;
        }
        self.active_session_id = None;
        self.phase = DaemonPhase::Idle;
        self.retry_raw = None;
        self.epoch = self.epoch.saturating_add(1);
        true
    }

    /// Aborts only the named foreground session without touching older segments.
    pub fn abort_session(&mut self, session_id: u64) -> bool {
        if self.active_session_id != Some(session_id) {
            return false;
        }
        self.active_session_id = None;
        self.phase = DaemonPhase::Idle;
        self.retry_raw = None;
        self.epoch = self.epoch.saturating_add(1);
        true
    }

    /// Cancels the foreground mic or an exclusive recovery. Normal background jobs use IDs.
    pub fn cancel_active(&mut self) -> Option<u64> {
        if !matches!(
            self.phase,
            DaemonPhase::Recording | DaemonPhase::Transcribing | DaemonPhase::Polishing
        ) {
            return None;
        }
        let id = self.active_session_id.take();
        self.phase = DaemonPhase::Idle;
        self.retry_raw = None;
        self.epoch = self.epoch.saturating_add(1);
        id
    }
}

const MAX_RECENT_LEARNING_BATCHES: usize = 20;

struct RuntimeData {
    config: AppConfig,
    prompt: String,
    vocabulary: Vec<String>,
    corrections: Vec<CorrectionRule>,
    suppressed_corrections: Vec<SuppressedCorrection>,
    recent_learning_batches: VecDeque<LearningBatch>,
    stats: UserStats,
    last_history: Option<HistoryEntry>,
    last_latency_ms: Option<u64>,
    last_error: Option<String>,
    launch_at_startup: bool,
    pending_update: Option<PendingUpdateInfo>,
    failed_recordings: Vec<FailedRecording>,
    /// Maps saved failed-recording IDs to the original foreground HWND (in-memory only, current OS session).
    failed_target_hwnds: HashMap<String, isize>,
    /// Suppresses duplicate self-triggered file-watcher reloads briefly after our own saves.
    last_self_save_at: Option<Instant>,
}

struct ActiveSession {
    session_id: u64,
    force_raw: bool,
    asr_provider: AsrProviderKind,
    cancel: CancellationToken,
    target: inject::TargetWindowInfo,
    capture: Option<ArmedRecording>,
    asr: Option<AsrSession>,
    level_task: Option<tokio::task::JoinHandle<()>>,
}

struct DaemonCtx {
    storage: Arc<Storage>,
    runtime: RwLock<RuntimeData>,
    state_machine: Mutex<DictationStateMachine>,
    active_session: Mutex<Option<ActiveSession>>,
    active_watcher_cancel: Mutex<Option<CancellationToken>>,
    mic_manager: WarmMicManager,
    phase_atomic: Arc<AtomicU8>,
    epoch_atomic: Arc<AtomicU64>,
    background_id: Arc<AtomicU64>,
    transcribing_id: Arc<AtomicU64>,
    output_ready: Notify,
    draft: Mutex<DraftSession>,
    draft_armed: Arc<AtomicBool>,
    event_tx: broadcast::Sender<IpcEvent>,
    overlay: OverlayHandle,
    hotkey: Option<HotkeyEngine>,
    tray: Option<TrayHandle>,
    shutdown_token: CancellationToken,
}

/// Formats a concrete, concise Chinese toast summary for Sub-pipeline B auto-learning,
/// ambiguous candidate staging, new-word candidate staging, and false-positive self-healing.
pub fn format_learning_summary(
    learned_rules: &[String],
    candidate_rules: &[String],
    added_words: &[String],
    candidate_words: &[String],
    disabled_rules: &[String],
) -> String {
    let other_total =
        learned_rules.len() + candidate_rules.len() + added_words.len() + candidate_words.len();
    if !disabled_rules.is_empty() {
        return match (disabled_rules.len(), other_total) {
            (1, 0) => format!("已自动禁用误纠错：{}", disabled_rules[0]),
            (d, 0) => format!("已自动禁用误纠错：{} 等 {} 条", disabled_rules[0], d),
            (_, n) => format!("已禁用误纠错：{} · 已学 {} 项", disabled_rules[0], n),
        };
    }

    let pending_total = candidate_rules.len() + candidate_words.len();
    match (learned_rules.len(), added_words.len(), candidate_rules.len(), candidate_words.len()) {
        (0, 0, 0, 0) => String::new(),
        (1, 0, 0, 0) => format!("已学语义纠错：{}", learned_rules[0]),
        (l, 0, 0, 0) => format!("已学语义纠错：{} 等 {} 条", learned_rules[0], l),
        (0, 1, 0, 0) => format!("已记新词：{}", added_words[0]),
        (0, 2, 0, 0) => format!("已记新词：{}、{}", added_words[0], added_words[1]),
        (0, w, 0, 0) => format!("已记新词：{}、{} 等 {} 个", added_words[0], added_words[1], w),
        (0, 0, 1, 0) => format!("待二次确认：{}", candidate_rules[0]),
        (0, 0, c, 0) => format!("待二次确认：{} 等 {} 条", candidate_rules[0], c),
        (0, 0, 0, 1) => format!("待确认新词：{}", candidate_words[0]),
        (0, 0, 0, cw) => format!("待确认新词：{} 等 {} 个", candidate_words[0], cw),
        (0, 0, _, _) => format!(
            "待确认：{} · 新词 {}",
            candidate_rules[0], candidate_words[0]
        ),
        (1, 1, 0, 0) => format!("已学：{} · 新词 {}", learned_rules[0], added_words[0]),
        (l, w, 0, 0) => format!(
            "已学：{} · 新词 {}（共 {} 项）",
            learned_rules[0],
            added_words[0],
            l + w
        ),
        (0, 1, 1, 0) => format!("待确认：{} · 新词 {}", candidate_rules[0], added_words[0]),
        (0, w, c, 0) => format!(
            "待确认：{} · 新词 {}（共 {} 项）",
            candidate_rules[0],
            added_words[0],
            c + w
        ),
        (0, _, _, _) => format!(
            "已记新词：{} · 待确认 {} 项",
            added_words[0], pending_total
        ),
        (_, 0, _, _) => format!(
            "已学：{} · 待确认 {} 项",
            learned_rules[0], pending_total
        ),
        (_, _, _, _) => format!(
            "已学：{} · 新词 {} · 待确认 {} 项",
            learned_rules[0], added_words[0], pending_total
        ),
    }
}

/// A user request to skip polishing leaves the recognition and its place in line intact.
async fn polish_or_raw(
    asr: &AsrResult,
    config: &AppConfig,
    use_raw: CancellationToken,
    polish: impl std::future::Future<Output = LlmResult>,
) -> LlmResult {
    let start = Instant::now();
    tokio::select! {
        biased;
        _ = use_raw.cancelled() => LlmResult {
            final_text: asr.raw_text.clone(),
            polished: false,
            latency_ms: start.elapsed().as_millis() as u64,
            usage: None,
            fallback_reason: Some("已跳过润色".into()),
            provider: config.llm.provider_preset.clone(),
            model: config.llm.model.clone(),
        },
        result = polish => result,
    }
}

fn apply_input_preference(cfg: &mut AppConfig, app: &str, prompt: &mut String, words: &mut Vec<String>) {
    if let Some(pref) = cfg.app_preferences.get(&app.to_lowercase()) {
        if let Some(enabled) = pref.polish {
            cfg.llm.enabled = enabled;
        }
        if !pref.model.trim().is_empty() {
            cfg.llm.model = pref.model.trim().to_owned();
        }
        if !pref.prompt.trim().is_empty() {
            *prompt = pref.prompt.trim().to_owned();
        }
        extend_app_vocabulary(words, &pref.vocabulary);
    }
}

fn extend_app_vocabulary(words: &mut Vec<String>, extra: &[String]) {
    for word in extra.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !words.iter().any(|existing| existing == word) {
            words.push(word.to_owned());
        }
    }
}

impl DaemonCtx {
    fn sync_phase_atomics(&self, sm: &DictationStateMachine) {
        let phase = sm.phase();
        let raw_id = sm.polishing_id();
        let cancel_id = (phase == DaemonPhase::Transcribing)
            .then(|| sm.transcribing_id()).flatten();
        self.transcribing_id.store(cancel_id.unwrap_or(0), Ordering::Release);
        self.background_id.store(raw_id.unwrap_or(0), Ordering::Release);
        self.phase_atomic.store(phase_to_u8(phase), Ordering::Release);
        self.epoch_atomic.store(sm.epoch(), Ordering::Release);

        let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        let keys = &rt.config.hotkey;
        let shift_esc = crate::win32::hotkey::can_use_shift_esc(keys);
        let cancel = keys.cancel.trim();
        let shift_in_use = phase == DaemonPhase::Recording && {
            let active = self.active_session.lock().unwrap_or_else(|e| e.into_inner());
            let spec = if active.as_ref().is_some_and(|session| session.force_raw) {
                keys.raw_asr.as_deref().unwrap_or_default()
            } else {
                &keys.primary
            };
            crate::win32::hotkey::parse_hotkey(spec).is_some_and(|key| key.modifiers.shift.is_some())
        };
        let rows = sm.pending.iter().map(|job| {
            let hint = if Some(job.id) == raw_id {
                if phase != DaemonPhase::Recording && !cancel.is_empty() {
                    format!("{cancel} 原文")
                } else if shift_esc && shift_in_use {
                    "另按 Shift+Esc 原文".to_string()
                } else if shift_esc {
                    "Shift+Esc 原文".to_string()
                } else {
                    String::new()
                }
            } else if Some(job.id) == cancel_id && !cancel.is_empty() {
                format!("{cancel} 取消")
            } else {
                String::new()
            };
            PendingCapsule {
                id: job.id,
                stage: job.stage.clone(),
                started_at: job.started_at,
                hint,
            }
        }).collect();
        drop(rt);
        self.overlay.set_pending(rows);
        if sm.active_session_id.is_none() && sm.pending.front().is_some_and(|job| job.output.is_some()) {
            self.output_ready.notify_one();
        }
    }

    fn update_pending(&self, id: u64, change: impl FnOnce(&mut PendingDictation)) {
        let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = sm.pending.iter_mut().find(|job| job.id == id) else {
            return;
        };
        change(job);
        self.sync_phase_atomics(&sm);
        drop(sm);
        self.publish_status_and_tray(None);
    }

    fn start_ready_output(self: &Arc<Self>) {
        let (session_id, output, cancel) = {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            let Some(next) = sm.take_ready() else { return };
            self.sync_phase_atomics(&sm);
            next
        };
        let ctx = Arc::clone(self);
        tokio::spawn(async move {
            let _ = ctx.finalize_and_inject_result(
                session_id, output.audio_duration_ms, output.asr, output.llm,
                output.asr_fallback_note, output.target, None, &cancel,
            ).await;
        });
    }

    fn current_phase(&self) -> DaemonPhase {
        self.state_machine
            .lock()
            .map(|sm| sm.phase())
            .unwrap_or(DaemonPhase::Idle)
    }

    fn build_status(&self) -> DaemonStatus {
        let phase = self.current_phase();
        let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        let (today_chars, today_recordings) = rt.stats.today_summary();
        DaemonStatus {
            running: true,
            version: APP_VERSION.to_string(),
            phase,
            active_asr_provider: rt.config.asr.active_provider,
            active_asr_model: rt.config.active_asr_model().to_string(),
            asr_ready: rt.config.has_ready_asr(),
            polish_enabled: rt.config.llm.enabled,
            sounds_enabled: rt.config.sounds.enabled,
            data_dir: self.storage.data_dir().to_string_lossy().into_owned(),
            is_portable: self.storage.is_portable(),
            today_chars,
            today_recordings,
            last_latency_ms: rt.last_latency_ms,
            last_error: rt.last_error.clone(),
            pending_failed_count: rt.failed_recordings.len(),
        }
    }

    fn build_tray_snapshot(&self) -> TraySnapshot {
        let phase = self.current_phase();
        let collecting = self.collecting();
        let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        let (today_chars, today_recordings) = rt.stats.today_summary();
        TraySnapshot {
            collecting,
            phase,
            asr_ready: rt.config.has_ready_asr(),
            today_chars,
            today_recordings,
            active_asr_provider: rt.config.asr.active_provider,
            polish_enabled: rt.config.llm.enabled,
            auto_learn_enabled: rt.config.correction.auto_learn_enabled,
            soft_voice_boost: rt.config.audio.soft_voice_boost,
            sounds_enabled: rt.config.sounds.enabled,
            launch_at_startup: rt.launch_at_startup,
            pending_update_version: rt.pending_update.as_ref().map(|u| u.version.clone()),
            pending_failed_count: rt.failed_recordings.len(),
            latest_failed_duration_ms: rt
                .failed_recordings
                .first()
                .map(|f| f.audio_duration_ms)
                .unwrap_or(0),
        }
    }

    fn refresh_failed_recordings(&self, broadcast: bool) -> Vec<FailedRecording> {
        let items = self.storage.list_failed_recordings().unwrap_or_default();
        {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            let valid_ids: std::collections::HashSet<&str> =
                items.iter().map(|i| i.id.as_str()).collect();
            rt.failed_target_hwnds
                .retain(|k, _| valid_ids.contains(k.as_str()));
            rt.failed_recordings = items.clone();
        }
        if broadcast {
            let _ = self.event_tx.send(IpcEvent::FailedRecordingsUpdated {
                items: items.clone(),
            });
            self.publish_status_and_tray(None);
        }
        items
    }

    fn sync_pending_update(&self, broadcast_event: bool) -> Option<PendingUpdateInfo> {
        let latest = crate::updater::check_pending_update();
        let changed = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            if rt.pending_update != latest {
                rt.pending_update = latest.clone();
                true
            } else {
                false
            }
        };
        if changed {
            match &latest {
                Some(info) => tracing::info!(
                    "Detected pending update change: v{} (is_installer={})",
                    info.version,
                    info.is_installer
                ),
                None => tracing::info!("Detected pending update change: cleared"),
            }
            self.publish_status_and_tray(None);
            if broadcast_event {
                let _ = self.event_tx.send(IpcEvent::UpdateAvailable {
                    update: latest.clone(),
                });
            }
        }
        latest
    }

    fn cancel_post_paste_watcher(&self) {
        if let Ok(mut guard) = self.active_watcher_cancel.lock() {
            if let Some(tok) = guard.take() {
                tok.cancel();
            }
        }
    }

    fn publish_status_and_tray(&self, phase_msg: Option<String>) {
        let status = self.build_status();
        let snap = self.build_tray_snapshot();
        if let Some(ref tray) = self.tray {
            tray.update_snapshot(snap);
        }
        let _ = self.event_tx.send(IpcEvent::PhaseChanged {
            phase: status.phase,
            message: phase_msg,
        });
        let _ = self.event_tx.send(IpcEvent::StatusChanged { status });
    }

    fn play_cue(&self, cue: SoundCue) {
        let sounds_cfg = self
            .runtime
            .read()
            .map(|rt| rt.config.sounds.clone())
            .unwrap_or_default();
        crate::audio::play_sound_cue(cue, &sounds_cfg);
    }

    fn reload_from_disk(&self, emit_toast: bool) {
        let new_config = match self.storage.load_config() {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(
                    "Reload config failed: {}",
                    sanitize_error_message(&err.to_string())
                );
                return;
            }
        };
        let new_prompt = self
            .storage
            .load_prompt()
            .unwrap_or_else(|_| storage::DEFAULT_PROMPT.to_string());
        let new_vocab = self.storage.load_vocabulary().unwrap_or_default();
        let new_corrections = self.storage.load_corrections().unwrap_or_default();
        let new_suppressed = self.storage.load_suppressed_corrections().unwrap_or_default();
        let new_stats = self.storage.load_stats().unwrap_or_default();
        let new_last = self.storage.last_history_entry().ok().flatten();
        let autostart = storage::is_launch_at_startup_enabled();

        let (
            hotkey_changed,
            overlay_changed,
            release_warm_mic,
            vocab_changed,
            rules_changed,
            suppressed_changed,
        ) = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            let hk_changed = rt.config.hotkey != new_config.hotkey;
            let ov_changed = rt.config.overlay != new_config.overlay;
            let mic_release = rt.config.audio.input_device != new_config.audio.input_device
                || new_config.audio.retain_mic_idle_secs == 0;
            let v_changed = rt.vocabulary != new_vocab;
            let r_changed = rt.corrections != new_corrections;
            let s_changed = rt.suppressed_corrections != new_suppressed;
            rt.config = new_config.clone();
            rt.prompt = new_prompt;
            rt.vocabulary = new_vocab.clone();
            rt.corrections = new_corrections.clone();
            rt.suppressed_corrections = new_suppressed.clone();
            rt.stats = new_stats;
            if new_last.is_some() {
                rt.last_history = new_last;
            }
            rt.launch_at_startup = autostart;
            (hk_changed, ov_changed, mic_release, v_changed, r_changed, s_changed)
        };

        if release_warm_mic {
            self.mic_manager.release_if_warm();
        }
        if hotkey_changed {
            self.overlay.set_cancel_key(new_config.hotkey.cancel.clone());
            let sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            self.sync_phase_atomics(&sm);
            if let Some(ref hk) = self.hotkey {
                hk.update_config(new_config.hotkey.clone());
            }
        }
        if overlay_changed {
            self.overlay.update_config(new_config.overlay.clone());
        }
        if !new_config.correction.auto_learn_enabled {
            self.cancel_post_paste_watcher();
        }

        if vocab_changed {
            let _ = self.event_tx.send(IpcEvent::VocabularyUpdated { words: new_vocab });
        }
        if rules_changed {
            let _ = self.event_tx.send(IpcEvent::CorrectionsUpdated {
                rules: new_corrections,
            });
        }
        if suppressed_changed {
            let _ = self.event_tx.send(IpcEvent::SuppressedCorrectionsUpdated {
                items: new_suppressed,
            });
        }
        let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        self.publish_status_and_tray(None);
        tracing::info!("Reloaded config, prompt, vocabulary, and corrections from disk");

        if emit_toast && self.current_phase() == DaemonPhase::Idle {
            self.overlay.set_state(OverlayState::ToastInfo {
                text: "配置已重新加载".to_string(),
                duration_ms: 1600,
            });
        }
    }

    fn set_polish_enabled(&self, enabled: bool) -> DaemonStatus {
        let updated_cfg = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            if rt.config.llm.enabled != enabled {
                rt.config.llm.enabled = enabled;
                rt.last_self_save_at = Some(Instant::now());
                Some(rt.config.clone())
            } else {
                None
            }
        };
        if let Some(cfg) = updated_cfg {
            if let Err(err) = self.storage.save_config(&cfg) {
                tracing::warn!("Failed saving polish toggle: {err}");
            }
            let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        }
        self.publish_status_and_tray(None);
        self.build_status()
    }

    fn set_asr_provider(&self, provider: AsrProviderKind) -> DaemonStatus {
        let updated_cfg = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            if rt.config.asr.active_provider != provider {
                rt.config.asr.active_provider = provider;
                rt.last_self_save_at = Some(Instant::now());
                Some(rt.config.clone())
            } else {
                None
            }
        };
        if let Some(cfg) = updated_cfg {
            if let Err(err) = self.storage.save_config(&cfg) {
                tracing::warn!("Failed saving ASR provider: {err}");
            }
            let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        }
        self.publish_status_and_tray(None);
        self.build_status()
    }

    fn set_auto_learn_enabled(&self, enabled: bool) {
        let updated_cfg = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            if rt.config.correction.auto_learn_enabled != enabled {
                rt.config.correction.auto_learn_enabled = enabled;
                rt.last_self_save_at = Some(Instant::now());
                Some(rt.config.clone())
            } else {
                None
            }
        };
        if !enabled {
            self.cancel_post_paste_watcher();
        }
        if let Some(cfg) = updated_cfg {
            if let Err(err) = self.storage.save_config(&cfg) {
                tracing::warn!("Failed saving auto_learn toggle: {err}");
            }
            let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        }
        self.publish_status_and_tray(None);
    }

    fn set_soft_voice_boost(&self, enabled: bool) {
        let updated_cfg = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            if rt.config.audio.soft_voice_boost != enabled {
                rt.config.audio.soft_voice_boost = enabled;
                rt.last_self_save_at = Some(Instant::now());
                Some(rt.config.clone())
            } else {
                None
            }
        };
        if let Some(cfg) = updated_cfg {
            if let Err(err) = self.storage.save_config(&cfg) {
                tracing::warn!("Failed saving soft_voice_boost toggle: {err}");
            }
            let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        }
        self.publish_status_and_tray(None);
    }

    fn set_sounds_enabled(&self, enabled: bool) -> DaemonStatus {
        let updated_cfg = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            if rt.config.sounds.enabled != enabled {
                rt.config.sounds.enabled = enabled;
                rt.last_self_save_at = Some(Instant::now());
                Some(rt.config.clone())
            } else {
                None
            }
        };
        if let Some(cfg) = updated_cfg {
            if let Err(err) = self.storage.save_config(&cfg) {
                tracing::warn!("Failed saving sounds toggle: {err}");
            }
            let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        }
        self.publish_status_and_tray(None);
        self.build_status()
    }

    fn toggle_launch_at_startup(&self) {
        let next = !storage::is_launch_at_startup_enabled();
        if let Err(err) = storage::sync_launch_at_startup(next) {
            tracing::warn!("Failed syncing launch_at_startup: {err}");
            self.overlay.set_state(OverlayState::ToastError {
                text: "开机自启设置失败".to_string(),
                duration_ms: 2400,
            });
            return;
        }
        let cfg = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            rt.launch_at_startup = next;
            rt.config.general.launch_at_startup = next;
            rt.last_self_save_at = Some(Instant::now());
            rt.config.clone()
        };
        let _ = self.storage.save_config(&cfg);
        let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        self.publish_status_and_tray(None);
    }

    fn copy_last_entry(&self, raw: bool) -> Result<String, String> {
        let cached = self
            .runtime
            .read()
            .ok()
            .and_then(|rt| rt.last_history.clone())
            .or_else(|| self.storage.last_history_entry().ok().flatten());

        let Some(entry) = cached else {
            return Err("暂无历史记录可复制".to_string());
        };
        let text = if raw {
            entry.raw_text
        } else {
            entry.final_text
        };
        if text.is_empty() {
            return Err("上次记录为空".to_string());
        }
        inject::write_clipboard_text(&text)?;
        Ok(text)
    }

    /// Records a completed dictation result, injects text (or writes safely to clipboard on
    /// cross-window recovery), updates history/stats, broadcasts IPC, and optionally starts the
    /// background UIA post-paste edit watcher (Sub-pipeline B).
    #[allow(clippy::too_many_arguments)]
    async fn finalize_and_inject_result(
        self: &Arc<Self>,
        session_id: u64,
        audio_duration_ms: u64,
        asr_res: AsrResult,
        llm_res: Option<LlmResult>,
        asr_fallback_note: Option<String>,
        target: inject::TargetWindowInfo,
        clipboard_only_target_app: Option<String>,
        session_cancel: &CancellationToken,
    ) -> Result<RetryFailedResult, String> {
        if session_cancel.is_cancelled() {
            self.abort_session_clean(session_id, None, false);
            return Err("识别已取消".into());
        }

        let (
            injection_cfg,
            pricing_cfg,
            max_history,
            correction_cfg,
            rules_snapshot,
            vocab_snapshot,
        ) = {
            let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
            (
                rt.config.injection.clone(),
                rt.config.pricing.clone(),
                rt.config.history.max_entries,
                rt.config.correction.clone(),
                rt.corrections.clone(),
                rt.vocabulary.clone(),
            )
        };

        let (
            final_text,
            polished,
            llm_provider,
            llm_model,
            llm_latency_ms,
            llm_usage,
            fallback_reason,
        ) = match llm_res {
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
                // Even when deslop is skipped/disabled/raw-ASR, apply deterministic correction
                // rules when `correction.apply_enabled` is true while preserving `raw_text`.
                let output = if correction_cfg.apply_enabled && !rules_snapshot.is_empty() {
                    crate::llm::apply_correction_rules(&asr_res.raw_text, &rules_snapshot)
                } else {
                    asr_res.raw_text.clone()
                };
                (output, false, None, None, None, None, None)
            }
        };

        if final_text.trim().is_empty() {
            self.abort_session_clean(session_id, None, false);
            return Err("识别结果为空".into());
        }

        // Only the queue head can own the clipboard. Recovery uses the exclusive foreground.
        let queued = {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            let queued = sm.pending.front().is_some_and(|job| {
                job.id == session_id && matches!(job.stage, PendingStage::Injecting)
            });
            if !queued && !sm.enter_injecting(session_id) {
                return Err("识别已取消".into());
            }
            self.sync_phase_atomics(&sm);
            queued
        };
        self.publish_status_and_tray(None);

        let collecting = queued && self.collecting();
        let is_clipboard_only = clipboard_only_target_app.is_some();
        let (copy_only, disable_learning) = {
            let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
            rt.config.app_preferences.get(&target.process_name.to_lowercase())
                .map(|p| (p.copy_only, p.disable_learning)).unwrap_or_default()
        };
        self.cancel_post_paste_watcher();
        let text_to_inject = final_text.clone();
        let target_app = target.process_name.clone();
        let inject_outcome = if collecting {
            self.append_segment(&asr_res.raw_text, &final_text);
            inject::InjectResult { outcome: InjectOutcome::Draft, target_app, target_hwnd: 0 }
        } else if let Some(orig_app) = clipboard_only_target_app {
            match tokio::task::spawn_blocking(move || inject::write_clipboard_text(&text_to_inject))
                .await
            {
                Ok(Ok(())) => inject::InjectResult {
                    outcome: InjectOutcome::CopiedElevatedFallback,
                    target_app: orig_app,
                    target_hwnd: 0,
                },
                Ok(Err(err)) => {
                    let clean_err = sanitize_error_message(&err);
                    tracing::error!("Recovery clipboard write failed: {clean_err}");
                    self.abort_session_clean(session_id, Some("复制失败，请重试".to_string()), true);
                    return Err("复制失败".into());
                }
                Err(join_err) => {
                    tracing::error!("Recovery clipboard task panicked: {join_err}");
                    self.abort_session_clean(session_id, Some("复制失败，请重试".to_string()), true);
                    return Err("复制失败".into());
                }
            }
        } else {
            match tokio::task::spawn_blocking(move || {
                if copy_only {
                    inject::write_clipboard_text(&text_to_inject).map(|_| inject::InjectResult {
                        outcome: InjectOutcome::CopiedElevatedFallback,
                        target_app: target.process_name,
                        target_hwnd: 0,
                    })
                } else {
                    inject::inject_text(&text_to_inject, &injection_cfg, target)
                }
            })
            .await
            .unwrap_or_else(|err| Err(err.to_string()))
            {
                Ok(res) => res,
                Err(message) => {
                    let err = sanitize_error_message(&message);
                    tracing::error!("Text injection failed: {err}");
                    if !queued {
                        self.abort_session_clean(session_id, Some("粘贴失败，请重试".into()), true);
                        return Err("粘贴失败".into());
                    }
                    inject::InjectResult {
                        outcome: InjectOutcome::Failed,
                        target_app,
                        target_hwnd: 0,
                    }
                }
            }
        };

        let pasted_hwnd = inject_outcome.target_hwnd;
        let pasted_text_for_watch = final_text.clone();
        let total_latency = asr_res
            .latency_ms
            .saturating_add(llm_latency_ms.unwrap_or(0));

        let entry = HistoryEntry {
            delivery: Some(match inject_outcome.outcome {
                InjectOutcome::Pasted => HistoryDelivery::Pasted,
                InjectOutcome::Draft => HistoryDelivery::Draft,
                InjectOutcome::CopiedElevatedFallback => HistoryDelivery::Copied,
                InjectOutcome::Failed | InjectOutcome::SkippedEmpty => HistoryDelivery::Failed,
            }),
            composed: false,
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: Local::now().to_rfc3339(),
            target_app: inject_outcome.target_app,
            audio_duration_ms,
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
            fallback_reason: fallback_reason.clone(),
            asr_fallback_note,
        };

        let pasted = matches!(inject_outcome.outcome, InjectOutcome::Pasted);
        let updated_stats = match self.storage.record_history_and_stats_with_vocab(
            &entry,
            pasted,
            &vocab_snapshot,
            &pricing_cfg,
            max_history,
        ) {
            Ok(stats) => stats,
            Err(err) => {
                tracing::error!("Failed saving history: {err}");
                let message = if collecting {
                    "已加入合稿，历史保存失败"
                } else if pasted {
                    "已发送粘贴指令，历史保存失败"
                } else {
                    "已复制，历史保存失败"
                };
                self.abort_session_clean(session_id, Some(message.into()), true);
                return Err(message.into());
            }
        };

        {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            rt.last_history = Some(entry.clone());
            rt.last_latency_ms = Some(total_latency);
            rt.last_error = None;
            if let Some(ref stats) = updated_stats {
                rt.stats = stats.clone();
            }
        }

        // Hold the queue position through history persistence as well as the clipboard write.
        let can_learn = {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            if queued {
                sm.remove_pending(session_id);
            } else {
                let mut active = self.active_session.lock().unwrap_or_else(|e| e.into_inner());
                if active.as_ref().map(|a| a.session_id) == Some(session_id) {
                    *active = None;
                }
                sm.finish_session(session_id);
                self.overlay.set_polish_tokens(0);
                self.overlay.hide();
            }
            self.sync_phase_atomics(&sm);
            sm.phase() == DaemonPhase::Idle
        };

        match inject_outcome.outcome {
            InjectOutcome::CopiedElevatedFallback => {
                self.play_cue(SoundCue::Success);
                let msg = if is_clipboard_only {
                    "补救成功，已复制到剪贴板 (Ctrl+V)".to_string()
                } else {
                    "未自动粘贴 · 可从收件箱取回".to_string()
                };
                self.overlay.set_state(OverlayState::ToastSuccess {
                    text: msg,
                    duration_ms: 3_000,
                });
            }
            InjectOutcome::Pasted => {
                self.play_cue(SoundCue::Success);
                if fallback_reason.is_some() && fallback_reason.as_deref() != Some("已跳过润色") {
                    self.overlay.set_state(OverlayState::ToastInfo {
                        text: if fallback_reason.as_deref().is_some_and(|s| s.contains("首字")) {
                            "等待超时 · 已上屏原文".into()
                        } else {
                            "润色异常，已上屏原文".into()
                        },
                        duration_ms: 2000,
                    });
                }

                // Sub-pipeline B: launch lightweight UIA post-paste edit watcher if enabled.
                if can_learn && !disable_learning && correction_cfg.auto_learn_enabled {
                    let triggered_rules = if correction_cfg.apply_enabled && !rules_snapshot.is_empty()
                    {
                        crate::llm::detect_triggered_correction_rules(
                            &entry.raw_text,
                            &entry.final_text,
                            &rules_snapshot,
                        )
                    } else {
                        Vec::new()
                    };
                    self.spawn_post_paste_learning(
                        pasted_text_for_watch,
                        pasted_hwnd,
                        triggered_rules,
                    );
                }
            }
            InjectOutcome::SkippedEmpty => {}
            InjectOutcome::Draft => self.play_cue(SoundCue::Success),
            InjectOutcome::Failed => {
                self.play_cue(SoundCue::Error);
                self.overlay.set_state(OverlayState::ToastError {
                    text: "粘贴失败 · 已保存到收件箱".into(),
                    duration_ms: 3000,
                });
            }
        }

        let _ = self.event_tx.send(IpcEvent::HistoryAdded {
            entry: entry.clone(),
            pasted,
        });
        if let Some(stats) = updated_stats {
            let _ = self.event_tx.send(IpcEvent::StatsUpdated { stats });
        }
        self.publish_status_and_tray(None);
        Ok(RetryFailedResult { entry, pasted })
    }

    fn spawn_post_paste_learning(
        self: &Arc<Self>,
        pasted_text: String,
        target_hwnd: isize,
        triggered_rules: Vec<CorrectionRule>,
    ) {
        let watch_cancel = self.shutdown_token.child_token();
        {
            let mut guard = self
                .active_watcher_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = guard.replace(watch_cancel.clone()) {
                prev.cancel();
            }
        }

        let (watch_window_ms, learn_settle_ms) = {
            let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
            (
                rt.config.correction.watch_window_ms,
                rt.config.correction.learn_settle_ms,
            )
        };

        let ctx = Arc::clone(self);
        tokio::spawn(async move {
            let Some(edited_text) = watcher::watch_post_paste_edit(
                pasted_text.clone(),
                target_hwnd,
                watch_window_ms,
                learn_settle_ms,
                watch_cancel.clone(),
            )
            .await
            else {
                return;
            };

            if watch_cancel.is_cancelled() {
                return;
            }

            // Step 1 (0-token self-healing): detect if the user manually reverted any rule
            // that fired on this dictation and automatically disable those misfiring rules.
            let reverted_rules = crate::llm::detect_reverted_correction_rules(
                &pasted_text,
                &edited_text,
                &triggered_rules,
            );
            let mut disabled_rule_ids: Vec<String> = Vec::new();
            let mut disabled_rules: Vec<String> = Vec::new();
            let mut rules_mutated = false;
            let mut suppressed_mutated = false;

            for rule in &reverted_rules {
                match ctx.storage.toggle_correction_rule(&rule.id, false) {
                    Ok(Some(disabled)) => {
                        rules_mutated = true;
                        disabled_rule_ids.push(disabled.id);
                        disabled_rules.push(format!("{} → {}", disabled.wrong, disabled.correct));
                        if let Err(err) = ctx.storage.add_suppressed_correction(
                            &disabled.wrong,
                            &disabled.correct,
                            "auto_disabled",
                        ) {
                            tracing::warn!(
                                "Failed recording auto-disabled rule suppression: {err}"
                            );
                        } else {
                            suppressed_mutated = true;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!("Failed auto-disabling misfiring correction rule: {err}");
                    }
                }
            }

            let pure_reversion = !reverted_rules.is_empty()
                && crate::llm::is_pure_rule_reversion(&pasted_text, &edited_text, &reverted_rules);

            let mut added_rule_ids: Vec<String> = Vec::new();
            let mut added_rule_pairs: Vec<(String, String)> = Vec::new();
            let mut incremented_rule_ids: Vec<String> = Vec::new();
            let mut learned_rules: Vec<String> = Vec::new();
            let mut candidate_rules: Vec<String> = Vec::new();
            let mut added_words: Vec<String> = Vec::new();
            let mut staged_words: Vec<String> = Vec::new();
            let mut candidate_words: Vec<String> = Vec::new();
            let mut pending_vocab_mutated = false;
            let mut updated_stats: Option<UserStats> = None;

            if pure_reversion {
                tracing::info!(
                    "Detected pure reversion of {} misfiring correction rule(s); auto-disabled with 0 LLM tokens",
                    disabled_rule_ids.len()
                );
            } else if crate::llm::is_plausible_edit_for_learning(&pasted_text, &edited_text) {
                let learning_inputs = {
                    let rt = ctx.runtime.read().unwrap_or_else(|e| e.into_inner());
                    if !rt.config.correction.auto_learn_enabled {
                        None
                    } else {
                        let latest_rules = if rules_mutated {
                            ctx.storage
                                .load_corrections()
                                .unwrap_or_else(|_| rt.corrections.clone())
                        } else {
                            rt.corrections.clone()
                        };
                        Some((
                            rt.config.clone(),
                            sort_vocabulary_by_hits(&rt.vocabulary, &rt.stats.vocabulary_hits),
                            latest_rules,
                        ))
                    }
                };

                if let Some((cfg_snapshot, vocab_snapshot, rules_snapshot)) = learning_inputs {
                    let suppressed_snapshot = ctx
                        .storage
                        .load_suppressed_corrections()
                        .unwrap_or_default();
                    let suppressed_vocab_snapshot = ctx
                        .storage
                        .load_suppressed_vocabulary()
                        .unwrap_or_default();
                    let recent_history_texts: Vec<String> = {
                        let all = ctx.storage.read_all_history().unwrap_or_default();
                        let start = all.len().saturating_sub(300);
                        all[start..]
                            .iter()
                            .map(|e| e.final_text.clone())
                            .filter(|t| !t.trim().is_empty())
                            .collect()
                    };

                    tracing::info!(
                        "Observed settled post-paste user edit; invoking Sub-pipeline B learner"
                    );
                    match crate::llm::learn_from_edit(
                        &pasted_text,
                        &edited_text,
                        &vocab_snapshot,
                        &rules_snapshot,
                        &suppressed_snapshot,
                        &suppressed_vocab_snapshot,
                        &recent_history_texts,
                        &cfg_snapshot,
                        watch_cancel.clone(),
                    )
                    .await
                    {
                        Ok(mut learning) => {
                            if watch_cancel.is_cancelled() {
                                return;
                            }
                            if !reverted_rules.is_empty() {
                                crate::llm::filter_reverted_learning_result(
                                    &mut learning,
                                    &reverted_rules,
                                );
                            }

                            for cand in &learning.rules {
                                let initial_status = if cand.is_ambiguous {
                                    CorrectionRuleStatus::Candidate
                                } else {
                                    CorrectionRuleStatus::Active
                                };
                                match ctx.storage.upsert_correction_rule_with_options(
                                    &cand.wrong,
                                    &cand.correct,
                                    &cand.context_before,
                                    &cand.context_after,
                                    CorrectionRuleSource::Auto,
                                    CorrectionApplyMode::SoftHint,
                                    initial_status,
                                ) {
                                    Ok((rule, is_new, promoted)) => {
                                        rules_mutated = true;
                                        if is_new {
                                            added_rule_ids.push(rule.id.clone());
                                            added_rule_pairs
                                                .push((rule.wrong.clone(), rule.correct.clone()));
                                        } else {
                                            incremented_rule_ids.push(rule.id.clone());
                                        }
                                        if rule.status == CorrectionRuleStatus::Candidate
                                            && !promoted
                                        {
                                            candidate_rules.push(format!(
                                                "{} → {}",
                                                rule.wrong, rule.correct
                                            ));
                                        } else if rule.enabled {
                                            learned_rules.push(format!(
                                                "{} → {}",
                                                rule.wrong, rule.correct
                                            ));
                                        }
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            "Failed persisting learned correction rule: {err}"
                                        );
                                    }
                                }
                            }

                            if !learning.new_words.is_empty() {
                                let sample_ctx: String =
                                    edited_text.trim().chars().take(60).collect();
                                for word in &learning.new_words {
                                    match ctx
                                        .storage
                                        .stage_pending_vocabulary_word(word, &sample_ctx)
                                    {
                                        Ok(Some((canonical, promoted, is_new_candidate))) => {
                                            pending_vocab_mutated = true;
                                            if promoted {
                                                added_words.push(canonical);
                                            } else {
                                                if is_new_candidate {
                                                    staged_words.push(canonical.clone());
                                                }
                                                candidate_words.push(canonical);
                                            }
                                        }
                                        Ok(None) => {}
                                        Err(err) => {
                                            tracing::warn!(
                                                "Failed staging candidate vocabulary word '{word}': {err}"
                                            );
                                        }
                                    }
                                }
                            }

                            // Always record transparent Sub-pipeline B token usage & cost when an LLM call ran.
                            if let Some(ref usage) = learning.usage {
                                updated_stats = ctx
                                    .storage
                                    .record_learning_stats(
                                        &learning.provider,
                                        &learning.model,
                                        learning.latency_ms,
                                        usage,
                                        learned_rules.len() as u64,
                                        added_words.len() as u64,
                                        &cfg_snapshot.pricing,
                                    )
                                    .ok();
                            }
                        }
                        Err(err) => {
                            tracing::debug!(
                                "Post-edit learning skipped/failed: {}",
                                sanitize_error_message(&err)
                            );
                        }
                    }
                }
            }

            if watch_cancel.is_cancelled() {
                return;
            }

            let rules_added = learned_rules.len();
            let words_added = added_words.len();

            let fresh_rules = if rules_mutated {
                ctx.storage.load_corrections().ok()
            } else {
                None
            };
            let fresh_suppressed = if suppressed_mutated {
                ctx.storage.load_suppressed_corrections().ok()
            } else {
                None
            };
            let fresh_vocab = if words_added > 0 {
                ctx.storage.load_vocabulary().ok()
            } else {
                None
            };
            let fresh_pending_vocab = if pending_vocab_mutated {
                ctx.storage.load_pending_vocabulary().ok()
            } else {
                None
            };

            let batch = LearningBatch {
                batch_id: uuid::Uuid::new_v4().to_string(),
                added_words: added_words.clone(),
                staged_words: staged_words.clone(),
                display_candidate_words: candidate_words.clone(),
                added_rule_ids,
                added_rule_pairs,
                incremented_rule_ids,
                disabled_rule_ids,
                display_rules: learned_rules.clone(),
                display_candidate_rules: candidate_rules.clone(),
                display_disabled_rules: disabled_rules.clone(),
            };
            let has_changes = !batch.is_empty();

            {
                let mut rt = ctx.runtime.write().unwrap_or_else(|e| e.into_inner());
                if rules_mutated || suppressed_mutated || words_added > 0 || pending_vocab_mutated {
                    rt.last_self_save_at = Some(Instant::now());
                }
                if let Some(ref r) = fresh_rules {
                    rt.corrections = r.clone();
                }
                if let Some(ref sup) = fresh_suppressed {
                    rt.suppressed_corrections = sup.clone();
                }
                if let Some(ref v) = fresh_vocab {
                    rt.vocabulary = v.clone();
                }
                if let Some(ref s) = updated_stats {
                    rt.stats = s.clone();
                }
                if has_changes {
                    rt.recent_learning_batches.push_back(batch.clone());
                    while rt.recent_learning_batches.len() > MAX_RECENT_LEARNING_BATCHES {
                        rt.recent_learning_batches.pop_front();
                    }
                }
            }

            if let Some(rules) = fresh_rules {
                let _ = ctx.event_tx.send(IpcEvent::CorrectionsUpdated { rules });
            }
            if let Some(items) = fresh_suppressed {
                let _ = ctx
                    .event_tx
                    .send(IpcEvent::SuppressedCorrectionsUpdated { items });
            }
            if let Some(words) = fresh_vocab {
                let _ = ctx.event_tx.send(IpcEvent::VocabularyUpdated { words });
            }
            if let Some(items) = fresh_pending_vocab {
                let _ = ctx
                    .event_tx
                    .send(IpcEvent::PendingVocabularyUpdated { items });
            }
            if let Some(stats) = updated_stats {
                let _ = ctx.event_tx.send(IpcEvent::StatsUpdated { stats });
            }

            if has_changes {
                let summary = format_learning_summary(
                    &learned_rules,
                    &candidate_rules,
                    &added_words,
                    &candidate_words,
                    &disabled_rules,
                );
                tracing::info!("Sub-pipeline B applied (batch {}): {summary}", batch.batch_id);
                let _ = ctx.event_tx.send(IpcEvent::LearningApplied {
                    batch_id: batch.batch_id.clone(),
                    summary: summary.clone(),
                    added_words,
                    candidate_words,
                    learned_rules,
                    candidate_rules,
                    disabled_rules,
                    rules_added,
                    words_added,
                });
                if ctx.current_phase() == DaemonPhase::Idle {
                    ctx.overlay.set_state(OverlayState::ToastLearning {
                        batch_id: batch.batch_id,
                        text: summary,
                        duration_ms: 5_500,
                    });
                }
            }
        });
    }

    /// Reverts a recent Sub-pipeline B learning batch cleanly (removing newly added words/rules
    /// and decrementing incremented confirmation counts), reloading in-memory state and broadcasting IPC.
    fn undo_learning_batch(&self, batch_id: &str) -> bool {
        let batch_opt = {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            rt.recent_learning_batches
                .iter()
                .position(|b| b.batch_id == batch_id)
                .and_then(|idx| rt.recent_learning_batches.remove(idx))
        };

        let Some(batch) = batch_opt else {
            tracing::debug!("Undo learning skipped: batch '{batch_id}' not found or already undone");
            return false;
        };

        if let Err(err) = self.storage.revert_learning_batch(&batch) {
            tracing::warn!("Failed reverting learning batch '{batch_id}': {err}");
            return false;
        }

        let fresh_vocab = self.storage.load_vocabulary().unwrap_or_default();
        let fresh_pending_vocab = self.storage.load_pending_vocabulary().unwrap_or_default();
        let fresh_suppressed_vocab = self
            .storage
            .load_suppressed_vocabulary()
            .unwrap_or_default();
        let fresh_rules = self.storage.load_corrections().unwrap_or_default();
        let fresh_suppressed = self
            .storage
            .load_suppressed_corrections()
            .unwrap_or_default();
        {
            let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            rt.last_self_save_at = Some(Instant::now());
            rt.vocabulary = fresh_vocab.clone();
            rt.corrections = fresh_rules.clone();
            rt.suppressed_corrections = fresh_suppressed.clone();
        }

        let _ = self
            .event_tx
            .send(IpcEvent::VocabularyUpdated { words: fresh_vocab });
        let _ = self.event_tx.send(IpcEvent::PendingVocabularyUpdated {
            items: fresh_pending_vocab,
        });
        let _ = self.event_tx.send(IpcEvent::SuppressedVocabularyUpdated {
            items: fresh_suppressed_vocab,
        });
        let _ = self
            .event_tx
            .send(IpcEvent::CorrectionsUpdated { rules: fresh_rules });
        let _ = self.event_tx.send(IpcEvent::SuppressedCorrectionsUpdated {
            items: fresh_suppressed,
        });
        let _ = self.event_tx.send(IpcEvent::ConfigReloaded);
        tracing::info!("Reverted learning batch '{batch_id}'");
        true
    }

    fn cleanup_active_session_resources(&self, mut session: ActiveSession) {
        session.cancel.cancel();
        if let Some(level_task) = session.level_task.take() {
            level_task.abort();
        }
        if let Some(asr) = session.asr.take() {
            asr.abort();
        }
        if let Some(capture) = session.capture.take() {
            let audio_cfg = self
                .runtime
                .read()
                .map(|rt| rt.config.audio.clone())
                .unwrap_or_default();
            // Transition back to warm standby (if configured) or release WASAPI stream immediately.
            tokio::task::spawn_blocking(move || {
                capture.cancel(&audio_cfg);
            });
        }
    }

    fn abort_session_clean(
        &self,
        session_id: u64,
        error_toast: Option<String>,
        play_error_sound: bool,
    ) {
        let taken = {
            let mut active = self.active_session.lock().unwrap_or_else(|e| e.into_inner());
            if active.as_ref().map(|a| a.session_id) == Some(session_id) {
                active.take()
            } else {
                None
            }
        };
        if let Some(s) = taken {
            self.cleanup_active_session_resources(s);
        }

        {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            if sm.abort_session(session_id) {
                self.overlay.set_audio_level(0.0);
                self.overlay.set_polish_tokens(0);
                self.overlay.hide();
            } else if !sm.remove_pending(session_id) {
                return;
            }
            self.sync_phase_atomics(&sm);
        }

        if let Some(ref msg) = error_toast {
            if let Ok(mut rt) = self.runtime.write() {
                rt.last_error = Some(msg.clone());
            }
            if play_error_sound {
                self.play_cue(SoundCue::Error);
            }
            self.overlay.set_state(OverlayState::ToastError {
                text: msg.clone(),
                duration_ms: 2800,
            });
        }

        self.publish_status_and_tray(error_toast);
    }

    fn abort_session_with_failed_recording(
        &self,
        session_id: u64,
        rec: &FailedRecording,
        full_error: &str,
        show_overlay_toast: bool,
    ) {
        let taken = {
            let mut active = self.active_session.lock().unwrap_or_else(|e| e.into_inner());
            if active.as_ref().map(|a| a.session_id) == Some(session_id) {
                active.take()
            } else {
                None
            }
        };
        if let Some(s) = taken {
            self.cleanup_active_session_resources(s);
        }

        {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            if sm.abort_session(session_id) {
                self.overlay.set_audio_level(0.0);
                self.overlay.set_polish_tokens(0);
                self.overlay.hide();
            } else if !sm.remove_pending(session_id) {
                return;
            }
            self.sync_phase_atomics(&sm);
        }

        if let Ok(mut rt) = self.runtime.write() {
            rt.last_error = Some(full_error.to_string());
        }

        if show_overlay_toast {
            self.play_cue(SoundCue::Error);
            let secs = rec.audio_duration_ms as f64 / 1000.0;
            let text = format!("识别失败 · 已暂存 {secs:.1}s 录音");
            self.overlay.set_state(if self.current_phase() == DaemonPhase::Idle {
                OverlayState::ToastFailedRecording { id: rec.id.clone(), text, duration_ms: 8_000 }
            } else {
                OverlayState::ToastInfo { text, duration_ms: 2800 }
            });
        }

        self.publish_status_and_tray(Some(full_error.to_string()));
    }

    /// Re-transcribes a temporarily saved failed recording through the full ASR -> LLM -> inject/copy
    /// pipeline, deleting its temp WAV immediately upon success.
    async fn retry_failed_recording(
        self: &Arc<Self>,
        id: &str,
        provider_override: Option<AsrProviderKind>,
        allow_auto_paste: bool,
        show_overlay_on_error: bool,
    ) -> Result<RetryFailedResult, String> {
        let (meta, captured) = match self.storage.load_failed_recording(id) {
            Ok(Some(pair)) => pair,
            Ok(None) => {
                self.refresh_failed_recordings(true);
                return Err("该条失败录音已不存在或已被清理".to_string());
            }
            Err(err) => {
                return Err(format!(
                    "读取暂存录音失败：{}",
                    sanitize_error_message(&err.to_string())
                ));
            }
        };

        let (mut cfg_snapshot, mut prompt_snapshot, mut vocab_snapshot, rules_snapshot, saved_hwnd) = {
            let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
            (
                rt.config.clone(),
                rt.prompt.clone(),
                sort_vocabulary_by_hits(&rt.vocabulary, &rt.stats.vocabulary_hits),
                rt.corrections.clone(),
                rt.failed_target_hwnds.get(id).copied().unwrap_or(0),
            )
        };

        let session_cancel = CancellationToken::new();
        apply_input_preference(&mut cfg_snapshot, &meta.target_app, &mut prompt_snapshot, &mut vocab_snapshot);
        let initial_provider = provider_override
            .unwrap_or(cfg_snapshot.asr.active_provider)
            .as_batch_provider();
        let session_id = {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            if self.composing() {
                return Err("请先完成或取消合稿".into());
            }
            let Some(sid) = sm.start_retrying() else {
                return Err("请等当前口述完成后再重试".into());
            };
            *self.active_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveSession {
                session_id: sid,
                force_raw: meta.force_raw,
                target: inject::TargetWindowInfo::default(),
                asr_provider: initial_provider,
                cancel: session_cancel.clone(),
                capture: None,
                asr: None,
                level_task: None,
            });
            self.overlay.set_audio_level(0.0);
            self.overlay.set_polish_tokens(0);
            self.overlay.set_state(OverlayState::Transcribing {
                started_at: Instant::now(),
                provider_label: asr_provider_overlay_label(initial_provider).to_string(),
            });
            self.sync_phase_atomics(&sm);
            sid
        };
        self.publish_status_and_tray(None);

        let ctx_for_switch = Arc::clone(self);
        let asr_res = match crate::asr::transcribe_for_recovery(
            &captured,
            &cfg_snapshot,
            &vocab_snapshot,
            provider_override,
            session_cancel.clone(),
            move |provider| {
                let sm = ctx_for_switch.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                if sm.active_session_id() != Some(session_id) {
                    return;
                }
                ctx_for_switch.overlay.set_state(OverlayState::Transcribing {
                    started_at: Instant::now(),
                    provider_label: asr_provider_overlay_label(provider).to_string(),
                });
            },
        )
        .await
        {
            Ok(res) => res,
            Err(fail_err) if fail_err.is_cancelled() => {
                self.abort_session_clean(session_id, None, false);
                return Err("识别已取消".to_string());
            }
            Err(fail_err) => {
                let msg = fail_err.user_message();
                tracing::warn!("Retry failed for recording {id}: {msg}");
                let updated_rec = self
                    .storage
                    .update_failed_recording_attempt(id, fail_err.attempted_providers, &msg)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| meta.clone());
                self.refresh_failed_recordings(true);
                self.abort_session_with_failed_recording(
                    session_id,
                    &updated_rec,
                    &msg,
                    show_overlay_on_error,
                );
                return Err(msg);
            }
        };

        if session_cancel.is_cancelled() {
            self.abort_session_clean(session_id, None, false);
            return Err("识别已取消".to_string());
        }

        if asr_res.raw_text.trim().is_empty() {
            let msg = "未识别到有效语音内容".to_string();
            let updated_rec = self
                .storage
                .update_failed_recording_attempt(id, vec![asr_res.provider], &msg)
                .ok()
                .flatten()
                .unwrap_or_else(|| meta.clone());
            self.refresh_failed_recordings(true);
            self.abort_session_with_failed_recording(
                session_id,
                &updated_rec,
                &msg,
                show_overlay_on_error,
            );
            return Err(msg);
        }

        let should_polish = !self.collecting() && !meta.force_raw
            && cfg_snapshot.llm.enabled
            && asr_res.raw_text.trim().chars().count() >= cfg_snapshot.llm.min_chars;

        let llm_res = if should_polish {
            let use_raw = session_cancel.child_token();
            let entered = {
                let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                let ok = sm.enter_polishing(session_id);
                if ok {
                    sm.retry_raw = Some(use_raw.clone());
                    self.overlay.set_polish_tokens(0);
                    self.overlay.set_state(OverlayState::Polishing { started_at: Instant::now() });
                }
                self.sync_phase_atomics(&sm);
                ok
            };
            if !entered || session_cancel.is_cancelled() {
                self.abort_session_clean(session_id, None, false);
                return Err("识别已取消".to_string());
            }

            self.publish_status_and_tray(None);

            let polish_sink = self.overlay.polish_tokens_sink();
            let res = polish_or_raw(&asr_res, &cfg_snapshot, use_raw, crate::llm::polish_streaming(
                &asr_res.raw_text,
                &prompt_snapshot,
                &cfg_snapshot,
                &vocab_snapshot,
                &rules_snapshot,
                session_cancel.clone(),
                move |token_count| {
                    polish_sink.store(token_count, Ordering::Relaxed);
                },
            )).await;

            if session_cancel.is_cancelled() {
                self.abort_session_clean(session_id, None, false);
                return Err("识别已取消".to_string());
            }
            Some(res)
        } else {
            None
        };

        // Focus-safety check: only auto-paste when triggered from non-activating overlay AND
        // the exact original window is still focused; otherwise copy safely to clipboard.
        let target = if !self.collecting() && allow_auto_paste && saved_hwnd != 0 {
            tokio::task::spawn_blocking(inject::capture_foreground_window)
                .await
                .unwrap_or_default()
        } else {
            inject::TargetWindowInfo::default()
        };
        let clipboard_only_target_app = if target.hwnd != 0 && target.hwnd == saved_hwnd {
            None
        } else {
            Some(meta.target_app.clone())
        };

        let note = if let Some(from) = asr_res.fallback_from {
            format!(
                "补救自失败录音（{} → {}）",
                from.short_name_zh(),
                asr_res.provider.short_name_zh()
            )
        } else if asr_res.provider != meta.failed_provider {
            format!(
                "补救自失败录音（原 {} → {}）",
                meta.failed_provider.short_name_zh(),
                asr_res.provider.short_name_zh()
            )
        } else {
            "补救自失败录音".to_string()
        };

        let result = self
            .finalize_and_inject_result(
                session_id,
                captured.duration_ms,
                asr_res,
                llm_res,
                Some(note),
                target,
                clipboard_only_target_app,
                &session_cancel,
            )
            .await
            .map_err(|err| format!("{err}，录音已保留"))?;

        if let Err(err) = self.storage.delete_failed_recording(id) {
            tracing::warn!("Failed cleaning up recovered audio {id}: {err}");
        }
        self.refresh_failed_recordings(true);
        Ok(result)
    }

    fn activate_armed_recording(
        self: &Arc<Self>,
        session_id: u64,
        force_raw: bool,
        (cfg_snapshot, vocab_snapshot): (AppConfig, Vec<String>),
        session_cancel: CancellationToken,
        started: ArmedStart,
        target: inject::TargetWindowInfo,
    ) {
        let ArmedStart {
            session: capture_session,
            pcm_rx,
            mut level_rx,
            device_name,
            was_warm,
            prepare_ms,
            waited_first_frame_ms,
        } = started;

        let still_active = {
            let sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            !session_cancel.is_cancelled()
                && sm.phase() == DaemonPhase::Recording
                && sm.active_session_id() == Some(session_id)
        };
        if !still_active {
            let audio_cfg = cfg_snapshot.audio;
            tokio::task::spawn_blocking(move || {
                capture_session.cancel(&audio_cfg);
            });
            return;
        }

        let asr_session = crate::asr::start_session(
            &cfg_snapshot,
            &vocab_snapshot,
            pcm_rx,
            session_cancel.clone(),
        );

        // Forward live WASAPI RMS levels atomically to the pure Win32 overlay capsule.
        let level_sink = self.overlay.audio_level_sink();
        let level_cancel = session_cancel.clone();
        let level_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = level_cancel.cancelled() => break,
                    changed = level_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let lvl = *level_rx.borrow();
                        level_sink.store(lvl.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                    }
                }
            }
            level_sink.store(0.0f32.to_bits(), Ordering::Relaxed);
        });

        let mut stale_cleanup: Option<(ArmedRecording, AsrSession, tokio::task::JoinHandle<()>)> =
            None;
        {
            let sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            if session_cancel.is_cancelled()
                || sm.phase() != DaemonPhase::Recording
                || sm.active_session_id() != Some(session_id)
            {
                stale_cleanup = Some((capture_session, asr_session, level_task));
            } else {
                let mut active = self.active_session.lock().unwrap_or_else(|e| e.into_inner());
                *active = Some(ActiveSession {
                    session_id,
                    force_raw,
                    asr_provider: cfg_snapshot.asr.active_provider,
                    cancel: session_cancel,
                    target,
                    capture: Some(capture_session),
                    asr: Some(asr_session),
                    level_task: Some(level_task),
                });
                drop(active);
                self.sync_phase_atomics(&sm);
                // Publish readiness under the same lock as stop/cancel, never for a retired mic.
                self.overlay.set_state(OverlayState::Recording {
                    started_at: Instant::now(),
                    force_raw,
                });
            }
        }

        if let Some((cap, asr, lt)) = stale_cleanup {
            lt.abort();
            asr.abort();
            let audio_cfg = cfg_snapshot.audio;
            tokio::task::spawn_blocking(move || {
                cap.cancel(&audio_cfg);
            });
            return;
        }

        // Only play optional start cue and flip capsule to Recording AFTER hardware audio is ready.
        if cfg_snapshot.sounds.play_start_cue {
            self.play_cue(SoundCue::Start);
        }
        self.publish_status_and_tray(None);
        tracing::info!(
            "Session #{session_id} recording started on '{device_name}' (force_raw={force_raw}, warm={was_warm}, prepare_ms={prepare_ms}, first_frame_ms={waited_first_frame_ms})"
        );
    }

    async fn handle_hotkey_action(self: &Arc<Self>, action: HotkeyAction) {
        match action {
            HotkeyAction::PasteDraft => self.paste_draft().await,
            HotkeyAction::DisarmDraft => { let _ = self.change_draft(DraftAction::Cancel); }
            HotkeyAction::StartRecording { force_raw } => {
                if self.draft_armed.load(Ordering::Acquire) {
                    let _ = self.change_draft(DraftAction::Cancel);
                }
                // A new utterance must not be learned as an edit to the previous one.
                self.cancel_post_paste_watcher();

                let session_id = {
                    let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                    if self.composing() {
                        sm.epoch = sm.epoch.saturating_add(1);
                        self.sync_phase_atomics(&sm);
                        self.overlay.set_state(OverlayState::ToastInfo {
                            text: "正在合稿 · 请先取消生成再继续收集".into(),
                            duration_ms: 2400,
                        });
                        return;
                    }
                    let Some(id) = sm.start_recording() else {
                        sm.epoch = sm.epoch.saturating_add(1);
                        self.sync_phase_atomics(&sm);
                        return;
                    };
                    self.sync_phase_atomics(&sm);
                    id
                };

                // Pin the destination and its explicit vocabulary at the start of this utterance.
                let target = inject::capture_foreground_window();
                let (cfg_snapshot, mut vocab_snapshot) = {
                    let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
                    (
                        rt.config.clone(),
                        sort_vocabulary_by_hits(&rt.vocabulary, &rt.stats.vocabulary_hits),
                    )
                };

                if let Some(prefs) = cfg_snapshot.app_preferences.get(&target.process_name.to_lowercase()) {
                    extend_app_vocabulary(&mut vocab_snapshot, &prefs.vocabulary);
                }

                if !cfg_snapshot.has_ready_asr() {
                    self.abort_session_clean(
                        session_id,
                        Some("请先在「模型配置」设置语音识别".into()),
                        true,
                    );
                    return;
                }

                let session_cancel = CancellationToken::new();

                // Fast path: if WASAPI warm standby is already live (<1ms), jump straight to Recording
                // with zero "启动麦克风…" flash.
                if let Some(warm_started) = self.mic_manager.try_arm_warm(&cfg_snapshot.audio) {
                    self.activate_armed_recording(
                        session_id,
                        force_raw,
                        (cfg_snapshot, vocab_snapshot),
                        session_cancel,
                        warm_started,
                        target,
                    );
                    return;
                }

                // Cold path: show immediate visual feedback ("启动麦克风…") at 0ms while starting
                // WASAPI asynchronously off the daemon loop so Esc/stop remains instantly responsive.
                {
                    let mut active = self.active_session.lock().unwrap_or_else(|e| e.into_inner());
                    *active = Some(ActiveSession {
                        session_id,
                        force_raw,
                        asr_provider: cfg_snapshot.asr.active_provider,
                        target: target.clone(),
                        cancel: session_cancel.clone(),
                        capture: None,
                        asr: None,
                        level_task: None,
                    });
                }
                self.overlay
                    .set_state(OverlayState::PreparingMic { force_raw });
                self.publish_status_and_tray(None);

                let ctx = Arc::clone(self);
                tokio::spawn(async move {
                    let mic = ctx.mic_manager.clone();
                    let audio_cfg = cfg_snapshot.audio.clone();
                    let arm_cancel = session_cancel.clone();
                    let arm_res = tokio::task::spawn_blocking(move || {
                        mic.arm_cold_cancellable(&audio_cfg, &arm_cancel)
                    })
                    .await;

                    match arm_res {
                        Ok(Ok(cold_started)) => {
                            ctx.activate_armed_recording(
                                session_id,
                                force_raw,
                                (cfg_snapshot, vocab_snapshot),
                                session_cancel,
                                cold_started,
                                target,
                            );
                        }
                        Ok(Err(CaptureError::Cancelled)) => {
                            tracing::debug!(
                                "Session #{session_id} cold microphone startup cancelled"
                            );
                        }
                        Ok(Err(err)) => {
                            if !session_cancel.is_cancelled() {
                                let clean = sanitize_error_message(&err.to_string());
                                tracing::error!("Microphone capture failed to start: {clean}");
                                ctx.abort_session_clean(session_id, Some(clean), true);
                            }
                        }
                        Err(join_err) => {
                            if !session_cancel.is_cancelled() {
                                tracing::error!("Microphone startup task panicked: {join_err}");
                                ctx.abort_session_clean(
                                    session_id,
                                    Some("启动麦克风失败".to_string()),
                                    true,
                                );
                            }
                        }
                    }
                });
            }
            HotkeyAction::StopRecording => {
                let session_id = {
                    let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(id) = sm.stop_recording_to_transcribing() else {
                        return;
                    };
                    id
                };

                let (force_raw, asr_provider, session_cancel, initial_target, capture_opt, asr_opt, level_task_opt) = {
                    let mut active = self.active_session.lock().unwrap_or_else(|e| e.into_inner());
                    match active.as_mut() {
                        Some(a) if a.session_id == session_id => (
                            a.force_raw,
                            a.asr_provider,
                            a.cancel.clone(),
                            a.target.clone(),
                            a.capture.take(),
                            a.asr.take(),
                            a.level_task.take(),
                        ),
                        _ => {
                            drop(active);
                            self.abort_session_clean(session_id, None, false);
                            return;
                        }
                    }
                };

                if let Some(level_task) = level_task_opt {
                    level_task.abort();
                }
                self.overlay.set_audio_level(0.0);
                self.overlay.set_polish_tokens(0);

                let (Some(capture), Some(asr)) = (capture_opt, asr_opt) else {
                    self.abort_session_clean(session_id, None, false);
                    return;
                };

                let audio_cfg = self
                    .runtime
                    .read()
                    .map(|rt| rt.config.audio.clone())
                    .unwrap_or_default();

                let use_raw = {
                    let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                    self.active_session.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let skip = sm.enqueue(session_id, asr_provider, session_cancel.clone());
                    self.sync_phase_atomics(&sm);
                    self.overlay.hide();
                    skip
                };
                self.publish_status_and_tray(None);

                // Serialize the WASAPI handoff only. The next hotkey can arm as soon as Stop
                // has freed this worker; ASR and polishing continue independently afterwards.
                let capture_res = match tokio::task::spawn_blocking(move || capture.stop(&audio_cfg)).await {
                    Ok(captured) => captured,
                    Err(err) => {
                        asr.abort();
                        tracing::error!("Capture stop task failed: {err}");
                        self.abort_session_clean(session_id, Some("停止录音失败".into()), true);
                        return;
                    }
                };
                let ctx = Arc::clone(self);
                tokio::spawn(async move {
                    if session_cancel.is_cancelled() {
                        asr.abort();
                        ctx.abort_session_clean(session_id, None, false);
                        return;
                    }

                    let captured = match capture_res {
                        CaptureResult::Captured(audio) => audio,
                        CaptureResult::IgnoredTooShortOrSilent {
                            duration_ms,
                            peak_rms,
                            reason,
                        } => {
                            asr.abort();
                            tracing::info!(
                                "Session #{session_id} ignored ({reason:?}, duration={}ms, peak_rms={:.4})",
                                duration_ms,
                                peak_rms
                            );
                            ctx.abort_session_clean(session_id, None, false);
                            return;
                        }
                    };

                    ctx.play_cue(SoundCue::Stop);
                    let ctx_switch = Arc::clone(&ctx);
                    let asr_res = match asr
                        .finish_with_failover(&captured, move |backup_provider| {
                            ctx_switch.update_pending(session_id, |job| {
                                job.stage = PendingStage::Transcribing(
                                    asr_provider_overlay_label(backup_provider),
                                );
                                job.started_at = Instant::now();
                            });
                        })
                        .await
                    {
                        Ok(res) => res,
                        Err(fail_err) if fail_err.is_cancelled() => {
                            ctx.abort_session_clean(session_id, None, false);
                            return;
                        }
                        Err(fail_err) if fail_err.is_empty_transcript() => {
                            tracing::info!("Session #{session_id} ASR returned empty transcript");
                            ctx.abort_session_clean(session_id, None, false);
                            return;
                        }
                        Err(fail_err) => {
                            let msg = fail_err.user_message();
                            tracing::warn!(
                                "Session #{session_id} all ASR attempts failed ({:?}): {msg}",
                                fail_err.attempted_providers
                            );
                            match ctx.storage.save_failed_recording(
                                &captured,
                                &initial_target.process_name,
                                force_raw || ctx.collecting(),
                                fail_err.primary_provider,
                                fail_err.attempted_providers,
                                &msg,
                            ) {
                                Ok(rec) => {
                                    if !ctx.collecting() && initial_target.hwnd != 0 {
                                        if let Ok(mut rt) = ctx.runtime.write() {
                                            rt.failed_target_hwnds
                                                .insert(rec.id.clone(), initial_target.hwnd);
                                        }
                                    }
                                    ctx.refresh_failed_recordings(true);
                                    ctx.abort_session_with_failed_recording(
                                        session_id, &rec, &msg, true,
                                    );
                                }
                                Err(save_err) => {
                                    tracing::error!(
                                        "Failed persisting failed recording audio: {save_err}"
                                    );
                                    ctx.abort_session_clean(session_id, Some(msg), true);
                                }
                            }
                            return;
                        }
                    };

                    if session_cancel.is_cancelled() {
                        ctx.abort_session_clean(session_id, None, false);
                        return;
                    }

                    if asr_res.raw_text.trim().is_empty() {
                        ctx.abort_session_clean(session_id, None, false);
                        return;
                    }

                    let asr_fallback_note = asr_res.fallback_from.map(|from| {
                        format!(
                            "自动从 {} 切换至 {}",
                            from.display_name_zh(),
                            asr_res.provider.display_name_zh()
                        )
                    });

                    let (mut cfg_snapshot, mut prompt_snapshot, mut vocab_snapshot, rules_snapshot) = {
                        let rt = ctx.runtime.read().unwrap_or_else(|e| e.into_inner());
                        (
                            rt.config.clone(),
                            rt.prompt.clone(),
                            sort_vocabulary_by_hits(&rt.vocabulary, &rt.stats.vocabulary_hits),
                            rt.corrections.clone(),
                        )
                    };

                    apply_input_preference(
                        &mut cfg_snapshot, &initial_target.process_name, &mut prompt_snapshot, &mut vocab_snapshot,
                    );
                    let should_polish = !force_raw && !ctx.collecting()
                        && cfg_snapshot.llm.enabled
                        && asr_res.raw_text.trim().chars().count() >= cfg_snapshot.llm.min_chars;

                    let duration_ms = captured.duration_ms;
                    drop(captured);
                    let llm_res = if should_polish {
                        let tokens = Arc::new(AtomicUsize::new(0));
                        ctx.update_pending(session_id, |job| {
                            job.started_at = Instant::now();
                            job.stage = PendingStage::Polishing(Arc::clone(&tokens));
                        });
                        let polish = crate::llm::polish_streaming(
                            &asr_res.raw_text,
                            &prompt_snapshot,
                            &cfg_snapshot,
                            &vocab_snapshot,
                            &rules_snapshot,
                            session_cancel.clone(),
                            move |count| tokens.store(count, Ordering::Relaxed),
                        );
                        Some(polish_or_raw(&asr_res, &cfg_snapshot, use_raw, polish).await)
                    } else {
                        None
                    };

                    ctx.update_pending(session_id, |job| {
                        job.stage = PendingStage::Ready;
                        job.output = Some(DictationOutput {
                            audio_duration_ms: duration_ms,
                            asr: asr_res,
                            llm: llm_res,
                            asr_fallback_note,
                            target: initial_target,
                        });
                    });
                });
            }
            HotkeyAction::UseRaw { session_id } => {
                let sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                sm.use_raw(session_id);
                self.sync_phase_atomics(&sm);
            }
            HotkeyAction::CancelTranscription { session_id } => {
                let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                if sm.transcribing_id() != Some(session_id) {
                    return;
                }
                sm.remove_pending(session_id);
                self.sync_phase_atomics(&sm);
                drop(sm);
                self.publish_status_and_tray(Some("已取消识别".into()));
            }
            HotkeyAction::CancelSession => {
                let (id, session) = {
                    let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(raw) = &sm.retry_raw {
                        raw.cancel();
                        return;
                    }
                    let Some(id) = sm.cancel_active() else { return };
                    let session = self.active_session.lock().unwrap_or_else(|e| e.into_inner()).take();
                    self.overlay.hide();
                    self.sync_phase_atomics(&sm);
                    (id, session)
                };
                if let Some(mut session) = session {
                    let capture = session.capture.take();
                    self.cleanup_active_session_resources(session);
                    if let Some(capture) = capture {
                        let cfg = self.runtime.read().unwrap_or_else(|e| e.into_inner()).config.audio.clone();
                        let _ = tokio::task::spawn_blocking(move || capture.cancel(&cfg)).await;
                    }
                }
                tracing::info!("Session #{id} cancelled");
                self.publish_status_and_tray(Some("已取消".to_string()));
            }
        }
    }

    fn handle_tray_command(self: &Arc<Self>, cmd: TrayCommand) {
        match cmd {
            TrayCommand::ToggleDraft => {
                let enabled = !self.collecting();
                match self.change_draft(DraftAction::Collect { enabled }) {
                    Err(text) => self.overlay.set_state(OverlayState::ToastError { text, duration_ms: 2600 }),
                    Ok(_) if !enabled => self.overlay.set_state(OverlayState::ToastInfo {
                        text: "已暂停收集 · 打开多段合稿查看".into(), duration_ms: 2500,
                    }),
                    Ok(_) => self.overlay.hide(),
                }
            }
            TrayCommand::CopyInbox => {
                if self.current_phase() != DaemonPhase::Idle {
                    self.overlay.set_state(OverlayState::ToastInfo {
                        text: "请等当前口述完成再复制".into(), duration_ms: 2200,
                    });
                    return;
                }
                let result = self.storage.inbox_entries().map_err(|e| e.to_string()).and_then(|items| {
                    if items.is_empty() { return Ok("没有待取回的内容".to_string()); }
                    let text = items.iter().rev().map(|e| e.final_text.as_str()).collect::<Vec<_>>().join("\n");
                    inject::write_clipboard_text(&text)?;
                    Ok(format!("已按顺序复制 {} 条未上屏内容", items.len()))
                });
                self.overlay.set_state(match result {
                    Ok(text) => OverlayState::ToastInfo { text, duration_ms: 2000 },
                    Err(_) => OverlayState::ToastError { text: "复制失败 · 内容仍在收件箱".into(), duration_ms: 2600 },
                });
            }
            TrayCommand::OpenUi => {
                if let Err(err) = tray::spawn_ui_process() {
                    tracing::warn!("Failed opening UI: {err}");
                    self.overlay.set_state(OverlayState::ToastError {
                        text: "无法打开主界面".to_string(),
                        duration_ms: 2200,
                    });
                }
            }
            TrayCommand::ApplyPendingUpdate => {
                if self.current_phase() != DaemonPhase::Idle {
                    self.overlay.set_state(OverlayState::ToastInfo {
                        text: "请等口述完成后再更新".into(),
                        duration_ms: 2200,
                    });
                    return;
                }
                match crate::updater::spawn_apply_pending_update(false) {
                    Ok(info) => {
                        tracing::info!(
                            "Tray initiated manual update to v{}; shutting down daemon",
                            info.version
                        );
                        self.shutdown_token.cancel();
                    }
                    Err(err) => {
                        let clean = sanitize_error_message(&err);
                        tracing::warn!("Failed starting pending update from tray: {clean}");
                        self.overlay.set_state(OverlayState::ToastError {
                            text: clean,
                            duration_ms: 2800,
                        });
                    }
                }
            }
            TrayCommand::RetryLatestFailed => {
                let latest_id = self
                    .runtime
                    .read()
                    .ok()
                    .and_then(|rt| rt.failed_recordings.first().map(|f| f.id.clone()));
                if let Some(id) = latest_id {
                    let ctx = Arc::clone(self);
                    tokio::spawn(async move {
                        let _ = ctx.retry_failed_recording(&id, None, false, true).await;
                    });
                }
            }
            TrayCommand::RetryLatestFailedWith(provider) => {
                let latest_id = self
                    .runtime
                    .read()
                    .ok()
                    .and_then(|rt| rt.failed_recordings.first().map(|f| f.id.clone()));
                if let Some(id) = latest_id {
                    let ctx = Arc::clone(self);
                    tokio::spawn(async move {
                        let _ = ctx
                            .retry_failed_recording(&id, Some(provider), false, true)
                            .await;
                    });
                }
            }
            TrayCommand::DiscardLatestFailed => {
                let latest_id = self
                    .runtime
                    .read()
                    .ok()
                    .and_then(|rt| rt.failed_recordings.first().map(|f| f.id.clone()));
                if let Some(id) = latest_id {
                    let _ = self.storage.delete_failed_recording(&id);
                    self.refresh_failed_recordings(true);
                    self.overlay.set_state(OverlayState::ToastInfo {
                        text: "已丢弃该条失败录音".to_string(),
                        duration_ms: 1600,
                    });
                }
            }
            TrayCommand::CopyLastResult => match self.copy_last_entry(false) {
                Ok(_) => {
                    self.overlay.set_state(OverlayState::ToastInfo {
                        text: "已复制上次结果".to_string(),
                        duration_ms: 1600,
                    });
                }
                Err(msg) => {
                    self.overlay.set_state(OverlayState::ToastError {
                        text: msg,
                        duration_ms: 2000,
                    });
                }
            },
            TrayCommand::CopyLastRaw => match self.copy_last_entry(true) {
                Ok(_) => {
                    self.overlay.set_state(OverlayState::ToastInfo {
                        text: "已复制上次 ASR 原文".to_string(),
                        duration_ms: 1600,
                    });
                }
                Err(msg) => {
                    self.overlay.set_state(OverlayState::ToastError {
                        text: msg,
                        duration_ms: 2000,
                    });
                }
            },
            TrayCommand::TogglePolish => {
                let next = !self
                    .runtime
                    .read()
                    .map(|rt| rt.config.llm.enabled)
                    .unwrap_or(true);
                let _ = self.set_polish_enabled(next);
            }
            TrayCommand::ToggleAutoLearn => {
                let next = !self
                    .runtime
                    .read()
                    .map(|rt| rt.config.correction.auto_learn_enabled)
                    .unwrap_or(true);
                self.set_auto_learn_enabled(next);
            }
            TrayCommand::SetAsrProvider(provider) => {
                let _ = self.set_asr_provider(provider);
            }
            TrayCommand::ToggleSoftVoiceBoost => {
                let next = !self
                    .runtime
                    .read()
                    .map(|rt| rt.config.audio.soft_voice_boost)
                    .unwrap_or(true);
                self.set_soft_voice_boost(next);
            }
            TrayCommand::ToggleSounds => {
                let next = !self
                    .runtime
                    .read()
                    .map(|rt| rt.config.sounds.enabled)
                    .unwrap_or(true);
                let _ = self.set_sounds_enabled(next);
            }
            TrayCommand::ToggleLaunchAtStartup => {
                self.toggle_launch_at_startup();
            }
            TrayCommand::OpenDataDir => {
                if let Err(err) = storage::open_folder_in_explorer(self.storage.data_dir()) {
                    tracing::warn!("Failed opening data dir: {err}");
                }
            }
            TrayCommand::ReloadConfig => {
                self.reload_from_disk(true);
            }
            TrayCommand::Exit => {
                tracing::info!("Exit requested from system tray");
                self.shutdown_token.cancel();
            }
        }
    }

    async fn handle_ipc_request(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::GetDraft => IpcResponse::Draft { draft: self.draft_snapshot() },
            IpcRequest::DraftAction { action } => match self.change_draft(action) {
                Ok(draft) => IpcResponse::Draft { draft },
                Err(message) => IpcResponse::Error { message },
            },
            IpcRequest::Ping => IpcResponse::Pong {
                version: APP_VERSION.to_string(),
            },
            IpcRequest::GetStatus => IpcResponse::Status {
                status: self.build_status(),
            },
            IpcRequest::SetPolishEnabled { enabled } => IpcResponse::Status {
                status: self.set_polish_enabled(enabled),
            },
            IpcRequest::SetAsrProvider { provider } => IpcResponse::Status {
                status: self.set_asr_provider(provider),
            },
            IpcRequest::SetSoundsEnabled { enabled } => IpcResponse::Status {
                status: self.set_sounds_enabled(enabled),
            },
            IpcRequest::ReloadConfig => {
                self.reload_from_disk(false);
                IpcResponse::Ok
            }
            IpcRequest::CopyLastResult => match self.copy_last_entry(false) {
                Ok(text) => IpcResponse::Text { text },
                Err(message) => IpcResponse::Error { message },
            },
            IpcRequest::CopyLastRaw => match self.copy_last_entry(true) {
                Ok(text) => IpcResponse::Text { text },
                Err(message) => IpcResponse::Error { message },
            },
            IpcRequest::PlaySoundPreview { cue } => {
                self.play_cue(cue);
                IpcResponse::Ok
            }
            IpcRequest::UndoLearning { batch_id } => IpcResponse::Bool {
                value: self.undo_learning_batch(&batch_id),
            },
            IpcRequest::ListFailedRecordings => IpcResponse::FailedRecordings {
                items: self.refresh_failed_recordings(false),
            },
            IpcRequest::RetryFailedRecording { id, provider } => {
                match self
                    .retry_failed_recording(&id, provider, false, false)
                    .await
                {
                    Ok(result) => IpcResponse::RetryResult { result: Box::new(result) },
                    Err(message) => IpcResponse::Error { message },
                }
            }
            IpcRequest::DeleteFailedRecording { id } => {
                match self.storage.delete_failed_recording(&id) {
                    Ok(deleted) => {
                        self.refresh_failed_recordings(true);
                        IpcResponse::Bool { value: deleted }
                    }
                    Err(err) => IpcResponse::Error {
                        message: sanitize_error_message(&err.to_string()),
                    },
                }
            }
            IpcRequest::ClearFailedRecordings => match self.storage.clear_failed_recordings() {
                Ok(count) => {
                    self.refresh_failed_recordings(true);
                    IpcResponse::Count { value: count }
                }
                Err(err) => IpcResponse::Error {
                    message: sanitize_error_message(&err.to_string()),
                },
            },
            IpcRequest::CheckUpdate => IpcResponse::UpdateInfo {
                update: self.sync_pending_update(false),
            },
            IpcRequest::ApplyPendingUpdate { reopen_ui } => {
                if self.current_phase() != DaemonPhase::Idle {
                    return IpcResponse::Error { message: "请等口述完成后再更新".into() };
                }
                match crate::updater::spawn_apply_pending_update(reopen_ui) {
                    Ok(info) => {
                        tracing::info!(
                            "IPC initiated manual update to v{} (reopen_ui={reopen_ui}); scheduling graceful shutdown",
                            info.version
                        );
                        // Brief delay so IpcResponse::Ok flushes back to the caller before exiting.
                        let shutdown = self.shutdown_token.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            shutdown.cancel();
                        });
                        IpcResponse::Ok
                    }
                    Err(err) => IpcResponse::Error {
                        message: sanitize_error_message(&err),
                    },
                }
            }
            IpcRequest::RecalculateCosts => match self.storage.recalculate_costs_from_ledger() {
                Ok(stats) => {
                    {
                        let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
                        rt.stats = stats.clone();
                    }
                    let _ = self.event_tx.send(IpcEvent::StatsUpdated { stats });
                    self.publish_status_and_tray(None);
                    tracing::info!("Recalculated historical costs from official pricing ledger");
                    IpcResponse::Ok
                }
                Err(err) => IpcResponse::Error {
                    message: sanitize_error_message(&err.to_string()),
                },
            },
            IpcRequest::Shutdown => {
                tracing::info!("Shutdown requested over IPC");
                let shutdown = self.shutdown_token.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    shutdown.cancel();
                });
                IpcResponse::Ok
            }
            IpcRequest::SubscribeEvents => IpcResponse::Subscribed,
        }
    }
}

#[cfg(windows)]
fn enable_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

#[cfg(not(windows))]
fn enable_dpi_awareness() {}

fn is_watched_config_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "config.toml"
            | "prompt.txt"
            | "vocabulary.txt"
            | "corrections.json"
            | "suppressed_corrections.json"
    )
}

/// Entry point for ToSay Pure Win32 Daemon Mode (`ToSay.exe` without `--ui`).
/// Zero Tauri / Zero WebView2 initialized.
pub fn run_daemon() {
    enable_dpi_awareness();

    let storage = match Storage::open_default() {
        Ok(s) => Arc::new(s),
        Err(err) => {
            eprintln!("Failed to initialize ToSay storage: {err}");
            return;
        }
    };
    storage.init_logging("tosay-daemon");

    let silent = std::env::args().any(|arg| arg == "--silent");
    let _single_instance = match DaemonSingleInstanceGuard::acquire() {
        Some(guard) => guard,
        None if silent => return,
        None => {
            tracing::info!("ToSay daemon is already running; launching UI window instead.");
            let _ = tray::spawn_ui_process();
            return;
        }
    };

    let qa_isolated = storage::is_qa_isolated();
    if !qa_isolated {
        crate::updater::cleanup_stale_updater_artifacts();
    }

    tracing::info!(
        "Starting ToSay daemon v{} (data_dir={}, portable={}, qa_isolated={})",
        APP_VERSION,
        storage.data_dir().display(),
        storage.is_portable(),
        qa_isolated
    );

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("tosay-daemon-rt")
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(err) => {
            tracing::error!("Failed creating Tokio runtime: {err}");
            return;
        }
    };

    rt.block_on(async move {
        if let Err(err) = run_daemon_async(storage, silent).await {
            tracing::error!("ToSay daemon fatal error: {}", sanitize_error_message(&err));
        }
    });
}

async fn run_daemon_async(storage: Arc<Storage>, silent: bool) -> Result<(), String> {
    let config = storage
        .load_config()
        .map_err(|e| format!("load_config failed: {e}"))?;
    let asr_ready = config.has_ready_asr();
    let prompt = storage
        .load_prompt()
        .unwrap_or_else(|_| storage::DEFAULT_PROMPT.to_string());
    let vocabulary = storage.load_vocabulary().unwrap_or_default();
    let corrections = storage.load_corrections().unwrap_or_default();
    let suppressed_corrections = storage.load_suppressed_corrections().unwrap_or_default();
    let stats = match storage.ensure_pricing_ledger_synced() {
        Ok(Some(synced)) => {
            tracing::info!(
                "Auto-recalculated historical costs to pricing ledger v{}",
                crate::pricing::PRICING_LEDGER_VERSION
            );
            synced
        }
        Ok(None) => storage.load_stats().unwrap_or_default(),
        Err(err) => {
            tracing::warn!("Pricing ledger auto-sync failed: {err}");
            storage.load_stats().unwrap_or_default()
        }
    };
    let last_history = storage.last_history_entry().ok().flatten();
    let launch_at_startup = storage::is_launch_at_startup_enabled();
    let initial_pending_update = crate::updater::check_pending_update();
    let initial_failed_recordings = storage.list_failed_recordings().unwrap_or_default();

    let (today_chars, today_recordings) = stats.today_summary();
    let initial_tray = TraySnapshot {
        collecting: false,
        phase: DaemonPhase::Idle,
        asr_ready,
        today_chars,
        today_recordings,
        active_asr_provider: config.asr.active_provider,
        polish_enabled: config.llm.enabled,
        auto_learn_enabled: config.correction.auto_learn_enabled,
        soft_voice_boost: config.audio.soft_voice_boost,
        sounds_enabled: config.sounds.enabled,
        launch_at_startup,
        pending_update_version: initial_pending_update.as_ref().map(|u| u.version.clone()),
        pending_failed_count: initial_failed_recordings.len(),
        latest_failed_duration_ms: initial_failed_recordings
            .first()
            .map(|f| f.audio_duration_ms)
            .unwrap_or(0),
    };

    let phase_atomic = Arc::new(AtomicU8::new(phase_to_u8(DaemonPhase::Idle)));
    let epoch_atomic = Arc::new(AtomicU64::new(0));
    let background_id = Arc::new(AtomicU64::new(0));
    let transcribing_id = Arc::new(AtomicU64::new(0));
    let (event_tx, _event_rx) = broadcast::channel::<IpcEvent>(64);
    let (hotkey_tx, mut hotkey_rx) = mpsc::unbounded_channel::<HotkeyAction>();
    let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayCommand>();
    let (overlay_tx, mut overlay_rx) = mpsc::unbounded_channel::<OverlayAction>();
    let (reload_tx, mut reload_rx) = mpsc::unbounded_channel::<()>();
    let (update_watch_tx, mut update_watch_rx) = mpsc::unbounded_channel::<()>();

    let qa_isolated = storage::is_qa_isolated();
    let draft = DraftSession::load(&storage).unwrap_or_else(|err| {
        tracing::error!("Could not open saved draft: {err}");
        let mut recovered = DraftSession::default();
        recovered.state.error = Some("无法加载之前的合稿，请先备份数据目录中的 dictation_draft.json".into());
        recovered
    });
    let draft_armed = Arc::new(AtomicBool::new(false));
    let overlay = OverlayHandle::start(config.overlay.clone(), overlay_tx)?;
    overlay.set_cancel_key(config.hotkey.cancel.clone());
    // Keep channel senders alive so receivers never close & spin in `tokio::select!`.
    let _channel_keepalive = (hotkey_tx.clone(), tray_tx.clone(), update_watch_tx.clone());
    let hotkey = if qa_isolated {
        tracing::info!("QA isolated mode active: skipping global WH_KEYBOARD_LL hook");
        None
    } else {
        Some(HotkeyEngine::start(
            config.hotkey.clone(),
            Arc::clone(&phase_atomic),
            Arc::clone(&epoch_atomic),
            Arc::clone(&background_id),
            Arc::clone(&transcribing_id),
            Arc::clone(&draft_armed),
            hotkey_tx,
        )?)
    };
    let tray = if qa_isolated {
        tracing::info!("QA isolated mode active: skipping Shell_NotifyIconW system tray icon");
        None
    } else {
        Some(TrayHandle::start(initial_tray, tray_tx)?)
    };
    let shutdown_token = CancellationToken::new();

    let ctx = Arc::new(DaemonCtx {
        storage: Arc::clone(&storage),
        runtime: RwLock::new(RuntimeData {
            config,
            prompt,
            vocabulary,
            corrections,
            suppressed_corrections,
            recent_learning_batches: VecDeque::new(),
            stats,
            last_history,
            last_latency_ms: None,
            last_error: None,
            launch_at_startup,
            pending_update: initial_pending_update,
            failed_recordings: initial_failed_recordings,
            failed_target_hwnds: HashMap::new(),
            last_self_save_at: None,
        }),
        state_machine: Mutex::new(DictationStateMachine::new()),
        active_session: Mutex::new(None),
        active_watcher_cancel: Mutex::new(None),
        mic_manager: WarmMicManager::new(),
        phase_atomic,
        epoch_atomic,
        background_id,
        transcribing_id,
        output_ready: Notify::new(),
        draft: Mutex::new(draft),
        draft_armed,
        event_tx: event_tx.clone(),
        overlay,
        hotkey,
        tray,
        shutdown_token: shutdown_token.clone(),
    });

    // Hot-reload watcher for config.toml / prompt.txt / vocabulary.txt
    let watch_tx = reload_tx.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res {
            let relevant_kind = matches!(
                event.kind,
                EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
            );
            if relevant_kind && event.paths.iter().any(|p| is_watched_config_file(p)) {
                let _ = watch_tx.send(());
            }
        }
    })
    .map_err(|e| format!("Failed creating config file watcher: {e}"))?;

    if let Err(err) = watcher.watch(storage.data_dir(), RecursiveMode::NonRecursive) {
        tracing::warn!("Could not watch data directory for hot-reload: {err}");
    }

    // Event-driven watcher for local staged updates (`pending-update/` or `TOSAY_UPDATE_DIR`).
    let update_dir = crate::updater::pending_update_dir();
    let _ = std::fs::create_dir_all(&update_dir);
    let update_watcher = match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res {
            let relevant = matches!(
                event.kind,
                EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_) | EventKind::Any
            );
            if relevant {
                let _ = update_watch_tx.send(());
            }
        }
    }) {
        Ok(mut w) => {
            if let Err(err) = w.watch(&update_dir, RecursiveMode::NonRecursive) {
                tracing::warn!(
                    "Could not watch pending-update directory '{}': {err}",
                    update_dir.display()
                );
            }
            Some(w)
        }
        Err(err) => {
            tracing::warn!("Could not initialize pending-update file watcher: {err}");
            None
        }
    };

    // Named Pipe IPC server (isolated pipe when `TOSAY_QA_ISOLATED=1` / `--qa-isolated`)
    let pipe_name = ipc::active_pipe_name();
    let ipc_ctx = Arc::clone(&ctx);
    let ipc_cancel = shutdown_token.clone();
    let ipc_task = tokio::spawn(async move {
        if let Err(err) = ipc::run_ipc_server(
            pipe_name,
            event_tx,
            move |req| {
                let c = Arc::clone(&ipc_ctx);
                async move { c.handle_ipc_request(req).await }
            },
            ipc_cancel,
        )
        .await
        {
            tracing::error!("IPC server error: {err}");
        }
    });

    if !silent && !qa_isolated && !asr_ready {
        ctx.handle_tray_command(TrayCommand::OpenUi);
    }

    // Main daemon event loop
    let mut pending_reload = false;
    let reload_timer = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(reload_timer);

    let mut pending_update_check = false;
    let update_check_timer = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(update_check_timer);

    loop {
        tokio::select! {
            _ = shutdown_token.cancelled() => {
                break;
            }
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("Ctrl+C received; shutting down daemon");
                shutdown_token.cancel();
                break;
            }
            _ = ctx.output_ready.notified() => ctx.start_ready_output(),
            Some(action) = hotkey_rx.recv() => {
                ctx.handle_hotkey_action(action).await;
            }
            Some(cmd) = tray_rx.recv() => {
                ctx.handle_tray_command(cmd);
            }
            Some(ov_action) = overlay_rx.recv() => {
                match ov_action {
                    OverlayAction::UndoLearning { batch_id } => {
                        let _ = ctx.undo_learning_batch(&batch_id);
                    }
                    OverlayAction::RetryFailedRecording { id } => {
                        let retry_ctx = Arc::clone(&ctx);
                        tokio::spawn(async move {
                            if let Err(err) = retry_ctx.retry_failed_recording(&id, None, true, true).await {
                                if retry_ctx.current_phase() != DaemonPhase::Idle {
                                    retry_ctx.overlay.set_state(OverlayState::ToastInfo {
                                        text: err, duration_ms: 2500,
                                    });
                                }
                            }
                        });
                    }
                }
            }
            Some(()) = reload_rx.recv() => {
                // Debounce rapid filesystem writes (e.g. editor temp-file rename)
                pending_reload = true;
                reload_timer.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(180));
            }
            _ = &mut reload_timer, if pending_reload => {
                pending_reload = false;
                let skip_self_save = ctx
                    .runtime
                    .read()
                    .ok()
                    .and_then(|rt| rt.last_self_save_at)
                    .map(|t| t.elapsed() < Duration::from_millis(500))
                    .unwrap_or(false);
                if !skip_self_save {
                    ctx.reload_from_disk(false);
                }
            }
            Some(()) = update_watch_rx.recv() => {
                // Debounce multi-file update staging (installer exe + meta.json) cleanly.
                pending_update_check = true;
                update_check_timer.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(400));
            }
            _ = &mut update_check_timer, if pending_update_check => {
                pending_update_check = false;
                let _ = ctx.sync_pending_update(true);
            }
        }
    }

    // Guaranteed synchronous cleanup of any active watcher / recording / ASR session before shutdown.
    ctx.cancel_post_paste_watcher();
    {
        let mut sm = ctx.state_machine.lock().unwrap_or_else(|e| e.into_inner());
        sm.cancel_active();
        for job in sm.pending.drain(..) {
            job.cancel.cancel();
        }
        ctx.sync_phase_atomics(&sm);
    }
    let shutdown_session = ctx.active_session.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut session) = shutdown_session {
        session.cancel.cancel();
        if let Some(level_task) = session.level_task.take() {
            level_task.abort();
        }
        if let Some(asr) = session.asr.take() {
            asr.abort();
        }
        if let Some(capture) = session.capture.take() {
            let mut release_cfg = ctx
                .runtime
                .read()
                .map(|rt| rt.config.audio.clone())
                .unwrap_or_default();
            release_cfg.retain_mic_idle_secs = 0;
            let _ = tokio::task::spawn_blocking(move || capture.cancel(&release_cfg)).await;
        }
    }
    let mic_shutdown = ctx.mic_manager.clone();
    let _ = tokio::task::spawn_blocking(move || mic_shutdown.shutdown()).await;
    ctx.overlay.hide();
    drop(update_watcher);
    drop(watcher);
    let _ = tokio::time::timeout(Duration::from_secs(2), ipc_task).await;

    // Wait briefly so Drop on Arc<DaemonCtx> cleanly shuts down hotkey, overlay, and tray threads.
    drop(ctx);
    tracing::info!("ToSay daemon exited cleanly");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn overlapping_dictation_preserves_order_and_raw_output() {
        let mut sm = DictationStateMachine::new();
        let provider = AsrProviderKind::AliyunRealtime;
        let make_output = |text: &str| DictationOutput {
            audio_duration_ms: 500,
            asr: AsrResult {
                raw_text: text.into(),
                latency_ms: 1,
                provider,
                model: String::new(),
                usage: None,
                fallback_from: None,
            },
            llm: None,
            asr_fallback_note: None,
            target: inject::TargetWindowInfo::default(),
        };
        let first = sm.start_recording().unwrap();
        sm.stop_recording_to_transcribing().unwrap();
        let skip = sm.enqueue(first, provider, CancellationToken::new());
        sm.pending[0].stage = PendingStage::Polishing(Arc::new(AtomicUsize::new(0)));
        assert_eq!(sm.phase(), DaemonPhase::Polishing);

        let second = sm.start_recording().expect("上一段润色时必须允许下一段开录");
        sm.stop_recording_to_transcribing().unwrap();
        sm.enqueue(second, provider, CancellationToken::new());
        sm.pending[1].stage = PendingStage::Ready;
        sm.pending[1].output = Some(make_output("第二段"));
        assert!(sm.take_ready().is_none(), "后段先完成也不能抢先粘贴");

        let third = sm.start_recording().unwrap();
        sm.use_raw(first);
        assert_eq!(sm.active_session_id(), Some(third));
        let mut output = make_output("第一段原文");
        output.llm = Some(polish_or_raw(
            &output.asr, &AppConfig::default(), skip, async { panic!("已跳过的请求不得继续") },
        ).await);
        sm.pending[0].stage = PendingStage::Ready;
        sm.pending[0].output = Some(output);
        assert!(sm.take_ready().is_none());
        assert_eq!(sm.cancel_active(), Some(third));
        let (id, first_output, _) = sm.take_ready().unwrap();
        assert_eq!(id, first);
        assert_eq!(first_output.llm.unwrap().final_text, "第一段原文");
        assert!(sm.take_ready().is_none(), "剪贴板尚未释放");
        sm.remove_pending(id);
        assert_eq!(sm.take_ready().unwrap().0, second);
        sm.remove_pending(second);
        assert_eq!(sm.phase(), DaemonPhase::Idle);
    }

    #[test]
    fn happy_path_state_machine_transitions() {
        let mut sm = DictationStateMachine::new();
        assert_eq!(sm.phase(), DaemonPhase::Idle);
        assert_eq!(sm.epoch(), 0);

        let sid = sm.start_recording().expect("should start recording");
        assert_eq!(sm.phase(), DaemonPhase::Recording);
        assert!(sm.start_recording().is_none(), "must not double-start");

        assert_eq!(sm.stop_recording_to_transcribing(), Some(sid));
        assert_eq!(sm.phase(), DaemonPhase::Transcribing);

        assert!(sm.enter_polishing(sid));
        assert_eq!(sm.phase(), DaemonPhase::Polishing);

        assert!(sm.enter_injecting(sid));
        assert_eq!(sm.phase(), DaemonPhase::Injecting);

        assert!(sm.finish_session(sid));
        assert_eq!(sm.phase(), DaemonPhase::Idle);
        assert_eq!(sm.epoch(), 1);
        assert_eq!(sm.active_session_id(), None);
    }

    #[test]
    fn raw_asr_skips_polishing_straight_to_injecting() {
        let mut sm = DictationStateMachine::new();
        let sid = sm.start_recording().unwrap();
        assert_eq!(sm.stop_recording_to_transcribing(), Some(sid));
        assert!(sm.enter_injecting(sid));
        assert_eq!(sm.phase(), DaemonPhase::Injecting);
        assert!(sm.finish_session(sid));
        assert_eq!(sm.phase(), DaemonPhase::Idle);
    }

    #[test]
    fn retry_state_machine_skips_recording_and_supports_cancel() {
        let mut sm = DictationStateMachine::new();
        let sid = sm.start_retrying().expect("should enter retrying from idle");
        assert_eq!(sm.phase(), DaemonPhase::Transcribing);
        assert!(sm.start_recording().is_none(), "busy during retry");
        assert!(sm.start_retrying().is_none(), "no overlapping retry");
        assert!(sm.enter_polishing(sid));
        assert_eq!(sm.cancel_active(), Some(sid));
        assert_eq!(sm.phase(), DaemonPhase::Idle);
        assert_eq!(sm.epoch(), 1);
    }

    #[test]
    fn esc_cancel_and_abort_always_reset_to_idle_and_bump_epoch() {
        let mut sm = DictationStateMachine::new();

        // Cancel during Recording
        let s1 = sm.start_recording().unwrap();
        assert_eq!(sm.cancel_active(), Some(s1));
        assert_eq!(sm.phase(), DaemonPhase::Idle);
        assert_eq!(sm.epoch(), 1);
        // Stale session id must not advance state
        assert!(!sm.enter_polishing(s1));
        assert!(!sm.finish_session(s1));

        // Cancel during Transcribing
        let s2 = sm.start_recording().unwrap();
        sm.stop_recording_to_transcribing().unwrap();
        assert_eq!(sm.cancel_active(), Some(s2));
        assert_eq!(sm.phase(), DaemonPhase::Idle);
        assert_eq!(sm.epoch(), 2);

        // Cancel during Polishing
        let s3 = sm.start_recording().unwrap();
        sm.stop_recording_to_transcribing().unwrap();
        assert!(sm.enter_polishing(s3));
        assert_eq!(sm.cancel_active(), Some(s3));
        assert_eq!(sm.phase(), DaemonPhase::Idle);
        assert_eq!(sm.epoch(), 3);

        // Cancel during Injecting is ignored (paste already underway)
        let s4 = sm.start_recording().unwrap();
        sm.stop_recording_to_transcribing().unwrap();
        assert!(sm.enter_injecting(s4));
        assert_eq!(sm.cancel_active(), None);
        assert!(sm.abort_session(s4));
        assert_eq!(sm.phase(), DaemonPhase::Idle);
        assert_eq!(sm.epoch(), 4);
    }

    #[test]
    fn formats_learning_toast_summaries_concisely() {
        assert_eq!(
            format_learning_summary(&["贵斯 → 贵司".into()], &[], &[], &[], &[]),
            "已学语义纠错：贵斯 → 贵司"
        );
        assert_eq!(
            format_learning_summary(&[], &["部属 → 部署".into()], &[], &[], &[]),
            "待二次确认：部属 → 部署"
        );
        assert_eq!(
            format_learning_summary(
                &[],
                &["部属 → 部署".into(), "不算 → 补算".into()],
                &[],
                &[],
                &[]
            ),
            "待二次确认：部属 → 部署 等 2 条"
        );
        assert_eq!(
            format_learning_summary(&[], &[], &["Docker".into()], &[], &[]),
            "已记新词：Docker"
        );
        assert_eq!(
            format_learning_summary(&[], &[], &[], &["普罗米修斯".into()], &[]),
            "待确认新词：普罗米修斯"
        );
        assert_eq!(
            format_learning_summary(
                &[],
                &[],
                &["Docker".into(), "Tailscale".into()],
                &[],
                &[]
            ),
            "已记新词：Docker、Tailscale"
        );
        assert_eq!(
            format_learning_summary(&["slope → slop".into()], &[], &["Docker".into()], &[], &[]),
            "已学：slope → slop · 新词 Docker"
        );
        assert_eq!(
            format_learning_summary(
                &["slope → slop".into(), "塔里 → Tauri".into()],
                &[],
                &["Kubernetes".into()],
                &[],
                &[]
            ),
            "已学：slope → slop · 新词 Kubernetes（共 3 项）"
        );
        assert_eq!(
            format_learning_summary(
                &[],
                &["部属 → 部署".into()],
                &["Tailscale".into()],
                &[],
                &[]
            ),
            "待确认：部属 → 部署 · 新词 Tailscale"
        );
        assert_eq!(
            format_learning_summary(
                &["贵斯 → 贵司".into()],
                &["部属 → 部署".into()],
                &[],
                &[],
                &[]
            ),
            "已学：贵斯 → 贵司 · 待确认 1 项"
        );
        assert_eq!(
            format_learning_summary(&[], &[], &[], &[], &["题 → Tier".into()]),
            "已自动禁用误纠错：题 → Tier"
        );
        assert_eq!(
            format_learning_summary(&["slope → slop".into()], &[], &[], &[], &["题 → Tier".into()]),
            "已禁用误纠错：题 → Tier · 已学 1 项"
        );
        assert_eq!(format_learning_summary(&[], &[], &[], &[], &[]), "");
    }
}
