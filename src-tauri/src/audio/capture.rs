use crate::models::AudioConfig;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, StreamConfig};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::f64::consts::{PI, SQRT_2};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::{mpsc as tokio_mpsc, watch};
use tokio_util::sync::CancellationToken;

/// Target PCM sample rate expected by all ToSay ASR backends (16 kHz).
pub const TARGET_SAMPLE_RATE: u32 = 16_000;
/// Target channel count (mono).
pub const TARGET_CHANNELS: u16 = 1;
/// Bytes per millisecond of 16 kHz / 16-bit / mono PCM (`16 samples/ms * 2 bytes = 32 bytes/ms`).
pub const PCM16_BYTES_PER_MS: usize = (TARGET_SAMPLE_RATE as usize / 1000) * 2;
/// Chunk size for realtime WebSocket streaming: 100 ms of 16 kHz s16le mono = 3,200 bytes.
pub const STREAM_CHUNK_BYTES: usize = PCM16_BYTES_PER_MS * 100;
/// Window size (50 ms at 16 kHz = 800 samples) used to track peak speech RMS without reacting to 1-sample clicks.
const RMS_WINDOW_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize) / 20;
/// Frame size (20 ms at 16 kHz = 320 samples) used for pulse-resistant P90 active speech loudness estimation.
const NORM_FRAME_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize) / 50;
/// Gentle leading cosine fade-in applied to warm pre-roll snapshots to prevent step clicks (10 ms).
const PRE_ROLL_FADE_IN_MS: usize = 10;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("未检测到可用的麦克风输入设备")]
    NoInputDevice,
    #[error("无法读取音频输入设备配置: {0}")]
    DeviceConfig(String),
    #[error("不支持的音频采样格式: {0:?}")]
    UnsupportedSampleFormat(SampleFormat),
    #[error("无法创建音频采集流: {0}")]
    StreamBuild(String),
    #[error("无法启动音频采集流: {0}")]
    StreamPlay(String),
    #[error("音频采集线程启动失败: {0}")]
    ThreadStart(String),
    #[error("录音启动已取消")]
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    TooShort,
    Silent,
}

/// Complete in-memory 16 kHz / 16-bit signed LE / mono PCM recording.
/// Never written to disk.
#[derive(Debug, Clone)]
pub struct CapturedAudio {
    pub pcm_s16le: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub peak_rms: f32,
}

impl CapturedAudio {
    /// Encodes the in-memory PCM buffer into a standard 44-byte RIFF/WAVE PCM container.
    pub fn to_wav_bytes(&self) -> Vec<u8> {
        encode_pcm16_to_wav(&self.pcm_s16le, self.sample_rate, self.channels)
    }

    /// Encodes the in-memory PCM buffer into WAV, optionally applying clip-safe soft-voice
    /// normalization (`normalize_soft_voice_pcm16`).
    pub fn to_wav_bytes_with_boost(&self, soft_voice_boost: bool) -> Vec<u8> {
        self.to_wav_bytes_for_batch(soft_voice_boost, 0)
    }

    /// Encodes the in-memory PCM buffer for batch ASR submission:
    /// 1. Optionally applies pulse-resistant, clip-safe soft-voice gain normalization.
    /// 2. Optionally prepends 16-bit-aligned leading digital silence (`0..=300 ms`) to prevent
    ///    batch ASR VAD from trimming the first consonant.
    pub fn to_wav_bytes_for_batch(&self, soft_voice_boost: bool, leading_silence_ms: u64) -> Vec<u8> {
        let pcm: Cow<'_, [u8]> = if soft_voice_boost {
            Cow::Owned(normalize_soft_voice_pcm16(&self.pcm_s16le))
        } else {
            Cow::Borrowed(self.pcm_s16le.as_slice())
        };

        let pad_ms = leading_silence_ms.min(300) as usize;
        if pad_ms == 0 {
            return encode_pcm16_to_wav(&pcm, self.sample_rate, self.channels);
        }

        let pad_samples = (pad_ms * self.sample_rate as usize) / 1000;
        let pad_bytes = pad_samples * (self.channels.max(1) as usize) * 2;
        let mut padded = Vec::with_capacity(pad_bytes + pcm.len());
        padded.resize(pad_bytes, 0u8);
        padded.extend_from_slice(&pcm);
        encode_pcm16_to_wav(&padded, self.sample_rate, self.channels)
    }
}

#[derive(Debug, Clone)]
pub enum CaptureResult {
    Captured(CapturedAudio),
    IgnoredTooShortOrSilent {
        duration_ms: u64,
        peak_rms: f32,
        reason: IgnoreReason,
    },
}

// ---------------------------------------------------------------------------
// Zero-Lag WarmMicManager (Short-Term Warm Standby + Pre-Roll + First-Frame Gate)
// ---------------------------------------------------------------------------

/// Returned when `WarmMicManager::arm_recording` successfully readies live audio capture.
pub struct ArmedStart {
    pub session: ArmedRecording,
    /// Realtime stream of ~100 ms 16 kHz / s16le / mono PCM byte chunks for WebSocket pre-upload.
    pub pcm_rx: tokio_mpsc::UnboundedReceiver<Vec<u8>>,
    /// Latest normalized perceptual audio level (`0.0..=1.0`) for the mini overlay waveform.
    pub level_rx: watch::Receiver<f32>,
    /// Name of the active WASAPI input device.
    pub device_name: String,
    /// `true` when armed instantaneously from a warm standby stream; `false` on cold start.
    pub was_warm: bool,
    /// Total preparation time in ms before returning to caller.
    pub prepare_ms: u64,
    /// Time in ms waited for the first real WASAPI audio callback frame during cold start (`0` if warm).
    pub waited_first_frame_ms: u64,
}

enum WorkerCmd {
    Arm {
        pre_roll_ms: u64,
        pcm_tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
        level_tx: watch::Sender<f32>,
        reply_tx: std_mpsc::Sender<Result<String, CaptureError>>,
    },
    Stop {
        min_duration_ms: u64,
        silence_rms_threshold: f32,
        retain_idle_secs: u64,
        pre_roll_ms: u64,
        reply_tx: std_mpsc::Sender<CaptureResult>,
    },
    Cancel {
        retain_idle_secs: u64,
        pre_roll_ms: u64,
        ack_tx: std_mpsc::Sender<()>,
    },
    Release,
}

struct ColdReady {
    device_name: String,
    waited_first_frame_ms: u64,
}

struct LiveWorker {
    id: u64,
    control_tx: std_mpsc::Sender<WorkerCmd>,
    thread_handle: std::thread::JoinHandle<()>,
    configured_device: Option<String>,
    stream_errored: Arc<AtomicBool>,
}

type WarmArmPending = (
    u64,
    std_mpsc::Sender<WorkerCmd>,
    std_mpsc::Receiver<Result<String, CaptureError>>,
);

struct ManagerInner {
    worker: Option<LiveWorker>,
    recording_active: bool,
    next_worker_id: u64,
}

/// Manages on-demand and short-term warm standby WASAPI microphone capture (`Send + Sync`).
///
/// - When `retain_mic_idle_secs > 0`, keeps the WASAPI stream hot in a tiny circular pre-roll
///   ring buffer (`pre_roll_ms * 32` bytes) for the configured idle window and auto-releases
///   with zero CPU spin once the idle timer expires.
/// - On cold start, waits up to `wait_first_frame_ms` for the very first WASAPI audio callback
///   frame before signaling readiness so the overlay never prompts the user before audio flows.
#[derive(Clone)]
pub struct WarmMicManager {
    inner: Arc<Mutex<ManagerInner>>,
}

