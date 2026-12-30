use crate::asr::{
    classify_http_error, format_reqwest_error, http_client_for_url, AsrError,
};
use crate::audio::CapturedAudio;
use crate::models::{AppConfig, AsrProviderKind, AsrResult, ConnectionTestResult};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Hard maximum audio duration accepted by DeepSeek ASR (`POST /v1/tools/asr`).
pub const DEEPSEEK_MAX_DURATION_MS: u64 = 120_000;
/// Hard maximum upload size accepted by DeepSeek ASR (8 MiB = 8,388,608 bytes).
pub const DEEPSEEK_MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct DeepseekAsrResponse {
    #[allow(dead_code)]
    request_id: Option<String>,
    text: String,
    #[allow(dead_code)]
    duration_ms: Option<u64>,
}

/// Validates DeepSeek ASR hard upload limits (<= 120s and <= 8 MiB) BEFORE sending any network bytes.
pub fn validate_deepseek_limits(duration_ms: u64, wav_bytes_len: usize) -> Result<(), AsrError> {
    if duration_ms > DEEPSEEK_MAX_DURATION_MS {
        let secs = duration_ms as f64 / 1000.0;
        return Err(AsrError::LimitExceeded(format!(
            "DeepSeek ASR 单次录音不能超过 120 秒（当前 {secs:.1} 秒），请分段录入或切换阿里云百炼"
        )));
    }
    if wav_bytes_len > DEEPSEEK_MAX_FILE_BYTES {
        let mib = wav_bytes_len as f64 / (1024.0 * 1024.0);
        return Err(AsrError::LimitExceeded(format!(
            "DeepSeek ASR 单次音频不能超过 8 MiB（当前 {mib:.2} MiB），请缩短录音或切换引擎"
        )));
    }
    Ok(())
}

/// Transcribes in-memory 16 kHz / 16-bit mono PCM WAV via DeepSeek's native `POST /v1/tools/asr`.
pub async fn transcribe(
    audio: &CapturedAudio,
    config: &AppConfig,
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    let api_key = config.resolve_deepseek_asr_api_key();
    if api_key.trim().is_empty() {
        return Err(AsrError::MissingApiKey(
            "DeepSeek API Key 未配置（请在设置中填写或设置 DEEPSEEK_API_KEY）".to_string(),
        ));
    }

    let wav_bytes = audio.to_wav_bytes_for_batch(
        config.audio.soft_voice_boost,
        config.audio.leading_silence_ms,
    );
    validate_deepseek_limits(audio.duration_ms, wav_bytes.len())?;

    let endpoint = config.asr.deepseek.endpoint.trim();
    let endpoint = if endpoint.is_empty() {
        "https://api.deepseek.com/v1/tools/asr"
    } else {
        endpoint
    };

    let file_part = Part::bytes(wav_bytes)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| AsrError::Protocol(format!("构造 multipart WAV 失败: {e}")))?;
    let form = Form::new().part("file", file_part);

    let start = Instant::now();
    let timeout = Duration::from_millis(config.asr.timeout_ms.max(5_000));
    let client = http_client_for_url(endpoint);

    let send_fut = client
        .post(endpoint)
        .bearer_auth(&api_key)
        .timeout(timeout)
        .multipart(form)
        .send();

    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = send_fut => res.map_err(|e| format_reqwest_error(e, config.asr.timeout_ms, "DeepSeek ASR"))?,
    };

    let status = response.status();
    let resp_text = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = response.text() => res.map_err(|e| format_reqwest_error(e, config.asr.timeout_ms, "DeepSeek ASR"))?,
    };

    if !status.is_success() {
        return Err(classify_http_error(status, &resp_text, "DeepSeek ASR"));
    }

    let parsed: DeepseekAsrResponse = serde_json::from_str(&resp_text)
        .map_err(|e| AsrError::Protocol(format!("DeepSeek ASR 响应 JSON 解析失败: {e}")))?;
    let text = parsed.text.trim().to_string();
    if text.is_empty() {
        return Err(AsrError::EmptyTranscript);
    }

    let model = config.asr.deepseek.model.trim();
    Ok(AsrResult {
        raw_text: text,
        latency_ms: start.elapsed().as_millis() as u64,
        provider: AsrProviderKind::DeepseekAsr,
        model: if model.is_empty() {
            "deepseek-asr".to_string()
        } else {
            model.to_string()
        },
        usage: None,
        fallback_from: None,
    })
}

