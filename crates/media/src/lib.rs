use thiserror::Error;

pub mod chat;
pub mod doctor;
pub mod framing;
pub mod render;
pub mod sync;
pub mod ytdlp;
pub mod ytdlp_exec;
pub mod yunet;

/// Error type for media probing, downloading, caption parsing, livechat, PCM sync, ONNX framing, and rendering.
#[derive(Debug, Error)]
pub enum MediaError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("external command `{program}` failed: {message}")]
    CommandFailed { program: String, message: String },

    #[error("onnx runtime error: {0}")]
    Onnx(String),

    #[error("json error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, MediaError>;

pub use chat::{fetch_optional_livechat, parse_twitch_gql_page, parse_youtube_live_chat_json3};
pub use doctor::{
    parse_ffprobe_video_stream_json, probe_video_stream_info, run_system_doctor, DoctorReport,
    EncoderBackend, VideoStreamInfo,
};
pub use framing::{
    build_filtergraph_script, clip_shots_to_window, compute_pip_content_center_x,
    detect_dual_speaker_split, detect_persistent_pip_facecam, plan_framing_strategy,
    plan_framing_strategy_detailed, plan_slice_framing_analysis,
    resolve_plan_from_slice_analysis, DualSpeakerRects, FaceShot, FramingPlan,
    SliceFramingAnalysis,
};
pub use render::{
    analyze_slice_framing, render_vertical_clip, RenderClipOutput, RenderClipRequest,
    FRAMING_SAMPLE_FPS,
};
pub use sync::{
    estimate_slice_offset_sec, estimate_slice_offset_windowed, extract_pcm_mono_16k,
    extract_pcm_window_mono_16k,
};
pub use ytdlp::{
    build_ytdlp_base_args, build_ytdlp_command_args, clean_caption_segment_text,
    download_discovery_assets, download_or_slice_candidate_video,
    download_or_slice_candidate_video_opts, extract_or_synthesize_audio_ogg, has_audio_stream,
    natural_asr_word_hold_sec, parse_vtt, parse_youtube_json3, parse_ytdlp_metadata_json,
    probe_metadata, select_primary_caption_lang, validate_source_url, CookieAuth, DiscoveryAssets,
    VideoMetadata,
};
pub use ytdlp_exec::{exec_ytdlp, CmdOutput};
pub use yunet::{
    decode_yunet_outputs, decode_yunet_outputs_with_kps, sample_clip_faces,
    sample_clip_faces_detailed, FaceBox, FaceLandmarks, SampledFrame, YuNetDetector,
};
