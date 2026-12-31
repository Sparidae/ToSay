use chrono::{DateTime, Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Single source of truth for ToSay runtime version (must match Cargo.toml, package.json, tauri.conf.json).
pub const APP_VERSION: &str = "0.2.7";

pub const QWEN4_ASR_STREAMING: &str = "qwen-audio-4-asr-streaming";
pub const QWEN4_ASR: &str = "qwen-audio-4-asr";

/// Embedded Win32 `.rc` icon resource IDs (compiled in `build.rs`).
pub const ICON_RES_APP: u16 = 32512;
pub const ICON_RES_TRAY_DARK: u16 = 32513;
pub const ICON_RES_TRAY_LIGHT: u16 = 32514;

/// Maximum recent latencies stored per model for P95 calculation.
const MAX_RECENT_LATENCIES: usize = 200;

// ---------------------------------------------------------------------------
// Secret redaction helpers (Security Red Line: never log/leak raw API keys)
// ---------------------------------------------------------------------------

/// Masks a secret token for safe logging.
pub fn redact_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "***".to_string();
    }
    let prefix: String = chars[..3].iter().collect();
    let suffix: String = chars[chars.len() - 2..].iter().collect();
    format!("{prefix}***{suffix}")
}

/// Scrubs common API key / Bearer token patterns from arbitrary error or log strings.
pub fn sanitize_error_message(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Check for "Bearer " (case-insensitive) on raw bytes so UTF-8 boundaries are never sliced blindly
        if i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"bearer ") {
            out.push_str(&input[i..i + 7]);
            i += 7;
            while i < bytes.len() && is_token_char(bytes[i]) {
                i += 1;
            }
            out.push_str("[REDACTED]");
            continue;
        }
        // Check for "sk-" prefix tokens (DashScope / DeepSeek / OpenAI style)
        if i + 3 <= bytes.len() && &bytes[i..i + 3] == b"sk-" {
            let mut j = i + 3;
            while j < bytes.len() && is_token_char(bytes[j]) {
                j += 1;
            }
            if j - i >= 12 {
                out.push_str("sk-[REDACTED]");
                i = j;
                continue;
            }
        }
        // Check for "api_key=" / "apikey=" / "authorization=" query params
        if let Some(prefix_len) = match_key_param(&bytes[i..]) {
            out.push_str(&input[i..i + prefix_len]);
            i += prefix_len;
            while i < bytes.len() && is_token_char(bytes[i]) {
                i += 1;
            }
            out.push_str("[REDACTED]");
            continue;
        }

        // Advance safely by one UTF-8 character
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}

fn match_key_param(bytes: &[u8]) -> Option<usize> {
    for pat in [b"api_key=".as_slice(), b"apikey=".as_slice(), b"authorization=".as_slice()] {
        if bytes.len() >= pat.len() && bytes[..pat.len()].eq_ignore_ascii_case(pat) {
            return Some(pat.len());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Configuration (`config.toml`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    #[default]
    SingleOrLong,
    Hold,
    Toggle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum AsrProviderKind {
    #[default]
    AliyunRealtime,
    AliyunBatch,
    DeepseekAsr,
    OpenaiCompat,
    #[serde(rename = "tinyasr")]
    TinyAsr,
}

impl AsrProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AliyunRealtime => "aliyun_realtime",
            Self::AliyunBatch => "aliyun_batch",
            Self::DeepseekAsr => "deepseek_asr",
            Self::OpenaiCompat => "openai_compat",
            Self::TinyAsr => "tinyasr",
        }
    }

    pub fn display_name_zh(&self) -> &'static str {
        match self {
            Self::AliyunRealtime => "阿里云百炼（实时）",
            Self::AliyunBatch => "阿里云百炼（批式）",
            Self::DeepseekAsr => "DeepSeek ASR",
            Self::OpenaiCompat => "OpenAI 兼容",
            Self::TinyAsr => "TinyASR 本地中文",
        }
    }

    pub fn short_name_zh(&self) -> &'static str {
        match self {
            Self::AliyunRealtime => "百炼实时",
            Self::AliyunBatch => "百炼批式",
            Self::DeepseekAsr => "DeepSeek",
            Self::OpenaiCompat => "OpenAI 兼容",
            Self::TinyAsr => "TinyASR",
        }
    }

    /// Maps streaming providers to their batch HTTP equivalent for post-capture failover / retry.
    pub fn as_batch_provider(self) -> Self {
        match self {
            Self::AliyunRealtime => Self::AliyunBatch,
            other => other,
        }
    }

    /// Returns true when two providers share the same upstream vendor & credentials.
    pub fn is_same_vendor(self, other: Self) -> bool {
        matches!(
            (self, other),
            (
                Self::AliyunRealtime | Self::AliyunBatch,
                Self::AliyunRealtime | Self::AliyunBatch
            )
        ) || self == other
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OverlayPosition {
    #[default]
    BottomCenter,
    NearCursor,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SoundCue {
    Start,
    Stop,
    Success,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GeneralConfig {
    pub launch_at_startup: bool,
    pub typing_speed_cpm: f64,
    pub currency: String,
    pub usd_to_cny: f64,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            launch_at_startup: false,
            typing_speed_cpm: 60.0,
            currency: "CNY".to_string(),
            usd_to_cny: 7.25,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HotkeyConfig {
    pub primary: String,
    pub raw_asr: Option<String>,
    pub cancel: String,
    pub trigger_mode: TriggerMode,
    pub hold_threshold_ms: u64,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            primary: "Ctrl+Space".to_string(),
            raw_asr: Some("Ctrl+Shift+Space".to_string()),
            cancel: "Esc".to_string(),
            trigger_mode: TriggerMode::SingleOrLong,
            hold_threshold_ms: 300,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_retain_mic_idle_secs() -> u64 {
    60
}

fn default_pre_roll_ms() -> u64 {
    150
}

fn default_wait_first_frame_ms() -> u64 {
    500
}

fn default_leading_silence_ms() -> u64 {
    120
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AudioConfig {
    pub input_device: Option<String>,
    pub min_duration_ms: u64,
    pub silence_rms_threshold: f32,
    /// Clip-safe soft-voice normalization (+15.5 dB max) for batch ASR engines (DeepSeek/OpenAI/Aliyun batch).
    #[serde(default = "default_true")]
    pub soft_voice_boost: bool,
    /// Warm standby microphone retention timeout in seconds after recording ends (`0` = pure on-demand release; clamped 0..=600).
    #[serde(default = "default_retain_mic_idle_secs")]
    pub retain_mic_idle_secs: u64,
    /// Pre-roll ring buffer length in milliseconds captured ahead of hotkey press during warm standby (clamped 0..=300).
    #[serde(default = "default_pre_roll_ms")]
    pub pre_roll_ms: u64,
    /// Max wait in ms for first real WASAPI audio frame during cold-start readiness (clamped 0..=1500).
    #[serde(default = "default_wait_first_frame_ms")]
    pub wait_first_frame_ms: u64,
    /// Leading digital silence prepended to encoded batch WAV payload to protect initial consonants (clamped 0..=300).
    #[serde(default = "default_leading_silence_ms")]
    pub leading_silence_ms: u64,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            min_duration_ms: 250,
            silence_rms_threshold: 0.008,
            soft_voice_boost: true,
            retain_mic_idle_secs: default_retain_mic_idle_secs(),
            pre_roll_ms: default_pre_roll_ms(),
            wait_first_frame_ms: default_wait_first_frame_ms(),
            leading_silence_ms: default_leading_silence_ms(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SoundsConfig {
    pub enabled: bool,
    /// Play the recording-start cue when recording begins (default `true`).
    #[serde(default = "default_true")]
    pub play_start_cue: bool,
    pub volume: f32,
    pub start_wav: Option<String>,
    pub stop_wav: Option<String>,
    pub success_wav: Option<String>,
    pub error_wav: Option<String>,
}

impl Default for SoundsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            play_start_cue: true,
            volume: 0.55,
            start_wav: None,
            stop_wav: None,
            success_wav: None,
            error_wav: None,
        }
    }
}

impl SoundsConfig {
    pub fn custom_path_for(&self, cue: SoundCue) -> Option<&str> {
        let opt = match cue {
            SoundCue::Start => self.start_wav.as_deref(),
            SoundCue::Stop => self.stop_wav.as_deref(),
            SoundCue::Success => self.success_wav.as_deref(),
            SoundCue::Error => self.error_wav.as_deref(),
        };
        opt.map(str::trim).filter(|s| !s.is_empty())
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AliyunAsrConfig {
    pub api_key: String,
    pub realtime_model: String,
    pub batch_model: String,
    pub ws_url: String,
    pub http_url: String,
    pub fallback_to_batch: bool,
}

impl Default for AliyunAsrConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            realtime_model: "qwen3-asr-flash-realtime".to_string(),
            batch_model: "qwen3-asr-flash".to_string(),
            ws_url: "wss://dashscope.aliyuncs.com/api-ws/v1/realtime".to_string(),
            http_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string(),
            fallback_to_batch: true,
        }
    }
}

impl std::fmt::Debug for AliyunAsrConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AliyunAsrConfig")
            .field("api_key", &redact_secret(&self.api_key))
            .field("realtime_model", &self.realtime_model)
            .field("batch_model", &self.batch_model)
            .field("ws_url", &self.ws_url)
            .field("http_url", &self.http_url)
            .field("fallback_to_batch", &self.fallback_to_batch)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DeepseekAsrConfig {
    pub api_key: String,
    pub endpoint: String,
    pub model: String,
}

impl Default for DeepseekAsrConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            endpoint: "https://api.deepseek.com/v1/tools/asr".to_string(),
            model: "deepseek-asr".to_string(),
        }
    }
}

impl std::fmt::Debug for DeepseekAsrConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeepseekAsrConfig")
            .field("api_key", &redact_secret(&self.api_key))
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OpenaiCompatAsrConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
}

