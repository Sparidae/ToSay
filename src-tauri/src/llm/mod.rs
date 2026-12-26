pub mod correction;
pub mod phonetic;

pub use correction::{
    apply_correction_rules, detect_reverted_correction_rules, detect_triggered_correction_rules,
    filter_reverted_learning_result, format_correction_rules_reference,
    is_plausible_edit_for_learning, is_pure_rule_reversion, learn_from_edit,
    looks_like_ime_composition_fragment, select_rules_for_prompt,
};
pub use phonetic::is_phonetically_plausible_correction;

use crate::asr::{extract_api_error_detail, http_client_for_url};
use crate::models::{
    sanitize_error_message, AppConfig, ConnectionTestResult, CorrectionRule, LlmConfig, LlmResult,
    LlmUsage, PlaygroundResult,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Placeholder replaced directly inside the user's plain-text `prompt.txt`.
pub const VOCABULARY_PLACEHOLDER: &str = "{{vocabulary}}";

/// Renders `prompt.txt` with 100% transparency: replaces `{{vocabulary}}` with cleaned
/// `vocabulary.txt` entries and injects ZERO hidden style rules or style profiles.
pub fn render_prompt_template(prompt_template: &str, vocabulary: &[String]) -> String {
    let cleaned: Vec<&str> = vocabulary
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect();

    let vocab_block = if cleaned.is_empty() {
        "（无）".to_string()
    } else {
        cleaned.join("、")
    };

    prompt_template.replace(VOCABULARY_PLACEHOLDER, &vocab_block)
}

/// Builds the full runtime system prompt from `prompt.txt` + `vocabulary.txt`, optionally
/// appending the user's enabled `corrections.json` reference block without ever modifying `prompt.txt`.
pub fn render_runtime_system_prompt(
    prompt_template: &str,
    raw_text: &str,
    vocabulary: &[String],
    correction_rules: &[CorrectionRule],
    apply_corrections: bool,
    max_rules: usize,
) -> String {
    let mut rendered = render_prompt_template(prompt_template, vocabulary);
    if apply_corrections {
        if let Some(ref_block) =
            format_correction_rules_reference(raw_text, correction_rules, max_rules)
        {
            if !rendered.trim().is_empty() {
                if !rendered.ends_with('\n') {
                    rendered.push('\n');
                }
                rendered.push('\n');
            }
            rendered.push_str(&ref_block);
        }
    }
    rendered
}

/// Normalizes an OpenAI-compatible base URL into its `/chat/completions` endpoint.
pub fn build_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://api.deepseek.com/v1/chat/completions".to_string();
    }
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

/// Constructs an OpenAI-compatible Chat Completions JSON request body (streaming or non-streaming).
pub fn build_chat_payload(
    system_prompt: &str,
    raw_text: &str,
    llm: &LlmConfig,
    stream: bool,
    include_stream_options: bool,
    include_reasoning_controls: bool,
) -> Value {
    let mut messages = Vec::new();
    if !system_prompt.trim().is_empty() {
        messages.push(json!({
            "role": "system",
            "content": system_prompt,
        }));
    }
    messages.push(json!({
        "role": "user",
        "content": raw_text,
    }));

    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), json!(llm.model.trim()));
    body.insert("messages".to_string(), Value::Array(messages));
    body.insert("temperature".to_string(), json!(llm.temperature.clamp(0.0, 2.0)));
    body.insert("stream".to_string(), json!(stream));

    if stream && include_stream_options {
        body.insert(
            "stream_options".to_string(),
            json!({ "include_usage": true }),
        );
    }

    if llm.max_tokens > 0 {
        body.insert("max_tokens".to_string(), json!(llm.max_tokens));
    }

    if include_reasoning_controls {
        if let Some(effort) = llm
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            body.insert("reasoning_effort".to_string(), json!(effort));
            // DashScope Qwen reasoning models also recognize `enable_thinking: false` when effort is "none".
            if effort.eq_ignore_ascii_case("none")
                && llm.base_url.to_ascii_lowercase().contains("dashscope")
            {
                body.insert("enable_thinking".to_string(), json!(false));
            }
        }
    }

    Value::Object(body)
}

/// Extracts polished text and detailed token usage (including cached & reasoning tokens)
/// from a non-streaming OpenAI-compatible Chat Completions JSON response.
pub fn parse_chat_response(body: &str) -> Result<(String, LlmUsage), String> {
    let val: Value =
        serde_json::from_str(body).map_err(|e| format!("LLM 响应 JSON 解析失败: {e}"))?;

    let content = val
        .pointer("/choices/0/message/content")
        .and_then(extract_content_string)
        .unwrap_or_default();

    let usage = parse_usage(&val);
    Ok((content.trim().to_string(), usage))
}

fn extract_content_string(node: &Value) -> Option<String> {
    if let Some(s) = node.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = node.as_array() {
        let joined: String = arr
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        return Some(joined);
    }
    None
}

