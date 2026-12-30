use super::AsrError;
use crate::audio::{normalize_soft_voice_pcm16, CapturedAudio};
use crate::models::{AppConfig, AsrProviderKind, AsrResult, ConnectionTestResult};
use std::sync::OnceLock;
use std::time::Instant;
use tinyasr::{Models, Transcription, DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE};
use tokio_util::sync::CancellationToken;

pub const MODEL: &str = "tinyasr-zh-Hans";

fn load_model() -> Result<Models, String> {
    let dir = if cfg!(test) {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tinyasr")
    } else {
        std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("tinyasr")
    };
    let mut model = Models::load_file(dir.join("zh.tzf"), dir.join("silero_vad.onnx"))
        .map_err(|e| format!("无法加载 TinyASR 中文模型，请检查安装是否完整（{e}）"))?;
    model.set_threads(4);
    Ok(model)
}

pub async fn check_model() -> ConnectionTestResult {
    let start = Instant::now();
    let loaded = tokio::task::spawn_blocking(|| load_model().map(|_| ()))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    ConnectionTestResult {
        ok: loaded.is_ok(),
        latency_ms: start.elapsed().as_millis() as u64,
        message: loaded
            .err()
            .unwrap_or_else(|| "TinyASR 中文模型加载成功".into()),
    }
}

pub async fn transcribe(
    audio: &CapturedAudio,
    config: &AppConfig,
    vocabulary: &[String],
    cancel: CancellationToken,
) -> Result<AsrResult, AsrError> {
    static MODEL_CACHE: OnceLock<Result<Models, String>> = OnceLock::new();
    let start = Instant::now();
    let pcm = audio.pcm_s16le.clone();
    let boost = config.audio.soft_voice_boost;
    let pad = config.audio.leading_silence_ms.min(300) as usize * 16;
    let vocab = vocabulary.to_vec();
    tokio::task::spawn_blocking(move || {
        let model = MODEL_CACHE
            .get_or_init(load_model)
            .as_ref()
            .map_err(|e| AsrError::Protocol(e.clone()))?;
        let mut decoder =
            Transcription::new(model, "zh-Hans", DEFAULT_BEAM).map_err(AsrError::Protocol)?;
        let phrases: Vec<_> = vocab.iter().map(String::as_str).collect();
        decoder.set_context_phrases(&phrases, DEFAULT_CONTEXT_SCORE);
        let pcm = if boost {
            normalize_soft_voice_pcm16(&pcm)
        } else {
            pcm
        };
        decoder.push(&vec![0.0; pad]);
        for chunk in pcm.chunks(32_000) {
            if cancel.is_cancelled() {
                return Err(AsrError::Cancelled);
            }
            let samples: Vec<_> = chunk
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| i16::from_le_bytes(*pair) as f32 / 32768.0)
                .collect();
            decoder.push(&samples);
        }
        decoder.finish();
        let mut text = String::new();
        for words in decoder {
            if cancel.is_cancelled() {
                return Err(AsrError::Cancelled);
            }
            for word in words {
                if !word.join && !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&word.text);
            }
        }
        if text.trim().is_empty() {
            return Err(AsrError::EmptyTranscript);
        }
        Ok(AsrResult {
            raw_text: text,
            latency_ms: start.elapsed().as_millis() as u64,
            provider: AsrProviderKind::TinyAsr,
            model: MODEL.into(),
            usage: None,
            fallback_from: None,
        })
    })
    .await
    .map_err(|e| AsrError::Protocol(format!("TinyASR 本地识别失败（{e}）")))?
}
