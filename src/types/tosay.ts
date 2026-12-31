// Shared TypeScript contract strictly mirroring `src-tauri/src/models.rs` and `src-tauri/src/ui_app.rs`.

export const APP_VERSION = "0.2.7";

export type TriggerMode = "single_or_long" | "hold" | "toggle";

export type AsrProviderKind =
  | "aliyun_realtime"
  | "aliyun_batch"
  | "deepseek_asr"
  | "openai_compat"
  | "tinyasr";

export type OverlayPosition = "bottom_center" | "near_cursor";

export type SoundCue = "start" | "stop" | "success" | "error";

export type DaemonPhase =
  | "idle"
  | "recording"
  | "transcribing"
  | "polishing"
  | "injecting"
  | "error";

// ---------------------------------------------------------------------------
// Configuration (`config.toml`)
// ---------------------------------------------------------------------------

export interface GeneralConfig {
  launch_at_startup: boolean;
  typing_speed_cpm: number;
  currency: string;
  usd_to_cny: number;
}

export interface HotkeyConfig {
  primary: string;
  raw_asr: string | null;
  cancel: string;
  trigger_mode: TriggerMode;
  hold_threshold_ms: number;
}

export interface AudioConfig {
  input_device: string | null;
  min_duration_ms: number;
  silence_rms_threshold: number;
  soft_voice_boost: boolean;
  retain_mic_idle_secs: number;
  pre_roll_ms: number;
  wait_first_frame_ms: number;
  leading_silence_ms: number;
}

export interface SoundsConfig {
  enabled: boolean;
  play_start_cue: boolean;
  volume: number;
  start_wav: string | null;
  stop_wav: string | null;
  success_wav: string | null;
  error_wav: string | null;
}

export interface AliyunAsrConfig {
  api_key: string;
  realtime_model: string;
  batch_model: string;
  ws_url: string;
  http_url: string;
  fallback_to_batch: boolean;
}

export interface DeepseekAsrConfig {
  api_key: string;
  endpoint: string;
  model: string;
}

export interface OpenaiCompatAsrConfig {
  api_key: string;
  base_url: string;
  model: string;
}

export interface AsrConfig {
  active_provider: AsrProviderKind;
  language: string;
  timeout_ms: number;
  fallback_enabled: boolean;
  fallback_providers: AsrProviderKind[];
  aliyun: AliyunAsrConfig;
  deepseek: DeepseekAsrConfig;
  openai_compat: OpenaiCompatAsrConfig;
}

export type CorrectionRuleSource = "auto" | "manual";

export type CorrectionApplyMode = "soft_hint" | "hard_replace";

export type CorrectionRuleStatus = "active" | "candidate";

export interface CorrectionRule {
  id: string;
  wrong: string;
  correct: string;
  context_before: string;
  context_after: string;
  enabled: boolean;
  source: CorrectionRuleSource;
  apply_mode: CorrectionApplyMode;
  status: CorrectionRuleStatus;
  confirmations: number;
  updated_at: string;
}

export interface SuppressedCorrection {
  wrong: string;
  correct: string;
  reason: "undo" | "auto_disabled" | "user_deleted" | string;
  suppressed_at: string;
}

export interface PendingVocabularyWord {
  word: string;
  confirmations: number;
  sample_context: string;
  updated_at: string;
}

export interface SuppressedVocabularyWord {
  word: string;
  reason: "undo" | "user_rejected" | "user_deleted" | string;
  suppressed_at: string;
}

export interface CorrectionConfig {
  apply_enabled: boolean;
  auto_learn_enabled: boolean;
  watch_window_ms: number;
  learn_settle_ms: number;
  use_independent_model: boolean;
  base_url: string;
  api_key: string;
  api_key_env: string;
  model: string;
  reasoning_effort: string | null;
  max_rules_in_prompt: number;
}

export interface LlmConfig {
  enabled: boolean;
  provider_preset: string;
  api_key: string;
  base_url: string;
  model: string;
  temperature: number;
  max_tokens: number;
  reasoning_effort: string | null;
  /** Total request timeout in ms (`0` = unlimited total duration for SSE streaming deslop). */
  timeout_ms: number;
  /** SSE stream idle stall timeout in ms (default `30000`). */
  idle_timeout_ms: number;
  first_text_timeout_ms?: number;
  min_chars: number;
}