/// Parses OpenAI / DeepSeek / DashScope `usage` fields cleanly.
pub fn parse_usage(val: &Value) -> LlmUsage {
    let Some(u) = val.get("usage") else {
        return LlmUsage::default();
    };
    if u.is_null() {
        return LlmUsage::default();
    }

    let input = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let cached_from_details = u
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_deepseek = u
        .get("prompt_cache_hit_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = cached_from_details.max(cached_deepseek);

    let output = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let reasoning = u
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    LlmUsage {
        input,
        cached,
        output,
        reasoning,
    }
}

/// Estimates streamed output tokens for a single SSE delta chunk.
///
/// Most providers (DeepSeek / OpenAI / DashScope) emit 1 token per SSE delta chunk; if a proxy
/// batches larger chunks (`> 4` UTF-8 chars or multiple whitespace-separated words), estimates
/// conservatively (~1 token per 1.5 non-ASCII/CJK chars or 4 ASCII chars, `>= 1`).
pub fn estimate_sse_delta_tokens(delta: &str) -> usize {
    if delta.is_empty() {
        return 0;
    }
    let mut total_chars = 0usize;
    let mut ascii_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in delta.chars() {
        total_chars += 1;
        if ch.is_ascii() {
            ascii_chars += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let word_count = delta.split_whitespace().count();
    if total_chars <= 4 && word_count <= 1 {
        return 1;
    }
    let est = (non_ascii_chars as f64 / 1.5) + (ascii_chars as f64 / 4.0);
    (est.round() as usize).max(1)
}

/// Incrementally parses raw UTF-8 byte chunks from an OpenAI-compatible SSE stream
/// (`text/event-stream`) without breaking split multi-byte UTF-8 sequences across TCP frames.
#[derive(Debug, Default)]
pub struct SseStreamParser {
    byte_buf: Vec<u8>,
    pub accumulated_text: String,
    pub streamed_tokens: usize,
    pub usage: LlmUsage,
    pub done: bool,
}

impl SseStreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw bytes from the HTTP response body stream.
    /// Returns `Ok(Some(streamed_tokens))` whenever live monotonic token progress increased.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Result<Option<usize>, String> {
        if self.done || bytes.is_empty() {
            return Ok(None);
        }
        self.byte_buf.extend_from_slice(bytes);

        let before = self.streamed_tokens;
        while let Some(nl_pos) = self.byte_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.byte_buf.drain(..=nl_pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            self.process_line(&line)?;
            if self.done {
                break;
            }
        }

        if self.streamed_tokens > before {
            Ok(Some(self.streamed_tokens))
        } else {
            Ok(None)
        }
    }

    /// Flushes any trailing buffered line on stream EOF.
    pub fn finish(&mut self) -> Result<Option<usize>, String> {
        if self.done || self.byte_buf.is_empty() {
            return Ok(None);
        }
        let before = self.streamed_tokens;
        let trailing = std::mem::take(&mut self.byte_buf);
        let line = String::from_utf8_lossy(&trailing);
        self.process_line(&line)?;
        if self.streamed_tokens > before {
            Ok(Some(self.streamed_tokens))
        } else {
            Ok(None)
        }
    }

    fn process_line(&mut self, raw_line: &str) -> Result<bool, String> {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(':') {
            // Blank SSE event separator or keep-alive comment.
            return Ok(false);
        }

        let Some(payload) = line.strip_prefix("data:") else {
            return Ok(false);
        };
        let payload = payload.trim();
        if payload.is_empty() {
            return Ok(false);
        }
        if payload == "[DONE]" {
            self.done = true;
            return Ok(false);
        }

        let val: Value = serde_json::from_str(payload)
            .map_err(|e| format!("SSE JSON 块解析失败: {e}"))?;

        if let Some(err_obj) = val.get("error").filter(|v| !v.is_null()) {
            let msg = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("LLM 流式返回错误");
            return Err(sanitize_error_message(msg));
        }

        let before = self.streamed_tokens;

        // Capture usage chunk when provided (e.g. running usage or final chunk under `stream_options.include_usage`).
        if let Some(u) = val.get("usage").filter(|v| !v.is_null()) {
            let parsed = parse_usage(&json!({ "usage": u }));
            if parsed.input > 0 || parsed.output > 0 || parsed.cached > 0 || parsed.reasoning > 0 {
                self.usage = parsed.clone();
            }
            if parsed.output > 0 {
                let server_tokens = parsed.output as usize;
                if server_tokens > self.streamed_tokens {
                    self.streamed_tokens = server_tokens;
                }
            }
        }

        // Count reasoning_content tokens toward live progress so reasoning models don't freeze the overlay,
        // without ever appending chain-of-thought into `accumulated_text`.
        if let Some(reasoning_delta) = val
            .pointer("/choices/0/delta/reasoning_content")
            .and_then(extract_content_string)
        {
            if !reasoning_delta.is_empty() {
                self.streamed_tokens = self
                    .streamed_tokens
                    .saturating_add(estimate_sse_delta_tokens(&reasoning_delta));
            }
        }

        // Extract visible text delta and increment live token counter.
        let delta_text = val
            .pointer("/choices/0/delta/content")
            .and_then(extract_content_string)
            .or_else(|| {
                val.pointer("/choices/0/message/content")
                    .and_then(extract_content_string)
            });

        if let Some(delta) = delta_text {
            if !delta.is_empty() {
                self.accumulated_text.push_str(&delta);
                self.streamed_tokens = self
                    .streamed_tokens
                    .saturating_add(estimate_sse_delta_tokens(&delta));
            }
        }

        Ok(self.streamed_tokens > before)
    }
}

// Compare in spoken order so moving a prohibition to another service is detectable.
fn instruction_parts(mut text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    while let Some(first) = text.chars().next() {
        let number = first.is_ascii_digit()
            || (first == '-' && text.as_bytes().get(1).is_some_and(u8::is_ascii_digit));
        if first.is_ascii_alphabetic() || number {
            let len = text[1..]
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.')
                .map_or(text.len(), |end| end + 1);
            let mut part = text[..len].trim_end_matches('.').to_ascii_lowercase();
            text = text[len..].trim_start();
            if number {
                if let Some(unit) = ["毫秒", "秒", "分钟", "小时", "%"]
                    .into_iter()
                    .find(|unit| text.starts_with(unit))
                {
                    part.push_str(unit);
                    text = &text[unit.len()..];
                }
            }
            // Only the item immediately before an explicit self-correction can be dropped.
            let pause = [' ', '，', ',', '…', '。', '呃'];
            let tail = text.trim_start_matches(pause);
            if let Some(rest) = ["不对", "说错了", "改口"]
                .into_iter()
                .find_map(|marker| tail.strip_prefix(marker))
            {
                let rest = rest
                    .trim_start_matches(pause)
                    .trim_start_matches(['是', '用', '改', '成', '为', ' ']);
                if (number && rest.starts_with(|c: char| c.is_ascii_digit()))
                    || (!number && rest.starts_with(|c: char| c.is_ascii_alphabetic()))
                {
                    continue;
                }
            }
            if parts.last() != Some(&part) {
                parts.push(part);
            }
        } else if let Some(negative) = ["不要", "不能", "不许", "不得", "禁止", "别"]
            .into_iter()
            .find(|word| text.starts_with(word))
        {
            parts.push(negative.to_string());
            text = &text[negative.len()..];
        } else {
            text = &text[first.len_utf8()..];
        }
    }
    parts
}

fn finish_polish(
    raw_text: &str,
    polished_text: String,
    prompt_template: &str,
    rules: &[CorrectionRule],
) -> (String, Option<String>) {
    if polished_text.trim().is_empty() {
        return (
            apply_correction_rules(raw_text, rules),
            Some("LLM 返回空文本，已回退 ASR 原文".to_string()),
        );
    }
    let final_text = if rules.is_empty() {
        polished_text
    } else {
        apply_correction_rules(&polished_text, rules)
    };
    if prompt_template
        .trim()
        .lines()
        .eq(crate::storage::DEFAULT_PROMPT.trim().lines())
    {
        let fallback = apply_correction_rules(raw_text, rules);
        // Accepted soft hints explain a changed term, but never force it into the fallback.
        let mut expected = fallback.clone();
        for rule in detect_triggered_correction_rules(&fallback, &final_text, rules) {
            expected = correction::apply_single_rule(&expected, &rule);
        }
        let expected = instruction_parts(&expected);
        let actual = instruction_parts(&final_text);
        let numeric = |part: &&String| part.starts_with(|c: char| c.is_ascii_digit() || c == '-');
        let mut values = expected.iter().filter(numeric).peekable();
        let mut words = actual.iter();
        if expected.iter().any(|part| !words.any(|word| word == part))
            || (values.peek().is_some() && values.ne(actual.iter().filter(numeric)))
        {
            return (
                fallback,
                Some("润色可能丢失否定、参数或术语，已回退 ASR 原文".to_string()),
            );
        }
    }
    (final_text, None)
}

/// Backward-compatible emotion-preserving deslop wrapper (delegates to SSE `polish_streaming`).
pub async fn polish(
    raw_text: &str,
    prompt_template: &str,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
) -> LlmResult {
    polish_streaming(raw_text, prompt_template, config, vocabulary, &[], cancel, |_| {}).await
}

/// Sub-pipeline A: SSE-streaming emotion-preserving deslop with zero hard total timeout (`timeout_ms == 0`),
/// idle-stall protection (`idle_timeout_ms`), live streamed token progress callback for the overlay
/// (`去 Slop 中 · 42 tok`), and optional `corrections.json` rule application.
///
/// Guarantees **never losing user text**: on stall, network failure, API error, or empty LLM output,
/// safely falls back to `raw_text` (with deterministic `apply_correction_rules` if enabled) and
/// populates `fallback_reason`.
pub async fn polish_streaming<F>(
    raw_text: &str,
    prompt_template: &str,
    config: &AppConfig,
    vocabulary: &[String],
    correction_rules: &[CorrectionRule],
    cancel: CancellationToken,
    mut on_progress: F,
) -> LlmResult
where
    F: FnMut(usize) + Send,
{
    let provider = config.llm.provider_preset.clone();
    let model = config.llm.model.clone();
    let apply_corr = config.correction.apply_enabled && !correction_rules.is_empty();

    let deterministic_fallback = |text: &str| -> String {
        if apply_corr {
            apply_correction_rules(text, correction_rules)
        } else {
            text.to_string()
        }
    };

    if !config.llm.enabled {
        return LlmResult {
            final_text: deterministic_fallback(raw_text),
            polished: false,
            latency_ms: 0,
            usage: None,
            fallback_reason: None,
            provider,
            model,
        };
    }

    let trimmed_raw = raw_text.trim();
    if trimmed_raw.is_empty() || trimmed_raw.chars().count() < config.llm.min_chars {
        return LlmResult {
            final_text: deterministic_fallback(raw_text),
            polished: false,
            latency_ms: 0,
            usage: None,
            fallback_reason: None,
            provider,
            model,
        };
    }

    if cancel.is_cancelled() {
        return LlmResult {
            final_text: deterministic_fallback(raw_text),
            polished: false,
            latency_ms: 0,
            usage: None,
            fallback_reason: Some("已取消".to_string()),
            provider,
            model,
        };
    }

    let start = Instant::now();
    match call_llm_chat_streaming(
        trimmed_raw,
        prompt_template,
        config,
        vocabulary,
        correction_rules,
        cancel,
        &mut on_progress,
    )
    .await
    {
        Ok((polished_text, usage)) => {
            let (final_text, fallback_reason) = finish_polish(
                raw_text,
                polished_text,
                prompt_template,
                if apply_corr { correction_rules } else { &[] },
            );
            if let Some(reason) = &fallback_reason {
                tracing::warn!(%reason, "LLM output rejected");
            }
            LlmResult {
                final_text,
                polished: fallback_reason.is_none(),
                latency_ms: start.elapsed().as_millis() as u64,
                usage: Some(usage),
                fallback_reason,
                provider,
                model,
            }
        }
        Err(reason) => {
            let safe_reason = sanitize_error_message(&reason);
            tracing::warn!(reason = %safe_reason, "LLM streaming deslop failed; falling back to raw ASR text");
            LlmResult {
                final_text: deterministic_fallback(raw_text),
                polished: false,
                latency_ms: start.elapsed().as_millis() as u64,
                usage: None,
                fallback_reason: Some(safe_reason),
                provider,
                model,
            }
        }
    }
}

/// Live prompt playground entry point (backward-compatible wrapper without explicit correction rules).
pub async fn test_polish(
    raw_text: &str,
    prompt_template: &str,
    config: &AppConfig,
    vocabulary: &[String],
) -> Result<PlaygroundResult, String> {
    test_polish_with_rules(raw_text, prompt_template, config, vocabulary, &[]).await
}

/// Live prompt playground entry point with `corrections.json` rules support.
/// Always runs the streaming LLM regardless of `config.llm.enabled` or `min_chars` so users can
/// iterate live on `prompt.txt`, `vocabulary.txt`, and `corrections.json`.
pub async fn test_polish_with_rules(
    raw_text: &str,
    prompt_template: &str,
    config: &AppConfig,
    vocabulary: &[String],
    correction_rules: &[CorrectionRule],
) -> Result<PlaygroundResult, String> {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Err("请输入一段测试文本后再运行试跑".to_string());
    }

    let api_key = config.resolve_llm_api_key();
    let endpoint = build_chat_completions_url(&config.llm.base_url);
    if api_key.trim().is_empty() && !is_local_url(&endpoint) {
        return Err("请先配置 LLM API Key（或设置对应的环境变量）".to_string());
    }

    let apply_corr = config.correction.apply_enabled && !correction_rules.is_empty();
    let start = Instant::now();
    let cancel = CancellationToken::new();
    let mut noop = |_chars: usize| {};

    match call_llm_chat_streaming(
        trimmed,
        prompt_template,
        config,
        vocabulary,
        correction_rules,
        cancel,
        &mut noop,
    )
    .await
    {
        Ok((polished_text, usage)) => {
            let (polished_text, fallback_reason) = finish_polish(
                raw_text,
                polished_text,
                prompt_template,
                if apply_corr { correction_rules } else { &[] },
            );
            Ok(PlaygroundResult {
                raw_text: raw_text.to_string(),
                polished_text,
                latency_ms: start.elapsed().as_millis() as u64,
                usage,
                fallback_reason,
                model: config.llm.model.clone(),
            })
        }
        Err(reason) => {
            let fallback = if apply_corr {
                apply_correction_rules(raw_text, correction_rules)
            } else {
                raw_text.to_string()
            };
            Ok(PlaygroundResult {
                raw_text: raw_text.to_string(),
                polished_text: fallback,
                latency_ms: start.elapsed().as_millis() as u64,
                usage: LlmUsage::default(),
                fallback_reason: Some(sanitize_error_message(&reason)),
                model: config.llm.model.clone(),
            })
        }
    }
}