impl Default for WarmMicManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WarmMicManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ManagerInner {
                worker: None,
                recording_active: false,
                next_worker_id: 1,
            })),
        }
    }

    /// Fast-path (<1ms) arming from an already-hot WASAPI warm standby stream.
    /// Returns `None` if a cold WASAPI start is required (or if the warm stream had expired/errored).
    pub fn try_arm_warm(&self, cfg: &AudioConfig) -> Option<ArmedStart> {
        let start_inst = Instant::now();
        let requested_device = normalize_device_pref(cfg.input_device.as_deref());
        let (pcm_tx, pcm_rx) = tokio_mpsc::unbounded_channel();
        let (level_tx, level_rx) = watch::channel(0.0f32);

        let mut stale_worker: Option<LiveWorker> = None;
        let warm_attempt: Option<WarmArmPending> = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(worker) = guard.worker.as_ref() {
                let device_matches = worker.configured_device == requested_device;
                let healthy = !worker.stream_errored.load(Ordering::Relaxed);
                if device_matches && healthy && !guard.recording_active {
                    let (reply_tx, reply_rx) = std_mpsc::channel();
                    let tx = worker.control_tx.clone();
                    let wid = worker.id;
                    if tx
                        .send(WorkerCmd::Arm {
                            pre_roll_ms: cfg.pre_roll_ms.min(300),
                            pcm_tx: pcm_tx.clone(),
                            level_tx: level_tx.clone(),
                            reply_tx,
                        })
                        .is_ok()
                    {
                        guard.recording_active = true;
                        Some((wid, tx, reply_rx))
                    } else {
                        // Worker already exited on idle timeout right before Arm; reap cleanly.
                        stale_worker = guard.worker.take();
                        None
                    }
                } else {
                    stale_worker = guard.worker.take();
                    None
                }
            } else {
                None
            }
        };

        if let Some(old) = stale_worker {
            let _ = old.control_tx.send(WorkerCmd::Release);
            let _ = old.thread_handle.join();
        }

        let (worker_id, control_tx, reply_rx) = warm_attempt?;
        match reply_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(device_name)) => {
                let prepare_ms = start_inst.elapsed().as_millis() as u64;
                tracing::info!(
                    device = %device_name,
                    was_warm = true,
                    prepare_ms,
                    pre_roll_ms = cfg.pre_roll_ms.min(300),
                    "Armed recording instantaneously from warm standby"
                );
                Some(ArmedStart {
                    session: ArmedRecording {
                        manager: self.clone(),
                        worker_id,
                        control_tx: Some(control_tx),
                        device_name: device_name.clone(),
                        fallback_retain_secs: cfg.retain_mic_idle_secs.min(600),
                        fallback_pre_roll_ms: cfg.pre_roll_ms.min(300),
                    },
                    pcm_rx,
                    level_rx,
                    device_name,
                    was_warm: true,
                    prepare_ms,
                    waited_first_frame_ms: 0,
                })
            }
            Ok(Err(_)) | Err(_) => {
                // Warm stream died or raced idle exit; reap and let caller fall through to cold start.
                let dead = {
                    let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.worker.as_ref().map(|w| w.id) == Some(worker_id) {
                        guard.recording_active = false;
                        guard.worker.take()
                    } else {
                        None
                    }
                };
                if let Some(w) = dead {
                    let _ = w.control_tx.send(WorkerCmd::Release);
                    let _ = w.thread_handle.join();
                }
                None
            }
        }
    }

    /// Cold-starts a fresh WASAPI worker and waits up to `cfg.wait_first_frame_ms` for the first frame.
    /// Respects `cancel` promptly during both first-frame wait and worker registration without touching
    /// any subsequently started session's worker.
    pub fn arm_cold_cancellable(
        &self,
        cfg: &AudioConfig,
        cancel: &CancellationToken,
    ) -> Result<ArmedStart, CaptureError> {
        if cancel.is_cancelled() {
            return Err(CaptureError::Cancelled);
        }

        let start_inst = Instant::now();
        let requested_device = normalize_device_pref(cfg.input_device.as_deref());
        let (cold_pcm_tx, cold_pcm_rx) = tokio_mpsc::unbounded_channel();
        let (cold_level_tx, cold_level_rx) = watch::channel(0.0f32);
        let (control_tx, control_rx) = std_mpsc::channel::<WorkerCmd>();
        let (ready_tx, ready_rx) = std_mpsc::channel::<Result<ColdReady, CaptureError>>();
        let stream_errored = Arc::new(AtomicBool::new(false));
        let worker_errored = Arc::clone(&stream_errored);
        let cfg_clone = cfg.clone();
        let worker_cancel = cancel.clone();

        let thread_handle = std::thread::Builder::new()
            .name("tosay-wasapi-worker".to_string())
            .spawn(move || {
                run_warm_worker_thread(
                    cfg_clone,
                    cold_pcm_tx,
                    cold_level_tx,
                    control_rx,
                    ready_tx,
                    worker_errored,
                    worker_cancel,
                );
            })
            .map_err(|e| CaptureError::ThreadStart(e.to_string()))?;

        let cold_ready = match ready_rx.recv() {
            Ok(Ok(info)) => info,
            Ok(Err(err)) => {
                let _ = thread_handle.join();
                return Err(err);
            }
            Err(err) => {
                let _ = thread_handle.join();
                return Err(CaptureError::ThreadStart(err.to_string()));
            }
        };

        let tx_for_session = control_tx.clone();
        let (worker_id, prev_worker) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if cancel.is_cancelled() {
                drop(guard);
                let _ = control_tx.send(WorkerCmd::Release);
                let _ = thread_handle.join();
                return Err(CaptureError::Cancelled);
            }
            let wid = guard.next_worker_id;
            guard.next_worker_id = guard.next_worker_id.saturating_add(1);
            guard.recording_active = true;
            let prev = guard.worker.replace(LiveWorker {
                id: wid,
                control_tx,
                thread_handle,
                configured_device: requested_device,
                stream_errored,
            });
            (wid, prev)
        };
        if let Some(old) = prev_worker {
            let _ = old.control_tx.send(WorkerCmd::Release);
            let _ = old.thread_handle.join();
        }

        let prepare_ms = start_inst.elapsed().as_millis() as u64;
        tracing::info!(
            device = %cold_ready.device_name,
            was_warm = false,
            prepare_ms,
            waited_first_frame_ms = cold_ready.waited_first_frame_ms,
            "Armed recording via cold WASAPI start"
        );

        Ok(ArmedStart {
            session: ArmedRecording {
                manager: self.clone(),
                worker_id,
                control_tx: Some(tx_for_session),
                device_name: cold_ready.device_name.clone(),
                fallback_retain_secs: cfg.retain_mic_idle_secs.min(600),
                fallback_pre_roll_ms: cfg.pre_roll_ms.min(300),
            },
            pcm_rx: cold_pcm_rx,
            level_rx: cold_level_rx,
            device_name: cold_ready.device_name,
            was_warm: false,
            prepare_ms,
            waited_first_frame_ms: cold_ready.waited_first_frame_ms,
        })
    }

    /// Arms audio capture, using the live warm standby stream if healthy and matching `cfg.input_device`,
    /// otherwise cold-starting WASAPI and waiting up to `cfg.wait_first_frame_ms` for the first frame.
    pub fn arm_recording(&self, cfg: &AudioConfig) -> Result<ArmedStart, CaptureError> {
        if let Some(warm) = self.try_arm_warm(cfg) {
            return Ok(warm);
        }
        self.arm_cold_cancellable(cfg, &CancellationToken::new())
    }

    /// Immediately drops any idle warm standby WASAPI stream (no-op while a recording is active).
    /// Call when `input_device` changes or `retain_mic_idle_secs` is set to `0`.
    pub fn release_if_warm(&self) {
        let to_drop = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.recording_active {
                None
            } else {
                guard.worker.take()
            }
        };
        if let Some(worker) = to_drop {
            let _ = worker.control_tx.send(WorkerCmd::Release);
            let _ = worker.thread_handle.join();
            tracing::info!("Released idle warm WASAPI stream on request");
        }
    }

    /// Shuts down any live worker and guarantees WASAPI microphone handle release on daemon exit.
    pub fn shutdown(&self) {
        let to_drop = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.recording_active = false;
            guard.worker.take()
        };
        if let Some(worker) = to_drop {
            let _ = worker.control_tx.send(WorkerCmd::Release);
            let _ = worker.thread_handle.join();
        }
    }

    /// Returns `true` when an idle warm standby worker is currently alive (useful for tests/diagnostics).
    pub fn has_warm_standby(&self) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.worker.is_some() && !guard.recording_active
    }

    fn finish_recording_slot(&self, worker_id: u64, reap_worker: bool) {
        let to_join = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.worker.as_ref().map(|w| w.id) != Some(worker_id) {
                return;
            }
            guard.recording_active = false;
            if reap_worker {
                guard.worker.take()
            } else {
                None
            }
        };
        if let Some(worker) = to_join {
            let _ = worker.thread_handle.join();
        }
    }
}

/// Active recording handle acquired from `WarmMicManager::arm_recording`.
///
/// Stopping or cancelling transitions back to Warm Standby when `cfg.retain_mic_idle_secs > 0`,
/// or immediately releases the WASAPI mic stream when `cfg.retain_mic_idle_secs == 0`.
pub struct ArmedRecording {
    manager: WarmMicManager,
    worker_id: u64,
    control_tx: Option<std_mpsc::Sender<WorkerCmd>>,
    device_name: String,
    fallback_retain_secs: u64,
    fallback_pre_roll_ms: u64,
}

