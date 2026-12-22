use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;

use clipper_core::runtime::ffmpeg_command_std;

use ort::environment::Environment;
use ort::session::{Session, SessionInputValue, SessionOutputs};
use ort::value::{Tensor, ValueType};
use serde::{Deserialize, Serialize};

use crate::doctor::{probe_video_stream_info, resolve_ort_dll_path};
use crate::{MediaError, Result};

const DEFAULT_YUNET_INPUT_SIZE: usize = 320;
const DEFAULT_SCORE_THRESH: f32 = 0.60;
const DEFAULT_NMS_IOU_THRESH: f32 = 0.30;

static ORT_ENV: Mutex<Option<Environment>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FaceLandmarks {
    pub right_eye: (f64, f64),
    pub left_eye: (f64, f64),
    pub nose: (f64, f64),
    pub mouth_right: (f64, f64),
    pub mouth_left: (f64, f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FaceBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub score: f64,
    #[serde(default)]
    pub landmarks: Option<FaceLandmarks>,
    #[serde(default)]
    pub activity: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SampledFrame {
    pub faces: Vec<FaceBox>,
    pub is_scene_cut: bool,
}

pub struct YuNetDetector {
    session: Session,
    input_name: String,
    input_w: usize,
    input_h: usize,
}

fn ensure_ort_environment(dll_path: &Path) -> Result<Environment> {
    let mut guard = ORT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(env) = guard.as_ref() {
        return Ok(env.clone());
    }

    if !dll_path.is_file() {
        return Err(MediaError::Onnx(format!(
            "ONNX Runtime dynamic library missing at `{}`",
            dll_path.display()
        )));
    }

    let builder = ort::init_from(dll_path).map_err(|e| {
        MediaError::Onnx(format!(
            "failed to dynamically load `{}`: {e}",
            dll_path.display()
        ))
    })?;
    let env = builder
        .with_name("clipper-yunet")
        .with_telemetry(false)
        .build()
        .map_err(|e| MediaError::Onnx(format!("failed to initialize ORT environment: {e}")))?;

    *guard = Some(env.clone());
    Ok(env)
}

impl YuNetDetector {
    /// Loads `face_detection_yunet_2023mar.onnx` using the isolated CPU `onnxruntime.dll`
    /// resolved from `CLIPPER_ORT_DLL` or `onnx_path.parent()/onnxruntime.dll`.
    pub fn load(onnx_path: &Path) -> Result<Self> {
        if !onnx_path.is_file() {
            return Err(MediaError::InvalidInput(format!(
                "YuNet ONNX model does not exist: {}",
                onnx_path.display()
            )));
        }

        let model_dir = onnx_path.parent().unwrap_or_else(|| Path::new("."));
        let dll_path = resolve_ort_dll_path(model_dir).map_err(|missing| {
            MediaError::Onnx(format!(
                "isolated ONNX Runtime DLL not found at `{}`",
                missing.display()
            ))
        })?;
        let env = ensure_ort_environment(&dll_path)?;

        let builder = Session::builder(&env)
            .map_err(|e| MediaError::Onnx(format!("failed to create ORT session builder: {e}")))?;
        let mut builder = builder
            .with_intra_threads(2)
            .map_err(|e| MediaError::Onnx(format!("failed to set ORT intra threads: {e}")))?;
        let session = builder.commit_from_file(onnx_path).map_err(|e| {
            MediaError::Onnx(format!(
                "failed to load YuNet session `{}`: {e}",
                onnx_path.display()
            ))
        })?;

        let mut input_w = DEFAULT_YUNET_INPUT_SIZE;
        let mut input_h = DEFAULT_YUNET_INPUT_SIZE;
        let input_name = if let Some(outlet) = session.inputs().first() {
            if let ValueType::Tensor { shape, .. } = outlet.dtype() {
                if shape.len() == 4 && shape[2] > 0 && shape[3] > 0 {
                    input_h = shape[2] as usize;
                    input_w = shape[3] as usize;
                }
            }
            outlet.name().to_string()
        } else {
            "input".to_string()
        };

        Ok(Self {
            session,
            input_name,
            input_w,
            input_h,
        })
    }

    pub fn input_dimensions(&self) -> (usize, usize) {
        (self.input_w, self.input_h)
    }

    /// Runs YuNet face detection on an RGB24 buffer of dimensions `(width, height)`,
    /// returning normalized `0.0..=1.0` bounding boxes in the original frame coordinate space.
    pub fn detect_faces_rgb(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<FaceBox>> {
        if width == 0 || height == 0 {
            return Err(MediaError::InvalidInput(
                "image width and height must be non-zero".into(),
            ));
        }
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(3))
            .ok_or_else(|| MediaError::InvalidInput("image dimensions overflow".into()))?;
        if rgb.len() != expected_len {
            return Err(MediaError::InvalidInput(format!(
                "expected {expected_len} RGB bytes for {width}x{height}, got {}",
                rgb.len()
            )));
        }

        let input_nchw = letterbox_rgb_to_bgr_nchw(rgb, width, height, self.input_w, self.input_h);
        let tensor = Tensor::from_array(([1usize, 3, self.input_h, self.input_w], input_nchw))
            .map_err(|e| MediaError::Onnx(format!("failed to construct input tensor: {e}")))?;

        let inputs = vec![(self.input_name.as_str(), SessionInputValue::from(tensor))];
        let outputs = self
            .session
            .run(inputs)
            .map_err(|e| MediaError::Onnx(format!("YuNet inference failed: {e}")))?;

        let cls8 = extract_output_f32(&outputs, "cls_8")?;
        let obj8 = extract_output_f32(&outputs, "obj_8")?;
        let bbox8 = extract_output_f32(&outputs, "bbox_8")?;
        let kps8 = extract_output_f32(&outputs, "kps_8").ok();

        let cls16 = extract_output_f32(&outputs, "cls_16")?;
        let obj16 = extract_output_f32(&outputs, "obj_16")?;
        let bbox16 = extract_output_f32(&outputs, "bbox_16")?;
        let kps16 = extract_output_f32(&outputs, "kps_16").ok();

        let cls32 = extract_output_f32(&outputs, "cls_32")?;
        let obj32 = extract_output_f32(&outputs, "obj_32")?;
        let bbox32 = extract_output_f32(&outputs, "bbox_32")?;
        let kps32 = extract_output_f32(&outputs, "kps_32").ok();

        Ok(decode_yunet_outputs_with_kps(
            &[
                (8, cls8, obj8, bbox8, kps8),
                (16, cls16, obj16, bbox16, kps16),
                (32, cls32, obj32, bbox32, kps32),
            ],
            width,
            height,
            DEFAULT_SCORE_THRESH,
            DEFAULT_NMS_IOU_THRESH,
        ))
    }
}

fn extract_output_f32<'a>(outputs: &'a SessionOutputs<'_>, name: &str) -> Result<&'a [f32]> {
    let val = outputs.get(name).ok_or_else(|| {
        MediaError::Onnx(format!("YuNet model output `{name}` missing"))
    })?;
    let (_, slice) = val.try_extract_tensor::<f32>().map_err(|e| {
        MediaError::Onnx(format!("failed to extract f32 tensor `{name}`: {e}"))
    })?;
    Ok(slice)
}

/// Bilinearly letterboxes an RGB24 frame into `target_w x target_h` (top-left aligned, zero-padded
/// bottom/right) and converts channels to BGR `f32` (`0.0..=255.0`) in NCHW `[1, 3, H, W]` layout.
fn letterbox_rgb_to_bgr_nchw(
    rgb: &[u8],
    width: u32,
    height: u32,
    target_w: usize,
    target_h: usize,
) -> Vec<f32> {
    let plane = target_w * target_h;
    let mut out = vec![0.0_f32; 3 * plane];

    let src_w = width as usize;
    let src_h = height as usize;
    let scale = (target_w as f64 / src_w as f64).min(target_h as f64 / src_h as f64);

    // Fast path: when FFmpeg already pre-scaled the frame to fit `(target_w, target_h)` at scale=1.0,
    // copy directly into BGR NCHW without per-pixel bilinear interpolation.
    if (scale - 1.0).abs() < 1e-6 && src_w <= target_w && src_h <= target_h {
        for y in 0..src_h {
            let src_row = y * src_w;
            let dst_row = y * target_w;
            for x in 0..src_w {
                let si = (src_row + x) * 3;
                let di = dst_row + x;
                out[di] = rgb[si + 2] as f32;
                out[plane + di] = rgb[si + 1] as f32;
                out[2 * plane + di] = rgb[si] as f32;
            }
        }
        return out;
    }

    let dst_w = ((src_w as f64 * scale).round() as usize).clamp(1, target_w);
    let dst_h = ((src_h as f64 * scale).round() as usize).clamp(1, target_h);

    let max_sx = (src_w - 1) as f64;
    let max_sy = (src_h - 1) as f64;

    for dy in 0..dst_h {
        let sy = (dy as f64 / scale).clamp(0.0, max_sy);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let wy = (sy - y0 as f64) as f32;
        let wy0 = 1.0 - wy;

        for dx in 0..dst_w {
            let sx = (dx as f64 / scale).clamp(0.0, max_sx);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let wx = (sx - x0 as f64) as f32;
            let wx0 = 1.0 - wx;

            let i00 = (y0 * src_w + x0) * 3;
            let i10 = (y0 * src_w + x1) * 3;
            let i01 = (y1 * src_w + x0) * 3;
            let i11 = (y1 * src_w + x1) * 3;

            let w00 = wy0 * wx0;
            let w10 = wy0 * wx;
            let w01 = wy * wx0;
            let w11 = wy * wx;

            let r = rgb[i00] as f32 * w00
                + rgb[i10] as f32 * w10
                + rgb[i01] as f32 * w01
                + rgb[i11] as f32 * w11;
            let g = rgb[i00 + 1] as f32 * w00
                + rgb[i10 + 1] as f32 * w10
                + rgb[i01 + 1] as f32 * w01
                + rgb[i11 + 1] as f32 * w11;
            let b = rgb[i00 + 2] as f32 * w00
                + rgb[i10 + 2] as f32 * w10
                + rgb[i01 + 2] as f32 * w01
                + rgb[i11 + 2] as f32 * w11;

            let dst_idx = dy * target_w + dx;
            out[dst_idx] = b;
            out[plane + dst_idx] = g;
            out[2 * plane + dst_idx] = r;
        }
    }

    out
}

fn box_iou(a: &FaceBox, b: &FaceBox) -> f64 {
    let ax2 = a.x + a.w;
    let ay2 = a.y + a.h;
    let bx2 = b.x + b.w;
    let by2 = b.y + b.h;

    let ix1 = a.x.max(b.x);
    let iy1 = a.y.max(b.y);
    let ix2 = ax2.min(bx2);
    let iy2 = ay2.min(by2);

    let inter_w = (ix2 - ix1).max(0.0);
    let inter_h = (iy2 - iy1).max(0.0);
    let inter = inter_w * inter_h;
    if inter <= 0.0 {
        return 0.0;
    }

    let area_a = a.w.max(0.0) * a.h.max(0.0);
    let area_b = b.w.max(0.0) * b.h.max(0.0);
    let denom = area_a + area_b - inter;
    if denom <= 0.0 {
        0.0
    } else {
        inter / denom
    }
}

/// Decodes YuNet multi-stride `(8, 16, 32)` outputs (`320x320` or `640x640` square input inferred
/// from `(stride, cls.len())`), un-letterboxes back into normalized `0.0..=1.0` coordinates relative
/// to `(src_w, src_h)`, and applies greedy IoU NMS.
pub fn decode_yunet_outputs(
    strides: &[(usize, &[f32], &[f32], &[f32])],
    src_w: u32,
    src_h: u32,
    score_thresh: f32,
    nms_iou_thresh: f32,
) -> Vec<FaceBox> {
    let with_kps: Vec<(usize, &[f32], &[f32], &[f32], Option<&[f32]>)> = strides
        .iter()
        .map(|&(stride, cls, obj, bbox)| (stride, cls, obj, bbox, None))
        .collect();
    decode_yunet_outputs_with_kps(&with_kps, src_w, src_h, score_thresh, nms_iou_thresh)
}

/// Decodes YuNet multi-stride `(8, 16, 32)` outputs including optional 5-point facial landmarks (`kps_*`).
pub fn decode_yunet_outputs_with_kps(
    strides: &[(usize, &[f32], &[f32], &[f32], Option<&[f32]>)],
    src_w: u32,
    src_h: u32,
    score_thresh: f32,
    nms_iou_thresh: f32,
) -> Vec<FaceBox> {
    if src_w == 0 || src_h == 0 {
        return Vec::new();
    }

    let inferred_input_size = strides
        .iter()
        .find_map(|&(stride, cls, _, _, _)| {
            if stride == 0 || cls.is_empty() {
                return None;
            }
            let grid = (cls.len() as f64).sqrt().round() as usize;
            if grid > 0 && grid * grid == cls.len() {
                Some(grid * stride)
            } else {
                None
            }
        })
        .unwrap_or(DEFAULT_YUNET_INPUT_SIZE);

    let scale = (inferred_input_size as f64 / src_w as f64)
        .min(inferred_input_size as f64 / src_h as f64);
    let inv_scale = 1.0 / scale;
    let src_wf = src_w as f64;
    let src_hf = src_h as f64;
    let thresh = if score_thresh.is_finite() {
        score_thresh
    } else {
        DEFAULT_SCORE_THRESH
    };
    let iou_thresh = if nms_iou_thresh.is_finite() {
        nms_iou_thresh as f64
    } else {
        DEFAULT_NMS_IOU_THRESH as f64
    };

    let mut candidates = Vec::new();

    for &(stride, cls, obj, bbox, kps_opt) in strides {
        if stride == 0 || inferred_input_size % stride != 0 {
            continue;
        }
        let grid = inferred_input_size / stride;
        let cells = grid * grid;
        if cls.len() < cells || obj.len() < cells || bbox.len() < cells * 4 {
            continue;
        }
        let kps_valid = kps_opt.filter(|k| k.len() >= cells * 10);

        let s = stride as f32;
        for row in 0..grid {
            for col in 0..grid {
                let idx = row * grid + col;
                let c = cls[idx];
                let o = obj[idx];
                if !c.is_finite() || !o.is_finite() {
                    continue;
                }
                let score = (c.clamp(0.0, 1.0) * o.clamp(0.0, 1.0)).sqrt();
                if score < thresh {
                    continue;
                }

                let b_base = idx * 4;
                let dx = bbox[b_base];
                let dy = bbox[b_base + 1];
                let dw = bbox[b_base + 2];
                let dh = bbox[b_base + 3];
                if !dx.is_finite() || !dy.is_finite() || !dw.is_finite() || !dh.is_finite() {
                    continue;
                }

                let cx = (col as f32 + dx) * s;
                let cy = (row as f32 + dy) * s;
                let bw = dw.clamp(-20.0, 20.0).exp() * s;
                let bh = dh.clamp(-20.0, 20.0).exp() * s;

                let x0_px = (cx - bw * 0.5) as f64 * inv_scale;
                let y0_px = (cy - bh * 0.5) as f64 * inv_scale;
                let x1_px = x0_px + bw as f64 * inv_scale;
                let y1_px = y0_px + bh as f64 * inv_scale;

                let x1 = (x0_px / src_wf).clamp(0.0, 1.0);
                let y1 = (y0_px / src_hf).clamp(0.0, 1.0);
                let x2 = (x1_px / src_wf).clamp(0.0, 1.0);
                let y2 = (y1_px / src_hf).clamp(0.0, 1.0);
                let w = (x2 - x1).max(0.0);
                let h = (y2 - y1).max(0.0);

                if w > 0.0 && h > 0.0 {
                    let landmarks = kps_valid.and_then(|kps| {
                        let kb = idx * 10;
                        let mut pts = [(0.0_f64, 0.0_f64); 5];
                        for (p, pt) in pts.iter_mut().enumerate() {
                            let kx = kps[kb + p * 2];
                            let ky = kps[kb + p * 2 + 1];
                            if !kx.is_finite() || !ky.is_finite() {
                                return None;
                            }
                            let px = ((col as f32 + kx) * s) as f64 * inv_scale;
                            let py = ((row as f32 + ky) * s) as f64 * inv_scale;
                            *pt = ((px / src_wf).clamp(0.0, 1.0), (py / src_hf).clamp(0.0, 1.0));
                        }
                        Some(FaceLandmarks {
                            right_eye: pts[0],
                            left_eye: pts[1],
                            nose: pts[2],
                            mouth_right: pts[3],
                            mouth_left: pts[4],
                        })
                    });

                    candidates.push(FaceBox {
                        x: x1,
                        y: y1,
                        w,
                        h,
                        score: score as f64,
                        landmarks,
                        activity: 0.0,
                    });
                }
            }
        }
    }

    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));

    let mut kept = Vec::with_capacity(candidates.len().min(16));
    for cand in candidates {
        if kept.iter().all(|existing| box_iou(existing, &cand) <= iou_thresh) {
            kept.push(cand);
        }
    }
    kept
}

