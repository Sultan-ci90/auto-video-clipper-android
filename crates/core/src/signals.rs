const SAMPLE_RATE_HZ: usize = 16_000;
const EPSILON: f64 = 1e-12;
const HYPE_TOKENS: &[&str] = &[
    "wkwk", "anjir", "gg", "clip", "wtf", "lmao", "pog", "😂", "🔥",
];

fn slide_window_indices(len: usize, window_sec: usize, step_sec: usize) -> Vec<(usize, usize)> {
    if len == 0 || window_sec == 0 || step_sec == 0 {
        return Vec::new();
    }
    if len <= window_sec {
        return vec![(0, len)];
    }

    let mut windows = Vec::new();
    let mut start = 0;
    while start + window_sec <= len {
        windows.push((start, start + window_sec));
        start += step_sec;
    }
    if let Some(&(_, last_end)) = windows.last() {
        if last_end < len {
            windows.push((len - window_sec, len));
        }
    }
    windows
}

fn zscores(values: &[f64]) -> Vec<f64> {
    if values.is_empty() {
        return Vec::new();
    }
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    let variance = values
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / n;
    let std = variance.sqrt();
    if !std.is_finite() || std < EPSILON {
        return vec![0.0; values.len()];
    }
    values
        .iter()
        .map(|&v| {
            let z = (v - mean) / std;
            if z.is_finite() {
                z
            } else {
                0.0
            }
        })
        .collect()
}

fn window_means(buckets: &[f64], windows: &[(usize, usize)]) -> Vec<(f64, f64)> {
    windows
        .iter()
        .map(|&(start, end)| {
            let center = (start + end) as f64 / 2.0;
            let mean = buckets[start..end].iter().sum::<f64>() / (end - start) as f64;
            (center, mean)
        })
        .collect()
}

fn is_hype_message(text: &str, is_superchat: bool) -> bool {
    if is_superchat {
        return true;
    }
    let lower = text.to_lowercase();
    HYPE_TOKENS.iter().any(|tok| lower.contains(tok))
}

/// Computes rolling z-scores of 1-second RMS audio energy over mono 16 kHz PCM.
pub fn compute_rms_zscores(
    pcm_mono_16k: &[f32],
    window_sec: usize,
    step_sec: usize,
) -> Vec<(f64, f64)> {
    if pcm_mono_16k.is_empty() || window_sec == 0 || step_sec == 0 {
        return Vec::new();
    }

    let buckets: Vec<f64> = pcm_mono_16k
        .chunks(SAMPLE_RATE_HZ)
        .map(|chunk| {
            let mean_sq = chunk
                .iter()
                .map(|&s| {
                    let v = if s.is_finite() { s as f64 } else { 0.0 };
                    v * v
                })
                .sum::<f64>()
                / chunk.len() as f64;
            mean_sq.sqrt()
        })
        .collect();

    let windows = slide_window_indices(buckets.len(), window_sec, step_sec);
    let stats = window_means(&buckets, &windows);
    let energies: Vec<f64> = stats.iter().map(|&(_, e)| e).collect();
    let zs = zscores(&energies);

    stats
        .into_iter()
        .zip(zs)
        .map(|((center, _), z)| (center, z))
        .collect()
}

