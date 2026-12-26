use crate::audio::capture::encode_pcm16_to_wav;
use crate::models::{SoundCue, SoundsConfig};
use std::f64::consts::PI;
use std::sync::{mpsc, OnceLock};

const CUE_SAMPLE_RATE: u32 = 44_100;

/// Plays a sound cue completely asynchronously without blocking the caller or recording start.
///
/// Honors mute (`!config.enabled`), volume (`0.0..=1.0`), and optional custom `.wav` override paths.
pub fn play_sound_cue(cue: SoundCue, config: &SoundsConfig) {
    if !config.enabled {
        return;
    }
    let volume = config.volume.clamp(0.0, 1.0);
    if volume <= 0.001 {
        return;
    }

    let wav_bytes = load_or_synthesize_wav(cue, config, volume);
    dispatch_async_playback(wav_bytes);
}

fn load_or_synthesize_wav(cue: SoundCue, config: &SoundsConfig, volume: f32) -> Vec<u8> {
    if let Some(custom_path) = config.custom_path_for(cue) {
        match std::fs::read(custom_path) {
            Ok(mut bytes) if is_valid_wav_header(&bytes) => {
                scale_wav_pcm16_volume(&mut bytes, volume);
                return bytes;
            }
            Ok(_) => {
                tracing::warn!(
                    path = custom_path,
                    ?cue,
                    "Custom sound file is not a valid WAV; falling back to built-in cue"
                );
            }
            Err(err) => {
                tracing::warn!(
                    path = custom_path,
                    ?cue,
                    error = %err,
                    "Failed reading custom WAV file; falling back to built-in cue"
                );
            }
        }
    }

    let mut wav = synthesize_cue_wav(cue);
    scale_wav_pcm16_volume(&mut wav, volume);
    wav
}

