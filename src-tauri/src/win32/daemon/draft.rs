//! One explicitly collected draft. Normal dictations never enter it.
use super::*;
use crate::models::{DictationDraft, DraftAction, DraftSegment, HistoryDelivery};

#[derive(Default)]
pub(super) struct DraftSession {
    pub(super) state: DictationDraft,
    generation: Option<CancellationToken>,
}

impl DraftSession {
    pub(super) fn load(storage: &Storage) -> Result<Self, String> {
        let mut state = storage.load_draft().map_err(|e| e.to_string())?;
        // Never intercept input, arm a paste or resume a paid request after a restart.
        state.active = false;
        state.busy = false;
        state.armed = false;
        state.revision = (state.revision + 1).max(Local::now().timestamp_millis() as u64);
        Ok(Self {
            state,
            generation: None,
        })
    }
}

impl DaemonCtx {
    pub(super) fn draft_snapshot(&self) -> DictationDraft {
        self.draft
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            .clone()
    }

    pub(super) fn composing(&self) -> bool {
        self.draft
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            .busy
    }

    pub(super) fn collecting(&self) -> bool {
        self.draft
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            .active
    }

    // Serializing the state and emitting the revision under one lock prevents a delayed
    // response or event from restoring text that was edited or removed.
    fn store_draft(&self, draft: &mut DraftSession, mut next: DictationDraft) {
        next.revision = draft.state.revision + 1;
        if next.result != draft.state.result {
            next.previous_attempt = None;
        }
        if let Err(err) = self.storage.save_draft(&next) {
            tracing::error!("Could not persist dictation draft: {err}");
            next.error = Some("草稿未能写入磁盘，请复制保留".into());
        }
        self.draft_armed.store(next.armed, Ordering::Release);
        self.overlay
            .set_draft(next.active, next.segments.len(), next.armed);
        draft.state = next.clone();
        let _ = self.event_tx.send(IpcEvent::DraftChanged { draft: next });
    }

    pub(super) fn append_segment(&self, raw: &str, text: &str) {
        let mut draft = self.draft.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = draft.state.clone();
        next.segments.push(DraftSegment {
            id: uuid::Uuid::new_v4().to_string(),
            raw_text: raw.to_owned(),
            text: text.to_owned(),
        });
        next.result.clear();
        next.error = None;
        self.store_draft(&mut draft, next);
    }