const SCENE_GRID_W: usize = 16;
const SCENE_GRID_H: usize = 9;
const MOUTH_PATCH_W: usize = 8;
const MOUTH_PATCH_H: usize = 6;
const SCENE_CUT_HARD_DIFF: f64 = 24.0;
const SCENE_CUT_SOFT_DIFF: f64 = 12.0;

fn rgb_luma(r: u8, g: u8, b: u8) -> f64 {
    0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64
}

fn compute_scene_luma_grid(rgb: &[u8], width: u32, height: u32) -> [f64; SCENE_GRID_W * SCENE_GRID_H] {
    let mut grid = [0.0_f64; SCENE_GRID_W * SCENE_GRID_H];
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return grid;
    }

    for gy in 0..SCENE_GRID_H {
        let y0 = gy * h / SCENE_GRID_H;
        let y1 = ((gy + 1) * h / SCENE_GRID_H).max(y0 + 1).min(h);
        let sy_step = ((y1 - y0) / 4).max(1);
        for gx in 0..SCENE_GRID_W {
            let x0 = gx * w / SCENE_GRID_W;
            let x1 = ((gx + 1) * w / SCENE_GRID_W).max(x0 + 1).min(w);
            let sx_step = ((x1 - x0) / 4).max(1);

            let mut sum = 0.0;
            let mut count = 0usize;
            let mut y = y0;
            while y < y1 {
                let row_off = y * w;
                let mut x = x0;
                while x < x1 {
                    let i = (row_off + x) * 3;
                    sum += rgb_luma(rgb[i], rgb[i + 1], rgb[i + 2]);
                    count += 1;
                    x += sx_step;
                }
                y += sy_step;
            }
            grid[gy * SCENE_GRID_W + gx] = if count > 0 { sum / count as f64 } else { 0.0 };
        }
    }
    grid
}

