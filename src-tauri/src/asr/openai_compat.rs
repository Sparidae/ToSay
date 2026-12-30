use crate::asr::{
    build_vocabulary_hint, classify_http_error, format_reqwest_error, http_client_for_url,
    AsrError, OPENAI_HINT_MAX_CHARS, OPENAI_HINT_MAX_TERMS,
};
use crate::audio::CapturedAudio;
use crate::models::{AppConfig, AsrProviderKind, AsrResult, ConnectionTestResult};
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Builds the full `/audio/transcriptions` URL from a configured OpenAI-compatible base URL.
pub fn build_transcriptions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://api.openai.com/v1/audio/transcriptions".to_string();
    }
    if trimmed.ends_with("/audio/transcriptions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/audio/transcriptions")
    }
}

/// Transcribes in-memory 16 kHz / 16-bit mono PCM WAV via standard OpenAI-compatible
/// `POST {base_url}/audio/transcriptions` multipart form (`file`, `model`, `language`, `prompt`).
pub async fn transcribe(
    audio: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    let api_key = config.resolve_openai_asr_api_key();
    let endpoint = build_transcriptions_url(&config.asr.openai_compat.base_url);

    if api_key.trim().is_empty() && !is_local_url(&endpoint) {
        return Err(AsrError::MissingApiKey(
            "OpenAI 兼容 ASR API Key 未配置（请在设置中填写或设置 OPENAI_API_KEY）".to_string(),
        ));
    }

    let model = config.asr.openai_compat.model.trim();
    let model = if model.is_empty() { "whisper-1" } else { model };

    let wav_bytes = audio.to_wav_bytes_for_batch(
        config.audio.soft_voice_boost,
        config.audio.leading_silence_ms,
    );
    let file_part = Part::bytes(wav_bytes)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| AsrError::Protocol(format!("构造 multipart WAV 失败: {e}")))?;

    let mut form = Form::new()
        .part("file", file_part)
        .text("model", model.to_string());

    let lang = config.asr.language.trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("auto") {
        form = form.text("language", lang.to_string());
    }

    // Whisper prompt window is ~224 tokens; cap cleanly so vocabulary boosts terms without truncation.
    if let Some(prompt_hint) =
        build_vocabulary_hint(vocabulary, OPENAI_HINT_MAX_TERMS, OPENAI_HINT_MAX_CHARS)
    {
        form = form.text("prompt", prompt_hint);
    }

    let start = Instant::now();
    let timeout = Duration::from_millis(config.asr.timeout_ms.max(5_000));
    let client = http_client_for_url(&endpoint);

    let mut req = client.post(&endpoint).timeout(timeout).multipart(form);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(&api_key);
    }

    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = req.send() => res.map_err(|e| format_reqwest_error(e, config.asr.timeout_ms, "OpenAI 兼容 ASR"))?,
    };

    let status = response.status();
    let resp_text = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = response.text() => res.map_err(|e| format_reqwest_error(e, config.asr.timeout_ms, "OpenAI 兼容 ASR"))?,
    };

    if !status.is_success() {
        return Err(classify_http_error(status, &resp_text, "OpenAI 兼容 ASR"));
    }

    let text = parse_openai_transcription_response(&resp_text);
    if text.is_empty() {
        return Err(AsrError::EmptyTranscript);
    }

    Ok(AsrResult {
        raw_text: text,
        latency_ms: start.elapsed().as_millis() as u64,
        provider: AsrProviderKind::OpenaiCompat,
        model: model.to_string(),
        usage: None,
        fallback_from: None,
    })
}

/// Parses OpenAI JSON `{ "text": "..." }` or plain-text transcription output.
pub fn parse_openai_transcription_response(body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        if let Some(t) = val.get("text").and_then(Value::as_str) {
            return t.trim().to_string();
        }
    }
    body.trim().to_string()
}

/// Tests connectivity and auth against `{base_url}/models`.
pub async fn test_connection(config: &AppConfig) -> ConnectionTestResult {
    let start = Instant::now();
    let api_key = config.resolve_openai_asr_api_key();
    let base = config.asr.openai_compat.base_url.trim().trim_end_matches('/');
    let base_or_default = if base.is_empty() {
        "https://api.openai.com/v1"
    } else {
        base.trim_end_matches("/audio/transcriptions")
    };

    if api_key.trim().is_empty() && !is_local_url(base_or_default) {
        return ConnectionTestResult {
            ok: false,
            latency_ms: 0,
            message: "请先配置 OpenAI 兼容 ASR API Key（或设置 OPENAI_API_KEY）".to_string(),
        };
    }

    let models_url = format!("{base_or_default}/models");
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
                    message: format!(
                        "OpenAI 兼容接口连接成功（{}）",
                        config.asr.openai_compat.model
                    ),
                }
            } else if status.as_u16() == 404 || status.as_u16() == 405 {
                // Some self-hosted Whisper servers don't expose GET /models, yet responded cleanly over HTTP.
                ConnectionTestResult {
                    ok: true,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: "端点可达（服务未开放 /models 列表，实际转写将直连 /audio/transcriptions）"
                        .to_string(),
                }
            } else {
                ConnectionTestResult {
                    ok: false,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: classify_http_error(status, &body, "OpenAI 兼容 ASR").user_message(),
                }
            }
        }
        Err(err) => ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: format_reqwest_error(err, 8_000, "OpenAI 兼容 ASR").user_message(),
        },
    }
}

fn is_local_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://localhost")
        || lower.contains("://127.0.0.1")
        || lower.contains("://[::1]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_transcriptions_url_cleanly() {
        assert_eq!(
            build_transcriptions_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/audio/transcriptions"
        );
        assert_eq!(
            build_transcriptions_url("https://api.groq.com/openai/v1/"),
            "https://api.groq.com/openai/v1/audio/transcriptions"
        );
        assert_eq!(
            build_transcriptions_url("http://127.0.0.1:8000/v1/audio/transcriptions"),
            "http://127.0.0.1:8000/v1/audio/transcriptions"
        );
    }

    #[test]
    fn parses_json_and_plain_text_responses() {
        assert_eq!(
            parse_openai_transcription_response(r#"{"text":"  Hello Rust  "}"#),
            "Hello Rust"
        );
        assert_eq!(
            parse_openai_transcription_response("  Plain fallback text\n"),
            "Plain fallback text"
        );
    }
}