export interface OverlayConfig {
  enabled: boolean;
  position: OverlayPosition;
}

export interface InjectionConfig {
  clipboard_restore_delay_ms: number;
  restore_clipboard: boolean;
}

export interface HistoryConfig {
  max_entries: number;
}

export interface PricingConfig {
  asr_per_hour_cny: Record<string, number>;
  llm_input_per_1m_cny: Record<string, number>;
  llm_cached_per_1m_cny: Record<string, number>;
  llm_output_per_1m_cny: Record<string, number>;
}

export interface AppInputPreference {
  polish: boolean | null;
  copy_only: boolean;
  disable_learning: boolean;
  prompt: string;
  vocabulary: string[];
  model: string;
}

export interface AppConfig {
  version: string;
  general: GeneralConfig;
  hotkey: HotkeyConfig;
  audio: AudioConfig;
  sounds: SoundsConfig;
  asr: AsrConfig;
  llm: LlmConfig;
  correction: CorrectionConfig;
  overlay: OverlayConfig;
  injection: InjectionConfig;
  history: HistoryConfig;
  pricing: PricingConfig;
  app_preferences?: Record<string, AppInputPreference>;
}

// ---------------------------------------------------------------------------
// History (`history.jsonl`)
// ---------------------------------------------------------------------------

export interface LlmUsage {
  input: number;
  cached: number;
  output: number;
  reasoning: number;
}

export interface DictationDraft {
  revision: number;
  active: boolean;
  busy: boolean;
  armed: boolean;
  segments: { id: string; raw_text: string; text: string }[];
  result: string;
  error?: string | null;
}

export type DraftAction =
  | { type: "collect"; enabled: boolean }
  | { type: "edit"; id: string; text: string }
  | { type: "move"; id: string; offset: number }
  | { type: "remove"; id: string }
  | { type: "compose" }
  | { type: "join" }
  | { type: "cancel" }
  | { type: "save_result"; text: string }
  | { type: "arm"; text: string }
  | { type: "clear" };

export interface HistoryEntry {
  composed?: boolean;
  delivery?: "pasted" | "copied" | "failed" | "draft" | null;
  id: string;
  timestamp: string;
  target_app: string;
  audio_duration_ms: number;
  asr_provider: AsrProviderKind;
  asr_model: string;
  asr_usage?: { input_tokens: number; output_tokens: number } | { billed_seconds: number } | null;
  asr_latency_ms: number;
  raw_text: string;
  polished: boolean;
  llm_provider: string | null;
  llm_model: string | null;
  llm_latency_ms: number | null;
  llm_usage: LlmUsage | null;
  final_text: string;
  fallback_reason: string | null;
  asr_fallback_note?: string | null;
}

export interface FailedRecording {
  id: string;
  timestamp: string;
  target_app: string;
  audio_duration_ms: number;
  audio_bytes: number;
  force_raw: boolean;
  failed_provider: AsrProviderKind;
  attempted_providers: AsrProviderKind[];
  error_message: string;
  retry_count: number;
}

export interface RetryFailedResult {
  entry: HistoryEntry;
  pasted: boolean;
}

export interface HistoryQuery {
  search?: string | null;
  target_app?: string | null;
  polished?: boolean | null;
  asr_provider?: AsrProviderKind | null;
  limit?: number | null;
  offset?: number | null;
}

export interface HistoryPage {
  items: HistoryEntry[];
  total: number;
  apps: string[];
}

// ---------------------------------------------------------------------------
// Statistics (`stats.json`)
// ---------------------------------------------------------------------------

export interface DailyStat {
  date: string;
  chars: number;
  recordings: number;
  audio_duration_ms: number;
}

export interface AppStat {
  app: string;
  chars: number;
  recordings: number;
}

export interface ModelStat {
  provider: string;
  model: string;
  kind: "asr" | "llm" | string;
  calls: number;
  total_latency_ms: number;
  recent_latencies_ms: number[];
  audio_duration_ms: number;
  input_tokens: number;
  cached_tokens: number;
  output_tokens: number;
  reasoning_tokens: number;
  asr_billed_seconds?: number | null;
  missing_asr_usage?: number;
  estimated_cost_cny: number;
}

export interface VocabHitEntry {
  hits: number;
  last_used_at: string | null;
}

