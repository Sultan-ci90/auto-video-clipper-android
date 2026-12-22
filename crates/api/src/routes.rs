use std::collections::HashMap;
use std::path::Path;

use axum::body::{Body, Bytes};
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use clipper_core::ass::map_translated_text_to_cue_words;
use clipper_core::types::{LayoutMode, NormalizedRect, SubtitleCue};
use clipper_db::{
    CandidateRow, CandidateStatus, CandidateStudioPatch, CreateProject, CreateSocialUpload,
    DbError, FeedbackAction, JobRow, JobStatus, JobType, ProjectRow, RecordFeedback,
    SocialAccountPublic, SocialUploadStatus, TikTokPublishMode, UpsertSocialAccount,
};
use clipper_media::{run_system_doctor, validate_source_url, DoctorReport};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

use crate::sse::{ProgressEvent, TikTokOAuthEvent};
use crate::AppState;

const SETTING_KEYS: &[&str] = &[
    "gemini_api_key",
    "groq_api_key",
    "custom_openai_url",
    "custom_openai_key",
    "custom_llm_model",
    "whisper_cli_path",
    "whisper_model_path",
    "watermark_text",
    "show_source_credit",
    "cookie_mode",
    "cookies_file_path",
    "preferred_encoder",
    "default_translate_lang",
];

const SYSTEM_ONLY_SETTING_KEYS: &[&str] = &[
    "tiktok_client_key",
    "tiktok_client_secret",
    "tiktok_redirect_uri",
];

#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    NotFound(String),
    Internal(String),
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::NotFound { entity, id } => Self::NotFound(format!("{entity} not found: {id}")),
            DbError::InvalidInput(msg) => Self::BadRequest(msg),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, m),
            Self::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug, Deserialize, Default)]