/// Checks basic RIFF/WAVE magic signature.
pub fn is_valid_wav_header(bytes: &[u8]) -> bool {
    bytes.len() >= 44 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

/// Synthesizes one of the 4 gentle, marimba-like built-in sound cues as a 44.1 kHz 16-bit mono WAV.
///
/// Each tone uses a soft sine+triangle harmonic blend with smooth raised-cosine attack and
/// exponential release envelopes so cues sound crisp, warm, and non-piercing (~65–120 ms).
pub fn synthesize_cue_wav(cue: SoundCue) -> Vec<u8> {
    let notes: &[(f64, f64, f64, f64)] = match cue {
        // (start_ms, duration_ms, freq_hz, amplitude)
        // Start: gentle rising marimba tap (F5 -> A5, ~78ms)
        SoundCue::Start => &[(0.0, 42.0, 698.46, 0.30), (26.0, 52.0, 880.00, 0.34)],
        // Stop: soft descending close tap (A5 -> F5, ~72ms)
        SoundCue::Stop => &[(0.0, 38.0, 880.00, 0.28), (22.0, 50.0, 659.25, 0.28)],
        // Success: warm bright ascending harmonic resolve (G5 -> C6, ~108ms)
        SoundCue::Success => &[
            (0.0, 52.0, 783.99, 0.28),
            (36.0, 72.0, 1046.50, 0.34),
            (36.0, 64.0, 1567.98, 0.10),
        ],
        // Error: muted low double-thud (D4 -> Bb3, ~118ms)
        SoundCue::Error => &[(0.0, 54.0, 293.66, 0.32), (52.0, 66.0, 233.08, 0.34)],
    };

    let total_ms = notes
        .iter()
        .map(|(s, d, _, _)| s + d)
        .fold(0.0_f64, f64::max);
    let total_samples = ((total_ms / 1000.0) * CUE_SAMPLE_RATE as f64).ceil() as usize;
    let mut mix = vec![0.0_f64; total_samples];

    for &(start_ms, dur_ms, freq, amp) in notes {
        let start_idx = ((start_ms / 1000.0) * CUE_SAMPLE_RATE as f64) as usize;
        let len = ((dur_ms / 1000.0) * CUE_SAMPLE_RATE as f64) as usize;
        let attack_samples = ((0.004 * CUE_SAMPLE_RATE as f64) as usize).max(1);

        for i in 0..len {
            let idx = start_idx + i;
            if idx >= mix.len() {
                break;
            }
            let t = i as f64 / CUE_SAMPLE_RATE as f64;
            let progress = i as f64 / len.max(1) as f64;

            // Smooth cosine fade-in (4ms) + natural marimba exponential decay + zero-crossing tail fade.
            let attack = if i < attack_samples {
                0.5 * (1.0 - (PI * i as f64 / attack_samples as f64).cos())
            } else {
                1.0
            };
            let decay = (-4.2 * progress).exp();
            let tail_fade = if progress > 0.85 {
                let tail_p = (progress - 0.85) / 0.15;
                0.5 * (1.0 + (PI * tail_p).cos())
            } else {
                1.0
            };
            let env = attack * decay * tail_fade;

            // Warm marimba timbre: fundamental sine + soft triangle/2nd harmonic shimmer.
            let phase = 2.0 * PI * freq * t;
            let fundamental = phase.sin();
            let harmonic2 = (2.0 * phase).sin() * 0.16 * (-6.0 * progress).exp();
            let sample = (fundamental + harmonic2) * amp * env;

            mix[idx] += sample;
        }
    }

    let mut pcm_bytes = Vec::with_capacity(mix.len() * 2);
    for sample in mix {
        let clamped = sample.clamp(-1.0, 1.0);
        let i16_val = (clamped * 32767.0).round() as i16;
        pcm_bytes.extend_from_slice(&i16_val.to_le_bytes());
    }

    encode_pcm16_to_wav(&pcm_bytes, CUE_SAMPLE_RATE, 1)
}

/// Scales the PCM 16-bit sample payload of an in-memory WAV buffer by `volume` (`0.0..=1.0`).
///
/// Properly walks RIFF chunks so custom `.wav` files containing metadata (`LIST`, `JUNK`, etc.)
/// before the `data` chunk are handled cleanly without corrupting headers.
pub fn scale_wav_pcm16_volume(wav: &mut [u8], volume: f32) {
    let gain = volume.clamp(0.0, 1.0);
    if (gain - 1.0).abs() < 1e-4 || !is_valid_wav_header(wav) {
        return;
    }

    let mut pos = 12usize;
    let mut is_pcm16 = false;
    let mut data_range: Option<(usize, usize)> = None;

    while pos + 8 <= wav.len() {
        let chunk_id = &wav[pos..pos + 4];
        let chunk_size =
            u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        let chunk_data_start = pos + 8;
        let chunk_data_end = chunk_data_start.saturating_add(chunk_size).min(wav.len());

        if chunk_id == b"fmt " && chunk_data_end - chunk_data_start >= 16 {
            let audio_format =
                u16::from_le_bytes([wav[chunk_data_start], wav[chunk_data_start + 1]]);
            let bits_per_sample =
                u16::from_le_bytes([wav[chunk_data_start + 14], wav[chunk_data_start + 15]]);
            is_pcm16 = audio_format == 1 && bits_per_sample == 16;
        } else if chunk_id == b"data" {
            data_range = Some((chunk_data_start, chunk_data_end));
        }

        // RIFF chunks are word-aligned (padded by 1 byte if chunk_size is odd).
        let padded = chunk_size + (chunk_size & 1);
        match chunk_data_start.checked_add(padded) {
            Some(next) if next > pos => pos = next,
            _ => break,
        }
    }

    if !is_pcm16 {
        return;
    }

    if let Some((start, end)) = data_range {
        let data = &mut wav[start..end];
        for pair in data.as_chunks_mut::<2>().0 {
            let sample = i16::from_le_bytes(*pair) as f32;
            let scaled = (sample * gain).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            *pair = scaled.to_le_bytes();
        }
    }
}

/// Dispatches WAV playback to a single persistent background worker thread so:
/// 1. The caller returns immediately (<0.05 ms, zero hotkey/recording delay).
/// 2. The WAV buffer stays alive safely for the entire duration of `PlaySoundW` (zero UAF risk).
fn dispatch_async_playback(wav_bytes: Vec<u8>) {
    static SOUND_TX: OnceLock<mpsc::SyncSender<Vec<u8>>> = OnceLock::new();
    let tx = SOUND_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let _ = std::thread::Builder::new()
            .name("tosay-sound-player".to_string())
            .spawn(move || {
                while let Ok(mut wav) = rx.recv() {
                    // Drain stale queued cues so rapid triggers play only the freshest cue.
                    while let Ok(newer) = rx.try_recv() {
                        wav = newer;
                    }
                    play_wav_memory_sync(&wav);
                }
            });
        tx
    });

    let _ = tx.try_send(wav_bytes);
}

