use std::path::Path;

use clipper_core::runtime::{ffmpeg_command_std, ffprobe_command_std};

use crate::{MediaError, Result};

const SAMPLE_RATE_HZ: usize = 16_000;
const FRAME_SAMPLES: usize = 800; // 50 ms at 16 kHz
const FRAME_SEC: f64 = 0.05;
const FINE_FRAME_SAMPLES: usize = 160; // 10 ms at 16 kHz
const FINE_FRAME_SEC: f64 = 0.01;
const FINE_REFINE_HALF_WINDOW_SEC: f64 = 0.15;
const PRE_SEEK_MARGIN_SEC: f64 = 1.5;
const MAX_SLICE_SAMPLES: usize = 25 * SAMPLE_RATE_HZ;
const SEARCH_HALF_WINDOW_SEC: f64 = 15.0;
const MIN_ENVELOPE_FRAMES: usize = 4;
const VARIANCE_EPSILON: f64 = 1e-12;

fn decode_wav_s16le_pcm(stdout: &[u8]) -> Result<Vec<f32>> {
    if stdout.len() < 12 || &stdout[0..4] != b"RIFF" || &stdout[8..12] != b"WAVE" {
        return Err(MediaError::Parse(
            "invalid WAV header from ffmpeg pcm_s16le pipe".into(),
        ));
    }

    let mut offset = 12usize;
    while offset + 8 <= stdout.len() {
        let chunk_id = &stdout[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            stdout[offset + 4],
            stdout[offset + 5],
            stdout[offset + 6],
            stdout[offset + 7],
        ]);
        offset += 8;

        if chunk_id == b"data" {
            let remaining = stdout.len().saturating_sub(offset);
            let data_len = if chunk_size == u32::MAX {
                remaining
            } else {
                (chunk_size as usize).min(remaining)
            };
            let payload = &stdout[offset..offset + data_len];
            let mut samples = Vec::with_capacity(payload.len() / 2);
            for chunk in payload.chunks_exact(2) {
                let s = i16::from_le_bytes([chunk[0], chunk[1]]);
                samples.push((s as f32) / 32768.0_f32);
            }
            return Ok(samples);
        }

        if chunk_size == u32::MAX {
            break;
        }
        let step = (chunk_size as usize).saturating_add((chunk_size as usize) & 1);
        offset = match offset.checked_add(step) {
            Some(next) if next <= stdout.len() => next,
            _ => break,
        };
    }

    Err(MediaError::Parse(
        "WAV data chunk not found in ffmpeg output".into(),
    ))
}

