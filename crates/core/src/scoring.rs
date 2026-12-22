use crate::types::{CandidateDraft, ChannelWeights, SignalScores, SubtitleCue};
use crate::{sanitize_finite_or, sanitize_nonneg, sanitize_unit};

const MAX_OVERLAP_IOU: f64 = 0.35;
const WEIGHT_EPS: f64 = 1e-12;

fn compute_final_score(scores: &SignalScores, weights: &ChannelWeights) -> f64 {
    let llm = sanitize_unit(scores.llm);
    let audio = sanitize_unit(scores.audio);
    let w_llm = sanitize_nonneg(weights.w_llm);
    let w_audio = sanitize_nonneg(weights.w_audio);

    match scores.chat {
        Some(chat_raw) => {
            let chat = sanitize_unit(chat_raw);
            let w_chat = sanitize_nonneg(weights.w_chat);
            let sum = w_llm + w_audio + w_chat;
            if sum > WEIGHT_EPS {
                (w_llm * llm + w_audio * audio + w_chat * chat) / sum
            } else {
                0.45 * llm + 0.25 * audio + 0.30 * chat
            }
        }
        None => {
            let sum = w_llm + w_audio;
            if sum > WEIGHT_EPS {
                (w_llm * llm + w_audio * audio) / sum
            } else {
                0.60 * llm + 0.40 * audio
            }
        }
    }
}

fn clamp_duration(start: f64, end: f64, min_dur: f64, max_dur: f64) -> (f64, f64) {
    let s = start.max(0.0);
    let mut e = end.max(s);
    if e - s < min_dur {
        e = s + min_dur;
    } else if e - s > max_dur {
        e = s + max_dur;
    }
    (s, e)
}

fn nearest_boundary(target: f64, candidates: &[f64]) -> Option<f64> {
    candidates
        .iter()
        .copied()
        .min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()))
}

fn collect_nearby_boundaries(
    cues: &[SubtitleCue],
    extract: fn(&SubtitleCue) -> f64,
    target: f64,
    snap_limit: f64,
) -> Vec<f64> {
    let mut bounds: Vec<f64> = cues
        .iter()
        .filter_map(|c| {
            let v = extract(c);
            if v.is_finite() {
                let clamped = v.max(0.0);
                if (clamped - target).abs() <= snap_limit {
                    return Some(clamped);
                }
            }
            None
        })
        .collect();
    bounds.sort_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()));
    bounds.truncate(128);
    bounds
}

fn snap_and_clamp_bounds(
    start: f64,
    end: f64,
    cues: &[SubtitleCue],
    min_dur: f64,
    max_dur: f64,
) -> (f64, f64) {
    let min_d = sanitize_finite_or(min_dur, 0.0).max(0.0);
    let max_d = sanitize_finite_or(max_dur, min_d.max(60.0)).max(min_d);
    let s0 = sanitize_finite_or(start, 0.0).max(0.0);
    let e0 = sanitize_finite_or(end, s0).max(s0);

    if cues.is_empty() {
        return clamp_duration(s0, e0, min_d, max_d);
    }

    let snap_limit = (max_d * 0.5).max(15.0);
    let nearby_starts = collect_nearby_boundaries(cues, |c| c.start_sec, s0, snap_limit);
    let nearby_ends = collect_nearby_boundaries(cues, |c| c.end_sec, e0, snap_limit);

    if nearby_starts.is_empty() && nearby_ends.is_empty() {
        return clamp_duration(s0, e0, min_d, max_d);
    }

    let mut best_pair: Option<(f64, f64)> = None;
    let mut best_cost = (f64::INFINITY, f64::INFINITY, f64::INFINITY);

    for &cs in &nearby_starts {
        for &ce in &nearby_ends {
            let dur = ce - cs;
            if dur + 1e-9 >= min_d && dur <= max_d + 1e-9 {
                let start_shift = (cs - s0).abs();
                let total_shift = start_shift + (ce - e0).abs();
                let cost = (total_shift, start_shift, cs);
                if cost.0 < best_cost.0 - 1e-9
                    || ((cost.0 - best_cost.0).abs() <= 1e-9
                        && (cost.1 < best_cost.1 - 1e-9
                            || ((cost.1 - best_cost.1).abs() <= 1e-9 && cost.2 < best_cost.2)))
                {
                    best_cost = cost;
                    best_pair = Some((cs, ce));
                }
            }
        }
    }

    if let Some((cs, ce)) = best_pair {
        return (cs, ce);
    }

    let snapped_start = nearest_boundary(s0, &nearby_starts).unwrap_or(s0);
    let snapped_end = nearest_boundary(e0, &nearby_ends)
        .unwrap_or(e0)
        .max(snapped_start);
    clamp_duration(snapped_start, snapped_end, min_d, max_d)
}

