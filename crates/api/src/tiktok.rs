use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::Path;
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use clipper_db::{
    SocialAccountRow, SocialUploadRow, SocialUploadStatus, SocialUploadUpdate, TikTokPublishMode,
};
use rand::Rng;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::AppState;

pub const DEFAULT_TIKTOK_API_BASE: &str = "https://open.tiktokapis.com";
pub const DEFAULT_TIKTOK_AUTH_URL: &str = "https://www.tiktok.com/v2/auth/authorize/";
pub const DEFAULT_TIKTOK_REDIRECT_URI: &str = "http://127.0.0.1:3000/api/tiktok/callback";
pub const TIKTOK_SCOPES: &str = "user.info.basic,video.upload,video.publish";

const OAUTH_STATE_TTL: Duration = Duration::from_secs(10 * 60);
const TOKEN_REFRESH_LEAD_SEC: i64 = 300;
const SINGLE_CHUNK_MAX_BYTES: u64 = 64 * 1024 * 1024;
const STANDARD_CHUNK_BYTES: u64 = 10 * 1024 * 1024;
const MAX_VIDEO_SIZE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_STATUS_POLL_ATTEMPTS: usize = 30;
const HTTP_TIMEOUT_SECS: u64 = 120;

const PKCE_CHARSET: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";

