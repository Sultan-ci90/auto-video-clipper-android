use std::fmt::Write as _;

pub use clipper_core::types::{DualSpeakerRects, FaceShot, SliceFramingAnalysis};
use clipper_core::types::{LayoutMode, NormalizedRect};
use serde::{Deserialize, Serialize};

use crate::yunet::{FaceBox, SampledFrame};

const VERTICAL_ASPECT_THRESHOLD: f64 = 0.65;
const SQUARE_ASPECT_THRESHOLD: f64 = 1.20;
const PIP_FACE_MAX_WIDTH: f64 = 0.26;
const PIP_CLUSTER_MIN_RATIO: f64 = 0.45;
const PIP_MAX_CENTER_SPREAD: f64 = 0.18;
const FOREGROUND_AREA_RATIO: f64 = 0.32;
const DEADZONE_NORM: f64 = 0.06;
const MIN_SHOT_HOLD_SEC: f64 = 1.5;
const MIN_SCENE_CUT_HOLD_SEC: f64 = 0.6;
const SPEAKER_SWITCH_RATIO: f64 = 1.25;
const SPEAKER_SWITCH_DELTA: f64 = 1.5;
const BRIEF_OCCLUSION_MAX_FRAMES: usize = 3;

fn default_content_center_x() -> f64 {
    0.5
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FramingPlan {
    PassthroughVertical,
    BlurredFit,
    SplitScreen {
        facecam: NormalizedRect,
        #[serde(default = "default_content_center_x")]
        content_center_x_norm: f64,
    },
    DualSpeakerSplit {
        upper: NormalizedRect,
        lower: NormalizedRect,
    },
    DynamicFace {
        shots: Vec<FaceShot>,
    },
}

impl FramingPlan {
    pub fn effective_layout_mode(&self) -> LayoutMode {
        match self {
            Self::PassthroughVertical => LayoutMode::PassthroughVertical,
            Self::BlurredFit => LayoutMode::Blur,
            Self::SplitScreen { .. } | Self::DualSpeakerSplit { .. } => LayoutMode::Split,
            Self::DynamicFace { shots } => {
                if shots.iter().any(|s| s.crop_center_x_norm.is_some()) {
                    LayoutMode::Face
                } else {
                    LayoutMode::Blur
                }
            }
        }
    }
}

fn median(vals: &mut [f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 0 {
        0.5 * (vals[mid - 1] + vals[mid])
    } else {
        vals[mid]
    }
}

fn pip_quadrant(cx: f64, cy: f64) -> Option<usize> {
    if cx < 0.38 && cy < 0.50 {
        Some(0) // top-left
    } else if cx > 0.62 && cy < 0.50 {
        Some(1) // top-right
    } else if cx < 0.38 && cy >= 0.50 {
        Some(2) // bottom-left
    } else if cx > 0.62 && cy >= 0.50 {
        Some(3) // bottom-right
    } else {
        None
    }
}

/// Computes an optimal horizontal crop center (`0.0..=1.0`) for the bottom 2/3 (`1080x1280`)
/// content panel in PiP Split-Screen so the crop shifts gently away from a left/right PiP box
/// without losing central gameplay or burned-in subtitles.
pub fn compute_pip_content_center_x(facecam: NormalizedRect, src_w: u32, src_h: u32) -> f64 {
    if src_w == 0 || src_h == 0 {
        return 0.5;
    }
    let gp_w_norm = ((src_h as f64 * (1080.0 / 1280.0)) / src_w as f64).min(1.0);
    let half_gp = gp_w_norm * 0.5;
    if half_gp >= 0.49 {
        return 0.5;
    }

    let fc_cx = facecam.x + facecam.w * 0.5;
    let max_nudge: f64 = 0.14;
    if fc_cx < 0.42 {
        let fc_right = (facecam.x + facecam.w).clamp(0.0, 1.0);
        let desired = (fc_right + 0.01) + half_gp;
        desired.clamp(0.5, (0.5_f64 + max_nudge).min(1.0 - half_gp))
    } else if fc_cx > 0.58 {
        let fc_left = facecam.x.clamp(0.0, 1.0);
        let desired = (fc_left - 0.01) - half_gp;
        desired.clamp((0.5_f64 - max_nudge).max(half_gp), 0.5)
    } else {
        0.5
    }
}

/// Detects a persistent corner/edge PiP facecam overlay (supporting both single-streamer cams
/// and multi-person reaction couch overlays) while rejecting symmetric studio multi-person shots.
pub fn detect_persistent_pip_facecam(
    frames: &[SampledFrame],
    src_w: u32,
    src_h: u32,
) -> Option<(NormalizedRect, f64)> {
    if frames.is_empty() || src_w == 0 || src_h == 0 {
        return None;
    }

    // Per quadrant: collect per-frame union bounds `(min_x, min_y, max_x, max_y, avg_w, avg_h, frame_idx)`
    let mut bucket_frames: [Vec<(f64, f64, f64, f64, f64, f64, usize)>; 4] =
        [Vec::new(), Vec::new(), Vec::new(), Vec::new()];

    for (fidx, frame) in frames.iter().enumerate() {
        let mut q_faces: [Vec<&FaceBox>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for face in &frame.faces {
            if !face.x.is_finite()
                || !face.y.is_finite()
                || face.w <= 0.0
                || face.h <= 0.0
                || face.w >= PIP_FACE_MAX_WIDTH
            {
                continue;
            }
            let cx = face.x + face.w * 0.5;
            let cy = face.y + face.h * 0.5;
            if let Some(q) = pip_quadrant(cx, cy) {
                q_faces[q].push(face);
            }
        }

        for q in 0..4 {
            if q_faces[q].is_empty() {
                continue;
            }
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut sum_w = 0.0;
            let mut sum_h = 0.0;
            for f in &q_faces[q] {
                min_x = min_x.min(f.x);
                min_y = min_y.min(f.y);
                max_x = max_x.max(f.x + f.w);
                max_y = max_y.max(f.y + f.h);
                sum_w += f.w;
                sum_h += f.h;
            }
            let n = q_faces[q].len() as f64;
            bucket_frames[q].push((min_x, min_y, max_x, max_y, sum_w / n, sum_h / n, fidx));
        }
    }

    let total_frames = frames.len();
    let (best_q, hits) = bucket_frames
        .iter()
        .enumerate()
        .max_by_key(|&(_, v)| v.len())?;

    if hits.is_empty() || (hits.len() as f64) < (total_frames as f64 * PIP_CLUSTER_MIN_RATIO) {
        return None;
    }

    let mut min_xs = Vec::with_capacity(hits.len());
    let mut min_ys = Vec::with_capacity(hits.len());
    let mut max_xs = Vec::with_capacity(hits.len());
    let mut max_ys = Vec::with_capacity(hits.len());
    let mut cxs = Vec::with_capacity(hits.len());
    let mut cys = Vec::with_capacity(hits.len());
    let mut ws = Vec::with_capacity(hits.len());
    let mut hs = Vec::with_capacity(hits.len());

    let mut min_cx = f64::INFINITY;
    let mut max_cx = f64::NEG_INFINITY;
    let mut min_cy = f64::INFINITY;
    let mut max_cy = f64::NEG_INFINITY;

    for &(x0, y0, x1, y1, aw, ah, _) in hits {
        let cx = 0.5 * (x0 + x1);
        let cy = 0.5 * (y0 + y1);
        min_cx = min_cx.min(cx);
        max_cx = max_cx.max(cx);
        min_cy = min_cy.min(cy);
        max_cy = max_cy.max(cy);
        min_xs.push(x0);
        min_ys.push(y0);
        max_xs.push(x1);
        max_ys.push(y1);
        cxs.push(cx);
        cys.push(cy);
        ws.push(aw);
        hs.push(ah);
    }

    if (max_cx - min_cx) > PIP_MAX_CENTER_SPREAD || (max_cy - min_cy) > PIP_MAX_CENTER_SPREAD {
        return None;
    }

    let med_min_x = median(&mut min_xs);
    let med_min_y = median(&mut min_ys);
    let med_max_x = median(&mut max_xs);
    let med_max_y = median(&mut max_ys);
    let med_cx = median(&mut cxs);
    let med_cy = median(&mut cys);
    let med_w = median(&mut ws);
    let med_h = median(&mut hs);

    // Anti-studio symmetry guard: if the opposite horizontal side repeatedly has a comparable-size
    // speaker at the same vertical eye-line, this is a multi-person studio shot, not a PiP overlay.
    let best_is_left = best_q == 0 || best_q == 2;
    let mut symmetric_cohost_hits = 0usize;
    for &(_, _, _, _, _, _, fidx) in hits {
        let has_opp_cohost = frames[fidx].faces.iter().any(|f| {
            let cx = f.x + f.w * 0.5;
            let cy = f.y + f.h * 0.5;
            let on_opp_side = if best_is_left { cx > 0.52 } else { cx < 0.48 };
            let same_eyeline = (cy - med_cy).abs() <= 0.18;
            let comparable_size = f.w >= med_w * 0.55 && f.w <= med_w * 2.2;
            on_opp_side && same_eyeline && comparable_size
        });
        if has_opp_cohost {
            symmetric_cohost_hits += 1;
        }
    }
    if (symmetric_cohost_hits as f64) >= (hits.len() as f64 * 0.30) {
        return None;
    }

    // Build union-based PiP box with natural head-and-shoulders padding matched gently toward 1080:640
    let span_w = (med_max_x - med_min_x).max(med_w);
    let pad_x = (span_w * 0.24).max(med_w * 0.72);
    let pad_top = med_h * 0.65;
    let pad_bot = med_h * 1.15;

    let raw_x0 = (med_min_x - pad_x).max(0.0);
    let raw_x1 = (med_max_x + pad_x).min(1.0);
    let raw_y0 = (med_min_y - pad_top).max(0.0);
    let raw_y1 = (med_max_y + pad_bot).min(1.0);

    let aspect_ratio = src_w as f64 / src_h as f64;
    let cam_w = (raw_x1 - raw_x0).max(med_w * 2.3).clamp(0.18, 0.38);
    let target_h = cam_w * aspect_ratio * (640.0 / 1080.0);
    let cam_h = (raw_y1 - raw_y0).max(target_h).clamp(0.18, 0.38);

    // Anchor horizontally around union center, snapping cleanly to outer edge if close
    let mut cam_x = (med_cx - cam_w * 0.5).clamp(0.0, 1.0 - cam_w);
    if best_is_left && cam_x < 0.03 {
        cam_x = 0.0;
    } else if !best_is_left && (1.0 - (cam_x + cam_w)) < 0.03 {
        cam_x = 1.0 - cam_w;
    }
    let union_cy = 0.5 * (raw_y0 + raw_y1);
    let cam_y = (union_cy - cam_h * 0.5).clamp(0.0, 1.0 - cam_h);

    let rect = NormalizedRect {
        x: cam_x,
        y: cam_y,
        w: cam_w,
        h: cam_h,
    };
    let content_cx = compute_pip_content_center_x(rect, src_w, src_h);
    Some((rect, content_cx))
}

fn foreground_faces(faces: &[FaceBox]) -> Vec<&FaceBox> {
    let valid: Vec<&FaceBox> = faces
        .iter()
        .filter(|f| f.w > 0.0 && f.h > 0.0 && f.x.is_finite() && f.y.is_finite())
        .collect();
    if valid.len() <= 1 {
        return valid;
    }

    let max_area = valid
        .iter()
        .map(|f| f.w * f.h)
        .fold(0.0_f64, f64::max);
    if max_area <= 0.0 {
        return valid;
    }

    let filtered: Vec<&FaceBox> = valid
        .iter()
        .copied()
        .filter(|f| (f.w * f.h) >= max_area * FOREGROUND_AREA_RATIO || f.activity >= 5.0)
        .collect();
    if filtered.is_empty() {
        valid
    } else {
        filtered
    }
}

/// Detects a 2-speaker podcast/talkshow setup (left & right separated speakers) and produces
/// balanced `1080x960` top/bottom portrait crop boxes without duplicate-face bleed.
pub fn detect_dual_speaker_split(
    frames: &[SampledFrame],
    src_w: u32,
    src_h: u32,
) -> Option<DualSpeakerRects> {
    if frames.is_empty() || src_w == 0 || src_h == 0 {
        return None;
    }

    let mut face_bearing_frames = 0usize;
    let mut left_cxs = Vec::new();
    let mut left_cys = Vec::new();
    let mut right_cxs = Vec::new();
    let mut right_cys = Vec::new();

    for frame in frames {
        let fg = foreground_faces(&frame.faces);
        if fg.is_empty() {
            continue;
        }
        face_bearing_frames += 1;

        if fg.len() != 2 {
            continue;
        }
        let (left, right) = if (fg[0].x + fg[0].w * 0.5) <= (fg[1].x + fg[1].w * 0.5) {
            (fg[0], fg[1])
        } else {
            (fg[1], fg[0])
        };
        let lcx = left.x + left.w * 0.5;
        let lcy = left.y + left.h * 0.5;
        let rcx = right.x + right.w * 0.5;
        let rcy = right.y + right.h * 0.5;
        if (rcx - lcx) >= 0.22 {
            left_cxs.push(lcx);
            left_cys.push(lcy);
            right_cxs.push(rcx);
            right_cys.push(rcy);
        }
    }

    let min_hits = (face_bearing_frames as f64 * 0.25).ceil().max(2.0) as usize;
    if left_cxs.len() < min_hits {
        return None;
    }

    let med_lcx = median(&mut left_cxs);
    let med_lcy = median(&mut left_cys);
    let med_rcx = median(&mut right_cxs);
    let med_rcy = median(&mut right_cys);
    let gap = (med_rcx - med_lcx).max(0.22);
    let mid_x = 0.5 * (med_lcx + med_rcx);

    let panel_aspect = 1080.0 / 960.0;
    let src_aspect = src_w as f64 / src_h as f64;
    let crop_w = (gap * 1.02).clamp(0.32, 0.46);
    let crop_h = (crop_w * src_aspect / panel_aspect).clamp(0.45, 0.88);
    let crop_w = (crop_h * panel_aspect / src_aspect).clamp(0.28, 0.48);

    let upper_x = (med_lcx - crop_w * 0.5)
        .min(mid_x + 0.02 - crop_w)
        .clamp(0.0, 1.0 - crop_w);
    let lower_x = (med_rcx - crop_w * 0.5)
        .max(mid_x - 0.02)
        .clamp(0.0, 1.0 - crop_w);
    let upper_y = (med_lcy - crop_h * 0.36).clamp(0.0, 1.0 - crop_h);
    let lower_y = (med_rcy - crop_h * 0.36).clamp(0.0, 1.0 - crop_h);

    Some(DualSpeakerRects {
        upper: NormalizedRect {
            x: upper_x,
            y: upper_y,
            w: crop_w,
            h: crop_h,
        },
        lower: NormalizedRect {
            x: lower_x,
            y: lower_y,
            w: crop_w,
            h: crop_h,
        },
    })
}

fn targets_match(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => (x - y).abs() < 1e-6,
        _ => false,
    }
}

fn coalesce_shots(shots: &mut Vec<FaceShot>) {
    let mut merged: Vec<FaceShot> = Vec::with_capacity(shots.len());
    for shot in shots.drain(..) {
        if let Some(last) = merged.last_mut() {
            if targets_match(last.crop_center_x_norm, shot.crop_center_x_norm) {
                last.end_sec = shot.end_sec;
                continue;
            }
        }
        merged.push(shot);
    }
    *shots = merged;
}

#[derive(Debug, Clone)]
struct SpeakerTrack {
    cx: f64,
    area: f64,
    rolling_activity: f64,
    last_seen_idx: usize,
}

fn smooth_scene_shots(
    mut scene_shots: Vec<FaceShot>,
    min_hold_sec: f64,
) -> Vec<FaceShot> {
    coalesce_shots(&mut scene_shots);
    while scene_shots.len() > 1 {
        let shortest = scene_shots
            .iter()
            .enumerate()
            .filter(|(_, s)| (s.end_sec - s.start_sec) < min_hold_sec - 1e-6)
            .min_by(|(_, a), (_, b)| (a.end_sec - a.start_sec).total_cmp(&(b.end_sec - b.start_sec)))
            .map(|(idx, _)| idx);

        let Some(idx) = shortest else {
            break;
        };

        let removed = scene_shots.remove(idx);
        if idx > 0 {
            scene_shots[idx - 1].end_sec = removed.end_sec;
        } else {
            scene_shots[0].start_sec = removed.start_sec;
        }
        coalesce_shots(&mut scene_shots);
    }
    scene_shots
}

/// Builds active-speaker dynamic `FaceShot` timeline respecting hard camera cuts, brief
/// occlusions, mouth-motion speaker selection, and optional wide-group Blur fallback (`Auto`).
pub fn build_active_speaker_shots(
    src_w: u32,
    src_h: u32,
    frames: &[SampledFrame],
    clip_dur: f64,
    allow_wide_group_blur: bool,
) -> Vec<FaceShot> {
    if frames.is_empty() || clip_dur <= 0.0 {
        return vec![FaceShot {
            start_sec: 0.0,
            end_sec: clip_dur.max(0.0),
            crop_center_x_norm: None,
        }];
    }

    let crop_w_norm = ((src_h as f64 * (9.0 / 16.0)) / src_w as f64).min(1.0);
    let half_crop = crop_w_norm * 0.5;
    let n = frames.len();
    let dt = clip_dur / n as f64;
    let min_switch_frames = ((MIN_SHOT_HOLD_SEC / dt).round() as usize).max(1);

    // Split frame indices into scenes delimited by `is_scene_cut == true`.
    let mut scene_ranges: Vec<(usize, usize)> = Vec::new();
    let mut scene_start = 0usize;
    for (idx, frame) in frames.iter().enumerate().skip(1) {
        if frame.is_scene_cut {
            scene_ranges.push((scene_start, idx));
            scene_start = idx;
        }
    }
    scene_ranges.push((scene_start, n));

    let mut all_shots: Vec<FaceShot> = Vec::new();

    for (s_start, s_end) in scene_ranges {
        let mut tracks: Vec<SpeakerTrack> = Vec::new();
        let mut active_track_idx: Option<usize> = None;
        let mut active_hold_frames: usize = 0;
        let mut locked_x: Option<f64> = None;
        let mut dropout_streak: usize = 0;

        let mut scene_shots: Vec<FaceShot> = Vec::with_capacity(s_end - s_start);

        for fidx in s_start..s_end {
            let fg = foreground_faces(&frames[fidx].faces);
            let frame_start = fidx as f64 * dt;
            let frame_end = if fidx + 1 == n {
                clip_dur
            } else {
                (fidx + 1) as f64 * dt
            };

            if fg.is_empty() {
                dropout_streak += 1;
                let target = if dropout_streak <= BRIEF_OCCLUSION_MAX_FRAMES {
                    locked_x
                } else {
                    locked_x = None;
                    active_track_idx = None;
                    None
                };
                scene_shots.push(FaceShot {
                    start_sec: frame_start,
                    end_sec: frame_end,
                    crop_center_x_norm: target,
                });
                continue;
            }
            dropout_streak = 0;

            // Update horizontal speaker tracks with exponential moving activity score
            let mut matched_tracks: Vec<(usize, &FaceBox)> = Vec::with_capacity(fg.len());
            for face in &fg {
                let cx = face.x + face.w * 0.5;
                let area = face.w * face.h;
                let existing = tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| fidx.saturating_sub(t.last_seen_idx) <= 6 && (t.cx - cx).abs() <= 0.11)
                    .min_by(|(_, a), (_, b)| (a.cx - cx).abs().total_cmp(&(b.cx - cx).abs()))
                    .map(|(idx, _)| idx);

                let tid = if let Some(idx) = existing {
                    let tr = &mut tracks[idx];
                    tr.cx = 0.65 * tr.cx + 0.35 * cx;
                    tr.area = 0.70 * tr.area + 0.30 * area;
                    tr.rolling_activity = 0.60 * tr.rolling_activity + 0.40 * face.activity;
                    tr.last_seen_idx = fidx;
                    idx
                } else {
                    let idx = tracks.len();
                    tracks.push(SpeakerTrack {
                        cx,
                        area,
                        rolling_activity: face.activity,
                        last_seen_idx: fidx,
                    });
                    idx
                };
                matched_tracks.push((tid, face));
            }

            let min_cx = fg.iter().map(|f| f.x + f.w * 0.5).fold(f64::INFINITY, f64::min);
            let max_cx = fg.iter().map(|f| f.x + f.w * 0.5).fold(f64::NEG_INFINITY, f64::max);
            let max_w = fg.iter().map(|f| f.w).fold(0.0_f64, f64::max);
            let avg_w = fg.iter().map(|f| f.w).sum::<f64>() / fg.len() as f64;
            let max_area = fg.iter().map(|f| f.w * f.h).fold(1e-6_f64, f64::max);

            let is_wide_group = fg.len() >= 3
                && ((max_cx - min_cx) > crop_w_norm * 1.05 || max_w < 0.075);

            let raw_target = if allow_wide_group_blur && is_wide_group {
                active_track_idx = None;
                active_hold_frames = 0;
                None
            } else if fg.len() == 1 {
                let (tid, f) = matched_tracks[0];
                active_track_idx = Some(tid);
                active_hold_frames += 1;
                Some((f.x + f.w * 0.5).clamp(half_crop, 1.0 - half_crop))
            } else if fg.len() == 2 && (max_cx - min_cx + avg_w) <= crop_w_norm * 0.92 {
                // Both speakers fit cleanly inside a single 9:16 frame
                active_track_idx = None;
                active_hold_frames += 1;
                Some((0.5 * (min_cx + max_cx)).clamp(half_crop, 1.0 - half_crop))
            } else {
                // Multi-speaker shot: select the actively speaking track using smoothed mouth activity
                let score_of = |tid: usize| -> f64 {
                    let tr = &tracks[tid];
                    tr.rolling_activity + 1.2 * (tr.area / max_area)
                };

                let best_present = matched_tracks
                    .iter()
                    .map(|&(tid, _)| (tid, score_of(tid)))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(tid, score)| (tid, score));

                let chosen_tid = match (active_track_idx, best_present) {
                    (Some(cur), Some((best, best_score))) => {
                        let cur_present = matched_tracks.iter().any(|&(t, _)| t == cur);
                        if !cur_present {
                            active_hold_frames = 0;
                            Some(best)
                        } else if best == cur {
                            active_hold_frames += 1;
                            Some(cur)
                        } else {
                            let cur_score = score_of(cur);
                            let clearly_louder = best_score
                                >= cur_score * SPEAKER_SWITCH_RATIO + SPEAKER_SWITCH_DELTA;
                            if active_hold_frames >= min_switch_frames && clearly_louder {
                                active_hold_frames = 0;
                                Some(best)
                            } else {
                                active_hold_frames += 1;
                                Some(cur)
                            }
                        }
                    }
                    (None, Some((best, _))) => {
                        active_hold_frames = 1;
                        Some(best)
                    }
                    _ => None,
                };

                active_track_idx = chosen_tid;
                chosen_tid.map(|tid| tracks[tid].cx.clamp(half_crop, 1.0 - half_crop))
            };

            let next = match (locked_x, raw_target) {
                (Some(prev), Some(curr)) if (curr - prev).abs() < DEADZONE_NORM => Some(prev),
                (_, target) => target,
            };
            locked_x = next;

            scene_shots.push(FaceShot {
                start_sec: frame_start,
                end_sec: frame_end,
                crop_center_x_norm: next,
            });
        }

        let smoothed = smooth_scene_shots(scene_shots, MIN_SHOT_HOLD_SEC);
        all_shots.extend(smoothed);
    }

    // Coalesce identical targets across scene cuts and absorb ultra-brief flash frames (<0.6s)
    smooth_scene_shots(all_shots, MIN_SCENE_CUT_HOLD_SEC)
}

