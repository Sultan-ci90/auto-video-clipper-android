use std::path::{Path, PathBuf};

use clipper_core::runtime::{ffmpeg_command_std, ffprobe_command_std, is_android_runtime};
use serde::{Deserialize, Serialize};

use crate::ytdlp_exec::exec_ytdlp;
use crate::{MediaError, Result};

const YUNET_MODEL_FILENAME: &str = "face_detection_yunet_2023mar.onnx";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderBackend {
    #[serde(alias = "Qsv")]
    Qsv,
    #[serde(alias = "Nvenc")]
    Nvenc,
    #[serde(alias = "Libx264")]
    Libx264,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ffmpeg_ok: bool,
    pub ffprobe_ok: bool,
    pub ytdlp_ok: bool,
    pub yunet_ok: bool,
    pub ort_dll_ok: bool,
    pub whisper_cli_ok: bool,
    pub encoder: EncoderBackend,
    #[serde(default = "default_platform")]
    pub platform: String,
    #[serde(default)]
    pub libass_ok: bool,
    pub warnings: Vec<String>,
}

fn default_platform() -> String {
    if is_android_runtime() {
        "android".to_string()
    } else {
        "desktop".to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    pub width: u32,
    pub height: u32,
    pub duration_sec: f64,
    pub fps: f64,
}

pub(crate) fn ort_dll_filename() -> String {
    format!(
        "{}onnxruntime{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

/// Resolves the isolated ONNX Runtime dynamic library path from `CLIPPER_ORT_DLL` or `base_dir`,
/// avoiding accidental loads from `C:\Windows\System32\onnxruntime.dll`.
pub(crate) fn resolve_ort_dll_path(base_dir: &Path) -> std::result::Result<PathBuf, PathBuf> {
    if let Some(override_path) = std::env::var_os("CLIPPER_ORT_DLL").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(override_path);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(path)
        };
    }

    let candidate = base_dir.join(ort_dll_filename());
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(candidate)
    }
}

fn command_check(program: &str, args: &[&str]) -> std::result::Result<(), String> {
    let mut cmd = match program {
        "ffmpeg" => ffmpeg_command_std(),
        "ffprobe" => ffprobe_command_std(),
        other => std::process::Command::new(other),
    };
    match cmd.args(args).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let first_err = String::from_utf8_lossy(&out.stderr)
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("exit code {:?}", out.status.code()));
            Err(first_err)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn command_succeeds(program: &str, args: &[&str]) -> bool {
    command_check(program, args).is_ok()
}

fn probe_libass_filter() -> bool {
    ffmpeg_command_std()
        .args(["-hide_banner", "-filters"])
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|line| line.split_whitespace().nth(1) == Some("ass"))
        })
}

fn probe_hardware_encoder() -> (EncoderBackend, Vec<String>) {
    let mut warnings = Vec::new();
    if is_android_runtime() {
        return (EncoderBackend::Libx264, warnings);
    }

    if command_succeeds(
        "ffmpeg",
        &[
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.04",
            "-c:v",
            "h264_qsv",
            "-global_quality",
            "21",
            "-look_ahead",
            "0",
            "-f",
            "null",
            "-",
        ],
    ) {
        return (EncoderBackend::Qsv, warnings);
    }

    if command_succeeds(
        "ffmpeg",
        &[
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.04",
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p4",
            "-cq",
            "21",
            "-f",
            "null",
            "-",
        ],
    ) {
        warnings.push("h264_qsv probe failed; using h264_nvenc".to_string());
        return (EncoderBackend::Nvenc, warnings);
    }

    warnings.push(
        "hardware encoder probes (h264_qsv, h264_nvenc) failed; falling back to software libx264"
            .to_string(),
    );
    (EncoderBackend::Libx264, warnings)
}

