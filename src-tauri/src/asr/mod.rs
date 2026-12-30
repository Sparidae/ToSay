pub mod aliyun;
pub mod deepseek;
pub mod openai_compat;
pub mod local;

use crate::audio::CapturedAudio;
use crate::models::{
    sanitize_error_message, AppConfig, AsrProviderKind, AsrResult, ConnectionTestResult,
};
use reqwest::StatusCode;
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::OnceLock;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

#[derive(Debug, Error)]
pub enum AsrError {
    #[error("{0}")]
    MissingApiKey(String),
    #[error("识别已取消")]
    Cancelled,
    #[error("语音识别超时（>{0}ms）")]
    Timeout(u64),
    #[error("{0}")]
    LimitExceeded(String),
    #[error("{0}")]
    AuthFailed(String),
    #[error("{0}")]
    RateLimited(String),
    #[error("{0}")]
    Network(String),
    #[error("{0}")]
    Protocol(String),
    #[error("未识别到有效语音内容")]
    EmptyTranscript,
}

impl AsrError {
    /// Returns a concise, secret-redacted error message safe to display in the overlay, UI, or logs.
    pub fn user_message(&self) -> String {
        sanitize_error_message(&self.to_string())
    }

    /// Returns true when a single immediate/brief retry on the SAME batch provider is worthwhile
    /// (e.g. half-closed keep-alive socket, transient TCP reset, or HTTP 5xx server blip).
    /// Returns false for DNS/offline errors, timeouts, auth failures, rate limits, and size limits.
    pub fn is_retryable_same_provider(&self) -> bool {
        match self {
            Self::Network(msg) => !is_dns_or_offline_message(msg),
            _ => false,
        }
    }

    /// Returns true when the error represents an upstream HTTP 5xx response where a brief
    /// 250 ms backoff helps before retrying once.
    pub fn is_server_busy_5xx(&self) -> bool {
        match self {
            Self::Network(msg) => msg.contains("HTTP 5"),
            _ => false,
        }
    }

    /// Returns true when failing over from `primary` to `candidate` makes sense.
    pub fn allows_fallback_to(
        &self,
        primary: AsrProviderKind,
        candidate: AsrProviderKind,
    ) -> bool {
        match self {
            Self::Cancelled | Self::EmptyTranscript => false,
            Self::MissingApiKey(_) | Self::AuthFailed(_) => !primary.is_same_vendor(candidate),
            Self::Timeout(_)
            | Self::LimitExceeded(_)
            | Self::RateLimited(_)
            | Self::Network(_)
            | Self::Protocol(_) => true,
        }
    }
}

fn is_dns_or_offline_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("dns error")
        || lower.contains("failed to lookup address")
        || lower.contains("no such host")
        || lower.contains("name or service not known")
        || lower.contains("network is unreachable")
        || lower.contains("host is unreachable")
        || lower.contains("11001")
        || lower.contains("10051")
        || lower.contains("10065")
}

/// Rich failure report returned when all ASR retry & failover attempts are exhausted.
#[derive(Debug)]
pub struct AsrFailoverError {
    pub primary_provider: AsrProviderKind,
    pub attempted_providers: Vec<AsrProviderKind>,
    pub error: AsrError,
}

impl AsrFailoverError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self.error, AsrError::Cancelled)
    }

    pub fn is_empty_transcript(&self) -> bool {
        matches!(self.error, AsrError::EmptyTranscript)
    }

    /// Secret-redacted user-facing summary mentioning attempted failover chain when > 1 provider ran.
    pub fn user_message(&self) -> String {
        let base = self.error.user_message();
        if self.attempted_providers.len() > 1 {
            let chain: Vec<&str> = self
                .attempted_providers
                .iter()
                .map(AsrProviderKind::short_name_zh)
                .collect();
            format!("已尝试 {} 均失败：{}", chain.join(" → "), base)
        } else {
            base
        }
    }
}

/// Shared IPv4-bound pooled HTTP client (rustls, HTTP/1.1) immune to Fake-IPv6 TUN blackholes
/// and hardened against half-closed NAT/proxy idle sockets.
pub(crate) fn shared_http_client() -> &'static reqwest::Client {
    static CLIENT_V4: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT_V4.get_or_init(|| {
        reqwest::Client::builder()
            .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
            .pool_idle_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(4)
            .tcp_keepalive(Duration::from_secs(15))
            .tcp_keepalive_interval(Duration::from_secs(10))
            .tcp_keepalive_retries(3)
            .connect_timeout(Duration::from_secs(8))
            .user_agent(format!("ToSay/{}", crate::models::APP_VERSION))
            .build()
            .expect("failed to build IPv4 reqwest client")
    })
}

/// Fallback dual-stack HTTP client used only when the target URL has an explicit IPv6 literal host
/// (e.g. `http://[::1]:11434/v1`).
pub(crate) fn shared_http_client_any_ip() -> &'static reqwest::Client {
    static CLIENT_ANY: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT_ANY.get_or_init(|| {
        reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(4)
            .tcp_keepalive(Duration::from_secs(15))
            .tcp_keepalive_interval(Duration::from_secs(10))
            .tcp_keepalive_retries(3)
            .connect_timeout(Duration::from_secs(8))
            .user_agent(format!("ToSay/{}", crate::models::APP_VERSION))
            .build()
            .expect("failed to build dual-stack reqwest client")
    })
}

/// Returns true if `url_str` targets an explicit IPv6 literal host (e.g. `http://[::1]:11434`).
pub(crate) fn is_ipv6_literal_url(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .is_some_and(|u| matches!(u.host(), Some(Host::Ipv6(_))))
}

/// Selects the IPv4-first HTTP client for all domain/IPv4 endpoints, falling back to dual-stack
/// only for explicit IPv6 literal URLs (`[::1]`, etc.).
pub(crate) fn http_client_for_url(url_str: &str) -> &'static reqwest::Client {
    if is_ipv6_literal_url(url_str) {
        shared_http_client_any_ip()
    } else {
        shared_http_client()
    }
}

/// Active ASR transcription session bound to a live recording.
///
/// - For `AsrProviderKind::AliyunRealtime`: connects WebSocket immediately and pre-uploads PCM chunks
///   while the user speaks for ~400 ms post-release latency, with automatic batch HTTP fallback if
///   configured (`config.asr.aliyun.fallback_to_batch`).
/// - For batch providers (`AliyunBatch`, `DeepseekAsr`, `OpenaiCompat`): performs zero network traffic
///   while recording, then submits the finalized in-memory WAV on `finish(...)`.
pub struct AsrSession {
    provider: AsrProviderKind,
    config: AppConfig,
    vocabulary: Vec<String>,
    cancel: CancellationToken,
    realtime_task: Option<JoinHandle<Result<AsrResult, AsrError>>>,
}