fn temporal_iou(a_start: f64, a_end: f64, b_start: f64, b_end: f64) -> f64 {
    let inter = (a_end.min(b_end) - a_start.max(b_start)).max(0.0);
    let union = (a_end.max(b_end) - a_start.min(b_start)).max(0.0);
    if union > 0.0 {
        inter / union
    } else if (a_start - b_start).abs() < 1e-9 {
        1.0
    } else {
        0.0
    }
}

/// Computes weighted final scores, applies learned trim deltas, snaps to subtitle cues,
/// sorts descending by `final_score`, and drops lower-scored candidates with `IoU > 0.35`.
pub fn fuse_and_dedupe_candidates(
    raw: Vec<CandidateDraft>,
    cues: &[SubtitleCue],
    weights: &ChannelWeights,
    min_dur: f64,
    max_dur: f64,
) -> Vec<CandidateDraft> {
    let start_delta = sanitize_finite_or(weights.mean_start_delta, 0.0);
    let end_delta = sanitize_finite_or(weights.mean_end_delta, 0.0);

    let mut scored: Vec<CandidateDraft> = raw
        .into_iter()
        .map(|mut cand| {
            cand.final_score = compute_final_score(&cand.scores, weights);
            let shifted_start = (cand.start_sec + start_delta).max(0.0);
            let shifted_end = (cand.end_sec + end_delta).max(shifted_start);
            let (snapped_start, snapped_end) =
                snap_and_clamp_bounds(shifted_start, shifted_end, cues, min_dur, max_dur);
            cand.start_sec = snapped_start;
            cand.end_sec = snapped_end;
            cand
        })
        .collect();

    scored.sort_by(|a, b| {
        b.final_score
            .total_cmp(&a.final_score)
            .then_with(|| a.start_sec.total_cmp(&b.start_sec))
    });

    let mut kept: Vec<CandidateDraft> = Vec::with_capacity(scored.len());
    for cand in scored {
        let overlaps = kept
            .iter()
            .any(|k| temporal_iou(cand.start_sec, cand.end_sec, k.start_sec, k.end_sec) > MAX_OVERLAP_IOU);
        if !overlaps {
            kept.push(cand);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{LayoutMode, SignalScores};

    fn make_draft(start: f64, end: f64, llm: f64, audio: f64, chat: Option<f64>) -> CandidateDraft {
        CandidateDraft {
            start_sec: start,
            end_sec: end,
            scores: SignalScores { llm, audio, chat },
            final_score: 0.0,
            reason: "reason".into(),
            hook_banner: "HOOK".into(),
            social_title: "title".into(),
            social_caption: "caption".into(),
            hashtags: vec!["#clip".into()],
            suggested_layout: LayoutMode::Auto,
        }
    }

    fn make_cues(bounds: &[(f64, f64)]) -> Vec<SubtitleCue> {
        bounds
            .iter()
            .enumerate()
            .map(|(i, &(s, e))| SubtitleCue {
                start_sec: s,
                end_sec: e,
                text: format!("cue {i}"),
                words: vec![],
            })
            .collect()
    }

    #[test]
    fn fuse_redistributes_weights_when_chat_is_none() {
        let weights = ChannelWeights::default_with_chat();
        let raw = vec![
            make_draft(10.0, 35.0, 1.0, 0.0, None),
            make_draft(80.0, 110.0, 0.5, 0.9, Some(0.8)),
        ];
        let out = fuse_and_dedupe_candidates(raw, &[], &weights, 20.0, 60.0);
        assert_eq!(out.len(), 2);

        let c_no_chat = out.iter().find(|c| c.scores.chat.is_none()).unwrap();
        let expected_no_chat = 0.45 / 0.70;
        assert!(
            (c_no_chat.final_score - expected_no_chat).abs() < 1e-6,
            "got {}, expected {}",
            c_no_chat.final_score,
            expected_no_chat
        );

        let c_with_chat = out.iter().find(|c| c.scores.chat.is_some()).unwrap();
        let expected_with_chat = 0.45 * 0.5 + 0.25 * 0.9 + 0.30 * 0.8;
        assert!((c_with_chat.final_score - expected_with_chat).abs() < 1e-6);
    }

    #[test]
    fn fuse_applies_trim_deltas_and_snaps_to_cue_boundaries() {
        let mut weights = ChannelWeights::default_without_chat();
        weights.mean_start_delta = -1.5;
        weights.mean_end_delta = 1.0;

        let cues = make_cues(&[
            (0.0, 9.5),
            (10.0, 19.5),
            (20.0, 29.5),
            (30.0, 39.8),
            (40.0, 50.0),
        ]);

        let raw = vec![
            make_draft(12.0, 38.0, 0.9, 0.8, None),
            make_draft(0.5, 29.0, 0.4, 0.4, None),
        ];

        let out = fuse_and_dedupe_candidates(raw, &cues, &weights, 20.0, 60.0);
        let best = &out[0];
        assert!((best.start_sec - 10.0).abs() < 1e-6);
        assert!((best.end_sec - 39.8).abs() < 1e-6);

        let out_no_cues = fuse_and_dedupe_candidates(
            vec![make_draft(0.5, 25.0, 0.9, 0.9, None)],
            &[],
            &weights,
            20.0,
            60.0,
        );
        assert!(out_no_cues[0].start_sec >= 0.0);
        assert!((out_no_cues[0].start_sec - 0.0).abs() < 1e-9);
    }

    #[test]
    fn fuse_enforces_min_and_max_duration_when_snapping() {
        let weights = ChannelWeights::default_without_chat();
        let cues = make_cues(&[
            (0.0, 10.0),
            (10.0, 20.0),
            (20.0, 30.0),
            (30.0, 40.0),
            (40.0, 50.0),
            (50.0, 60.0),
            (60.0, 70.0),
            (70.0, 80.0),
        ]);

        let raw = vec![
            make_draft(11.0, 24.0, 0.9, 0.9, None),
            make_draft(100.0, 185.0, 0.7, 0.7, None),
        ];

        let out = fuse_and_dedupe_candidates(raw, &cues, &weights, 20.0, 60.0);
        assert_eq!(out.len(), 2);
        for c in &out {
            let dur = c.end_sec - c.start_sec;
            assert!(
                dur >= 20.0 - 1e-6 && dur <= 60.0 + 1e-6,
                "duration {dur} out of [20, 60] for {:?}",
                c
            );
        }
        assert!((out[0].start_sec - 10.0).abs() < 1e-6);
        assert!((out[0].end_sec - 30.0).abs() < 1e-6);
    }

    #[test]
    fn fuse_sorts_descending_and_dedupes_iou_above_0_35() {
        let weights = ChannelWeights::default_without_chat();
        let raw = vec![
            make_draft(15.0, 45.0, 0.70, 0.70, None),
            make_draft(10.0, 40.0, 0.95, 0.95, None),
            make_draft(30.0, 60.0, 0.60, 0.60, None),
            make_draft(80.0, 110.0, 0.50, 0.50, None),
        ];

        let out = fuse_and_dedupe_candidates(raw, &[], &weights, 20.0, 60.0);
        assert_eq!(out.len(), 3);
        assert!((out[0].start_sec - 10.0).abs() < 1e-6);
        assert!((out[1].start_sec - 30.0).abs() < 1e-6);
        assert!((out[2].start_sec - 80.0).abs() < 1e-6);
        assert!(out[0].final_score >= out[1].final_score);
        assert!(out[1].final_score >= out[2].final_score);

        // Exact boundary check: [0, 27] vs [13, 40] -> inter = 14, union = 40 -> IoU = 0.35 (kept)
        // [0, 27] vs [12, 39] -> inter = 15, union = 39 -> IoU = 0.3846 > 0.35 (dropped)
        let boundary = vec![
            make_draft(0.0, 27.0, 0.90, 0.90, None),
            make_draft(12.0, 39.0, 0.80, 0.80, None),
            make_draft(13.0, 40.0, 0.70, 0.70, None),
        ];
        let boundary_out = fuse_and_dedupe_candidates(boundary, &[], &weights, 20.0, 60.0);
        assert_eq!(boundary_out.len(), 2);
        assert!((boundary_out[1].start_sec - 13.0).abs() < 1e-9);
    }
}