export interface UserStats {
  total_chars: number;
  total_recordings: number;
  total_audio_duration_ms: number;
  current_daily_streak: number;
  longest_daily_streak: number;
  current_weekly_streak: number;
  longest_weekly_streak: number;
  last_active_date: string | null;
  daily: Record<string, DailyStat>;
  by_app: Record<string, AppStat>;
  by_model: Record<string, ModelStat>;
  total_estimated_cost_cny: number;
  learning_calls: number;
  learning_rules_learned: number;
  learning_words_learned: number;
  learning_input_tokens: number;
  learning_cached_tokens: number;
  learning_output_tokens: number;
  learning_estimated_cost_cny: number;
  vocabulary_hits: Record<string, VocabHitEntry>;
  pricing_ledger_version: number;
}

export type AsrPriceRule = {
  model: string;
  provider_label: string;
  effective_from: string;
  effective_until: string | null;
  promo_note: string | null;
  source_note: string;
} & (
  | { cny_per_hour: number; cny_per_second: number }
  | { input_per_1m_cny: number; output_per_1m_cny: number }
);

export interface LlmPriceRule {
  model: string;
  provider_label: string;
  effective_from: string;
  effective_until: string | null;
  input_per_1m_cny: number;
  cached_per_1m_cny: number;
  output_per_1m_cny: number;
  off_peak_ratio: number | null;
  off_peak_rule_note: string | null;
  source_note: string;
}

export interface PricingLedgerSnapshot {
  ledger_version: number;
  current_beijing_time: string;
  current_beijing_off_peak: boolean;
  current_period_label: string;
  asr_rules: AsrPriceRule[];
  llm_rules: LlmPriceRule[];
}

// ---------------------------------------------------------------------------
// Daemon Status, Info, Playground & Diagnostics
// ---------------------------------------------------------------------------

export interface DaemonStatus {
  running: boolean;
  version: string;
  phase: DaemonPhase;
  active_asr_provider: AsrProviderKind;
  active_asr_model: string;
  asr_ready: boolean;
  polish_enabled: boolean;
  sounds_enabled: boolean;
  data_dir: string;
  is_portable: boolean;
  today_chars: number;
  today_recordings: number;
  last_latency_ms: number | null;
  last_error: string | null;
  pending_failed_count?: number;
}

export interface PlaygroundResult {
  raw_text: string;
  polished_text: string;
  latency_ms: number;
  usage: LlmUsage;
  fallback_reason: string | null;
  model: string;
}

export interface ConnectionTestResult {
  ok: boolean;
  latency_ms: number;
  message: string;
}

export interface PendingUpdateInfo {
  version: string;
  current_version: string;
  notes: string;
  staged_at: string;
  staged_exe_path: string;
  is_installer: boolean;
}

export interface RemoteReleaseInfo {
  version: string;
  tag_name: string;
  name: string;
  notes: string;
  published_at: string;
  html_url: string;
  installer_name: string;
  installer_url: string;
  installer_size: number;
  sha256_url: string | null;
  expected_sha256: string | null;
}

export interface UpdateCheckResult {
  current_version: string;
  local_pending: PendingUpdateInfo | null;
  remote_release: RemoteReleaseInfo | null;
  remote_error: string | null;
}

export interface UpdateDownloadProgress {
  version: string;
  downloaded_bytes: number;
  total_bytes: number | null;
  percent: number | null;
  stage: "downloading" | "verifying" | "staging" | string;
}

export interface AppInfo {
  version: string;
  data_dir: string;
  is_portable: boolean;
  config_path: string;
  prompt_path: string;
  vocabulary_path: string;
  pending_vocabulary_path?: string;
  suppressed_vocabulary_path?: string;
  corrections_path: string;
  suppressed_corrections_path: string;
  history_path: string;
  stats_path: string;
  logs_dir: string;
}

export interface LearningBatch {
  batch_id: string;
  added_words: string[];
  added_rule_ids: string[];
  added_rule_pairs: [string, string][];
  incremented_rule_ids: string[];
  display_rules: string[];
  display_candidate_rules: string[];
  disabled_rule_ids: string[];
  display_disabled_rules: string[];
}

export interface LearningAppliedEvent {
  batch_id: string;
  summary: string;
  added_words: string[];
  candidate_words?: string[];
  learned_rules: string[];
  candidate_rules: string[];
  disabled_rules: string[];
  rules_added: number;
  words_added: number;
}