impl Default for OpenaiCompatAsrConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: "https://api.openai.com/v1".to_string(),
            model: "whisper-1".to_string(),
        }
    }
}

impl std::fmt::Debug for OpenaiCompatAsrConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenaiCompatAsrConfig")
            .field("api_key", &redact_secret(&self.api_key))
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AsrConfig {
    pub active_provider: AsrProviderKind,
    pub language: String,
    pub timeout_ms: u64,
    /// Automatically fail over to backup ASR providers when the primary provider fails or hits limits.
    #[serde(default = "default_true")]
    pub fallback_enabled: bool,
    /// Optional explicit ordered backup ASR provider list. When empty and `fallback_enabled` is true,
    /// ToSay automatically uses other providers whose credentials are configured.
    #[serde(default)]
    pub fallback_providers: Vec<AsrProviderKind>,
    pub aliyun: AliyunAsrConfig,
    pub deepseek: DeepseekAsrConfig,
    pub openai_compat: OpenaiCompatAsrConfig,
}

impl Default for AsrConfig {
    fn default() -> Self {
        Self {
            active_provider: AsrProviderKind::AliyunRealtime,
            language: "zh".to_string(),
            timeout_ms: 15_000,
            fallback_enabled: true,
            fallback_providers: Vec::new(),
            aliyun: AliyunAsrConfig::default(),
            deepseek: DeepseekAsrConfig::default(),
            openai_compat: OpenaiCompatAsrConfig::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LlmConfig {
    pub enabled: bool,
    pub provider_preset: String,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub reasoning_effort: Option<String>,
    /// Total request timeout in ms (`0` = unlimited total duration for SSE streaming deslop).
    pub timeout_ms: u64,
    /// Maximum wait for the first visible text in ms (0 disables this limit).
    pub first_text_timeout_ms: u64,
    /// SSE timeout in ms without token progress (default 30_000). Heartbeats do not reset it.
    pub idle_timeout_ms: u64,
    pub min_chars: usize,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider_preset: "deepseek".to_string(),
            api_key: String::new(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            model: "deepseek-chat".to_string(),
            temperature: 0.2,
            max_tokens: 2048,
            reasoning_effort: Some("none".to_string()),
            timeout_ms: 0,
            first_text_timeout_ms: 3_000,
            idle_timeout_ms: 30_000,
            min_chars: 4,
        }
    }
}

impl std::fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmConfig")
            .field("enabled", &self.enabled)
            .field("provider_preset", &self.provider_preset)
            .field("api_key", &redact_secret(&self.api_key))
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("timeout_ms", &self.timeout_ms)
            .field("first_text_timeout_ms", &self.first_text_timeout_ms)
            .field("idle_timeout_ms", &self.idle_timeout_ms)
            .field("min_chars", &self.min_chars)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionRuleSource {
    #[default]
    Auto,
    Manual,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionApplyMode {
    /// LLM semantic reference only; NEVER runs deterministic `apply_correction_rules`.
    #[default]
    SoftHint,
    /// Deterministic `apply_correction_rules` + LLM reference.
    HardReplace,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionRuleStatus {
    #[default]
    Active,
    /// Staged ambiguous/dual-use auto rule awaiting 2nd independent confirmation; persisted with `enabled: false`.
    Candidate,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "RawCorrectionRule")]
pub struct CorrectionRule {
    pub id: String,
    pub wrong: String,
    pub correct: String,
    pub context_before: String,
    pub context_after: String,
    pub enabled: bool,
    pub source: CorrectionRuleSource,
    pub apply_mode: CorrectionApplyMode,
    pub status: CorrectionRuleStatus,
    pub confirmations: u32,
    pub updated_at: String,
}

impl CorrectionRule {
    pub fn is_effective(&self) -> bool {
        self.enabled && self.status == CorrectionRuleStatus::Active
    }

    pub fn is_hard_replace_effective(&self) -> bool {
        self.is_effective() && self.apply_mode == CorrectionApplyMode::HardReplace
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct RawCorrectionRule {
    id: String,
    wrong: String,
    correct: String,
    context_before: String,
    context_after: String,
    enabled: bool,
    source: CorrectionRuleSource,
    apply_mode: Option<CorrectionApplyMode>,
    status: Option<CorrectionRuleStatus>,
    confirmations: u32,
    updated_at: String,
}

impl Default for RawCorrectionRule {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            wrong: String::new(),
            correct: String::new(),
            context_before: String::new(),
            context_after: String::new(),
            enabled: true,
            source: CorrectionRuleSource::Manual,
            apply_mode: None,
            status: None,
            confirmations: 1,
            updated_at: Local::now().to_rfc3339(),
        }
    }
}

impl From<RawCorrectionRule> for CorrectionRule {
    fn from(raw: RawCorrectionRule) -> Self {
        let apply_mode = raw.apply_mode.unwrap_or(match raw.source {
            CorrectionRuleSource::Manual => CorrectionApplyMode::HardReplace,
            CorrectionRuleSource::Auto => CorrectionApplyMode::SoftHint,
        });
        let status = raw.status.unwrap_or(CorrectionRuleStatus::Active);
        let enabled = if status == CorrectionRuleStatus::Candidate {
            false
        } else {
            raw.enabled
        };
        Self {
            id: raw.id,
            wrong: raw.wrong,
            correct: raw.correct,
            context_before: raw.context_before,
            context_after: raw.context_after,
            enabled,
            source: raw.source,
            apply_mode,
            status,
            confirmations: raw.confirmations,
            updated_at: raw.updated_at,
        }
    }
}

impl Default for CorrectionRule {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            wrong: String::new(),
            correct: String::new(),
            context_before: String::new(),
            context_after: String::new(),
            enabled: true,
            source: CorrectionRuleSource::Manual,
            apply_mode: CorrectionApplyMode::HardReplace,
            status: CorrectionRuleStatus::Active,
            confirmations: 1,
            updated_at: Local::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuppressedCorrection {
    pub wrong: String,
    pub correct: String,
    /// `"undo"` | `"auto_disabled"` | `"user_deleted"`
    pub reason: String,
    pub suppressed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingVocabularyWord {
    pub word: String,
    /// Number of independent post-edit observations (auto-promotes to `vocabulary.txt` at >= 2).
    pub confirmations: u32,
    /// Short snippet showing where this candidate word was observed.
    #[serde(default)]
    pub sample_context: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuppressedVocabularyWord {
    pub word: String,
    /// `"undo"` | `"user_rejected"` | `"user_deleted"`
    pub reason: String,
    pub suppressed_at: String,
}

fn default_learning_reasoning_effort() -> Option<String> {
    Some("low".to_string())
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CorrectionConfig {
    /// Apply enabled correction rules during post-processing (even if deslop is off)
    /// and pass top rules as structured reference during deslop without mutating `prompt.txt`.
    pub apply_enabled: bool,
    /// Watch post-paste edits via Windows UIA and run an independent async LLM extraction call.
    pub auto_learn_enabled: bool,
    /// Post-paste observation window in milliseconds (default 20_000).
    pub watch_window_ms: u64,
    /// Settle silence delay after last user edit before extracting diff (default 2_000).
    pub learn_settle_ms: u64,
    /// When `false`, inherits `llm` endpoint/key/model (with `reasoning_effort` below and `temperature = 0.1`).
    /// When `true`, uses the dedicated fields below.
    pub use_independent_model: bool,
    pub base_url: String,
    pub api_key: String,
    pub api_key_env: String,
    pub model: String,
    /// Reasoning effort for async Sub-pipeline B learning (`"none"` | `"low"` | `"medium"`, default `"low"`).
    #[serde(default = "default_learning_reasoning_effort")]
    pub reasoning_effort: Option<String>,
    /// Maximum enabled correction rules passed as structured reference (default 30).
    pub max_rules_in_prompt: usize,
}

impl Default for CorrectionConfig {
    fn default() -> Self {
        Self {
            apply_enabled: true,
            auto_learn_enabled: true,
            watch_window_ms: 20_000,
            learn_settle_ms: 2_000,
            use_independent_model: false,
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: String::new(),
            api_key_env: String::new(),
            model: "deepseek-chat".to_string(),
            reasoning_effort: default_learning_reasoning_effort(),
            max_rules_in_prompt: 30,
        }
    }
}

impl std::fmt::Debug for CorrectionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CorrectionConfig")
            .field("apply_enabled", &self.apply_enabled)
            .field("auto_learn_enabled", &self.auto_learn_enabled)
            .field("watch_window_ms", &self.watch_window_ms)
            .field("learn_settle_ms", &self.learn_settle_ms)
            .field("use_independent_model", &self.use_independent_model)
            .field("base_url", &self.base_url)
            .field("api_key", &redact_secret(&self.api_key))
            .field("api_key_env", &self.api_key_env)
            .field("model", &self.model)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("max_rules_in_prompt", &self.max_rules_in_prompt)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OverlayConfig {
    pub enabled: bool,
    pub position: OverlayPosition,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            position: OverlayPosition::BottomCenter,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct InjectionConfig {
    pub clipboard_restore_delay_ms: u64,
    pub restore_clipboard: bool,
}

impl Default for InjectionConfig {
    fn default() -> Self {
        Self {
            clipboard_restore_delay_ms: 150,
            restore_clipboard: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HistoryConfig {
    pub max_entries: usize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self { max_entries: 10_000 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PricingConfig {
    /// CNY per hour of audio transcribed, keyed by ASR model name.
    pub asr_per_hour_cny: BTreeMap<String, f64>,
    /// CNY per 1M input (cache miss) tokens, keyed by LLM model name.
    pub llm_input_per_1m_cny: BTreeMap<String, f64>,
    /// CNY per 1M cached input tokens, keyed by LLM model name.
    pub llm_cached_per_1m_cny: BTreeMap<String, f64>,
    /// CNY per 1M output tokens, keyed by LLM model name.
    pub llm_output_per_1m_cny: BTreeMap<String, f64>,
}

impl Default for PricingConfig {
    fn default() -> Self {
        let mut asr_per_hour_cny = BTreeMap::new();
        asr_per_hour_cny.insert("qwen3-asr-flash-realtime".to_string(), 0.36);
        asr_per_hour_cny.insert("fun-asr-realtime".to_string(), 0.36);
        asr_per_hour_cny.insert("qwen3-asr-flash".to_string(), 0.36);
        asr_per_hour_cny.insert("deepseek-asr".to_string(), 0.30);
        asr_per_hour_cny.insert("whisper-1".to_string(), 2.60);

        let mut llm_input_per_1m_cny = BTreeMap::new();
        llm_input_per_1m_cny.insert("deepseek-flash".to_string(), 0.5);
        llm_input_per_1m_cny.insert("deepseek-chat".to_string(), 2.0);
        llm_input_per_1m_cny.insert("deepseek-v4-flash".to_string(), 0.5);

        let mut llm_cached_per_1m_cny = BTreeMap::new();
        llm_cached_per_1m_cny.insert("deepseek-flash".to_string(), 0.1);
        llm_cached_per_1m_cny.insert("deepseek-chat".to_string(), 0.5);
        llm_cached_per_1m_cny.insert("deepseek-v4-flash".to_string(), 0.1);

        let mut llm_output_per_1m_cny = BTreeMap::new();
        llm_output_per_1m_cny.insert("deepseek-flash".to_string(), 2.0);
        llm_output_per_1m_cny.insert("deepseek-chat".to_string(), 8.0);
        llm_output_per_1m_cny.insert("deepseek-v4-flash".to_string(), 2.0);

        Self {
            asr_per_hour_cny,
            llm_input_per_1m_cny,
            llm_cached_per_1m_cny,
            llm_output_per_1m_cny,
        }
    }
}

impl PricingConfig {
    pub fn estimate_asr_cost_cny(&self, model: &str, duration_ms: u64) -> f64 {
        let rate = self.asr_per_hour_cny.get(model).copied().unwrap_or(0.0);
        rate * (duration_ms as f64 / 3_600_000.0)
    }

    pub fn estimate_llm_cost_cny(&self, model: &str, usage: &LlmUsage) -> f64 {
        let in_rate = self.llm_input_per_1m_cny.get(model).copied().unwrap_or(0.0);
        let cache_rate = self
            .llm_cached_per_1m_cny
            .get(model)
            .copied()
            .unwrap_or(in_rate * 0.25);
        let out_rate = self.llm_output_per_1m_cny.get(model).copied().unwrap_or(0.0);

        let uncached_input = usage.input.saturating_sub(usage.cached);
        let total_output = usage.output.saturating_add(usage.reasoning);

        (uncached_input as f64 * in_rate
            + usage.cached as f64 * cache_rate
            + total_output as f64 * out_rate)
            / 1_000_000.0
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppInputPreference {
    pub polish: Option<bool>,
    pub copy_only: bool,
    pub disable_learning: bool,
    pub prompt: String,
    pub vocabulary: Vec<String>,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub version: String,
    pub general: GeneralConfig,
    pub hotkey: HotkeyConfig,
    pub audio: AudioConfig,
    pub sounds: SoundsConfig,
    pub asr: AsrConfig,
    pub llm: LlmConfig,
    pub correction: CorrectionConfig,
    pub overlay: OverlayConfig,
    pub injection: InjectionConfig,
    pub history: HistoryConfig,
    pub pricing: PricingConfig,
    #[serde(default)]
    pub app_preferences: BTreeMap<String, AppInputPreference>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: APP_VERSION.to_string(),
            general: GeneralConfig::default(),
            hotkey: HotkeyConfig::default(),
            audio: AudioConfig::default(),
            sounds: SoundsConfig::default(),
            asr: AsrConfig::default(),
            llm: LlmConfig::default(),
            correction: CorrectionConfig::default(),
            overlay: OverlayConfig::default(),
            injection: InjectionConfig::default(),
            history: HistoryConfig::default(),
            pricing: PricingConfig::default(),
            app_preferences: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    pub fn active_asr_model(&self) -> &str {
        match self.asr.active_provider {
            AsrProviderKind::AliyunRealtime => &self.asr.aliyun.realtime_model,
            AsrProviderKind::AliyunBatch => &self.asr.aliyun.batch_model,
            AsrProviderKind::DeepseekAsr => &self.asr.deepseek.model,
            AsrProviderKind::OpenaiCompat => &self.asr.openai_compat.model,
            AsrProviderKind::TinyAsr => crate::asr::local::MODEL,
        }
    }

    pub fn resolve_aliyun_api_key(&self) -> String {
        let key = self.asr.aliyun.api_key.trim();
        if !key.is_empty() {
            return key.to_string();
        }
        std::env::var("DASHSCOPE_API_KEY").unwrap_or_default()
    }

    pub fn resolve_deepseek_asr_api_key(&self) -> String {
        let key = self.asr.deepseek.api_key.trim();
        if !key.is_empty() {
            return key.to_string();
        }
        // Reuse DeepSeek LLM key seamlessly when both target the same DeepSeek origin.
        let llm_key = self.llm.api_key.trim();
        if !llm_key.is_empty() && self.llm_shares_deepseek_origin() {
            return llm_key.to_string();
        }
        std::env::var("DEEPSEEK_API_KEY").unwrap_or_default()
    }

    fn llm_shares_deepseek_origin(&self) -> bool {
        if !self.llm.provider_preset.eq_ignore_ascii_case("deepseek") {
            return false;
        }
        let llm_base = self.llm.base_url.trim();
        let llm_url = if llm_base.is_empty() {
            "https://api.deepseek.com/v1"
        } else {
            llm_base
        };
        let asr_ep = self.asr.deepseek.endpoint.trim();
        let asr_url = if asr_ep.is_empty() {
            "https://api.deepseek.com/v1/tools/asr"
        } else {
            asr_ep
        };
        match (url::Url::parse(llm_url), url::Url::parse(asr_url)) {
            (Ok(a), Ok(b)) => a.host_str().zip(b.host_str()).is_some_and(|(ha, hb)| {
                ha.eq_ignore_ascii_case(hb)
            }),
            _ => false,
        }
    }

    pub fn resolve_openai_asr_api_key(&self) -> String {
        let key = self.asr.openai_compat.api_key.trim();
        if !key.is_empty() {
            return key.to_string();
        }
        std::env::var("OPENAI_API_KEY").unwrap_or_default()
    }

    pub fn has_ready_asr(&self) -> bool {
        let primary = self.asr.active_provider;
        self.is_asr_provider_ready(primary, true)
            || !self.resolve_fallback_providers(primary).is_empty()
    }

    /// Returns true if the given ASR provider has usable credentials (or targets a local URL).
    /// When `allow_env` is false, only credentials explicitly stored in `config.toml` (or local URLs)
    /// are considered ready, preventing accidental billing on unrelated system env vars.
    pub fn is_asr_provider_ready(&self, provider: AsrProviderKind, allow_env: bool) -> bool {
        match provider {
            AsrProviderKind::TinyAsr => true,
            AsrProviderKind::AliyunRealtime | AsrProviderKind::AliyunBatch => {
                if !self.asr.aliyun.api_key.trim().is_empty() {
                    return true;
                }
                allow_env
                    && std::env::var("DASHSCOPE_API_KEY")
                        .ok()
                        .is_some_and(|v| !v.trim().is_empty())
            }
            AsrProviderKind::DeepseekAsr => {
                if !self.asr.deepseek.api_key.trim().is_empty() {
                    return true;
                }
                if !self.llm.api_key.trim().is_empty() && self.llm_shares_deepseek_origin() {
                    return true;
                }
                allow_env
                    && std::env::var("DEEPSEEK_API_KEY")
                        .ok()
                        .is_some_and(|v| !v.trim().is_empty())
            }
            AsrProviderKind::OpenaiCompat => {
                if !self.asr.openai_compat.api_key.trim().is_empty() {
                    return true;
                }
                if is_local_asr_url(&self.asr.openai_compat.base_url) {
                    return true;
                }
                allow_env
                    && std::env::var("OPENAI_API_KEY")
                        .ok()
                        .is_some_and(|v| !v.trim().is_empty())
            }
        }
    }

    /// Resolves the ordered, deduplicated backup batch ASR providers to try if `primary` fails.
    ///
    /// 1. When `primary == AliyunRealtime` and `aliyun.fallback_to_batch` is true, `AliyunBatch`
    ///    is always placed first (same-vendor batch recovery).
    /// 2. When `asr.fallback_enabled` is true:
    ///    - If `asr.fallback_providers` is explicitly configured, follows that exact order
    ///      (normalizing realtime -> batch and filtering to ready providers).
    ///    - Otherwise auto-discovers ready backup providers in priority order
    ///      `[AliyunBatch, DeepseekAsr, OpenaiCompat]` (requiring explicit config key or local URL
    ///      for `OpenaiCompat` so unrelated shell `OPENAI_API_KEY` env vars are never billed).
    pub fn resolve_fallback_providers(&self, primary: AsrProviderKind) -> Vec<AsrProviderKind> {
        let mut chain: Vec<AsrProviderKind> = Vec::new();
        if primary == AsrProviderKind::TinyAsr {
            return chain; // Never upload a local recording on recognition failure.
        }
        let primary_batch = primary.as_batch_provider();

        if primary == AsrProviderKind::AliyunRealtime
            && self.asr.aliyun.fallback_to_batch
            && self.is_asr_provider_ready(AsrProviderKind::AliyunBatch, true)
        {
            chain.push(AsrProviderKind::AliyunBatch);
        }

        if !self.asr.fallback_enabled {
            return chain;
        }

        if !self.asr.fallback_providers.is_empty() {
            for &raw_p in &self.asr.fallback_providers {
                let p = raw_p.as_batch_provider();
                if p == primary || p == primary_batch || chain.contains(&p) {
                    continue;
                }
                if self.is_asr_provider_ready(p, true) {
                    chain.push(p);
                }
            }
            return chain;
        }

        // Auto mode: seamlessly roll over to configured backup providers (capped at 2 cross-vendor backups).
        let auto_order = [
            AsrProviderKind::AliyunBatch,
            AsrProviderKind::DeepseekAsr,
            AsrProviderKind::OpenaiCompat,
        ];
        let mut cross_vendor_added = 0usize;
        for cand in auto_order {
            if cand == primary || cand == primary_batch || chain.contains(&cand) {
                continue;
            }
            let allow_env = !matches!(cand, AsrProviderKind::OpenaiCompat);
            if self.is_asr_provider_ready(cand, allow_env) {
                chain.push(cand);
                if !primary.is_same_vendor(cand) {
                    cross_vendor_added += 1;
                    if cross_vendor_added >= 2 {
                        break;
                    }
                }
            }
        }

        chain
    }

    pub fn resolve_llm_api_key(&self) -> String {
        let key = self.llm.api_key.trim();
        if !key.is_empty() {
            return key.to_string();
        }
        match self.llm.provider_preset.as_str() {
            "aliyun" => {
                if !self.asr.aliyun.api_key.trim().is_empty() {
                    self.asr.aliyun.api_key.trim().to_string()
                } else {
                    std::env::var("DASHSCOPE_API_KEY").unwrap_or_default()
                }
            }
            "deepseek" => {
                if !self.asr.deepseek.api_key.trim().is_empty() {
                    self.asr.deepseek.api_key.trim().to_string()
                } else {
                    std::env::var("DEEPSEEK_API_KEY").unwrap_or_default()
                }
            }
            _ => std::env::var("OPENAI_API_KEY").unwrap_or_default(),
        }
    }

    pub fn resolve_correction_api_key(&self) -> String {
        if !self.correction.use_independent_model {
            return self.resolve_llm_api_key();
        }
        let key = self.correction.api_key.trim();
        if !key.is_empty() {
            return key.to_string();
        }
        let env_name = self.correction.api_key_env.trim();
        if !env_name.is_empty() {
            if let Ok(val) = std::env::var(env_name) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        self.resolve_llm_api_key()
    }

    /// Resolves `(provider_label, base_url, api_key, model)` for Sub-pipeline B post-edit learning.
    pub fn resolve_correction_llm_endpoint(&self) -> (String, String, String, String) {
        if self.correction.use_independent_model {
            let base = if self.correction.base_url.trim().is_empty() {
                self.llm.base_url.trim().to_string()
            } else {
                self.correction.base_url.trim().to_string()
            };
            let model = if self.correction.model.trim().is_empty() {
                self.llm.model.trim().to_string()
            } else {
                self.correction.model.trim().to_string()
            };
            (
                "correction_custom".to_string(),
                base,
                self.resolve_correction_api_key(),
                model,
            )
        } else {
            (
                self.llm.provider_preset.clone(),
                self.llm.base_url.clone(),
                self.resolve_llm_api_key(),
                self.llm.model.clone(),
            )
        }
    }
}

fn is_local_asr_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.contains("://localhost")
        || lower.contains("://127.0.0.1")
        || lower.contains("://[::1]")
}

// ---------------------------------------------------------------------------
// History (`history.jsonl`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum AsrUsage {
    Tokens { input_tokens: u64, output_tokens: u64 },
    Seconds { billed_seconds: u64 },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LlmUsage {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryDelivery {
    Pasted,
    Copied,
    Failed,
    Draft,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DraftSegment {
    pub id: String,
    pub raw_text: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DictationDraft {
    pub revision: u64,
    pub active: bool,
    pub busy: bool,
    pub armed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_attempt: Option<String>,
    pub segments: Vec<DraftSegment>,
    pub result: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DraftAction {
    Collect { enabled: bool },
    Edit { id: String, text: String },
    Move { id: String, offset: i32 },
    Remove { id: String },
    Compose,
    Join,
    Cancel,
    SaveResult { text: String },
    Arm { text: String },
    Clear,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<HistoryDelivery>,
    #[serde(default)]
    pub composed: bool,
    pub id: String,
    pub timestamp: String,
    pub target_app: String,
    pub audio_duration_ms: u64,
    pub asr_provider: AsrProviderKind,
    pub asr_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_usage: Option<AsrUsage>,
    pub asr_latency_ms: u64,
    pub raw_text: String,
    pub polished: bool,
    pub llm_provider: Option<String>,
    pub llm_model: Option<String>,
    pub llm_latency_ms: Option<u64>,
    pub llm_usage: Option<LlmUsage>,
    pub final_text: String,
    pub fallback_reason: Option<String>,
    /// Populated when ASR succeeded via automatic failover or recovery from a failed recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_fallback_note: Option<String>,
}

/// Temporarily persisted audio recording whose ASR failed across all retries & fallbacks.
/// Automatically deleted as soon as recovery succeeds, or pruned by count/size/TTL limits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FailedRecording {
    pub id: String,
    pub timestamp: String,
    pub target_app: String,
    pub audio_duration_ms: u64,
    pub audio_bytes: u64,
    pub force_raw: bool,
    pub failed_provider: AsrProviderKind,
    #[serde(default)]
    pub attempted_providers: Vec<AsrProviderKind>,
    pub error_message: String,
    #[serde(default)]
    pub retry_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RetryFailedResult {
    pub entry: HistoryEntry,
    pub pasted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HistoryQuery {
    pub search: Option<String>,
    pub target_app: Option<String>,
    pub polished: Option<bool>,
    pub asr_provider: Option<AsrProviderKind>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HistoryPage {
    pub items: Vec<HistoryEntry>,
    pub total: usize,
    pub apps: Vec<String>,
}

// ---------------------------------------------------------------------------
// Statistics (`stats.json`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DailyStat {
    pub date: String,
    pub chars: u64,
    pub recordings: u64,
    pub audio_duration_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppStat {
    pub app: String,
    pub chars: u64,
    pub recordings: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModelStat {
    pub provider: String,
    pub model: String,
    /// `"asr"` or `"llm"`
    pub kind: String,
    pub calls: u64,
    pub total_latency_ms: u64,
    pub recent_latencies_ms: Vec<u64>,
    pub audio_duration_ms: u64,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub asr_billed_seconds: Option<u64>,
    pub missing_asr_usage: u64,
    pub estimated_cost_cny: f64,
}

impl ModelStat {
    pub fn record_asr_cost(&mut self, entry: &HistoryEntry) -> f64 {
        match entry.asr_usage {
            Some(AsrUsage::Tokens { input_tokens, output_tokens }) => {
                self.input_tokens += input_tokens;
                self.output_tokens += output_tokens;
            }
            Some(AsrUsage::Seconds { billed_seconds }) => {
                *self.asr_billed_seconds.get_or_insert(0) += billed_seconds;
            }
            None => {}
        }
        let Some(cost) = crate::pricing::resolve_asr_cost_cny(
            &entry.asr_model, entry.audio_duration_ms, &entry.timestamp, entry.asr_usage.as_ref(),
        ) else {
            self.missing_asr_usage += 1;
            return 0.0;
        };
        self.estimated_cost_cny += cost;
        cost
    }

    pub fn avg_latency_ms(&self) -> u64 {
        self.total_latency_ms.checked_div(self.calls).unwrap_or(0)
    }

    pub fn p95_latency_ms(&self) -> u64 {
        if self.recent_latencies_ms.is_empty() {
            return self.avg_latency_ms();
        }
        let mut sorted = self.recent_latencies_ms.clone();
        sorted.sort_unstable();
        let idx = ((sorted.len() as f64) * 0.95).ceil() as usize;
        let idx = idx.saturating_sub(1).min(sorted.len() - 1);
        sorted[idx]
    }

    fn push_latency(&mut self, ms: u64) {
        self.calls = self.calls.saturating_add(1);
        self.total_latency_ms = self.total_latency_ms.saturating_add(ms);
        if self.recent_latencies_ms.len() >= MAX_RECENT_LATENCIES {
            self.recent_latencies_ms.remove(0);
        }
        self.recent_latencies_ms.push(ms);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct VocabHitEntry {
    pub hits: u64,
    pub last_used_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UserStats {
    pub total_chars: u64,
    pub total_recordings: u64,
    pub total_audio_duration_ms: u64,
    pub current_daily_streak: u32,
    pub longest_daily_streak: u32,
    pub current_weekly_streak: u32,
    pub longest_weekly_streak: u32,
    pub last_active_date: Option<String>,
    pub daily: BTreeMap<String, DailyStat>,
    pub by_app: BTreeMap<String, AppStat>,
    pub by_model: BTreeMap<String, ModelStat>,
    pub total_estimated_cost_cny: f64,
    /// Transparent accounting for independent Sub-pipeline B post-edit learning LLM calls.
    pub learning_calls: u64,
    pub learning_rules_learned: u64,
    pub learning_words_learned: u64,
    pub learning_input_tokens: u64,
    pub learning_cached_tokens: u64,
    pub learning_output_tokens: u64,
    pub learning_estimated_cost_cny: f64,
    /// Per-word usage hit counts for `vocabulary.txt` (key = lowercase trimmed term).
    pub vocabulary_hits: BTreeMap<String, VocabHitEntry>,
    /// Version of the built-in official pricing ledger last used to compute cost fields.
    pub pricing_ledger_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LearningUsageRecord {
    pub timestamp: String,
    pub provider: String,
    pub model: String,
    pub latency_ms: u64,
    pub usage: LlmUsage,
    pub rules_added: u64,
    pub words_added: u64,
}

impl UserStats {
    /// Incrementally updates stats from a completed dictation entry using the time-versioned pricing ledger.
    pub fn record_entry(&mut self, entry: &HistoryEntry, pasted: bool, _pricing: &PricingConfig) {
        let char_count = if pasted { entry.final_text.chars().count() as u64 } else { 0 };
        self.total_chars = self.total_chars.saturating_add(char_count);
        let recordings = u64::from(!entry.composed);
        self.total_recordings = self.total_recordings.saturating_add(recordings);
        self.total_audio_duration_ms = self
            .total_audio_duration_ms
            .saturating_add(entry.audio_duration_ms);

        let date = parse_entry_date(&entry.timestamp).unwrap_or_else(|| Local::now().date_naive());
        let date_str = date.format("%Y-%m-%d").to_string();

        // Update daily bucket
        let daily_entry = self.daily.entry(date_str.clone()).or_insert_with(|| DailyStat {
            date: date_str.clone(),
            chars: 0,
            recordings: 0,
            audio_duration_ms: 0,
        });
        daily_entry.chars = daily_entry.chars.saturating_add(char_count);
        daily_entry.recordings = daily_entry.recordings.saturating_add(recordings);
        daily_entry.audio_duration_ms = daily_entry
            .audio_duration_ms
            .saturating_add(entry.audio_duration_ms);

        // Update streaks
        self.update_streaks(date);

        // Update target app bucket
        if pasted {
            let app_key = if entry.target_app.trim().is_empty() {
                "unknown".to_string()
            } else {
                entry.target_app.to_lowercase()
            };
            let app_entry = self.by_app.entry(app_key.clone()).or_insert_with(|| AppStat {
                app: app_key,
                chars: 0,
                recordings: 0,
            });
            app_entry.chars = app_entry.chars.saturating_add(char_count);
            app_entry.recordings = app_entry.recordings.saturating_add(1);
        }

        if !entry.composed {
            // Update ASR model stat using time-versioned official pricing ledger
            let asr_provider_str = entry.asr_provider.as_str().to_string();
            let asr_key = format!("asr:{}:{}", asr_provider_str, entry.asr_model);
            let asr_stat = self.by_model.entry(asr_key).or_insert_with(|| ModelStat {
                provider: asr_provider_str,
                model: entry.asr_model.clone(),
                kind: "asr".to_string(),
                ..Default::default()
            });
            asr_stat.push_latency(entry.asr_latency_ms);
            asr_stat.audio_duration_ms = asr_stat
                .audio_duration_ms
                .saturating_add(entry.audio_duration_ms);
            self.total_estimated_cost_cny += asr_stat.record_asr_cost(entry);
        }

        // Update LLM model stat if LLM ran (with Beijing Time peak/off-peak pricing)
        if let (Some(llm_provider), Some(llm_model)) = (&entry.llm_provider, &entry.llm_model) {
            let llm_key = format!("llm:{}:{}", llm_provider, llm_model);
            let usage = entry.llm_usage.clone().unwrap_or_default();
            let llm_cost = crate::pricing::resolve_llm_cost_cny(llm_model, &usage, &entry.timestamp);
            let llm_stat = self.by_model.entry(llm_key).or_insert_with(|| ModelStat {
                provider: llm_provider.clone(),
                model: llm_model.clone(),
                kind: "llm".to_string(),
                ..Default::default()
            });
            llm_stat.push_latency(entry.llm_latency_ms.unwrap_or(0));
            llm_stat.input_tokens = llm_stat.input_tokens.saturating_add(usage.input);
            llm_stat.cached_tokens = llm_stat.cached_tokens.saturating_add(usage.cached);
            llm_stat.output_tokens = llm_stat.output_tokens.saturating_add(usage.output);
            llm_stat.reasoning_tokens = llm_stat.reasoning_tokens.saturating_add(usage.reasoning);
            llm_stat.estimated_cost_cny += llm_cost;
            self.total_estimated_cost_cny += llm_cost;
        }

        if self.pricing_ledger_version == 0 {
            self.pricing_ledger_version = crate::pricing::PRICING_LEDGER_VERSION;
        }
    }

    fn update_streaks(&mut self, date: NaiveDate) {
        let date_str = date.format("%Y-%m-%d").to_string();
        match self
            .last_active_date
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        {
            None => {
                self.current_daily_streak = self.current_daily_streak.max(1);
                self.longest_daily_streak = self.longest_daily_streak.max(self.current_daily_streak);
                self.current_weekly_streak = self.current_weekly_streak.max(1);
                self.longest_weekly_streak =
                    self.longest_weekly_streak.max(self.current_weekly_streak);
                self.last_active_date = Some(date_str);
            }
            Some(prev) => {
                if date == prev {
                    // Same day: ensure at least 1
                    if self.current_daily_streak == 0 {
                        self.current_daily_streak = 1;
                    }
                    if self.current_weekly_streak == 0 {
                        self.current_weekly_streak = 1;
                    }
                } else if date > prev {
                    let delta_days = (date - prev).num_days();
                    if delta_days == 1 {
                        self.current_daily_streak = self.current_daily_streak.saturating_add(1);
                    } else {
                        self.current_daily_streak = 1;
                    }
                    self.longest_daily_streak =
                        self.longest_daily_streak.max(self.current_daily_streak);

                    // Weekly streak via ISO week Monday difference
                    let prev_monday =
                        prev - chrono::Duration::days(prev.weekday().num_days_from_monday() as i64);
                    let cur_monday =
                        date - chrono::Duration::days(date.weekday().num_days_from_monday() as i64);
                    let week_diff = (cur_monday - prev_monday).num_days() / 7;
                    if week_diff == 1 {
                        self.current_weekly_streak = self.current_weekly_streak.saturating_add(1);
                    } else if week_diff > 1 {
                        self.current_weekly_streak = 1;
                    }
                    self.longest_weekly_streak =
                        self.longest_weekly_streak.max(self.current_weekly_streak);

                    self.last_active_date = Some(date_str);
                }
            }
        }
    }

    /// Returns `(chars, recordings)` for today's local date.
    pub fn today_summary(&self) -> (u64, u64) {
        let today = Local::now().format("%Y-%m-%d").to_string();
        self.daily
            .get(&today)
            .map(|d| (d.chars, d.recordings))
            .unwrap_or((0, 0))
    }

    /// Transparently records tokens, latency, and estimated cost for an independent
    /// Sub-pipeline B post-edit learning LLM call using the current timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn record_learning_call(
        &mut self,
        provider: &str,
        model: &str,
        latency_ms: u64,
        usage: &LlmUsage,
        rules_added: u64,
        words_added: u64,
        _pricing: &PricingConfig,
    ) {
        let now = Local::now().to_rfc3339();
        self.record_learning_call_at(&now, provider, model, latency_ms, usage, rules_added, words_added);
    }

    /// Timestamp-exact variant of `record_learning_call` priced via the time-versioned official ledger.
    #[allow(clippy::too_many_arguments)]
    pub fn record_learning_call_at(
        &mut self,
        timestamp: &str,
        provider: &str,
        model: &str,
        latency_ms: u64,
        usage: &LlmUsage,
        rules_added: u64,
        words_added: u64,
    ) {
        let cost = crate::pricing::resolve_llm_cost_cny(model, usage, timestamp);
        self.learning_calls = self.learning_calls.saturating_add(1);
        self.learning_rules_learned = self.learning_rules_learned.saturating_add(rules_added);
        self.learning_words_learned = self.learning_words_learned.saturating_add(words_added);
        self.learning_input_tokens = self.learning_input_tokens.saturating_add(usage.input);
        self.learning_cached_tokens = self.learning_cached_tokens.saturating_add(usage.cached);
        self.learning_output_tokens = self
            .learning_output_tokens
            .saturating_add(usage.output.saturating_add(usage.reasoning));
        self.learning_estimated_cost_cny += cost;
        self.total_estimated_cost_cny += cost;

        let key = format!("learning:{provider}:{model}");
        let stat = self.by_model.entry(key).or_insert_with(|| ModelStat {
            provider: provider.to_string(),
            model: model.to_string(),
            kind: "learning".to_string(),
            ..Default::default()
        });
        stat.push_latency(latency_ms);
        stat.input_tokens = stat.input_tokens.saturating_add(usage.input);
        stat.cached_tokens = stat.cached_tokens.saturating_add(usage.cached);
        stat.output_tokens = stat.output_tokens.saturating_add(usage.output);
        stat.reasoning_tokens = stat.reasoning_tokens.saturating_add(usage.reasoning);
        stat.estimated_cost_cny += cost;

        if self.pricing_ledger_version == 0 {
            self.pricing_ledger_version = crate::pricing::PRICING_LEDGER_VERSION;
        }
    }

    /// Scans `text` for boundary-safe occurrences of `vocabulary` terms and increments
    /// `self.vocabulary_hits` (keyed by lowercase trimmed term). Returns matched `(key, count)` pairs.
    pub fn record_vocabulary_hits(
        &mut self,
        text: &str,
        vocabulary: &[String],
        timestamp: &str,
    ) -> Vec<(String, u64)> {
        let matched = count_vocabulary_hits(text, vocabulary);
        let ts = timestamp.trim();
        for (key, count) in &matched {
            let entry = self.vocabulary_hits.entry(key.clone()).or_default();
            entry.hits = entry.hits.saturating_add(*count);
            if !ts.is_empty() {
                entry.last_used_at = Some(ts.to_string());
            }
        }
        matched
    }
}

/// Counts non-overlapping, case-insensitive, boundary-safe occurrences of `vocabulary` terms in `text`.
///
/// - If a term starts or ends with an ASCII alphanumeric character (e.g. `b`, `pi`, `go`, `agy`, `Rust`),
///   requires the immediately adjacent character on that side NOT to be ASCII alphanumeric or `_`
///   (so `b` never matches `about`, `pi` never matches `api`, `go` never matches `good`, while
///   CJK+Latin adjacency such as `用Rust写Tauri` or `调用agy接口` matches cleanly).
/// - Non-ASCII terms (e.g. `微服务`, `图灵`, `路由`) match cleanly as non-overlapping substrings.
/// - Returns deduplicated `(lowercase_trimmed_term, hit_count)` pairs for terms with `hit_count > 0`.
pub fn count_vocabulary_hits(text: &str, vocabulary: &[String]) -> Vec<(String, u64)> {
    if text.is_empty() || vocabulary.is_empty() {
        return Vec::new();
    }

    let text_lower = text.to_lowercase();
    let mut seen = std::collections::BTreeSet::new();
    let mut results = Vec::new();

    for raw_term in vocabulary {
        let trimmed = raw_term.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let term_lower = trimmed.to_lowercase();
        if !seen.insert(term_lower.clone()) {
            continue;
        }

        let count = count_single_term_hits(&text_lower, &term_lower);
        if count > 0 {
            results.push((term_lower, count));
        }
    }

    results
}

fn count_single_term_hits(text_lower: &str, term_lower: &str) -> u64 {
    if term_lower.is_empty() || text_lower.len() < term_lower.len() {
        return 0;
    }

    let starts_ascii_alnum = term_lower
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    let ends_ascii_alnum = term_lower
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric());

    let mut count = 0u64;
    let mut search_from = 0usize;

    while search_from < text_lower.len() {
        let Some(rel) = text_lower[search_from..].find(term_lower) else {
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
            count = count.saturating_add(1);
            search_from = end;
        } else {
            let step = text_lower[start..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
            search_from = start + step;
        }
    }

    count
}

fn is_ascii_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Returns vocabulary terms ranked descending by usage hits, then `last_used_at` descending,
/// preserving original order on ties so high-frequency terms are prioritized first.
pub fn sort_vocabulary_by_hits(
    vocabulary: &[String],
    hits: &BTreeMap<String, VocabHitEntry>,
) -> Vec<String> {
    let mut indexed: Vec<(usize, &String, u64, &str)> = vocabulary
        .iter()
        .enumerate()
        .map(|(idx, term)| {
            let key = term.trim().to_lowercase();
            let (count, last_used) = hits
                .get(&key)
                .map(|e| (e.hits, e.last_used_at.as_deref().unwrap_or("")))
                .unwrap_or((0, ""));
            (idx, term, count, last_used)
        })
        .collect();

    indexed.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.3.cmp(a.3))
            .then_with(|| a.0.cmp(&b.0))
    });

    indexed
        .into_iter()
        .map(|(_, term, _, _)| term.clone())
        .collect()
}

fn parse_entry_date(ts: &str) -> Option<NaiveDate> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(ts) {
        return Some(dt.with_timezone(&Local).date_naive());
    }
    if ts.len() >= 10 {
        return NaiveDate::parse_from_str(&ts[..10], "%Y-%m-%d").ok();
    }
    None
}

// ---------------------------------------------------------------------------
// Daemon Runtime Status & Interactive Tool Responses
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DaemonPhase {
    #[default]
    Idle,
    Recording,
    Transcribing,
    Polishing,
    Injecting,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DaemonStatus {
    pub running: bool,
    pub version: String,
    pub phase: DaemonPhase,
    pub active_asr_provider: AsrProviderKind,
    pub active_asr_model: String,
    pub asr_ready: bool,
    pub polish_enabled: bool,
    pub sounds_enabled: bool,
    pub data_dir: String,
    pub is_portable: bool,
    pub today_chars: u64,
    pub today_recordings: u64,
    pub last_latency_ms: Option<u64>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub pending_failed_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaygroundResult {
    pub raw_text: String,
    pub polished_text: String,
    pub latency_ms: u64,
    pub usage: LlmUsage,
    pub fallback_reason: Option<String>,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConnectionTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingUpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: String,
    pub staged_at: String,
    pub staged_exe_path: String,
    #[serde(default)]
    pub is_installer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub name: String,
    pub notes: String,
    pub published_at: String,
    pub html_url: String,
    pub installer_name: String,
    pub installer_url: String,
    pub installer_size: u64,
    #[serde(default)]
    pub sha256_url: Option<String>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub local_pending: Option<PendingUpdateInfo>,
    pub remote_release: Option<RemoteReleaseInfo>,
    #[serde(default)]
    pub remote_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateDownloadProgress {
    pub version: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub stage: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppInfo {
    pub version: String,
    pub data_dir: String,
    pub is_portable: bool,
    pub config_path: String,
    pub prompt_path: String,
    pub vocabulary_path: String,
    #[serde(default)]
    pub pending_vocabulary_path: String,
    #[serde(default)]
    pub suppressed_vocabulary_path: String,
    pub corrections_path: String,
    #[serde(default)]
    pub suppressed_corrections_path: String,
    pub history_path: String,
    pub stats_path: String,
    pub logs_dir: String,
}

// ---------------------------------------------------------------------------
// Cross-module Pipeline Contracts (used by engines & win32-core)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LearnedCorrectionCandidate {
    pub wrong: String,
    pub correct: String,
    pub context_before: String,
    pub context_after: String,
    #[serde(default)]
    pub is_ambiguous: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EditLearningResult {
    pub rules: Vec<LearnedCorrectionCandidate>,
    pub new_words: Vec<String>,
    pub latency_ms: u64,
    pub usage: Option<LlmUsage>,
    pub provider: String,
    pub model: String,
}

/// Tracks concrete artifacts persisted by a single post-edit learning batch so it can be cleanly undone.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LearningBatch {
    pub batch_id: String,
    pub added_words: Vec<String>,
    #[serde(default)]
    pub staged_words: Vec<String>,
    #[serde(default)]
    pub display_candidate_words: Vec<String>,
    pub added_rule_ids: Vec<String>,
    #[serde(default)]
    pub added_rule_pairs: Vec<(String, String)>,
    pub incremented_rule_ids: Vec<String>,
    pub display_rules: Vec<String>,
    #[serde(default)]
    pub display_candidate_rules: Vec<String>,
    pub disabled_rule_ids: Vec<String>,
    pub display_disabled_rules: Vec<String>,
}

impl LearningBatch {
    pub fn is_empty(&self) -> bool {
        self.added_words.is_empty()
            && self.staged_words.is_empty()
            && self.display_candidate_words.is_empty()
            && self.added_rule_ids.is_empty()
            && self.incremented_rule_ids.is_empty()
            && self.disabled_rule_ids.is_empty()
            && self.display_candidate_rules.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AsrResult {
    pub raw_text: String,
    pub latency_ms: u64,
    pub provider: AsrProviderKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AsrUsage>,
    /// Original primary provider when this result was recovered via automatic failover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_from: Option<AsrProviderKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LlmResult {
    pub final_text: String,
    pub polished: bool,
    pub latency_ms: u64,
    pub usage: Option<LlmUsage>,
    pub fallback_reason: Option<String>,
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InjectOutcome {
    Pasted,
    CopiedElevatedFallback,
    SkippedEmpty,
    Failed,
    Draft,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_constant_matches_cargo_pkg() {
        assert_eq!(APP_VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(APP_VERSION, "0.2.7");
    }

    #[test]
    fn asr_fallback_provider_resolution_handles_auto_explicit_and_disabled() {
        let mut cfg = AppConfig::default();
        cfg.asr.active_provider = AsrProviderKind::AliyunRealtime;
        cfg.asr.aliyun.api_key = "sk-aliyun-test".to_string();
        cfg.asr.deepseek.api_key = "sk-deepseek-test".to_string();
        cfg.asr.openai_compat.api_key = String::new();
        cfg.asr.openai_compat.base_url = "https://api.openai.com/v1".to_string();

        // Auto mode: AliyunRealtime -> AliyunBatch -> DeepseekAsr (skips unconfigured OpenAI)
        assert_eq!(
            cfg.resolve_fallback_providers(AsrProviderKind::AliyunRealtime),
            vec![AsrProviderKind::AliyunBatch, AsrProviderKind::DeepseekAsr]
        );

        // From DeepSeek -> AliyunBatch
        assert_eq!(
            cfg.resolve_fallback_providers(AsrProviderKind::DeepseekAsr),
            vec![AsrProviderKind::AliyunBatch]
        );

        // Reuse DeepSeek LLM key when targeting api.deepseek.com
        cfg.asr.deepseek.api_key.clear();
        cfg.llm.provider_preset = "deepseek".to_string();
        cfg.llm.base_url = "https://api.deepseek.com/v1".to_string();
        cfg.llm.api_key = "sk-llm-deepseek".to_string();
        assert_eq!(cfg.resolve_deepseek_asr_api_key(), "sk-llm-deepseek");
        assert_eq!(
            cfg.resolve_fallback_providers(AsrProviderKind::AliyunRealtime),
            vec![AsrProviderKind::AliyunBatch, AsrProviderKind::DeepseekAsr]
        );

        // Explicit custom fallback order
        cfg.asr.openai_compat.base_url = "http://127.0.0.1:8000/v1".to_string();
        cfg.asr.fallback_providers = vec![
            AsrProviderKind::OpenaiCompat,
            AsrProviderKind::DeepseekAsr,
        ];
        assert_eq!(
            cfg.resolve_fallback_providers(AsrProviderKind::AliyunRealtime),
            vec![
                AsrProviderKind::AliyunBatch,
                AsrProviderKind::OpenaiCompat,
                AsrProviderKind::DeepseekAsr
            ]
        );

        // Disabled cross-provider fallback still honors aliyun.fallback_to_batch only
        cfg.asr.fallback_enabled = false;
        assert_eq!(
            cfg.resolve_fallback_providers(AsrProviderKind::AliyunRealtime),
            vec![AsrProviderKind::AliyunBatch]
        );
        assert!(cfg
            .resolve_fallback_providers(AsrProviderKind::DeepseekAsr)
            .is_empty());
    }

    #[test]
    fn audio_config_soft_voice_boost_defaults_true_for_legacy_toml() {
        let cfg: AudioConfig = toml::from_str("min_duration_ms = 250\n").unwrap();
        assert!(cfg.soft_voice_boost);
        assert_eq!(cfg.retain_mic_idle_secs, 60);
        assert_eq!(cfg.pre_roll_ms, 150);
        assert_eq!(cfg.wait_first_frame_ms, 500);
        assert_eq!(cfg.leading_silence_ms, 120);

        let cfg_off: AudioConfig =
            toml::from_str("soft_voice_boost = false\nretain_mic_idle_secs = 0\n").unwrap();
        assert!(!cfg_off.soft_voice_boost);
        assert_eq!(cfg_off.retain_mic_idle_secs, 0);

        let sounds: SoundsConfig = toml::from_str("enabled = true\n").unwrap();
        assert!(sounds.play_start_cue);
        let sounds_off: SoundsConfig = toml::from_str("play_start_cue = false\n").unwrap();
        assert!(!sounds_off.play_start_cue);
    }

    #[test]
    fn correction_rule_legacy_json_defaults_mode_by_source_and_enforces_candidate_disabled() {
        let legacy_manual = r#"{"id":"m1","wrong":"塔里","correct":"Tauri","source":"manual","enabled":true}"#;
        let r_manual: CorrectionRule = serde_json::from_str(legacy_manual).unwrap();
        assert_eq!(r_manual.apply_mode, CorrectionApplyMode::HardReplace);
        assert_eq!(r_manual.status, CorrectionRuleStatus::Active);
        assert!(r_manual.is_effective());
        assert!(r_manual.is_hard_replace_effective());

        let legacy_auto = r#"{"id":"a1","wrong":"部属","correct":"部署","source":"auto","enabled":true}"#;
        let r_auto: CorrectionRule = serde_json::from_str(legacy_auto).unwrap();
        assert_eq!(r_auto.apply_mode, CorrectionApplyMode::SoftHint);
        assert_eq!(r_auto.status, CorrectionRuleStatus::Active);
        assert!(r_auto.is_effective());
        assert!(!r_auto.is_hard_replace_effective());

        let candidate_json = r#"{"id":"c1","wrong":"部属","correct":"部署","source":"auto","status":"candidate","enabled":true}"#;
        let r_cand: CorrectionRule = serde_json::from_str(candidate_json).unwrap();
        assert_eq!(r_cand.status, CorrectionRuleStatus::Candidate);
        assert!(!r_cand.enabled);
        assert!(!r_cand.is_effective());
        assert!(!r_cand.is_hard_replace_effective());
    }

    #[test]
    fn count_vocabulary_hits_enforces_ascii_boundaries_and_cjk_adjacency() {
        let vocab = vec![
            "b".to_string(),
            "pi".to_string(),
            "go".to_string(),
            "agy".to_string(),
            "Rust".to_string(),
            "Tauri".to_string(),
            "docker compose".to_string(),
            "微服务".to_string(),
            "路由".to_string(),
        ];

        // Non-matches for single/short ASCII tokens embedded inside English words or identifiers
        let non_match = count_vocabulary_hits(
            "about api good piggy pi_agent rusty tauri_app",
            &vocab,
        );
        assert!(
            non_match.is_empty(),
            "expected zero false hits, got: {non_match:?}"
        );

        // Positive matches: CJK+Latin adjacency, standalone short ASCII, multi-word, repeated CJK
        let text = "先看api里的pi，再用Rust写Tauri应用，调用agy接口，顺便试试 docker compose 和 go！微服务的路由和路由器，选b就行。";
        let hits: BTreeMap<String, u64> = count_vocabulary_hits(text, &vocab).into_iter().collect();
        assert_eq!(hits.get("pi"), Some(&1));
        assert_eq!(hits.get("rust"), Some(&1));
        assert_eq!(hits.get("tauri"), Some(&1));
        assert_eq!(hits.get("agy"), Some(&1));
        assert_eq!(hits.get("docker compose"), Some(&1));
        assert_eq!(hits.get("go"), Some(&1));
        assert_eq!(hits.get("微服务"), Some(&1));
        assert_eq!(hits.get("路由"), Some(&2));
        assert_eq!(hits.get("b"), Some(&1));
    }

    #[test]
    fn sort_vocabulary_by_hits_and_backward_compat_deserialization() {
        // Backward compatibility: older stats.json without `vocabulary_hits` deserializes cleanly
        let legacy_json = r#"{"total_chars":100,"total_recordings":2}"#;
        let mut stats: UserStats = serde_json::from_str(legacy_json).unwrap();
        assert!(stats.vocabulary_hits.is_empty());

        let vocab = vec![
            "Alpha".to_string(),
            "Rust".to_string(),
            "Tauri".to_string(),
            "Agent".to_string(),
            "Zeta".to_string(),
        ];

        stats.record_vocabulary_hits("Agent 和 Agent 以及 Rust", &vocab, "2026-12-15T10:00:00+08:00");
        stats.record_vocabulary_hits("用 Tauri 写界面", &vocab, "2026-12-15T11:00:00+08:00");

        let ranked = sort_vocabulary_by_hits(&vocab, &stats.vocabulary_hits);
        // Agent (2 hits) > Tauri (1 hit, newer 11:00) > Rust (1 hit, older 10:00) > Alpha (0, idx 0) > Zeta (0, idx 4)
        assert_eq!(ranked, vec!["Agent", "Tauri", "Rust", "Alpha", "Zeta"]);
    }

    #[test]
    fn v011_llm_and_correction_defaults_and_learning_stats() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.llm.timeout_ms, 0);
        assert_eq!(cfg.llm.idle_timeout_ms, 30_000);
        assert!(cfg.correction.apply_enabled);
        assert!(cfg.correction.auto_learn_enabled);
        assert_eq!(cfg.correction.watch_window_ms, 20_000);
        assert_eq!(cfg.correction.learn_settle_ms, 2_000);
        assert!(!cfg.correction.use_independent_model);
        assert_eq!(cfg.correction.max_rules_in_prompt, 30);

        let pricing = PricingConfig::default();
        let mut stats = UserStats::default();
        stats.record_learning_call(
            "deepseek",
            "deepseek-chat",
            310,
            &LlmUsage {
                input: 500,
                cached: 200,
                output: 40,
                reasoning: 0,
            },
            1,
            2,
            &pricing,
        );
        assert_eq!(stats.learning_calls, 1);
        assert_eq!(stats.learning_rules_learned, 1);
        assert_eq!(stats.learning_words_learned, 2);
        assert_eq!(stats.learning_input_tokens, 500);
        assert!(stats.learning_estimated_cost_cny > 0.0);
        assert!(stats.by_model.contains_key("learning:deepseek:deepseek-chat"));
        assert_eq!(stats.by_model["learning:deepseek:deepseek-chat"].kind, "learning");
    }

    #[test]
    fn secret_redaction_and_sanitization() {
        assert_eq!(redact_secret(""), "");
        assert_eq!(redact_secret("short"), "***");
        assert_eq!(redact_secret("sk-1234567890abcdef"), "sk-***ef");

        let raw = "HTTP 401 Authorization: Bearer sk-abc1234567890xyz failed with api_key=my_secret_99";
        let clean = sanitize_error_message(raw);
        assert!(!clean.contains("sk-abc1234567890xyz"));
        assert!(!clean.contains("my_secret_99"));
        assert!(clean.contains("Bearer [REDACTED]"));
        assert!(clean.contains("api_key=[REDACTED]"));

        // Chinese UTF-8 multibyte boundary safety
        let zh = "鉴权失败：Bearer sk-9876543210abcdef，请检查 api_key=secret12345 密钥";
        let zh_clean = sanitize_error_message(zh);
        assert!(zh_clean.contains("鉴权失败：Bearer [REDACTED]"));
        assert!(zh_clean.contains("api_key=[REDACTED]"));
        assert!(!zh_clean.contains("sk-9876543210"));
        assert!(!zh_clean.contains("secret12345"));
    }

    #[test]
    fn stats_incremental_recording_and_streaks() {
        let pricing = PricingConfig::default();
        let mut stats = UserStats::default();

        let e1 = HistoryEntry {
            delivery: None,
            composed: false,
            id: "1".into(),
            timestamp: "2026-12-10T10:00:00+08:00".into(),
            target_app: "WindowsTerminal.exe".into(),
            audio_duration_ms: 4_000,
            asr_provider: AsrProviderKind::AliyunRealtime,
            asr_model: "qwen3-asr-flash-realtime".into(),
            asr_usage: None,
            asr_latency_ms: 380,
            raw_text: "呃这个代码怎么跑不动了".into(),
            polished: true,
            llm_provider: Some("deepseek".into()),
            llm_model: Some("deepseek-chat".into()),
            llm_latency_ms: Some(520),
            llm_usage: Some(LlmUsage {
                input: 400,
                cached: 300,
                output: 30,
                reasoning: 0,
            }),
            final_text: "这个代码怎么跑不动了！".into(),
            fallback_reason: None,
            asr_fallback_note: None,
        };
        stats.record_entry(&e1, true, &pricing);
        assert_eq!(stats.total_recordings, 1);
        assert_eq!(stats.total_chars, 11);
        assert_eq!(stats.current_daily_streak, 1);
        assert_eq!(stats.current_weekly_streak, 1);
        assert!(stats.by_app.contains_key("windowsterminal.exe"));
        assert!(stats.total_estimated_cost_cny > 0.0);

        let mut e2 = e1.clone();
        e2.id = "2".into();
        e2.timestamp = "2026-12-11T10:00:00+08:00".into();
        e2.asr_latency_ms = 500;
        stats.record_entry(&e2, true, &pricing);
        assert_eq!(stats.current_daily_streak, 2);
        assert_eq!(stats.longest_daily_streak, 2);
        assert_eq!(stats.current_weekly_streak, 1);

        // Next Monday (Dec 14, 2026) breaks daily streak (>1 day gap) but increments weekly streak!
        let mut e3 = e1.clone();
        e3.id = "3".into();
        e3.timestamp = "2026-12-14T10:00:00+08:00".into();
        stats.record_entry(&e3, true, &pricing);
        assert_eq!(stats.current_daily_streak, 1);
        assert_eq!(stats.longest_daily_streak, 2);
        assert_eq!(stats.current_weekly_streak, 2);
        assert_eq!(stats.longest_weekly_streak, 2);
    }

    #[test]
    fn model_stat_p95_calculation() {
        let mut stat = ModelStat::default();
        for ms in 1..=100 {
            stat.push_latency(ms * 10);
        }
        assert_eq!(stat.avg_latency_ms(), 505);
        assert_eq!(stat.p95_latency_ms(), 950);
    }
}
