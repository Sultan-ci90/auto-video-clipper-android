use std::path::{Path, PathBuf};
use std::time::Instant;

use clipper_core::ass::{render_ass_document, AssOverlaySpec};
use clipper_core::runtime::ffmpeg_command_std;
use clipper_core::types::{LayoutMode, NormalizedRect, SliceFramingAnalysis, SubtitleCue};
use serde::{Deserialize, Serialize};

use crate::doctor::{probe_video_stream_info, EncoderBackend};
use crate::framing::{
    build_filtergraph_script, plan_framing_strategy_detailed, plan_slice_framing_analysis,
    resolve_plan_from_slice_analysis,
};
use crate::yunet::{sample_clip_faces_detailed, YuNetDetector};
use crate::{MediaError, Result};

const YUNET_MODEL_FILENAME: &str = "face_detection_yunet_2023mar.onnx";
pub const FRAMING_SAMPLE_FPS: f64 = 2.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderClipRequest {
    pub source_video: PathBuf,
    pub trim_start_sec: f64,
    pub trim_end_sec: f64,
    pub output_mp4: PathBuf,
    pub job_dir: PathBuf,
    pub fonts_src_dir: PathBuf,
    pub models_dir: PathBuf,
    pub requested_layout: LayoutMode,
    pub manual_facecam: Option<NormalizedRect>,
    #[serde(default)]
    pub slice_framing: Option<SliceFramingAnalysis>,
    pub cues: Vec<SubtitleCue>,
    pub overlay_spec: AssOverlaySpec,
    pub preferred_encoder: EncoderBackend,
}

/// Runs fast YuNet 3 FPS landmark + active-speaker + scene-cut analysis over an entire prepared
/// slice video, returning a reusable `SliceFramingAnalysis` for both Studio 9:16 preview and render.
pub fn analyze_slice_framing(
    slice_video: &Path,
    models_dir: &Path,
) -> Result<SliceFramingAnalysis> {
    if !slice_video.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "slice video does not exist: {}",
            slice_video.display()
        )));
    }

    let src_info = probe_video_stream_info(slice_video)?;
    let dur = src_info.duration_sec.max(0.05);
    let aspect = if src_info.height > 0 {
        src_info.width as f64 / src_info.height as f64
    } else {
        1.0
    };

    if aspect <= 0.65 || aspect <= 1.20 {
        return Ok(plan_slice_framing_analysis(
            src_info.width,
            src_info.height,
            &[],
            dur,
        ));
    }

    let onnx_path = models_dir.join(YUNET_MODEL_FILENAME);
    let mut detector = YuNetDetector::load(&onnx_path)?;
    let sampled_frames =
        sample_clip_faces_detailed(slice_video, 0.0, dur, FRAMING_SAMPLE_FPS, &mut detector)?;
    Ok(plan_slice_framing_analysis(
        src_info.width,
        src_info.height,
        &sampled_frames,
        dur,
    ))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderClipOutput {
    pub output_mp4: PathBuf,
    pub duration_sec: f64,
    pub layout_used: LayoutMode,
    pub encoder_used: EncoderBackend,
    pub file_size_bytes: u64,
    pub render_ms: u64,
}

fn to_absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn copy_font_files(src_dir: &Path, dst_dir: &Path) -> Result<()> {
    if !src_dir.is_dir() {
        return Err(MediaError::InvalidInput(format!(
            "fonts directory does not exist: {}",
            src_dir.display()
        )));
    }
    std::fs::create_dir_all(dst_dir)?;

    for entry in std::fs::read_dir(src_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "woff" | "woff2") {
            if let Some(name) = path.file_name() {
                std::fs::copy(&path, dst_dir.join(name))?;
            }
        }
    }
    Ok(())
}

fn needs_face_sampling(
    src_w: u32,
    src_h: u32,
    requested: LayoutMode,
    manual_facecam: Option<NormalizedRect>,
) -> bool {
    let aspect = if src_h > 0 {
        src_w as f64 / src_h as f64
    } else {
        1.0
    };
    match requested {
        LayoutMode::Blur | LayoutMode::PassthroughVertical => false,
        LayoutMode::Split => manual_facecam.is_none(),
        LayoutMode::Auto | LayoutMode::Face => {
            if aspect <= 0.65 || aspect <= 1.20 {
                false
            } else {
                true
            }
        }
    }
}

