use crate::asr::{
    build_vocabulary_hint, classify_http_error, format_reqwest_error, http_client_for_url,
    AsrError, ALIYUN_HINT_MAX_CHARS, ALIYUN_HINT_MAX_TERMS,
};
use crate::audio::CapturedAudio;
use crate::models::{
    sanitize_error_message, AppConfig, AsrProviderKind, AsrResult, AsrUsage, ConnectionTestResult,
    QWEN4_ASR, QWEN4_ASR_STREAMING,
};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use http::header::{HeaderName, HeaderValue, AUTHORIZATION};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Response as WsHandshakeResponse;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{client_async_tls_with_config, connect_async, MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

type AliyunWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Connects a WebSocket resolving DNS with IPv4 (`SocketAddr::V4`) strictly preferred ahead of IPv6,
/// avoiding Fake-IPv6 TUN TLS blackholes while seamlessly falling back to IPv6 for IPv6-only hosts.
async fn connect_ws_ipv4_first(
    ws_url: &str,
    request: http::Request<()>,
) -> Result<(AliyunWsStream, WsHandshakeResponse), WsError> {
    let parsed = match Url::parse(ws_url) {
        Ok(u) => u,
        Err(_) => return connect_async(request).await,
    };
    let Some(host) = parsed.host_str() else {
        return connect_async(request).await;
    };
    let port = parsed.port_or_known_default().unwrap_or(443);

    let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(WsError::Io)?
        .collect();
    if addrs.is_empty() {
        return Err(WsError::Io(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            format!("无法解析主机地址: {host}"),
        )));
    }
    // Sort IPv4 addresses ahead of IPv6 while preserving resolver order within each family.
    addrs.sort_by_key(|a| if a.is_ipv4() { 0u8 } else { 1u8 });

    let mut last_err: Option<std::io::Error> = None;
    let mut connected: Option<TcpStream> = None;
    for addr in addrs {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                connected = Some(stream);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }

    let tcp = match connected {
        Some(s) => s,
        None => {
            return Err(WsError::Io(last_err.unwrap_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotConnected, "TCP 连接失败")
            })));
        }
    };

    client_async_tls_with_config(request, tcp, None, None).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliyunWsProtocol {
    /// OpenAI Realtime-style JSON event protocol (`qwen3-asr-flash-realtime`).
    QwenRealtime,
    /// DashScope Inference duplex protocol (Qwen-Audio 3.1/4, Fun-ASR, Paraformer and Gummy).
    FunAsrInference,
}

/// Selects the proper Aliyun WebSocket wire protocol from the configured model & URL.
pub fn detect_ws_protocol(model: &str, ws_url: &str) -> AliyunWsProtocol {
    let lower_model = model.trim().to_ascii_lowercase();
    let lower_url = ws_url.trim().to_ascii_lowercase();
    if lower_url.contains("/inference")
        || lower_model == QWEN4_ASR_STREAMING
        || lower_model.starts_with("qwen-audio-3.1-asr-flash-")
        || lower_model.starts_with("fun-asr")
        || lower_model.starts_with("paraformer")
        || lower_model.starts_with("gummy")
    {
        AliyunWsProtocol::FunAsrInference
    } else {
        AliyunWsProtocol::QwenRealtime
    }
}

/// Builds the full WebSocket URL for `qwen3-asr-flash-realtime` (attaching `?model=...` if absent).
pub fn build_qwen_realtime_url(ws_url: &str, model: &str) -> Result<String, AsrError> {
    let trimmed = ws_url.trim();
    let base = if trimmed.is_empty() {
        "wss://dashscope.aliyuncs.com/api-ws/v1/realtime"
    } else {
        trimmed
    };
    let mut parsed = Url::parse(base)
        .map_err(|e| AsrError::Protocol(format!("无效的阿里云 WebSocket 地址: {e}")))?;
    if parsed.scheme() != "ws" && parsed.scheme() != "wss" {
        return Err(AsrError::Protocol(format!(
            "阿里云实时 ASR 地址必须以 ws:// 或 wss:// 开头（当前为 {}://）",
            parsed.scheme()
        )));
    }
    let has_model = parsed.query_pairs().any(|(k, _)| k == "model");
    if !has_model && !model.trim().is_empty() {
        parsed
            .query_pairs_mut()
            .append_pair("model", model.trim());
    }
    Ok(parsed.to_string())
}

/// Builds the WebSocket URL for DashScope Inference duplex models (`fun-asr-realtime`).
/// Automatically maps default `/api-ws/v1/realtime` to `/api-ws/v1/inference` when switching models.
pub fn build_funasr_ws_url(ws_url: &str) -> Result<String, AsrError> {
    let trimmed = ws_url.trim();
    let base = if trimmed.is_empty() {
        "wss://dashscope.aliyuncs.com/api-ws/v1/inference"
    } else {
        trimmed
    };
    let mut parsed = Url::parse(base)
        .map_err(|e| AsrError::Protocol(format!("无效的阿里云 Fun-ASR WebSocket 地址: {e}")))?;
    if parsed.scheme() != "ws" && parsed.scheme() != "wss" {
        return Err(AsrError::Protocol(format!(
            "阿里云实时 ASR 地址必须以 ws:// 或 wss:// 开头（当前为 {}://）",
            parsed.scheme()
        )));
    }
    if parsed.path().ends_with("/api-ws/v1/realtime") {
        parsed.set_path("/api-ws/v1/inference");
        parsed.set_query(None);
    }
    Ok(parsed.to_string())
}