    pub(super) fn change_draft(
        self: &Arc<Self>,
        action: DraftAction,
    ) -> Result<DictationDraft, String> {
        let sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
        if sm.phase() != DaemonPhase::Idle && !matches!(action, DraftAction::Cancel) {
            return Err("请先结束录音，等当前段落处理完再操作".into());
        }
        let mut draft = self.draft.lock().unwrap_or_else(|e| e.into_inner());
        if (draft.state.busy || draft.state.armed) && !matches!(action, DraftAction::Cancel) {
            return Err("请先取消生成或取消待上屏".into());
        }
        let mut next = draft.state.clone();
        next.error = None;
        let mut generation = None;
        match action {
            DraftAction::Collect { enabled } => next.active = enabled,
            DraftAction::Edit { ref id, .. }
            | DraftAction::Move { ref id, .. }
            | DraftAction::Remove { ref id } => {
                let pos = next
                    .segments
                    .iter()
                    .position(|s| &s.id == id)
                    .ok_or("这段口述已被移除")?;
                match action {
                    DraftAction::Edit { text, .. } => {
                        if text.trim().is_empty() {
                            return Err("段落不能为空".into());
                        }
                        next.segments[pos].text = text;
                    }
                    DraftAction::Move { offset, .. } => {
                        let to = pos as i64 + i64::from(offset);
                        if !matches!(offset, -1 | 1)
                            || !(0..next.segments.len() as i64).contains(&to)
                        {
                            return Err("已经到达段落边界".into());
                        }
                        next.segments.swap(pos, to as usize);
                    }
                    _ => {
                        next.segments.remove(pos);
                    }
                }
                next.result.clear();
            }
            DraftAction::Compose | DraftAction::Join => {
                if next.segments.is_empty() {
                    return Err("请先收集口述".into());
                }
                let parts: Vec<_> = next.segments.iter().map(|s| s.text.clone()).collect();
                next.active = false;
                if matches!(action, DraftAction::Join) {
                    next.result = parts.join("\n");
                } else {
                    if parts.len() < 2 {
                        return Err("智能合稿至少需要两段口述".into());
                    }
                    let cancel = self.shutdown_token.child_token();
                    draft.generation = Some(cancel.clone());
                    next.busy = true;
                    generation = Some((parts, cancel));
                }
            }
            DraftAction::SaveResult { ref text } | DraftAction::Arm { ref text } => {
                if next.active || next.segments.is_empty() || text.trim().is_empty() {
                    return Err("请先完成合稿".into());
                }
                next.armed = matches!(action, DraftAction::Arm { .. });
                if next.armed {
                    let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
                    if !crate::win32::hotkey::can_arm_draft(&rt.config.hotkey) {
                        return Err("合稿上屏快捷键与录音快捷键冲突，请改用复制".into());
                    }
                }
                next.result.clone_from(text);
            }
            DraftAction::Cancel => {
                if let Some(token) = draft.generation.take() {
                    token.cancel();
                }
                next.busy = false;
                next.armed = false;
            }
            DraftAction::Clear => next = DictationDraft::default(),
        }
        self.store_draft(&mut draft, next);
        let state = draft.state.clone();
        drop(draft);
        drop(sm);
        self.publish_status_and_tray(None);
        if let Some((parts, cancel)) = generation {
            let ctx = Arc::clone(self);
            tokio::spawn(async move { ctx.generate_draft(parts, cancel).await });
        }
        Ok(state)
    }

    async fn generate_draft(self: Arc<Self>, parts: Vec<String>, cancel: CancellationToken) {
        let cfg = self
            .runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone();
        let start = Instant::now();
        let result = crate::llm::compose_dictation(&parts, &cfg, cancel.clone()).await;
        let completed = {
            let mut draft = self.draft.lock().unwrap_or_else(|e| e.into_inner());
            if cancel.is_cancelled() {
                return;
            }
            draft.generation = None;
            let mut next = draft.state.clone();
            next.busy = false;
            let usage = match result {
                Ok((text, usage)) => {
                    next.result = text;
                    Some(usage)
                }
                Err(err) => {
                    next.error = Some(sanitize_error_message(&err));
                    None
                }
            };
            self.store_draft(&mut draft, next);
            usage.map(|u| (draft.state.clone(), u))
        };
        if let Some((draft, usage)) = completed {
            let llm = LlmResult {
                final_text: draft.result.clone(),
                polished: true,
                latency_ms: start.elapsed().as_millis() as u64,
                usage: Some(usage),
                fallback_reason: None,
                model: cfg.llm.model,
                provider: cfg.llm.provider_preset,
            };
            let _ = self.record_composition(
                &draft,
                "多段合稿".into(),
                HistoryDelivery::Draft,
                Some(llm),
            );
        }
    }