impl ArmedRecording {
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// Finalizes the recording and transitions into Warm Standby (if `retain_mic_idle_secs > 0`)
    /// or immediately releases the WASAPI stream (if `retain_mic_idle_secs == 0`).
    pub fn stop(mut self, cfg: &AudioConfig) -> CaptureResult {
        let retain_secs = cfg.retain_mic_idle_secs.min(600);
        let pre_roll_ms = cfg.pre_roll_ms.min(300);
        let (reply_tx, reply_rx) = std_mpsc::channel();
        if let Some(tx) = self.control_tx.take() {
            let _ = tx.send(WorkerCmd::Stop {
                min_duration_ms: cfg.min_duration_ms,
                silence_rms_threshold: cfg.silence_rms_threshold,
                retain_idle_secs: retain_secs,
                pre_roll_ms,
                reply_tx,
            });
        }
        let result = reply_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or(CaptureResult::IgnoredTooShortOrSilent {
                duration_ms: 0,
                peak_rms: 0.0,
                reason: IgnoreReason::TooShort,
            });
        self.manager
            .finish_recording_slot(self.worker_id, retain_secs == 0);
        result
    }

    /// Cancels the recording, discards audio, and returns to Warm Standby (if `retain_mic_idle_secs > 0`)
    /// or immediately releases the WASAPI stream (if `retain_mic_idle_secs == 0`).
    pub fn cancel(mut self, cfg: &AudioConfig) {
        let retain_secs = cfg.retain_mic_idle_secs.min(600);
        let pre_roll_ms = cfg.pre_roll_ms.min(300);
        let (ack_tx, ack_rx) = std_mpsc::channel();
        if let Some(tx) = self.control_tx.take() {
            let _ = tx.send(WorkerCmd::Cancel {
                retain_idle_secs: retain_secs,
                pre_roll_ms,
                ack_tx,
            });
        }
        let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        self.manager
            .finish_recording_slot(self.worker_id, retain_secs == 0);
    }
}

impl Drop for ArmedRecording {
    fn drop(&mut self) {
        if let Some(tx) = self.control_tx.take() {
            let (ack_tx, ack_rx) = std_mpsc::channel();
            let _ = tx.send(WorkerCmd::Cancel {
                retain_idle_secs: self.fallback_retain_secs,
                pre_roll_ms: self.fallback_pre_roll_ms,
                ack_tx,
            });
            let _ = ack_rx.recv_timeout(Duration::from_secs(1));
            self.manager
                .finish_recording_slot(self.worker_id, self.fallback_retain_secs == 0);
        }
    }
}