fn mean_grid_diff(a: &[f64; SCENE_GRID_W * SCENE_GRID_H], b: &[f64; SCENE_GRID_W * SCENE_GRID_H]) -> f64 {
    let mut sum = 0.0;
    for i in 0..a.len() {
        sum += (a[i] - b[i]).abs();
    }
    sum / a.len() as f64
}

fn face_constellation_shifted(prev: &[FaceBox], curr: &[FaceBox]) -> bool {
    if prev.len() != curr.len() {
        return true;
    }
    if curr.is_empty() {
        return false;
    }
    for f in curr {
        let cx = f.x + f.w * 0.5;
        let cy = f.y + f.h * 0.5;
        let matched = prev.iter().any(|p| {
            let pcx = p.x + p.w * 0.5;
            let pcy = p.y + p.h * 0.5;
            (cx - pcx).abs() <= f.w.max(p.w).max(0.10)
                && (cy - pcy).abs() <= f.h.max(p.h).max(0.12)
        });
        if !matched {
            return true;
        }
    }
    false
}

fn mouth_roi_norm(face: &FaceBox) -> (f64, f64, f64, f64) {
    if let Some(lm) = face.landmarks {
        let mcx = (lm.mouth_left.0 + lm.mouth_right.0) * 0.5;
        let mcy = (lm.mouth_left.1 + lm.mouth_right.1) * 0.5;
        let mouth_span = (lm.mouth_left.0 - lm.mouth_right.0).abs();
        let nose_to_mouth = (mcy - lm.nose.1).abs();
        let mw = (mouth_span * 1.7).max(face.w * 0.42).min(face.w * 0.85).max(0.01);
        let mh = (nose_to_mouth * 1.35).max(face.h * 0.28).min(face.h * 0.52).max(0.01);
        let x0 = (mcx - mw * 0.5).clamp(0.0, 1.0);
        let y0 = (mcy - mh * 0.42).clamp(0.0, 1.0);
        let x1 = (mcx + mw * 0.5).clamp(x0 + 1e-4, 1.0);
        let y1 = (mcy + mh * 0.58).clamp(y0 + 1e-4, 1.0);
        (x0, y0, x1, y1)
    } else {
        let x0 = (face.x + face.w * 0.22).clamp(0.0, 1.0);
        let y0 = (face.y + face.h * 0.60).clamp(0.0, 1.0);
        let x1 = (face.x + face.w * 0.78).clamp(x0 + 1e-4, 1.0);
        let y1 = (face.y + face.h * 0.94).clamp(y0 + 1e-4, 1.0);
        (x0, y0, x1, y1)
    }
}