pub(crate) fn build_ffmpeg_render_args(
    trim_start_sec: f64,
    trim_end_sec: f64,
    abs_source: &Path,
    abs_output: &Path,
    encoder: EncoderBackend,
    use_legacy_script_flag: bool,
) -> Vec<String> {
    let mut args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-ss".to_string(),
        format!("{trim_start_sec:.3}"),
        "-to".to_string(),
        format!("{trim_end_sec:.3}"),
        "-i".to_string(),
        abs_source.to_string_lossy().into_owned(),
        if use_legacy_script_flag {
            "-filter_complex_script".to_string()
        } else {
            "-/filter_complex".to_string()
        },
        "filtergraph.txt".to_string(),
        "-map".to_string(),
        "[vout]".to_string(),
        "-map".to_string(),
        "0:a?".to_string(),
    ];

    match encoder {
        EncoderBackend::Qsv => args.extend([
            "-c:v".to_string(),
            "h264_qsv".to_string(),
            "-global_quality".to_string(),
            "21".to_string(),
            "-look_ahead".to_string(),
            "0".to_string(),
        ]),
        EncoderBackend::Nvenc => args.extend([
            "-c:v".to_string(),
            "h264_nvenc".to_string(),
            "-preset".to_string(),
            "p4".to_string(),
            "-cq".to_string(),
            "21".to_string(),
        ]),
        EncoderBackend::Libx264 => args.extend([
            "-c:v".to_string(),
            "libx264".to_string(),
            "-preset".to_string(),
            "veryfast".to_string(),
            "-crf".to_string(),
            "21".to_string(),
        ]),
    }

    args.extend([
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        "128k".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        abs_output.to_string_lossy().into_owned(),
    ]);

    args
}

fn invoke_ffmpeg_in_job_dir(job_dir: &Path, args: &[String]) -> Result<std::process::Output> {
    ffmpeg_command_std()
        .current_dir(job_dir)
        .args(args)
        .output()
        .map_err(|e| MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: format!("failed to spawn `ffmpeg`: {e}"),
        })
}

fn run_ffmpeg_with_script_compat(
    job_dir: &Path,
    trim_start_sec: f64,
    trim_end_sec: f64,
    abs_source: &Path,
    abs_output: &Path,
    encoder: EncoderBackend,
) -> std::result::Result<(), String> {
    let args = build_ffmpeg_render_args(
        trim_start_sec,
        trim_end_sec,
        abs_source,
        abs_output,
        encoder,
        false,
    );
    let out = invoke_ffmpeg_in_job_dir(job_dir, &args).map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if stderr.contains("Unrecognized option '/filter_complex'") {
        let legacy_args = build_ffmpeg_render_args(
            trim_start_sec,
            trim_end_sec,
            abs_source,
            abs_output,
            encoder,
            true,
        );
        let retry = invoke_ffmpeg_in_job_dir(job_dir, &legacy_args).map_err(|e| e.to_string())?;
        if retry.status.success() {
            return Ok(());
        }
        return Err(String::from_utf8_lossy(&retry.stderr).trim().to_string());
    }

    Err(stderr)
}