fn normalize_device_pref(opt: Option<&str>) -> Option<String> {
    opt.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

/// Circular byte ring buffer storing the last `max_bytes` (even, 16-bit aligned) of 16 kHz PCM
/// during Warm Standby with zero steady-state reallocations.
#[derive(Debug)]
pub struct PreRollRingBuffer {
    buf: VecDeque<u8>,
    max_bytes: usize,
}

impl PreRollRingBuffer {
    pub fn new(pre_roll_ms: u64) -> Self {
        let max_bytes = pre_roll_ms.min(300) as usize * PCM16_BYTES_PER_MS;
        Self {
            buf: VecDeque::with_capacity(max_bytes + STREAM_CHUNK_BYTES),
            max_bytes,
        }
    }

    pub fn push_samples(&mut self, samples_16k: &[i16]) {
        if self.max_bytes == 0 || samples_16k.is_empty() {
            return;
        }
        for &s in samples_16k {
            let bytes = s.to_le_bytes();
            self.buf.push_back(bytes[0]);
            self.buf.push_back(bytes[1]);
        }
        if self.buf.len() > self.max_bytes {
            let mut excess = self.buf.len() - self.max_bytes;
            // Keep 16-bit sample alignment strictly even.
            if excess & 1 == 1 {
                excess += 1;
            }
            let drop_n = excess.min(self.buf.len());
            self.buf.drain(..drop_n);
        }
    }

    /// Snapshots up to the last `requested_ms` milliseconds of pre-roll PCM and applies a
    /// gentle 10 ms cosine fade-in at the very beginning to prevent step clicks.
    pub fn take_snapshot_with_fade(&mut self, requested_ms: u64) -> Vec<u8> {
        let want_bytes = requested_ms.min(300) as usize * PCM16_BYTES_PER_MS;
        if want_bytes == 0 || self.buf.is_empty() {
            self.buf.clear();
            return Vec::new();
        }
        let available = self.buf.len() & !1;
        let take_len = available.min(want_bytes) & !1;
        let skip = available.saturating_sub(take_len);
        let mut out = Vec::with_capacity(take_len);
        out.extend(self.buf.iter().skip(skip).take(take_len).copied());
        self.buf.clear();
        apply_leading_cosine_fade_in(&mut out, PRE_ROLL_FADE_IN_MS);
        out
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

/// Applies a gentle raised-cosine fade-in over the first `fade_ms` milliseconds of 16 kHz s16le PCM.
pub fn apply_leading_cosine_fade_in(pcm_s16le: &mut [u8], fade_ms: usize) {
    let fade_samples = fade_ms * (TARGET_SAMPLE_RATE as usize / 1000);
    if fade_samples == 0 {
        return;
    }
    let (pairs, _) = pcm_s16le.as_chunks_mut::<2>();
    let n = pairs.len().min(fade_samples);
    for (i, pair) in pairs.iter_mut().take(n).enumerate() {
        let gain = 0.5 * (1.0 - (PI * i as f64 / n as f64).cos());
        let s = i16::from_le_bytes(*pair) as f64;
        let scaled = (s * gain).round().clamp(i16::MIN as f64, i16::MAX as f64) as i16;
        *pair = scaled.to_le_bytes();
    }
}

struct ActiveRecordingBuffer {
    full_pcm: Vec<u8>,
    pending_chunk: Vec<u8>,
    pcm_tx: Option<tokio_mpsc::UnboundedSender<Vec<u8>>>,
    level_tx: watch::Sender<f32>,
    window_sum_sq: f64,
    window_samples: usize,
    total_sum_sq: f64,
    total_samples: usize,
    peak_window_rms: f32,
    smoothed_level: f32,
}

impl ActiveRecordingBuffer {
    fn new(
        pcm_tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
        level_tx: watch::Sender<f32>,
    ) -> Self {
        Self {
            full_pcm: Vec::with_capacity(TARGET_SAMPLE_RATE as usize * 2 * 10),
            pending_chunk: Vec::with_capacity(STREAM_CHUNK_BYTES * 2),
            pcm_tx: Some(pcm_tx),
            level_tx,
            window_sum_sq: 0.0,
            window_samples: 0,
            total_sum_sq: 0.0,
            total_samples: 0,
            peak_window_rms: 0.0,
            smoothed_level: 0.0,
        }
    }

    fn seed_from_pcm_bytes(&mut self, pcm_s16le: &[u8]) {
        if pcm_s16le.is_empty() {
            return;
        }
        let samples: Vec<i16> = pcm_s16le
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| i16::from_le_bytes(*p))
            .collect();
        self.ingest_samples(&samples);
    }

    fn ingest_samples(&mut self, samples_16k: &[i16]) {
        if samples_16k.is_empty() {
            return;
        }

        for &s in samples_16k {
            let norm = (s as f64) / 32768.0;
            let sq = norm * norm;
            self.window_sum_sq += sq;
            self.window_samples += 1;
            self.total_sum_sq += sq;
            self.total_samples += 1;

            if self.window_samples >= RMS_WINDOW_SAMPLES {
                let rms = (self.window_sum_sq / self.window_samples as f64).sqrt() as f32;
                if rms > self.peak_window_rms {
                    self.peak_window_rms = rms;
                }
                let display = rms_to_display_level(rms);
                self.smoothed_level = if display > self.smoothed_level {
                    self.smoothed_level * 0.25 + display * 0.75
                } else {
                    self.smoothed_level * 0.65 + display * 0.35
                };
                let _ = self.level_tx.send(self.smoothed_level);

                self.window_sum_sq = 0.0;
                self.window_samples = 0;
            }

            let bytes = s.to_le_bytes();
            self.full_pcm.extend_from_slice(&bytes);
            self.pending_chunk.extend_from_slice(&bytes);
        }

        while self.pending_chunk.len() >= STREAM_CHUNK_BYTES {
            let chunk: Vec<u8> = self.pending_chunk.drain(..STREAM_CHUNK_BYTES).collect();
            if let Some(tx) = &self.pcm_tx {
                let _ = tx.send(chunk);
            }
        }
    }

    fn finalize(mut self, min_duration_ms: u64, silence_rms_threshold: f32) -> CaptureResult {
        if !self.pending_chunk.is_empty() {
            let tail = std::mem::take(&mut self.pending_chunk);
            if let Some(tx) = &self.pcm_tx {
                let _ = tx.send(tail);
            }
        }
        // Drop sender explicitly so realtime ASR consumer receives EOF immediately!
        self.pcm_tx = None;
        let _ = self.level_tx.send(0.0);

        if self.window_samples > 0 {
            let tail_rms = (self.window_sum_sq / self.window_samples as f64).sqrt() as f32;
            self.peak_window_rms = self.peak_window_rms.max(tail_rms);
        }

        let duration_ms = ((self.total_samples as u64) * 1000) / TARGET_SAMPLE_RATE as u64;
        let overall_rms = if self.total_samples > 0 {
            (self.total_sum_sq / self.total_samples as f64).sqrt() as f32
        } else {
            0.0
        };
        let peak_rms = if self.peak_window_rms > 0.0 {
            self.peak_window_rms
        } else {
            overall_rms
        };

        evaluate_capture_guard(
            self.full_pcm,
            duration_ms,
            peak_rms,
            min_duration_ms,
            silence_rms_threshold,
        )
    }

    fn abort(mut self) {
        self.pcm_tx = None;
        let _ = self.level_tx.send(0.0);
    }
}

enum EngineMode {
    WarmStandby(PreRollRingBuffer),
    Recording(ActiveRecordingBuffer),
}

struct WarmEngineState {
    resampler: StreamingResampler,
    first_frame_tx: Option<std_mpsc::Sender<()>>,
    mode: EngineMode,
}

impl WarmEngineState {
    fn new_recording(
        src_rate: u32,
        src_channels: u16,
        pcm_tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
        level_tx: watch::Sender<f32>,
        first_frame_tx: Option<std_mpsc::Sender<()>>,
    ) -> Self {
        Self {
            resampler: StreamingResampler::new(src_rate, src_channels),
            first_frame_tx,
            mode: EngineMode::Recording(ActiveRecordingBuffer::new(pcm_tx, level_tx)),
        }
    }

    fn push_f32_interleaved(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        if let Some(tx) = self.first_frame_tx.take() {
            let _ = tx.send(());
        }
        let mut out_i16 = Vec::new();
        self.resampler.process_interleaved(samples, &mut out_i16);
        if out_i16.is_empty() {
            return;
        }
        match &mut self.mode {
            EngineMode::WarmStandby(ring) => ring.push_samples(&out_i16),
            EngineMode::Recording(buf) => buf.ingest_samples(&out_i16),
        }
    }
}

fn run_warm_worker_thread(
    cfg: AudioConfig,
    pcm_tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
    level_tx: watch::Sender<f32>,
    control_rx: std_mpsc::Receiver<WorkerCmd>,
    ready_tx: std_mpsc::Sender<Result<ColdReady, CaptureError>>,
    stream_errored: Arc<AtomicBool>,
    cancel: CancellationToken,
) {
    if cancel.is_cancelled() {
        let _ = ready_tx.send(Err(CaptureError::Cancelled));
        return;
    }

    let (device, device_name) = match resolve_input_device(cfg.input_device.as_deref()) {
        Ok(d) => d,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let supported_cfg = match device.default_input_config() {
        Ok(c) => c,
        Err(err) => {
            let _ = ready_tx.send(Err(CaptureError::DeviceConfig(err.to_string())));
            return;
        }
    };

    let sample_format = supported_cfg.sample_format();
    let stream_cfg: StreamConfig = supported_cfg.into();
    let src_rate = stream_cfg.sample_rate.0;
    let src_channels = stream_cfg.channels;

    let wait_first_ms = cfg.wait_first_frame_ms.min(1_500);
    let (ff_tx, ff_rx) = if wait_first_ms > 0 {
        let (t, r) = std_mpsc::channel();
        (Some(t), Some(r))
    } else {
        (None, None)
    };

    let engine = Arc::new(Mutex::new(WarmEngineState::new_recording(
        src_rate,
        src_channels,
        pcm_tx,
        level_tx,
        ff_tx,
    )));

    let err_flag = Arc::clone(&stream_errored);
    let err_fn = move |err: cpal::StreamError| {
        err_flag.store(true, Ordering::Relaxed);
        tracing::warn!("WASAPI capture stream error: {err}");
    };

    let stream = match build_typed_warm_stream(
        &device,
        &stream_cfg,
        sample_format,
        Arc::clone(&engine),
        err_fn,
    ) {
        Ok(s) => s,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    if let Err(err) = stream.play() {
        drop(stream);
        let _ = ready_tx.send(Err(CaptureError::StreamPlay(err.to_string())));
        return;
    }

    // Cold-start readiness gate: wait until first real WASAPI audio frame arrives
    // (capped at wait_first_frame_ms), waking every 15ms to honor Esc/stop cancellation immediately.
    let waited_first_frame_ms = if let Some(rx) = ff_rx {
        let wait_start = Instant::now();
        let deadline = wait_start + Duration::from_millis(wait_first_ms);
        loop {
            if cancel.is_cancelled() {
                drop(stream);
                let _ = ready_tx.send(Err(CaptureError::Cancelled));
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining.min(Duration::from_millis(15))) {
                Ok(()) | Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        wait_start.elapsed().as_millis() as u64
    } else {
        0
    };

    if cancel.is_cancelled() {
        drop(stream);
        let _ = ready_tx.send(Err(CaptureError::Cancelled));
        return;
    }

    if ready_tx
        .send(Ok(ColdReady {
            device_name: device_name.clone(),
            waited_first_frame_ms,
        }))
        .is_err()
    {
        drop(stream);
        return;
    }

    // Main worker loop: switches between Recording (blocking recv) and WarmStandby (recv_timeout).
    let mut idle_deadline: Option<(Instant, u64)> = None;

    loop {
        let next_cmd = match idle_deadline {
            None => match control_rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            },
            Some((deadline, retain_secs)) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    tracing::info!("Released idle warm WASAPI stream after {}s", retain_secs);
                    break;
                }
                match control_rx.recv_timeout(remaining) {
                    Ok(cmd) => cmd,
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {
                        tracing::info!("Released idle warm WASAPI stream after {}s", retain_secs);
                        break;
                    }
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        };

        match next_cmd {
            WorkerCmd::Arm {
                pre_roll_ms,
                pcm_tx,
                level_tx,
                reply_tx,
            } => {
                if stream_errored.load(Ordering::Relaxed) {
                    let _ = reply_tx.send(Err(CaptureError::StreamPlay(
                        "WASAPI stream invalidated during standby".to_string(),
                    )));
                    break;
                }
                let mut guard = engine.lock().unwrap_or_else(|e| e.into_inner());
                let seed_pcm = match &mut guard.mode {
                    EngineMode::WarmStandby(ring) => ring.take_snapshot_with_fade(pre_roll_ms),
                    EngineMode::Recording(_) => Vec::new(),
                };
                let mut active = ActiveRecordingBuffer::new(pcm_tx, level_tx);
                active.seed_from_pcm_bytes(&seed_pcm);
                guard.mode = EngineMode::Recording(active);
                drop(guard);

                idle_deadline = None;
                let _ = reply_tx.send(Ok(device_name.clone()));
            }
            WorkerCmd::Stop {
                min_duration_ms,
                silence_rms_threshold,
                retain_idle_secs,
                pre_roll_ms,
                reply_tx,
            } => {
                let keep_warm = retain_idle_secs > 0 && !stream_errored.load(Ordering::Relaxed);
                let result = {
                    let mut guard = engine.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = std::mem::replace(
                        &mut guard.mode,
                        EngineMode::WarmStandby(PreRollRingBuffer::new(if keep_warm {
                            pre_roll_ms
                        } else {
                            0
                        })),
                    );
                    match prev {
                        EngineMode::Recording(buf) => {
                            buf.finalize(min_duration_ms, silence_rms_threshold)
                        }
                        EngineMode::WarmStandby(_) => CaptureResult::IgnoredTooShortOrSilent {
                            duration_ms: 0,
                            peak_rms: 0.0,
                            reason: IgnoreReason::TooShort,
                        },
                    }
                };

                if keep_warm {
                    idle_deadline = Some((
                        Instant::now() + Duration::from_secs(retain_idle_secs),
                        retain_idle_secs,
                    ));
                    let _ = reply_tx.send(result);
                } else {
                    // Drop stream BEFORE replying so WASAPI releases the mic handle synchronously.
                    drop(stream);
                    let _ = reply_tx.send(result);
                    return;
                }
            }
            WorkerCmd::Cancel {
                retain_idle_secs,
                pre_roll_ms,
                ack_tx,
            } => {
                let keep_warm = retain_idle_secs > 0 && !stream_errored.load(Ordering::Relaxed);
                {
                    let mut guard = engine.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = std::mem::replace(
                        &mut guard.mode,
                        EngineMode::WarmStandby(PreRollRingBuffer::new(if keep_warm {
                            pre_roll_ms
                        } else {
                            0
                        })),
                    );
                    if let EngineMode::Recording(buf) = prev {
                        buf.abort();
                    }
                }
                if keep_warm {
                    idle_deadline = Some((
                        Instant::now() + Duration::from_secs(retain_idle_secs),
                        retain_idle_secs,
                    ));
                    let _ = ack_tx.send(());
                } else {
                    drop(stream);
                    let _ = ack_tx.send(());
                    return;
                }
            }
            WorkerCmd::Release => {
                let mut guard = engine.lock().unwrap_or_else(|e| e.into_inner());
                let prev = std::mem::replace(
                    &mut guard.mode,
                    EngineMode::WarmStandby(PreRollRingBuffer::new(0)),
                );
                if let EngineMode::Recording(buf) = prev {
                    buf.abort();
                }
                drop(guard);
                break;
            }
        }
    }

    drop(stream);
}

fn build_typed_warm_stream<E>(
    device: &Device,
    stream_cfg: &StreamConfig,
    format: SampleFormat,
    engine: Arc<Mutex<WarmEngineState>>,
    err_fn: E,
) -> Result<cpal::Stream, CaptureError>
where
    E: FnMut(cpal::StreamError) + Send + 'static,
{
    let map_err = |e: cpal::BuildStreamError| CaptureError::StreamBuild(e.to_string());

    match format {
        SampleFormat::F32 => device
            .build_input_stream(
                stream_cfg,
                move |data: &[f32], _| {
                    if let Ok(mut guard) = engine.lock() {
                        guard.push_f32_interleaved(data);
                    }
                },
                err_fn,
                None,
            )
            .map_err(map_err),
        SampleFormat::I16 => device
            .build_input_stream(
                stream_cfg,
                move |data: &[i16], _| {
                    let converted: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    if let Ok(mut guard) = engine.lock() {
                        guard.push_f32_interleaved(&converted);
                    }
                },
                err_fn,
                None,
            )
            .map_err(map_err),
        SampleFormat::U16 => device
            .build_input_stream(
                stream_cfg,
                move |data: &[u16], _| {
                    let converted: Vec<f32> = data
                        .iter()
                        .map(|&s| (s as f32 - 32768.0) / 32768.0)
                        .collect();
                    if let Ok(mut guard) = engine.lock() {
                        guard.push_f32_interleaved(&converted);
                    }
                },
                err_fn,
                None,
            )
            .map_err(map_err),
        SampleFormat::I32 => device
            .build_input_stream(
                stream_cfg,
                move |data: &[i32], _| {
                    let converted: Vec<f32> =
                        data.iter().map(|&s| (s as f64 / 2147483648.0) as f32).collect();
                    if let Ok(mut guard) = engine.lock() {
                        guard.push_f32_interleaved(&converted);
                    }
                },
                err_fn,
                None,
            )
            .map_err(map_err),
        SampleFormat::F64 => device
            .build_input_stream(
                stream_cfg,
                move |data: &[f64], _| {
                    let converted: Vec<f32> = data.iter().map(|&s| s as f32).collect();
                    if let Ok(mut guard) = engine.lock() {
                        guard.push_f32_interleaved(&converted);
                    }
                },
                err_fn,
                None,
            )
            .map_err(map_err),
        SampleFormat::I8 => device
            .build_input_stream(
                stream_cfg,
                move |data: &[i8], _| {
                    let converted: Vec<f32> = data.iter().map(|&s| s as f32 / 128.0).collect();
                    if let Ok(mut guard) = engine.lock() {
                        guard.push_f32_interleaved(&converted);
                    }
                },
                err_fn,
                None,
            )
            .map_err(map_err),
        SampleFormat::U8 => device
            .build_input_stream(
                stream_cfg,
                move |data: &[u8], _| {
                    let converted: Vec<f32> =
                        data.iter().map(|&s| (s as f32 - 128.0) / 128.0).collect();
                    if let Ok(mut guard) = engine.lock() {
                        guard.push_f32_interleaved(&converted);
                    }
                },
                err_fn,
                None,
            )
            .map_err(map_err),
        other => Err(CaptureError::UnsupportedSampleFormat(other)),
    }
}

// ---------------------------------------------------------------------------
// Legacy One-Shot On-Demand Capture API (kept compatible for callers & tests)
// ---------------------------------------------------------------------------

/// Bundle returned when starting a legacy one-shot on-demand WASAPI recording session.
pub struct CaptureStart {
    pub session: CaptureSession,
    pub pcm_rx: tokio_mpsc::UnboundedReceiver<Vec<u8>>,
    pub level_rx: watch::Receiver<f32>,
}

/// Handle to a one-shot on-demand WASAPI capture session (`retain_mic_idle_secs = 0`).
pub struct CaptureSession {
    inner: ArmedRecording,
    config: AudioConfig,
}

impl CaptureSession {
    pub fn device_name(&self) -> &str {
        self.inner.device_name()
    }

    pub fn stop(self) -> CaptureResult {
        let mut cfg = self.config;
        cfg.retain_mic_idle_secs = 0;
        self.inner.stop(&cfg)
    }

    pub fn cancel(self) {
        let mut cfg = self.config;
        cfg.retain_mic_idle_secs = 0;
        self.inner.cancel(&cfg);
    }
}

/// Opens the configured (or default) WASAPI input device on demand for a single one-shot recording.
pub fn start_capture(config: &AudioConfig) -> Result<CaptureStart, CaptureError> {
    let mut one_shot_cfg = config.clone();
    one_shot_cfg.retain_mic_idle_secs = 0;
    let mgr = WarmMicManager::new();
    let armed = mgr.arm_recording(&one_shot_cfg)?;
    Ok(CaptureStart {
        session: CaptureSession {
            inner: armed.session,
            config: one_shot_cfg,
        },
        pcm_rx: armed.pcm_rx,
        level_rx: armed.level_rx,
    })
}

/// Lists all currently available Windows audio input device names.
/// Re-enumerates fresh on every call so newly plugged headsets appear immediately.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    let default_name = host.default_input_device().and_then(|d| d.name().ok());

    if let Ok(devices) = host.input_devices() {
        for device in devices {
            if let Ok(name) = device.name() {
                let trimmed = name.trim().to_string();
                if !trimmed.is_empty() && !names.contains(&trimmed) {
                    names.push(trimmed);
                }
            }
        }
    }

    // Put the active system default device first for cleaner UI display.
    if let Some(def) = default_name {
        if let Some(pos) = names.iter().position(|n| n == &def) {
            let item = names.remove(pos);
            names.insert(0, item);
        }
    }

    names
}

fn resolve_input_device(preferred: Option<&str>) -> Result<(Device, String), CaptureError> {
    let host = cpal::default_host();

    if let Some(wanted) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(devices) = host.input_devices() {
            let mut partial_match = None;
            for dev in devices {
                if let Ok(name) = dev.name() {
                    if name.eq_ignore_ascii_case(wanted) {
                        return Ok((dev, name));
                    }
                    if partial_match.is_none()
                        && name.to_lowercase().contains(&wanted.to_lowercase())
                    {
                        partial_match = Some((dev, name));
                    }
                }
            }
            if let Some(found) = partial_match {
                return Ok(found);
            }
            tracing::warn!(
                preferred_device = wanted,
                "Configured input device not found; falling back to system default"
            );
        }
    }

    let device = host
        .default_input_device()
        .ok_or(CaptureError::NoInputDevice)?;
    let name = device
        .name()
        .unwrap_or_else(|_| "Default Input Device".to_string());
    Ok((device, name))
}

/// Evaluates minimum-duration and silence RMS guards to avoid wasting API tokens on accidental taps.
pub fn evaluate_capture_guard(
    pcm_s16le: Vec<u8>,
    duration_ms: u64,
    peak_rms: f32,
    min_duration_ms: u64,
    silence_rms_threshold: f32,
) -> CaptureResult {
    if duration_ms < min_duration_ms || pcm_s16le.is_empty() {
        return CaptureResult::IgnoredTooShortOrSilent {
            duration_ms,
            peak_rms,
            reason: IgnoreReason::TooShort,
        };
    }
    if peak_rms < silence_rms_threshold {
        return CaptureResult::IgnoredTooShortOrSilent {
            duration_ms,
            peak_rms,
            reason: IgnoreReason::Silent,
        };
    }
    CaptureResult::Captured(CapturedAudio {
        pcm_s16le,
        sample_rate: TARGET_SAMPLE_RATE,
        channels: TARGET_CHANNELS,
        duration_ms,
        peak_rms,
    })
}

/// Maps raw RMS (`0.0..=1.0`) onto a visually responsive perceptual meter (`0.0..=1.0`).
pub fn rms_to_display_level(rms: f32) -> f32 {
    if rms <= 0.002 {
        return 0.0;
    }
    ((rms / 0.16).clamp(0.0, 1.0)).powf(0.6)
}

/// Computes root-mean-square amplitude (`0.0..=1.0`) of 16-bit signed PCM samples.
pub fn compute_pcm16_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let n = s as f64 / 32768.0;
            n * n
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Stateful streaming anti-aliased resampler converting arbitrary interleaved `f32` audio
/// into 16 kHz mono `i16` PCM across continuous audio callbacks without boundary clicks.
pub struct StreamingResampler {
    src_rate: u32,
    src_channels: usize,
    step: f64,
    src_pos: f64,
    prev_sample: f32,
    has_prev: bool,
    lpf: Option<BiquadLowPass>,
}

impl StreamingResampler {
    pub fn new(src_rate: u32, src_channels: u16) -> Self {
        let safe_rate = src_rate.max(1);
        let safe_channels = src_channels.max(1) as usize;
        let step = safe_rate as f64 / TARGET_SAMPLE_RATE as f64;
        // Apply 2nd-order Butterworth LPF at 7.2 kHz when downsampling to prevent aliasing above 8 kHz Nyquist.
        let lpf = if safe_rate > TARGET_SAMPLE_RATE {
            Some(BiquadLowPass::butterworth(safe_rate as f64, 7_200.0))
        } else {
            None
        };
        Self {
            src_rate: safe_rate,
            src_channels: safe_channels,
            step,
            src_pos: 0.0,
            prev_sample: 0.0,
            has_prev: false,
            lpf,
        }
    }

    pub fn process_interleaved(&mut self, interleaved: &[f32], out: &mut Vec<i16>) {
        if interleaved.is_empty() {
            return;
        }
        let frame_count = interleaved.len() / self.src_channels;
        if frame_count == 0 {
            return;
        }

        // Fold multi-channel frames down to mono and optionally apply anti-aliasing LPF.
        let mut mono = Vec::with_capacity(frame_count);
        for frame in interleaved.chunks_exact(self.src_channels) {
            let sum: f32 = frame.iter().copied().sum();
            let mut sample = sum / (self.src_channels as f32);
            if let Some(lpf) = &mut self.lpf {
                sample = lpf.process(sample);
            }
            mono.push(sample);
        }

        // Fast bit-exact path when device is already natively 16 kHz.
        if self.src_rate == TARGET_SAMPLE_RATE {
            out.reserve(mono.len());
            for s in mono {
                out.push(f32_to_i16(s));
            }
            return;
        }

        // Continuous fractional linear interpolation using previous chunk's last sample.
        let mut buf = Vec::with_capacity(mono.len() + 1);
        if self.has_prev {
            buf.push(self.prev_sample);
        } else {
            buf.push(mono[0]);
            self.has_prev = true;
            // First sample aligns at index 1.0 in `buf` (corresponding to `mono[0]`).
            self.src_pos = 1.0;
        }
        buf.extend_from_slice(&mono);

        let max_pos = (buf.len() - 1) as f64;
        while self.src_pos <= max_pos {
            let idx = self.src_pos.floor() as usize;
            let frac = (self.src_pos - idx as f64) as f32;
            let s0 = buf[idx];
            let s1 = if idx + 1 < buf.len() {
                buf[idx + 1]
            } else {
                s0
            };
            let interpolated = s0 + (s1 - s0) * frac;
            out.push(f32_to_i16(interpolated));
            self.src_pos += self.step;
        }

        // Shift fractional cursor relative to the next chunk's buffer (where `prev_sample` sits at index 0).
        self.src_pos -= mono.len() as f64;
        self.prev_sample = *mono.last().unwrap_or(&0.0);
    }
}

/// 2nd-order Butterworth biquad low-pass filter (Direct Form II Transposed).
struct BiquadLowPass {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl BiquadLowPass {
    fn butterworth(sample_rate: f64, cutoff_hz: f64) -> Self {
        let clamped_fc = cutoff_hz.min(sample_rate * 0.45);
        let omega = 2.0 * PI * clamped_fc / sample_rate;
        let cos_w = omega.cos();
        let sin_w = omega.sin();
        let alpha = sin_w / SQRT_2;

        let a0 = 1.0 + alpha;
        let b0 = ((1.0 - cos_w) * 0.5) / a0;
        let b1 = (1.0 - cos_w) / a0;
        let b2 = ((1.0 - cos_w) * 0.5) / a0;
        let a1 = (-2.0 * cos_w) / a0;
        let a2 = (1.0 - alpha) / a0;

        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let x = input as f64;
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }
}

#[inline]
fn f32_to_i16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    if clamped >= 1.0 {
        i16::MAX
    } else if clamped <= -1.0 {
        i16::MIN
    } else {
        (clamped * 32767.0).round() as i16
    }
}

/// Resamples a complete interleaved `f32` audio buffer to 16 kHz mono `i16` PCM.
pub fn resample_to_16k_mono_pcm(
    samples: &[f32],
    src_sample_rate: u32,
    src_channels: u16,
) -> Vec<i16> {
    let mut resampler = StreamingResampler::new(src_sample_rate, src_channels);
    let mut out = Vec::new();
    resampler.process_interleaved(samples, &mut out);
    out
}

/// Encodes raw 16-bit signed little-endian PCM bytes into a standard 44-byte RIFF/WAVE file in memory.
pub fn encode_pcm16_to_wav(pcm_s16le: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let bits_per_sample: u16 = 16;
    let block_align = channels.saturating_mul(bits_per_sample / 8);
    let byte_rate = sample_rate.saturating_mul(block_align as u32);
    let data_len = pcm_s16le.len().min(u32::MAX as usize - 36) as u32;
    let riff_chunk_size = 36u32.saturating_add(data_len);

    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_chunk_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");

    // fmt chunk
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (PCM)
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());

    // data chunk
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm_s16le[..data_len as usize]);
    wav
}

/// Decodes a standard 16-bit signed little-endian PCM RIFF/WAVE file back into an in-memory
/// `CapturedAudio` struct (used to replay temporarily persisted failed recordings).
pub fn decode_wav_to_captured_audio(wav: &[u8]) -> Result<CapturedAudio, String> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("无效的 WAV 音频文件头".to_string());
    }

    let mut pos = 12usize;
    let mut audio_format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut pcm_data: Option<&[u8]> = None;

    while pos + 8 <= wav.len() {
        let chunk_id = &wav[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            wav[pos + 4],
            wav[pos + 5],
            wav[pos + 6],
            wav[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let available_end = data_start.saturating_add(chunk_len).min(wav.len());

        if chunk_id == b"fmt " && available_end >= data_start + 16 {
            audio_format = Some(u16::from_le_bytes([wav[data_start], wav[data_start + 1]]));
            channels = Some(u16::from_le_bytes([wav[data_start + 2], wav[data_start + 3]]));
            sample_rate = Some(u32::from_le_bytes([
                wav[data_start + 4],
                wav[data_start + 5],
                wav[data_start + 6],
                wav[data_start + 7],
            ]));
            bits_per_sample = Some(u16::from_le_bytes([
                wav[data_start + 14],
                wav[data_start + 15],
            ]));
        } else if chunk_id == b"data" {
            pcm_data = Some(&wav[data_start..available_end]);
            break;
        }

        // RIFF chunks are word-aligned (odd sizes include a 1-byte pad).
        let padded = chunk_len.saturating_add(chunk_len & 1);
        pos = data_start.saturating_add(padded);
    }

    if audio_format != Some(1) || bits_per_sample != Some(16) {
        return Err("仅支持 16-bit PCM WAV 录音文件".to_string());
    }
    let ch = channels.filter(|&c| c >= 1).ok_or("WAV 声道数无效")?;
    let sr = sample_rate.filter(|&r| r > 0).ok_or("WAV 采样率无效")?;
    let raw_pcm = pcm_data.ok_or("WAV 缺少 data 音频块")?;
    let aligned_len = raw_pcm.len() & !1;
    if aligned_len == 0 {
        return Err("WAV 音频内容为空".to_string());
    }
    let pcm_s16le = raw_pcm[..aligned_len].to_vec();

    let total_frames = (aligned_len / 2) / (ch as usize);
    let duration_ms = ((total_frames as u64).saturating_mul(1000)) / (sr as u64);
    let samples: Vec<i16> = pcm_s16le
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| i16::from_le_bytes(*p))
        .collect();
    let peak_rms = compute_pcm16_rms(&samples);

    Ok(CapturedAudio {
        pcm_s16le,
        sample_rate: sr,
        channels: ch,
        duration_ms,
        peak_rms,
    })
}