impl AsrSession {
    /// Starts an ASR session in parallel with live microphone capture.
    pub fn start(
        config: &AppConfig,
        vocabulary: &[String],
        pcm_rx: mpsc::UnboundedReceiver<Vec<u8>>,
        cancel: CancellationToken,
    ) -> Self {
        let provider = config.asr.active_provider;
        let cfg = config.clone();
        let vocab = vocabulary.to_vec();

        let realtime_task = if provider == AsrProviderKind::AliyunRealtime {
            let task_cfg = cfg.clone();
            let task_vocab = vocab.clone();
            let task_cancel = cancel.clone();
            Some(tokio::spawn(async move {
                aliyun::run_realtime_stream(&task_cfg, &task_vocab, pcm_rx, task_cancel).await
            }))
        } else {
            // Drop unused PCM streaming receiver immediately for batch-only engines.
            drop(pcm_rx);
            None
        };

        Self {
            provider,
            config: cfg,
            vocabulary: vocab,
            cancel,
            realtime_task,
        }
    }

    /// Aborts any in-flight realtime WebSocket stream cleanly (e.g. on `Esc` or silent/short guard).
    pub fn abort(mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.realtime_task.take() {
            handle.abort();
        }
    }

    /// Finalizes transcription after recording stops, returning the recognized text and latency.
    /// Automatically applies Layer 1 same-provider transient retry and Layer 2 cross-provider failover.
    pub async fn finish(self, captured: &CapturedAudio) -> Result<AsrResult, AsrError> {
        self.finish_with_failover(captured, |_| {})
            .await
            .map_err(|e| e.error)
    }

    /// Full Layer 1 + Layer 2 ASR finalizer with progress notification whenever failover switches
    /// to a backup provider, returning rich attempted-provider telemetry on total failure.
    pub async fn finish_with_failover<F>(
        mut self,
        captured: &CapturedAudio,
        mut on_switch: F,
    ) -> Result<AsrResult, AsrFailoverError>
    where
        F: FnMut(AsrProviderKind) + Send,
    {
        if self.cancel.is_cancelled() {
            let primary = self.provider;
            self.abort();
            return Err(AsrFailoverError {
                primary_provider: primary,
                attempted_providers: vec![primary],
                error: AsrError::Cancelled,
            });
        }

        let primary = self.provider;
        let primary_res: Result<AsrResult, AsrError> = if let Some(handle) = self.realtime_task.take()
        {
            match handle.await {
                Ok(res) => res,
                Err(join_err) => {
                    tracing::warn!(
                        error = %sanitize_error_message(&join_err.to_string()),
                        "Aliyun realtime task terminated unexpectedly"
                    );
                    Err(AsrError::Network("实时语音识别任务异常中断".to_string()))
                }
            }
        } else {
            transcribe_batch_with_retry(
                primary,
                captured,
                &self.config,
                &self.vocabulary,
                self.cancel.clone(),
            )
            .await
        };

        match primary_res {
            Ok(res) => {
                return heal_prompt_echo_if_needed(
                    primary,
                    res,
                    captured,
                    &self.config,
                    &self.vocabulary,
                    self.cancel.clone(),
                    &mut on_switch,
                )
                .await;
            }
            Err(primary_err) => {
                let recovered = run_fallback_chain(
                    primary,
                    primary_err,
                    captured,
                    &self.config,
                    &self.vocabulary,
                    self.cancel.clone(),
                    &mut on_switch,
                )
                .await?;
                heal_prompt_echo_if_needed(
                    primary,
                    recovered,
                    captured,
                    &self.config,
                    &self.vocabulary,
                    self.cancel.clone(),
                    &mut on_switch,
                )
                .await
            }
        }
    }
}

async fn run_fallback_chain<F>(
    primary: AsrProviderKind,
    primary_err: AsrError,
    captured: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
    on_switch: &mut F,
) -> Result<AsrResult, AsrFailoverError>
where
    F: FnMut(AsrProviderKind) + Send,
{
    let mut attempted = vec![primary];
    if matches!(primary_err, AsrError::Cancelled | AsrError::EmptyTranscript)
        || cancel.is_cancelled()
    {
        return Err(AsrFailoverError {
            primary_provider: primary,
            attempted_providers: attempted,
            error: if cancel.is_cancelled() {
                AsrError::Cancelled
            } else {
                primary_err
            },
        });
    }

    let backups = config.resolve_fallback_providers(primary);
    if backups.is_empty() {
        return Err(AsrFailoverError {
            primary_provider: primary,
            attempted_providers: attempted,
            error: primary_err,
        });
    }

    let mut last_real_err = primary_err;
    for backup in backups {
        if cancel.is_cancelled() {
            return Err(AsrFailoverError {
                primary_provider: primary,
                attempted_providers: attempted,
                error: AsrError::Cancelled,
            });
        }
        if !last_real_err.allows_fallback_to(primary, backup) {
            continue;
        }

        tracing::warn!(
            from = %primary.as_str(),
            to = %backup.as_str(),
            error = %last_real_err.user_message(),
            "Primary ASR failed; seamlessly failing over to backup provider"
        );
        on_switch(backup);
        attempted.push(backup);

        match transcribe_batch_with_retry(backup, captured, config, vocabulary, cancel.clone())
            .await
        {
            Ok(mut res) => {
                res.fallback_from = Some(primary);
                return Ok(res);
            }
            Err(AsrError::Cancelled) => {
                return Err(AsrFailoverError {
                    primary_provider: primary,
                    attempted_providers: attempted,
                    error: AsrError::Cancelled,
                });
            }
            Err(AsrError::EmptyTranscript) => {
                tracing::warn!(
                    backup = %backup.as_str(),
                    "Backup ASR returned empty transcript; preserving original failure for recovery"
                );
            }
            Err(backup_err) => {
                tracing::warn!(
                    backup = %backup.as_str(),
                    error = %backup_err.user_message(),
                    "Backup ASR provider also failed"
                );
                last_real_err = backup_err;
            }
        }
    }

    Err(AsrFailoverError {
        primary_provider: primary,
        attempted_providers: attempted,
        error: last_real_err,
    })
}

/// Retries transcription of an already-recorded `CapturedAudio` (from a saved failed recording).
///
/// - When `provider_override` is `Some(p)`, tries that exact provider (batch mode) with Layer 1
///   transient retry only (predictable manual override).
/// - When `provider_override` is `None`, starts from `config.asr.active_provider.as_batch_provider()`
///   and seamlessly runs the full Layer 1 + Layer 2 fallback chain.
pub async fn transcribe_for_recovery<F>(
    audio: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    provider_override: Option<AsrProviderKind>,
    cancel: CancellationToken,
    mut on_switch: F,
) -> Result<AsrResult, AsrFailoverError>
where
    F: FnMut(AsrProviderKind) + Send,
{
    if cancel.is_cancelled() {
        let p = provider_override
            .unwrap_or(config.asr.active_provider)
            .as_batch_provider();
        return Err(AsrFailoverError {
            primary_provider: p,
            attempted_providers: vec![p],
            error: AsrError::Cancelled,
        });
    }

    if let Some(explicit) = provider_override {
        let target = explicit.as_batch_provider();
        on_switch(target);
        let res = transcribe_batch_with_retry(target, audio, config, vocabulary, cancel.clone())
            .await
            .map_err(|error| AsrFailoverError {
                primary_provider: target,
                attempted_providers: vec![target],
                error,
            })?;
        return heal_prompt_echo_if_needed(
            target,
            res,
            audio,
            config,
            vocabulary,
            cancel,
            &mut on_switch,
        )
        .await;
    }

    let primary = config.asr.active_provider.as_batch_provider();
    on_switch(primary);
    let res = match transcribe_batch_with_retry(
        primary,
        audio,
        config,
        vocabulary,
        cancel.clone(),
    )
    .await
    {
        Ok(res) => res,
        Err(primary_err) => {
            run_fallback_chain(
                primary,
                primary_err,
                audio,
                config,
                vocabulary,
                cancel.clone(),
                &mut on_switch,
            )
            .await?
        }
    };

    heal_prompt_echo_if_needed(
        primary,
        res,
        audio,
        config,
        vocabulary,
        cancel,
        &mut on_switch,
    )
    .await
}