pub struct DoctorQuery {
    #[serde(default)]
    pub refresh: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DoctorResponse {
    #[serde(flatten)]
    pub report: DoctorReport,
    pub data_dir: String,
    pub is_windows: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateProjectRequest {
    pub url: String,
    #[serde(default)]
    pub auto_render_top_n: u32,
    #[serde(default)]
    pub translate_lang: Option<String>,
    #[serde(default)]
    pub default_layout: LayoutMode,
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CreateProjectResponse {
    pub project: ProjectRow,
    pub job: JobRow,
}

#[derive(Debug, Deserialize, Default)]
pub struct PrepareCandidateRequest {
    #[serde(default)]
    pub force_regenerate_cues: bool,
    #[serde(default)]
    pub prefer_whisper: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCandidateRequest {
    #[serde(default)]
    pub start_sec: Option<f64>,
    #[serde(default)]
    pub end_sec: Option<f64>,
    #[serde(default)]
    pub hook_banner: Option<String>,
    #[serde(default)]
    pub social_title: Option<String>,
    #[serde(default)]
    pub social_caption: Option<String>,
    #[serde(default)]
    pub hashtags: Option<Vec<String>>,
    #[serde(default, alias = "layout")]
    pub suggested_layout: Option<LayoutMode>,
    #[serde(default)]
    pub facecam_rect: Option<NormalizedRect>,
    #[serde(default)]
    pub clear_facecam_rect: bool,
    #[serde(default)]
    pub subtitle_cues: Option<Vec<SubtitleCue>>,
}

#[derive(Debug, Deserialize)]
pub struct FeedbackRequest {
    pub action: String,
    #[serde(default)]
    pub render_now: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct CookiesUploadPayload {
    content: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct DownloadQuery {
    #[serde(default)]
    pub download: Option<String>,
}

fn queued_event(job: &JobRow, stage_msg: &str) -> ProgressEvent {
    ProgressEvent {
        job_id: job.id.clone(),
        project_id: job.project_id.clone(),
        candidate_id: job.candidate_id.clone(),
        job_type: job.job_type,
        status: JobStatus::Queued,
        progress_pct: 0,
        stage_msg: stage_msg.to_string(),
        error_msg: None,
    }
}

fn build_settings_map(stored: HashMap<String, String>) -> HashMap<String, String> {
    let mut out = HashMap::with_capacity(SETTING_KEYS.len() + stored.len());
    for &key in SETTING_KEYS {
        let default_val = match key {
            "cookie_mode" => "none",
            "show_source_credit" => "true",
            "preferred_encoder" => "auto",
            _ => "",
        };
        out.insert(key.to_string(), default_val.to_string());
    }
    for (k, v) in stored {
        if SYSTEM_ONLY_SETTING_KEYS.contains(&k.as_str()) {
            continue;
        }
        out.insert(k, v);
    }
    out
}

fn parse_bool_query_flag(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let trimmed = v.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
    })
}

pub async fn get_doctor(
    State(state): State<AppState>,
    Query(query): Query<DoctorQuery>,
) -> ApiResult<Json<DoctorResponse>> {
    let force_refresh = parse_bool_query_flag(query.refresh.as_deref());
    let cached = if force_refresh {
        None
    } else {
        state.doctor_cache.read().await.clone()
    };

    let report = match cached {
        Some(r) => r,
        None => {
            let models_dir = state.models_dir.clone();
            let fresh = tokio::task::spawn_blocking(move || run_system_doctor(&models_dir))
                .await
                .map_err(|e| ApiError::Internal(format!("doctor task panicked: {e}")))?;
            *state.doctor_cache.write().await = Some(fresh.clone());
            fresh
        }
    };

    Ok(Json(DoctorResponse {
        report,
        data_dir: state.data_dir.to_string_lossy().into_owned(),
        is_windows: cfg!(windows),
    }))
}

pub async fn get_settings(State(state): State<AppState>) -> ApiResult<Json<HashMap<String, String>>> {
    let stored = state.repo.get_settings().await?;
    Ok(Json(build_settings_map(stored)))
}

pub async fn put_settings(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> ApiResult<Json<HashMap<String, String>>> {
    let root_obj = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("settings body must be a JSON object".to_string()))?;

    let entries_obj = if root_obj.len() == 1 {
        if let Some(inner) = root_obj.get("settings").and_then(|v| v.as_object()) {
            inner
        } else {
            root_obj
        }
    } else {
        root_obj
    };

    let mut parsed = HashMap::with_capacity(entries_obj.len());
    for (key, val) in entries_obj {
        let trimmed_key = key.trim();
        if trimmed_key.is_empty() {
            return Err(ApiError::BadRequest(
                "setting key must not be empty".to_string(),
            ));
        }
        if SYSTEM_ONLY_SETTING_KEYS.contains(&trimmed_key) {
            continue;
        }
        let str_val = match val {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            Value::Null => String::new(),
            _ => {
                return Err(ApiError::BadRequest(format!(
                    "setting `{trimmed_key}` value must be string, boolean, number, or null"
                )))
            }
        };

        if trimmed_key == "cookie_mode"
            && !matches!(str_val.as_str(), "none" | "cookies_file" | "firefox")
        {
            return Err(ApiError::BadRequest(format!(
                "invalid cookie_mode `{str_val}`; expected none, cookies_file, or firefox"
            )));
        }

        if trimmed_key == "preferred_encoder"
            && !matches!(str_val.as_str(), "auto" | "qsv" | "nvenc" | "libx264")
        {
            return Err(ApiError::BadRequest(format!(
                "invalid preferred_encoder `{str_val}`; expected auto, qsv, nvenc, or libx264"
            )));
        }

        parsed.insert(trimmed_key.to_string(), str_val);
    }

    state.repo.upsert_settings(&parsed).await?;
    let stored = state.repo.get_settings().await?;
    Ok(Json(build_settings_map(stored)))
}

pub async fn upload_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let raw_str = std::str::from_utf8(&body)
        .map_err(|_| ApiError::BadRequest("cookies payload must be valid UTF-8".to_string()))?;

    let is_json_header = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));

    let content = if is_json_header || raw_str.trim_start().starts_with('{') {
        match serde_json::from_str::<CookiesUploadPayload>(raw_str) {
            Ok(parsed) => parsed.content,
            Err(err) if is_json_header => {
                return Err(ApiError::BadRequest(format!(
                    "invalid cookies JSON payload: {err}"
                )))
            }
            Err(_) => raw_str.to_string(),
        }
    } else {
        raw_str.to_string()
    };

    if content.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "cookies.txt content must not be empty".to_string(),
        ));
    }

    tokio::fs::create_dir_all(&state.data_dir)
        .await
        .map_err(|e| ApiError::Internal(format!("failed to create data_dir: {e}")))?;

    let cookies_path = state.data_dir.join("cookies.txt");
    tokio::fs::write(&cookies_path, content.as_bytes())
        .await
        .map_err(|e| ApiError::Internal(format!("failed to write cookies.txt: {e}")))?;

    let cookies_path_str = cookies_path.to_string_lossy().into_owned();
    let mut updates = HashMap::new();
    updates.insert("cookies_file_path".to_string(), cookies_path_str.clone());
    updates.insert("cookie_mode".to_string(), "cookies_file".to_string());
    state.repo.upsert_settings(&updates).await?;

    Ok(Json(json!({
        "cookie_mode": "cookies_file",
        "cookies_file_path": cookies_path_str,
    })))
}