/// Computes the complete reusable `SliceFramingAnalysis` for a prepared candidate slice across
/// `0.0..slice_duration_sec`, powering 1:1 live Studio 9:16 preview and zero-recompute renders.
pub fn plan_slice_framing_analysis(
    src_w: u32,
    src_h: u32,
    frames: &[SampledFrame],
    slice_duration_sec: f64,
) -> SliceFramingAnalysis {
    let dur = if slice_duration_sec.is_finite() && slice_duration_sec > 0.0 {
        slice_duration_sec
    } else {
        0.0
    };

    if src_w == 0 || src_h == 0 {
        return SliceFramingAnalysis {
            source_width: src_w,
            source_height: src_h,
            slice_duration_sec: dur,
            auto_recommended_layout: LayoutMode::Blur,
            detected_pip_facecam: None,
            pip_content_center_x_norm: 0.5,
            detected_dual_speaker: None,
            face_tracking_shots: vec![FaceShot {
                start_sec: 0.0,
                end_sec: dur,
                crop_center_x_norm: None,
            }],
            auto_hybrid_shots: vec![FaceShot {
                start_sec: 0.0,
                end_sec: dur,
                crop_center_x_norm: None,
            }],
        };
    }

    let aspect = src_w as f64 / src_h as f64;
    if aspect <= VERTICAL_ASPECT_THRESHOLD {
        return SliceFramingAnalysis {
            source_width: src_w,
            source_height: src_h,
            slice_duration_sec: dur,
            auto_recommended_layout: LayoutMode::PassthroughVertical,
            detected_pip_facecam: None,
            pip_content_center_x_norm: 0.5,
            detected_dual_speaker: None,
            face_tracking_shots: Vec::new(),
            auto_hybrid_shots: Vec::new(),
        };
    }

    if aspect <= SQUARE_ASPECT_THRESHOLD {
        return SliceFramingAnalysis {
            source_width: src_w,
            source_height: src_h,
            slice_duration_sec: dur,
            auto_recommended_layout: LayoutMode::Blur,
            detected_pip_facecam: None,
            pip_content_center_x_norm: 0.5,
            detected_dual_speaker: None,
            face_tracking_shots: Vec::new(),
            auto_hybrid_shots: Vec::new(),
        };
    }

    let pip = detect_persistent_pip_facecam(frames, src_w, src_h);
    let (detected_pip_facecam, pip_content_center_x_norm) = match pip {
        Some((rect, cx)) => (Some(rect), cx),
        None => (None, 0.5),
    };
    let detected_dual_speaker = if detected_pip_facecam.is_none() {
        detect_dual_speaker_split(frames, src_w, src_h)
    } else {
        None
    };

    let face_tracking_shots = build_active_speaker_shots(src_w, src_h, frames, dur, false);
    let auto_hybrid_shots = build_active_speaker_shots(src_w, src_h, frames, dur, true);

    let auto_recommended_layout = if detected_pip_facecam.is_some() {
        LayoutMode::Split
    } else if auto_hybrid_shots
        .iter()
        .any(|s| s.crop_center_x_norm.is_some())
    {
        LayoutMode::Face
    } else {
        LayoutMode::Blur
    };

    SliceFramingAnalysis {
        source_width: src_w,
        source_height: src_h,
        slice_duration_sec: dur,
        auto_recommended_layout,
        detected_pip_facecam,
        pip_content_center_x_norm,
        detected_dual_speaker,
        face_tracking_shots,
        auto_hybrid_shots,
    }
}