/// Layer 1: Direct batch transcription with at most 1 automatic retry on transient socket/5xx errors.
pub async fn transcribe_batch_with_retry(
    provider: AsrProviderKind,
    audio: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    match transcribe_batch_audio(provider, audio, config, vocabulary, cancel.clone()).await {
        Ok(res) => Ok(res),
        Err(err) if err.is_retryable_same_provider() && !cancel.is_cancelled() => {
            let needs_backoff = err.is_server_busy_5xx();
            tracing::warn!(
                provider = %provider.as_str(),
                backoff = needs_backoff,
                error = %err.user_message(),
                "Transient batch ASR failure; retrying once on fresh connection"
            );
            if needs_backoff {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(AsrError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
            }
            transcribe_batch_audio(provider, audio, config, vocabulary, cancel).await
        }
        Err(err) => Err(err),
    }
}

impl Drop for AsrSession {
    fn drop(&mut self) {
        if let Some(handle) = self.realtime_task.take() {
            handle.abort();
        }
    }
}

/// Convenience entry point matching `audio::start_capture` ergonomics.
pub fn start_session(
    config: &AppConfig,
    vocabulary: &[String],
    pcm_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    cancel: CancellationToken,
) -> AsrSession {
    AsrSession::start(config, vocabulary, pcm_rx, cancel)
}

/// Direct batch transcription helper for an already-captured in-memory `CapturedAudio`.
pub async fn transcribe_batch_audio(
    provider: AsrProviderKind,
    audio: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    match provider {
        AsrProviderKind::TinyAsr => local::transcribe(audio, config, vocabulary, cancel).await,
        AsrProviderKind::AliyunRealtime | AsrProviderKind::AliyunBatch => {
            aliyun::transcribe_batch(audio, config, vocabulary, cancel).await
        }
        AsrProviderKind::DeepseekAsr => deepseek::transcribe(audio, config, cancel).await,
        AsrProviderKind::OpenaiCompat => {
            openai_compat::transcribe(audio, config, vocabulary, cancel).await
        }
    }
}

/// Verifies connectivity and API credentials for the requested ASR provider (called by `ui_app.rs`).
pub async fn test_connection(provider: AsrProviderKind, config: &AppConfig) -> ConnectionTestResult {
    match provider {
        AsrProviderKind::TinyAsr => local::check_model().await,
        AsrProviderKind::AliyunRealtime => aliyun::test_realtime_connection(config).await,
        AsrProviderKind::AliyunBatch => aliyun::test_batch_connection(config).await,
        AsrProviderKind::DeepseekAsr => deepseek::test_connection(config).await,
        AsrProviderKind::OpenaiCompat => openai_compat::test_connection(config).await,
    }
}

/// Maximum vocabulary terms sent to Aliyun Qwen ASR (`corpus.text` / `system` context).
pub(crate) const ALIYUN_HINT_MAX_TERMS: usize = 60;
/// Maximum Unicode characters sent to Aliyun Qwen ASR (`corpus.text` / `system` context).
pub(crate) const ALIYUN_HINT_MAX_CHARS: usize = 600;
/// Maximum vocabulary terms sent to OpenAI-compatible Whisper `prompt` (~224 token window).
pub(crate) const OPENAI_HINT_MAX_TERMS: usize = 50;
/// Maximum Unicode characters sent to OpenAI-compatible Whisper `prompt`.
pub(crate) const OPENAI_HINT_MAX_CHARS: usize = 450;

/// Selects and orders the subset of personal vocabulary terms sent as an ASR decoder prefix hint.
///
/// Downstream LLM polishing still receives 100% of `vocabulary.txt`; for ASR prefix conditioning:
/// 1. Preserves the top `max_terms / 2` active hit-ranked entries as-is (protecting high-frequency CJK terms).
/// 2. When `vocabulary` exceeds `max_terms`, prioritizes ASCII/mixed-script technical terms ahead of
///    zero-hit pure-CJK tail entries because `zh` ASR suffers its worst acoustic errors on Latin terms.
pub(crate) fn select_asr_vocabulary_terms(
    vocabulary: &[String],
    max_terms: usize,
    max_chars: usize,
) -> Vec<String> {
    if max_terms == 0 || max_chars == 0 {
        return Vec::new();
    }

    let mut seen = std::collections::HashSet::new();
    let mut cleaned: Vec<String> = Vec::with_capacity(vocabulary.len());
    for raw in vocabulary {
        let term = raw.trim();
        if term.is_empty() || term.starts_with('#') {
            continue;
        }
        if seen.insert(term.to_lowercase()) {
            cleaned.push(term.to_string());
        }
    }

    if cleaned.len() > max_terms {
        let head_keep = (max_terms / 2).min(cleaned.len());
        let tail = cleaned.split_off(head_keep);
        let (ascii_or_mixed, pure_non_ascii): (Vec<String>, Vec<String>) = tail
            .into_iter()
            .partition(|t| t.chars().any(|c| c.is_ascii_alphanumeric()));
        cleaned.extend(ascii_or_mixed);
        cleaned.extend(pure_non_ascii);
    }

    let mut selected = Vec::with_capacity(cleaned.len().min(max_terms));
    let mut used_chars = 0usize;
    for term in cleaned {
        if selected.len() >= max_terms {
            break;
        }
        let term_chars = term.chars().count();
        let sep_len = usize::from(!selected.is_empty());
        if used_chars + sep_len + term_chars > max_chars {
            continue;
        }
        used_chars += sep_len + term_chars;
        selected.push(term);
    }

    selected
}

/// Joins selected personal vocabulary terms one-per-line (`\n`) rather than comma-separated (`", "`),
/// avoiding natural-language enumeration patterns that induce LLM-ASR decoders to continue listing terms.
pub(crate) fn build_vocabulary_hint(
    vocabulary: &[String],
    max_terms: usize,
    max_chars: usize,
) -> Option<String> {
    let selected = select_asr_vocabulary_terms(vocabulary, max_terms, max_chars);
    if selected.is_empty() {
        None
    } else {
        Some(selected.join("\n"))
    }
}

pub(crate) fn sent_vocabulary_terms_for_provider(
    provider: AsrProviderKind,
    vocabulary: &[String],
) -> Vec<String> {
    match provider {
        AsrProviderKind::AliyunRealtime | AsrProviderKind::AliyunBatch => {
            select_asr_vocabulary_terms(vocabulary, ALIYUN_HINT_MAX_TERMS, ALIYUN_HINT_MAX_CHARS)
        }
        AsrProviderKind::OpenaiCompat => {
            select_asr_vocabulary_terms(vocabulary, OPENAI_HINT_MAX_TERMS, OPENAI_HINT_MAX_CHARS)
        }
        AsrProviderKind::DeepseekAsr | AsrProviderKind::TinyAsr => Vec::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptEchoDetection {
    pub reason: &'static str,
    pub matched_terms: usize,
    pub strip_range: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
struct VocabSpanMatch {
    start: usize,
    end: usize,
    vocab_idx: usize,
    term_chars: usize,
}

fn is_ascii_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_pure_separator_gap(gap: &str) -> bool {
    gap.chars().count() <= 12 && gap.chars().all(|c| !c.is_alphanumeric())
}

fn find_non_overlapping_vocab_matches(
    raw_text: &str,
    sent_terms: &[String],
) -> Vec<VocabSpanMatch> {
    // `to_ascii_lowercase` guarantees 1-to-1 UTF-8 byte offsets with `raw_text`.
    let text_lower = raw_text.to_ascii_lowercase();
    let mut candidates: Vec<VocabSpanMatch> = Vec::new();

    for (vocab_idx, raw_term) in sent_terms.iter().enumerate() {
        let term = raw_term.trim();
        if term.is_empty() {
            continue;
        }
        let term_lower = term.to_ascii_lowercase();
        if text_lower.len() < term_lower.len() {
            continue;
        }

        let term_chars = term.chars().count();
        let starts_ascii_alnum = term_lower
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        let ends_ascii_alnum = term_lower
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());

        let mut search_from = 0usize;
        while search_from < text_lower.len() {
            let Some(rel) = text_lower[search_from..].find(&term_lower) else {
                break;
            };
            let start = search_from + rel;
            let end = start + term_lower.len();

            let left_ok = !starts_ascii_alnum
                || text_lower[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|prev| !is_ascii_ident_char(prev));
            let right_ok = !ends_ascii_alnum
                || text_lower[end..]
                    .chars()
                    .next()
                    .is_none_or(|next| !is_ascii_ident_char(next));

            if left_ok && right_ok {
                candidates.push(VocabSpanMatch {
                    start,
                    end,
                    vocab_idx,
                    term_chars,
                });
                search_from = end;
            } else {
                let step = text_lower[start..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
                search_from = start + step;
            }
        }
    }

    candidates.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then_with(|| (b.end - b.start).cmp(&(a.end - a.start)))
            .then_with(|| a.vocab_idx.cmp(&b.vocab_idx))
    });

    let mut accepted: Vec<VocabSpanMatch> = Vec::new();
    let mut last_end = 0usize;
    for cand in candidates {
        if cand.start >= last_end {
            last_end = cand.end;
            accepted.push(cand);
        }
    }
    accepted
}

fn is_list_comma_or_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | '，' | '、' | ';' | '；' | ':')
}