pub async fn create_project(
    State(state): State<AppState>,
    Json(req): Json<CreateProjectRequest>,
) -> ApiResult<(StatusCode, Json<CreateProjectResponse>)> {
    let url = validate_source_url(&req.url).map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let translate_lang = req
        .translate_lang
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let project = state
        .repo
        .create_project(CreateProject {
            source_url: url.to_string(),
            platform: "unknown".to_string(),
            channel_id: None,
            channel_name: None,
            title: None,
            duration_sec: None,
            category: req.category,
            auto_render_top_n: req.auto_render_top_n,
            translate_lang,
            default_layout: req.default_layout,
        })
        .await?;

    let job = state
        .repo
        .enqueue_job(&project.id, None, JobType::Discover)
        .await?;

    state.emit_progress(queued_event(&job, "Queued for discovery"));
    state.notify_worker();

    Ok((StatusCode::CREATED, Json(CreateProjectResponse { project, job })))
}

pub async fn list_projects(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let projects = state.repo.list_projects().await?;
    Ok(Json(json!({ "projects": projects })))
}

pub async fn get_project_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let project = state.repo.get_project(&id).await?;
    let candidates = state.repo.list_candidates_for_project(&id).await?;
    let clips = state.repo.list_clips_for_project(&id).await?;
    let jobs = state.repo.list_jobs_for_project(&id).await?;
    let social_uploads = state.repo.list_social_uploads_for_project(&id).await?;

    let has_chat = candidates.iter().any(|c| c.chat_score.is_some());
    let channel_weights = state
        .repo
        .get_channel_weights(project.channel_id.as_deref(), &project.category, has_chat)
        .await?;

    Ok(Json(json!({
        "project": project,
        "candidates": candidates,
        "clips": clips,
        "channel_weights": channel_weights,
        "jobs": jobs,
        "social_uploads": social_uploads,
    })))
}

pub async fn delete_project(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    let _ = state.repo.get_project(&id).await?;
    let clips = state.repo.list_clips_for_project(&id).await?;
    state.repo.delete_project(&id).await?;

    let proj_dir = state.data_dir.join("projects").join(&id);
    let _ = tokio::fs::remove_dir_all(&proj_dir).await;
    for clip in clips {
        let _ = tokio::fs::remove_file(&clip.output_mp4_path).await;
    }

    Ok(StatusCode::NO_CONTENT)
}

pub async fn prepare_candidate(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let req: PrepareCandidateRequest = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PrepareCandidateRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::BadRequest(format!("invalid prepare payload: {e}")))?
    };

    let candidate = state.repo.get_candidate(&id).await?;
    let stage = if req.prefer_whisper {
        "force_whisper"
    } else if req.force_regenerate_cues {
        "force"
    } else {
        ""
    };
    let job = state
        .repo
        .enqueue_or_promote_prepare_job(&candidate.project_id, &candidate.id, stage)
        .await?;

    if job.status == JobStatus::Queued {
        let label = if req.prefer_whisper {
            "Queued for Whisper AI transcription"
        } else {
            "Queued for studio preparation"
        };
        state.emit_progress(queued_event(&job, label));
    }
    state.notify_worker();

    Ok(Json(json!({
        "candidate": candidate,
        "job": job,
    })))
}