/// Builds the HTTP endpoint for Aliyun batch ASR (supports both OpenAI-compatible & native DashScope).
pub fn build_aliyun_batch_url(http_url: &str, model: &str) -> (String, bool) {
    let trimmed = http_url.trim().trim_end_matches('/');
    if matches!(model, "qwen-audio-3.1-asr-flash" | QWEN4_ASR)
        && !trimmed.contains("multimodal-generation")
    {
        let base = if trimmed.is_empty() { "https://dashscope.aliyuncs.com" } else { trimmed };
        let root = base.trim_end_matches("/chat/completions")
            .trim_end_matches("/compatible-mode/v1").trim_end_matches("/api/v1");
        return (format!("{root}/api/v1/services/aigc/multimodal-generation/generation"), true);
    }
    if trimmed.is_empty() {
        return (
            "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions".to_string(),
            false,
        );
    }
    if trimmed.contains("multimodal-generation") {
        return (trimmed.to_string(), true);
    }
    if trimmed.ends_with("/chat/completions") {
        (trimmed.to_string(), false)
    } else {
        (format!("{trimmed}/chat/completions"), false)
    }
}

/// Runs a live realtime WebSocket streaming session that pre-uploads PCM chunks while the user speaks.
/// When `pcm_rx` closes (recording stopped), commits/finishes the stream and awaits final text.
pub async fn run_realtime_stream(
    config: &AppConfig,
    vocabulary: &[String],
    pcm_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    let api_key = config.resolve_aliyun_api_key();
    if api_key.trim().is_empty() {
        return Err(AsrError::MissingApiKey(
            "阿里云百炼 API Key 未配置（请在设置中填写或设置 DASHSCOPE_API_KEY）".to_string(),
        ));
    }

    let model = config.asr.aliyun.realtime_model.trim();
    let model = if model.is_empty() {
        "qwen3-asr-flash-realtime"
    } else {
        model
    };

    match detect_ws_protocol(model, &config.asr.aliyun.ws_url) {
        AliyunWsProtocol::QwenRealtime => {
            run_qwen_realtime_ws(config, &api_key, model, vocabulary, pcm_rx, cancel).await
        }
        AliyunWsProtocol::FunAsrInference => {
            run_funasr_realtime_ws(config, &api_key, model, vocabulary, pcm_rx, cancel).await
        }
    }
}

async fn run_qwen_realtime_ws(
    config: &AppConfig,
    api_key: &str,
    model: &str,
    vocabulary: &[String],
    mut pcm_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    let ws_url = build_qwen_realtime_url(&config.asr.aliyun.ws_url, model)?;
    let mut request = ws_url
        .as_str()
        .into_client_request()
        .map_err(|e| AsrError::Protocol(sanitize_error_message(&e.to_string())))?;

    let auth_val = HeaderValue::from_str(&format!("Bearer {api_key}"))
        .map_err(|_| AsrError::AuthFailed("阿里云 API Key 包含非法字符".to_string()))?;
    request.headers_mut().insert(AUTHORIZATION, auth_val);
    request.headers_mut().insert(
        HeaderName::from_static("openai-beta"),
        HeaderValue::from_static("realtime=v1"),
    );

    let connect_timeout = Duration::from_millis(config.asr.timeout_ms.clamp(3_000, 12_000));
    let (ws_stream, _) = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = tokio::time::timeout(connect_timeout, connect_ws_ipv4_first(&ws_url, request)) => {
            match res {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => return Err(classify_ws_connect_error(&err.to_string(), "阿里云百炼实时 ASR")),
                Err(_) => return Err(AsrError::Timeout(connect_timeout.as_millis() as u64)),
            }
        }
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    // Briefly await initial `session.created` (or surface immediate auth/model errors).
    let init_wait = Duration::from_millis(2_500);
    tokio::select! {
        _ = cancel.cancelled() => {
            let _ = ws_tx.close().await;
            return Err(AsrError::Cancelled);
        }
        msg = tokio::time::timeout(init_wait, ws_rx.next()) => {
            if let Ok(Some(Ok(Message::Text(txt)))) = msg {
                if let Some(err) = parse_qwen_ws_error(txt.as_str()) {
                    let _ = ws_tx.close().await;
                    return Err(err);
                }
            } else if let Ok(Some(Err(err))) = msg {
                return Err(AsrError::Network(sanitize_error_message(&err.to_string())));
            }
        }
    }

    // Configure session in manual commit mode (`turn_detection: null`) with 16 kHz PCM & optional vocab corpus.
    let session_update = build_qwen_session_update_payload(&config.asr.language, vocabulary);
    ws_tx
        .send(Message::Text(session_update.to_string().into()))
        .await
        .map_err(|e| AsrError::Network(sanitize_error_message(&e.to_string())))?;

    let mut completed_segments: Vec<String> = Vec::new();
    let mut latest_text = String::new();
    let mut latest_stash = String::new();
    let mut delta_acc = String::new();
    let mut chunks_sent: usize = 0;

    // Stream PCM chunks while concurrently draining server events so TCP buffers never stall.
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = ws_tx.close().await;
                return Err(AsrError::Cancelled);
            }
            maybe_chunk = pcm_rx.recv() => {
                match maybe_chunk {
                    Some(chunk) => {
                        if chunk.is_empty() {
                            continue;
                        }
                        let encoded = base64::engine::general_purpose::STANDARD.encode(&chunk);
                        let append_event = json!({
                            "event_id": Uuid::new_v4().simple().to_string(),
                            "type": "input_audio_buffer.append",
                            "audio": encoded,
                        });
                        ws_tx
                            .send(Message::Text(append_event.to_string().into()))
                            .await
                            .map_err(|e| AsrError::Network(sanitize_error_message(&e.to_string())))?;
                        chunks_sent += 1;
                    }
                    None => break, // Recording finished; commit and await final transcript.
                }
            }
            maybe_msg = ws_rx.next() => {
                match maybe_msg {
                    Some(Ok(Message::Text(txt))) => {
                        handle_qwen_server_event(
                            txt.as_str(),
                            &mut completed_segments,
                            &mut latest_text,
                            &mut latest_stash,
                            &mut delta_acc,
                        )?;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        return Err(AsrError::Network("阿里云实时连接在录音期间意外断开".to_string()));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        return Err(AsrError::Network(sanitize_error_message(&err.to_string())));
                    }
                }
            }
        }
    }

    if chunks_sent == 0 {
        let _ = ws_tx.close().await;
        return Err(AsrError::EmptyTranscript);
    }

    // Measure post-release latency starting exactly when recording stops & commit is sent.
    let release_start = Instant::now();

    let commit_event = json!({
        "event_id": Uuid::new_v4().simple().to_string(),
        "type": "input_audio_buffer.commit",
    });
    ws_tx
        .send(Message::Text(commit_event.to_string().into()))
        .await
        .map_err(|e| AsrError::Network(sanitize_error_message(&e.to_string())))?;

    let finish_event = json!({
        "event_id": Uuid::new_v4().simple().to_string(),
        "type": "session.finish",
    });
    let _ = ws_tx
        .send(Message::Text(finish_event.to_string().into()))
        .await;

    let deadline = tokio::time::Instant::now()
        + Duration::from_millis(config.asr.timeout_ms.max(3_000));
    let mut got_completed_after_commit = false;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        // Once we received the post-commit `completed` event, wait at most 300ms for `session.finished`
        // so we return crisp ~300-450ms latency even if server delays closing.
        let step_timeout = if got_completed_after_commit {
            remaining.min(Duration::from_millis(300))
        } else {
            remaining
        };

        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = ws_tx.close().await;
                return Err(AsrError::Cancelled);
            }
            next_item = tokio::time::timeout(step_timeout, ws_rx.next()) => {
                match next_item {
                    Ok(Some(Ok(Message::Text(txt)))) => {
                        let event_type = handle_qwen_server_event(
                            txt.as_str(),
                            &mut completed_segments,
                            &mut latest_text,
                            &mut latest_stash,
                            &mut delta_acc,
                        )?;
                        match event_type.as_deref() {
                            Some("conversation.item.input_audio_transcription.completed") => {
                                got_completed_after_commit = true;
                            }
                            Some("session.finished") => break,
                            _ => {}
                        }
                    }
                    Ok(Some(Ok(Message::Close(_)))) | Ok(None) => break,
                    Ok(Some(Ok(_))) => {}
                    Ok(Some(Err(err))) => {
                        if !completed_segments.is_empty() {
                            break;
                        }
                        return Err(AsrError::Network(sanitize_error_message(&err.to_string())));
                    }
                    Err(_) => {
                        if got_completed_after_commit {
                            break;
                        }
                        let _ = ws_tx.close().await;
                        return Err(AsrError::Timeout(config.asr.timeout_ms));
                    }
                }
            }
        }
    }

    let _ = ws_tx.close().await;
    let final_text = assemble_qwen_transcript(
        &completed_segments,
        &latest_text,
        &latest_stash,
        &delta_acc,
    );
    if final_text.is_empty() {
        return Err(AsrError::EmptyTranscript);
    }

    Ok(AsrResult {
        raw_text: final_text,
        latency_ms: release_start.elapsed().as_millis() as u64,
        provider: AsrProviderKind::AliyunRealtime,
        model: model.to_string(),
        usage: None,
        fallback_from: None,
    })
}