/// Clips slice-relative `FaceShot`s into a `0.0`-based clip timeline over `[rel_start, rel_end]`.
pub fn clip_shots_to_window(shots: &[FaceShot], rel_start: f64, rel_end: f64) -> Vec<FaceShot> {
    let start_bound = rel_start.max(0.0);
    let end_bound = rel_end.max(start_bound + 0.05);
    let dur = end_bound - start_bound;

    let mut out = Vec::new();
    for s in shots {
        if s.end_sec <= start_bound || s.start_sec >= end_bound {
            continue;
        }
        let cs = (s.start_sec.max(start_bound) - start_bound).max(0.0);
        let ce = (s.end_sec.min(end_bound) - start_bound).clamp(cs, dur);
        if ce > cs + 1e-4 {
            out.push(FaceShot {
                start_sec: cs,
                end_sec: ce,
                crop_center_x_norm: s.crop_center_x_norm,
            });
        }
    }

    if out.is_empty() {
        out.push(FaceShot {
            start_sec: 0.0,
            end_sec: dur,
            crop_center_x_norm: None,
        });
    } else {
        // Snap boundaries so the full `[0.0, dur]` window is covered seamlessly.
        out[0].start_sec = 0.0;
        if let Some(last) = out.last_mut() {
            last.end_sec = dur;
        }
        coalesce_shots(&mut out);
    }
    out
}