/// Renders a vertical `1080x1920` MP4 clip with burned-in `.ass` karaoke/hook/watermark overlays,
/// running `ffmpeg` inside `req.job_dir` with relative `ass=clip.ass:fontsdir=fonts` and
/// automatic fallback from hardware encoders (`h264_qsv` / `h264_nvenc`) to `libx264`.
pub fn render_vertical_clip(req: RenderClipRequest) -> Result<RenderClipOutput> {
    let start_clock = Instant::now();

    if !req.source_video.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "source video does not exist: {}",
            req.source_video.display()
        )));
    }
    if !req.trim_start_sec.is_finite() || !req.trim_end_sec.is_finite() {
        return Err(MediaError::InvalidInput(
            "trim_start_sec and trim_end_sec must be finite".into(),
        ));
    }
    let trim_start = req.trim_start_sec.max(0.0);
    if req.trim_end_sec <= trim_start {
        return Err(MediaError::InvalidInput(format!(
            "trim_end_sec ({}) must exceed trim_start_sec ({trim_start})",
            req.trim_end_sec
        )));
    }

    let abs_source = to_absolute_path(&req.source_video)?;
    let abs_output = to_absolute_path(&req.output_mp4)?;

    std::fs::create_dir_all(&req.job_dir)?;
    copy_font_files(&req.fonts_src_dir, &req.job_dir.join("fonts"))?;
    if let Some(parent) = abs_output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let src_info = probe_video_stream_info(&abs_source)?;
    let effective_end = if src_info.duration_sec > 0.0 {
        req.trim_end_sec.min(src_info.duration_sec).max(trim_start + 0.05)
    } else {
        req.trim_end_sec
    };
    let clip_dur = (effective_end - trim_start).max(0.05);

    let plan = if let Some(ref precomputed) = req.slice_framing {
        if precomputed.source_width == src_info.width && precomputed.source_height == src_info.height {
            resolve_plan_from_slice_analysis(
                precomputed,
                req.requested_layout,
                req.manual_facecam,
                trim_start,
                effective_end,
            )
        } else {
            let sampled_frames = if needs_face_sampling(
                src_info.width,
                src_info.height,
                req.requested_layout,
                req.manual_facecam,
            ) {
                let onnx_path = req.models_dir.join(YUNET_MODEL_FILENAME);
                let mut detector = YuNetDetector::load(&onnx_path)?;
                sample_clip_faces_detailed(
                    &abs_source,
                    trim_start,
                    effective_end,
                    FRAMING_SAMPLE_FPS,
                    &mut detector,
                )?
            } else {
                Vec::new()
            };
            plan_framing_strategy_detailed(
                src_info.width,
                src_info.height,
                req.requested_layout,
                &sampled_frames,
                req.manual_facecam,
                clip_dur,
            )
        }
    } else {
        let sampled_frames = if needs_face_sampling(
            src_info.width,
            src_info.height,
            req.requested_layout,
            req.manual_facecam,
        ) {
            let onnx_path = req.models_dir.join(YUNET_MODEL_FILENAME);
            let mut detector = YuNetDetector::load(&onnx_path)?;
            sample_clip_faces_detailed(
                &abs_source,
                trim_start,
                effective_end,
                FRAMING_SAMPLE_FPS,
                &mut detector,
            )?
        } else {
            Vec::new()
        };
        plan_framing_strategy_detailed(
            src_info.width,
            src_info.height,
            req.requested_layout,
            &sampled_frames,
            req.manual_facecam,
            clip_dur,
        )
    };
    let layout_used = plan.effective_layout_mode();

    let ass_doc = render_ass_document(&req.cues, &req.overlay_spec);
    std::fs::write(req.job_dir.join("clip.ass"), ass_doc)?;

    let filtergraph = build_filtergraph_script(
        &plan,
        src_info.width,
        src_info.height,
        "clip.ass",
        "fonts",
    );
    std::fs::write(req.job_dir.join("filtergraph.txt"), &filtergraph)?;

    let mut encoder_used = req.preferred_encoder;
    if let Err(err_msg) = run_ffmpeg_with_script_compat(
        &req.job_dir,
        trim_start,
        effective_end,
        &abs_source,
        &abs_output,
        encoder_used,
    ) {
        if encoder_used == EncoderBackend::Libx264 {
            return Err(MediaError::CommandFailed {
                program: "ffmpeg".into(),
                message: err_msg,
            });
        }
        encoder_used = EncoderBackend::Libx264;
        if let Err(fallback_err) = run_ffmpeg_with_script_compat(
            &req.job_dir,
            trim_start,
            effective_end,
            &abs_source,
            &abs_output,
            encoder_used,
        ) {
            return Err(MediaError::CommandFailed {
                program: "ffmpeg".into(),
                message: format!(
                    "{err_msg}; libx264 fallback also failed: {fallback_err}"
                ),
            });
        }
    }

    let meta = std::fs::metadata(&abs_output)?;
    let file_size_bytes = meta.len();
    if file_size_bytes == 0 {
        return Err(MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: "rendered MP4 file is 0 bytes".into(),
        });
    }

    let out_info = probe_video_stream_info(&abs_output)?;
    let duration_sec = if out_info.duration_sec > 0.0 {
        out_info.duration_sec
    } else {
        clip_dur
    };

    Ok(RenderClipOutput {
        output_mp4: abs_output,
        duration_sec,
        layout_used,
        encoder_used,
        file_size_bytes,
        render_ms: start_clock.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::{probe_video_stream_info, run_system_doctor};
    use clipper_core::types::WordTiming;
    use std::process::Command;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn ffmpeg_args_use_relative_filtergraph_and_expected_encoder_flags() {
        let qsv = build_ffmpeg_render_args(
            1.5,
            10.0,
            Path::new("/abs/src.mp4"),
            Path::new("/abs/out.mp4"),
            EncoderBackend::Qsv,
            false,
        );
        assert!(qsv.windows(2).any(|w| w == ["-/filter_complex", "filtergraph.txt"]));
        assert!(qsv.windows(2).any(|w| w == ["-c:v", "h264_qsv"]));
        assert!(qsv.windows(2).any(|w| w == ["-global_quality", "21"]));
        assert!(qsv.windows(2).any(|w| w == ["-look_ahead", "0"]));
    }

    #[test]
    fn render_vertical_clip_produces_1080x1920_h264_mp4_with_ass_and_relative_job_dir() {
        let root = repo_root();
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_render_e2e_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let source_mp4 = tmp_dir.join("source_720p.mp4");
        let output_mp4 = tmp_dir.join("final_vertical.mp4");
        let job_dir = tmp_dir.join("job_work");

        let mk_src = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30:duration=2.0",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100:duration=2.0",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
            ])
            .arg(&source_mp4)
            .output()
            .expect("spawn ffmpeg");
        assert!(
            mk_src.status.success(),
            "synthetic source creation failed: {}",
            String::from_utf8_lossy(&mk_src.stderr)
        );

        let models_dir = root.join("models");
        let fonts_src_dir = root.join("assets/fonts");
        let doctor = run_system_doctor(&models_dir);

        let cues = vec![SubtitleCue {
            start_sec: 0.1,
            end_sec: 1.8,
            text: "Momen gila".into(),
            words: vec![
                WordTiming {
                    word: "Momen".into(),
                    start_sec: 0.1,
                    end_sec: 0.9,
                },
                WordTiming {
                    word: "gila".into(),
                    start_sec: 0.9,
                    end_sec: 1.8,
                },
            ],
        }];
        let overlay_spec = AssOverlaySpec {
            hook_banner: Some("CLIP PALING GILA!".into()),
            watermark: Some("@clipperstudio".into()),
            source_credit: Some("Sumber: TestChannel".into()),
            ..AssOverlaySpec::default()
        };

        let result = render_vertical_clip(RenderClipRequest {
            source_video: source_mp4,
            trim_start_sec: 0.0,
            trim_end_sec: 2.0,
            output_mp4: output_mp4.clone(),
            job_dir: job_dir.clone(),
            fonts_src_dir,
            models_dir,
            requested_layout: LayoutMode::Auto,
            manual_facecam: None,
            slice_framing: None,
            cues,
            overlay_spec,
            preferred_encoder: doctor.encoder,
        })
        .expect("render_vertical_clip");

        assert!(result.file_size_bytes > 0);
        assert!(output_mp4.exists());

        assert!(job_dir.join("clip.ass").exists());
        assert!(job_dir
            .join("fonts/PlusJakartaSans-ExtraBold.ttf")
            .exists());
        let fg = std::fs::read_to_string(job_dir.join("filtergraph.txt"))
            .expect("read filtergraph.txt");
        assert!(fg.contains("ass=clip.ass:fontsdir=fonts"));
        assert!(!fg.contains("concat="));

        let out_info = probe_video_stream_info(&output_mp4).expect("probe output mp4");
        assert_eq!(out_info.width, 1080);
        assert_eq!(out_info.height, 1920);
        assert!((out_info.duration_sec - 2.0).abs() < 0.35);

        let probe_codec = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name",
                "-of",
                "default=noprint_wrappers=1:nokey=1",
            ])
            .arg(&output_mp4)
            .output()
            .expect("ffprobe codec");
        assert_eq!(
            String::from_utf8_lossy(&probe_codec.stdout).trim(),
            "h264"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn dynamic_face_and_split_screen_filtergraphs_execute_cleanly_in_ffmpeg() {
        use crate::framing::{FaceShot, FramingPlan};

        let root = repo_root();
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_render_modes_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(tmp_dir.join("fonts")).unwrap();
        copy_font_files(&root.join("assets/fonts"), &tmp_dir.join("fonts")).unwrap();

        let source_mp4 = tmp_dir.join("src.mp4");
        let mk_src = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30:duration=6.0",
                "-c:v",
                "libx264",
            ])
            .arg(&source_mp4)
            .status()
            .expect("spawn ffmpeg");
        assert!(mk_src.success());

        let ass_doc = render_ass_document(&[], &AssOverlaySpec::default());
        std::fs::write(tmp_dir.join("clip.ass"), ass_doc).unwrap();

        let doctor = run_system_doctor(&root.join("models"));

        // 1) Test 2-layer DynamicFace filtergraph with active shots + BlurredFit middle gap
        let dynamic_plan = FramingPlan::DynamicFace {
            shots: vec![
                FaceShot {
                    start_sec: 0.0,
                    end_sec: 2.0,
                    crop_center_x_norm: Some(0.30),
                },
                FaceShot {
                    start_sec: 2.0,
                    end_sec: 4.0,
                    crop_center_x_norm: None,
                },
                FaceShot {
                    start_sec: 4.0,
                    end_sec: 6.0,
                    crop_center_x_norm: Some(0.70),
                },
            ],
        };
        let fg_dyn = build_filtergraph_script(&dynamic_plan, 1280, 720, "clip.ass", "fonts");
        std::fs::write(tmp_dir.join("filtergraph.txt"), fg_dyn).unwrap();
        let dyn_out = tmp_dir.join("dyn_out.mp4");
        run_ffmpeg_with_script_compat(
            &tmp_dir,
            0.0,
            6.0,
            &source_mp4,
            &dyn_out,
            doctor.encoder,
        )
        .expect("DynamicFace ffmpeg render");
        let dyn_info = probe_video_stream_info(&dyn_out).expect("probe dyn_out");
        assert_eq!((dyn_info.width, dyn_info.height), (1080, 1920));

        // 2) Test SplitScreen render_vertical_clip end-to-end
        let split_out = tmp_dir.join("split_out.mp4");
        let split_res = render_vertical_clip(RenderClipRequest {
            source_video: source_mp4,
            trim_start_sec: 0.0,
            trim_end_sec: 2.0,
            output_mp4: split_out.clone(),
            job_dir: tmp_dir.join("split_job"),
            fonts_src_dir: root.join("assets/fonts"),
            models_dir: root.join("models"),
            requested_layout: LayoutMode::Split,
            manual_facecam: Some(NormalizedRect {
                x: 0.04,
                y: 0.04,
                w: 0.25,
                h: 0.28,
            }),
            slice_framing: None,
            cues: vec![],
            overlay_spec: AssOverlaySpec::default(),
            preferred_encoder: doctor.encoder,
        })
        .expect("SplitScreen render");
        assert_eq!(split_res.layout_used, LayoutMode::Split);
        let split_info = probe_video_stream_info(&split_out).expect("probe split_out");
        assert_eq!((split_info.width, split_info.height), (1080, 1920));

        // 2b) Test DualSpeakerSplit 50:50 filtergraph in FFmpeg
        let dual_plan = FramingPlan::DualSpeakerSplit {
            upper: NormalizedRect {
                x: 0.04,
                y: 0.08,
                w: 0.42,
                h: 0.66,
            },
            lower: NormalizedRect {
                x: 0.54,
                y: 0.08,
                w: 0.42,
                h: 0.66,
            },
        };
        let fg_dual = build_filtergraph_script(&dual_plan, 1280, 720, "clip.ass", "fonts");
        std::fs::write(tmp_dir.join("filtergraph.txt"), fg_dual).unwrap();
        let dual_out = tmp_dir.join("dual_out.mp4");
        run_ffmpeg_with_script_compat(
            &tmp_dir,
            0.0,
            2.0,
            &tmp_dir.join("src.mp4"),
            &dual_out,
            doctor.encoder,
        )
        .expect("DualSpeakerSplit ffmpeg render");
        let dual_info = probe_video_stream_info(&dual_out).expect("probe dual_out");
        assert_eq!((dual_info.width, dual_info.height), (1080, 1920));

        // 3) Test PassthroughVertical on already-vertical 1080x1920 input
        let vert_src = tmp_dir.join("vert_src.mp4");
        let vert_mk = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=1080x1920:r=24:d=1.0",
                "-c:v",
                "libx264",
            ])
            .arg(&vert_src)
            .status()
            .expect("spawn ffmpeg");
        assert!(vert_mk.success());
        let vert_out = tmp_dir.join("vert_out.mp4");
        let vert_res = render_vertical_clip(RenderClipRequest {
            source_video: vert_src,
            trim_start_sec: 0.0,
            trim_end_sec: 1.0,
            output_mp4: vert_out.clone(),
            job_dir: tmp_dir.join("vert_job"),
            fonts_src_dir: root.join("assets/fonts"),
            models_dir: root.join("models"),
            requested_layout: LayoutMode::Auto,
            manual_facecam: None,
            slice_framing: None,
            cues: vec![],
            overlay_spec: AssOverlaySpec::default(),
            preferred_encoder: doctor.encoder,
        })
        .expect("PassthroughVertical render");
        assert_eq!(vert_res.layout_used, LayoutMode::PassthroughVertical);
        let vert_info = probe_video_stream_info(&vert_out).expect("probe vert_out");
        assert_eq!((vert_info.width, vert_info.height), (1080, 1920));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