/// Pure-Rust, pulse-resistant, clip-safe soft-voice gain normalizer for 16-bit signed LE PCM.
///
/// - Measures conversational speech loudness via the **90th-percentile RMS across active 20 ms frames**
///   (`rms >= 0.004`), making gain completely immune to brief 5–80 ms keystroke clicks or chime transients.
/// - Already-loud speech (`p90_rms >= 0.11`): returned unchanged (zero distortion on normal speech).
/// - Near-silence / noise floor (`p90_rms < 0.004` and `peak < 0.006`): returned unchanged.
/// - Quiet speech: scaled toward conversational RMS `0.14`, capped strictly at `6.0x` (`~+15.5 dB`),
///   with a C1-smooth `tanh` soft-knee limiter above `0.85` so transient spikes compress smoothly without clipping.
pub fn normalize_soft_voice_pcm16(pcm_s16le: &[u8]) -> Vec<u8> {
    const ACTIVE_FRAME_RMS_MIN: f32 = 0.004;
    const ALREADY_LOUD_P90_RMS: f32 = 0.11;
    const TARGET_SPEECH_RMS: f32 = 0.14;
    const MIN_FALLBACK_PEAK: f32 = 0.006;
    const ALREADY_LOUD_FALLBACK_PEAK: f32 = 0.45;
    const TARGET_FALLBACK_PEAK: f32 = 0.70;
    const MAX_GAIN: f32 = 6.0;

    let (pairs, remainder) = pcm_s16le.as_chunks::<2>();
    if pairs.is_empty() {
        return pcm_s16le.to_vec();
    }

    let mut max_abs: i32 = 0;
    let mut active_frame_rms: Vec<f32> = Vec::with_capacity(pairs.len() / NORM_FRAME_SAMPLES + 1);
    let mut frame_sum_sq: f64 = 0.0;
    let mut frame_count: usize = 0;

    for pair in pairs {
        let s = i16::from_le_bytes(*pair) as i32;
        let abs = s.abs();
        if abs > max_abs {
            max_abs = abs;
        }
        let norm = (s as f64) / 32768.0;
        frame_sum_sq += norm * norm;
        frame_count += 1;
        if frame_count >= NORM_FRAME_SAMPLES {
            let rms = (frame_sum_sq / frame_count as f64).sqrt() as f32;
            if rms >= ACTIVE_FRAME_RMS_MIN {
                active_frame_rms.push(rms);
            }
            frame_sum_sq = 0.0;
            frame_count = 0;
        }
    }
    if frame_count >= NORM_FRAME_SAMPLES / 4 {
        let rms = (frame_sum_sq / frame_count as f64).sqrt() as f32;
        if rms >= ACTIVE_FRAME_RMS_MIN {
            active_frame_rms.push(rms);
        }
    }

    let peak_norm = (max_abs as f32) / 32768.0;
    let gain = if active_frame_rms.len() >= 3 {
        active_frame_rms.sort_by(f32::total_cmp);
        let p90_idx = ((active_frame_rms.len() as f64) * 0.90).ceil() as usize;
        let p90_idx = p90_idx.saturating_sub(1).min(active_frame_rms.len() - 1);
        let p90_rms = active_frame_rms[p90_idx];
        if p90_rms >= ALREADY_LOUD_P90_RMS {
            return pcm_s16le.to_vec();
        }
        if p90_rms < ACTIVE_FRAME_RMS_MIN && peak_norm < MIN_FALLBACK_PEAK {
            return pcm_s16le.to_vec();
        }
        (TARGET_SPEECH_RMS / p90_rms).min(MAX_GAIN)
    } else {
        if peak_norm < MIN_FALLBACK_PEAK || peak_norm >= ALREADY_LOUD_FALLBACK_PEAK {
            return pcm_s16le.to_vec();
        }
        (TARGET_FALLBACK_PEAK / peak_norm).min(MAX_GAIN)
    };

    if gain <= 1.02 {
        return pcm_s16le.to_vec();
    }

    let mut out = Vec::with_capacity(pcm_s16le.len());
    for pair in pairs {
        let norm = (i16::from_le_bytes(*pair) as f32) / 32768.0;
        let shaped = soft_limit_sample(norm * gain);
        let sample_i16 = (shaped * 32767.0)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&sample_i16.to_le_bytes());
    }
    if !remainder.is_empty() {
        out.extend_from_slice(remainder);
    }
    out
}