/// Checks external binaries, bundled YuNet ONNX + ONNX Runtime DLL, and runs a real 1-frame
/// hardware encoder null-encode probe (`h264_qsv` -> `h264_nvenc` -> `libx264`).
pub fn run_system_doctor(models_dir: &Path) -> DoctorReport {
    let mut warnings = Vec::new();

    let ffmpeg_ok = match command_check("ffmpeg", &["-version"]) {
        Ok(()) => true,
        Err(err) => {
            warnings.push(format!("ffmpeg binary failed `-version` check: {err}"));
            false
        }
    };

    let ffprobe_ok = command_succeeds("ffprobe", &["-version"]);
    if !ffprobe_ok {
        warnings.push("ffprobe binary not found or failed `-version` check".to_string());
    }

    let ytdlp_ok = exec_ytdlp(&["--version".to_string()], None).is_ok_and(|o| o.success);
    if !ytdlp_ok {
        warnings.push("yt-dlp binary or bridge not available or failed `--version` check".to_string());
    }

    let android = is_android_runtime();
    let whisper_cli_ok = if android {
        false
    } else {
        let ok = command_succeeds("whisper-cli", &["--help"]);
        if !ok {
            warnings.push(
                "optional whisper-cli binary not found in PATH; local CPU ASR fallback unavailable"
                    .to_string(),
            );
        }
        ok
    };

    let yunet_path = models_dir.join(YUNET_MODEL_FILENAME);
    let yunet_ok = yunet_path.is_file();
    if !yunet_ok {
        warnings.push(format!(
            "YuNet ONNX model not found at `{}`",
            yunet_path.display()
        ));
    }

    let ort_dll_ok = match resolve_ort_dll_path(models_dir) {
        Ok(_) => true,
        Err(expected) => {
            warnings.push(format!(
                "ONNX Runtime dynamic library not found at `{}`",
                expected.display()
            ));
            false
        }
    };

    let libass_ok = if ffmpeg_ok {
        let ok = probe_libass_filter();
        if !ok {
            warnings.push("FFmpeg build is missing `ass` (libass) subtitle filter".to_string());
        }
        ok
    } else {
        false
    };

    let encoder = if ffmpeg_ok && !android {
        let (detected, enc_warnings) = probe_hardware_encoder();
        warnings.extend(enc_warnings);
        detected
    } else {
        EncoderBackend::Libx264
    };

    DoctorReport {
        ffmpeg_ok,
        ffprobe_ok,
        ytdlp_ok,
        yunet_ok,
        ort_dll_ok,
        whisper_cli_ok,
        encoder,
        platform: default_platform(),
        libass_ok,
        warnings,
    }
}

fn parse_ffprobe_rate(rate_str: Option<&str>) -> Option<f64> {
    let s = rate_str?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("N/A") {
        return None;
    }
    if let Some((num_s, den_s)) = s.split_once('/') {
        let num: f64 = num_s.trim().parse().ok()?;
        let den: f64 = den_s.trim().parse().ok()?;
        if num.is_finite() && den.is_finite() && num > 0.0 && den > 0.0 {
            return Some(num / den);
        }
        return None;
    }
    let val: f64 = s.parse().ok()?;
    if val.is_finite() && val > 0.0 {
        Some(val)
    } else {
        None
    }
}

fn parse_json_nonneg_f64(val: Option<&serde_json::Value>) -> Option<f64> {
    let v = val?;
    let parsed = if let Some(n) = v.as_f64() {
        Some(n)
    } else if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("N/A") {
            None
        } else {
            trimmed.parse::<f64>().ok()
        }
    } else {
        None
    }?;
    if parsed.is_finite() && parsed >= 0.0 {
        Some(parsed)
    } else {
        None
    }
}