// ---------------------------------------------------------------------------
// Tauri v2 Command & Event Name Constants
// ---------------------------------------------------------------------------

export const TAURI_EVENTS = {
  STATUS_CHANGED: "tosay://status-changed",
  HISTORY_ADDED: "tosay://history-added",
  DRAFT_CHANGED: "tosay://draft-changed",
  STATS_UPDATED: "tosay://stats-updated",
  CORRECTIONS_UPDATED: "tosay://corrections-updated",
  SUPPRESSED_CORRECTIONS_UPDATED: "tosay://suppressed-corrections-updated",
  VOCABULARY_UPDATED: "tosay://vocabulary-updated",
  PENDING_VOCABULARY_UPDATED: "tosay://pending-vocabulary-updated",
  SUPPRESSED_VOCABULARY_UPDATED: "tosay://suppressed-vocabulary-updated",
  LEARNING_APPLIED: "tosay://learning-applied",
  CONFIG_RELOADED: "tosay://config-reloaded",
  FAILED_RECORDINGS_UPDATED: "tosay://failed-recordings-updated",
  UPDATE_AVAILABLE: "tosay://update-available",
  UPDATE_DOWNLOAD_PROGRESS: "tosay://update-download-progress",
} as const;

/**
 * Exact Tauri invoke command signatures exposed by `src-tauri/src/ui_app.rs`:
 *
 * - `get_daemon_status()` -> `DaemonStatus`
 * - `get_app_info()` -> `AppInfo`
 * - `get_config()` -> `AppConfig`
 * - `save_config({ config: AppConfig })` -> `AppConfig`
 * - `set_launch_at_startup({ enabled: boolean })` -> `boolean`
 * - `set_polish_enabled({ enabled: boolean })` -> `DaemonStatus`
 * - `set_asr_provider({ provider: AsrProviderKind })` -> `DaemonStatus`
 * - `get_prompt()` -> `string`
 * - `save_prompt({ content: string })` -> `void`
 * - `reset_default_prompt()` -> `string`
 * - `get_vocabulary()` -> `string[]`
 * - `save_vocabulary({ words: string[] })` -> `string[]`
 * - `get_corrections()` -> `CorrectionRule[]`
 * - `save_corrections({ rules: CorrectionRule[] })` -> `CorrectionRule[]`
 * - `add_correction({ wrong: string, correct: string, contextBefore?: string | null, contextAfter?: string | null, applyMode?: CorrectionApplyMode | null })` -> `CorrectionRule`
 * - `delete_correction({ id: string })` -> `boolean`
 * - `toggle_correction({ id: string, enabled: boolean })` -> `CorrectionRule | null`
 * - `set_correction_mode({ id: string, applyMode: CorrectionApplyMode })` -> `CorrectionRule | null`
 * - `promote_correction_candidate({ id: string })` -> `CorrectionRule | null`
 * - `get_suppressed_corrections()` -> `SuppressedCorrection[]`
 * - `remove_suppressed_correction({ wrong: string, correct: string })` -> `SuppressedCorrection[]`
 * - `clear_suppressed_corrections()` -> `void`
 * - `undo_learning({ batchId: string })` -> `boolean`
 * - `get_stats()` -> `UserStats`
 * - `get_history({ query: HistoryQuery })` -> `HistoryPage`
 * - `delete_history_entry({ id: string })` -> `boolean`
 * - `copy_text({ text: string })` -> `void`
 * - `test_polish({ rawText: string, promptOverride?: string | null })` -> `PlaygroundResult`
 * - `test_asr_connection({ provider: AsrProviderKind })` -> `ConnectionTestResult`
 * - `test_llm_connection()` -> `ConnectionTestResult`
 * - `list_input_devices()` -> `string[]`
 * - `preview_sound({ cue: SoundCue })` -> `void`
 * - `open_data_dir()` -> `void`
 * - `check_pending_update()` -> `PendingUpdateInfo | null`
 * - `apply_pending_update()` -> `void`
 * - `get_pricing_ledger()` -> `PricingLedgerSnapshot`
 * - `recalculate_costs()` -> `UserStats`
 */