fn compute_cluster_strip_range(
    raw_text: &str,
    first: &VocabSpanMatch,
    last: &VocabSpanMatch,
) -> (usize, usize) {
    let prefix = &raw_text[..first.start];
    let prefix_trimmed = prefix.trim_end();
    let tail = &raw_text[last.end..];
    let tail_has_speech = tail.chars().any(char::is_alphanumeric);

    // If `first` directly follows a spoken word/particle (e.g. `"deepseek-v3 和 v4，集群..."`),
    // `first` (`v4`) is the user's real spoken anchor word and the echoed continuation begins at `first.end`.
    let anchor_is_spoken = prefix_trimmed
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);

    let strip_start = if anchor_is_spoken {
        first.end
    } else if !tail_has_speech {
        // When stripping to end-of-utterance, also absorb a dangling list comma before `first`.
        prefix
            .trim_end_matches(is_list_comma_or_space)
            .len()
    } else {
        first.start
    };

    let strip_end = if !tail_has_speech {
        raw_text.len()
    } else {
        // Mid-utterance echo: consume one trailing separator gap after `last.end` so surrounding clauses join cleanly.
        let consumed: usize = tail
            .chars()
            .take_while(|c| !c.is_alphanumeric())
            .map(char::len_utf8)
            .sum();
        last.end + consumed
    };

    (strip_start.min(strip_end), strip_end)
}

/// Estimates spoken syllable-equivalent units so English tokens aren't over-counted by raw char length.
fn estimate_spoken_units(text: &str) -> usize {
    let mut units = 0usize;
    let mut ascii_run = 0usize;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            ascii_run += 1;
        } else {
            if ascii_run > 0 {
                units += ascii_run.div_ceil(3).clamp(1, 6);
                ascii_run = 0;
            }
            if ch.is_alphanumeric() {
                units += 1;
            }
        }
    }
    if ascii_run > 0 {
        units += ascii_run.div_ceil(3).clamp(1, 6);
    }
    units
}

/// Detects LLM-ASR vocabulary prompt echo (context hallucination) across three general signals:
/// 1. Ordered hint continuation run (`>= 5` terms, or `>= 4` long/complete terms in ascending hint order
///    separated solely by punctuation/whitespace, tolerating up to 3 skipped hint entries per step).
/// 2. Unordered pure-list vocabulary burst (`>= 6` distinct hint terms separated solely by punctuation/whitespace).
/// 3. Physical human speech-rate ceiling exceeded concurrently with `>= 3` distinct hint matches.
pub(crate) fn detect_prompt_echo(
    raw_text: &str,
    sent_terms: &[String],
    audio_duration_ms: u64,
) -> Option<PromptEchoDetection> {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() || sent_terms.len() < 3 {
        return None;
    }

    let matches = find_non_overlapping_vocab_matches(raw_text, sent_terms);
    if matches.len() < 3 {
        return None;
    }

    // Signal 1: Ordered hint subsequence continuation run.
    let mut i = 0usize;
    while i < matches.len() {
        let mut j = i;
        while j + 1 < matches.len() {
            let gap = &raw_text[matches[j].end..matches[j + 1].start];
            let next_idx = matches[j + 1].vocab_idx;
            let cur_idx = matches[j].vocab_idx;
            if is_pure_separator_gap(gap) && next_idx > cur_idx && (next_idx - cur_idx) <= 4 {
                j += 1;
            } else {
                break;
            }
        }
        let run_len = j - i + 1;
        let run_chars: usize = matches[i..=j].iter().map(|m| m.term_chars).sum();
        if run_len >= 5 || (run_len >= 4 && (run_chars >= 18 || run_len == sent_terms.len())) {
            return Some(PromptEchoDetection {
                reason: "ordered_hint_subsequence",
                matched_terms: run_len,
                strip_range: Some(compute_cluster_strip_range(
                    raw_text,
                    &matches[i],
                    &matches[j],
                )),
            });
        }
        i = j + 1;
    }

    // Signal 2: Unordered contiguous pure-separator vocabulary cluster (`>= 6` distinct terms).
    let mut best_cluster: Option<(usize, usize, usize)> = None; // (start_idx, end_idx, distinct_count)
    let mut c_start = 0usize;
    while c_start < matches.len() {
        let mut c_end = c_start;
        while c_end + 1 < matches.len()
            && is_pure_separator_gap(&raw_text[matches[c_end].end..matches[c_end + 1].start])
        {
            c_end += 1;
        }
        let distinct: std::collections::HashSet<usize> =
            matches[c_start..=c_end].iter().map(|m| m.vocab_idx).collect();
        let distinct_len = distinct.len();
        if distinct_len >= 6 {
            return Some(PromptEchoDetection {
                reason: "unordered_vocab_cluster",
                matched_terms: distinct_len,
                strip_range: Some(compute_cluster_strip_range(
                    raw_text,
                    &matches[c_start],
                    &matches[c_end],
                )),
            });
        }
        if distinct_len >= 3
            && best_cluster.is_none_or(|(_, _, best_d)| distinct_len > best_d)
        {
            best_cluster = Some((c_start, c_end, distinct_len));
        }
        c_start = c_end + 1;
    }

    // Signal 3: Acoustic human speech-rate ceiling + multiple hint hits.
    if audio_duration_ms > 0 {
        let units = estimate_spoken_units(raw_text);
        let duration_secs = (audio_duration_ms as f64 / 1000.0).max(0.25);
        let max_plausible_units = (12.0 + duration_secs * 11.0).ceil() as usize;
        let distinct_all: std::collections::HashSet<usize> =
            matches.iter().map(|m| m.vocab_idx).collect();

        if units > max_plausible_units && distinct_all.len() >= 3 {
            let strip_range = best_cluster.map(|(s, e, _)| {
                compute_cluster_strip_range(raw_text, &matches[s], &matches[e])
            });
            return Some(PromptEchoDetection {
                reason: "speech_rate_vocab_burst",
                matched_terms: distinct_all.len(),
                strip_range,
            });
        }
    }

    None
}