/// Parses `ffprobe -v error -select_streams v:0 ... -of json` output into [`VideoStreamInfo`].
pub fn parse_ffprobe_video_stream_json(raw: &str) -> Result<VideoStreamInfo> {
    let root: serde_json::Value = serde_json::from_str(raw)?;
    let stream = root
        .get("streams")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .ok_or_else(|| MediaError::Parse("ffprobe JSON missing video stream `streams[0]`".into()))?;

    let width = stream
        .get("width")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&w| w > 0)
        .ok_or_else(|| MediaError::Parse("ffprobe JSON missing valid stream width".into()))?;

    let height = stream
        .get("height")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&h| h > 0)
        .ok_or_else(|| MediaError::Parse("ffprobe JSON missing valid stream height".into()))?;

    let fps = parse_ffprobe_rate(stream.get("r_frame_rate").and_then(|v| v.as_str()))
        .or_else(|| parse_ffprobe_rate(stream.get("avg_frame_rate").and_then(|v| v.as_str())))
        .unwrap_or(30.0);

    let duration_sec = parse_json_nonneg_f64(root.get("format").and_then(|f| f.get("duration")))
        .or_else(|| parse_json_nonneg_f64(stream.get("duration")))
        .unwrap_or(0.0);

    Ok(VideoStreamInfo {
        width,
        height,
        duration_sec,
        fps,
    })
}

/// Probes primary video stream dimensions, frame rate, and duration via `ffprobe`.
pub fn probe_video_stream_info(path: &Path) -> Result<VideoStreamInfo> {
    if !path.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "video file does not exist: {}",
            path.display()
        )));
    }

    let output = ffprobe_command_std()
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate,avg_frame_rate,duration",
            "-show_entries",
            "format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|e| MediaError::CommandFailed {
            program: "ffprobe".into(),
            message: format!("failed to spawn `ffprobe`: {e}"),
        })?;

    if !output.status.success() {
        return Err(MediaError::CommandFailed {
            program: "ffprobe".into(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_video_stream_json(&raw)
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
    fn system_doctor_detects_tools_models_and_encoder_on_host() {
        let report = run_system_doctor(&repo_models_dir());
        assert!(report.ffmpeg_ok, "expected ffmpeg to be available");
        assert!(report.ffprobe_ok, "expected ffprobe to be available");
        assert!(report.yunet_ok, "expected yunet onnx model in models/");
        assert!(report.libass_ok, "expected ffmpeg libass `ass` filter on host");
        assert_eq!(report.platform, default_platform());
    }

    #[test]
    fn system_doctor_warns_when_models_dir_missing() {
        let missing = std::env::temp_dir().join(format!(
            "clipper_missing_models_{}",
            std::process::id()
        ));
        let report = run_system_doctor(&missing);
        assert!(!report.yunet_ok);
        if std::env::var_os("CLIPPER_ORT_DLL").is_none() {
            assert!(!report.ort_dll_ok);
        }
        assert!(!report.warnings.is_empty());
    }

    #[test]
    fn parse_ffprobe_json_handles_fractional_fps_and_duration() {
        let raw = r#"{
            "streams": [{"width": 1920, "height": 1080, "r_frame_rate": "30000/1001"}],
            "format": {"duration": "12.500000"}
        }"#;
        let info = parse_ffprobe_video_stream_json(raw).expect("parse ffprobe json");
        assert_eq!(info.width, 1920);
        assert_eq!(info.height, 1080);
        assert!((info.duration_sec - 12.5).abs() < 1e-6);
        assert!((info.fps - 29.97002997).abs() < 1e-4);
    }

    #[test]
    fn probe_video_stream_info_reads_synthetic_mp4() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_doctor_probe_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let mp4 = tmp_dir.join("sample.mp4");

        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=1280x720:r=24:d=1.5",
                "-c:v",
                "libx264",
            ])
            .arg(&mp4)
            .status()
            .expect("spawn ffmpeg");
        assert!(status.success());

        let info = probe_video_stream_info(&mp4).expect("probe video stream info");
        assert_eq!(info.width, 1280);
        assert_eq!(info.height, 720);
        assert!((info.duration_sec - 1.5).abs() < 0.2);
        assert!((info.fps - 24.0).abs() < 0.5);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