fn build_transcript_excerpt(cand: &CandidateRow, project: &ProjectRow) -> String {
    if let Some(cues) = &cand.subtitle_cues {
        let joined: String = cues
            .iter()
            .map(|c| c.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            return joined.chars().take(400).collect();
        }
    }

    if let Ok(Some(transcript)) = project.parse_transcript() {
        let joined: String = transcript
            .cues
            .iter()
            .filter(|c| c.end_sec >= cand.start_sec - 2.0 && c.start_sec <= cand.end_sec + 2.0)
            .map(|c| c.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            return joined.chars().take(400).collect();
        }
    }

    if !cand.social_title.trim().is_empty() {
        cand.social_title.trim().to_string()
    } else {
        cand.hook_banner.trim().to_string()
    }
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_studio_cues(cues: Vec<SubtitleCue>) -> Vec<SubtitleCue> {
    cues.into_iter()
        .map(|cue| {
            let clean_text = collapse_whitespace(&cue.text);
            let words_joined = collapse_whitespace(
                &cue.words
                    .iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            if clean_text != words_joined {
                map_translated_text_to_cue_words(&cue, &clean_text)
            } else {
                cue
            }
        })
        .collect()
}

pub async fn update_candidate(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateCandidateRequest>,
) -> ApiResult<Json<Value>> {
    let existing = state.repo.get_candidate(&id).await?;
    let project = state.repo.get_project(&existing.project_id).await?;
    let normalized_cues = req.subtitle_cues.map(normalize_studio_cues);

    let updated = state
        .repo
        .update_candidate_studio(
            &id,
            CandidateStudioPatch {
                start_sec: req.start_sec,
                end_sec: req.end_sec,
                hook_banner: req.hook_banner,
                social_title: req.social_title,
                social_caption: req.social_caption,
                hashtags: req.hashtags,
                suggested_layout: req.suggested_layout,
                facecam_rect: req.facecam_rect,
                clear_facecam_rect: req.clear_facecam_rect,
                subtitle_cues: normalized_cues,
            },
        )
        .await?;

    let ds = updated.start_sec - existing.start_sec;
    let de = updated.end_sec - existing.end_sec;
    if ds.abs() >= 0.25 || de.abs() >= 0.25 {
        let excerpt = build_transcript_excerpt(&updated, &project);
        state
            .repo
            .record_feedback_and_update_weights(RecordFeedback {
                channel_id: project.channel_id.clone(),
                platform: project.platform.clone(),
                category: project.category.clone(),
                candidate_id: Some(updated.id.clone()),
                action: FeedbackAction::Trim,
                scores: updated.signal_scores(),
                trim_delta: Some((ds, de)),
                transcript_excerpt: excerpt,
                reason: updated.reason.clone(),
                duration_sec: (updated.end_sec - updated.start_sec).max(0.0),
            })
            .await?;
    }

    Ok(Json(json!({ "candidate": updated })))
}

pub async fn feedback_candidate(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<FeedbackRequest>,
) -> ApiResult<Json<Value>> {
    let (action, next_status) = match req.action.trim().to_ascii_lowercase().as_str() {
        "approve" => (FeedbackAction::Approve, CandidateStatus::Approved),
        "reject" => (FeedbackAction::Reject, CandidateStatus::Rejected),
        other => {
            return Err(ApiError::BadRequest(format!(
                "invalid feedback action `{other}`; expected \"approve\" or \"reject\""
            )))
        }
    };

    let existing = state.repo.get_candidate(&id).await?;
    let project = state.repo.get_project(&existing.project_id).await?;
    let candidate = state.repo.update_candidate_status(&id, next_status).await?;

    let excerpt = build_transcript_excerpt(&candidate, &project);
    let channel_weights = state
        .repo
        .record_feedback_and_update_weights(RecordFeedback {
            channel_id: project.channel_id.clone(),
            platform: project.platform.clone(),
            category: project.category.clone(),
            candidate_id: Some(candidate.id.clone()),
            action,
            scores: candidate.signal_scores(),
            trim_delta: None,
            transcript_excerpt: excerpt,
            reason: candidate.reason.clone(),
            duration_sec: (candidate.end_sec - candidate.start_sec).max(0.0),
        })
        .await?;

    let job = if action == FeedbackAction::Approve && req.render_now.unwrap_or(false) {
        let j = state
            .repo
            .enqueue_job(&project.id, Some(&candidate.id), JobType::Render)
            .await?;
        state.emit_progress(queued_event(&j, "Queued for MP4 render"));
        state.notify_worker();
        Some(j)
    } else {
        None
    };

    Ok(Json(json!({
        "candidate": candidate,
        "channel_weights": channel_weights,
        "job": job,
    })))
}

pub async fn render_candidate(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let candidate = state.repo.get_candidate(&id).await?;
    let job = state
        .repo
        .enqueue_job(&candidate.project_id, Some(&candidate.id), JobType::Render)
        .await?;

    state.emit_progress(queued_event(&job, "Queued for MP4 render"));
    state.notify_worker();

    Ok(Json(json!({ "job": job })))
}

pub async fn stream_candidate(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    req: Request<Body>,
) -> ApiResult<Response> {
    let candidate = state.repo.get_candidate(&id).await?;
    let slice_path = candidate.slice_video_path.ok_or_else(|| {
        ApiError::NotFound(format!("candidate `{id}` has no prepared video slice yet"))
    })?;

    if !Path::new(&slice_path).is_file() {
        return Err(ApiError::NotFound(format!(
            "candidate slice file missing on disk: {slice_path}"
        )));
    }

    let response = ServeFile::new(&slice_path)
        .oneshot(req)
        .await
        .unwrap_or_else(|err| match err {});
    Ok(response.map(Body::new))
}

fn safe_attachment_filename(path_str: &str, clip_id: &str) -> String {
    let raw = Path::new(path_str)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if cleaned.is_empty() {
        format!("clip-{clip_id}.mp4")
    } else {
        cleaned
    }
}

pub async fn get_clip_info(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let clip = state.repo.get_clip(&id).await?;
    let path = Path::new(&clip.output_mp4_path);
    let exists = path.is_file();
    let filename = safe_attachment_filename(&clip.output_mp4_path, &clip.id);
    Ok(Json(json!({
        "id": clip.id,
        "candidate_id": clip.candidate_id,
        "project_id": clip.project_id,
        "output_mp4_path": clip.output_mp4_path,
        "filename": filename,
        "file_size_bytes": clip.file_size_bytes,
        "duration_sec": clip.duration_sec,
        "exists": exists,
    })))
}

pub async fn download_clip(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<DownloadQuery>,
    req: Request<Body>,
) -> ApiResult<Response> {
    let clip = state.repo.get_clip(&id).await?;
    if !Path::new(&clip.output_mp4_path).is_file() {
        return Err(ApiError::NotFound(format!(
            "clip file missing on disk: {}",
            clip.output_mp4_path
        )));
    }

    let mut response = ServeFile::new(&clip.output_mp4_path)
        .oneshot(req)
        .await
        .unwrap_or_else(|err| match err {})
        .map(Body::new);

    let wants_attachment = parse_bool_query_flag(query.download.as_deref());

    if wants_attachment {
        let filename = safe_attachment_filename(&clip.output_mp4_path, &clip.id);
        if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
            response.headers_mut().insert(CONTENT_DISPOSITION, val);
        }
    }

    Ok(response)
}

pub async fn spa_fallback(State(state): State<AppState>, req: Request<Body>) -> Response {
    if req.uri().path().starts_with("/api/") || req.uri().path() == "/api" {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "API endpoint not found" })),
        )
            .into_response();
    }

    let index_html = state.web_dist_dir.join("index.html");
    if index_html.is_file() {
        let service = ServeDir::new(&state.web_dist_dir)
            .fallback(ServeFile::new(index_html));
        match service.oneshot(req).await {
            Ok(res) => return res.map(Body::new),
            Err(err) => match err {},
        }
    }

    Html(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Auto Video Clipper Studio</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:640px;margin:64px auto;padding:0 20px;\">\
         <h1>Auto Video Clipper Studio API</h1>\
         <p>The backend REST + SSE server is running. Build <code>web/dist</code> to serve the interactive Studio UI here.</p>\
         </body></html>",
    )
    .into_response()
}