/// Extracts mono 16 kHz `f32` PCM samples from any audio/video file via FFmpeg `pcm_s16le` WAV pipe.
pub fn extract_pcm_mono_16k(media_path: &Path) -> Result<Vec<f32>> {
    if !media_path.exists() {
        return Err(MediaError::InvalidInput(format!(
            "media path does not exist: {}",
            media_path.display()
        )));
    }

    let output = ffmpeg_command_std()
        .args(["-v", "error", "-i"])
        .arg(media_path)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
            "pipe:1",
        ])
        .output()
        .map_err(|e| MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: format!("failed to spawn `ffmpeg`: {e}"),
        })?;

    if !output.status.success() {
        return Err(MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    decode_wav_s16le_pcm(&output.stdout)
}

/// Extracts a bounded `[start_sec, start_sec + duration_sec]` mono 16 kHz PCM window using a
/// 2-stage hybrid FFmpeg seek (fast input seek + sample-accurate post-decode trim), avoiding
/// full-VOD decoding on multi-hour audio files.
pub fn extract_pcm_window_mono_16k(
    media_path: &Path,
    start_sec: f64,
    duration_sec: f64,
) -> Result<(f64, Vec<f32>)> {
    if !media_path.exists() {
        return Err(MediaError::InvalidInput(format!(
            "media path does not exist: {}",
            media_path.display()
        )));
    }
    let req_start = if start_sec.is_finite() {
        start_sec.max(0.0)
    } else {
        0.0
    };
    let req_dur = if duration_sec.is_finite() {
        duration_sec.max(0.1)
    } else {
        1.0
    };

    let pre_seek = (req_start - PRE_SEEK_MARGIN_SEC).max(0.0);
    let fine_trim = (req_start - pre_seek).max(0.0);

    let mut cmd = ffmpeg_command_std();
    cmd.args(["-v", "error"]);
    if pre_seek > 0.0 {
        cmd.args(["-ss", &format!("{pre_seek:.6}")]);
    }
    cmd.arg("-i").arg(media_path);
    if fine_trim > 0.0 {
        cmd.args(["-ss", &format!("{fine_trim:.6}")]);
    }
    cmd.args([
        "-t",
        &format!("{req_dur:.6}"),
        "-vn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
        "-f",
        "wav",
        "pipe:1",
    ]);

    let output = cmd.output().map_err(|e| MediaError::CommandFailed {
        program: "ffmpeg".into(),
        message: format!("failed to spawn `ffmpeg`: {e}"),
    })?;

    if !output.status.success() {
        return Err(MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    Ok((req_start, decode_wav_s16le_pcm(&output.stdout)?))
}

fn rms_envelope(pcm: &[f32], frame_samples: usize) -> Vec<f64> {
    pcm.chunks_exact(frame_samples)
        .map(|frame| {
            let sum_sq = frame
                .iter()
                .map(|&s| {
                    let v = if s.is_finite() { s as f64 } else { 0.0 };
                    v * v
                })
                .sum::<f64>();
            (sum_sq / frame_samples as f64).sqrt()
        })
        .collect()
}

fn rms_envelope_50ms(pcm: &[f32]) -> Vec<f64> {
    rms_envelope(pcm, FRAME_SAMPLES)
}

fn probe_av_start_delta_sec(media_path: &Path) -> f64 {
    let Ok(output) = ffprobe_command_std()
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,start_time",
            "-of",
            "json",
        ])
        .arg(media_path)
        .output()
    else {
        return 0.0;
    };
    if !output.status.success() {
        return 0.0;
    }
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return 0.0;
    };
    let Some(streams) = root.get("streams").and_then(|v| v.as_array()) else {
        return 0.0;
    };

    let mut video_start: Option<f64> = None;
    let mut audio_start: Option<f64> = None;
    for st in streams {
        let kind = st.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
        let start = st
            .get("start_time")
            .and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            })
            .filter(|v| v.is_finite());
        match (kind, start) {
            ("video", Some(t)) if video_start.is_none() => video_start = Some(t),
            ("audio", Some(t)) if audio_start.is_none() => audio_start = Some(t),
            _ => {}
        }
    }

    match (video_start, audio_start) {
        (Some(v), Some(a)) => {
            let delta = a - v;
            if delta.is_finite() && delta.abs() <= 2.0 {
                delta
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

fn refine_offset_10ms(
    full_window_pcm: &[f32],
    window_origin_sec: f64,
    slice_pcm: &[f32],
    coarse_sec: f64,
) -> f64 {
    let slice_used = &slice_pcm[..slice_pcm.len().min(MAX_SLICE_SAMPLES)];
    let slice_env = rms_envelope(slice_used, FINE_FRAME_SAMPLES);
    if slice_env.len() < MIN_ENVELOPE_FRAMES {
        return coarse_sec;
    }
    let (y_mean, y_var) = slice_stats(&slice_env);
    if y_var < VARIANCE_EPSILON {
        return coarse_sec;
    }

    let refine_start_rel = (coarse_sec - window_origin_sec - FINE_REFINE_HALF_WINDOW_SEC).max(0.0);
    let start_sample = ((refine_start_rel * SAMPLE_RATE_HZ as f64).round() as usize)
        .min(full_window_pcm.len());
    let actual_start_sec = window_origin_sec + start_sample as f64 / SAMPLE_RATE_HZ as f64;
    let max_cand_sec = coarse_sec + FINE_REFINE_HALF_WINDOW_SEC;
    let end_sample = (((max_cand_sec - window_origin_sec).max(0.0) * SAMPLE_RATE_HZ as f64).round()
        as usize
        + slice_used.len())
    .min(full_window_pcm.len());
    if end_sample <= start_sample {
        return coarse_sec;
    }

    let full_env = rms_envelope(&full_window_pcm[start_sample..end_sample], FINE_FRAME_SAMPLES);
    if full_env.len() < slice_env.len() {
        return coarse_sec;
    }

    let mut best_corr = f64::NEG_INFINITY;
    let mut best_sec = coarse_sec;
    let max_lag = full_env.len() - slice_env.len();
    for lag in 0..=max_lag {
        let cand_sec = actual_start_sec + lag as f64 * FINE_FRAME_SEC;
        if cand_sec > max_cand_sec + 1e-6 {
            break;
        }
        if let Some(r) = pearson_correlation(
            &full_env[lag..lag + slice_env.len()],
            &slice_env,
            y_mean,
            y_var,
        ) {
            let better = r > best_corr + 1e-9;
            let tie_closer = (r - best_corr).abs() <= 1e-9
                && (cand_sec - coarse_sec).abs() < (best_sec - coarse_sec).abs();
            if better || tie_closer {
                best_corr = r;
                best_sec = cand_sec;
            }
        }
    }

    if best_corr.is_finite() && best_corr > 0.1 {
        best_sec.max(0.0)
    } else {
        coarse_sec
    }
}

/// Fast windowed variant of [`estimate_slice_offset_sec`] that decodes only the local search window
/// around `nominal_pad_start_sec`, refines the correlation peak to 10 ms resolution, and compensates
/// for any container audio-vs-video `start_time` delta in `slice_media_path`.
pub fn estimate_slice_offset_windowed(
    full_audio_path: &Path,
    slice_media_path: &Path,
    nominal_pad_start_sec: f64,
) -> f64 {
    let nominal = if nominal_pad_start_sec.is_finite() {
        nominal_pad_start_sec.max(0.0)
    } else {
        0.0
    };

    let win_start = (nominal - (SEARCH_HALF_WINDOW_SEC + 1.0)).max(0.0);
    let win_end = nominal + SEARCH_HALF_WINDOW_SEC + 27.0;
    let win_dur = (win_end - win_start).max(30.0);

    let Ok((actual_win_start, full_window_pcm)) =
        extract_pcm_window_mono_16k(full_audio_path, win_start, win_dur)
    else {
        return nominal;
    };
    let Ok((_, slice_pcm)) = extract_pcm_window_mono_16k(slice_media_path, 0.0, 25.0) else {
        return nominal;
    };

    let local_nominal = (nominal - actual_win_start).max(0.0);
    let coarse_local = estimate_slice_offset_sec(&full_window_pcm, &slice_pcm, local_nominal);
    let coarse_abs = actual_win_start + coarse_local;
    let refined_audio_start =
        refine_offset_10ms(&full_window_pcm, actual_win_start, &slice_pcm, coarse_abs);
    let av_delta = probe_av_start_delta_sec(slice_media_path);
    (refined_audio_start - av_delta).max(0.0)
}

fn pearson_correlation(x: &[f64], y: &[f64], y_mean: f64, y_var: f64) -> Option<f64> {
    let n = x.len();
    if n == 0 || n != y.len() {
        return None;
    }
    let x_mean = x.iter().sum::<f64>() / n as f64;
    let mut num = 0.0_f64;
    let mut x_var = 0.0_f64;
    for i in 0..n {
        let dx = x[i] - x_mean;
        let dy = y[i] - y_mean;
        num += dx * dy;
        x_var += dx * dx;
    }
    if x_var < VARIANCE_EPSILON || y_var < VARIANCE_EPSILON {
        return None;
    }
    let denom = (x_var * y_var).sqrt();
    let r = num / denom;
    if r.is_finite() {
        Some(r)
    } else {
        None
    }
}

fn slice_stats(y: &[f64]) -> (f64, f64) {
    let mean = y.iter().sum::<f64>() / y.len() as f64;
    let var = y
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>();
    (mean, var)
}

/// Estimates the actual start time (in seconds relative to `full_audio_16k`) of `slice_audio_16k`
/// using 50 ms (`800`-sample) RMS envelope Pearson cross-correlation across
/// `[max(0, nominal_pad_start_sec - 15.0) .. nominal_pad_start_sec + 15.0]`.
pub fn estimate_slice_offset_sec(
    full_audio_16k: &[f32],
    slice_audio_16k: &[f32],
    nominal_pad_start_sec: f64,
) -> f64 {
    let nominal = if nominal_pad_start_sec.is_finite() {
        nominal_pad_start_sec.max(0.0)
    } else {
        0.0
    };

    if full_audio_16k.len() < FRAME_SAMPLES * MIN_ENVELOPE_FRAMES
        || slice_audio_16k.len() < FRAME_SAMPLES * MIN_ENVELOPE_FRAMES
    {
        return nominal;
    }

    let slice_used = &slice_audio_16k[..slice_audio_16k.len().min(MAX_SLICE_SAMPLES)];
    let slice_env = rms_envelope_50ms(slice_used);
    if slice_env.len() < MIN_ENVELOPE_FRAMES {
        return nominal;
    }

    let (y_mean, y_var) = slice_stats(&slice_env);
    if y_var < VARIANCE_EPSILON {
        return nominal;
    }

    let win_start_sec = (nominal - SEARCH_HALF_WINDOW_SEC).max(0.0);
    let win_start_sample = ((win_start_sec * SAMPLE_RATE_HZ as f64).round() as usize)
        .min(full_audio_16k.len());
    let actual_win_start_sec = win_start_sample as f64 / SAMPLE_RATE_HZ as f64;
    let max_cand_start_sec = nominal + SEARCH_HALF_WINDOW_SEC;

    // Include slice duration beyond `nominal + 15.0` so candidate starts up to `nominal + 15.0`
    // can correlate against the full slice template.
    let win_end_sample = ((max_cand_start_sec * SAMPLE_RATE_HZ as f64).round() as usize
        + slice_used.len())
    .min(full_audio_16k.len());
    if win_end_sample <= win_start_sample {
        return nominal;
    }

    let full_env = rms_envelope_50ms(&full_audio_16k[win_start_sample..win_end_sample]);
    if full_env.len() < MIN_ENVELOPE_FRAMES {
        return nominal;
    }

    let mut best_corr = f64::NEG_INFINITY;
    let mut best_sec = nominal;

    if full_env.len() >= slice_env.len() {
        let max_lag = full_env.len() - slice_env.len();
        for lag in 0..=max_lag {
            let cand_sec = actual_win_start_sec + lag as f64 * FRAME_SEC;
            if cand_sec > max_cand_start_sec + 1e-6 {
                break;
            }
            if let Some(r) = pearson_correlation(
                &full_env[lag..lag + slice_env.len()],
                &slice_env,
                y_mean,
                y_var,
            ) {
                let better_corr = r > best_corr + 1e-9;
                let tie_closer = (r - best_corr).abs() <= 1e-9
                    && (cand_sec - nominal).abs() < (best_sec - nominal).abs();
                if better_corr || tie_closer {
                    best_corr = r;
                    best_sec = cand_sec;
                }
            }
        }
    } else {
        let min_overlap = (slice_env.len() / 2).max(MIN_ENVELOPE_FRAMES).min(full_env.len());
        let max_lag = full_env.len() - min_overlap;
        for lag in 0..=max_lag {
            let cand_sec = actual_win_start_sec + lag as f64 * FRAME_SEC;
            if cand_sec > max_cand_start_sec + 1e-6 {
                break;
            }
            let overlap = full_env.len() - lag;
            let (sub_mean, sub_var) = slice_stats(&slice_env[..overlap]);
            if let Some(r) = pearson_correlation(
                &full_env[lag..lag + overlap],
                &slice_env[..overlap],
                sub_mean,
                sub_var,
            ) {
                if r > best_corr + 1e-9 {
                    best_corr = r;
                    best_sec = cand_sec;
                }
            }
        }
    }

    if best_corr.is_finite() && best_corr > 0.1 {
        best_sec.max(0.0)
    } else {
        nominal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn generate_non_periodic_pcm(duration_sec: usize) -> Vec<f32> {
        let total = duration_sec * SAMPLE_RATE_HZ;
        let mut pcm = Vec::with_capacity(total);
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut chunk_amp = 0.1_f32;
        for i in 0..total {
            if i % 800 == 0 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let r = ((state & 0xffff) as f32) / 65535.0;
                chunk_amp = if r > 0.55 { 0.2 + 0.7 * r } else { 0.02 + 0.05 * r };
            }
            let t = i as f32 / SAMPLE_RATE_HZ as f32;
            pcm.push(chunk_amp * (2.0 * std::f32::consts::PI * 310.0 * t).sin());
        }
        pcm
    }

    #[test]
    fn estimate_slice_offset_sec_recovers_negative_4_25s_gop_shift_within_50ms() {
        let full = generate_non_periodic_pcm(65);
        let nominal_pad_start = 24.0;
        let actual_start = 19.75; // -4.25s GOP keyframe shift
        let start_idx = (actual_start * 16_000.0) as usize;
        let end_idx = ((actual_start + 28.0) * 16_000.0) as usize;
        let slice = &full[start_idx..end_idx];

        let estimated = estimate_slice_offset_sec(&full, slice, nominal_pad_start);
        assert!(
            (estimated - actual_start).abs() <= 0.05,
            "expected ~{actual_start}, got {estimated}"
        );
    }

    #[test]
    fn estimate_slice_offset_sec_handles_non_grid_shift_and_near_zero_start() {
        let full = generate_non_periodic_pcm(60);
        let nominal_pad_start = 10.0;
        let actual_start = 5.77; // -4.23s non-50ms-grid shift + clamped left window
        let start_idx = (actual_start * 16_000.0) as usize;
        let end_idx = ((actual_start + 22.0) * 16_000.0) as usize;
        let slice = &full[start_idx..end_idx];

        let estimated = estimate_slice_offset_sec(&full, slice, nominal_pad_start);
        assert!(
            (estimated - actual_start).abs() <= 0.05,
            "expected ~{actual_start}, got {estimated}"
        );
    }

    #[test]
    fn estimate_slice_offset_sec_safe_fallback_on_silent_or_short_buffers() {
        let full = generate_non_periodic_pcm(30);
        let silent = vec![0.1_f32; 16_000 * 5];
        assert!((estimate_slice_offset_sec(&full, &silent, 12.5) - 12.5).abs() < 1e-9);
        assert!((estimate_slice_offset_sec(&full, &[0.5; 200], 12.5) - 12.5).abs() < 1e-9);
        assert!((estimate_slice_offset_sec(&[], &silent, -3.0) - 0.0).abs() < 1e-9);
    }

    fn write_wav_mono_16k(path: &Path, pcm: &[f32]) {
        let data_bytes = (pcm.len() * 2) as u32;
        let riff_size = 36 + data_bytes;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
        buf.extend_from_slice(&1u16.to_le_bytes()); // mono
        buf.extend_from_slice(&16_000u32.to_le_bytes()); // sample rate
        buf.extend_from_slice(&(16_000u32 * 2).to_le_bytes()); // byte rate
        buf.extend_from_slice(&2u16.to_le_bytes()); // block align
        buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in pcm {
            let clamped = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            buf.extend_from_slice(&clamped.to_le_bytes());
        }
        std::fs::write(path, buf).expect("write wav");
    }

    #[test]
    fn extract_pcm_mono_16k_decodes_real_ffmpeg_audio_and_syncs_slice() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_media_sync_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let full_wav = tmp_dir.join("full.wav");
        let full_mp4 = tmp_dir.join("full.mp4");
        let slice_mp4 = tmp_dir.join("slice.mp4");

        let pcm = generate_non_periodic_pcm(24);
        write_wav_mono_16k(&full_wav, &pcm);

        let mk_mp4 = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:r=30:d=24",
                "-i",
            ])
            .arg(&full_wav)
            .args(["-c:v", "libx264", "-g", "90", "-c:a", "aac", "-shortest"])
            .arg(&full_mp4)
            .output()
            .expect("spawn ffmpeg");
        assert!(
            mk_mp4.status.success(),
            "ffmpeg mp4 build failed: {}",
            String::from_utf8_lossy(&mk_mp4.stderr)
        );

        // 1) Local FFmpeg slice [8.0, 20.0]: AAC packets start at ~8.0s so offset tracks 8.0s
        crate::ytdlp::download_or_slice_candidate_video(
            "",
            Some(&full_mp4),
            8.0,
            20.0,
            &slice_mp4,
            &crate::ytdlp::CookieAuth::None,
        )
        .expect("local ffmpeg slice");

        let decoded_full = extract_pcm_mono_16k(&full_mp4).expect("extract full pcm");
        let decoded_slice = extract_pcm_mono_16k(&slice_mp4).expect("extract slice pcm");
        let estimated_local = estimate_slice_offset_sec(&decoded_full, &decoded_slice, 8.0);
        assert!(
            (estimated_local - 8.0).abs() <= 0.10,
            "expected local slice audio offset near 8.0s, got {estimated_local}"
        );

        // 2) Simulated -4.25s GOP/HLS segment keyframe snap (actual audio starts at 3.75s
        //    while nominal pad_start was 8.0s), verified through real AAC encode/decode.
        let shifted_mp4 = tmp_dir.join("slice_shifted.mp4");
        crate::ytdlp::download_or_slice_candidate_video(
            "",
            Some(&full_mp4),
            3.75,
            20.0,
            &shifted_mp4,
            &crate::ytdlp::CookieAuth::None,
        )
        .expect("shifted ffmpeg slice");
        let decoded_shifted = extract_pcm_mono_16k(&shifted_mp4).expect("extract shifted pcm");
        let estimated_shifted = estimate_slice_offset_sec(&decoded_full, &decoded_shifted, 8.0);
        assert!(
            (estimated_shifted - 3.75).abs() <= 0.05,
            "expected keyframe-shifted offset near 3.75s, got {estimated_shifted}"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn extract_pcm_window_and_windowed_sync_recovers_gop_shift_within_25ms() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_media_window_sync_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let full_wav = tmp_dir.join("full.wav");
        let full_ogg = tmp_dir.join("full.ogg");
        let full_mp4 = tmp_dir.join("full.mp4");
        let shifted_mp4 = tmp_dir.join("slice_shifted.mp4");

        let pcm = generate_non_periodic_pcm(28);
        write_wav_mono_16k(&full_wav, &pcm);

        crate::ytdlp::extract_or_synthesize_audio_ogg(&full_wav, &full_ogg, 28.0)
            .expect("build full opus ogg");

        let mk_mp4 = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:r=30:d=28",
                "-i",
            ])
            .arg(&full_wav)
            .args(["-c:v", "libx264", "-g", "90", "-c:a", "aac", "-shortest"])
            .arg(&full_mp4)
            .output()
            .expect("spawn ffmpeg");
        assert!(mk_mp4.status.success());

        crate::ytdlp::download_or_slice_candidate_video(
            "",
            Some(&full_mp4),
            5.77,
            24.0,
            &shifted_mp4,
            &crate::ytdlp::CookieAuth::None,
        )
        .expect("shifted slice");

        let (win_start, win_pcm) =
            extract_pcm_window_mono_16k(&full_ogg, 4.0, 10.0).expect("windowed pcm decode");
        assert!((win_start - 4.0).abs() < 1e-6);
        assert!(
            win_pcm.len() >= 150_000 && win_pcm.len() <= 170_000,
            "expected ~10s (~160k samples), got {}",
            win_pcm.len()
        );

        let estimated = estimate_slice_offset_windowed(&full_ogg, &shifted_mp4, 10.0);
        assert!(
            (estimated - 5.77).abs() <= 0.03,
            "expected windowed offset near 5.77s, got {estimated}"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn decode_wav_s16le_pcm_handles_streaming_unknown_size_and_extra_chunks() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&u32::MAX.to_le_bytes()); // streaming unknown RIFF size
        buf.extend_from_slice(b"WAVE");

        // Standard 16-byte fmt chunk
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&16_000u32.to_le_bytes());
        buf.extend_from_slice(&(16_000u32 * 2).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());

        // Odd-sized LIST metadata chunk (requires 1-byte pad alignment)
        buf.extend_from_slice(b"LIST");
        buf.extend_from_slice(&5u32.to_le_bytes());
        buf.extend_from_slice(b"INFO!");
        buf.push(0u8);

        // Streamed data chunk with 0xFFFFFFFF size sentinel
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        for s in [0i16, 16384i16, -16384i16, 32767i16, -32768i16] {
            buf.extend_from_slice(&s.to_le_bytes());
        }

        let decoded = decode_wav_s16le_pcm(&buf).expect("decode streaming wav");
        assert_eq!(decoded.len(), 5);
        assert!((decoded[0] - 0.0).abs() < 1e-6);
        assert!((decoded[1] - 0.5).abs() < 1e-6);
        assert!((decoded[2] + 0.5).abs() < 1e-6);
        assert!((decoded[3] - (32767.0 / 32768.0)).abs() < 1e-6);
        assert!((decoded[4] + 1.0).abs() < 1e-6);
    }
}
