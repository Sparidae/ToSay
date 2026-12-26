pub mod capture;
pub mod sounds;

pub use capture::{
    apply_leading_cosine_fade_in, compute_pcm16_rms, decode_wav_to_captured_audio,
    encode_pcm16_to_wav, evaluate_capture_guard, list_input_devices, normalize_soft_voice_pcm16,
    resample_to_16k_mono_pcm, rms_to_display_level, start_capture, ArmedRecording, ArmedStart,
    CaptureError, CaptureResult, CaptureSession, CaptureStart, CapturedAudio, IgnoreReason,
    PreRollRingBuffer, StreamingResampler, WarmMicManager, PCM16_BYTES_PER_MS, STREAM_CHUNK_BYTES,
    TARGET_CHANNELS, TARGET_SAMPLE_RATE,
};
pub use sounds::{is_valid_wav_header, play_sound_cue, scale_wav_pcm16_volume, synthesize_cue_wav};