    fn record_composition(
        &self,
        draft: &DictationDraft,
        target: String,
        delivery: HistoryDelivery,
        llm: Option<LlmResult>,
    ) -> Option<String> {
        let cfg = self
            .runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone();
        let entry = HistoryEntry {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: Local::now().to_rfc3339(),
            target_app: target,
            delivery: Some(delivery),
            composed: true,
            audio_duration_ms: 0,
            asr_provider: cfg.asr.active_provider,
            asr_model: "多段合稿".into(),
            asr_usage: None,
            asr_latency_ms: 0,
            raw_text: draft
                .segments
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            polished: llm.is_some(),
            llm_provider: llm.as_ref().map(|v| v.provider.clone()),
            llm_model: llm.as_ref().map(|v| v.model.clone()),
            llm_latency_ms: llm.as_ref().map(|v| v.latency_ms),
            llm_usage: llm.and_then(|v| v.usage),
            final_text: draft.result.clone(),
            fallback_reason: None,
            asr_fallback_note: None,
        };
        let pasted = delivery == HistoryDelivery::Pasted;
        match self.storage.record_history_and_stats_with_vocab(
            &entry,
            pasted,
            &[],
            &cfg.pricing,
            cfg.history.max_entries,
        ) {
            Ok(stats) => {
                let mut rt = self.runtime.write().unwrap_or_else(|e| e.into_inner());
                rt.last_history = Some(entry.clone());
                if let Some(stats) = stats {
                    rt.stats = stats.clone();
                    let _ = self.event_tx.send(IpcEvent::StatsUpdated { stats });
                }
                let id = entry.id.clone();
                let _ = self.event_tx.send(IpcEvent::HistoryAdded { entry, pasted });
                Some(id)
            }
            Err(err) => {
                tracing::error!("Failed to save composed text: {err}");
                None
            }
        }
    }

    pub(super) async fn paste_draft(self: &Arc<Self>) {
        let (sid, snapshot) = {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            let mut draft = self.draft.lock().unwrap_or_else(|e| e.into_inner());
            if !draft.state.armed {
                return;
            }
            let Some(sid) = sm.start_retrying() else {
                return;
            };
            sm.enter_injecting(sid);
            let mut next = draft.state.clone();
            next.armed = false;
            self.store_draft(&mut draft, next);
            let snapshot = draft.state.clone();
            drop(draft);
            self.sync_phase_atomics(&sm);
            (sid, snapshot)
        };
        self.cancel_post_paste_watcher();
        let target = inject::capture_foreground_window();
        let app = target.process_name.clone();
        let cfg = self
            .runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone();
        let copy_only = cfg
            .app_preferences
            .get(&app.to_lowercase())
            .is_some_and(|p| p.copy_only);
        let text = snapshot.result.clone();
        let delivery = tokio::task::spawn_blocking(move || {
            if copy_only {
                return inject::write_clipboard_text(&text).map(|_| HistoryDelivery::Copied);
            }
            inject::inject_text(&text, &cfg.injection, target).map(|r| match r.outcome {
                InjectOutcome::Pasted => HistoryDelivery::Pasted,
                InjectOutcome::CopiedElevatedFallback => HistoryDelivery::Copied,
                _ => HistoryDelivery::Failed,
            })
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(HistoryDelivery::Failed);
        let attempt = self.record_composition(&snapshot, app, delivery, None);
        if let Some(prev) = snapshot.previous_attempt.as_ref() {
            if attempt.is_some() || delivery == HistoryDelivery::Pasted {
                if let Err(err) = self.storage.resolve_inbox(std::slice::from_ref(prev)) {
                    tracing::warn!("Unable to mark previous draft attempt resolved: {err}");
                }
            }
        }
        let pasted = delivery == HistoryDelivery::Pasted;
        {
            let mut draft = self.draft.lock().unwrap_or_else(|e| e.into_inner());
            if pasted {
                self.store_draft(&mut draft, DictationDraft::default());
            } else {
                let mut next = snapshot;
                if attempt.is_some() {
                    next.previous_attempt = attempt;
                }
                next.error = Some("合稿未自动上屏，原稿已保留".into());
                self.store_draft(&mut draft, next);
            }
        }
        {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            sm.finish_session(sid);
            self.sync_phase_atomics(&sm);
        }
        self.overlay.set_state(OverlayState::ToastInfo {
            text: match delivery {
                HistoryDelivery::Pasted => "合稿已上屏",
                HistoryDelivery::Copied => "合稿已复制 · 暂未上屏",
                _ => "合稿未上屏 · 已保留",
            }
            .into(),
            duration_ms: 2000,
        });
        self.publish_status_and_tray(None);
    }
}