pub fn build_qwen_session_update_payload(language: &str, vocabulary: &[String]) -> Value {
    let mut transcription = serde_json::Map::new();
    let lang = language.trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("auto") {
        transcription.insert("language".to_string(), json!(lang));
    }
    if let Some(corpus_text) =
        build_vocabulary_hint(vocabulary, ALIYUN_HINT_MAX_TERMS, ALIYUN_HINT_MAX_CHARS)
    {
        transcription.insert("corpus".to_string(), json!({ "text": corpus_text }));
    }

    let mut session = serde_json::Map::new();
    session.insert("modalities".to_string(), json!(["text"]));
    session.insert("input_audio_format".to_string(), json!("pcm"));
    session.insert("sample_rate".to_string(), json!(16000));
    session.insert("turn_detection".to_string(), Value::Null);
    if !transcription.is_empty() {
        session.insert(
            "input_audio_transcription".to_string(),
            Value::Object(transcription),
        );
    }

    json!({
        "event_id": Uuid::new_v4().simple().to_string(),
        "type": "session.update",
        "session": Value::Object(session),
    })
}

fn parse_qwen_ws_error(raw: &str) -> Option<AsrError> {
    let val: Value = serde_json::from_str(raw).ok()?;
    if val.get("type").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let msg = val
        .pointer("/error/message")
        .or_else(|| val.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("阿里云实时 ASR 返回错误");
    let code = val
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("");
    let clean = sanitize_error_message(msg);
    if code.contains("InvalidApiKey") || code.contains("Unauthorized") {
        Some(AsrError::AuthFailed(format!("阿里云鉴权失败: {clean}")))
    } else if code.contains("Throttling") || code.contains("RateLimit") {
        Some(AsrError::RateLimited(format!("阿里云请求限流: {clean}")))
    } else if code.is_empty() {
        Some(AsrError::Protocol(format!("阿里云实时 ASR 错误: {clean}")))
    } else {
        Some(AsrError::Protocol(format!("阿里云实时 ASR 错误 ({code}): {clean}")))
    }
}

fn handle_qwen_server_event(
    raw: &str,
    completed_segments: &mut Vec<String>,
    latest_text: &mut String,
    latest_stash: &mut String,
    delta_acc: &mut String,
) -> Result<Option<String>, AsrError> {
    let val: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let event_type = val
        .get("type")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    match event_type.as_deref() {
        Some("error") => {
            if let Some(err) = parse_qwen_ws_error(raw) {
                return Err(err);
            }
        }
        Some("conversation.item.input_audio_transcription.completed") => {
            if let Some(transcript) = val.get("transcript").and_then(Value::as_str) {
                let t = transcript.trim();
                if !t.is_empty() {
                    completed_segments.push(t.to_string());
                }
            }
        }
        Some("conversation.item.input_audio_transcription.text") => {
            if let Some(t) = val.get("text").and_then(Value::as_str) {
                *latest_text = t.to_string();
            }
            if let Some(s) = val.get("stash").and_then(Value::as_str) {
                *latest_stash = s.to_string();
            }
        }
        Some("conversation.item.input_audio_transcription.delta") => {
            if let Some(d) = val.get("delta").and_then(Value::as_str) {
                delta_acc.push_str(d);
            }
        }
        _ => {}
    }

    Ok(event_type)
}

fn assemble_qwen_transcript(
    completed_segments: &[String],
    latest_text: &str,
    latest_stash: &str,
    delta_acc: &str,
) -> String {
    if !completed_segments.is_empty() {
        return completed_segments.join("").trim().to_string();
    }
    let combined = format!("{}{}", latest_text.trim(), latest_stash.trim());
    if !combined.is_empty() {
        return combined;
    }
    delta_acc.trim().to_string()
}

/// DashScope Inference duplex protocol, including Qwen-Audio 3.1.
async fn run_funasr_realtime_ws(
    config: &AppConfig,
    api_key: &str,
    model: &str,
    vocabulary: &[String],
    mut pcm_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    let ws_url = build_funasr_ws_url(&config.asr.aliyun.ws_url)?;
    let mut request = ws_url
        .as_str()
        .into_client_request()
        .map_err(|e| AsrError::Protocol(sanitize_error_message(&e.to_string())))?;

    let auth_val = HeaderValue::from_str(&format!("Bearer {api_key}"))
        .map_err(|_| AsrError::AuthFailed("阿里云 API Key 包含非法字符".to_string()))?;
    request.headers_mut().insert(AUTHORIZATION, auth_val);

    let connect_timeout = Duration::from_millis(config.asr.timeout_ms.clamp(3_000, 12_000));
    let (ws_stream, _) = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = tokio::time::timeout(connect_timeout, connect_ws_ipv4_first(&ws_url, request)) => {
            match res {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => return Err(classify_ws_connect_error(&err.to_string(), "阿里云 Fun-ASR")),
                Err(_) => return Err(AsrError::Timeout(connect_timeout.as_millis() as u64)),
            }
        }
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let task_id = Uuid::new_v4().simple().to_string();
    let run_task = build_funasr_run_task_payload(&task_id, model, &config.asr.language, vocabulary);
    ws_tx
        .send(Message::Text(run_task.to_string().into()))
        .await
        .map_err(|e| AsrError::Network(sanitize_error_message(&e.to_string())))?;

    // Wait for `task-started` before streaming binary PCM frames.
    let start_deadline = tokio::time::Instant::now() + Duration::from_millis(5_000);
    loop {
        let rem = start_deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            let _ = ws_tx.close().await;
            return Err(AsrError::Timeout(5_000));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = ws_tx.close().await;
                return Err(AsrError::Cancelled);
            }
            next_msg = tokio::time::timeout(rem, ws_rx.next()) => {
                match next_msg {
                    Ok(Some(Ok(Message::Text(txt)))) => {
                        let ev = parse_funasr_event(model, txt.as_str())?;
                        if ev.event == "task-started" {
                            break;
                        }
                    }
                    Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {
                        return Err(AsrError::Network("Fun-ASR 握手阶段连接被关闭".to_string()));
                    }
                    Ok(Some(Ok(_))) => {}
                    Ok(Some(Err(err))) => {
                        return Err(AsrError::Network(sanitize_error_message(&err.to_string())));
                    }
                    Err(_) => {
                        let _ = ws_tx.close().await;
                        return Err(AsrError::Timeout(5_000));
                    }
                }
            }
        }
    }

    let mut final_sentences: Vec<String> = Vec::new();
    let mut interim_sentence = String::new();
    let mut usage = None;
    let mut chunks_sent: usize = 0;

    // Stream raw binary PCM frames while reading interim & final sentence events.
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = ws_tx.close().await;
                return Err(AsrError::Cancelled);
            }
            maybe_chunk = pcm_rx.recv() => {
                match maybe_chunk {
                    Some(chunk) => {
                        if chunk.is_empty() {
                            continue;
                        }
                        ws_tx
                            .send(Message::Binary(chunk.into()))
                            .await
                            .map_err(|e| AsrError::Network(sanitize_error_message(&e.to_string())))?;
                        chunks_sent += 1;
                    }
                    None => break,
                }
            }
            maybe_msg = ws_rx.next() => {
                match maybe_msg {
                    Some(Ok(Message::Text(txt))) => {
                        let ev = parse_funasr_event(model, txt.as_str())?;
                        apply_funasr_sentence(ev, &mut final_sentences, &mut interim_sentence);
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        return Err(AsrError::Network("Fun-ASR 连接在录音期间意外断开".to_string()));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        return Err(AsrError::Network(sanitize_error_message(&err.to_string())));
                    }
                }
            }
        }
    }

    if chunks_sent == 0 {
        let _ = ws_tx.close().await;
        return Err(AsrError::EmptyTranscript);
    }

    let release_start = Instant::now();
    let finish_task = json!({
        "header": {
            "action": "finish-task",
            "task_id": task_id,
            "streaming": "duplex",
        },
        "payload": {
            "input": {}
        }
    });
    ws_tx
        .send(Message::Text(finish_task.to_string().into()))
        .await
        .map_err(|e| AsrError::Network(sanitize_error_message(&e.to_string())))?;

    let deadline = tokio::time::Instant::now()
        + Duration::from_millis(config.asr.timeout_ms.max(3_000));
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            let _ = ws_tx.close().await;
            return Err(AsrError::Timeout(config.asr.timeout_ms));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = ws_tx.close().await;
                return Err(AsrError::Cancelled);
            }
            next_msg = tokio::time::timeout(rem, ws_rx.next()) => {
                match next_msg {
                    Ok(Some(Ok(Message::Text(txt)))) => {
                        let ev = parse_funasr_event(model, txt.as_str())?;
                        let finished = ev.event == "task-finished";
                        if finished {
                            // The final counters include all result-generated events.
                            usage = ev.usage;
                        }
                        apply_funasr_sentence(ev, &mut final_sentences, &mut interim_sentence);
                        if finished {
                            break;
                        }
                    }
                    Ok(Some(Ok(Message::Close(_)))) | Ok(None) => break,
                    Ok(Some(Ok(_))) => {}
                    Ok(Some(Err(err))) => {
                        if !final_sentences.is_empty() {
                            break;
                        }
                        return Err(AsrError::Network(sanitize_error_message(&err.to_string())));
                    }
                    Err(_) => {
                        let _ = ws_tx.close().await;
                        return Err(AsrError::Timeout(config.asr.timeout_ms));
                    }
                }
            }
        }
    }

    let _ = ws_tx.close().await;
    let mut text = final_sentences.join("");
    let tail = interim_sentence.trim();
    if !tail.is_empty() && !text.ends_with(tail) {
        text.push_str(tail);
    }
    let final_text = text.trim().to_string();
    if final_text.is_empty() {
        return Err(AsrError::EmptyTranscript);
    }

    Ok(AsrResult {
        raw_text: final_text,
        latency_ms: release_start.elapsed().as_millis() as u64,
        provider: AsrProviderKind::AliyunRealtime,
        model: model.to_string(),
        usage,
        fallback_from: None,
    })
}