/// Computes rolling combined z-scores (`0.7 * msg_count + 0.3 * hype_hits`) for livechat.
pub fn compute_chat_zscores(
    messages: &[(f64, String, bool)],
    duration_sec: f64,
    window_sec: usize,
    step_sec: usize,
) -> Vec<(f64, f64)> {
    if messages.is_empty()
        || !duration_sec.is_finite()
        || duration_sec <= 0.0
        || window_sec == 0
        || step_sec == 0
    {
        return Vec::new();
    }

    let num_secs = duration_sec.ceil().max(1.0) as usize;
    let mut msg_counts = vec![0.0_f64; num_secs];
    let mut hype_counts = vec![0.0_f64; num_secs];

    for (ts, text, is_superchat) in messages {
        if !ts.is_finite() || *ts < 0.0 || *ts > duration_sec {
            continue;
        }
        let idx = (ts.floor() as usize).min(num_secs - 1);
        msg_counts[idx] += 1.0;
        if is_hype_message(text, *is_superchat) {
            hype_counts[idx] += 1.0;
        }
    }

    let windows = slide_window_indices(num_secs, window_sec, step_sec);
    let msg_stats = window_means(&msg_counts, &windows);
    let hype_stats = window_means(&hype_counts, &windows);

    let msg_vals: Vec<f64> = msg_stats.iter().map(|&(_, v)| v).collect();
    let hype_vals: Vec<f64> = hype_stats.iter().map(|&(_, v)| v).collect();
    let z_msg = zscores(&msg_vals);
    let z_hype = zscores(&hype_vals);

    msg_stats
        .into_iter()
        .zip(z_msg.into_iter().zip(z_hype))
        .map(|((center, _), (zm, zh))| (center, 0.7 * zm + 0.3 * zh))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_zscores_empty_and_constant_return_zero_without_nan() {
        assert!(compute_rms_zscores(&[], 10, 5).is_empty());
        assert!(compute_rms_zscores(&[0.1; 16_000 * 20], 0, 5).is_empty());
        assert!(compute_rms_zscores(&[0.1; 16_000 * 20], 10, 0).is_empty());

        let constant = vec![0.25_f32; 16_000 * 30];
        let out = compute_rms_zscores(&constant, 10, 5);
        assert_eq!(out.len(), 5);
        for (center, z) in out {
            assert!(center.is_finite());
            assert!(z.is_finite());
            assert!((z - 0.0).abs() < 1e-12);
        }
    }

    #[test]
    fn rms_zscores_detects_energy_spike_at_expected_window_center() {
        let mut pcm = vec![0.01_f32; 16_000 * 40];
        for sample in &mut pcm[16_000 * 15..16_000 * 25] {
            *sample = 0.85;
        }

        let out = compute_rms_zscores(&pcm, 10, 5);
        assert_eq!(out.len(), 7);
        assert!((out[0].0 - 5.0).abs() < 1e-9);
        assert!((out[1].0 - 10.0).abs() < 1e-9);

        let peak = out
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("non-empty windows");
        assert!((peak.0 - 20.0).abs() < 1e-9, "expected peak at 20.0, got {}", peak.0);
        assert!(peak.1 > 1.5, "expected z-score > 1.5, got {}", peak.1);
    }

    #[test]
    fn rms_zscores_detects_ac_sine_burst() {
        let mut pcm = vec![0.0_f32; 16_000 * 30];
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f32 / 16_000.0;
            let amp = if (10.0..20.0).contains(&t) { 0.8 } else { 0.02 };
            *sample = amp * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
        }
        let out = compute_rms_zscores(&pcm, 10, 5);
        let peak = out.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!((peak.0 - 15.0).abs() < 1e-9);
        assert!(peak.1 > 1.5);
    }

    #[test]
    fn rms_zscores_handles_short_nonempty_signal_without_nan() {
        let pcm = vec![0.5_f32; 16_000 * 3];
        let out = compute_rms_zscores(&pcm, 10, 5);
        assert_eq!(out.len(), 1);
        assert!((out[0].0 - 1.5).abs() < 1e-9);
        assert!((out[0].1 - 0.0).abs() < 1e-12);
    }

    #[test]
    fn chat_zscores_empty_or_nonpositive_duration_returns_empty() {
        assert!(compute_chat_zscores(&[], 60.0, 10, 5).is_empty());
        let msgs = vec![(5.0, "wkwk".to_string(), false)];
        assert!(compute_chat_zscores(&msgs, 0.0, 10, 5).is_empty());
        assert!(compute_chat_zscores(&msgs, -10.0, 10, 5).is_empty());
        assert!(compute_chat_zscores(&msgs, 40.0, 0, 5).is_empty());
        assert!(compute_chat_zscores(&msgs, 40.0, 10, 0).is_empty());
    }

    #[test]
    fn chat_zscores_combines_message_burst_and_hype_tokens_including_superchat() {
        let mut msgs = Vec::new();
        for sec in (0..40).step_by(2) {
            msgs.push((sec as f64 + 0.1, "hello stream".to_string(), false));
        }
        let hype_samples = [
            (21.0, "WKWKWK gila", false),
            (22.0, "ANJIRRR", false),
            (22.5, "GGWP", false),
            (23.0, "CLIP THIS", false),
            (24.0, "WTF", false),
            (25.0, "LMAO", false),
            (26.0, "POGGERS", false),
            (27.0, "mantap 😂", false),
            (28.0, "gacor 🔥", false),
            (29.0, "donasi nih bang", true),
        ];
        for (ts, text, sc) in hype_samples {
            msgs.push((ts, text.to_string(), sc));
        }

        let out = compute_chat_zscores(&msgs, 40.0, 10, 5);
        assert_eq!(out.len(), 7);
        for (center, z) in &out {
            assert!(center.is_finite() && z.is_finite());
        }
        let peak = out.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!(
            (peak.0 - 25.0).abs() < 1e-9,
            "expected peak at 25.0, got {}",
            peak.0
        );
        assert!(peak.1 > 1.5, "expected peak z > 1.5, got {}", peak.1);
    }

    #[test]
    fn chat_zscores_with_only_neutral_messages_produces_no_nan() {
        let mut msgs = vec![
            (1.0, "halo".to_string(), false),
            (35.0, "tes".to_string(), false),
        ];
        for i in 0..8 {
            msgs.push((12.0 + (i as f64) * 0.5, "biasa aja".to_string(), false));
        }
        let out = compute_chat_zscores(&msgs, 40.0, 10, 5);
        assert!(!out.is_empty());
        for (_, z) in &out {
            assert!(z.is_finite());
        }
        let peak = out.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!((peak.0 - 15.0).abs() < 1e-9);
    }
}