#[derive(Debug, Deserialize, Default)]
pub struct TikTokCallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PublishTikTokRequest {
    pub account_id: String,
    #[serde(default = "default_tiktok_mode")]
    pub mode: TikTokPublishMode,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub privacy_level: Option<String>,
    #[serde(default)]
    pub disable_comment: bool,
    #[serde(default)]
    pub disable_duet: bool,
    #[serde(default)]
    pub disable_stitch: bool,
    #[serde(default)]
    pub clip_id: Option<String>,
    #[serde(default)]
    pub force_render: bool,
}

fn default_tiktok_mode() -> TikTokPublishMode {
    TikTokPublishMode::Inbox
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn oauth_callback_html(ok: bool, message: &str, payload_json: &Value) -> Html<String> {
    let title = if ok {
        "TikTok Berhasil Terhubung"
    } else {
        "Koneksi TikTok Gagal"
    };
    let accent = if ok { "#10b981" } else { "#f43f5e" };
    let safe_msg = escape_html(message);
    let safe_json = payload_json.to_string().replace("</", "<\\/");
    Html(format!(
        "<!doctype html><html lang=\"id\"><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:system-ui,-apple-system,sans-serif;background:#09090b;color:#f4f4f5;display:flex;min-height:100vh;align-items:center;justify-content:center;margin:0;padding:24px;\">\
         <div style=\"max-width:440px;width:100%;background:#18181b;border:1px solid #27272a;border-radius:16px;padding:28px;text-align:center;\">\
         <h1 style=\"margin:0 0 8px;font-size:20px;color:{accent};\">{title}</h1>\
         <p style=\"margin:0 0 20px;font-size:14px;color:#d4d4d8;line-height:1.5;\">{safe_msg}</p>\
         <p style=\"margin:0;font-size:12px;color:#71717a;\">Kamu boleh menutup tab/jendela ini dan kembali ke Studio.</p>\
         </div>\
         <script>\
         (function(){{\
           var msg={safe_json};\
           try {{ if (window.BroadcastChannel) {{ var ch=new BroadcastChannel('clipper_tiktok_oauth'); ch.postMessage(msg); ch.close(); }} }} catch(e){{}}\
           try {{ if (window.opener) {{ window.opener.postMessage(msg, '*'); }} }} catch(e){{}}\
           if (msg.ok) {{ setTimeout(function(){{ try {{ window.close(); }} catch(e){{}} }}, 1200); }}\
         }})();\
         </script></body></html>"
    ))
}

pub async fn list_tiktok_accounts(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let accounts: Vec<SocialAccountPublic> = state
        .repo
        .list_social_accounts(Some("tiktok"))
        .await?
        .into_iter()
        .map(SocialAccountPublic::from)
        .collect();
    Ok(Json(json!({
        "configured": state.tiktok_config.is_configured(),
        "accounts": accounts,
    })))
}

pub async fn start_tiktok_oauth(
    State(state): State<AppState>,
    _body: Bytes,
) -> ApiResult<Json<Value>> {
    let (client_key, _) = match (
        state.tiktok_config.client_key(),
        state.tiktok_config.client_secret(),
    ) {
        (Some(k), Some(s)) => (k, s),
        _ => {
            return Err(ApiError::BadRequest(
                "Login TikTok belum diaktifkan pada sistem ini.".to_string(),
            ));
        }
    };

    let redirect_uri = state.tiktok_config.redirect_uri();
    let (code_verifier, code_challenge) = crate::tiktok::generate_pkce_pair();
    let oauth_state = uuid::Uuid::new_v4().to_string();
    let authorize_url =
        crate::tiktok::build_authorize_url(client_key, &redirect_uri, &oauth_state, &code_challenge)
            .map_err(ApiError::BadRequest)?;

    {
        let mut pending = state.pending_tiktok_oauth.write().await;
        crate::tiktok::prune_expired_oauth_states(&mut pending);
        pending.insert(
            oauth_state.clone(),
            crate::tiktok::PendingTikTokOAuth {
                code_verifier,
                redirect_uri: redirect_uri.clone(),
                created_at: std::time::Instant::now(),
            },
        );
    }

    Ok(Json(json!({
        "authorize_url": authorize_url,
        "state": oauth_state,
        "redirect_uri": redirect_uri,
    })))
}

pub async fn tiktok_oauth_callback(
    State(state): State<AppState>,
    Query(query): Query<TikTokCallbackQuery>,
) -> Response {
    if let Some(err_code) = query.error.as_deref().filter(|s| !s.trim().is_empty()) {
        let desc = query
            .error_description
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(err_code);
        state.emit_tiktok_oauth(TikTokOAuthEvent {
            ok: false,
            account: None,
            error: Some(desc.to_string()),
        });
        let payload = json!({
            "type": "tiktok_oauth_complete",
            "ok": false,
            "error": desc,
        });
        return (StatusCode::BAD_REQUEST, oauth_callback_html(false, desc, &payload))
            .into_response();
    }

    let Some(oauth_state) = query.state.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        let msg = "Parameter state login tidak ditemukan.";
        state.emit_tiktok_oauth(TikTokOAuthEvent {
            ok: false,
            account: None,
            error: Some(msg.to_string()),
        });
        let payload = json!({ "type": "tiktok_oauth_complete", "ok": false, "error": msg });
        return (StatusCode::BAD_REQUEST, oauth_callback_html(false, msg, &payload))
            .into_response();
    };
    let Some(code) = query.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        let msg = "Kode otorisasi TikTok tidak ditemukan.";
        state.emit_tiktok_oauth(TikTokOAuthEvent {
            ok: false,
            account: None,
            error: Some(msg.to_string()),
        });
        let payload = json!({ "type": "tiktok_oauth_complete", "ok": false, "error": msg });
        return (StatusCode::BAD_REQUEST, oauth_callback_html(false, msg, &payload))
            .into_response();
    };

    let pending_entry = {
        let mut pending = state.pending_tiktok_oauth.write().await;
        crate::tiktok::prune_expired_oauth_states(&mut pending);
        pending.remove(oauth_state)
    };
    let Some(pending_entry) = pending_entry else {
        let msg = "Sesi login TikTok sudah kedaluwarsa atau tidak valid. Silakan klik Masuk TikTok lagi.";
        state.emit_tiktok_oauth(TikTokOAuthEvent {
            ok: false,
            account: None,
            error: Some(msg.to_string()),
        });
        let payload = json!({ "type": "tiktok_oauth_complete", "ok": false, "error": msg });
        return (StatusCode::BAD_REQUEST, oauth_callback_html(false, msg, &payload))
            .into_response();
    };

    let (Some(client_key), Some(client_secret)) = (
        state.tiktok_config.client_key(),
        state.tiktok_config.client_secret(),
    ) else {
        let msg = "Login TikTok belum diaktifkan pada sistem ini.";
        state.emit_tiktok_oauth(TikTokOAuthEvent {
            ok: false,
            account: None,
            error: Some(msg.to_string()),
        });
        let payload = json!({ "type": "tiktok_oauth_complete", "ok": false, "error": msg });
        return (StatusCode::BAD_REQUEST, oauth_callback_html(false, msg, &payload))
            .into_response();
    };

    let api_base = crate::tiktok::resolve_tiktok_api_base(&state);
    let token = match crate::tiktok::exchange_code_for_token(
        &api_base,
        client_key,
        client_secret,
        code,
        &pending_entry.redirect_uri,
        &pending_entry.code_verifier,
    )
    .await
    {
        Ok(t) => t,
        Err(msg) => {
            state.emit_tiktok_oauth(TikTokOAuthEvent {
                ok: false,
                account: None,
                error: Some(msg.clone()),
            });
            let payload = json!({ "type": "tiktok_oauth_complete", "ok": false, "error": msg });
            return (StatusCode::BAD_GATEWAY, oauth_callback_html(false, &msg, &payload))
                .into_response();
        }
    };

    let user_info = crate::tiktok::fetch_user_info(&api_base, &token.access_token)
        .await
        .unwrap_or_else(|_| crate::tiktok::TikTokUserInfo {
            open_id: token.open_id.clone(),
            display_name: "Akun TikTok".to_string(),
            avatar_url: String::new(),
        });
    let display_name = if user_info.display_name.trim().is_empty() {
        "Akun TikTok".to_string()
    } else {
        user_info.display_name
    };
    let (expires_at, refresh_expires_at) = crate::tiktok::token_expiry_timestamps(&token);

    let saved = match state
        .repo
        .upsert_social_account(UpsertSocialAccount {
            platform: "tiktok".to_string(),
            open_id: token.open_id,
            display_name: display_name.clone(),
            avatar_url: user_info.avatar_url,
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at,
            refresh_expires_at,
            scopes: token.scope,
        })
        .await
    {
        Ok(row) => row,
        Err(err) => {
            let msg = format!("Gagal menyimpan akun TikTok: {err}");
            state.emit_tiktok_oauth(TikTokOAuthEvent {
                ok: false,
                account: None,
                error: Some(msg.clone()),
            });
            let payload = json!({ "type": "tiktok_oauth_complete", "ok": false, "error": msg });
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                oauth_callback_html(false, &msg, &payload),
            )
                .into_response();
        }
    };

    let public_acc = saved.to_public();
    state.emit_tiktok_oauth(TikTokOAuthEvent {
        ok: true,
        account: Some(public_acc.clone()),
        error: None,
    });
    let msg = format!("Akun TikTok \"{display_name}\" siap digunakan untuk upload klip.");
    let payload = json!({
        "type": "tiktok_oauth_complete",
        "ok": true,
        "account": public_acc,
    });
    (StatusCode::OK, oauth_callback_html(true, &msg, &payload)).into_response()
}