fn qwen_audio_parameters(format: &str, language: &str, vocabulary: &[String]) -> Value {
    let mut params = json!({"format": format});
    let language = language.trim();
    if !language.is_empty() && !language.eq_ignore_ascii_case("auto") {
        params["language_hints"] = json!([language]);
    }
    let terms = crate::asr::select_asr_vocabulary_terms(
        vocabulary, ALIYUN_HINT_MAX_TERMS, ALIYUN_HINT_MAX_CHARS,
    );
    if !terms.is_empty() {
        params["vocabulary"] = Value::Object(terms.into_iter().map(|t| (t, json!(3))).collect());
    }
    params
}

pub fn build_funasr_run_task_payload(
    task_id: &str, model: &str, language: &str, vocabulary: &[String],
) -> Value {
    let params = if model == QWEN4_ASR_STREAMING || model.starts_with("qwen-audio-3.1-asr-flash-") {
        let mut params = qwen_audio_parameters("pcm", language, vocabulary);
        params["sample_rate"] = json!(16000);
        params
    } else {
        let mut params = json!({
            "format": "pcm", "sample_rate": 16000, "semantic_punctuation_enabled": true
        });
        let lang = language.trim();
        if !lang.is_empty() && !lang.eq_ignore_ascii_case("auto") {
            let hints = if lang.eq_ignore_ascii_case("zh") {
                vec!["zh", "en"]
            } else {
                vec![lang]
            };
            params["language_hints"] = json!(hints);
        }
        params
    };

    json!({
        "header": {
            "action": "run-task",
            "task_id": task_id,
            "streaming": "duplex",
        },
        "payload": {
            "task_group": "audio",
            "task": "asr",
            "function": "recognition",
            "model": model,
            "parameters": params,
            "input": {}
        }
    })
}