/// Verifies LLM API connectivity and credentials (called by `ui_app.rs`).
pub async fn test_connection(config: &AppConfig) -> ConnectionTestResult {
    let start = Instant::now();
    let api_key = config.resolve_llm_api_key();
    let base = config.llm.base_url.trim().trim_end_matches('/');
    let base_clean = if base.is_empty() {
        "https://api.deepseek.com/v1"
    } else {
        base.trim_end_matches("/chat/completions")
    };

    if api_key.trim().is_empty() && !is_local_url(base_clean) {
        return ConnectionTestResult {
            ok: false,
            latency_ms: 0,
            message: "请先配置 LLM API Key（或设置对应的环境变量）".to_string(),
        };
    }

    let models_url = format!("{base_clean}/models");
    let client = http_client_for_url(&models_url);
    let mut req = client.get(&models_url).timeout(Duration::from_secs(8));
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(&api_key);
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if status.is_success() {
                ConnectionTestResult {
                    ok: true,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: format!("LLM 接口连接与鉴权通过（{}）", config.llm.model),
                }
            } else if status.as_u16() == 404 || status.as_u16() == 405 {
                // Fallback to minimal 4-token chat completion check if gateway doesn't expose GET /models.
                test_connection_via_minimal_chat(config, &api_key, start).await
            } else {
                ConnectionTestResult {
                    ok: false,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: classify_llm_http_error(status, &body),
                }
            }
        }
        Err(err) => ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: format_llm_reqwest_error(err, 8_000),
        },
    }
}