#[cfg(windows)]
fn play_wav_memory_sync(wav: &[u8]) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};

    if !is_valid_wav_header(wav) {
        return;
    }

    // PlaySoundW with SND_MEMORY reads the raw RIFF/WAVE bytes directly from memory.
    // Because we pass SND_SYNC on our dedicated background thread, `wav` is guaranteed valid
    // for the entire playback duration (40–120ms) with zero use-after-free hazard.
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(wav.as_ptr() as *const u16),
            HMODULE::default(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(not(windows))]
fn play_wav_memory_sync(_wav: &[u8]) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_four_builtin_cues_synthesize_valid_short_wavs() {
        for cue in [
            SoundCue::Start,
            SoundCue::Stop,
            SoundCue::Success,
            SoundCue::Error,
        ] {
            let wav = synthesize_cue_wav(cue);
            assert!(is_valid_wav_header(&wav), "{cue:?} must have valid WAV header");
            let data_bytes = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
            let duration_ms = (data_bytes / 2) * 1000 / CUE_SAMPLE_RATE as usize;
            assert!(
                (40..=150).contains(&duration_ms),
                "{cue:?} duration {duration_ms}ms out of gentle 40-150ms range"
            );

            // Verify non-silent audio content
            let max_amp = wav[44..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c).unsigned_abs())
                .max()
                .unwrap_or(0);
            assert!(max_amp > 500, "{cue:?} should produce audible waveform");
        }
    }

    #[test]
    fn volume_scaling_adjusts_pcm16_samples_cleanly() {
        let orig = synthesize_cue_wav(SoundCue::Start);
        let orig_peak = orig[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c).unsigned_abs())
            .max()
            .unwrap();

        let mut half = orig.clone();
        scale_wav_pcm16_volume(&mut half, 0.5);
        let half_peak = half[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c).unsigned_abs())
            .max()
            .unwrap();

        assert!(
            ((half_peak as f32) - (orig_peak as f32 * 0.5)).abs() <= 2.0,
            "expected half peak ~{}, got {half_peak}",
            orig_peak / 2
        );

        let mut muted = orig;
        scale_wav_pcm16_volume(&mut muted, 0.0);
        assert!(muted[44..].iter().all(|&b| b == 0));
    }

    #[test]
    fn volume_scaling_handles_custom_wav_with_extra_metadata_chunk() {
        // Construct a WAV containing a JUNK metadata chunk between `fmt ` and `data`.
        let pcm: Vec<u8> = [10_000i16, -20_000i16]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let mut wav = Vec::new();
        let junk_payload = b"ABCD";
        let total_size = 4 + (8 + 16) + (8 + junk_payload.len()) + (8 + pcm.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(total_size as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"JUNK");
        wav.extend_from_slice(&(junk_payload.len() as u32).to_le_bytes());
        wav.extend_from_slice(junk_payload);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);

        scale_wav_pcm16_volume(&mut wav, 0.5);
        let data_offset = wav.len() - pcm.len();
        assert_eq!(&wav[data_offset - 12..data_offset - 8], b"ABCD"); // JUNK untouched
        let s0 = i16::from_le_bytes([wav[data_offset], wav[data_offset + 1]]);
        let s1 = i16::from_le_bytes([wav[data_offset + 2], wav[data_offset + 3]]);
        assert_eq!(s0, 5_000);
        assert_eq!(s1, -10_000);
    }
}