#[derive(Debug)]
struct FunAsrParsedEvent {
    event: String,
    sentence_text: Option<String>,
    sentence_end: bool,
    usage: Option<AsrUsage>,
}

fn parse_asr_usage(model: &str, usage: &Value) -> Option<AsrUsage> {
    if matches!(model, QWEN4_ASR_STREAMING | QWEN4_ASR) {
        // Qwen 4 also returns token counters, but bills only the reported seconds.
        return Some(AsrUsage::Seconds { billed_seconds: usage.get("duration")?.as_u64()? });
    }
    AsrUsage::deserialize(usage).ok()
}

fn parse_funasr_event(model: &str, raw: &str) -> Result<FunAsrParsedEvent, AsrError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| AsrError::Protocol(format!("Fun-ASR 响应 JSON 解析失败: {e}")))?;
    let event = val
        .pointer("/header/event")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if event == "task-failed" {
        let code = val
            .pointer("/header/error_code")
            .and_then(Value::as_str)
            .unwrap_or("");
        let msg = val
            .pointer("/header/error_message")
            .and_then(Value::as_str)
            .unwrap_or("Fun-ASR 任务执行失败");
        let clean = sanitize_error_message(msg);
        if code.contains("InvalidApiKey") || code.contains("Unauthorized") {
            return Err(AsrError::AuthFailed(format!("阿里云鉴权失败: {clean}")));
        }
        return Err(AsrError::Protocol(format!(
            "Fun-ASR 错误 ({code}): {clean}"
        )));
    }

    let sentence = val.pointer("/payload/output/sentence");
    let sentence_text = sentence
        .and_then(|s| s.get("text"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let sentence_end = sentence
        .and_then(|s| s.get("sentence_end"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(FunAsrParsedEvent {
        event,
        sentence_text,
        sentence_end,
        usage: val.pointer("/payload/usage").and_then(|v| parse_asr_usage(model, v)),
    })
}

fn apply_funasr_sentence(
    ev: FunAsrParsedEvent,
    final_sentences: &mut Vec<String>,
    interim_sentence: &mut String,
) {
    if let Some(text) = ev.sentence_text {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        if ev.sentence_end {
            final_sentences.push(t.to_string());
            interim_sentence.clear();
        } else {
            *interim_sentence = t.to_string();
        }
    }
}

/// Batch HTTP transcription via Aliyun DashScope (`qwen3-asr-flash`).
/// Supports both OpenAI-compatible (`/compatible-mode/v1/chat/completions`) and native
/// DashScope (`/api/v1/services/aigc/multimodal-generation/generation`) endpoints.
pub async fn transcribe_batch(
    audio: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    let api_key = config.resolve_aliyun_api_key();
    if api_key.trim().is_empty() {
        return Err(AsrError::MissingApiKey(
            "阿里云百炼 API Key 未配置（请在设置中填写或设置 DASHSCOPE_API_KEY）".to_string(),
        ));
    }

    let model = config.asr.aliyun.batch_model.trim();
    let model = if model.is_empty() {
        "qwen3-asr-flash"
    } else {
        model
    };

    let (endpoint, is_native) = build_aliyun_batch_url(&config.asr.aliyun.http_url, model);
    let wav_bytes = audio.to_wav_bytes_for_batch(
        config.audio.soft_voice_boost,
        config.audio.leading_silence_ms,
    );
    let data_uri = format!(
        "data:audio/wav;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&wav_bytes)
    );

    let body = build_aliyun_batch_payload(
        model,
        &data_uri,
        &config.asr.language,
        vocabulary,
        is_native,
    );

    let start = Instant::now();
    let timeout = Duration::from_millis(config.asr.timeout_ms.max(3_000));
    let client = http_client_for_url(&endpoint);

    let send_fut = client
        .post(&endpoint)
        .bearer_auth(&api_key)
        .timeout(timeout)
        .json(&body)
        .send();

    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = send_fut => res.map_err(|e| format_reqwest_error(e, config.asr.timeout_ms, "阿里云批式 ASR"))?,
    };

    let status = response.status();
    let resp_text = tokio::select! {
        _ = cancel.cancelled() => return Err(AsrError::Cancelled),
        res = response.text() => res.map_err(|e| format_reqwest_error(e, config.asr.timeout_ms, "阿里云批式 ASR"))?,
    };

    if !status.is_success() {
        return Err(classify_http_error(status, &resp_text, "阿里云批式 ASR"));
    }

    let parsed: Value = serde_json::from_str(&resp_text)
        .map_err(|e| AsrError::Protocol(format!("阿里云批式 ASR 响应 JSON 解析失败: {e}")))?;
    let transcript = extract_aliyun_batch_transcript(&parsed)?;
    if transcript.is_empty() {
        return Err(AsrError::EmptyTranscript);
    }

    Ok(AsrResult {
        raw_text: transcript,
        latency_ms: start.elapsed().as_millis() as u64,
        provider: AsrProviderKind::AliyunBatch,
        model: model.to_string(),
        usage: parsed.get("usage").and_then(|v| parse_asr_usage(model, v)),
        fallback_from: None,
    })
}

pub fn build_aliyun_batch_payload(
    model: &str,
    audio_data_uri: &str,
    language: &str,
    vocabulary: &[String],
    is_native_dashscope: bool,
) -> Value {
    if matches!(model, "qwen-audio-3.1-asr-flash" | QWEN4_ASR) {
        let mut parameters = qwen_audio_parameters("wav", language, vocabulary);
        parameters["sample_rate"] = json!("16000");
        return json!({
            "model": model,
            "input": {"messages": [{"role": "user", "content": [
                {"type": "input_audio", "input_audio": {"data": audio_data_uri}}
            ]}]},
            "parameters": parameters,
        });
    }
    let mut asr_options = serde_json::Map::new();
    asr_options.insert("enable_itn".to_string(), json!(false));
    let lang = language.trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("auto") {
        asr_options.insert("language".to_string(), json!(lang));
    }

    let vocab_hint =
        build_vocabulary_hint(vocabulary, ALIYUN_HINT_MAX_TERMS, ALIYUN_HINT_MAX_CHARS);

    if is_native_dashscope {
        let mut messages = Vec::new();
        if let Some(hint) = vocab_hint {
            messages.push(json!({
                "role": "system",
                "content": [{ "text": hint }],
            }));
        }
        messages.push(json!({
            "role": "user",
            "content": [{ "audio": audio_data_uri }],
        }));
        json!({
            "model": model,
            "input": { "messages": messages },
            "parameters": {
                "asr_options": Value::Object(asr_options),
            }
        })
    } else {
        let mut messages = Vec::new();
        if let Some(hint) = vocab_hint {
            messages.push(json!({
                "role": "system",
                "content": hint,
            }));
        }
        messages.push(json!({
            "role": "user",
            "content": [{
                "type": "input_audio",
                "input_audio": { "data": audio_data_uri },
            }],
        }));
        json!({
            "model": model,
            "messages": messages,
            "stream": false,
            "asr_options": Value::Object(asr_options),
        })
    }
}

pub fn extract_aliyun_batch_transcript(val: &Value) -> Result<String, AsrError> {
    if let Some(text) = val.get("text").or_else(|| val.pointer("/output/text")).and_then(Value::as_str) {
        return Ok(text.trim().to_string());
    }
    // 1. OpenAI-compatible format: choices[0].message.content (string or parts array)
    if let Some(content) = val.pointer("/choices/0/message/content") {
        if let Some(s) = content.as_str() {
            return Ok(s.trim().to_string());
        }
        if let Some(arr) = content.as_array() {
            let joined: String = arr
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if !joined.trim().is_empty() {
                return Ok(joined.trim().to_string());
            }
        }
    }

    // 2. Native DashScope multimodal-generation format: output.choices[0].message.content[0].text
    if let Some(content) = val.pointer("/output/choices/0/message/content") {
        if let Some(s) = content.as_str() {
            return Ok(s.trim().to_string());
        }
        if let Some(arr) = content.as_array() {
            let joined: String = arr
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if !joined.trim().is_empty() {
                return Ok(joined.trim().to_string());
            }
        }
    }

    Err(AsrError::Protocol(
        "阿里云批式 ASR 返回中未找到识别文本字段".to_string(),
    ))
}

/// Zero-cost connection & credential check for Aliyun Realtime WebSocket.
pub async fn test_realtime_connection(config: &AppConfig) -> ConnectionTestResult {
    let start = Instant::now();
    let api_key = config.resolve_aliyun_api_key();
    if api_key.trim().is_empty() {
        return ConnectionTestResult {
            ok: false,
            latency_ms: 0,
            message: "请先配置阿里云百炼 API Key（或设置 DASHSCOPE_API_KEY）".to_string(),
        };
    }

    let model = config.asr.aliyun.realtime_model.trim();
    let model = if model.is_empty() {
        "qwen3-asr-flash-realtime"
    } else {
        model
    };
    let protocol = detect_ws_protocol(model, &config.asr.aliyun.ws_url);
    let url_res = match protocol {
        AliyunWsProtocol::QwenRealtime => build_qwen_realtime_url(&config.asr.aliyun.ws_url, model),
        AliyunWsProtocol::FunAsrInference => build_funasr_ws_url(&config.asr.aliyun.ws_url),
    };
    let ws_url = match url_res {
        Ok(u) => u,
        Err(err) => {
            return ConnectionTestResult {
                ok: false,
                latency_ms: start.elapsed().as_millis() as u64,
                message: err.user_message(),
            };
        }
    };

    let mut request = match ws_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(err) => {
            return ConnectionTestResult {
                ok: false,
                latency_ms: start.elapsed().as_millis() as u64,
                message: sanitize_error_message(&err.to_string()),
            };
        }
    };

    let Ok(auth_val) = HeaderValue::from_str(&format!("Bearer {api_key}")) else {
        return ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: "API Key 包含非法字符".to_string(),
        };
    };
    request.headers_mut().insert(AUTHORIZATION, auth_val);
    if protocol == AliyunWsProtocol::QwenRealtime {
        request.headers_mut().insert(
            HeaderName::from_static("openai-beta"),
            HeaderValue::from_static("realtime=v1"),
        );
    }

    let timeout = Duration::from_secs(8);
    match tokio::time::timeout(timeout, connect_ws_ipv4_first(&ws_url, request)).await {
        Ok(Ok((mut ws_stream, _))) => {
            // For Qwen realtime, also verify initial session.created / no immediate error.
            if protocol == AliyunWsProtocol::QwenRealtime {
                if let Ok(Some(Ok(Message::Text(txt)))) =
                    tokio::time::timeout(Duration::from_secs(3), ws_stream.next()).await
                {
                    if let Some(err) = parse_qwen_ws_error(txt.as_str()) {
                        let _ = ws_stream.close(None).await;
                        return ConnectionTestResult {
                            ok: false,
                            latency_ms: start.elapsed().as_millis() as u64,
                            message: err.user_message(),
                        };
                    }
                }
            }
            let _ = ws_stream.close(None).await;
            ConnectionTestResult {
                ok: true,
                latency_ms: start.elapsed().as_millis() as u64,
                message: format!("阿里云实时 ASR 握手成功（{model}）"),
            }
        }
        Ok(Err(err)) => ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: classify_ws_connect_error(&err.to_string(), "阿里云百炼实时 ASR").user_message(),
        },
        Err(_) => ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: "阿里云实时 ASR WebSocket 连接超时".to_string(),
        },
    }
}