/// Extracts a brightness-normalized `8x6` luma patch anchored to a face's mouth region.
pub(crate) fn extract_mouth_luma_patch(
    rgb: &[u8],
    width: u32,
    height: u32,
    face: &FaceBox,
) -> [f64; MOUTH_PATCH_W * MOUTH_PATCH_H] {
    let mut patch = [0.0_f64; MOUTH_PATCH_W * MOUTH_PATCH_H];
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return patch;
    }

    let (x0, y0, x1, y1) = mouth_roi_norm(face);
    let max_x = (w - 1) as f64;
    let max_y = (h - 1) as f64;
    let mut sum = 0.0;

    for py in 0..MOUTH_PATCH_H {
        let fy = y0 + (y1 - y0) * ((py as f64 + 0.5) / MOUTH_PATCH_H as f64);
        let sy = (fy * max_y).round().clamp(0.0, max_y) as usize;
        let row_off = sy * w;
        for px in 0..MOUTH_PATCH_W {
            let fx = x0 + (x1 - x0) * ((px as f64 + 0.5) / MOUTH_PATCH_W as f64);
            let sx = (fx * max_x).round().clamp(0.0, max_x) as usize;
            let idx = (row_off + sx) * 3;
            let luma = rgb_luma(rgb[idx], rgb[idx + 1], rgb[idx + 2]);
            patch[py * MOUTH_PATCH_W + px] = luma;
            sum += luma;
        }
    }

    let mean = sum / patch.len() as f64;
    for val in &mut patch {
        *val -= mean;
    }
    patch
}