/// Resolves a clip-relative `FramingPlan` from a precomputed `SliceFramingAnalysis` over `[rel_start, rel_end]`.
pub fn resolve_plan_from_slice_analysis(
    analysis: &SliceFramingAnalysis,
    requested: LayoutMode,
    manual_facecam: Option<NormalizedRect>,
    rel_start: f64,
    rel_end: f64,
) -> FramingPlan {
    let src_w = analysis.source_width;
    let src_h = analysis.source_height;
    if src_w == 0 || src_h == 0 {
        return FramingPlan::BlurredFit;
    }

    let aspect = src_w as f64 / src_h as f64;
    match requested {
        LayoutMode::Blur => return FramingPlan::BlurredFit,
        LayoutMode::PassthroughVertical => return FramingPlan::PassthroughVertical,
        _ => {}
    }
    if aspect <= VERTICAL_ASPECT_THRESHOLD {
        return FramingPlan::PassthroughVertical;
    }
    if aspect <= SQUARE_ASPECT_THRESHOLD && matches!(requested, LayoutMode::Auto | LayoutMode::Face) {
        return FramingPlan::BlurredFit;
    }

    if requested == LayoutMode::Split {
        if let Some(manual) = manual_facecam {
            let content_cx = compute_pip_content_center_x(manual, src_w, src_h);
            return FramingPlan::SplitScreen {
                facecam: manual,
                content_center_x_norm: content_cx,
            };
        }
        if let Some(pip) = analysis.detected_pip_facecam {
            return FramingPlan::SplitScreen {
                facecam: pip,
                content_center_x_norm: analysis.pip_content_center_x_norm,
            };
        }
        if let Some(dual) = analysis.detected_dual_speaker {
            return FramingPlan::DualSpeakerSplit {
                upper: dual.upper,
                lower: dual.lower,
            };
        }
        let shots = clip_shots_to_window(&analysis.face_tracking_shots, rel_start, rel_end);
        return if shots.iter().any(|s| s.crop_center_x_norm.is_some()) {
            FramingPlan::DynamicFace { shots }
        } else {
            FramingPlan::BlurredFit
        };
    }

    if requested == LayoutMode::Auto {
        if let Some(pip) = analysis.detected_pip_facecam {
            let facecam = manual_facecam.unwrap_or(pip);
            let content_cx = compute_pip_content_center_x(facecam, src_w, src_h);
            return FramingPlan::SplitScreen {
                facecam,
                content_center_x_norm: content_cx,
            };
        }
        let shots = clip_shots_to_window(&analysis.auto_hybrid_shots, rel_start, rel_end);
        return if shots.iter().any(|s| s.crop_center_x_norm.is_some()) {
            FramingPlan::DynamicFace { shots }
        } else {
            FramingPlan::BlurredFit
        };
    }

    // Explicit `LayoutMode::Face`
    let shots = clip_shots_to_window(&analysis.face_tracking_shots, rel_start, rel_end);
    FramingPlan::DynamicFace { shots }
}

