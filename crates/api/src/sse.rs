use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use clipper_db::{JobStatus, JobType, SocialAccountPublic};
use serde::{Deserialize, Serialize};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::{Stream, StreamExt};

use crate::AppState;

/// Real-time job progress event emitted over `GET /api/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub job_id: String,
    pub project_id: String,
    pub candidate_id: Option<String>,
    pub job_type: JobType,
    pub status: JobStatus,
    pub progress_pct: u8,
    pub stage_msg: String,
    pub error_msg: Option<String>,
}

/// Real-time TikTok OAuth completion event emitted as named SSE `event: tiktok_oauth`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TikTokOAuthEvent {
    pub ok: bool,
    pub account: Option<SocialAccountPublic>,
    pub error: Option<String>,
}

/// Streams real-time `ProgressEvent` (default) and `TikTokOAuthEvent` (`tiktok_oauth`) frames over SSE.
pub async fn sse_events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let progress_rx = state.events_tx.subscribe();
    let progress_stream = BroadcastStream::new(progress_rx).filter_map(|msg| match msg {
        Ok(ev) => Event::default().json_data(ev).ok().map(Ok),
        Err(_) => None,
    });

    let oauth_rx = state.tiktok_oauth_tx.subscribe();
    let oauth_stream = BroadcastStream::new(oauth_rx).filter_map(|msg| match msg {
        Ok(ev) => Event::default()
            .event("tiktok_oauth")
            .json_data(ev)
            .ok()
            .map(Ok),
        Err(_) => None,
    });

    Sse::new(progress_stream.merge(oauth_stream)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}
