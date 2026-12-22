use std::fmt;
use std::str::FromStr;

use clipper_core::types::{
    ChannelWeights, LayoutMode, NormalizedRect, SignalScores, SliceFramingAnalysis, SubtitleCue,
    TranscriptResult,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Database and repository error type for `clipper-db`.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("{entity} not found: {id}")]
    NotFound { entity: &'static str, id: String },

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("sqlite error: {0}")]
    Sqlx(#[from] sqlx::Error),

    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    #[error("json serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DbError>;

macro_rules! string_enum {
    ($name:ident { $($variant:ident => $str_val:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $str_val),+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = DbError;

            fn from_str(s: &str) -> Result<Self> {
                match s {
                    $($str_val => Ok(Self::$variant),)+
                    other => Err(DbError::InvalidInput(format!(
                        "invalid {} value: {other}",
                        stringify!($name)
                    ))),
                }
            }
        }
    };
}

string_enum!(ProjectStatus {
    Queued => "queued",
    Discovering => "discovering",
    AwaitingReview => "awaiting_review",
    Rendering => "rendering",
    Done => "done",
    Failed => "failed",
});

string_enum!(CandidateStatus {
    Pending => "pending",
    Approved => "approved",
    Rejected => "rejected",
    Rendering => "rendering",
    Rendered => "rendered",
});

string_enum!(FeedbackAction {
    Approve => "approve",
    Reject => "reject",
    Trim => "trim",
});

string_enum!(JobType {
    Discover => "discover",
    Prepare => "prepare",
    Render => "render",
});

string_enum!(JobStatus {
    Queued => "queued",
    Running => "running",
    Done => "done",
    Failed => "failed",
});

string_enum!(TikTokPublishMode {
    Inbox => "inbox",
    Direct => "direct",
});

string_enum!(SocialUploadStatus {
    QueuedRender => "queued_render",
    Initializing => "initializing",
    Uploading => "uploading",
    Processing => "processing",
    InboxReady => "inbox_ready",
    Published => "published",
    Failed => "failed",
});

pub(crate) fn layout_to_str(layout: LayoutMode) -> &'static str {
    match layout {
        LayoutMode::Auto => "auto",
        LayoutMode::Face => "face",
        LayoutMode::Split => "split",
        LayoutMode::Blur => "blur",
        LayoutMode::PassthroughVertical => "passthrough_vertical",
    }
}