/// Selects a safe `9:16` framing strategy directly from sampled faces (backward-compatible helper).
pub fn plan_framing_strategy(
    src_w: u32,
    src_h: u32,
    requested: LayoutMode,
    sampled_faces: &[Vec<FaceBox>],
    manual_facecam: Option<NormalizedRect>,
    clip_dur: f64,
) -> FramingPlan {
    let frames: Vec<SampledFrame> = sampled_faces
        .iter()
        .map(|faces| SampledFrame {
            faces: faces.clone(),
            is_scene_cut: false,
        })
        .collect();
    plan_framing_strategy_detailed(src_w, src_h, requested, &frames, manual_facecam, clip_dur)
}

/// Selects a safe `9:16` framing strategy from detailed sampled frames (including landmarks,
/// mouth activity, and scene cuts).
pub fn plan_framing_strategy_detailed(
    src_w: u32,
    src_h: u32,
    requested: LayoutMode,
    sampled_frames: &[SampledFrame],
    manual_facecam: Option<NormalizedRect>,
    clip_dur: f64,
) -> FramingPlan {
    let dur = if clip_dur.is_finite() && clip_dur > 0.0 {
        clip_dur
    } else {
        0.0
    };
    let analysis = plan_slice_framing_analysis(src_w, src_h, sampled_frames, dur);
    resolve_plan_from_slice_analysis(&analysis, requested, manual_facecam, 0.0, dur)
}