async fn test_connection_via_minimal_chat(
    config: &AppConfig,
    api_key: &str,
    start: Instant,
) -> ConnectionTestResult {
    let endpoint = build_chat_completions_url(&config.llm.base_url);
    let body = json!({
        "model": config.llm.model.trim(),
        "messages": [{ "role": "user", "content": "ping" }],
        "max_tokens": 4,
        "temperature": 0.0,
        "stream": false,
    });
    let client = http_client_for_url(&endpoint);
    let mut req = client
        .post(&endpoint)
        .timeout(Duration::from_secs(8))
        .json(&body);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key);
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                ConnectionTestResult {
                    ok: true,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: format!("LLM 模型调用验证通过（{}）", config.llm.model),
                }
            } else {
                ConnectionTestResult {
                    ok: false,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: classify_llm_http_error(status, &text),
                }
            }
        }
        Err(err) => ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: format_llm_reqwest_error(err, 8_000),
        },
    }
}

const FIRST_ATTEMPT_HEADER_CAP_MS: u64 = 15_000;

/// Computes `(optional_total_deadline, idle_timeout)` honoring `timeout_ms == 0` = unlimited total duration.
pub fn resolve_streaming_timeouts(
    timeout_ms: u64,
    idle_timeout_ms: u64,
) -> (Option<tokio::time::Instant>, Duration) {
    let total_deadline = if timeout_ms > 0 {
        Some(tokio::time::Instant::now() + Duration::from_millis(timeout_ms))
    } else {
        None
    };
    let idle_ms = if idle_timeout_ms == 0 {
        30_000
    } else {
        idle_timeout_ms.max(2_000)
    };
    (total_deadline, Duration::from_millis(idle_ms))
}

/// Caps the first SSE attempt's initial header wait to `min(step_wait, 15s)` when a stale-socket
/// retry is still available so a half-closed/blackholed pooled socket fails fast and retries on a
/// fresh connection instead of stalling the full `idle_timeout_ms`.
pub fn resolve_initial_header_wait(step_wait: Duration, allow_stale_retry: bool) -> Duration {
    if allow_stale_retry {
        step_wait.min(Duration::from_millis(FIRST_ATTEMPT_HEADER_CAP_MS))
    } else {
        step_wait
    }
}

fn is_retryable_pre_response_error(err: &reqwest::Error) -> bool {
    !err.is_builder() && (err.is_connect() || err.is_request() || err.is_body() || err.is_timeout())
}