/// Zero-cost connection & credential check for Aliyun Batch HTTP endpoint.
pub async fn test_batch_connection(config: &AppConfig) -> ConnectionTestResult {
    let start = Instant::now();
    let api_key = config.resolve_aliyun_api_key();
    if api_key.trim().is_empty() {
        return ConnectionTestResult {
            ok: false,
            latency_ms: 0,
            message: "请先配置阿里云百炼 API Key（或设置 DASHSCOPE_API_KEY）".to_string(),
        };
    }

    let base = config.asr.aliyun.http_url.trim().trim_end_matches('/');
    let models_url = if base.is_empty() {
        "https://dashscope.aliyuncs.com/compatible-mode/v1/models".to_string()
    } else if base.ends_with("/chat/completions") {
        format!("{}/models", base.trim_end_matches("/chat/completions"))
    } else if base.contains("multimodal-generation") {
        "https://dashscope.aliyuncs.com/compatible-mode/v1/models".to_string()
    } else {
        format!("{base}/models")
    };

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
                    message: format!("阿里云百炼批式接口鉴权通过（{}）", config.asr.aliyun.batch_model),
                }
            } else {
                ConnectionTestResult {
                    ok: false,
                    latency_ms: start.elapsed().as_millis() as u64,
                    message: classify_http_error(status, &body, "阿里云批式 ASR").user_message(),
                }
            }
        }
        Err(err) => ConnectionTestResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            message: format_reqwest_error(err, 8_000, "阿里云批式 ASR").user_message(),
        },
    }
}