/// Zero-cost connection & credential check for DeepSeek ASR (`GET /v1/models` on the configured origin).
pub async fn test_connection(config: &AppConfig) -> ConnectionTestResult {
    let start = Instant::now();
    let api_key = config.resolve_deepseek_asr_api_key();
    if api_key.trim().is_empty() {
        return ConnectionTestResult {
            ok: false,
            latency_ms: 0,
            message: "请先配置 DeepSeek API Key（或设置 DEEPSEEK_API_KEY）".to_string(),
        };
    }

    let endpoint = config.asr.deepseek.endpoint.trim();
    let endpoint = if endpoint.is_empty() {
        "https://api.deepseek.com/v1/tools/asr"
    } else {
        endpoint
    };

    let models_url = derive_deepseek_models_url(endpoint);
    let client = http_client_for_url(&models_url);
    match client
        .get(&models_url)
        .bearer_auth(&api_key)
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if status.is_success() {
                ConnectionTestResult {
                    ok: true,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: "DeepSeek API 鉴权通过，ASR 端点可达".to_string(),
                }
            } else {
                ConnectionTestResult {
                    ok: false,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: classify_http_error(status, &body, "DeepSeek ASR").user_message(),
                }
            }
        }
        Err(err) => ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: format_reqwest_error(err, 8_000, "DeepSeek ASR").user_message(),
        },
    }
}

fn derive_deepseek_models_url(endpoint: &str) -> String {
    if let Ok(mut parsed) = Url::parse(endpoint) {
        if let Some(prefix) = parsed.path().strip_suffix("/tools/asr") {
            let new_path = format!("{prefix}/models");
            parsed.set_path(&new_path);
            parsed.set_query(None);
            return parsed.to_string();
        }
        parsed.set_path("/v1/models");
        parsed.set_query(None);
        return parsed.to_string();
    }
    "https://api.deepseek.com/v1/models".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_deepseek_120s_and_8mib_limits() {
        assert!(validate_deepseek_limits(120_000, DEEPSEEK_MAX_FILE_BYTES).is_ok());

        let dur_err = validate_deepseek_limits(120_001, 1024).unwrap_err();
        assert!(matches!(dur_err, AsrError::LimitExceeded(_)));
        assert!(dur_err.user_message().contains("120 秒"));

        let size_err = validate_deepseek_limits(30_000, DEEPSEEK_MAX_FILE_BYTES + 1).unwrap_err();
        assert!(matches!(size_err, AsrError::LimitExceeded(_)));
        assert!(size_err.user_message().contains("8 MiB"));
    }

    #[test]
    fn derives_models_url_from_deepseek_asr_endpoint() {
        assert_eq!(
            derive_deepseek_models_url("https://api.deepseek.com/v1/tools/asr"),
            "https://api.deepseek.com/v1/models"
        );
        assert_eq!(
            derive_deepseek_models_url("https://proxy.example.com/ds/v1/tools/asr"),
            "https://proxy.example.com/ds/v1/models"
        );
    }

    #[test]
    fn parses_deepseek_response_json() {
        let raw = r#"{"request_id":"req-1","text":"今天上海天气怎么样？","duration_ms":3200}"#;
        let parsed: DeepseekAsrResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.text, "今天上海天气怎么样？");
        assert_eq!(parsed.duration_ms, Some(3200));
    }
}
