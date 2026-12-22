pub mod routes;
pub mod sse;
pub mod tiktok;
pub mod worker;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::http::header::{
    ACCEPT, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE,
};
use axum::http::{HeaderValue, Method};
use axum::routing::{get, post};
use axum::Router;
use clipper_db::ClipperRepo;
use clipper_media::DoctorReport;
use tokio::sync::{broadcast, Notify, RwLock};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

pub use sse::{ProgressEvent, TikTokOAuthEvent};
pub use tiktok::TikTokAppConfig;
pub use worker::spawn_worker;

/// Shared application state for HTTP handlers and background media workers.
#[derive(Clone)]
pub struct AppState {
    pub repo: ClipperRepo,
    pub events_tx: broadcast::Sender<ProgressEvent>,
    pub tiktok_oauth_tx: broadcast::Sender<TikTokOAuthEvent>,
    pub worker_notify: Arc<Notify>,
    pub data_dir: PathBuf,
    pub models_dir: PathBuf,
    pub fonts_dir: PathBuf,
    pub web_dist_dir: PathBuf,
    pub doctor_cache: Arc<RwLock<Option<DoctorReport>>>,
    pub pending_tiktok_oauth: Arc<RwLock<HashMap<String, tiktok::PendingTikTokOAuth>>>,
    pub tiktok_config: tiktok::TikTokAppConfig,
    pub tiktok_api_base_override: Option<String>,
    pub tiktok_poll_interval_ms: u64,
}

impl AppState {
    pub fn new(
        repo: ClipperRepo,
        data_dir: PathBuf,
        models_dir: PathBuf,
        fonts_dir: PathBuf,
        web_dist_dir: PathBuf,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        let (tiktok_oauth_tx, _) = broadcast::channel(64);
        Self {
            repo,
            events_tx,
            tiktok_oauth_tx,
            worker_notify: Arc::new(Notify::new()),
            data_dir,
            models_dir,
            fonts_dir,
            web_dist_dir,
            doctor_cache: Arc::new(RwLock::new(None)),
            pending_tiktok_oauth: Arc::new(RwLock::new(HashMap::new())),
            tiktok_config: tiktok::TikTokAppConfig::from_env(),
            tiktok_api_base_override: None,
            tiktok_poll_interval_ms: 2_000,
        }
    }

    pub fn notify_worker(&self) {
        self.worker_notify.notify_one();
    }

    pub fn emit_progress(&self, event: ProgressEvent) {
        let _ = self.events_tx.send(event);
    }

    pub fn emit_tiktok_oauth(&self, event: TikTokOAuthEvent) {
        let _ = self.tiktok_oauth_tx.send(event);
    }
}

/// Returns `true` only for local loopback HTTP origins (`localhost`, `127.0.0.1`, `[::1]`, with optional port).
pub fn is_allowed_loopback_origin(origin: &HeaderValue) -> bool {
    let Ok(raw) = origin.to_str() else {
        return false;
    };
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])
    else {
        return false;
    };
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) || rest.chars().any(char::is_whitespace) {
        return false;
    }

    let is_valid_port = |port: &str| -> bool {
        !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|p| p > 0)
    };

    if let Some(after_v6) = rest.strip_prefix('[') {
        let Some((host, tail)) = after_v6.split_once(']') else {
            return false;
        };
        if host != "::1" {
            return false;
        }
        return tail.is_empty() || tail.strip_prefix(':').is_some_and(is_valid_port);
    }

    match rest.split_once(':') {
        Some((host, port)) => {
            (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1") && is_valid_port(port)
        }
        None => rest.eq_ignore_ascii_case("localhost") || rest == "127.0.0.1",
    }
}

/// Builds the Axum router with all `/api/*` endpoints, loopback-locked CORS, SSE, and static SPA fallback.
pub fn build_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| {
            is_allowed_loopback_origin(origin)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([CONTENT_TYPE, RANGE, ACCEPT])
        .expose_headers([
            CONTENT_RANGE,
            ACCEPT_RANGES,
            CONTENT_LENGTH,
            CONTENT_DISPOSITION,
        ]);

    Router::new()
        .route("/api/system/doctor", get(routes::get_doctor))
        .route(
            "/api/settings",
            get(routes::get_settings).put(routes::put_settings),
        )
        .route("/api/settings/cookies", post(routes::upload_cookies))
        .route(
            "/api/projects",
            post(routes::create_project).get(routes::list_projects),
        )
        .route(
            "/api/projects/{id}",
            get(routes::get_project_detail).delete(routes::delete_project),
        )
        .route(
            "/api/candidates/{id}/prepare",
            post(routes::prepare_candidate),
        )
        .route("/api/candidates/{id}", axum::routing::put(routes::update_candidate))
        .route(
            "/api/candidates/{id}/feedback",
            post(routes::feedback_candidate),
        )
        .route(
            "/api/candidates/{id}/render",
            post(routes::render_candidate),
        )
        .route(
            "/api/candidates/{id}/stream",
            get(routes::stream_candidate),
        )
        .route("/api/clips/{id}/info", get(routes::get_clip_info))
        .route("/api/clips/{id}/download", get(routes::download_clip))
        .route("/api/tiktok/accounts", get(routes::list_tiktok_accounts))
        .route("/api/tiktok/auth/start", post(routes::start_tiktok_oauth))
        .route("/api/tiktok/callback", get(routes::tiktok_oauth_callback))
        .route(
            "/api/tiktok/accounts/{id}",
            axum::routing::delete(routes::delete_tiktok_account),
        )
        .route(
            "/api/tiktok/accounts/{id}/creator-info",
            get(routes::get_tiktok_creator_info),
        )
        .route(
            "/api/candidates/{id}/tiktok/publish",
            post(routes::publish_candidate_to_tiktok),
        )
        .route("/api/tiktok/uploads/{id}", get(routes::get_tiktok_upload))
        .route("/api/events", get(sse::sse_events))
        .fallback(routes::spa_fallback)
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