fn classify_ws_connect_error(raw: &str, provider: &str) -> AsrError {
    let clean = sanitize_error_message(raw);
    if clean.contains("401") || clean.contains("403") || clean.to_ascii_lowercase().contains("unauthorized") {
        AsrError::AuthFailed(format!("{provider} 鉴权失败，请检查 API Key（{clean}）"))
    } else if clean.contains("429") {
        AsrError::RateLimited(format!("{provider} 请求过于频繁或额度受限（{clean}）"))
    } else {
        AsrError::Network(format!("{provider} WebSocket 连接失败: {clean}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen4_transcribes_and_bills_service_seconds() {
        use crate::pricing::resolve_asr_cost_cny;

        let stream = "qwen-audio-4-asr-streaming";
        let batch = "qwen-audio-4-asr";
        let ts = "2026-12-31T12:00:00+08:00";
        let response = json!({"text": "你好。", "usage": {"duration": 8, "input_tokens": 0, "output_tokens": 0}});
        assert_eq!(extract_aliyun_batch_transcript(&response).unwrap(), "你好。");
        assert!(build_aliyun_batch_url("https://dashscope.aliyuncs.com/compatible-mode/v1", batch).1);
        let body = build_aliyun_batch_payload(batch, "data:audio/wav;base64,AA==", "zh", &[], true);
        assert_eq!(body["parameters"]["format"], "wav");
        assert_eq!(
            detect_ws_protocol(stream, "wss://dashscope.aliyuncs.com/api-ws/v1/realtime"),
            AliyunWsProtocol::FunAsrInference
        );
        let finished = parse_funasr_event(stream, r#"{"header":{"event":"task-finished"},
            "payload":{"usage":{"duration":6,"input_tokens":0,"output_tokens":0}}}"#).unwrap();
        let usage = parse_asr_usage(batch, &response["usage"]).unwrap();
        assert_eq!(resolve_asr_cost_cny(batch, 8_100, ts, Some(&usage)), Some(0.0016));
        assert_eq!(resolve_asr_cost_cny(stream, 8_100, ts, finished.usage.as_ref()), Some(0.0015));
        assert_eq!(resolve_asr_cost_cny(stream, 8_100, ts, None), None);
    }

    #[test]
    fn qwen_audio_31_bills_reported_usage_once() {
        use crate::models::{HistoryEntry, PricingConfig, UserStats};

        let finished = parse_funasr_event("qwen-audio-3.1-asr-flash-message", r#"{"header":{"event":"task-finished"},
            "payload":{"usage":{"input_tokens":80,"output_tokens":16,"total_tokens":96}}}"#).unwrap();
        let entry: HistoryEntry = serde_json::from_value(json!({
            "id": "1", "timestamp": "2026-12-30T12:00:00+08:00", "target_app": "ToSay",
            "asr_provider": "aliyun_realtime", "asr_model": "qwen-audio-3.1-asr-flash-message",
            "asr_usage": finished.usage,
            "audio_duration_ms": 6000, "asr_latency_ms": 100,
            "raw_text": "你好", "polished": false, "final_text": "你好"
        })).unwrap();
        let mut stats = UserStats::default();
        stats.record_entry(&entry, true, &PricingConfig::default());
        assert!((stats.total_estimated_cost_cny - 0.000552).abs() < 1e-10);
    }

    #[test]
    fn detects_aliyun_ws_protocol_and_rewrites_urls() {
        assert_eq!(
            detect_ws_protocol(
                "qwen3-asr-flash-realtime",
                "wss://dashscope.aliyuncs.com/api-ws/v1/realtime"
            ),
            AliyunWsProtocol::QwenRealtime
        );
        assert_eq!(
            detect_ws_protocol(
                "fun-asr-realtime",
                "wss://dashscope.aliyuncs.com/api-ws/v1/realtime"
            ),
            AliyunWsProtocol::FunAsrInference
        );

        let qwen_url = build_qwen_realtime_url(
            "wss://dashscope.aliyuncs.com/api-ws/v1/realtime",
            "qwen3-asr-flash-realtime",
        )
        .unwrap();
        assert_eq!(
            qwen_url,
            "wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=qwen3-asr-flash-realtime"
        );

        let fun_url =
            build_funasr_ws_url("wss://dashscope.aliyuncs.com/api-ws/v1/realtime").unwrap();
        assert_eq!(
            fun_url,
            "wss://dashscope.aliyuncs.com/api-ws/v1/inference"
        );
    }

    #[test]
    fn builds_qwen_session_update_and_funasr_run_task_payloads() {
        let vocab = vec!["Rust".to_string(), "ToSay".to_string(), "Tauri".to_string()];
        let qwen = build_qwen_session_update_payload("zh", &vocab);
        assert_eq!(qwen["type"], "session.update");
        assert_eq!(qwen["session"]["input_audio_format"], "pcm");
        assert_eq!(qwen["session"]["sample_rate"], 16000);
        assert!(qwen["session"]["turn_detection"].is_null());
        assert_eq!(
            qwen["session"]["input_audio_transcription"]["language"],
            "zh"
        );
        assert_eq!(
            qwen["session"]["input_audio_transcription"]["corpus"]["text"],
            "Rust\nToSay\nTauri"
        );

        let fun = build_funasr_run_task_payload("abc123", "fun-asr-realtime", "zh", &[]);
        assert_eq!(fun["header"]["action"], "run-task");
        assert_eq!(fun["payload"]["model"], "fun-asr-realtime");
        assert_eq!(fun["payload"]["parameters"]["sample_rate"], 16000);
        assert!(fun["payload"]["input"].is_object());
    }

    #[test]
    fn parses_batch_responses_for_compatible_and_native_formats() {
        let compat = json!({
            "choices": [{
                "message": { "content": "  你好世界！ " }
            }]
        });
        assert_eq!(extract_aliyun_batch_transcript(&compat).unwrap(), "你好世界！");

        let native = json!({
            "output": {
                "choices": [{
                    "message": {
                        "content": [{ "text": "测试转写" }]
                    }
                }]
            }
        });
        assert_eq!(extract_aliyun_batch_transcript(&native).unwrap(), "测试转写");
    }

    #[test]
    fn handles_qwen_ws_events_and_funasr_events_cleanly() {
        let mut completed = Vec::new();
        let mut text = String::new();
        let mut stash = String::new();
        let mut delta = String::new();

        handle_qwen_server_event(
            r#"{"type":"conversation.item.input_audio_transcription.text","text":"今天","stash":"天气"}"#,
            &mut completed,
            &mut text,
            &mut stash,
            &mut delta,
        )
        .unwrap();
        assert_eq!(
            assemble_qwen_transcript(&completed, &text, &stash, &delta),
            "今天天气"
        );

        handle_qwen_server_event(
            r#"{"type":"conversation.item.input_audio_transcription.completed","transcript":"今天天气真好！"}"#,
            &mut completed,
            &mut text,
            &mut stash,
            &mut delta,
        )
        .unwrap();
        assert_eq!(
            assemble_qwen_transcript(&completed, &text, &stash, &delta),
            "今天天气真好！"
        );

        let err = handle_qwen_server_event(
            r#"{"type":"error","error":{"code":"InvalidApiKey","message":"bad key sk-1234567890abcdef"}}"#,
            &mut completed,
            &mut text,
            &mut stash,
            &mut delta,
        )
        .unwrap_err();
        assert!(matches!(err, AsrError::AuthFailed(_)));

        let fun_ev = parse_funasr_event(
            "fun-asr-realtime",
            r#"{"header":{"event":"result-generated"},"payload":{"output":{"sentence":{"text":"你好世界","sentence_end":true}}}}"#,
        )
        .unwrap();
        assert_eq!(fun_ev.event, "result-generated");
        assert!(fun_ev.sentence_end);
        assert_eq!(fun_ev.sentence_text.as_deref(), Some("你好世界"));

        let fun_err = parse_funasr_event(
            "fun-asr-realtime",
            r#"{"header":{"event":"task-failed","error_code":"InvalidParameter","error_message":"bad rate"}}"#,
        )
        .unwrap_err();
        assert!(matches!(fun_err, AsrError::Protocol(_)));
    }
}