export interface TauriCommands {
  get_daemon_status: () => Promise<DaemonStatus>;
  get_app_info: () => Promise<AppInfo>;
  get_config: () => Promise<AppConfig>;
  save_config: (args: { config: AppConfig }) => Promise<AppConfig>;
  set_launch_at_startup: (args: { enabled: boolean }) => Promise<boolean>;
  set_polish_enabled: (args: { enabled: boolean }) => Promise<DaemonStatus>;
  set_asr_provider: (args: { provider: AsrProviderKind }) => Promise<DaemonStatus>;
  get_prompt: () => Promise<string>;
  save_prompt: (args: { content: string }) => Promise<void>;
  reset_default_prompt: () => Promise<string>;
  get_vocabulary: () => Promise<string[]>;
  save_vocabulary: (args: { words: string[] }) => Promise<string[]>;
  delete_vocabulary_word: (args: { word: string }) => Promise<string[]>;
  get_pending_vocabulary: () => Promise<PendingVocabularyWord[]>;
  accept_pending_vocabulary_word: (args: { word: string }) => Promise<string[]>;
  reject_pending_vocabulary_word: (args: {
    word: string;
  }) => Promise<PendingVocabularyWord[]>;
  get_suppressed_vocabulary: () => Promise<SuppressedVocabularyWord[]>;
  remove_suppressed_vocabulary_word: (args: {
    word: string;
  }) => Promise<SuppressedVocabularyWord[]>;
  clear_suppressed_vocabulary: () => Promise<void>;
  get_corrections: () => Promise<CorrectionRule[]>;
  save_corrections: (args: { rules: CorrectionRule[] }) => Promise<CorrectionRule[]>;
  add_correction: (args: {
    wrong: string;
    correct: string;
    contextBefore?: string | null;
    contextAfter?: string | null;
    applyMode?: CorrectionApplyMode | null;
  }) => Promise<CorrectionRule>;
  delete_correction: (args: { id: string }) => Promise<boolean>;
  toggle_correction: (args: {
    id: string;
    enabled: boolean;
  }) => Promise<CorrectionRule | null>;
  set_correction_mode: (args: {
    id: string;
    applyMode: CorrectionApplyMode;
  }) => Promise<CorrectionRule | null>;
  promote_correction_candidate: (args: {
    id: string;
  }) => Promise<CorrectionRule | null>;
  get_suppressed_corrections: () => Promise<SuppressedCorrection[]>;
  remove_suppressed_correction: (args: {
    wrong: string;
    correct: string;
  }) => Promise<SuppressedCorrection[]>;
  clear_suppressed_corrections: () => Promise<void>;
  undo_learning: (args: { batchId: string }) => Promise<boolean>;
  get_stats: () => Promise<UserStats>;
  get_history: (args: { query: HistoryQuery }) => Promise<HistoryPage>;
  get_inbox: () => Promise<HistoryEntry[]>;
  resolve_inbox: (args: { ids: string[] }) => Promise<void>;
  get_draft: () => Promise<DictationDraft>;
  draft_action: (args: { action: DraftAction }) => Promise<DictationDraft>;
  delete_history_entry: (args: { id: string }) => Promise<boolean>;
  get_failed_recordings: () => Promise<FailedRecording[]>;
  get_failed_recording_audio: (args: { id: string }) => Promise<string>;
  retry_failed_recording: (args: {
    id: string;
    provider?: AsrProviderKind | null;
  }) => Promise<RetryFailedResult>;
  delete_failed_recording: (args: { id: string }) => Promise<boolean>;
  clear_failed_recordings: () => Promise<number>;
  copy_text: (args: { text: string }) => Promise<void>;
  test_polish: (args: {
    rawText: string;
    promptOverride?: string | null;
  }) => Promise<PlaygroundResult>;
  test_asr_connection: (args: {
    provider: AsrProviderKind;
  }) => Promise<ConnectionTestResult>;
  test_llm_connection: () => Promise<ConnectionTestResult>;
  list_input_devices: () => Promise<string[]>;
  preview_sound: (args: { cue: SoundCue }) => Promise<void>;
  open_data_dir: () => Promise<void>;
  open_external_url: (args: { url: string }) => Promise<void>;
  check_pending_update: () => Promise<PendingUpdateInfo | null>;
  check_remote_update: () => Promise<UpdateCheckResult>;
  download_remote_update: (args: {
    release: RemoteReleaseInfo;
  }) => Promise<PendingUpdateInfo>;
  apply_pending_update: () => Promise<void>;
  get_pricing_ledger: () => Promise<PricingLedgerSnapshot>;
  recalculate_costs: () => Promise<UserStats>;
}