pub async fn delete_tiktok_account(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    state.repo.delete_social_account(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_tiktok_creator_info(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let info = crate::tiktok::query_creator_info(&state, &id)
        .await
        .map_err(ApiError::BadRequest)?;
    Ok(Json(json!({ "creator_info": info })))
}

pub async fn publish_candidate_to_tiktok(
    State(state): State<AppState>,
    AxumPath(candidate_id): AxumPath<String>,
    Json(req): Json<PublishTikTokRequest>,
) -> ApiResult<Json<Value>> {
    let candidate = state.repo.get_candidate(&candidate_id).await?;
    let account = state.repo.get_social_account(&req.account_id).await?;
    if account.platform != "tiktok" {
        return Err(ApiError::BadRequest(
            "Akun sosial yang dipilih bukan akun TikTok.".to_string(),
        ));
    }

    let privacy_level = match req.mode {
        TikTokPublishMode::Inbox => None,
        TikTokPublishMode::Direct => Some(
            req.privacy_level
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("SELF_ONLY")
                .to_string(),
        ),
    };

    let ready_clip = if !req.force_render {
        if let Some(cid) = req.clip_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let clip = state.repo.get_clip(cid).await?;
            if clip.candidate_id == candidate.id && Path::new(&clip.output_mp4_path).is_file() {
                Some(clip)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    if let Some(clip) = ready_clip {
        let upload = state
            .repo
            .create_social_upload(CreateSocialUpload {
                project_id: candidate.project_id.clone(),
                candidate_id: candidate.id.clone(),
                clip_id: Some(clip.id),
                account_id: account.id,
                platform: "tiktok".to_string(),
                mode: req.mode,
                status: SocialUploadStatus::Initializing,
                caption: req.caption,
                privacy_level,
                disable_comment: req.disable_comment,
                disable_duet: req.disable_duet,
                disable_stitch: req.disable_stitch,
                progress_pct: 5,
                stage_msg: "Memulai upload ke TikTok...".to_string(),
            })
            .await?;

        crate::tiktok::spawn_tiktok_upload_task(state, upload.id.clone());
        return Ok(Json(json!({
            "upload": upload,
            "render_job": Value::Null,
        })));
    }

    // No ready MP4 (or edit requires re-render): queue upload waiting for render job completion.
    let upload = state
        .repo
        .create_social_upload(CreateSocialUpload {
            project_id: candidate.project_id.clone(),
            candidate_id: candidate.id.clone(),
            clip_id: None,
            account_id: account.id,
            platform: "tiktok".to_string(),
            mode: req.mode,
            status: SocialUploadStatus::QueuedRender,
            caption: req.caption,
            privacy_level,
            disable_comment: req.disable_comment,
            disable_duet: req.disable_duet,
            disable_stitch: req.disable_stitch,
            progress_pct: 0,
            stage_msg: "Menunggu render MP4 9:16 selesai...".to_string(),
        })
        .await?;

    let existing_jobs = state
        .repo
        .list_jobs_for_project(&candidate.project_id)
        .await?;
    let render_job = if let Some(active) = existing_jobs.into_iter().find(|j| {
        j.job_type == JobType::Render
            && j.candidate_id.as_deref() == Some(candidate.id.as_str())
            && matches!(j.status, JobStatus::Queued | JobStatus::Running)
    }) {
        active
    } else {
        let job = state
            .repo
            .enqueue_job(&candidate.project_id, Some(&candidate.id), JobType::Render)
            .await?;
        state.emit_progress(ProgressEvent {
            job_id: job.id.clone(),
            project_id: job.project_id.clone(),
            candidate_id: job.candidate_id.clone(),
            job_type: JobType::Render,
            status: JobStatus::Queued,
            progress_pct: 0,
            stage_msg: "Merender MP4 9:16 sebelum upload TikTok...".to_string(),
            error_msg: None,
        });
        state.notify_worker();
        job
    };

    Ok(Json(json!({
        "upload": upload,
        "render_job": render_job,
    })))
}

pub async fn get_tiktok_upload(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let upload = state.repo.get_social_upload(&id).await?;
    Ok(Json(json!({ "upload": upload })))
}