/// Emergency offline fallback: excises the detected echo span when all no-corpus batch retries fail.
pub(crate) fn strip_prompt_echo(raw_text: &str, echo: &PromptEchoDetection) -> Option<String> {
    let (start, end) = echo.strip_range?;
    if start > end || end > raw_text.len() {
        return None;
    }
    let mut out = String::with_capacity(raw_text.len().saturating_sub(end - start));
    out.push_str(&raw_text[..start]);
    out.push_str(&raw_text[end..]);
    let cleaned = out.trim().trim_end_matches([',', '，', '、']).trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

async fn heal_prompt_echo_if_needed<F>(
    primary: AsrProviderKind,
    res: AsrResult,
    captured: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
    on_switch: &mut F,
) -> Result<AsrResult, AsrFailoverError>
where
    F: FnMut(AsrProviderKind) + Send,
{
    // Local phrase biasing does not prepend a text prompt.
    if vocabulary.is_empty() || res.provider == AsrProviderKind::TinyAsr
        || (res.provider == AsrProviderKind::AliyunRealtime
            && aliyun::detect_ws_protocol(&res.model, &config.asr.aliyun.ws_url)
                == aliyun::AliyunWsProtocol::FunAsrInference)
    {
        return Ok(res);
    }

    let sent_terms = sent_vocabulary_terms_for_provider(res.provider, vocabulary);
    let Some(echo) = detect_prompt_echo(&res.raw_text, &sent_terms, captured.duration_ms) else {
        return Ok(res);
    };

    tracing::warn!(
        provider = %res.provider.as_str(),
        model = %res.model,
        reason = %echo.reason,
        matched_terms = echo.matched_terms,
        duration_ms = captured.duration_ms,
        raw_chars = res.raw_text.chars().count(),
        "Detected ASR vocabulary prompt echo; re-transcribing clean audio without vocabulary hint"
    );

    let mut candidates: Vec<AsrProviderKind> = Vec::new();
    let same_vendor_batch = res.provider.as_batch_provider();
    if config.is_asr_provider_ready(same_vendor_batch, true) {
        candidates.push(same_vendor_batch);
    }
    for backup in config.resolve_fallback_providers(res.provider) {
        let batch_p = backup.as_batch_provider();
        if !candidates.contains(&batch_p) {
            candidates.push(batch_p);
        }
    }

    let mut attempted = vec![res.provider];
    let mut last_err: Option<AsrError> = None;

    for cand in candidates {
        if cancel.is_cancelled() {
            return Err(AsrFailoverError {
                primary_provider: primary,
                attempted_providers: attempted,
                error: AsrError::Cancelled,
            });
        }

        on_switch(cand);
        if !attempted.contains(&cand) {
            attempted.push(cand);
        }

        match transcribe_batch_with_retry(cand, captured, config, &[], cancel.clone()).await {
            Ok(mut clean_res) => {
                clean_res.fallback_from = if cand != primary {
                    Some(primary)
                } else {
                    res.fallback_from
                };
                return Ok(clean_res);
            }
            Err(AsrError::Cancelled) => {
                return Err(AsrFailoverError {
                    primary_provider: primary,
                    attempted_providers: attempted,
                    error: AsrError::Cancelled,
                });
            }
            Err(AsrError::EmptyTranscript) => {
                // Pure acoustic re-transcription proved the clip had no real speech (silent/noise echo).
                return Err(AsrFailoverError {
                    primary_provider: primary,
                    attempted_providers: attempted,
                    error: AsrError::EmptyTranscript,
                });
            }
            Err(err) => {
                tracing::warn!(
                    provider = %cand.as_str(),
                    error = %err.user_message(),
                    "No-corpus echo-recovery batch ASR attempt failed"
                );
                last_err = Some(err);
            }
        }
    }

    // Last-resort offline fallback: strip the echoed span if real spoken text remains.
    if let Some(stripped) = strip_prompt_echo(&res.raw_text, &echo) {
        tracing::warn!(
            stripped_chars = stripped.chars().count(),
            "All no-corpus batch retries failed; falling back to deterministic echo span stripping"
        );
        let mut salvaged = res;
        salvaged.raw_text = stripped;
        return Ok(salvaged);
    }

    Err(AsrFailoverError {
        primary_provider: primary,
        attempted_providers: attempted,
        error: last_err.unwrap_or(AsrError::EmptyTranscript),
    })
}

/// Classifies HTTP status codes and API error bodies into crisp, secret-redacted `AsrError` variants.
pub(crate) fn classify_http_error(status: StatusCode, body: &str, provider: &str) -> AsrError {
    let detail = extract_api_error_detail(body);
    let code = status.as_u16();
    match code {
        401 | 403 => AsrError::AuthFailed(format!(
            "{provider} 鉴权失败 (HTTP {code})，请检查 API Key{}",
            suffix_detail(&detail)
        )),
        408 | 504 => AsrError::Timeout(0),
        413 => AsrError::LimitExceeded(format!(
            "{provider} 音频体积超出上限 (HTTP 413){}",
            suffix_detail(&detail)
        )),
        429 => AsrError::RateLimited(format!(
            "{provider} 请求限流或额度不足 (HTTP 429){}",
            suffix_detail(&detail)
        )),
        500..=599 => AsrError::Network(format!(
            "{provider} 服务端暂时繁忙 (HTTP {code}){}",
            suffix_detail(&detail)
        )),
        _ => AsrError::Protocol(format!(
            "{provider} 请求失败 (HTTP {code}){}",
            suffix_detail(&detail)
        )),
    }
}

pub(crate) fn format_reqwest_error(
    err: reqwest::Error,
    timeout_ms: u64,
    provider: &str,
) -> AsrError {
    if err.is_timeout() {
        return AsrError::Timeout(timeout_ms);
    }
    let clean = sanitize_error_message(&err.to_string());
    if err.is_connect() {
        AsrError::Network(format!("{provider} 网络连接失败: {clean}"))
    } else {
        AsrError::Network(format!("{provider} 请求异常: {clean}"))
    }
}

pub(crate) fn extract_api_error_detail(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        let extracted = val
            .pointer("/error/message")
            .or_else(|| val.get("message"))
            .or_else(|| val.get("detail"))
            .or_else(|| val.get("error"))
            .and_then(Value::as_str);
        if let Some(msg) = extracted {
            return truncate_chars(&sanitize_error_message(msg.trim()), 180);
        }
    }
    truncate_chars(&sanitize_error_message(trimmed), 180)
}