fn mouth_patch_mad(a: &[f64; MOUTH_PATCH_W * MOUTH_PATCH_H], b: &[f64; MOUTH_PATCH_W * MOUTH_PATCH_H]) -> f64 {
    let mut sum = 0.0;
    for i in 0..a.len() {
        sum += (a[i] - b[i]).abs();
    }
    sum / a.len() as f64
}

fn nose_mouth_ratio(face: &FaceBox) -> Option<f64> {
    let lm = face.landmarks?;
    if face.h <= 1e-4 {
        return None;
    }
    let mcy = (lm.mouth_left.1 + lm.mouth_right.1) * 0.5;
    Some((mcy - lm.nose.1).abs() / face.h)
}

/// Annotates `curr_faces` with landmark-aligned mouth/jaw motion activity against `prev_faces`
/// and returns `(is_scene_cut, curr_grid, curr_patches)` for the next frame step.
pub(crate) fn analyze_frame_dynamics(
    rgb: &[u8],
    width: u32,
    height: u32,
    curr_faces: &mut [FaceBox],
    prev_grid: Option<&[f64; SCENE_GRID_W * SCENE_GRID_H]>,
    prev_faces: &[FaceBox],
    prev_patches: &[[f64; MOUTH_PATCH_W * MOUTH_PATCH_H]],
) -> (
    bool,
    [f64; SCENE_GRID_W * SCENE_GRID_H],
    Vec<[f64; MOUTH_PATCH_W * MOUTH_PATCH_H]>,
) {
    let curr_grid = compute_scene_luma_grid(rgb, width, height);
    let is_scene_cut = match prev_grid {
        Some(pg) => {
            let diff = mean_grid_diff(&curr_grid, pg);
            diff >= SCENE_CUT_HARD_DIFF
                || (diff >= SCENE_CUT_SOFT_DIFF && face_constellation_shifted(prev_faces, curr_faces))
        }
        None => false,
    };

    let curr_patches: Vec<[f64; MOUTH_PATCH_W * MOUTH_PATCH_H]> = curr_faces
        .iter()
        .map(|f| extract_mouth_luma_patch(rgb, width, height, f))
        .collect();

    if !is_scene_cut && !prev_faces.is_empty() && prev_faces.len() == prev_patches.len() {
        for (idx, face) in curr_faces.iter_mut().enumerate() {
            let cx = face.x + face.w * 0.5;
            let cy = face.y + face.h * 0.5;
            let best_prev = prev_faces
                .iter()
                .enumerate()
                .filter_map(|(pidx, pf)| {
                    let pcx = pf.x + pf.w * 0.5;
                    let pcy = pf.y + pf.h * 0.5;
                    let dx = (cx - pcx).abs();
                    let dy = (cy - pcy).abs();
                    let max_dx = face.w.max(pf.w).max(0.08) * 1.15;
                    let max_dy = face.h.max(pf.h).max(0.10) * 1.15;
                    if dx <= max_dx && dy <= max_dy {
                        Some((pidx, dx * dx + dy * dy))
                    } else {
                        None
                    }
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));

            if let Some((pidx, _)) = best_prev {
                let patch_diff = mouth_patch_mad(&curr_patches[idx], &prev_patches[pidx]);
                let lm_bonus = match (nose_mouth_ratio(face), nose_mouth_ratio(&prev_faces[pidx])) {
                    (Some(c), Some(p)) => ((c - p).abs() * 120.0).min(12.0),
                    _ => 0.0,
                };
                face.activity = patch_diff + lm_bonus;
            }
        }
    }

    (is_scene_cut, curr_grid, curr_patches)
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut offset = 0usize;
    while offset < buf.len() {
        match reader.read(&mut buf[offset..]) {
            Ok(0) => {
                return if offset == 0 {
                    Ok(false)
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "truncated raw RGB frame from ffmpeg stdout",
                    ))
                };
            }
            Ok(n) => offset += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Streams scaled raw RGB24 frames at `sample_fps` from `ffmpeg` stdout into `detector`,
/// keeping peak frame memory under ~700 KB regardless of clip length.
pub fn sample_clip_faces(
    video_path: &Path,
    trim_start: f64,
    trim_end: f64,
    sample_fps: f64,
    detector: &mut YuNetDetector,
) -> Result<Vec<Vec<FaceBox>>> {
    let detailed =
        sample_clip_faces_detailed(video_path, trim_start, trim_end, sample_fps, detector)?;
    Ok(detailed.into_iter().map(|f| f.faces).collect())
}

/// Streams scaled raw RGB24 frames at `sample_fps` from `ffmpeg` stdout into `detector`,
/// returning faces with 5-point landmarks, landmark-aligned mouth-motion `activity` scores,
/// and hard `is_scene_cut` flags.
pub fn sample_clip_faces_detailed(
    video_path: &Path,
    trim_start: f64,
    trim_end: f64,
    sample_fps: f64,
    detector: &mut YuNetDetector,
) -> Result<Vec<SampledFrame>> {
    if !video_path.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "video file does not exist: {}",
            video_path.display()
        )));
    }
    if !trim_start.is_finite() || !trim_end.is_finite() || !sample_fps.is_finite() || sample_fps <= 0.0 {
        return Err(MediaError::InvalidInput(
            "trim_start, trim_end, and positive sample_fps must be finite".into(),
        ));
    }

    let start = trim_start.max(0.0);
    if trim_end <= start {
        return Err(MediaError::InvalidInput(format!(
            "trim_end ({trim_end}) must exceed trim_start ({start})"
        )));
    }

    let info = probe_video_stream_info(video_path)?;
    let max_dim = detector.input_w.max(detector.input_h).max(DEFAULT_YUNET_INPUT_SIZE) as f64;
    let scale = (max_dim / info.width as f64).min(max_dim / info.height as f64);
    let scaled_w = (((info.width as f64 * scale).round() as u32) / 2 * 2).max(2);
    let scaled_h = (((info.height as f64 * scale).round() as u32) / 2 * 2).max(2);

    let vf = format!("fps={sample_fps:.3},scale={scaled_w}:{scaled_h}");
    let start_s = format!("{start:.3}");
    let end_s = format!("{trim_end:.3}");

    let mut child = ffmpeg_command_std()
        .args([
            "-v",
            "error",
            "-ss",
            &start_s,
            "-to",
            &end_s,
            "-i",
        ])
        .arg(video_path)
        .args([
            "-vf",
            &vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: format!("failed to spawn `ffmpeg`: {e}"),
        })?;

    let mut stdout = child.stdout.take().ok_or_else(|| MediaError::CommandFailed {
        program: "ffmpeg".into(),
        message: "ffmpeg stdout handle missing".into(),
    })?;
    let stderr_handle = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        })
    });

    let frame_bytes = scaled_w as usize * scaled_h as usize * 3;
    let mut frame_buf = vec![0u8; frame_bytes];
    let mut samples = Vec::new();
    let mut prev_grid: Option<[f64; SCENE_GRID_W * SCENE_GRID_H]> = None;
    let mut prev_faces: Vec<FaceBox> = Vec::new();
    let mut prev_patches: Vec<[f64; MOUTH_PATCH_W * MOUTH_PATCH_H]> = Vec::new();
    let mut read_err: Option<std::io::Error> = None;

    loop {
        match read_exact_or_eof(&mut stdout, &mut frame_buf) {
            Ok(true) => {
                let mut faces = detector.detect_faces_rgb(&frame_buf, scaled_w, scaled_h)?;
                let (is_scene_cut, curr_grid, curr_patches) = analyze_frame_dynamics(
                    &frame_buf,
                    scaled_w,
                    scaled_h,
                    &mut faces,
                    prev_grid.as_ref(),
                    &prev_faces,
                    &prev_patches,
                );
                prev_grid = Some(curr_grid);
                prev_faces = faces.clone();
                prev_patches = curr_patches;
                samples.push(SampledFrame { faces, is_scene_cut });
            }
            Ok(false) => break,
            Err(e) => {
                read_err = Some(e);
                break;
            }
        }
    }

    drop(stdout);
    let status = child.wait()?;
    let stderr_text = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        return Err(MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: stderr_text.trim().to_string(),
        });
    }
    if let Some(err) = read_err {
        return Err(MediaError::Io(err));
    }

    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn repo_models_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models")
    }

    #[test]
    fn decode_yunet_outputs_unletterboxes_1920x1080_across_strides_with_nms() {
        // Stride 8 (40x40), Stride 16 (20x20), Stride 32 (10x10)
        // For 1920x1080 letterboxed into 320x320: scale = 320 / 1920 = 1/6, active area is 320x180.
        let n8 = 40 * 40;
        let mut cls8 = vec![0.0_f32; n8];
        let mut obj8 = vec![0.0_f32; n8];
        let mut bbox8 = vec![0.0_f32; n8 * 4];

        let n16 = 20 * 20;
        let mut cls16 = vec![0.0_f32; n16];
        let mut obj16 = vec![0.0_f32; n16];
        let mut bbox16 = vec![0.0_f32; n16 * 4];

        let n32 = 10 * 10;
        let cls32 = vec![0.0_f32; n32];
        let obj32 = vec![0.0_f32; n32];
        let bbox32 = vec![0.0_f32; n32 * 4];

        // Primary face at center of 1920x1080: cx=160, cy=90 in 320x320; w=32, h=36
        let idx16 = 5 * 20 + 10;
        cls16[idx16] = 0.95;
        obj16[idx16] = 0.95;
        bbox16[idx16 * 4] = 0.0;
        bbox16[idx16 * 4 + 1] = 0.625;
        bbox16[idx16 * 4 + 2] = (32.0_f32 / 16.0).ln();
        bbox16[idx16 * 4 + 3] = (36.0_f32 / 16.0).ln();

        // Overlapping lower-confidence detection on stride 8 at same location (suppressed by NMS)
        let idx8_dup = 11 * 40 + 20;
        cls8[idx8_dup] = 0.80;
        obj8[idx8_dup] = 0.80;
        bbox8[idx8_dup * 4] = 0.0;
        bbox8[idx8_dup * 4 + 1] = 0.25;
        bbox8[idx8_dup * 4 + 2] = (32.0_f32 / 8.0).ln();
        bbox8[idx8_dup * 4 + 3] = (36.0_f32 / 8.0).ln();

        // Second distinct face at top-left (in original 1920x1080: x_norm=0.05..0.15, y_norm=0.10..0.30)
        let idx8_second = 4 * 40 + 4;
        cls8[idx8_second] = 0.88;
        obj8[idx8_second] = 0.90;
        bbox8[idx8_second * 4] = 0.0;
        bbox8[idx8_second * 4 + 1] = 0.5;
        bbox8[idx8_second * 4 + 2] = (32.0_f32 / 8.0).ln();
        bbox8[idx8_second * 4 + 3] = (36.0_f32 / 8.0).ln();

        let boxes = decode_yunet_outputs(
            &[
                (8, &cls8, &obj8, &bbox8),
                (16, &cls16, &obj16, &bbox16),
                (32, &cls32, &obj32, &bbox32),
            ],
            1920,
            1080,
            0.60,
            0.30,
        );

        assert_eq!(boxes.len(), 2, "expected 2 boxes after NMS, got {boxes:?}");
        assert!((boxes[0].x - 0.45).abs() < 1e-3, "got {:?}", boxes[0]);
        assert!((boxes[0].y - 0.40).abs() < 1e-3, "got {:?}", boxes[0]);
        assert!((boxes[0].w - 0.10).abs() < 1e-3, "got {:?}", boxes[0]);
        assert!((boxes[0].h - 0.20).abs() < 1e-3, "got {:?}", boxes[0]);
        assert!(boxes[0].score > 0.94);

        assert!((boxes[1].x - 0.05).abs() < 1e-3, "got {:?}", boxes[1]);
        assert!((boxes[1].y - 0.10).abs() < 1e-3, "got {:?}", boxes[1]);
        assert!((boxes[1].w - 0.10).abs() < 1e-3, "got {:?}", boxes[1]);
        assert!((boxes[1].h - 0.20).abs() < 1e-3, "got {:?}", boxes[1]);
    }

    #[test]
    fn decode_yunet_outputs_supports_640x640_model_strides_and_rejects_bad_rgb_inputs() {
        // 640x640 grids: stride 8 -> 80x80, stride 16 -> 40x40, stride 32 -> 20x20
        let cls8 = vec![0.0_f32; 80 * 80];
        let obj8 = vec![0.0_f32; 80 * 80];
        let bbox8 = vec![0.0_f32; 80 * 80 * 4];

        let mut cls16 = vec![0.0_f32; 40 * 40];
        let mut obj16 = vec![0.0_f32; 40 * 40];
        let mut bbox16 = vec![0.0_f32; 40 * 40 * 4];

        let cls32 = vec![0.0_f32; 20 * 20];
        let obj32 = vec![0.0_f32; 20 * 20];
        let bbox32 = vec![0.0_f32; 20 * 20 * 4];

        // 1920x1080 letterboxed into 640x640 => scale = 1/3, center is (320, 180)
        // Stride 16 cell (col=20, row=11): cy = (11 + 0.25) * 16 = 180
        let idx = 11 * 40 + 20;
        cls16[idx] = 0.92;
        obj16[idx] = 0.92;
        bbox16[idx * 4] = 0.0;
        bbox16[idx * 4 + 1] = 0.25;
        bbox16[idx * 4 + 2] = (64.0_f32 / 16.0).ln();
        bbox16[idx * 4 + 3] = (72.0_f32 / 16.0).ln();

        let boxes = decode_yunet_outputs(
            &[
                (8, &cls8, &obj8, &bbox8),
                (16, &cls16, &obj16, &bbox16),
                (32, &cls32, &obj32, &bbox32),
            ],
            1920,
            1080,
            0.60,
            0.30,
        );
        assert_eq!(boxes.len(), 1);
        assert!((boxes[0].x - 0.45).abs() < 1e-3);
        assert!((boxes[0].y - 0.40).abs() < 1e-3);
        assert!((boxes[0].w - 0.10).abs() < 1e-3);
        assert!((boxes[0].h - 0.20).abs() < 1e-3);

        let missing_err = YuNetDetector::load(Path::new("nonexistent_yunet.onnx"));
        assert!(missing_err.is_err());

        let onnx_path = repo_models_dir().join("face_detection_yunet_2023mar.onnx");
        let mut detector = YuNetDetector::load(&onnx_path).expect("load real YuNet ONNX");
        assert_eq!(detector.input_dimensions(), (640, 640));
        assert!(detector.detect_faces_rgb(&[0u8; 10], 10, 10).is_err());
    }

    #[test]
    fn yunet_loads_real_onnx_and_runs_inference_and_stream_sampling() {
        let onnx_path = repo_models_dir().join("face_detection_yunet_2023mar.onnx");
        let mut detector = YuNetDetector::load(&onnx_path).expect("load real YuNet ONNX");

        let black_rgb = vec![0u8; 640 * 360 * 3];
        let faces = detector
            .detect_faces_rgb(&black_rgb, 640, 360)
            .expect("detect faces on blank rgb frame");
        assert!(faces.is_empty(), "expected no faces on blank black frame");

        // Also test low-RAM FFmpeg pipe streaming via sample_clip_faces
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_yunet_stream_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let mp4 = tmp_dir.join("test.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=gray:s=640x360:r=24:d=1.5",
                "-c:v",
                "libx264",
            ])
            .arg(&mp4)
            .status()
            .expect("spawn ffmpeg");
        assert!(status.success());

        let sampled = sample_clip_faces(&mp4, 0.0, 1.5, 2.0, &mut detector)
            .expect("sample clip faces");
        assert!(
            sampled.len() >= 2,
            "expected at least 2 sampled frames for 1.5s @ 2fps, got {}",
            sampled.len()
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn decode_yunet_outputs_with_kps_extracts_five_landmarks_and_mouth_activity_detects_speaker() {
        // 320x320 stride-16 (20x20 grid), 1920x1080 -> scale=1/6, active 320x180
        let n16 = 20 * 20;
        let mut cls16 = vec![0.0_f32; n16];
        let mut obj16 = vec![0.0_f32; n16];
        let mut bbox16 = vec![0.0_f32; n16 * 4];
        let mut kps16 = vec![0.0_f32; n16 * 10];

        let idx = 5 * 20 + 10; // col=10 -> x=160, row=5 -> y=80
        cls16[idx] = 0.95;
        obj16[idx] = 0.95;
        bbox16[idx * 4] = 0.0;
        bbox16[idx * 4 + 1] = 0.625;
        bbox16[idx * 4 + 2] = (32.0_f32 / 16.0).ln();
        bbox16[idx * 4 + 3] = (36.0_f32 / 16.0).ln();

        // Landmarks in stride-16 offset units around center (160, 90):
        // mouth_right at (154, 100) -> dx = -0.375, dy = 1.25; mouth_left at (166, 100) -> dx = +0.375, dy = 1.25
        let kb = idx * 10;
        kps16[kb] = -0.375;
        kps16[kb + 1] = 0.25;
        kps16[kb + 2] = 0.375;
        kps16[kb + 3] = 0.25;
        kps16[kb + 4] = 0.0;
        kps16[kb + 5] = 0.625;
        kps16[kb + 6] = -0.375;
        kps16[kb + 7] = 1.25;
        kps16[kb + 8] = 0.375;
        kps16[kb + 9] = 1.25;

        let boxes = decode_yunet_outputs_with_kps(
            &[(16, &cls16, &obj16, &bbox16, Some(&kps16))],
            1920,
            1080,
            0.60,
            0.30,
        );
        assert_eq!(boxes.len(), 1);
        let lm = boxes[0].landmarks.expect("expected 5 landmarks");
        assert!((lm.nose.0 - 0.50).abs() < 1e-3);
        assert!((lm.nose.1 - 0.50).abs() < 1e-3);
        assert!((lm.mouth_right.0 - (154.0 / 320.0)).abs() < 1e-3);
        assert!((lm.mouth_left.0 - (166.0 / 320.0)).abs() < 1e-3);

        // Two synthetic faces on 160x90 RGB: left speaker moves mouth, right listener stays still
        let (w, h) = (160u32, 90u32);
        let frame1 = vec![40u8; (w * h * 3) as usize];
        let mut frame2 = frame1.clone();
        // Open mouth stripe on left face (x: 34..48, y: 50..56) in frame2 only
        for y in 50..56usize {
            for x in 34..48usize {
                let i = (y * w as usize + x) * 3;
                frame2[i] = 220;
                frame2[i + 1] = 220;
                frame2[i + 2] = 220;
            }
        }
        let make_face = |cx: f64| FaceBox {
            x: cx - 0.08,
            y: 0.30,
            w: 0.16,
            h: 0.35,
            score: 0.95,
            landmarks: None,
            activity: 0.0,
        };
        let mut f1_faces = vec![make_face(0.25), make_face(0.75)];
        let (cut1, g1, p1) = analyze_frame_dynamics(&frame1, w, h, &mut f1_faces, None, &[], &[]);
        assert!(!cut1);

        let mut f2_faces = vec![make_face(0.25), make_face(0.75)];
        let (cut2, g2, p2) =
            analyze_frame_dynamics(&frame2, w, h, &mut f2_faces, Some(&g1), &f1_faces, &p1);
        assert!(!cut2);
        assert!(
            f2_faces[0].activity > 15.0 && f2_faces[1].activity < 1.0,
            "expected left speaker activity >> right listener, got left={} right={}",
            f2_faces[0].activity,
            f2_faces[1].activity
        );

        // Hard scene cut (completely different brightness/background)
        let frame3 = vec![210u8; (w * h * 3) as usize];
        let mut f3_faces = vec![make_face(0.50)];
        let (cut3, _, _) =
            analyze_frame_dynamics(&frame3, w, h, &mut f3_faces, Some(&g2), &f2_faces, &p2);
        assert!(cut3, "expected hard scene cut on abrupt luma change");
    }
}