#[derive(Debug, Clone)]
pub struct PendingTikTokOAuth {
    pub code_verifier: String,
    pub redirect_uri: String,
    pub created_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TikTokChunkPlan {
    pub video_size: u64,
    pub chunk_size: u64,
    pub total_chunk_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TikTokTokenResponse {
    pub open_id: String,
    pub scope: String,
    pub access_token: String,
    pub expires_in: i64,
    pub refresh_token: String,
    pub refresh_expires_in: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TikTokUserInfo {
    pub open_id: String,
    pub display_name: String,
    pub avatar_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TikTokCreatorInfo {
    pub creator_avatar_url: String,
    pub creator_username: String,
    pub creator_nickname: String,
    pub privacy_level_options: Vec<String>,
    pub comment_disabled: bool,
    pub duet_disabled: bool,
    pub stitch_disabled: bool,
    pub max_video_post_duration_sec: i64,
}

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TikTokAppConfig {
    pub client_key: Option<String>,
    pub client_secret: Option<String>,
    pub redirect_uri: Option<String>,
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl TikTokAppConfig {
    pub fn from_env() -> Self {
        Self {
            client_key: non_empty_env("TIKTOK_CLIENT_KEY"),
            client_secret: non_empty_env("TIKTOK_CLIENT_SECRET"),
            redirect_uri: non_empty_env("TIKTOK_REDIRECT_URI"),
        }
    }

    pub fn client_key(&self) -> Option<&str> {
        self.client_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn client_secret(&self) -> Option<&str> {
        self.client_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn is_configured(&self) -> bool {
        self.client_key().is_some() && self.client_secret().is_some()
    }

    pub fn redirect_uri(&self) -> String {
        self.redirect_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_TIKTOK_REDIRECT_URI)
            .to_string()
    }
}

pub fn resolve_tiktok_api_base(state: &AppState) -> String {
    state
        .tiktok_api_base_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .or_else(|| {
            std::env::var("TIKTOK_API_BASE_URL")
                .ok()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_TIKTOK_API_BASE.to_string())
}

pub fn prune_expired_oauth_states(map: &mut HashMap<String, PendingTikTokOAuth>) {
    let now = Instant::now();
    map.retain(|_, v| now.duration_since(v.created_at) <= OAUTH_STATE_TTL);
}

/// Generates an RFC 7636 S256 PKCE `(code_verifier, code_challenge)` pair.
pub fn generate_pkce_pair() -> (String, String) {
    let mut rng = rand::thread_rng();
    let verifier: String = (0..64)
        .map(|_| {
            let idx = rng.gen_range(0..PKCE_CHARSET.len());
            PKCE_CHARSET[idx] as char
        })
        .collect();
    let challenge = compute_pkce_challenge(&verifier);
    (verifier, challenge)
}

/// TikTok Desktop Login Kit v2 expects lowercase hex-encoded SHA-256 for `code_challenge`
/// (unlike standard RFC 7636 Base64URL).
pub fn compute_pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn build_authorize_url(
    client_key: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
) -> Result<String, String> {
    let url = reqwest::Url::parse_with_params(
        DEFAULT_TIKTOK_AUTH_URL,
        &[
            ("client_key", client_key),
            ("scope", TIKTOK_SCOPES),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri),
            ("state", state),
            ("code_challenge", code_challenge),
            ("code_challenge_method", "S256"),
        ],
    )
    .map_err(|e| format!("failed to construct TikTok authorize URL: {e}"))?;
    Ok(url.to_string())
}

/// Computes TikTok `FILE_UPLOAD` chunk dimensions following official rules:
/// - `video_size <= 64 MiB`: single chunk (`chunk_size = video_size`, `total_chunk_count = 1`).
/// - `video_size > 64 MiB`: `10 MiB` standard chunks with floor division so leftover trailing
///   bytes merge into the final chunk (`<= 20 MiB <= 128 MiB`).
pub fn compute_tiktok_chunks(video_size: u64) -> Result<TikTokChunkPlan, String> {
    if video_size == 0 {
        return Err("video file is empty (0 bytes)".to_string());
    }
    if video_size > MAX_VIDEO_SIZE_BYTES {
        return Err("video file exceeds TikTok 4 GB upload limit".to_string());
    }
    if video_size <= SINGLE_CHUNK_MAX_BYTES {
        return Ok(TikTokChunkPlan {
            video_size,
            chunk_size: video_size,
            total_chunk_count: 1,
        });
    }
    let chunk_size = STANDARD_CHUNK_BYTES;
    let total_chunk_count = (video_size / chunk_size).max(1);
    if total_chunk_count > 1000 {
        return Err("video requires more than TikTok's 1000-chunk maximum".to_string());
    }
    Ok(TikTokChunkPlan {
        video_size,
        chunk_size,
        total_chunk_count,
    })
}

/// Returns inclusive `(start_byte, end_byte)` for zero-based `chunk_idx`.
pub fn chunk_byte_range(plan: TikTokChunkPlan, chunk_idx: u64) -> (u64, u64) {
    let start = chunk_idx * plan.chunk_size;
    let end = if chunk_idx + 1 >= plan.total_chunk_count {
        plan.video_size - 1
    } else {
        start + plan.chunk_size - 1
    };
    (start, end)
}

fn format_future_rfc3339(seconds: i64) -> String {
    let ts = Utc::now() + chrono::Duration::seconds(seconds.max(0));
    ts.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_tiktok_error(root: &Value, fallback: &str) -> Option<String> {
    if let Some(err_obj) = root.get("error").and_then(|v| v.as_object()) {
        let code = err_obj
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let msg = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !code.is_empty() && !code.eq_ignore_ascii_case("ok") {
            return Some(if msg.is_empty() {
                format!("TikTok API error: {code}")
            } else {
                format!("TikTok API error ({code}): {msg}")
            });
        }
    }
    if let Some(code) = root.get("error").and_then(|v| v.as_str()) {
        let code = code.trim();
        if !code.is_empty() && !code.eq_ignore_ascii_case("ok") {
            let desc = root
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            return Some(if desc.is_empty() {
                format!("TikTok OAuth error: {code}")
            } else {
                format!("TikTok OAuth error ({code}): {desc}")
            });
        }
    }
    let _ = fallback;
    None
}

fn parse_token_response(status: reqwest::StatusCode, raw: &str) -> Result<TikTokTokenResponse, String> {
    let root: Value = serde_json::from_str(raw)
        .map_err(|e| format!("invalid TikTok token response JSON (HTTP {status}): {e}"))?;
    if let Some(err) = parse_tiktok_error(&root, raw) {
        return Err(err);
    }
    if !status.is_success() {
        return Err(format!("TikTok token endpoint returned HTTP {status}: {raw}"));
    }
    let data = root.get("data").filter(|v| v.is_object()).unwrap_or(&root);
    let get_str = |k: &str| {
        data.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    let access_token = get_str("access_token");
    let open_id = get_str("open_id");
    if access_token.is_empty() || open_id.is_empty() {
        return Err(format!(
            "TikTok token response missing access_token or open_id: {raw}"
        ));
    }
    Ok(TikTokTokenResponse {
        open_id,
        scope: get_str("scope"),
        access_token,
        expires_in: data.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(86_400),
        refresh_token: get_str("refresh_token"),
        refresh_expires_in: data
            .get("refresh_expires_in")
            .and_then(|v| v.as_i64())
            .unwrap_or(31_536_000),
    })
}

pub async fn exchange_code_for_token(
    api_base: &str,
    client_key: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<TikTokTokenResponse, String> {
    let http = build_http_client()?;
    let url = format!("{}/v2/oauth/token/", api_base.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .form(&[
            ("client_key", client_key),
            ("client_secret", client_secret),
            ("code", code),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .map_err(|e| format!("failed to contact TikTok token endpoint: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("failed reading TikTok token response: {e}"))?;
    parse_token_response(status, &body)
}

pub async fn refresh_access_token(
    api_base: &str,
    client_key: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<TikTokTokenResponse, String> {
    let http = build_http_client()?;
    let url = format!("{}/v2/oauth/token/", api_base.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .form(&[
            ("client_key", client_key),
            ("client_secret", client_secret),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|e| format!("failed to refresh TikTok access token: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("failed reading TikTok refresh response: {e}"))?;
    parse_token_response(status, &body)
}

pub async fn fetch_user_info(
    api_base: &str,
    access_token: &str,
) -> Result<TikTokUserInfo, String> {
    let http = build_http_client()?;
    let url = format!(
        "{}/v2/user/info/?fields=open_id,display_name,avatar_url",
        api_base.trim_end_matches('/')
    );
    let resp = http
        .get(&url)
        .header(AUTHORIZATION, format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|e| format!("failed to fetch TikTok user profile: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("failed reading TikTok user profile: {e}"))?;
    let root: Value = serde_json::from_str(&body)
        .map_err(|e| format!("invalid TikTok user info JSON (HTTP {status}): {e}"))?;
    if let Some(err) = parse_tiktok_error(&root, &body) {
        return Err(err);
    }
    if !status.is_success() {
        return Err(format!("TikTok user info returned HTTP {status}: {body}"));
    }
    let user = root
        .get("data")
        .and_then(|d| d.get("user"))
        .and_then(|v| v.as_object())
        .ok_or_else(|| format!("TikTok user info missing data.user: {body}"))?;
    let s = |k: &str| {
        user.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    Ok(TikTokUserInfo {
        open_id: s("open_id"),
        display_name: s("display_name"),
        avatar_url: s("avatar_url"),
    })
}

pub fn token_expiry_timestamps(token: &TikTokTokenResponse) -> (String, String) {
    (
        format_future_rfc3339(token.expires_in),
        format_future_rfc3339(token.refresh_expires_in),
    )
}

pub async fn ensure_valid_access_token(
    state: &AppState,
    account_id: &str,
) -> Result<SocialAccountRow, String> {
    let account = state
        .repo
        .get_social_account(account_id)
        .await
        .map_err(|e| e.to_string())?;

    let needs_refresh = match DateTime::parse_from_rfc3339(&account.expires_at) {
        Ok(exp) => (exp.with_timezone(&Utc) - Utc::now()).num_seconds() <= TOKEN_REFRESH_LEAD_SEC,
        Err(_) => false,
    };
    if !needs_refresh {
        return Ok(account);
    }

    if account.refresh_token.trim().is_empty() {
        return Err(
            "Token TikTok sudah kedaluwarsa dan tidak memiliki refresh token. Silakan hubungkan ulang akun TikTok di Pengaturan."
                .to_string(),
        );
    }

    let client_key = state
        .tiktok_config
        .client_key()
        .ok_or_else(|| "Login TikTok belum diaktifkan pada sistem ini.".to_string())?;
    let client_secret = state
        .tiktok_config
        .client_secret()
        .ok_or_else(|| "Login TikTok belum diaktifkan pada sistem ini.".to_string())?;
    let api_base = resolve_tiktok_api_base(state);

    let refreshed =
        refresh_access_token(&api_base, client_key, client_secret, &account.refresh_token)
            .await?;
    let (expires_at, refresh_expires_at) = token_expiry_timestamps(&refreshed);
    let next_refresh = if refreshed.refresh_token.is_empty() {
        account.refresh_token.as_str()
    } else {
        refreshed.refresh_token.as_str()
    };
    let next_scopes = if refreshed.scope.is_empty() {
        None
    } else {
        Some(refreshed.scope.as_str())
    };

    state
        .repo
        .update_social_account_tokens(
            &account.id,
            &refreshed.access_token,
            next_refresh,
            &expires_at,
            &refresh_expires_at,
            next_scopes,
        )
        .await
        .map_err(|e| e.to_string())
}

pub async fn query_creator_info(
    state: &AppState,
    account_id: &str,
) -> Result<TikTokCreatorInfo, String> {
    let account = ensure_valid_access_token(state, account_id).await?;
    let api_base = resolve_tiktok_api_base(state);
    let http = build_http_client()?;
    let url = format!("{api_base}/v2/post/creator_info/query/");

    let resp = http
        .post(&url)
        .header(AUTHORIZATION, format!("Bearer {}", account.access_token))
        .header(CONTENT_TYPE, "application/json; charset=UTF-8")
        .body("{}")
        .send()
        .await
        .map_err(|e| format!("failed to query TikTok creator info: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("failed reading TikTok creator info: {e}"))?;
    let root: Value = serde_json::from_str(&body)
        .map_err(|e| format!("invalid TikTok creator info JSON (HTTP {status}): {e}"))?;
    if let Some(err) = parse_tiktok_error(&root, &body) {
        return Err(err);
    }
    if !status.is_success() {
        return Err(format!("TikTok creator info returned HTTP {status}: {body}"));
    }

    let data = root
        .get("data")
        .and_then(|v| v.as_object())
        .ok_or_else(|| format!("TikTok creator info missing data object: {body}"))?;
    let s = |k: &str| {
        data.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    let privacy_level_options: Vec<String> = data
        .get("privacy_level_options")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    Ok(TikTokCreatorInfo {
        creator_avatar_url: s("creator_avatar_url"),
        creator_username: s("creator_username"),
        creator_nickname: s("creator_nickname"),
        privacy_level_options,
        comment_disabled: data
            .get("comment_disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        duet_disabled: data
            .get("duet_disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        stitch_disabled: data
            .get("stitch_disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        max_video_post_duration_sec: data
            .get("max_video_post_duration_sec")
            .and_then(|v| v.as_i64())
            .unwrap_or(600),
    })
}

async fn init_video_upload(
    http: &reqwest::Client,
    api_base: &str,
    access_token: &str,
    upload: &SocialUploadRow,
    plan: TikTokChunkPlan,
) -> Result<(String, String), String> {
    let source_info = json!({
        "source": "FILE_UPLOAD",
        "video_size": plan.video_size,
        "chunk_size": plan.chunk_size,
        "total_chunk_count": plan.total_chunk_count,
    });

    // IMPORTANT: TikTok `/inbox/video/init/` rejects `post_info`; only send `source_info` for Inbox mode.
    let (endpoint, payload) = match upload.mode {
        TikTokPublishMode::Inbox => (
            format!("{api_base}/v2/post/publish/inbox/video/init/"),
            json!({ "source_info": source_info }),
        ),
        TikTokPublishMode::Direct => {
            let privacy = upload
                .privacy_level
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("SELF_ONLY");
            (
                format!("{api_base}/v2/post/publish/video/init/"),
                json!({
                    "post_info": {
                        "title": upload.caption,
                        "privacy_level": privacy,
                        "disable_comment": upload.disable_comment,
                        "disable_duet": upload.disable_duet,
                        "disable_stitch": upload.disable_stitch,
                    },
                    "source_info": source_info,
                }),
            )
        }
    };

    let resp = http
        .post(&endpoint)
        .header(AUTHORIZATION, format!("Bearer {access_token}"))
        .header(CONTENT_TYPE, "application/json; charset=UTF-8")
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("failed to initialize TikTok upload: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("failed reading TikTok init response: {e}"))?;
    let root: Value = serde_json::from_str(&body)
        .map_err(|e| format!("invalid TikTok init JSON (HTTP {status}): {e}"))?;
    if let Some(err) = parse_tiktok_error(&root, &body) {
        return Err(err);
    }
    if !status.is_success() {
        return Err(format!("TikTok init returned HTTP {status}: {body}"));
    }

    let data = root
        .get("data")
        .and_then(|v| v.as_object())
        .ok_or_else(|| format!("TikTok init missing data object: {body}"))?;
    let publish_id = data
        .get("publish_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let upload_url = data
        .get("upload_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if publish_id.is_empty() || upload_url.is_empty() {
        return Err(format!(
            "TikTok init response missing publish_id or upload_url: {body}"
        ));
    }
    Ok((publish_id, upload_url))
}

async fn upload_file_chunks(
    state: &AppState,
    http: &reqwest::Client,
    upload_id: &str,
    mp4_path: &Path,
    upload_url: &str,
    plan: TikTokChunkPlan,
) -> Result<(), String> {
    let mut file = tokio::fs::File::open(mp4_path)
        .await
        .map_err(|e| format!("failed to open MP4 for upload: {e}"))?;

    for idx in 0..plan.total_chunk_count {
        let (start, end) = chunk_byte_range(plan, idx);
        let len = (end - start + 1) as usize;
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(|e| format!("failed seeking MP4 chunk {idx}: {e}"))?;

        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf)
            .await
            .map_err(|e| format!("failed reading MP4 chunk {idx}: {e}"))?;

        let range_hdr = format!("bytes {start}-{end}/{}", plan.video_size);
        let resp = http
            .put(upload_url)
            .header(CONTENT_TYPE, "video/mp4")
            .header(CONTENT_LENGTH, len.to_string())
            .header(CONTENT_RANGE, &range_hdr)
            .body(buf)
            .send()
            .await
            .map_err(|e| format!("failed uploading chunk {}/{}: {e}", idx + 1, plan.total_chunk_count))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(format!(
                "TikTok rejected chunk {}/{} (HTTP {status}): {err_body}",
                idx + 1,
                plan.total_chunk_count
            ));
        }

        let pct = 15 + (((idx + 1) * 70) / plan.total_chunk_count) as i64;
        let _ = state
            .repo
            .update_social_upload(
                upload_id,
                SocialUploadUpdate {
                    status: Some(SocialUploadStatus::Uploading),
                    progress_pct: Some(pct.min(85)),
                    stage_msg: Some(format!(
                        "Mengunggah video ke TikTok (bagian {}/{})...",
                        idx + 1,
                        plan.total_chunk_count
                    )),
                    ..Default::default()
                },
            )
            .await;
    }

    Ok(())
}

async fn poll_publish_status(
    state: &AppState,
    http: &reqwest::Client,
    api_base: &str,
    access_token: &str,
    publish_id: &str,
) -> Result<(SocialUploadStatus, String), String> {
    let url = format!("{api_base}/v2/post/publish/status/fetch/");
    let interval = Duration::from_millis(state.tiktok_poll_interval_ms.max(10));

    for attempt in 0..MAX_STATUS_POLL_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(interval).await;
        }
        let resp = http
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {access_token}"))
            .header(CONTENT_TYPE, "application/json; charset=UTF-8")
            .json(&json!({ "publish_id": publish_id }))
            .send()
            .await
            .map_err(|e| format!("failed polling TikTok publish status: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("failed reading TikTok publish status: {e}"))?;
        let root: Value = serde_json::from_str(&body)
            .map_err(|e| format!("invalid TikTok status JSON (HTTP {status}): {e}"))?;
        if let Some(err) = parse_tiktok_error(&root, &body) {
            return Err(err);
        }
        if !status.is_success() {
            return Err(format!("TikTok status endpoint returned HTTP {status}: {body}"));
        }

        let data = root.get("data").and_then(|v| v.as_object());
        let st = data
            .and_then(|d| d.get("status"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();

        match st {
            "SEND_TO_USER_INBOX" => {
                return Ok((
                    SocialUploadStatus::InboxReady,
                    "Terkirim ke Inbox TikTok! Buka aplikasi TikTok di HP untuk menempel caption & posting."
                        .to_string(),
                ));
            }
            "PUBLISH_COMPLETE" => {
                return Ok((
                    SocialUploadStatus::Published,
                    "Video berhasil tayang di akun TikTok kamu!".to_string(),
                ));
            }
            "FAILED" => {
                let reason = data
                    .and_then(|d| d.get("fail_reason"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown_reason")
                    .trim();
                return Err(format!("TikTok gagal memproses video: {reason}"));
            }
            _ => continue,
        }
    }

    Err(format!(
        "Upload selesai, tetapi TikTok masih memproses video (publish_id: {publish_id}). Cek aplikasi TikTok beberapa saat lagi."
    ))
}

async fn fail_upload(state: &AppState, upload_id: &str, msg: &str) {
    let _ = state
        .repo
        .update_social_upload(
            upload_id,
            SocialUploadUpdate {
                status: Some(SocialUploadStatus::Failed),
                stage_msg: Some("Upload TikTok gagal".to_string()),
                error_msg: Some(msg.to_string()),
                ..Default::default()
            },
        )
        .await;
}

/// Runs the full TikTok upload pipeline (`init` -> chunked `PUT` -> status polling) for an existing
/// `social_uploads` row whose `clip_id` points to a rendered MP4 on disk.
pub async fn execute_tiktok_upload(state: AppState, upload_id: String) {
    let result = execute_tiktok_upload_inner(&state, &upload_id).await;
    if let Err(err) = result {
        tracing::error!(upload_id = %upload_id, error = %err, "TikTok upload failed");
        fail_upload(&state, &upload_id, &err).await;
    }
}

async fn execute_tiktok_upload_inner(state: &AppState, upload_id: &str) -> Result<(), String> {
    let upload = state
        .repo
        .get_social_upload(upload_id)
        .await
        .map_err(|e| e.to_string())?;
    let clip_id = upload
        .clip_id
        .as_deref()
        .ok_or_else(|| "File MP4 belum tersedia untuk diunggah ke TikTok.".to_string())?;
    let clip = state
        .repo
        .get_clip(clip_id)
        .await
        .map_err(|e| e.to_string())?;
    let mp4_path = Path::new(&clip.output_mp4_path);
    let meta = tokio::fs::metadata(mp4_path)
        .await
        .map_err(|_| format!("File MP4 tidak ditemukan di disk: {}", clip.output_mp4_path))?;
    let plan = compute_tiktok_chunks(meta.len())?;

    state
        .repo
        .update_social_upload(
            upload_id,
            SocialUploadUpdate {
                status: Some(SocialUploadStatus::Initializing),
                progress_pct: Some(5),
                stage_msg: Some("Mempersiapkan sesi upload TikTok...".to_string()),
                clear_error: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    let account = ensure_valid_access_token(state, &upload.account_id).await?;
    let api_base = resolve_tiktok_api_base(state);
    let http = build_http_client()?;

    let (publish_id, upload_url) =
        init_video_upload(&http, &api_base, &account.access_token, &upload, plan).await?;

    state
        .repo
        .update_social_upload(
            upload_id,
            SocialUploadUpdate {
                status: Some(SocialUploadStatus::Uploading),
                publish_id: Some(publish_id.clone()),
                progress_pct: Some(15),
                stage_msg: Some("Mengunggah file MP4 ke server TikTok...".to_string()),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    upload_file_chunks(state, &http, upload_id, mp4_path, &upload_url, plan).await?;

    state
        .repo
        .update_social_upload(
            upload_id,
            SocialUploadUpdate {
                status: Some(SocialUploadStatus::Processing),
                progress_pct: Some(90),
                stage_msg: Some("Menunggu konfirmasi pemrosesan dari TikTok...".to_string()),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    let (final_status, final_msg) =
        poll_publish_status(state, &http, &api_base, &account.access_token, &publish_id).await?;

    state
        .repo
        .update_social_upload(
            upload_id,
            SocialUploadUpdate {
                status: Some(final_status),
                progress_pct: Some(100),
                stage_msg: Some(final_msg),
                clear_error: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    Ok(())
}

pub fn spawn_tiktok_upload_task(state: AppState, upload_id: String) {
    tokio::spawn(async move {
        execute_tiktok_upload(state, upload_id).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_uses_tiktok_desktop_hex_sha256() {
        assert_eq!(
            compute_pkce_challenge("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let (v, c) = generate_pkce_pair();
        assert_eq!(v.len(), 64);
        assert_eq!(c.len(), 64);
        assert_eq!(c, compute_pkce_challenge(&v));
        assert!(c.chars().all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));
    }

    #[test]
    fn compute_tiktok_chunks_follows_official_floor_division_rules() {
        assert!(compute_tiktok_chunks(0).is_err());

        // Under 5 MiB -> single chunk
        let small = compute_tiktok_chunks(2 * 1024 * 1024).unwrap();
        assert_eq!(small.chunk_size, 2 * 1024 * 1024);
        assert_eq!(small.total_chunk_count, 1);
        assert_eq!(chunk_byte_range(small, 0), (0, 2 * 1024 * 1024 - 1));

        // 25 MiB -> single chunk (<= 64 MiB)
        let med = compute_tiktok_chunks(25 * 1024 * 1024).unwrap();
        assert_eq!(med.chunk_size, 25 * 1024 * 1024);
        assert_eq!(med.total_chunk_count, 1);

        // Exact 64 MiB boundary -> single chunk
        let boundary = compute_tiktok_chunks(64 * 1024 * 1024).unwrap();
        assert_eq!(boundary.total_chunk_count, 1);
        assert_eq!(boundary.chunk_size, 64 * 1024 * 1024);

        // 125 MiB -> 10 MiB chunks with floor division (12 chunks; last absorbs 15 MiB)
        let large_size = 125 * 1024 * 1024;
        let large = compute_tiktok_chunks(large_size).unwrap();
        assert_eq!(large.chunk_size, 10 * 1024 * 1024);
        assert_eq!(large.total_chunk_count, 12);
        assert_eq!(chunk_byte_range(large, 0), (0, 10 * 1024 * 1024 - 1));
        assert_eq!(
            chunk_byte_range(large, 11),
            (110 * 1024 * 1024, large_size - 1)
        );
    }

    #[test]
    fn build_authorize_url_contains_pkce_scopes_and_encoded_redirect() {
        let url = build_authorize_url(
            "aw123456",
            "http://127.0.0.1:3000/api/tiktok/callback",
            "state_xyz",
            "challenge_abc",
        )
        .unwrap();
        assert!(url.starts_with("https://www.tiktok.com/v2/auth/authorize/?"));
        assert!(url.contains("client_key=aw123456"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("code_challenge=challenge_abc"));
        assert!(url.contains("state=state_xyz"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A3000%2Fapi%2Ftiktok%2Fcallback"));
    }

    #[test]
    fn tiktok_app_config_validates_and_defaults_redirect_uri() {
        let empty = TikTokAppConfig::default();
        assert!(!empty.is_configured());
        assert_eq!(empty.redirect_uri(), DEFAULT_TIKTOK_REDIRECT_URI);

        let partial = TikTokAppConfig {
            client_key: Some("k".into()),
            client_secret: Some("   ".into()),
            redirect_uri: Some("  ".into()),
        };
        assert!(!partial.is_configured());
        assert_eq!(partial.redirect_uri(), DEFAULT_TIKTOK_REDIRECT_URI);

        let full = TikTokAppConfig {
            client_key: Some("aw_key".into()),
            client_secret: Some("aw_secret".into()),
            redirect_uri: Some("http://localhost:3000/api/tiktok/callback".into()),
        };
        assert!(full.is_configured());
        assert_eq!(full.client_key(), Some("aw_key"));
        assert_eq!(full.client_secret(), Some("aw_secret"));
        assert_eq!(
            full.redirect_uri(),
            "http://localhost:3000/api/tiktok/callback"
        );
    }
}