pub(crate) fn layout_from_str(raw: &str) -> Result<LayoutMode> {
    match raw {
        "auto" | "Auto" => Ok(LayoutMode::Auto),
        "face" | "Face" => Ok(LayoutMode::Face),
        "split" | "Split" => Ok(LayoutMode::Split),
        "blur" | "Blur" => Ok(LayoutMode::Blur),
        "passthrough_vertical" | "PassthroughVertical" => Ok(LayoutMode::PassthroughVertical),
        other => Err(DbError::InvalidInput(format!(
            "invalid LayoutMode value: {other}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRow {
    pub id: String,
    pub source_url: String,
    pub platform: String,
    pub channel_id: Option<String>,
    pub channel_name: String,
    pub title: String,
    pub duration_sec: f64,
    pub category: String,
    pub status: ProjectStatus,
    pub auto_render_top_n: i64,
    pub translate_lang: Option<String>,
    pub default_layout: LayoutMode,
    pub source_video_path: Option<String>,
    pub audio_path: Option<String>,
    pub transcript_json: Option<String>,
    pub error_msg: Option<String>,
    pub created_at: String,
}

impl ProjectRow {
    /// Parses the stored `transcript_json` into a typed `TranscriptResult`, if present.
    pub fn parse_transcript(&self) -> Result<Option<TranscriptResult>> {
        self.transcript_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(DbError::from)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateRow {
    pub id: String,
    pub project_id: String,
    pub rank: i64,
    pub start_sec: f64,
    pub end_sec: f64,
    pub final_score: f64,
    pub llm_score: f64,
    pub audio_score: f64,
    pub chat_score: Option<f64>,
    pub reason: String,
    pub hook_banner: String,
    pub social_title: String,
    pub social_caption: String,
    pub hashtags: Vec<String>,
    pub suggested_layout: LayoutMode,
    pub facecam_rect: Option<NormalizedRect>,
    pub framing_analysis: Option<SliceFramingAnalysis>,
    pub subtitle_cues: Option<Vec<SubtitleCue>>,
    pub cues_locked: bool,
    pub status: CandidateStatus,
    pub slice_video_path: Option<String>,
    pub actual_slice_start_sec: Option<f64>,
    pub created_at: String,
}

impl CandidateRow {
    pub fn signal_scores(&self) -> SignalScores {
        SignalScores {
            llm: self.llm_score,
            audio: self.audio_score,
            chat: self.chat_score,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipRow {
    pub id: String,
    pub candidate_id: String,
    pub project_id: String,
    pub output_mp4_path: String,
    pub duration_sec: f64,
    pub layout_used: LayoutMode,
    pub file_size_bytes: i64,
    pub render_ms: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedbackEventRow {
    pub id: String,
    pub channel_id: Option<String>,
    pub platform: String,
    pub category: String,
    pub candidate_id: Option<String>,
    pub action: FeedbackAction,
    pub llm_score: f64,
    pub audio_score: f64,
    pub chat_score: Option<f64>,
    pub start_delta_sec: Option<f64>,
    pub end_delta_sec: Option<f64>,
    pub transcript_excerpt: String,
    pub reason: String,
    pub duration_sec: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelProfileRow {
    pub profile_key: String,
    pub w_llm: f64,
    pub w_audio: f64,
    pub w_chat: f64,
    pub mean_start_delta: f64,
    pub mean_end_delta: f64,
    pub sample_count: u32,
    pub updated_at: String,
}

impl ChannelProfileRow {
    pub fn to_channel_weights(&self) -> ChannelWeights {
        ChannelWeights {
            w_llm: self.w_llm,
            w_audio: self.w_audio,
            w_chat: self.w_chat,
            mean_start_delta: self.mean_start_delta,
            mean_end_delta: self.mean_end_delta,
            sample_count: self.sample_count,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRow {
    pub id: String,
    pub project_id: String,
    pub candidate_id: Option<String>,
    pub job_type: JobType,
    pub status: JobStatus,
    pub progress_pct: i64,
    pub stage_msg: String,
    pub attempts: i64,
    pub error_msg: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProject {
    pub source_url: String,
    pub platform: String,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub title: Option<String>,
    pub duration_sec: Option<f64>,
    pub category: Option<String>,
    pub auto_render_top_n: u32,
    pub translate_lang: Option<String>,
    pub default_layout: LayoutMode,
}

impl CreateProject {
    pub fn new(source_url: impl Into<String>) -> Self {
        Self {
            source_url: source_url.into(),
            platform: "unknown".to_string(),
            channel_id: None,
            channel_name: None,
            title: None,
            duration_sec: None,
            category: None,
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Auto,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectDiscoveryUpdate {
    pub platform: Option<String>,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub title: Option<String>,
    pub duration_sec: Option<f64>,
    pub category: Option<String>,
    pub source_video_path: Option<String>,
    pub audio_path: Option<String>,
    pub transcript: Option<TranscriptResult>,
    pub status: Option<ProjectStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CandidateStudioPatch {
    pub start_sec: Option<f64>,
    pub end_sec: Option<f64>,
    pub hook_banner: Option<String>,
    #[serde(default)]
    pub social_title: Option<String>,
    #[serde(default)]
    pub social_caption: Option<String>,
    #[serde(default)]
    pub hashtags: Option<Vec<String>>,
    pub suggested_layout: Option<LayoutMode>,
    pub facecam_rect: Option<NormalizedRect>,
    #[serde(default)]
    pub clear_facecam_rect: bool,
    pub subtitle_cues: Option<Vec<SubtitleCue>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateClip {
    pub candidate_id: String,
    pub project_id: String,
    pub output_mp4_path: String,
    pub duration_sec: f64,
    pub layout_used: LayoutMode,
    pub file_size_bytes: i64,
    pub render_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordFeedback {
    pub channel_id: Option<String>,
    pub platform: String,
    pub category: String,
    pub candidate_id: Option<String>,
    pub action: FeedbackAction,
    pub scores: SignalScores,
    pub trim_delta: Option<(f64, f64)>,
    pub transcript_excerpt: String,
    pub reason: String,
    pub duration_sec: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SocialAccountRow {
    pub id: String,
    pub platform: String,
    pub open_id: String,
    pub display_name: String,
    pub avatar_url: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: String,
    pub refresh_expires_at: String,
    pub scopes: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Public view of a connected social account with OAuth tokens omitted so secrets never leave the backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SocialAccountPublic {
    pub id: String,
    pub platform: String,
    pub open_id: String,
    pub display_name: String,
    pub avatar_url: String,
    pub expires_at: String,
    pub refresh_expires_at: String,
    pub scopes: String,
    pub created_at: String,
    pub updated_at: String,
}

impl SocialAccountRow {
    pub fn to_public(&self) -> SocialAccountPublic {
        SocialAccountPublic {
            id: self.id.clone(),
            platform: self.platform.clone(),
            open_id: self.open_id.clone(),
            display_name: self.display_name.clone(),
            avatar_url: self.avatar_url.clone(),
            expires_at: self.expires_at.clone(),
            refresh_expires_at: self.refresh_expires_at.clone(),
            scopes: self.scopes.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

impl From<SocialAccountRow> for SocialAccountPublic {
    fn from(row: SocialAccountRow) -> Self {
        row.to_public()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertSocialAccount {
    pub platform: String,
    pub open_id: String,
    pub display_name: String,
    pub avatar_url: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: String,
    pub refresh_expires_at: String,
    pub scopes: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SocialUploadRow {
    pub id: String,
    pub project_id: String,
    pub candidate_id: String,
    pub clip_id: Option<String>,
    pub account_id: String,
    pub platform: String,
    pub mode: TikTokPublishMode,
    pub status: SocialUploadStatus,
    pub caption: String,
    pub privacy_level: Option<String>,
    pub disable_comment: bool,
    pub disable_duet: bool,
    pub disable_stitch: bool,
    pub publish_id: Option<String>,
    pub progress_pct: i64,
    pub stage_msg: String,
    pub error_msg: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSocialUpload {
    pub project_id: String,
    pub candidate_id: String,
    pub clip_id: Option<String>,
    pub account_id: String,
    pub platform: String,
    pub mode: TikTokPublishMode,
    pub status: SocialUploadStatus,
    pub caption: String,
    pub privacy_level: Option<String>,
    pub disable_comment: bool,
    pub disable_duet: bool,
    pub disable_stitch: bool,
    pub progress_pct: i64,
    pub stage_msg: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SocialUploadUpdate {
    pub clip_id: Option<String>,
    pub status: Option<SocialUploadStatus>,
    pub publish_id: Option<String>,
    pub progress_pct: Option<i64>,
    pub stage_msg: Option<String>,
    pub error_msg: Option<String>,
    pub clear_error: bool,
}