/// C1-smooth soft-knee limiter: linear identity for `|x| <= 0.85`, smooth `tanh` compression
/// asymptotically approaching `0.99` above the knee so samples never hard-clip at `±1.0`.
#[inline]
fn soft_limit_sample(x: f32) -> f32 {
    const KNEE: f32 = 0.85;
    const HEADROOM: f32 = 0.14;
    let abs = x.abs();
    if abs <= KNEE {
        x
    } else {
        let shaped = KNEE + HEADROOM * ((abs - KNEE) / HEADROOM).tanh();
        shaped.copysign(x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_encoding_has_valid_riff_header_and_payload() {
        let samples: Vec<i16> = vec![0, 1000, -1000, 32767, -32768];
        let mut pcm = Vec::new();
        for s in &samples {
            pcm.extend_from_slice(&s.to_le_bytes());
        }

        let wav = encode_pcm16_to_wav(&pcm, 16_000, 1);
        assert_eq!(wav.len(), 44 + pcm.len());
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36 + 10);
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1); // PCM
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1); // Mono
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 32_000); // ByteRate
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2); // BlockAlign
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16); // BitsPerSample
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 10);
        assert_eq!(&wav[44..], &pcm[..]);
    }

    #[test]
    fn batch_wav_prepends_exact_leading_silence_padding() {
        let pcm = sine_pcm16_bytes(1600, 0.5); // 100 ms = 3200 bytes
        let audio = CapturedAudio {
            pcm_s16le: pcm.clone(),
            sample_rate: TARGET_SAMPLE_RATE,
            channels: TARGET_CHANNELS,
            duration_ms: 100,
            peak_rms: 0.35,
        };

        let wav = audio.to_wav_bytes_for_batch(false, 120);
        let pad_bytes = 120 * PCM16_BYTES_PER_MS; // 3840 bytes
        assert_eq!(wav.len(), 44 + pad_bytes + pcm.len());
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize,
            pad_bytes + pcm.len()
        );
        assert!(wav[44..44 + pad_bytes].iter().all(|&b| b == 0));
        assert_eq!(&wav[44 + pad_bytes..], &pcm[..]);

        // Leading silence > 300ms clamps cleanly to 300ms.
        let clamped = audio.to_wav_bytes_for_batch(false, 999);
        assert_eq!(clamped.len(), 44 + 300 * PCM16_BYTES_PER_MS + pcm.len());
    }

    #[test]
    fn pre_roll_ring_buffer_caps_length_and_applies_smooth_leading_fade_in() {
        let mut ring = PreRollRingBuffer::new(150);
        // Push 400 ms of constant +10_000 PCM in 20 ms chunks -> ring must stay capped at 150 ms.
        let chunk = vec![10_000i16; 320];
        for _ in 0..20 {
            ring.push_samples(&chunk);
        }
        assert_eq!(ring.len(), 150 * PCM16_BYTES_PER_MS);

        let snap = ring.take_snapshot_with_fade(150);
        assert_eq!(snap.len(), 150 * PCM16_BYTES_PER_MS);
        assert!(ring.is_empty());

        let pairs = snap.as_chunks::<2>().0;
        // Sample 0 starts smoothly at 0 (no click!), mid-fade ramps up, post-fade (~20ms) is full 10_000.
        assert_eq!(i16::from_le_bytes(pairs[0]), 0);
        let mid = i16::from_le_bytes(pairs[80]);
        assert!((mid - 5000).abs() <= 150, "expected ~5000 mid-fade, got {mid}");
        assert_eq!(i16::from_le_bytes(pairs[200]), 10_000);
    }

    #[test]
    fn warm_mic_manager_starts_clean_and_handles_idle_release_and_shutdown() {
        let mgr = WarmMicManager::new();
        assert!(!mgr.has_warm_standby());
        // Calling release_if_warm / shutdown when cold is safe and idempotent.
        mgr.release_if_warm();
        mgr.shutdown();
        assert!(!mgr.has_warm_standby());
    }

    #[test]
    fn resampler_48k_stereo_to_16k_mono_preserves_duration_and_frequency() {
        let src_rate = 48_000u32;
        let frames = (src_rate / 2) as usize;
        let mut stereo = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f64 / src_rate as f64;
            let v = (2.0 * PI * 1000.0 * t).sin() as f32 * 0.5;
            stereo.push(v);
            stereo.push(v);
        }

        let resampled = resample_to_16k_mono_pcm(&stereo, src_rate, 2);
        assert!(
            (resampled.len() as isize - 8_000).abs() <= 4,
            "expected ~8000 samples, got {}",
            resampled.len()
        );

        let rms = compute_pcm16_rms(&resampled);
        assert!(
            (rms - 0.353).abs() < 0.03,
            "expected RMS ~0.353, got {rms}"
        );

        let mut streaming = StreamingResampler::new(src_rate, 2);
        let mut chunked_out = Vec::new();
        for chunk in stereo.chunks(960) {
            streaming.process_interleaved(chunk, &mut chunked_out);
        }
        assert_eq!(resampled.len(), chunked_out.len());
        let max_diff = resampled
            .iter()
            .zip(chunked_out.iter())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 2,
            "streaming chunk boundaries drifted by {max_diff}"
        );
    }

    #[test]
    fn resampler_44100_mono_to_16k_mono_accurate_length() {
        let src_rate = 44_100u32;
        let frames = src_rate as usize;
        let input: Vec<f32> = (0..frames)
            .map(|i| (2.0 * PI * 440.0 * i as f64 / src_rate as f64).sin() as f32 * 0.4)
            .collect();
        let out = resample_to_16k_mono_pcm(&input, src_rate, 1);
        assert!((out.len() as isize - 16_000).abs() <= 4);
    }

    #[test]
    fn capture_guard_rejects_short_and_silent_audio_and_accepts_speech() {
        let dummy_pcm = vec![0u8; 3200];

        match evaluate_capture_guard(dummy_pcm.clone(), 120, 0.25, 250, 0.008) {
            CaptureResult::IgnoredTooShortOrSilent { reason, .. } => {
                assert_eq!(reason, IgnoreReason::TooShort);
            }
            _ => panic!("expected TooShort"),
        }

        match evaluate_capture_guard(dummy_pcm.clone(), 900, 0.002, 250, 0.008) {
            CaptureResult::IgnoredTooShortOrSilent { reason, .. } => {
                assert_eq!(reason, IgnoreReason::Silent);
            }
            _ => panic!("expected Silent"),
        }

        match evaluate_capture_guard(dummy_pcm, 900, 0.08, 250, 0.008) {
            CaptureResult::Captured(audio) => {
                assert_eq!(audio.sample_rate, 16_000);
                assert_eq!(audio.channels, 1);
                assert_eq!(audio.duration_ms, 900);
                assert!(audio.to_wav_bytes().starts_with(b"RIFF"));
            }
            _ => panic!("expected Captured"),
        }
    }

    #[test]
    fn capture_counts_speech_in_last_partial_window() {
        let (pcm_tx, _) = tokio_mpsc::unbounded_channel();
        let (level_tx, _) = watch::channel(0.0);
        let mut buf = ActiveRecordingBuffer::new(pcm_tx, level_tx);
        let quiet = (0.001_f32 * 32768.0).round() as i16;
        let tail = (0.0085_f32 * 32768.0).round() as i16;
        buf.ingest_samples(&[quiet; 4800]); // 300 ms
        buf.ingest_samples(&[tail; 640]); // 40 ms

        let cfg = AudioConfig::default();
        match buf.finalize(cfg.min_duration_ms, cfg.silence_rms_threshold) {
            CaptureResult::Captured(audio) => {
                assert_eq!(audio.duration_ms, 340);
                assert_eq!(audio.peak_rms, tail as f32 / 32768.0);
            }
            ignored => panic!("expected speech in the last 40 ms, got {ignored:?}"),
        }
    }

    fn sine_pcm16_bytes(samples: usize, peak_amplitude: f32) -> Vec<u8> {
        let mut pcm = Vec::with_capacity(samples * 2);
        for i in 0..samples {
            let phase = 2.0 * PI * 440.0 * (i as f64) / (TARGET_SAMPLE_RATE as f64);
            let s = (phase.sin() as f32 * peak_amplitude * 32767.0).round() as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        pcm
    }

    fn rms_of_pcm16(pcm: &[u8]) -> f32 {
        let samples: Vec<i16> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();
        compute_pcm16_rms(&samples)
    }

    fn peak_norm_of_pcm16(pcm: &[u8]) -> f32 {
        let max_abs = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| (i16::from_le_bytes(*c) as i32).abs())
            .max()
            .unwrap_or(0);
        (max_abs as f32) / 32768.0
    }

    #[test]
    fn soft_voice_boost_lifts_quiet_speech_is_pulse_resistant_and_leaves_loud_or_silent_untouched() {
        // 1. Very quiet whisper (~0.025 peak, ~0.0177 RMS) -> capped strictly at 6.0x (~0.106 RMS, ~0.15 peak).
        let very_quiet = sine_pcm16_bytes(3200, 0.025);
        let boosted_vq = normalize_soft_voice_pcm16(&very_quiet);
        let vq_rms = rms_of_pcm16(&boosted_vq);
        assert!(
            (vq_rms - 0.106).abs() < 0.012,
            "expected ~0.106 RMS after 6x cap, got {vq_rms}"
        );

        // 2. Quiet indoor speech (~0.08 peak, ~0.0566 RMS) -> lifts cleanly to target ~0.14 RMS.
        let quiet = sine_pcm16_bytes(3200, 0.08);
        let boosted_quiet = normalize_soft_voice_pcm16(&quiet);
        let quiet_rms = rms_of_pcm16(&boosted_quiet);
        assert!(
            (quiet_rms - 0.14).abs() < 0.015,
            "expected ~0.14 target RMS, got {quiet_rms}"
        );

        // 3. Pulse resistance: loud 10 ms keystroke click (0.95 peak at t=0) + 1s quiet speech (0.06 peak)
        //    must STILL boost the quiet speech cleanly to ~0.14 RMS without clipping the click!
        let mut click_plus_speech = sine_pcm16_bytes(160, 0.95); // 10 ms click
        click_plus_speech.extend_from_slice(&sine_pcm16_bytes(16_000, 0.06)); // 1000 ms quiet speech
        let boosted_mixed = normalize_soft_voice_pcm16(&click_plus_speech);
        let speech_tail_rms = rms_of_pcm16(&boosted_mixed[640..]); // skip first 20 ms
        assert!(
            (speech_tail_rms - 0.14).abs() < 0.015,
            "pulse click suppressed quiet speech boost! tail RMS = {speech_tail_rms}"
        );
        let click_peak = peak_norm_of_pcm16(&boosted_mixed[..320]);
        assert!(
            click_peak < 0.995,
            "soft limiter must prevent digital clipping on click transient, got {click_peak}"
        );

        // 4. Already loud speech (~0.75 peak >= 0.11 RMS) -> returned byte-identical!
        let loud = sine_pcm16_bytes(3200, 0.75);
        assert_eq!(normalize_soft_voice_pcm16(&loud), loud);

        // 5. Near-silence / noise floor (~0.003) -> returned byte-identical!
        let noise = sine_pcm16_bytes(3200, 0.003);
        assert_eq!(normalize_soft_voice_pcm16(&noise), noise);

        // 6. Soft limiter guarantees extreme overdrive never hard-clips to ±1.0.
        assert!(soft_limit_sample(5.0) < 0.995);
        assert!(soft_limit_sample(-5.0) > -0.995);
        assert_eq!(soft_limit_sample(0.5), 0.5);

        // 7. 60-second 16 kHz buffer processes fast in memory (zero disk writes).
        let long_quiet = sine_pcm16_bytes(TARGET_SAMPLE_RATE as usize * 60, 0.08);
        let start = Instant::now();
        let long_boosted = normalize_soft_voice_pcm16(&long_quiet);
        let elapsed = start.elapsed();
        assert_eq!(long_boosted.len(), long_quiet.len());
        let long_rms = rms_of_pcm16(&long_boosted);
        assert!((long_rms - 0.14).abs() < 0.015);
        let budget_ms = if cfg!(debug_assertions) { 300 } else { 15 };
        assert!(
            elapsed.as_millis() <= budget_ms,
            "60s normalization took {}ms (budget <= {}ms)",
            elapsed.as_millis(),
            budget_ms
        );
    }

    #[test]
    fn wav_encode_and_decode_roundtrip_and_rejects_corrupt() {
        let pcm: Vec<u8> = (0..8_000i16)
            .flat_map(|i| (i.wrapping_mul(31) % 10_000).to_le_bytes())
            .collect();
        let wav = encode_pcm16_to_wav(&pcm, TARGET_SAMPLE_RATE, TARGET_CHANNELS);
        let decoded = decode_wav_to_captured_audio(&wav).expect("valid wav should decode");
        assert_eq!(decoded.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(decoded.channels, TARGET_CHANNELS);
        assert_eq!(decoded.duration_ms, 500);
        assert_eq!(decoded.pcm_s16le, pcm);
        assert!(decoded.peak_rms > 0.0);

        // Corrupt / truncated headers rejected cleanly
        assert!(decode_wav_to_captured_audio(b"not a wav").is_err());
        assert!(decode_wav_to_captured_audio(&wav[..44]).is_err());
    }

    #[test]
    fn arm_cold_cancellable_exits_immediately_when_cancelled() {
        let mgr = WarmMicManager::new();
        let cfg = AudioConfig::default();
        assert!(mgr.try_arm_warm(&cfg).is_none());

        let cancel = CancellationToken::new();
        cancel.cancel();
        let res = mgr.arm_cold_cancellable(&cfg, &cancel);
        assert!(matches!(res, Err(CaptureError::Cancelled)));
        assert!(!mgr.has_warm_standby());
    }
}