fn rect_to_even_crop(rect: NormalizedRect, w: u32, h: u32) -> (u32, u32, u32, u32) {
    let rx = if rect.x.is_finite() { rect.x } else { 0.02 };
    let ry = if rect.y.is_finite() { rect.y } else { 0.02 };
    let rw = if rect.w.is_finite() { rect.w } else { 0.28 };
    let rh = if rect.h.is_finite() { rect.h } else { 0.28 };
    let cx = ((rx.clamp(0.0, 0.95) * w as f64).round() as u32 / 2 * 2).min(w - 2);
    let cy = ((ry.clamp(0.0, 0.95) * h as f64).round() as u32 / 2 * 2).min(h - 2);
    let cw = (((rw.clamp(0.05, 1.0) * w as f64).round() as u32 / 2 * 2).clamp(2, w - cx)).max(2);
    let ch = (((rh.clamp(0.05, 1.0) * h as f64).round() as u32 / 2 * 2).clamp(2, h - cy)).max(2);
    (cw, ch, cx, cy)
}

/// Generates a memory-light FFmpeg filtergraph string using a 2-layer `overlay=enable='between(t,...)'`
/// architecture (no `split`+`trim`+`concat`) and relative `ass=<ass_rel_path>:fontsdir=<fonts_rel_dir>`.
pub fn build_filtergraph_script(
    plan: &FramingPlan,
    src_w: u32,
    src_h: u32,
    ass_rel_path: &str,
    fonts_rel_dir: &str,
) -> String {
    let w = src_w.max(2);
    let h = src_h.max(2);
    let ass_suffix = format!("ass={ass_rel_path}:fontsdir={fonts_rel_dir},format=yuv420p[vout]");

    match plan {
        FramingPlan::PassthroughVertical => format!(
            "[0:v]scale=1080:1920:force_original_aspect_ratio=decrease,pad=1080:1920:(ow-iw)/2:(oh-ih)/2:black,setsar=1,{ass_suffix}"
        ),
        FramingPlan::BlurredFit => format!(
            "[0:v]split=2[bg_src][fit_src];\n\
             [bg_src]scale=1080:1920:force_original_aspect_ratio=increase,crop=1080:1920,boxblur=24:2[bg];\n\
             [fit_src]scale=1080:1920:force_original_aspect_ratio=decrease,setsar=1[fit];\n\
             [bg][fit]overlay=(W-w)/2:(H-h)/2,setsar=1,{ass_suffix}"
        ),
        FramingPlan::SplitScreen {
            facecam,
            content_center_x_norm,
        } => {
            let (fc_w, fc_h, fc_x, fc_y) = rect_to_even_crop(*facecam, w, h);

            let (gp_w, gp_h) = if (w as f64 / h as f64) >= (1080.0 / 1280.0) {
                let cw = ((h as f64 * (1080.0 / 1280.0)).round() as u32 / 2 * 2).clamp(2, w);
                (cw, (h / 2 * 2).max(2))
            } else {
                let ch = ((w as f64 * (1280.0 / 1080.0)).round() as u32 / 2 * 2).clamp(2, h);
                ((w / 2 * 2).max(2), ch)
            };
            let cx_norm = if content_center_x_norm.is_finite() {
                content_center_x_norm.clamp(0.0, 1.0)
            } else {
                0.5
            };
            let max_gp_x = (w - gp_w) as f64;
            let gp_x = (((cx_norm * w as f64) - (gp_w as f64 * 0.5))
                .round()
                .clamp(0.0, max_gp_x) as u32)
                / 2
                * 2;
            let gp_y = (h - gp_h) / 2;

            format!(
                "[0:v]split=2[cam_src][game_src];\n\
                 [cam_src]crop={fc_w}:{fc_h}:{fc_x}:{fc_y},scale=1080:640:force_original_aspect_ratio=increase,crop=1080:640,setsar=1[top];\n\
                 [game_src]crop={gp_w}:{gp_h}:{gp_x}:{gp_y},scale=1080:1280:force_original_aspect_ratio=increase,crop=1080:1280,setsar=1[bot];\n\
                 [top][bot]vstack=inputs=2,setsar=1,{ass_suffix}"
            )
        }
        FramingPlan::DualSpeakerSplit { upper, lower } => {
            let (uw, uh, ux, uy) = rect_to_even_crop(*upper, w, h);
            let (lw, lh, lx, ly) = rect_to_even_crop(*lower, w, h);

            format!(
                "[0:v]split=2[up_src][lo_src];\n\
                 [up_src]crop={uw}:{uh}:{ux}:{uy},scale=1080:960:force_original_aspect_ratio=increase,crop=1080:960,setsar=1[top];\n\
                 [lo_src]crop={lw}:{lh}:{lx}:{ly},scale=1080:960:force_original_aspect_ratio=increase,crop=1080:960,setsar=1[bot];\n\
                 [top][bot]vstack=inputs=2,setsar=1,{ass_suffix}"
            )
        }
        FramingPlan::DynamicFace { shots } => {
            let crop_h = (h / 2 * 2).max(2);
            let crop_w = ((h as f64 * (9.0 / 16.0)).round() as u32 / 2 * 2).clamp(2, w);
            let crop_y = (h - crop_h) / 2;
            let max_x = (w - crop_w) as f64;

            let active: Vec<(f64, f64, u32)> = shots
                .iter()
                .filter_map(|s| {
                    let cx = s.crop_center_x_norm?;
                    let px = ((cx * w as f64) - (crop_w as f64 * 0.5))
                        .round()
                        .clamp(0.0, max_x) as u32;
                    Some((s.start_sec.max(0.0), s.end_sec.max(s.start_sec), px))
                })
                .collect();

            if active.is_empty() {
                return build_filtergraph_script(
                    &FramingPlan::BlurredFit,
                    w,
                    h,
                    ass_rel_path,
                    fonts_rel_dir,
                );
            }

            let mut x_expr = active.last().unwrap().2.to_string();
            for &(s, e, px) in active.iter().rev().skip(1) {
                x_expr = format!("if(between(t,{s:.3},{e:.3}),{px},{x_expr})");
            }

            let mut enable_expr = String::new();
            for (idx, &(s, e, _)) in active.iter().enumerate() {
                if idx > 0 {
                    enable_expr.push('+');
                }
                let _ = write!(enable_expr, "between(t,{s:.3},{e:.3})");
            }

            format!(
                "[0:v]split=3[bg_src][fit_src][crop_src];\n\
                 [bg_src]scale=1080:1920:force_original_aspect_ratio=increase,crop=1080:1920,boxblur=24:2[bg];\n\
                 [fit_src]scale=1080:1920:force_original_aspect_ratio=decrease,setsar=1[fit];\n\
                 [bg][fit]overlay=(W-w)/2:(H-h)/2,setsar=1[layer0];\n\
                 [crop_src]crop=w={crop_w}:h={crop_h}:x='{x_expr}':y={crop_y},scale=1080:1920,setsar=1[fg_face];\n\
                 [layer0][fg_face]overlay=enable='{enable_expr}',setsar=1,{ass_suffix}"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(cx: f64, cy: f64, w: f64, h: f64) -> FaceBox {
        FaceBox {
            x: cx - w * 0.5,
            y: cy - h * 0.5,
            w,
            h,
            score: 0.95,
            landmarks: None,
            activity: 0.0,
        }
    }

    fn talking_face(cx: f64, cy: f64, w: f64, h: f64, activity: f64) -> FaceBox {
        FaceBox {
            x: cx - w * 0.5,
            y: cy - h * 0.5,
            w,
            h,
            score: 0.95,
            landmarks: None,
            activity,
        }
    }

    #[test]
    fn aspect_guard_passthroughs_vertical_and_blur_fits_square() {
        let vertical = plan_framing_strategy(1080, 1920, LayoutMode::Auto, &[], None, 10.0);
        assert_eq!(vertical, FramingPlan::PassthroughVertical);

        let vertical_even_when_face =
            plan_framing_strategy(1080, 1920, LayoutMode::Face, &[], None, 10.0);
        assert_eq!(vertical_even_when_face, FramingPlan::PassthroughVertical);

        let vertical_explicit_blur =
            plan_framing_strategy(1080, 1920, LayoutMode::Blur, &[], None, 10.0);
        assert_eq!(vertical_explicit_blur, FramingPlan::BlurredFit);

        let square = plan_framing_strategy(1080, 1080, LayoutMode::Auto, &[], None, 10.0);
        assert_eq!(square, FramingPlan::BlurredFit);

        let four_by_five = plan_framing_strategy(1080, 1350, LayoutMode::Face, &[], None, 10.0);
        assert_eq!(four_by_five, FramingPlan::BlurredFit);
    }

    #[test]
    fn active_speaker_tracking_switches_between_two_podcast_speakers_and_auto_blurs_four_person_wide_cut() {
        // 3 fps over 12s (36 frames):
        // 0..4s (frames 0..12): 2-person shot, left speaker talking (cx=0.28)
        // 4..8s (frames 12..24): 2-person shot, right speaker talking (cx=0.68)
        // 8..12s (frames 24..36): hard scene cut to 4-person wide sofa (cx=0.17, 0.35, 0.64, 0.84)
        let mut frames = Vec::new();
        for i in 0..12 {
            frames.push(SampledFrame {
                faces: vec![
                    talking_face(0.28, 0.34, 0.12, 0.22, 18.0),
                    talking_face(0.68, 0.35, 0.12, 0.22, 1.0),
                ],
                is_scene_cut: i == 0,
            });
        }
        for _ in 12..24 {
            frames.push(SampledFrame {
                faces: vec![
                    talking_face(0.28, 0.34, 0.12, 0.22, 1.0),
                    talking_face(0.68, 0.35, 0.12, 0.22, 22.0),
                ],
                is_scene_cut: false,
            });
        }
        for i in 24..36 {
            frames.push(SampledFrame {
                faces: vec![
                    talking_face(0.17, 0.38, 0.06, 0.11, 2.0),
                    talking_face(0.35, 0.36, 0.06, 0.11, 16.0),
                    talking_face(0.64, 0.38, 0.06, 0.11, 1.5),
                    talking_face(0.84, 0.38, 0.06, 0.11, 1.0),
                ],
                is_scene_cut: i == 24,
            });
        }

        let analysis = plan_slice_framing_analysis(1920, 1080, &frames, 12.0);
        assert!(analysis.detected_pip_facecam.is_none());
        assert!(
            analysis.detected_dual_speaker.is_some(),
            "expected dual speaker split rects for 2-person podcast"
        );
        assert_eq!(analysis.auto_recommended_layout, LayoutMode::Face);

        // In Auto mode: left speaker -> right speaker -> Blur Fit on 4-person wide cut
        let auto_plan =
            resolve_plan_from_slice_analysis(&analysis, LayoutMode::Auto, None, 0.0, 12.0);
        let FramingPlan::DynamicFace { shots: auto_shots } = &auto_plan else {
            panic!("expected DynamicFace in Auto, got {auto_plan:?}");
        };
        assert_eq!(auto_shots.len(), 3, "expected 3 shots, got {auto_shots:?}");
        assert!((auto_shots[0].crop_center_x_norm.unwrap() - 0.28).abs() < 0.05);
        assert!((auto_shots[1].crop_center_x_norm.unwrap() - 0.68).abs() < 0.05);
        assert_eq!(auto_shots[2].crop_center_x_norm, None);
        // Hard scene cut at t=8.0s preserved immediately
        assert!((auto_shots[2].start_sec - 8.0).abs() < 0.4);

        // In explicit Face Tracking mode: stays locked on active speaker even in 4-person shot!
        let face_plan =
            resolve_plan_from_slice_analysis(&analysis, LayoutMode::Face, None, 0.0, 12.0);
        let FramingPlan::DynamicFace { shots: face_shots } = &face_plan else {
            panic!("expected DynamicFace in Face, got {face_plan:?}");
        };
        let last_x = face_shots.last().unwrap().crop_center_x_norm.unwrap();
        assert!(
            (last_x - 0.35).abs() < 0.06,
            "expected explicit Face Tracking to track talking speaker at x=0.35, got {last_x}"
        );

        // In Split mode (without manual rect): automatically becomes DualSpeakerSplit 50:50
        let split_plan =
            resolve_plan_from_slice_analysis(&analysis, LayoutMode::Split, None, 0.0, 12.0);
        let FramingPlan::DualSpeakerSplit { upper, lower } = &split_plan else {
            panic!("expected DualSpeakerSplit, got {split_plan:?}");
        };
        assert!(upper.x + upper.w * 0.5 < 0.45);
        assert!(lower.x + lower.w * 0.5 > 0.55);

        let fg = build_filtergraph_script(&split_plan, 1920, 1080, "clip.ass", "fonts");
        assert!(fg.contains("scale=1080:960"));
        assert!(fg.contains("vstack=inputs=2"));
    }

    #[test]
    fn deadzone_suppresses_small_camera_jitter_inside_six_percent() {
        let samples = vec![
            vec![face(0.50, 0.40, 0.14, 0.22)],
            vec![face(0.53, 0.40, 0.14, 0.22)],
            vec![face(0.48, 0.40, 0.14, 0.22)],
            vec![face(0.52, 0.40, 0.14, 0.22)],
        ];
        let plan = plan_framing_strategy(1920, 1080, LayoutMode::Face, &samples, None, 4.0);
        let FramingPlan::DynamicFace { shots } = plan else {
            panic!("expected DynamicFace");
        };
        assert_eq!(shots.len(), 1);
        assert!((shots[0].crop_center_x_norm.unwrap() - 0.50).abs() < 1e-6);
    }

    #[test]
    fn pip_detection_unions_bottom_left_couch_cluster_shifts_content_and_rejects_four_person_table() {
        // 1) Reaction stream with 4 small faces sitting in bottom-left PiP box (x=0.04..0.24, y=0.61..0.70)
        //    plus a transient giant painted face in main content
        let mut reaction_frames = Vec::new();
        for i in 0..10 {
            let mut faces = vec![
                face(0.07, 0.65, 0.04, 0.06),
                face(0.12, 0.66, 0.04, 0.06),
                face(0.17, 0.67, 0.035, 0.06),
                face(0.22, 0.64, 0.04, 0.06),
            ];
            if i < 4 {
                faces.push(face(0.62, 0.35, 0.28, 0.40));
            }
            reaction_frames.push(SampledFrame {
                faces,
                is_scene_cut: false,
            });
        }

        let analysis = plan_slice_framing_analysis(1920, 1080, &reaction_frames, 5.0);
        let pip = analysis
            .detected_pip_facecam
            .expect("expected bottom-left PiP box");
        assert_eq!(analysis.auto_recommended_layout, LayoutMode::Split);
        assert!(pip.x <= 0.04, "expected snapped left edge, got {pip:?}");
        assert!(
            pip.x + pip.w >= 0.24,
            "expected union box to cover all 4 couch faces, got {pip:?}"
        );
        assert!(pip.y >= 0.48, "expected bottom-left PiP y, got {pip:?}");
        assert!(
            analysis.pip_content_center_x_norm > 0.50,
            "expected bottom content shifted right away from bottom-left PiP, got {}",
            analysis.pip_content_center_x_norm
        );

        // 2) Watchparty 4-person studio table (symmetric across left & right at cy=0.44): MUST NOT be PiP
        let watchparty_frames: Vec<SampledFrame> = (0..10)
            .map(|_| SampledFrame {
                faces: vec![
                    face(0.16, 0.45, 0.07, 0.13),
                    face(0.32, 0.42, 0.07, 0.13),
                    face(0.58, 0.43, 0.07, 0.13),
                    face(0.81, 0.44, 0.07, 0.13),
                ],
                is_scene_cut: false,
            })
            .collect();
        let wp_analysis = plan_slice_framing_analysis(1920, 1080, &watchparty_frames, 5.0);
        assert!(
            wp_analysis.detected_pip_facecam.is_none(),
            "4-person studio table must NOT be misclassified as PiP facecam"
        );
        assert_eq!(wp_analysis.auto_recommended_layout, LayoutMode::Blur);
    }

    #[test]
    fn split_mode_honors_manual_rect_and_never_crops_empty_top_left_on_solo_center_speaker() {
        let manual = NormalizedRect {
            x: 0.72,
            y: 0.68,
            w: 0.25,
            h: 0.28,
        };
        let split = plan_framing_strategy(1920, 1080, LayoutMode::Split, &[], Some(manual), 5.0);
        match split {
            FramingPlan::SplitScreen {
                facecam,
                content_center_x_norm,
            } => {
                assert_eq!(facecam, manual);
                assert!(content_center_x_norm < 0.50);
            }
            other => panic!("expected SplitScreen honoring manual rect, got {other:?}"),
        }

        // Solo center speaker with NO manual rect -> Split must NOT crop empty top-left (0.02, 0.02)
        let solo_samples: Vec<Vec<FaceBox>> = (0..6)
            .map(|_| vec![face(0.50, 0.35, 0.14, 0.24)])
            .collect();
        let solo_split =
            plan_framing_strategy(1920, 1080, LayoutMode::Split, &solo_samples, None, 3.0);
        assert!(
            matches!(solo_split, FramingPlan::DynamicFace { .. }),
            "solo center speaker in Split without manual rect should fall back cleanly to DynamicFace, got {solo_split:?}"
        );
    }
}
