use crate::types::{ChannelWeights, SignalScores};
use crate::{sanitize_finite_or, sanitize_nonneg, sanitize_unit};

const LEARNING_RATE: f64 = 0.05;
const MIN_WEIGHT: f64 = 0.10;
const MAX_WEIGHT: f64 = 0.80;
const TRIM_EMA_ALPHA: f64 = 0.20;
const EPS: f64 = 1e-12;

/// Projects `weights` onto `{ w in [lo, hi]^n : sum(w) = 1.0 }` via bounded simplex bisection.
fn project_bounded_simplex(weights: &mut [f64], lo: f64, hi: f64) {
    let min_w = weights.iter().copied().fold(f64::INFINITY, f64::min);
    let max_w = weights.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mut low = lo - max_w - 1.0;
    let mut high = hi - min_w + 1.0;

    for _ in 0..64 {
        let mid = 0.5 * (low + high);
        let sum: f64 = weights.iter().map(|&w| (w + mid).clamp(lo, hi)).sum();
        if sum < 1.0 {
            low = mid;
        } else {
            high = mid;
        }
    }

    let shift = 0.5 * (low + high);
    for w in weights.iter_mut() {
        *w = (*w + shift).clamp(lo, hi);
    }
}

/// Nudges active channel weights based on user approval/rejection and updates trim delta EMA.
pub fn update_weights_on_feedback(
    current: &ChannelWeights,
    scores: &SignalScores,
    approved: bool,
    trim_delta: Option<(f64, f64)>,
) -> ChannelWeights {
    let dir = if approved { 1.0 } else { -1.0 };
    let llm_s = sanitize_unit(scores.llm);
    let audio_s = sanitize_unit(scores.audio);

    let (w_llm, w_audio, w_chat) = match scores.chat {
        Some(chat_raw) => {
            let chat_s = sanitize_unit(chat_raw);
            let mut active = [
                sanitize_nonneg(current.w_llm),
                sanitize_nonneg(current.w_audio),
                sanitize_nonneg(current.w_chat),
            ];
            let sum: f64 = active.iter().sum();
            if sum > EPS {
                for w in &mut active {
                    *w /= sum;
                }
            } else {
                active = [0.45, 0.25, 0.30];
            }

            let mean = (llm_s + audio_s + chat_s) / 3.0;
            let s = [llm_s, audio_s, chat_s];
            for (w, &score) in active.iter_mut().zip(&s) {
                *w += dir * LEARNING_RATE * (score - mean);
            }
            project_bounded_simplex(&mut active, MIN_WEIGHT, MAX_WEIGHT);
            (active[0], active[1], active[2])
        }
        None => {
            let mut active = [
                sanitize_nonneg(current.w_llm),
                sanitize_nonneg(current.w_audio),
            ];
            let sum: f64 = active.iter().sum();
            if sum > EPS {
                for w in &mut active {
                    *w /= sum;
                }
            } else {
                active = [0.60, 0.40];
            }

            let mean = (llm_s + audio_s) / 2.0;
            let s = [llm_s, audio_s];
            for (w, &score) in active.iter_mut().zip(&s) {
                *w += dir * LEARNING_RATE * (score - mean);
            }
            project_bounded_simplex(&mut active, MIN_WEIGHT, MAX_WEIGHT);
            (active[0], active[1], 0.0)
        }
    };

    let base_start = sanitize_finite_or(current.mean_start_delta, 0.0);
    let base_end = sanitize_finite_or(current.mean_end_delta, 0.0);

    let (mean_start_delta, mean_end_delta) = match trim_delta {
        Some((ds, de)) => {
            let ds = sanitize_finite_or(ds, 0.0);
            let de = sanitize_finite_or(de, 0.0);
            (
                (1.0 - TRIM_EMA_ALPHA) * base_start + TRIM_EMA_ALPHA * ds,
                (1.0 - TRIM_EMA_ALPHA) * base_end + TRIM_EMA_ALPHA * de,
            )
        }
        None => (base_start, base_end),
    };

    ChannelWeights {
        w_llm,
        w_audio,
        w_chat,
        mean_start_delta,
        mean_end_delta,
        sample_count: current.sample_count.saturating_add(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_approval_nudges_dominant_signal_weight_and_normalizes() {
        let w = ChannelWeights::default_with_chat(); // 0.45, 0.25, 0.30
        let scores = SignalScores {
            llm: 0.5,
            audio: 0.95,
            chat: Some(0.90),
        };
        let next = update_weights_on_feedback(&w, &scores, true, Some((-1.5, 2.0)));
        assert!(next.w_audio > w.w_audio && next.w_chat > w.w_chat);
        assert!((next.w_llm + next.w_audio + next.w_chat - 1.0).abs() < 1e-6);
        assert!(next.mean_start_delta < 0.0 && next.mean_end_delta > 0.0);
        assert_eq!(next.sample_count, 1);
    }

    #[test]
    fn feedback_rejection_reduces_dominant_signal_weight_and_normalizes() {
        let w = ChannelWeights::default_with_chat(); // 0.45, 0.25, 0.30
        let scores = SignalScores {
            llm: 0.95,
            audio: 0.20,
            chat: Some(0.25),
        };
        let next = update_weights_on_feedback(&w, &scores, false, None);
        assert!(next.w_llm < w.w_llm);
        assert!(next.w_audio > w.w_audio && next.w_chat > w.w_chat);
        assert!((next.w_llm + next.w_audio + next.w_chat - 1.0).abs() < 1e-6);
        assert!((next.mean_start_delta - w.mean_start_delta).abs() < 1e-9);
        assert!((next.mean_end_delta - w.mean_end_delta).abs() < 1e-9);
        assert_eq!(next.sample_count, 1);
    }

    #[test]
    fn feedback_without_chat_keeps_w_chat_zero_and_normalizes_two_channels() {
        let w = ChannelWeights::default_with_chat();
        let scores = SignalScores {
            llm: 0.90,
            audio: 0.30,
            chat: None,
        };
        let next = update_weights_on_feedback(&w, &scores, true, None);
        assert!((next.w_chat - 0.0).abs() < 1e-12);
        assert!((next.w_llm + next.w_audio - 1.0).abs() < 1e-6);
        assert!(next.w_llm > 0.45 / 0.70);
    }

    #[test]
    fn feedback_clamps_weights_to_bounds_and_preserves_unit_sum() {
        let mut w = ChannelWeights::default_with_chat();
        let scores = SignalScores {
            llm: 1.0,
            audio: 0.0,
            chat: Some(0.0),
        };
        for _ in 0..100 {
            w = update_weights_on_feedback(&w, &scores, true, None);
        }
        assert!(w.w_llm <= 0.80 + 1e-9 && w.w_llm >= 0.10 - 1e-9);
        assert!(w.w_audio >= 0.10 - 1e-9 && w.w_audio <= 0.80 + 1e-9);
        assert!(w.w_chat >= 0.10 - 1e-9 && w.w_chat <= 0.80 + 1e-9);
        assert!((w.w_llm + w.w_audio + w.w_chat - 1.0).abs() < 1e-6);

        let mut w2 = ChannelWeights::default_without_chat();
        let scores2 = SignalScores {
            llm: 1.0,
            audio: 0.0,
            chat: None,
        };
        for _ in 0..100 {
            w2 = update_weights_on_feedback(&w2, &scores2, true, None);
        }
        assert!((w2.w_chat - 0.0).abs() < 1e-12);
        assert!(w2.w_llm <= 0.80 + 1e-9 && w2.w_audio >= 0.10 - 1e-9);
        assert!((w2.w_llm + w2.w_audio - 1.0).abs() < 1e-6);
    }
}