fn suffix_detail(detail: &str) -> String {
    if detail.is_empty() {
        String::new()
    } else {
        format!(": {detail}")
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Public sherpa-onnx-paraformer-zh-2024-03-09/test_wavs clips, no cloud key.
    #[tokio::test]
    #[ignore = "requires target/tinyasr-eval audio and the bundled Chinese model"]
    async fn tinyasr_local_dictation() {
        let mut cfg = AppConfig::default();
        cfg.asr.active_provider = serde_json::from_str(r#""tinyasr""#).unwrap();
        cfg.asr.aliyun.api_key = "unused".into();
        assert!(cfg.resolve_fallback_providers(cfg.asr.active_provider).is_empty());
        for file in ["0.wav", "1.wav", "2-zh-en.wav"] {
            let bytes = std::fs::read(format!("target/tinyasr-eval/{file}")).unwrap();
            let audio = crate::audio::decode_wav_to_captured_audio(&bytes).unwrap();
            let (_, rx) = mpsc::unbounded_channel();
            let session = start_session(&cfg, &[], rx, CancellationToken::new());
            let result = session.finish(&audio).await.unwrap();
            assert_eq!(result.provider, cfg.asr.active_provider);
            assert!(!result.raw_text.is_empty());
            println!("{file} {}ms -> {}ms {}", audio.duration_ms, result.latency_ms, result.raw_text);
        }
    }

    #[tokio::test]
    async fn funasr_preserves_spoken_vocabulary_list() {
        let mut cfg = AppConfig::default();
        cfg.asr.fallback_enabled = false;
        cfg.asr.aliyun.http_url = "http://127.0.0.1:0".into();
        cfg.asr.aliyun.realtime_model = "fun-asr-realtime".into();
        let text = "请比较 Rust、Go、Python、Java、Swift";
        let vocab = ["Rust", "Go", "Python", "Java", "Swift"].map(String::from);
        let result = AsrResult {
            raw_text: text.into(),
            latency_ms: 0,
            provider: AsrProviderKind::AliyunRealtime,
            model: cfg.asr.aliyun.realtime_model.clone(),
            usage: None,
            fallback_from: None,
        };
        let audio = CapturedAudio {
            pcm_s16le: vec![0; 160_000],
            sample_rate: 16_000,
            channels: 1,
            duration_ms: 5_000,
            peak_rms: 0.2,
        };
        let output = heal_prompt_echo_if_needed(
            result.provider,
            result,
            &audio,
            &cfg,
            &vocab,
            CancellationToken::new(),
            &mut |_| panic!("unexpected echo retry"),
        )
        .await
        .unwrap();
        assert_eq!(output.raw_text, text);
    }

    #[test]
    fn vocabulary_hint_uses_newlines_prioritizes_ascii_overflow_and_skips_comments() {
        let vocab = vec![
            "# comment".into(),
            "  ".into(),
            "Rust".into(),
            "Tauri".into(),
            "DashScope".into(),
        ];
        assert_eq!(
            build_vocabulary_hint(&vocab, 10, 100).as_deref(),
            Some("Rust\nTauri\nDashScope")
        );
        assert_eq!(
            build_vocabulary_hint(&vocab, 2, 100).as_deref(),
            Some("Rust\nTauri")
        );
        assert_eq!(
            build_vocabulary_hint(&vocab, 10, 10).as_deref(),
            Some("Rust\nTauri")
        );
        assert_eq!(build_vocabulary_hint(&[], 10, 100), None);

        // Overflow prioritization: keeps active head (2), then prioritizes ASCII/mixed terms over cold pure-CJK tail.
        let overflow_vocab = vec![
            "架构".into(),
            "路由".into(),
            "统计".into(),
            "闭环".into(),
            "docker compose".into(),
            "微服务策略v2".into(),
        ];
        assert_eq!(
            select_asr_vocabulary_terms(&overflow_vocab, 4, 200),
            vec!["架构", "路由", "docker compose", "微服务策略v2"]
        );
    }

    #[test]
    fn prompt_echo_detector_catches_real_incident_variants_without_false_positives() {
        let sent_terms: Vec<String> = [
            "Agent", "框架", "架构", "路由", "deepseek", "docker", "redis", "key",
            "docker compose", "tailscale", "V3", "V4", "集群", "闭环", "统计", "Kafka",
            "微服务策略v2", "世界模型", "普罗米修斯", "ASR", "容器编排", "G1", "G2", "图谱",
            "slop", "typescript", "HuggingFace", "webdav", "arxiv", "PyTorch", "TensorRT",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        // 1. Ordered induction-head prompt-echo tail continuation pattern.
        let polluted = "根据他说的这个，把我们目前做实验走的那个 API key 换成我们 Redis 的这个 docker compose 去调用，然后也是 deepseek-v3 和 v4，集群，闭环，统计，Kafka，微服务策略v2，世界模型，普罗米修斯，ASR，容器编排，G1，G2，图谱，slop，typescript，HuggingFace，webdav，arxiv，PyTorch，TensorRT。";
        let echo = detect_prompt_echo(polluted, &sent_terms, 14_742)
            .expect("must detect ordered prompt echo tail");
        assert_eq!(echo.reason, "ordered_hint_subsequence");
        assert!(echo.matched_terms >= 15);
        assert_eq!(
            strip_prompt_echo(polluted, &echo).as_deref(),
            Some("根据他说的这个，把我们目前做实验走的那个 API key 换成我们 Redis 的这个 docker compose 去调用，然后也是 deepseek-v3 和 v4")
        );

        // 2. Mid-utterance echo with skipped hint items preserves both prefix and trailing real speech on fallback strip.
        let mid_echo = "先把配置保存一下，集群，统计，微服务策略v2，普罗米修斯，容器编排，然后再跑一轮测试。";
        let mid_det = detect_prompt_echo(mid_echo, &sent_terms, 9_000)
            .expect("must detect mid-utterance echo tolerating skipped hint words");
        assert_eq!(
            strip_prompt_echo(mid_echo, &mid_det).as_deref(),
            Some("先把配置保存一下，然后再跑一轮测试。")
        );

        // 3. Scrambled out-of-order pure vocabulary dump on noisy/short audio.
        let scrambled = "TensorRT、框架、HuggingFace、集群、普罗米修斯、tailscale、世界模型";
        let scr_det = detect_prompt_echo(scrambled, &sent_terms, 4_000)
            .expect("must detect unordered pure-list vocabulary dump");
        assert_eq!(scr_det.reason, "unordered_vocab_cluster");
        assert_eq!(strip_prompt_echo(scrambled, &scr_det), None);

        // 4. Short-duration physical speech-rate impossibility burst (0.6s audio spitting out massive text + vocab).
        let burst = "这里突然冒出一大段不合常理的高速幻觉文本包含 HuggingFace 还有 普罗米修斯 以及 微服务策略v2 和大量无关废话内容根本不可能在零点六秒内说完";
        let burst_det = detect_prompt_echo(burst, &sent_terms, 600)
            .expect("must detect impossible speech-rate burst with vocab hits");
        assert_eq!(burst_det.reason, "speech_rate_vocab_burst");

        // 5. Legitimate natural dictation mentioning 6+ hotwords in normal Chinese clauses MUST NOT false-trigger.
        let legit = "我今天用 deepseek 和 docker compose 配合 redis 调了一下 API key，顺便在 tailscale 集群环境里看了眼统计和闭环。";
        assert_eq!(detect_prompt_echo(legit, &sent_terms, 11_500), None);
    }

    #[tokio::test]
    async fn prompt_echo_triggers_clean_no_corpus_batch_retranscription_and_offline_strip_fallback() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        async fn spawn_recording_http(
            responses: Vec<&'static str>,
        ) -> (String, Arc<Mutex<Vec<String>>>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let req_clone = Arc::clone(&requests);
            tokio::spawn(async move {
                for resp in responses {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let mut raw_req = Vec::new();
                    let mut buf = [0u8; 4096];
                    while let Ok(Ok(n)) =
                        tokio::time::timeout(Duration::from_millis(80), socket.read(&mut buf)).await
                    {
                        if n == 0 {
                            break;
                        }
                        raw_req.extend_from_slice(&buf[..n]);
                    }
                    req_clone
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&raw_req).into_owned());
                    if !resp.is_empty() {
                        let _ = socket.write_all(resp.as_bytes()).await;
                    }
                    let _ = socket.shutdown().await;
                }
            });
            (format!("http://127.0.0.1:{}", addr.port()), requests)
        }

        let audio = CapturedAudio {
            pcm_s16le: vec![0u8; 3200 * 50],
            sample_rate: 16_000,
            channels: 1,
            duration_ms: 5_000,
            peak_rms: 0.2,
        };
        let vocab: Vec<String> = [
            "V3", "V4", "集群", "闭环", "统计", "Kafka", "世界模型", "普罗米修斯",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let echoed_body = r#"{"choices":[{"message":{"content":"换成 deepseek-v3 和 v4，集群，闭环，统计，Kafka，世界模型，普罗米修斯。"}}]}"#;
        let clean_body = r#"{"choices":[{"message":{"content":"换成 deepseek-v3 和 v4。"}}]}"#;
        let resp_echo = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                echoed_body.len(),
                echoed_body
            )
            .into_boxed_str(),
        );
        let resp_clean = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                clean_body.len(),
                clean_body
            )
            .into_boxed_str(),
        );

        // Case A: First call echoes vocabulary; automatic retry omits `"role":"system"` and returns clean transcript.
        let (ali_url, recorded_reqs) = spawn_recording_http(vec![resp_echo, resp_clean]).await;
        let mut cfg = AppConfig::default();
        cfg.asr.active_provider = AsrProviderKind::AliyunBatch;
        cfg.asr.aliyun.api_key = "sk-test-ali".into();
        cfg.asr.aliyun.http_url = format!("{ali_url}/compatible-mode/v1");
        cfg.asr.fallback_enabled = false;

        let healed = transcribe_for_recovery(
            &audio,
            &cfg,
            &vocab,
            None,
            CancellationToken::new(),
            |_| {},
        )
        .await
        .expect("should self-heal prompt echo via no-corpus batch re-transcription");
        assert_eq!(healed.raw_text, "换成 deepseek-v3 和 v4。");
        {
            let reqs = recorded_reqs.lock().unwrap();
            assert_eq!(reqs.len(), 2);
            assert!(reqs[0].contains("\"role\":\"system\""));
            assert!(!reqs[1].contains("\"role\":\"system\""));
        }

        // Case B: If no-corpus batch re-transcription fails (HTTP 503), offline span stripping still salvages clean prefix.
        let resp_503 =
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
        let (ali_offline_url, _) =
            spawn_recording_http(vec![resp_echo, resp_503, resp_503]).await;
        cfg.asr.aliyun.http_url = format!("{ali_offline_url}/compatible-mode/v1");

        let salvaged = transcribe_for_recovery(
            &audio,
            &cfg,
            &vocab,
            None,
            CancellationToken::new(),
            |_| {},
        )
        .await
        .expect("should salvage spoken prefix via deterministic echo stripping when offline");
        assert_eq!(salvaged.raw_text, "换成 deepseek-v3 和 v4");
    }

    #[test]
    fn http_error_classification_redacts_secrets() {
        let body = r#"{"error":{"message":"Invalid token Bearer sk-secret1234567890abcdef"}}"#;
        let err = classify_http_error(StatusCode::UNAUTHORIZED, body, "DeepSeek ASR");
        assert!(matches!(err, AsrError::AuthFailed(_)));
        let msg = err.user_message();
        assert!(!msg.contains("sk-secret1234567890abcdef"));
        assert!(msg.contains("Bearer [REDACTED]"));

        let rate = classify_http_error(StatusCode::TOO_MANY_REQUESTS, "", "阿里云");
        assert!(matches!(rate, AsrError::RateLimited(_)));
    }

    #[test]
    fn selects_ipv4_client_for_domains_and_dual_stack_only_for_ipv6_literals() {
        assert!(!is_ipv6_literal_url("https://api.deepseek.com/v1/chat/completions"));
        assert!(!is_ipv6_literal_url("http://127.0.0.1:8080/v1"));
        assert!(!is_ipv6_literal_url("http://localhost:11434/v1"));
        assert!(is_ipv6_literal_url("http://[::1]:11434/v1"));
        assert!(is_ipv6_literal_url("https://[2001:db8::1]/v1"));

        // Ensure both client pools initialize cleanly without panicking.
        let v4_ptr = http_client_for_url("https://api.deepseek.com/v1") as *const reqwest::Client;
        let v6_ptr = http_client_for_url("http://[::1]:11434/v1") as *const reqwest::Client;
        assert_ne!(v4_ptr, v6_ptr);
    }

    #[test]
    fn error_retry_and_fallback_policies_classify_accurately() {
        // Stale socket / 503 -> retryable same provider AND cross-provider fallback allowed
        let stale = AsrError::Network("DeepSeek ASR 请求异常: connection closed before message completed".into());
        assert!(stale.is_retryable_same_provider());
        assert!(!stale.is_server_busy_5xx());
        assert!(stale.allows_fallback_to(AsrProviderKind::DeepseekAsr, AsrProviderKind::AliyunBatch));

        let busy_503 = AsrError::Network("DeepSeek ASR 服务端暂时繁忙 (HTTP 503)".into());
        assert!(busy_503.is_retryable_same_provider());
        assert!(busy_503.is_server_busy_5xx());

        // DNS offline error -> skip same-provider retry (fail fast), allow fallback (e.g. local/other route)
        let dns = AsrError::Network("DeepSeek ASR 网络连接失败: dns error: failed to lookup address".into());
        assert!(!dns.is_retryable_same_provider());
        assert!(dns.allows_fallback_to(AsrProviderKind::DeepseekAsr, AsrProviderKind::AliyunBatch));

        // LimitExceeded (e.g. DeepSeek > 120s) -> never retry same provider, DO fail over to AliyunBatch
        let limit = AsrError::LimitExceeded("超过 120 秒".into());
        assert!(!limit.is_retryable_same_provider());
        assert!(limit.allows_fallback_to(AsrProviderKind::DeepseekAsr, AsrProviderKind::AliyunBatch));

        // AuthFailed -> skip same-vendor batch, DO allow cross-vendor fallback
        let auth = AsrError::AuthFailed("HTTP 401".into());
        assert!(!auth.is_retryable_same_provider());
        assert!(!auth.allows_fallback_to(AsrProviderKind::AliyunRealtime, AsrProviderKind::AliyunBatch));
        assert!(auth.allows_fallback_to(AsrProviderKind::AliyunRealtime, AsrProviderKind::DeepseekAsr));

        // Cancelled & EmptyTranscript -> never retry or fall back
        assert!(!AsrError::Cancelled.allows_fallback_to(AsrProviderKind::AliyunRealtime, AsrProviderKind::DeepseekAsr));
        assert!(!AsrError::EmptyTranscript.allows_fallback_to(AsrProviderKind::AliyunRealtime, AsrProviderKind::DeepseekAsr));

        let failover_err = AsrFailoverError {
            primary_provider: AsrProviderKind::DeepseekAsr,
            attempted_providers: vec![AsrProviderKind::DeepseekAsr, AsrProviderKind::AliyunBatch],
            error: dns,
        };
        let summary = failover_err.user_message();
        assert!(summary.contains("DeepSeek → 百炼批式"));
    }

    #[tokio::test]
    async fn layer1_transient_retry_and_layer2_cross_provider_failover_end_to_end() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        async fn spawn_scripted_http(responses: Vec<&'static str>) -> (String, Arc<AtomicUsize>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_clone = Arc::clone(&hits);
            tokio::spawn(async move {
                for resp in responses {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    hits_clone.fetch_add(1, Ordering::SeqCst);
                    let mut buf = [0u8; 4096];
                    let _ = tokio::time::timeout(Duration::from_millis(200), socket.read(&mut buf))
                        .await;
                    if !resp.is_empty() {
                        let _ = socket.write_all(resp.as_bytes()).await;
                    }
                    let _ = socket.shutdown().await;
                }
            });
            (format!("http://127.0.0.1:{}", addr.port()), hits)
        }

        let audio = CapturedAudio {
            pcm_s16le: vec![0u8; 3200],
            sample_rate: 16_000,
            channels: 1,
            duration_ms: 100,
            peak_rms: 0.2,
        };

        // 1. Layer 1: DeepSeek returns 503 on first attempt, then 200 OK on retry.
        let body_ok = r#"{"text":"瞬时重试成功"}"#;
        let resp_503 = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
        let resp_200 = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_ok.len(),
                body_ok
            )
            .into_boxed_str(),
        );
        let (ds_url, ds_hits) = spawn_scripted_http(vec![resp_503, resp_200]).await;

        let mut cfg = AppConfig::default();
        cfg.asr.active_provider = AsrProviderKind::DeepseekAsr;
        cfg.asr.deepseek.api_key = "sk-test-ds".into();
        cfg.asr.deepseek.endpoint = format!("{ds_url}/v1/tools/asr");
        cfg.asr.fallback_enabled = false;

        let res = transcribe_for_recovery(
            &audio,
            &cfg,
            &[],
            None,
            CancellationToken::new(),
            |_| {},
        )
        .await
        .expect("Layer 1 transient 503 retry should recover seamlessly");
        assert_eq!(res.raw_text, "瞬时重试成功");
        assert_eq!(res.provider, AsrProviderKind::DeepseekAsr);
        assert_eq!(res.fallback_from, None);
        assert_eq!(ds_hits.load(Ordering::SeqCst), 2);

        // 2. Layer 2: DeepSeek fails twice (503, 503) -> seamlessly fails over to Aliyun Batch.
        let (ds_fail_url, ds_fail_hits) = spawn_scripted_http(vec![resp_503, resp_503]).await;
        let ali_body = r#"{"choices":[{"message":{"content":"跨服务商回退成功"}}]}"#;
        let ali_200 = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                ali_body.len(),
                ali_body
            )
            .into_boxed_str(),
        );
        let (ali_url, ali_hits) = spawn_scripted_http(vec![ali_200]).await;

        cfg.asr.deepseek.endpoint = format!("{ds_fail_url}/v1/tools/asr");
        cfg.asr.aliyun.api_key = "sk-test-ali".into();
        cfg.asr.aliyun.http_url = format!("{ali_url}/compatible-mode/v1");
        cfg.asr.fallback_enabled = true;
        cfg.asr.fallback_providers = vec![AsrProviderKind::AliyunBatch];

        let mut switched: Vec<AsrProviderKind> = Vec::new();
        let res2 = transcribe_for_recovery(
            &audio,
            &cfg,
            &[],
            None,
            CancellationToken::new(),
            |p| switched.push(p),
        )
        .await
        .expect("Layer 2 cross-provider failover should succeed via Aliyun Batch");
        assert_eq!(res2.raw_text, "跨服务商回退成功");
        assert_eq!(res2.provider, AsrProviderKind::AliyunBatch);
        assert_eq!(res2.fallback_from, Some(AsrProviderKind::DeepseekAsr));
        assert_eq!(
            switched,
            vec![AsrProviderKind::DeepseekAsr, AsrProviderKind::AliyunBatch]
        );
        assert_eq!(ds_fail_hits.load(Ordering::SeqCst), 2);
        assert_eq!(ali_hits.load(Ordering::SeqCst), 1);

        // 3. Layer 3 trigger: both primary and fallback fail -> returns rich attempted chain.
        let (ds_dead_url, _) = spawn_scripted_http(vec![resp_503, resp_503]).await;
        let (ali_dead_url, _) = spawn_scripted_http(vec![resp_503, resp_503]).await;
        cfg.asr.deepseek.endpoint = format!("{ds_dead_url}/v1/tools/asr");
        cfg.asr.aliyun.http_url = format!("{ali_dead_url}/compatible-mode/v1");

        let err = transcribe_for_recovery(
            &audio,
            &cfg,
            &[],
            None,
            CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap_err();
        assert_eq!(err.primary_provider, AsrProviderKind::DeepseekAsr);
        assert_eq!(
            err.attempted_providers,
            vec![AsrProviderKind::DeepseekAsr, AsrProviderKind::AliyunBatch]
        );
        assert!(err.user_message().contains("DeepSeek → 百炼批式"));
    }
}