async fn call_llm_chat_streaming<F>(
    raw_text: &str,
    prompt_template: &str,
    config: &AppConfig,
    vocabulary: &[String],
    correction_rules: &[CorrectionRule],
    cancel: CancellationToken,
    on_progress: &mut F,
) -> Result<(String, LlmUsage), String>
where
    F: FnMut(usize) + Send,
{
    let endpoint = build_chat_completions_url(&config.llm.base_url);
    let api_key = config.resolve_llm_api_key();
    if api_key.trim().is_empty() && !is_local_url(&endpoint) {
        return Err("未配置 LLM API Key，已回退 ASR 原文".to_string());
    }

    let system_prompt = render_runtime_system_prompt(
        prompt_template,
        raw_text,
        vocabulary,
        correction_rules,
        config.correction.apply_enabled,
        config.correction.max_rules_in_prompt,
    );

    let (total_deadline, idle_timeout) =
        resolve_streaming_timeouts(config.llm.timeout_ms, config.llm.idle_timeout_ms);

    let mut include_stream_options = true;
    let mut include_reasoning_controls = true;
    let mut retried_stale = false;

    // Up to 4 attempts to handle: at most 1 stale-socket pre-response retry + optional HTTP 400
    // degradation of `stream_options` and `reasoning_effort` / `enable_thinking`.
    for _attempt in 0..4 {
        let payload = build_chat_payload(
            &system_prompt,
            raw_text,
            &config.llm,
            true,
            include_stream_options,
            include_reasoning_controls,
        );

        match send_streaming_attempt(
            &endpoint,
            &api_key,
            &payload,
            total_deadline,
            idle_timeout,
            config.llm.timeout_ms,
            !retried_stale,
            &cancel,
            on_progress,
        )
        .await
        {
            Ok(result) => return Ok(result),
            Err(StreamAttemptError::StaleConnectionRetry(reason)) if !retried_stale => {
                tracing::warn!(
                    model = %config.llm.model,
                    reason = %sanitize_error_message(&reason),
                    "retrying once on stale connection"
                );
                retried_stale = true;
            }
            Err(StreamAttemptError::StaleConnectionRetry(reason)) => return Err(reason),
            Err(StreamAttemptError::UnsupportedStreamOptions) if include_stream_options => {
                tracing::info!(
                    model = %config.llm.model,
                    "Endpoint rejected `stream_options`; retrying SSE without `stream_options`"
                );
                include_stream_options = false;
            }
            Err(StreamAttemptError::UnsupportedReasoningParam) if include_reasoning_controls => {
                tracing::info!(
                    model = %config.llm.model,
                    "Endpoint rejected optional reasoning parameter; retrying SSE without reasoning controls"
                );
                include_reasoning_controls = false;
            }
            Err(StreamAttemptError::UnsupportedStreamOptions)
            | Err(StreamAttemptError::UnsupportedReasoningParam) => {
                return Err("LLM 流式参数不兼容，已回退 ASR 原文".to_string());
            }
            Err(StreamAttemptError::Failed(msg)) => return Err(msg),
        }
    }

    Err("LLM 流式请求重试失败，已回退 ASR 原文".to_string())
}

enum StreamAttemptError {
    StaleConnectionRetry(String),
    UnsupportedStreamOptions,
    UnsupportedReasoningParam,
    Failed(String),
}

fn next_step_wait(
    total_deadline: Option<tokio::time::Instant>,
    idle_timeout: Duration,
) -> Option<(Duration, bool)> {
    if let Some(deadline) = total_deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return None;
        }
        if rem <= idle_timeout {
            return Some((rem, true));
        }
    }
    Some((idle_timeout, false))
}

#[allow(clippy::too_many_arguments)]
async fn send_streaming_attempt<F>(
    endpoint: &str,
    api_key: &str,
    payload: &Value,
    total_deadline: Option<tokio::time::Instant>,
    idle_timeout: Duration,
    configured_timeout_ms: u64,
    allow_stale_retry: bool,
    cancel: &CancellationToken,
    on_progress: &mut F,
) -> Result<(String, LlmUsage), StreamAttemptError>
where
    F: FnMut(usize) + Send,
{
    let Some((raw_header_wait, header_is_total_cap)) = next_step_wait(total_deadline, idle_timeout)
    else {
        return Err(StreamAttemptError::Failed(format!(
            "LLM 超时（>{configured_timeout_ms}ms），已回退 ASR 原文"
        )));
    };
    let header_wait = resolve_initial_header_wait(raw_header_wait, allow_stale_retry);
    let capped_by_first_attempt = allow_stale_retry && header_wait < raw_header_wait;

    // NOTE: Do NOT call `.timeout(...)` on `reqwest::RequestBuilder` here, because reqwest's
    // request timeout caps the entire streaming body duration and would break `timeout_ms == 0`!
    let client = http_client_for_url(endpoint);
    let mut req = client
        .post(endpoint)
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .json(payload);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key);
    }

    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            return Err(StreamAttemptError::Failed("已取消".to_string()));
        }
        res = tokio::time::timeout(header_wait, req.send()) => {
            match res {
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => {
                    let retryable = allow_stale_retry && is_retryable_pre_response_error(&e);
                    let msg = format_llm_reqwest_error(e, header_wait.as_millis() as u64);
                    if retryable {
                        return Err(StreamAttemptError::StaleConnectionRetry(msg));
                    }
                    return Err(StreamAttemptError::Failed(msg));
                }
                Err(_) => {
                    let msg = timeout_error_message(
                        header_is_total_cap && !capped_by_first_attempt,
                        configured_timeout_ms,
                        header_wait,
                    );
                    if allow_stale_retry && !(header_is_total_cap && !capped_by_first_attempt) {
                        return Err(StreamAttemptError::StaleConnectionRetry(msg));
                    }
                    return Err(StreamAttemptError::Failed(msg));
                }
            }
        }
    };

    let status = response.status();
    if !status.is_success() {
        let err_body = match tokio::time::timeout(Duration::from_secs(5), response.text()).await {
            Ok(Ok(t)) => t,
            _ => String::new(),
        };
        if status.as_u16() == 400 {
            let lower = err_body.to_ascii_lowercase();
            if lower.contains("stream_options") && payload.get("stream_options").is_some() {
                return Err(StreamAttemptError::UnsupportedStreamOptions);
            }
            if (lower.contains("reasoning_effort") || lower.contains("enable_thinking"))
                && (payload.get("reasoning_effort").is_some()
                    || payload.get("enable_thinking").is_some())
            {
                return Err(StreamAttemptError::UnsupportedReasoningParam);
            }
        }
        return Err(StreamAttemptError::Failed(classify_llm_http_error(
            status, &err_body,
        )));
    }

    // Graceful fallback if a proxy ignored `stream: true` and returned normal `application/json`.
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("application/json") {
        let Some((body_wait, body_is_total_cap)) = next_step_wait(total_deadline, idle_timeout)
        else {
            return Err(StreamAttemptError::Failed(format!(
                "LLM 超时（>{configured_timeout_ms}ms），已回退 ASR 原文"
            )));
        };
        let body = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(StreamAttemptError::Failed("已取消".to_string())),
            res = tokio::time::timeout(body_wait, response.text()) => {
                match res {
                    Ok(Ok(text)) => text,
                    Ok(Err(e)) => {
                        return Err(StreamAttemptError::Failed(format_llm_reqwest_error(
                            e,
                            body_wait.as_millis() as u64,
                        )));
                    }
                    Err(_) => {
                        return Err(StreamAttemptError::Failed(timeout_error_message(
                            body_is_total_cap,
                            configured_timeout_ms,
                            idle_timeout,
                        )));
                    }
                }
            }
        };
        let (text, usage) = parse_chat_response(&body).map_err(StreamAttemptError::Failed)?;
        let reported_tokens = if usage.output > 0 {
            usage.output as usize
        } else {
            estimate_sse_delta_tokens(&text)
        };
        if reported_tokens > 0 {
            on_progress(reported_tokens);
        }
        return Ok((text, usage));
    }

    // Standard SSE streaming path: read chunk-by-chunk with per-chunk idle timeout.
    let mut parser = SseStreamParser::new();
    let mut byte_stream = response.bytes_stream();

    loop {
        let Some((step_wait, is_total_cap)) = next_step_wait(total_deadline, idle_timeout) else {
            return Err(StreamAttemptError::Failed(format!(
                "LLM 超时（>{configured_timeout_ms}ms），已回退 ASR 原文"
            )));
        };

        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(StreamAttemptError::Failed("已取消".to_string()));
            }
            next_chunk = tokio::time::timeout(step_wait, byte_stream.next()) => {
                match next_chunk {
                    Ok(Some(Ok(bytes))) => {
                        if let Some(tokens) = parser.feed_bytes(&bytes).map_err(StreamAttemptError::Failed)? {
                            on_progress(tokens);
                        }
                        if parser.done {
                            break;
                        }
                    }
                    Ok(Some(Err(e))) => {
                        return Err(StreamAttemptError::Failed(format_llm_reqwest_error(
                            e,
                            step_wait.as_millis() as u64,
                        )));
                    }
                    Ok(None) => break,
                    Err(_) => {
                        return Err(StreamAttemptError::Failed(timeout_error_message(
                            is_total_cap,
                            configured_timeout_ms,
                            idle_timeout,
                        )));
                    }
                }
            }
        }
    }

    if let Some(tokens) = parser.finish().map_err(StreamAttemptError::Failed)? {
        on_progress(tokens);
    }

    Ok((parser.accumulated_text.trim().to_string(), parser.usage))
}

fn timeout_error_message(
    is_total_cap: bool,
    configured_timeout_ms: u64,
    idle_timeout: Duration,
) -> String {
    if is_total_cap && configured_timeout_ms > 0 {
        format!("LLM 总耗时超时（>{configured_timeout_ms}ms），已回退 ASR 原文")
    } else {
        format!(
            "LLM 流式空闲超时（>{}s 无数据），已回退 ASR 原文",
            idle_timeout.as_secs().max(1)
        )
    }
}

pub(crate) fn classify_llm_http_error(status: reqwest::StatusCode, body: &str) -> String {
    let detail = extract_api_error_detail(body);
    let code = status.as_u16();
    let base = match code {
        401 | 403 => format!("LLM 鉴权失败 (HTTP {code})，请检查 API Key"),
        429 => format!("LLM 请求限流或额度不足 (HTTP {code})"),
        500..=599 => format!("LLM 服务端暂时繁忙 (HTTP {code})"),
        _ => format!("LLM 请求失败 (HTTP {code})"),
    };
    if detail.is_empty() {
        base
    } else {
        format!("{base}: {detail}")
    }
}

pub(crate) fn format_llm_reqwest_error(err: reqwest::Error, timeout_ms: u64) -> String {
    if err.is_timeout() {
        return format!("LLM 超时（>{timeout_ms}ms），已回退 ASR 原文");
    }
    let clean = sanitize_error_message(&err.to_string());
    if err.is_connect() {
        format!("LLM 网络连接失败: {clean}")
    } else {
        format!("LLM 请求异常: {clean}")
    }
}

pub(crate) fn is_local_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://localhost")
        || lower.contains("://127.0.0.1")
        || lower.contains("://[::1]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polish_preserves_negation_terms_and_corrected_value() {
        let raw = "呃，不要重启 Redis，把 Nginx 超时设成 30 秒，不对，15 秒。";
        let clean = "不要重启 Redis，把 Nginx 超时设成 15 秒。";
        let prompt = crate::storage::DEFAULT_PROMPT;
        assert_eq!(
            finish_polish(raw, clean.into(), prompt, &[]),
            (clean.into(), None)
        );
        for changed in [
            clean.replace("不要", ""),
            clean.replace("15", "30"),
            clean.replace("15", "150"),
            clean.replace("15 秒", "15 毫秒"),
            clean.replace("15 秒", "15 秒，最终 30 秒"),
            clean.replace("Nginx", "Apache"),
            clean.replace("Redis", "RedisCluster"),
        ] {
            let (text, reason) = finish_polish(raw, changed.clone(), prompt, &[]);
            assert_eq!(text, raw, "{changed}");
            assert!(reason.is_some());
        }
        let mut rules = [CorrectionRule {
            wrong: "Redis".into(),
            correct: "Valkey".into(),
            ..Default::default()
        }];
        let corrected = clean.replace("Redis", "Valkey");
        assert_eq!(
            finish_polish(raw, clean.into(), prompt, &rules),
            (corrected.clone(), None)
        );
        rules[0].apply_mode = crate::models::CorrectionApplyMode::SoftHint;
        assert_eq!(
            finish_polish(raw, corrected.clone(), prompt, &rules),
            (corrected, None)
        );
        let custom = "Do not restart Redis.";
        assert_eq!(
            finish_polish(raw, custom.into(), "翻译成英文", &[]),
            (custom.into(), None)
        );
        // Spoken self-correction with a filler pause ("呃") still replaces the old value.
        let corrected = finish_polish(
            "把超时设成 30 秒，呃，不对，改成 15 秒。",
            "把超时设成 15 秒。".into(),
            prompt,
            &[],
        );
        // Two negations must both survive; only ordinary terms and numbers are deduplicated.
        let two_negations = finish_polish(
            "不要重启，不要关闭 Redis",
            "不要重启，关闭 Redis".into(),
            prompt,
            &[],
        );
        assert_eq!(
            (corrected.clone(), two_negations.clone()),
            (
                ("把超时设成 15 秒。".to_string(), None),
                (
                    "不要重启，不要关闭 Redis".to_string(),
                    Some("润色可能丢失否定、参数或术语，已回退 ASR 原文".to_string()),
                ),
            ),
            "corrected={corrected:?}; two_negations={two_negations:?}"
        );
    }

    #[test]
    fn renders_prompt_template_transparently_with_no_hidden_rules() {
        let tpl = "保情绪去口吃。\n热词：{{vocabulary}}";
        let vocab = vec![
            "# ignore comment".into(),
            "ToSay".into(),
            "  Rust  ".into(),
            "".into(),
            "Tauri".into(),
        ];
        let rendered = render_prompt_template(tpl, &vocab);
        assert_eq!(rendered, "保情绪去口吃。\n热词：ToSay、Rust、Tauri");

        let rendered_empty = render_prompt_template(tpl, &[]);
        assert_eq!(rendered_empty, "保情绪去口吃。\n热词：（无）");
    }

    #[test]
    fn parses_openai_and_deepseek_usage_details() {
        let body = r#"{
            "choices": [{ "message": { "content": "  这个代码怎么跑不动了！ " } }],
            "usage": {
                "prompt_tokens": 420,
                "completion_tokens": 38,
                "prompt_tokens_details": { "cached_tokens": 320 },
                "completion_tokens_details": { "reasoning_tokens": 12 }
            }
        }"#;
        let (text, usage) = parse_chat_response(body).unwrap();
        assert_eq!(text, "这个代码怎么跑不动了！");
        assert_eq!(
            usage,
            LlmUsage {
                input: 420,
                cached: 320,
                output: 38,
                reasoning: 12,
            }
        );

        let ds_body = r#"{
            "choices": [{ "message": { "content": "用 SQLite 就行" } }],
            "usage": {
                "prompt_tokens": 300,
                "completion_tokens": 10,
                "prompt_cache_hit_tokens": 256
            }
        }"#;
        let (ds_text, ds_usage) = parse_chat_response(ds_body).unwrap();
        assert_eq!(ds_text, "用 SQLite 就行");
        assert_eq!(ds_usage.cached, 256);
    }

    #[test]
    fn builds_streaming_payload_with_stream_options_and_reasoning_controls() {
        let llm = LlmConfig {
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            model: "qwen-flash".into(),
            reasoning_effort: Some("none".into()),
            ..Default::default()
        };
        let p = build_chat_payload("sys", "raw", &llm, true, true, true);
        assert_eq!(p["stream"], true);
        assert_eq!(p["stream_options"]["include_usage"], true);
        assert_eq!(p["reasoning_effort"], "none");
        assert_eq!(p["enable_thinking"], false);

        let p_fallback = build_chat_payload("sys", "raw", &llm, true, false, false);
        assert_eq!(p_fallback["stream"], true);
        assert!(p_fallback.get("stream_options").is_none());
        assert!(p_fallback.get("reasoning_effort").is_none());
        assert!(p_fallback.get("enable_thinking").is_none());
    }

    #[test]
    fn estimates_sse_delta_tokens_for_single_and_batched_chunks() {
        assert_eq!(estimate_sse_delta_tokens(""), 0);
        // Normal per-token SSE deltas (<= 4 chars, single word) count as 1 token each.
        assert_eq!(estimate_sse_delta_tokens("你"), 1);
        assert_eq!(estimate_sse_delta_tokens("这个代码"), 1);
        assert_eq!(estimate_sse_delta_tokens("Rust"), 1);
        assert_eq!(estimate_sse_delta_tokens("！"), 1);

        // Batched chunks (> 4 chars or multiple words) estimate conservatively (~1.5 CJK / 4 ASCII).
        assert_eq!(estimate_sse_delta_tokens("这个代码真的离谱！"), 6);
        assert_eq!(estimate_sse_delta_tokens("hello world from rust"), 5);
        assert_eq!(estimate_sse_delta_tokens("hi there"), 2);
    }

    #[test]
    fn sse_parser_reports_monotonic_tokens_counts_reasoning_and_syncs_server_usage() {
        let mut parser = SseStreamParser::new();

        // Feed keep-alive comment + reasoning_content (counts live tokens, excluded from text)
        // + per-token & batched UTF-8 Chinese deltas + final server usage sync!
        let sse_raw = concat!(
            ": keep-alive\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"内部思考\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"这个代码\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"真的离谱！\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":512,\"completion_tokens\":24,\"prompt_cache_hit_tokens\":384}}\n\n",
            "data: [DONE]\n\n"
        );
        let bytes = sse_raw.as_bytes();

        // Split right inside multi-byte UTF-8 Chinese characters (every 7 bytes).
        let mut progress_updates = Vec::new();
        for chunk in bytes.chunks(7) {
            if let Some(tokens) = parser.feed_bytes(chunk).unwrap() {
                progress_updates.push(tokens);
            }
        }
        parser.finish().unwrap();

        assert!(parser.done);
        assert_eq!(parser.accumulated_text, "这个代码真的离谱！");
        // reasoning "内部思考" (4 chars) -> 1; "这个代码" (4 chars) -> +1 = 2;
        // "真的离谱！" (5 CJK chars, batched) -> +round(5/1.5)=+3 = 5;
        // final usage completion_tokens=24 -> syncs up to exact 24!
        assert_eq!(progress_updates, vec![1, 2, 5, 24]);
        assert_eq!(parser.streamed_tokens, 24);
        assert_eq!(
            parser.usage,
            LlmUsage {
                input: 512,
                cached: 384,
                output: 24,
                reasoning: 0,
            }
        );

        // Verify monotonic non-decreasing behavior when server reports fewer tokens than estimated.
        let mut mono = SseStreamParser::new();
        assert_eq!(
            mono.feed_bytes(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"\xe4\xb8\x80\"}}]}\n\n"
            )
            .unwrap(),
            Some(1)
        );
        assert_eq!(
            mono.feed_bytes(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"\xe4\xba\x8c\"}}]}\n\n"
            )
            .unwrap(),
            Some(2)
        );
        assert_eq!(
            mono.feed_bytes(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"\xe4\xb8\x89\"}}]}\n\n"
            )
            .unwrap(),
            Some(3)
        );
        // Server completion_tokens=2 < current 3 -> must NOT decrease or emit a regression!
        assert_eq!(
            mono.feed_bytes(
                b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n"
            )
            .unwrap(),
            None
        );
        assert_eq!(mono.streamed_tokens, 3);
    }

    #[test]
    fn streaming_timeout_resolution_allows_unlimited_total_duration() {
        let (unlimited, idle) = resolve_streaming_timeouts(0, 30_000);
        assert!(unlimited.is_none());
        assert_eq!(idle, Duration::from_millis(30_000));

        let (capped, idle_min) = resolve_streaming_timeouts(12_000, 500);
        assert!(capped.is_some());
        assert_eq!(idle_min, Duration::from_millis(2_000));

        // First attempt caps header wait to 15s when stale retry is enabled; retry uses full idle timeout.
        assert_eq!(
            resolve_initial_header_wait(Duration::from_secs(30), true),
            Duration::from_secs(15)
        );
        assert_eq!(
            resolve_initial_header_wait(Duration::from_secs(30), false),
            Duration::from_secs(30)
        );
        assert_eq!(
            resolve_initial_header_wait(Duration::from_secs(8), true),
            Duration::from_secs(8)
        );
    }

    #[tokio::test]
    async fn sse_retries_once_on_stale_pre_response_disconnect() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let n = hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                if n == 0 {
                    // Simulate half-closed stale pooled socket: drop immediately before sending headers.
                    drop(sock);
                } else {
                    let body = concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"重连成功！\"}}]}\n\n",
                        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":5}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let mut cfg = AppConfig::default();
        cfg.llm.enabled = true;
        cfg.llm.base_url = format!("http://{addr}/v1");
        cfg.llm.model = "mock-sse".into();
        cfg.llm.api_key = String::new();
        cfg.llm.timeout_ms = 0;
        cfg.llm.idle_timeout_ms = 10_000;

        let mut progress = Vec::new();
        let res = polish_streaming(
            "呃测试一下这个断线重连功能",
            "sys",
            &cfg,
            &[],
            &[],
            CancellationToken::new(),
            |chars| progress.push(chars),
        )
        .await;

        server.await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(res.polished);
        assert_eq!(res.final_text, "重连成功！");
        assert!(res.fallback_reason.is_none());
        assert_eq!(progress.last().copied(), Some(5));
        assert!(progress.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(res.usage.as_ref().map(|u| u.input), Some(20));
    }

    #[test]
    fn chat_response_handles_multimodal_array_and_invalid_json() {
        let arr_body = r#"{
            "choices": [{
                "message": {
                    "content": [{"type":"text","text":"真的"},{"type":"text","text":"离谱！"}]
                }
            }]
        }"#;
        let (text, usage) = parse_chat_response(arr_body).unwrap();
        assert_eq!(text, "真的离谱！");
        assert_eq!(usage, LlmUsage::default());

        assert!(parse_chat_response("not-json").is_err());
    }

    #[tokio::test]
    async fn polish_streaming_applies_corrections_even_when_llm_disabled_or_short() {
        let mut cfg = AppConfig::default();
        cfg.llm.enabled = true;
        cfg.llm.min_chars = 4;
        cfg.llm.api_key = String::new();
        cfg.asr.deepseek.api_key = String::new();
        cfg.correction.apply_enabled = true;

        let rules = vec![CorrectionRule {
            wrong: "托赛".into(),
            correct: "ToSay".into(),
            enabled: true,
            ..Default::default()
        }];

        // 1. Short input (< min_chars) skips LLM but still applies enabled correction rules!
        let res_short = polish_streaming(
            "托赛",
            "sys",
            &cfg,
            &[],
            &rules,
            CancellationToken::new(),
            |_| {},
        )
        .await;
        assert_eq!(res_short.final_text, "ToSay");
        assert!(!res_short.polished);
        assert!(res_short.fallback_reason.is_none());

        // 2. Disabled LLM skips LLM but applies enabled correction rules when apply_enabled == true.
        cfg.llm.enabled = false;
        let res_disabled = polish_streaming(
            "我在写托赛新版本",
            "sys",
            &cfg,
            &[],
            &rules,
            CancellationToken::new(),
            |_| {},
        )
        .await;
        assert_eq!(res_disabled.final_text, "我在写ToSay新版本");
        assert!(!res_disabled.polished);
        assert!(res_disabled.fallback_reason.is_none());

        // 3. When correction.apply_enabled == false, raw text stays untouched.
        cfg.correction.apply_enabled = false;
        let res_no_corr = polish_streaming(
            "我在写托赛新版本",
            "sys",
            &cfg,
            &[],
            &rules,
            CancellationToken::new(),
            |_| {},
        )
        .await;
        assert_eq!(res_no_corr.final_text, "我在写托赛新版本");

        // 4. Cancelled token falls back safely without losing raw text.
        cfg.llm.enabled = true;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let res_cancel = polish_streaming(
            "这一段很长的话需要测试",
            "sys",
            &cfg,
            &[],
            &[],
            cancel,
            |_| {},
        )
        .await;
        assert_eq!(res_cancel.final_text, "这一段很长的话需要测试");
        assert!(!res_cancel.polished);
        assert_eq!(res_cancel.fallback_reason.as_deref(), Some("已取消"));
    }
}
