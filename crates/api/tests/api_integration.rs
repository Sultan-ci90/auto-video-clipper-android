use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use clipper_api::worker::shift_cues_to_clip_timeline;
use clipper_api::{build_router, spawn_worker, AppState, ProgressEvent};
use clipper_core::types::{
    CandidateDraft, LayoutMode, NormalizedRect, SignalScores, SubtitleCue, WordTiming,
};
use clipper_db::{
    CandidateStatus, ClipperRepo, CreateClip, CreateProject, DbPool, JobStatus, JobType,
    ProjectDiscoveryUpdate, ProjectStatus,
};
use clipper_media::probe_video_stream_info;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tower::ServiceExt;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "clipper_api_test_{name}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp test dir");
        Self { root }
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    fn models_dir(&self) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models")
    }

    fn fonts_dir(&self) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts")
    }

    fn web_dist_dir(&self) -> PathBuf {
        self.root.join("web_dist")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn setup_test_app(name: &str) -> (TempWorkspace, ClipperRepo, AppState) {
    let ws = TempWorkspace::new(name);
    let data_dir = ws.data_dir();
    std::fs::create_dir_all(&data_dir).expect("create data_dir");

    let pool = DbPool::connect_in_memory().await.expect("in-memory db");
    let repo = pool.repo();
    let state = AppState::new(
        repo.clone(),
        data_dir,
        ws.models_dir(),
        ws.fonts_dir(),
        ws.web_dist_dir(),
    );
    (ws, repo, state)
}

fn sample_draft(start: f64, end: f64, llm: f64, audio: f64, chat: Option<f64>) -> CandidateDraft {
    CandidateDraft {
        start_sec: start,
        end_sec: end,
        scores: SignalScores { llm, audio, chat },
        final_score: 0.85,
        reason: "High energy 1v4 clutch".to_string(),
        hook_banner: "CLUTCH GILA".to_string(),
        social_title: "Insane 1v4".to_string(),
        social_caption: "Watch till the end!".to_string(),
        hashtags: vec!["#gaming".to_string(), "#shorts".to_string()],
        suggested_layout: LayoutMode::Split,
    }
}

fn sample_cue(start: f64, end: f64, text: &str) -> SubtitleCue {
    SubtitleCue {
        start_sec: start,
        end_sec: end,
        text: text.to_string(),
        words: vec![WordTiming {
            word: text.to_string(),
            start_sec: start,
            end_sec: end,
        }],
    }
}

#[tokio::test]
async fn create_get_list_and_delete_project_lifecycle() {
    let (_ws, _repo, state) = setup_test_app("projects_lifecycle").await;
    let router = build_router(state);

    let create_req = Request::builder()
        .method(Method::POST)
        .uri("/api/projects")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "auto_render_top_n": 2,
                "translate_lang": "id",
                "default_layout": "split",
                "category": "gaming"
            })
            .to_string(),
        ))
        .unwrap();

    let create_resp = router.clone().oneshot(create_req).await.unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let create_bytes = to_bytes(create_resp.into_body(), usize::MAX).await.unwrap();
    let created: Value = serde_json::from_slice(&create_bytes).unwrap();

    let project_id = created["project"]["id"].as_str().expect("project id");
    assert_eq!(created["project"]["status"], "queued");
    assert_eq!(created["project"]["auto_render_top_n"], 2);
    assert_eq!(created["project"]["translate_lang"], "id");
    assert_eq!(created["project"]["default_layout"], "split");
    assert_eq!(created["job"]["job_type"], "discover");
    assert_eq!(created["job"]["status"], "queued");

    let list_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/projects")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value =
        serde_json::from_slice(&to_bytes(list_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(list_json["projects"].as_array().unwrap().len(), 1);

    let get_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/projects/{project_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_json: Value =
        serde_json::from_slice(&to_bytes(get_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(get_json["project"]["id"], project_id);
    assert!(get_json["candidates"].is_array());
    assert!(get_json["clips"].is_array());
    assert!(get_json["channel_weights"].is_object());
    assert_eq!(get_json["jobs"].as_array().unwrap().len(), 1);

    let del_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/projects/{project_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        del_resp.status() == StatusCode::NO_CONTENT || del_resp.status() == StatusCode::OK,
        "unexpected delete status: {}",
        del_resp.status()
    );

    let missing_resp = router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/projects/{project_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sse_events_delivers_broadcast_progress_event_json() {
    let (_ws, _repo, state) = setup_test_app("sse_events").await;
    let router = build_router(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let client = reqwest::Client::new();
    let mut resp = client
        .get(format!("http://{addr}/api/events"))
        .send()
        .await
        .expect("connect SSE");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let expected = ProgressEvent {
        job_id: "job-123".to_string(),
        project_id: "proj-456".to_string(),
        candidate_id: Some("cand-789".to_string()),
        job_type: JobType::Prepare,
        status: JobStatus::Running,
        progress_pct: 55,
        stage_msg: "Extracting clip audio".to_string(),
        error_msg: None,
    };
    state.emit_progress(expected.clone());

    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut parsed_event: Option<ProgressEvent> = None;

    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                collected.push_str(&String::from_utf8_lossy(&chunk));
                for line in collected.lines() {
                    if let Some(data) = line.strip_prefix("data:") {
                        let trimmed = data.trim();
                        if let Ok(ev) = serde_json::from_str::<ProgressEvent>(trimmed) {
                            parsed_event = Some(ev);
                            break;
                        }
                    }
                }
                if parsed_event.is_some() {
                    break;
                }
            }
            _ => continue,
        }
    }

    srv.abort();
    assert_eq!(parsed_event, Some(expected));
}

#[tokio::test]
async fn stream_and_download_support_http_206_byte_ranges() {
    let (ws, repo, state) = setup_test_app("range_stream").await;
    let project = repo
        .create_project(CreateProject::new("https://youtube.com/watch?v=stream"))
        .await
        .unwrap();
    let cands = repo
        .insert_candidates(
            &project.id,
            &[sample_draft(10.0, 40.0, 0.9, 0.8, None)],
        )
        .await
        .unwrap();
    let cand = &cands[0];

    let payload: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
    let slice_path = ws.data_dir().join("slice.mp4");
    tokio::fs::write(&slice_path, &payload).await.unwrap();

    repo.populate_prepared_cues(
        &cand.id,
        &[sample_cue(0.0, 2.0, "hello")],
        Some(&slice_path.to_string_lossy()),
        Some(5.0),
        false,
    )
    .await
    .unwrap();

    let clip_path = ws.data_dir().join("final_clip.mp4");
    tokio::fs::write(&clip_path, &payload).await.unwrap();
    let clip = repo
        .insert_clip(CreateClip {
            candidate_id: cand.id.clone(),
            project_id: project.id.clone(),
            output_mp4_path: clip_path.to_string_lossy().into_owned(),
            duration_sec: 30.0,
            layout_used: LayoutMode::Split,
            file_size_bytes: payload.len() as i64,
            render_ms: 1200,
        })
        .await
        .unwrap();

    let router = build_router(state);

    let stream_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/candidates/{}/stream", cand.id))
                .header(header::RANGE, "bytes=0-1023")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(stream_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        stream_resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 0-1023/4096")
    );
    let body_bytes = to_bytes(stream_resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body_bytes.as_ref(), &payload[..1024]);

    let dl_resp = router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/clips/{}/download?download=1", clip.id))
                .header(header::RANGE, "bytes=512-1535")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::PARTIAL_CONTENT);
    let disp = dl_resp
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        disp.contains("attachment"),
        "expected attachment Content-Disposition, got `{disp}`"
    );
    let dl_bytes = to_bytes(dl_resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(dl_bytes.as_ref(), &payload[512..1536]);
}

#[tokio::test]
async fn feedback_endpoint_updates_channel_weights_and_optionally_enqueues_render() {
    let (_ws, repo, state) = setup_test_app("feedback_weights").await;
    let project = repo
        .create_project(CreateProject {
            source_url: "https://youtube.com/watch?v=fb".into(),
            platform: "youtube".into(),
            channel_id: Some("UC_FEEDBACK".into()),
            channel_name: Some("Streamer".into()),
            title: Some("Stream".into()),
            duration_sec: Some(600.0),
            category: Some("gaming".into()),
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Auto,
        })
        .await
        .unwrap();
    repo.update_project_status(&project.id, ProjectStatus::AwaitingReview, None)
        .await
        .unwrap();

    let cands = repo
        .insert_candidates(
            &project.id,
            &[
                sample_draft(20.0, 50.0, 0.40, 0.95, Some(0.90)),
                sample_draft(100.0, 130.0, 0.95, 0.20, Some(0.25)),
            ],
        )
        .await
        .unwrap();

    let router = build_router(state);

    let approve_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{}/feedback", cands[0].id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "action": "approve", "render_now": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);
    let approve_json: Value = serde_json::from_slice(
        &to_bytes(approve_resp.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();
    assert_eq!(approve_json["candidate"]["status"], "approved");
    assert_eq!(approve_json["channel_weights"]["sample_count"], 1);
    assert!(
        approve_json["channel_weights"]["w_audio"].as_f64().unwrap() > 0.25,
        "expected w_audio to increase after approving high-audio candidate"
    );
    assert_eq!(approve_json["job"]["job_type"], "render");
    assert_eq!(approve_json["job"]["candidate_id"], cands[0].id);

    let reject_resp = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{}/feedback", cands[1].id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "action": "reject" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reject_resp.status(), StatusCode::OK);
    let reject_json: Value = serde_json::from_slice(
        &to_bytes(reject_resp.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();
    assert_eq!(reject_json["candidate"]["status"], "rejected");
    assert_eq!(reject_json["channel_weights"]["sample_count"], 2);
    assert!(reject_json["job"].is_null());
}

#[tokio::test]
async fn put_candidate_studio_locks_cues_against_prepare_overwrite_and_records_trim() {
    let (_ws, repo, state) = setup_test_app("studio_lock_trim").await;
    let project = repo
        .create_project(CreateProject {
            source_url: "https://youtube.com/watch?v=lock".into(),
            platform: "youtube".into(),
            channel_id: Some("UC_TRIM".into()),
            channel_name: Some("Creator".into()),
            title: Some("Podcast".into()),
            duration_sec: Some(300.0),
            category: Some("podcast".into()),
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Auto,
        })
        .await
        .unwrap();
    repo.update_project_discovery(
        &project.id,
        ProjectDiscoveryUpdate {
            status: Some(ProjectStatus::AwaitingReview),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let cands = repo
        .insert_candidates(
            &project.id,
            &[sample_draft(30.0, 60.0, 0.8, 0.7, None)],
        )
        .await
        .unwrap();
    let cand_id = &cands[0].id;

    let user_cues = vec![sample_cue(1.0, 3.2, "Custom edited subtitle")];
    let rect = NormalizedRect {
        x: 0.65,
        y: 0.08,
        w: 0.30,
        h: 0.35,
    };

    let router = build_router(state);
    let put_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/candidates/{cand_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "start_sec": 28.0,
                        "end_sec": 62.0,
                        "hook_banner": "NEW STUDIO HOOK",
                        "social_title": "Edited Social Title",
                        "social_caption": "Edited Social Caption",
                        "hashtags": ["#edited", "#clipper"],
                        "suggested_layout": "split",
                        "facecam_rect": rect,
                        "subtitle_cues": user_cues
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(put_resp.status(), StatusCode::OK);
    let put_json: Value =
        serde_json::from_slice(&to_bytes(put_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let updated = &put_json["candidate"];
    assert_eq!(updated["cues_locked"], true);
    assert_eq!(updated["hook_banner"], "NEW STUDIO HOOK");
    assert_eq!(updated["social_title"], "Edited Social Title");
    assert_eq!(updated["social_caption"], "Edited Social Caption");
    assert_eq!(updated["hashtags"], json!(["#edited", "#clipper"]));
    assert_eq!(updated["subtitle_cues"][0]["text"], "Custom edited subtitle");

    // Trim shifted by -2.0s / +2.0s (>= 0.25s) -> channel weights must record trim sample
    let weights = repo
        .get_channel_weights(Some("UC_TRIM"), "podcast", false)
        .await
        .unwrap();
    assert_eq!(weights.sample_count, 1);
    assert!(weights.mean_start_delta < 0.0);
    assert!(weights.mean_end_delta > 0.0);

    // Non-forced prepare overwrite MUST preserve user-edited cues (Review Focus #3)
    let auto_cues = vec![sample_cue(0.0, 2.0, "Whisper overwrite attempt")];
    let after_auto = repo
        .populate_prepared_cues(cand_id, &auto_cues, Some("slice.mp4"), Some(13.0), false)
        .await
        .unwrap();
    assert!(after_auto.cues_locked);
    assert_eq!(after_auto.subtitle_cues.as_ref(), Some(&user_cues));

    // Also verify prepare + render enqueue endpoints
    let prep_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{cand_id}/prepare"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prep_resp.status(), StatusCode::OK);
    let prep_json: Value =
        serde_json::from_slice(&to_bytes(prep_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(prep_json["job"]["job_type"], "prepare");

    let render_resp = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{cand_id}/render"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(render_resp.status(), StatusCode::OK);
    let render_json: Value =
        serde_json::from_slice(&to_bytes(render_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(render_json["job"]["job_type"], "render");
    assert_eq!(CandidateStatus::Pending, cands[0].status);
}

#[tokio::test]
async fn cookies_upload_and_settings_endpoints_persist_state() {
    let (ws, _repo, state) = setup_test_app("cookies_settings").await;
    let router = build_router(state);

    let netscape = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t2147483647\tSID\tabc123\n";
    let upload_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/settings/cookies")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "content": netscape }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload_resp.status(), StatusCode::OK);

    let cookies_path = ws.data_dir().join("cookies.txt");
    assert!(cookies_path.is_file(), "cookies.txt should be written");
    assert_eq!(
        tokio::fs::read_to_string(&cookies_path).await.unwrap(),
        netscape
    );

    let put_settings = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "watermark_text": "@mychannel",
                        "show_source_credit": false,
                        "default_translate_lang": "id"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_settings.status(), StatusCode::OK);

    let get_settings = router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_settings.status(), StatusCode::OK);
    let settings_json: Value = serde_json::from_slice(
        &to_bytes(get_settings.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();
    assert_eq!(settings_json["cookie_mode"], "cookies_file");
    assert_eq!(
        settings_json["cookies_file_path"],
        cookies_path.to_string_lossy().as_ref()
    );
    assert_eq!(settings_json["watermark_text"], "@mychannel");
    assert_eq!(settings_json["show_source_credit"], "false");
    assert_eq!(settings_json["default_translate_lang"], "id");
}

#[tokio::test]
async fn doctor_and_spa_fallback_routes_work_with_and_without_dist() {
    let (ws, _repo, state) = setup_test_app("doctor_and_spa").await;
    let router = build_router(state.clone());

    let doc_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/system/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(doc_resp.status(), StatusCode::OK);
    let doc_json: Value =
        serde_json::from_slice(&to_bytes(doc_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(doc_json["ffmpeg_ok"], true);
    assert_eq!(doc_json["is_windows"], cfg!(windows));
    assert_eq!(
        doc_json["data_dir"],
        ws.data_dir().to_string_lossy().as_ref()
    );

    let doc_refresh_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/system/doctor?refresh=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(doc_refresh_resp.status(), StatusCode::OK);
    let doc_refresh_json: Value = serde_json::from_slice(
        &to_bytes(doc_refresh_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(doc_refresh_json["ffmpeg_ok"], true);

    // Unknown API path must return JSON 404, never HTML SPA fallback
    let api_404 = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/does-not-exist")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api_404.status(), StatusCode::NOT_FOUND);

    // Without web/dist/index.html, `/` returns graceful placeholder HTML
    let placeholder = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(placeholder.status(), StatusCode::OK);
    let placeholder_html =
        String::from_utf8(to_bytes(placeholder.into_body(), usize::MAX).await.unwrap().to_vec())
            .unwrap();
    assert!(placeholder_html.contains("Auto Video Clipper Studio"));

    // With web/dist/index.html built, both `/` and client routes serve the SPA
    tokio::fs::create_dir_all(ws.web_dist_dir()).await.unwrap();
    tokio::fs::write(
        ws.web_dist_dir().join("index.html"),
        "<!doctype html><html><body><div id=\"root\">SPA OK</div></body></html>",
    )
    .await
    .unwrap();

    let spa_resp = router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/projects/abc-123")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(spa_resp.status(), StatusCode::OK);
    let spa_html =
        String::from_utf8(to_bytes(spa_resp.into_body(), usize::MAX).await.unwrap().to_vec())
            .unwrap();
    assert!(spa_html.contains("SPA OK"));
}

#[tokio::test]
async fn plain_text_cookies_and_force_prepare_stage_work() {
    let (ws, repo, state) = setup_test_app("plain_cookies_force").await;
    let project = repo
        .create_project(CreateProject::new("https://youtube.com/watch?v=plain"))
        .await
        .unwrap();
    let cands = repo
        .insert_candidates(&project.id, &[sample_draft(5.0, 25.0, 0.7, 0.7, None)])
        .await
        .unwrap();

    let router = build_router(state);

    let plain_cookies = "# Netscape HTTP Cookie File\n.twitch.tv\tTRUE\t/\tFALSE\t2147483647\tid\txyz\n";
    let cookie_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/settings/cookies")
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from(plain_cookies))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_resp.status(), StatusCode::OK);
    assert_eq!(
        tokio::fs::read_to_string(ws.data_dir().join("cookies.txt"))
            .await
            .unwrap(),
        plain_cookies
    );

    let prep_force = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{}/prepare", cands[0].id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "force_regenerate_cues": true }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prep_force.status(), StatusCode::OK);
    let prep_json: Value = serde_json::from_slice(
        &to_bytes(prep_force.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();
    assert_eq!(prep_json["job"]["job_type"], "prepare");
    assert_eq!(prep_json["job"]["stage_msg"], "force");
}

#[tokio::test]
async fn worker_executes_render_job_preserving_locked_cues_and_streams_vertical_mp4() {
    let (ws, repo, state) = setup_test_app("worker_render_e2e").await;

    let slice_dir = ws.data_dir().join("slices");
    tokio::fs::create_dir_all(&slice_dir).await.unwrap();
    let slice_mp4 = slice_dir.join("synthetic_slice.mp4");

    let mk_status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=30:duration=2.5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2.5",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&slice_mp4)
        .status()
        .expect("spawn ffmpeg for synthetic slice");
    assert!(mk_status.success(), "ffmpeg failed to synthesize slice");

    let project = repo
        .create_project(CreateProject {
            source_url: "https://youtube.com/watch?v=render_e2e".into(),
            platform: "youtube".into(),
            channel_id: Some("UC_E2E".into()),
            channel_name: Some("IndoCreator".into()),
            title: Some("Synthetic Test".into()),
            duration_sec: Some(2.5),
            category: Some("gaming".into()),
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Blur,
        })
        .await
        .unwrap();

    let cands = repo
        .insert_candidates(
            &project.id,
            &[CandidateDraft {
                start_sec: 0.2,
                end_sec: 2.2,
                scores: SignalScores {
                    llm: 0.9,
                    audio: 0.8,
                    chat: None,
                },
                final_score: 0.86,
                reason: "E2E test moment".into(),
                hook_banner: "MANTAP JIWA".into(),
                social_title: "Synthetic Render".into(),
                social_caption: "Caption".into(),
                hashtags: vec!["#shorts".into()],
                suggested_layout: LayoutMode::Blur,
            }],
        )
        .await
        .unwrap();
    let cand_id = &cands[0].id;

    let locked_cues = vec![SubtitleCue {
        start_sec: 0.3,
        end_sec: 1.9,
        text: "Locked karaoke words".into(),
        words: vec![
            WordTiming {
                word: "Locked".into(),
                start_sec: 0.3,
                end_sec: 0.8,
            },
            WordTiming {
                word: "karaoke".into(),
                start_sec: 0.8,
                end_sec: 1.4,
            },
            WordTiming {
                word: "words".into(),
                start_sec: 1.4,
                end_sec: 1.9,
            },
        ],
    }];

    repo.populate_prepared_cues(
        cand_id,
        &[],
        Some(&slice_mp4.to_string_lossy()),
        Some(0.0),
        false,
    )
    .await
    .unwrap();

    let router = build_router(state.clone());
    let put_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/candidates/{cand_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "subtitle_cues": locked_cues,
                        "suggested_layout": "blur"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);

    let mut rx = state.events_tx.subscribe();
    let worker_handle = spawn_worker(state.clone());

    let render_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{cand_id}/render"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(render_resp.status(), StatusCode::OK);
    let render_json: Value = serde_json::from_slice(
        &to_bytes(render_resp.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();
    let render_job_id = render_json["job"]["id"].as_str().unwrap().to_string();

    let mut finished_status: Option<JobStatus> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            if ev.job_id == render_job_id
                && matches!(ev.status, JobStatus::Done | JobStatus::Failed)
            {
                finished_status = Some(ev.status);
                break;
            }
        }
    }
    worker_handle.abort();

    assert_eq!(finished_status, Some(JobStatus::Done));

    let detail_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/projects/{}", project.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail_json: Value = serde_json::from_slice(
        &to_bytes(detail_resp.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();

    assert_eq!(detail_json["project"]["status"], "done");
    assert_eq!(detail_json["candidates"][0]["status"], "rendered");
    assert_eq!(detail_json["candidates"][0]["cues_locked"], true);
    assert_eq!(
        detail_json["candidates"][0]["subtitle_cues"][0]["text"],
        "Locked karaoke words"
    );

    let clips = detail_json["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 1);
    let clip_id = clips[0]["id"].as_str().unwrap();
    let out_path = PathBuf::from(clips[0]["output_mp4_path"].as_str().unwrap());
    assert!(out_path.is_file());

    let out_info = probe_video_stream_info(&out_path).unwrap();
    assert_eq!(out_info.width, 1080);
    assert_eq!(out_info.height, 1920);

    let dl_resp = router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/clips/{clip_id}/download?download=1"))
                .header(header::RANGE, "bytes=0-255")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::PARTIAL_CONTENT);
}

#[tokio::test]
async fn put_candidate_layout_alias_and_edited_cue_text_remaps_words() {
    let (_ws, repo, state) = setup_test_app("layout_alias_cue_remap").await;
    let project = repo
        .create_project(CreateProject::new("https://youtube.com/watch?v=remap"))
        .await
        .unwrap();
    let cands = repo
        .insert_candidates(
            &project.id,
            &[CandidateDraft {
                start_sec: 10.0,
                end_sec: 40.0,
                scores: SignalScores {
                    llm: 0.8,
                    audio: 0.7,
                    chat: None,
                },
                final_score: 0.76,
                reason: "test".into(),
                hook_banner: "HOOK".into(),
                social_title: "Title".into(),
                social_caption: "Cap".into(),
                hashtags: vec![],
                suggested_layout: LayoutMode::Auto,
            }],
        )
        .await
        .unwrap();
    let cand_id = &cands[0].id;

    // User edited cue.text to "Edited karaoke line" while cue.words still holds stale tokens
    let edited_with_stale_words = vec![SubtitleCue {
        start_sec: 12.0,
        end_sec: 15.0,
        text: "Edited karaoke line".into(),
        words: vec![
            WordTiming {
                word: "Old".into(),
                start_sec: 12.0,
                end_sec: 13.5,
            },
            WordTiming {
                word: "words".into(),
                start_sec: 13.5,
                end_sec: 15.0,
            },
        ],
    }];

    let router = build_router(state);
    let put_resp = router
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/candidates/{cand_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "layout": "split",
                        "subtitle_cues": edited_with_stale_words
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    let put_json: Value =
        serde_json::from_slice(&to_bytes(put_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();

    assert_eq!(put_json["candidate"]["suggested_layout"], "split");
    assert_eq!(put_json["candidate"]["cues_locked"], true);

    let saved_cues: Vec<SubtitleCue> =
        serde_json::from_value(put_json["candidate"]["subtitle_cues"].clone()).unwrap();
    assert_eq!(saved_cues.len(), 1);
    assert_eq!(saved_cues[0].text, "Edited karaoke line");
    assert_eq!(
        saved_cues[0]
            .words
            .iter()
            .map(|w| w.word.as_str())
            .collect::<Vec<_>>(),
        vec!["Edited", "karaoke", "line"]
    );
    assert!((saved_cues[0].words[0].start_sec - 12.0).abs() < 1e-6);
    assert!((saved_cues[0].words[2].end_sec - 15.0).abs() < 1e-6);

    let shifted = shift_cues_to_clip_timeline(&saved_cues, 10.0, 40.0);
    assert_eq!(shifted.len(), 1);
    assert_eq!(shifted[0].text, "Edited karaoke line");
    assert_eq!(
        shifted[0]
            .words
            .iter()
            .map(|w| w.word.as_str())
            .collect::<Vec<_>>(),
        vec!["Edited", "karaoke", "line"]
    );
    assert!((shifted[0].start_sec - 2.0).abs() < 1e-6);
    assert!((shifted[0].end_sec - 5.0).abs() < 1e-6);
}

#[tokio::test]
async fn final_render_job_marks_project_done_even_when_prepare_job_queued() {
    let (ws, repo, state) = setup_test_app("render_done_with_prepare_queued").await;

    let slice_dir = ws.data_dir().join("slices");
    tokio::fs::create_dir_all(&slice_dir).await.unwrap();
    let slice_mp4 = slice_dir.join("synthetic_slice.mp4");

    let mk_status = Command::new("ffmpeg")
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
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&slice_mp4)
        .status()
        .expect("spawn ffmpeg");
    assert!(mk_status.success());

    let project = repo
        .create_project(CreateProject {
            source_url: "https://youtube.com/watch?v=render_prepare".into(),
            platform: "youtube".into(),
            channel_id: Some("UC_MIX".into()),
            channel_name: Some("Tester".into()),
            title: Some("Render+Prepare".into()),
            duration_sec: Some(2.0),
            category: Some("gaming".into()),
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Blur,
        })
        .await
        .unwrap();

    let cands = repo
        .insert_candidates(
            &project.id,
            &[
                sample_draft(0.2, 1.8, 0.9, 0.8, None),
                sample_draft(0.2, 1.8, 0.7, 0.7, None),
            ],
        )
        .await
        .unwrap();

    repo.populate_prepared_cues(
        &cands[0].id,
        &[sample_cue(0.3, 1.5, "render cue")],
        Some(&slice_mp4.to_string_lossy()),
        Some(0.0),
        false,
    )
    .await
    .unwrap();
    repo.update_candidate_studio(
        &cands[0].id,
        clipper_db::CandidateStudioPatch {
            suggested_layout: Some(LayoutMode::Blur),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Enqueue render job FIRST (FIFO) and a prepare job on cand[1] SECOND.
    let render_job = repo
        .enqueue_job(&project.id, Some(&cands[0].id), JobType::Render)
        .await
        .unwrap();
    let _prepare_job = repo
        .enqueue_job(&project.id, Some(&cands[1].id), JobType::Prepare)
        .await
        .unwrap();

    let mut rx = state.events_tx.subscribe();
    let worker_handle = spawn_worker(state.clone());

    let mut render_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            if ev.job_id == render_job.id
                && matches!(ev.status, JobStatus::Done | JobStatus::Failed)
            {
                assert_eq!(ev.status, JobStatus::Done);
                render_done = true;
                break;
            }
        }
    }
    worker_handle.abort();
    assert!(render_done, "render job did not finish in time");

    let proj_after = repo.get_project(&project.id).await.unwrap();
    assert_eq!(proj_after.status, ProjectStatus::Done);
}

#[tokio::test]
async fn cors_allows_loopback_origins_and_rejects_external_origins() {
    let (_ws, _repo, state) = setup_test_app("cors_loopback").await;
    let router = build_router(state);

    for allowed in [
        "http://localhost",
        "http://localhost:5173",
        "http://127.0.0.1",
        "http://127.0.0.1:4173",
        "http://[::1]",
        "http://[::1]:5173",
    ] {
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/projects")
                    .header(header::ORIGIN, allowed)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some(allowed),
            "expected ACAO header for loopback origin `{allowed}`"
        );
    }

    for rejected in [
        "https://evil.example",
        "http://evil.example:5173",
        "http://localhost.evil.example",
        "https://localhost:5173",
        "http://127.0.0.2:5173",
        "http://[::2]:5173",
        "null",
    ] {
        let get_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/projects")
                    .header(header::ORIGIN, rejected)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            get_resp
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none(),
            "external origin `{rejected}` must NOT receive ACAO header"
        );

        let opt_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/projects")
                    .header(header::ORIGIN, rejected)
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            opt_resp
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none(),
            "preflight for `{rejected}` must NOT receive ACAO header"
        );
    }
}

#[tokio::test]
async fn create_project_rejects_non_http_and_option_injection_urls() {
    let (_ws, _repo, state) = setup_test_app("url_validation").await;
    let router = build_router(state);

    for bad_url in [
        "--exec calc.exe",
        "-o evil.mp4",
        "file:///etc/passwd",
        "ftp://example.com/video.mp4",
        "https://youtube.com/watch?v=1\n--exec=calc",
        "https://youtube.com/watch?v=1\0",
        "   ",
    ] {
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/projects")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "url": bad_url }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 Bad Request for invalid URL `{bad_url}`"
        );
    }

    let ok_resp = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/projects")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "url": "HTTP://localhost:9000/video.mp4" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn worker_reslices_and_shifts_locked_cues_preserving_lock() {
    let (ws, repo, state) = setup_test_app("reslice_locked_cues").await;
    let proj_dir = ws.data_dir().join("proj_media");
    tokio::fs::create_dir_all(&proj_dir).await.unwrap();
    let full_mp4 = proj_dir.join("full.mp4");
    let old_slice_mp4 = proj_dir.join("old_slice.mp4");

    let mk_full = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=160x120:r=15:d=38",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=38",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&full_mp4)
        .status()
        .expect("spawn ffmpeg for full mp4");
    assert!(mk_full.success());

    let mk_old_slice = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=160x120:r=15:d=18",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=18",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&old_slice_mp4)
        .status()
        .expect("spawn ffmpeg for old slice");
    assert!(mk_old_slice.success());

    let project = repo
        .create_project(CreateProject {
            source_url: "https://youtube.com/watch?v=reslice".into(),
            platform: "youtube".into(),
            channel_id: Some("UC_RESLICE".into()),
            channel_name: Some("Tester".into()),
            title: Some("Reslice Test".into()),
            duration_sec: Some(38.0),
            category: Some("gaming".into()),
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Blur,
        })
        .await
        .unwrap();

    repo.update_project_discovery(
        &project.id,
        ProjectDiscoveryUpdate {
            source_video_path: Some(full_mp4.to_string_lossy().into_owned()),
            status: Some(ProjectStatus::AwaitingReview),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let cands = repo
        .insert_candidates(
            &project.id,
            &[sample_draft(2.0, 16.0, 0.85, 0.85, None)],
        )
        .await
        .unwrap();
    let cand_id = &cands[0].id;

    // Seed initial slice at origin 0.0 (duration 18s)
    repo.populate_prepared_cues(
        cand_id,
        &[],
        Some(&old_slice_mp4.to_string_lossy()),
        Some(0.0),
        false,
    )
    .await
    .unwrap();

    // Lock two cues relative to old_origin = 0.0, and trim candidate outside [0..18] to [20..26]
    let locked_cues = vec![
        SubtitleCue {
            start_sec: 1.0,
            end_sec: 3.0,
            text: "Expired intro".into(),
            words: vec![WordTiming {
                word: "Expired".into(),
                start_sec: 1.0,
                end_sec: 3.0,
            }],
        },
        SubtitleCue {
            start_sec: 21.0,
            end_sec: 24.5,
            text: "Locked resliced cue".into(),
            words: vec![
                WordTiming {
                    word: "Locked".into(),
                    start_sec: 21.0,
                    end_sec: 22.0,
                },
                WordTiming {
                    word: "resliced".into(),
                    start_sec: 22.0,
                    end_sec: 23.2,
                },
                WordTiming {
                    word: "cue".into(),
                    start_sec: 23.2,
                    end_sec: 24.5,
                },
            ],
        },
    ];

    let router = build_router(state.clone());
    let put_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/candidates/{cand_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "start_sec": 20.0,
                        "end_sec": 26.0,
                        "subtitle_cues": locked_cues
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);

    let mut rx = state.events_tx.subscribe();
    let worker_handle = spawn_worker(state.clone());

    let prep_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{cand_id}/prepare"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prep_resp.status(), StatusCode::OK);
    let prep_json: Value = serde_json::from_slice(
        &to_bytes(prep_resp.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();
    let prep_job_id = prep_json["job"]["id"].as_str().unwrap().to_string();

    let mut prep_status: Option<JobStatus> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            if ev.job_id == prep_job_id
                && matches!(ev.status, JobStatus::Done | JobStatus::Failed)
            {
                prep_status = Some(ev.status);
                break;
            }
        }
    }
    worker_handle.abort();
    assert_eq!(prep_status, Some(JobStatus::Done));

    let after = repo.get_candidate(cand_id).await.unwrap();
    assert!(after.cues_locked, "cues_locked must stay true after reslice");
    let new_origin = after
        .actual_slice_start_sec
        .expect("actual_slice_start_sec should be set");
    assert!(
        new_origin > 1.0,
        "expected reslice new_origin > 1.0 (near 5.0), got {new_origin}"
    );
    let expected_shift = 0.0 - new_origin;

    let shifted_cues = after.subtitle_cues.expect("subtitle_cues should exist");
    assert_eq!(
        shifted_cues.len(),
        1,
        "expired [1.0, 3.0] cue should be dropped"
    );
    assert_eq!(shifted_cues[0].text, "Locked resliced cue");
    assert!((shifted_cues[0].start_sec - (21.0 + expected_shift)).abs() < 1e-6);
    assert!((shifted_cues[0].end_sec - (24.5 + expected_shift)).abs() < 1e-6);
    assert_eq!(shifted_cues[0].words.len(), 3);
    assert!((shifted_cues[0].words[0].start_sec - (21.0 + expected_shift)).abs() < 1e-6);
    assert!((shifted_cues[0].words[2].end_sec - (24.5 + expected_shift)).abs() < 1e-6);
}

#[tokio::test]
async fn prepare_endpoint_supports_prefer_whisper_and_promotes_queued_prewarm() {
    let (_ws, repo, state) = setup_test_app("prepare_whisper_promote").await;
    let project = repo
        .create_project(CreateProject::new("https://youtube.com/watch?v=whisper_prio"))
        .await
        .unwrap();
    let cands = repo
        .insert_candidates(
            &project.id,
            &[
                sample_draft(10.0, 35.0, 0.9, 0.8, None),
                sample_draft(50.0, 75.0, 0.8, 0.7, None),
            ],
        )
        .await
        .unwrap();

    let pre1 = repo
        .enqueue_or_promote_prepare_job(&project.id, &cands[0].id, "prewarm")
        .await
        .unwrap();
    let pre2 = repo
        .enqueue_or_promote_prepare_job(&project.id, &cands[1].id, "prewarm")
        .await
        .unwrap();

    let router = build_router(state);
    let resp = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{}/prepare", cands[1].id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "force_regenerate_cues": true, "prefer_whisper": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["job"]["id"], pre2.id);
    assert_eq!(body["job"]["stage_msg"], "force_whisper");

    // Claiming next job MUST return promoted #2 ahead of background prewarm #1
    let claimed = repo.claim_next_queued_job().await.unwrap().unwrap();
    assert_eq!(claimed.id, pre2.id);
    assert_ne!(claimed.id, pre1.id);
}

#[tokio::test]
async fn prepare_job_backfills_framing_analysis_on_existing_slice_without_overwriting_locked_cues() {
    let (ws, repo, state) = setup_test_app("prepare_backfill_framing").await;
    let slice_mp4 = ws.root.join("legacy_slice.mp4");
    let mk_status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=24:duration=2.5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2.5",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&slice_mp4)
        .status()
        .expect("spawn ffmpeg");
    assert!(mk_status.success());

    let project = repo
        .create_project(CreateProject::new("https://youtube.com/watch?v=backfill"))
        .await
        .unwrap();
    let cands = repo
        .insert_candidates(&project.id, &[sample_draft(0.2, 2.0, 0.9, 0.8, None)])
        .await
        .unwrap();

    // Simulate a legacy already-prepared candidate (slice + locked cues exist, framing_analysis is None)
    repo.populate_prepared_cues(
        &cands[0].id,
        &[sample_cue(0.2, 1.5, "Original locked cue")],
        Some(&slice_mp4.to_string_lossy()),
        Some(0.0),
        false,
    )
    .await
    .unwrap();
    repo.update_candidate_studio(
        &cands[0].id,
        clipper_db::CandidateStudioPatch {
            subtitle_cues: Some(vec![sample_cue(0.2, 1.5, "Manually edited locked cue")]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let before = repo.get_candidate(&cands[0].id).await.unwrap();
    assert!(before.cues_locked);
    assert!(before.framing_analysis.is_none());

    let prep_job = repo
        .enqueue_job(&project.id, Some(&cands[0].id), JobType::Prepare)
        .await
        .unwrap();

    let mut rx = state.events_tx.subscribe();
    let worker_handle = spawn_worker(state.clone());

    let mut prep_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            if ev.job_id == prep_job.id
                && matches!(ev.status, JobStatus::Done | JobStatus::Failed)
            {
                assert_eq!(ev.status, JobStatus::Done, "prepare job failed: {ev:?}");
                prep_done = true;
                break;
            }
        }
    }
    worker_handle.abort();
    assert!(prep_done, "prepare backfill job did not finish in time");

    let after = repo.get_candidate(&cands[0].id).await.unwrap();
    assert!(after.cues_locked);
    assert_eq!(
        after.subtitle_cues.as_ref().unwrap()[0].text,
        "Manually edited locked cue"
    );
    let framing = after
        .framing_analysis
        .expect("framing_analysis must be populated on legacy slice backfill");
    assert_eq!(framing.source_width, 640);
    assert_eq!(framing.source_height, 360);
    assert!(framing.slice_duration_sec >= 2.0);
}

#[derive(Default)]
struct MockTikTokLog {
    inbox_init_bodies: std::sync::Mutex<Vec<Value>>,
    direct_init_bodies: std::sync::Mutex<Vec<Value>>,
    chunk_ranges: std::sync::Mutex<Vec<String>>,
    chunk_bytes: std::sync::Mutex<usize>,
    status_polls: std::sync::atomic::AtomicUsize,
}

async fn spawn_mock_tiktok_server() -> (
    String,
    std::sync::Arc<MockTikTokLog>,
    tokio::task::JoinHandle<()>,
) {
    use axum::routing::{get, post, put};
    use axum::{Extension, Router};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let upload_url = format!("{base_url}/upload/chunk");
    let log = std::sync::Arc::new(MockTikTokLog::default());

    let app = Router::new()
        .route(
            "/v2/oauth/token/",
            post(|| async {
                axum::Json(json!({
                    "open_id": "open_podcast_01",
                    "scope": "user.info.basic,video.upload,video.publish",
                    "access_token": "tok_secret_access",
                    "expires_in": 86400,
                    "refresh_token": "tok_secret_refresh",
                    "refresh_expires_in": 31536000
                }))
            }),
        )
        .route(
            "/v2/user/info/",
            get(|| async {
                axum::Json(json!({
                    "data": {
                        "user": {
                            "open_id": "open_podcast_01",
                            "display_name": "Podcast Studio ID",
                            "avatar_url": "https://example.com/avatar.jpg"
                        }
                    },
                    "error": { "code": "ok", "message": "" }
                }))
            }),
        )
        .route(
            "/v2/post/creator_info/query/",
            post(|| async {
                axum::Json(json!({
                    "data": {
                        "creator_avatar_url": "https://example.com/avatar.jpg",
                        "creator_username": "podcastid",
                        "creator_nickname": "Podcast Studio ID",
                        "privacy_level_options": ["SELF_ONLY", "PUBLIC_TO_EVERYONE"],
                        "comment_disabled": false,
                        "duet_disabled": true,
                        "stitch_disabled": false,
                        "max_video_post_duration_sec": 600
                    },
                    "error": { "code": "ok", "message": "" }
                }))
            }),
        )
        .route(
            "/v2/post/publish/inbox/video/init/",
            post({
                let upload_url = upload_url.clone();
                move |Extension(log): Extension<std::sync::Arc<MockTikTokLog>>,
                      axum::Json(body): axum::Json<Value>| {
                    let upload_url = upload_url.clone();
                    async move {
                        log.inbox_init_bodies.lock().unwrap().push(body);
                        axum::Json(json!({
                            "data": {
                                "publish_id": "v_inbox_mock_1",
                                "upload_url": upload_url
                            },
                            "error": { "code": "ok", "message": "" }
                        }))
                    }
                }
            }),
        )
        .route(
            "/v2/post/publish/video/init/",
            post({
                let upload_url = upload_url.clone();
                move |Extension(log): Extension<std::sync::Arc<MockTikTokLog>>,
                      axum::Json(body): axum::Json<Value>| {
                    let upload_url = upload_url.clone();
                    async move {
                        log.direct_init_bodies.lock().unwrap().push(body);
                        axum::Json(json!({
                            "data": {
                                "publish_id": "v_direct_mock_1",
                                "upload_url": upload_url
                            },
                            "error": { "code": "ok", "message": "" }
                        }))
                    }
                }
            }),
        )
        .route(
            "/upload/chunk",
            put(
                |Extension(log): Extension<std::sync::Arc<MockTikTokLog>>,
                 headers: axum::http::HeaderMap,
                 body: axum::body::Bytes| async move {
                    let range = headers
                        .get(header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    log.chunk_ranges.lock().unwrap().push(range);
                    *log.chunk_bytes.lock().unwrap() += body.len();
                    StatusCode::CREATED
                },
            ),
        )
        .route(
            "/v2/post/publish/status/fetch/",
            post(
                |Extension(log): Extension<std::sync::Arc<MockTikTokLog>>,
                 axum::Json(body): axum::Json<Value>| async move {
                    let n = log
                        .status_polls
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let pid = body
                        .get("publish_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if n == 0 {
                        axum::Json(json!({
                            "data": { "status": "PROCESSING_UPLOAD" },
                            "error": { "code": "ok", "message": "" }
                        }))
                    } else if pid.starts_with("v_inbox_") {
                        axum::Json(json!({
                            "data": { "status": "SEND_TO_USER_INBOX" },
                            "error": { "code": "ok", "message": "" }
                        }))
                    } else {
                        axum::Json(json!({
                            "data": { "status": "PUBLISH_COMPLETE" },
                            "error": { "code": "ok", "message": "" }
                        }))
                    }
                },
            ),
        )
        .layer(Extension(log.clone()));

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base_url, log, handle)
}

#[tokio::test]
async fn tiktok_oauth_pkce_flow_lists_and_deletes_multi_accounts_without_leaking_tokens() {
    let (mock_base, _log, mock_handle) = spawn_mock_tiktok_server().await;
    let (_ws, _repo, mut state) = setup_test_app("tiktok_oauth").await;
    state.tiktok_api_base_override = Some(mock_base);
    state.tiktok_poll_interval_ms = 10;
    state.tiktok_config = clipper_api::TikTokAppConfig {
        client_key: Some("test_client_key".to_string()),
        client_secret: Some("test_client_secret".to_string()),
        redirect_uri: None,
    };

    let mut oauth_rx = state.tiktok_oauth_tx.subscribe();
    let router = build_router(state);

    // Ensure system-only TikTok keys cannot be written or read via /api/settings
    let put_settings_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "tiktok_client_key": "should_be_ignored",
                        "tiktok_client_secret": "should_be_ignored",
                        "tiktok_redirect_uri": "https://evil.example/cb"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_settings_resp.status(), StatusCode::OK);
    let get_settings_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_settings_resp.status(), StatusCode::OK);
    let settings_json: Value = serde_json::from_slice(
        &to_bytes(get_settings_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(settings_json.get("tiktok_client_key").is_none());
    assert!(settings_json.get("tiktok_client_secret").is_none());
    assert!(settings_json.get("tiktok_redirect_uri").is_none());

    let start_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/tiktok/auth/start")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    let start_json: Value =
        serde_json::from_slice(&to_bytes(start_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let oauth_state = start_json["state"].as_str().unwrap().to_string();
    let auth_url = start_json["authorize_url"].as_str().unwrap();
    assert!(auth_url.contains("client_key=test_client_key"));
    assert!(auth_url.contains("code_challenge_method=S256"));

    let cb_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/api/tiktok/callback?code=auth_code_123&state={oauth_state}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cb_resp.status(), StatusCode::OK);
    let cb_html =
        String::from_utf8(to_bytes(cb_resp.into_body(), usize::MAX).await.unwrap().to_vec())
            .unwrap();
    assert!(cb_html.contains("clipper_tiktok_oauth"));
    assert!(!cb_html.contains("tok_secret_access"));
    assert!(!cb_html.contains("tok_secret_refresh"));

    let sse_ev = tokio::time::timeout(Duration::from_secs(2), oauth_rx.recv())
        .await
        .expect("timed out waiting for tiktok_oauth SSE event")
        .expect("tiktok_oauth channel closed");
    assert!(sse_ev.ok);
    assert_eq!(
        sse_ev.account.as_ref().map(|a| a.display_name.as_str()),
        Some("Podcast Studio ID")
    );

    let list_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/tiktok/accounts")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value =
        serde_json::from_slice(&to_bytes(list_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(list_json["configured"], true);
    let accs = list_json["accounts"].as_array().unwrap();
    assert_eq!(accs.len(), 1);
    assert_eq!(accs[0]["display_name"], "Podcast Studio ID");
    assert!(accs[0].get("access_token").is_none());
    assert!(accs[0].get("refresh_token").is_none());

    let acc_id = accs[0]["id"].as_str().unwrap().to_string();
    let del_resp = router
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/tiktok/accounts/{acc_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);
    mock_handle.abort();
}

#[tokio::test]
async fn tiktok_instant_inbox_and_direct_publish_upload_chunks_and_poll_status() {
    let (mock_base, log, mock_handle) = spawn_mock_tiktok_server().await;
    let (ws, repo, mut state) = setup_test_app("tiktok_instant").await;
    state.tiktok_api_base_override = Some(mock_base);
    state.tiktok_poll_interval_ms = 10;

    let clip_file = ws.root.join("ready_clip.mp4");
    let fake_bytes = vec![0x42u8; 4096];
    std::fs::write(&clip_file, &fake_bytes).unwrap();

    let project = repo
        .create_project(CreateProject::new("https://youtube.com/watch?v=tt_pub"))
        .await
        .unwrap();
    let cands = repo
        .insert_candidates(&project.id, &[sample_draft(0.0, 15.0, 0.9, 0.8, None)])
        .await
        .unwrap();
    let clip = repo
        .insert_clip(clipper_db::CreateClip {
            candidate_id: cands[0].id.clone(),
            project_id: project.id.clone(),
            output_mp4_path: clip_file.to_string_lossy().into_owned(),
            duration_sec: 15.0,
            layout_used: LayoutMode::Blur,
            file_size_bytes: fake_bytes.len() as i64,
            render_ms: 100,
        })
        .await
        .unwrap();
    let acc = repo
        .upsert_social_account(clipper_db::UpsertSocialAccount {
            platform: "tiktok".into(),
            open_id: "open_tt_1".into(),
            display_name: "Akun Utama".into(),
            avatar_url: String::new(),
            access_token: "tok_valid".into(),
            refresh_token: "ref_valid".into(),
            expires_at: "2099-01-01T00:00:00Z".into(),
            refresh_expires_at: "2099-01-01T00:00:00Z".into(),
            scopes: "user.info.basic,video.upload,video.publish".into(),
        })
        .await
        .unwrap();

    let router = build_router(state);

    // 1) Inbox Draft upload — must NOT include `post_info`
    let inbox_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{}/tiktok/publish", cands[0].id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "account_id": acc.id,
                        "mode": "inbox",
                        "caption": "Klip lucu #fyp",
                        "clip_id": clip.id,
                        "force_render": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inbox_resp.status(), StatusCode::OK);
    let inbox_json: Value =
        serde_json::from_slice(&to_bytes(inbox_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(inbox_json["render_job"].is_null());
    let inbox_upload_id = inbox_json["upload"]["id"].as_str().unwrap().to_string();

    let mut inbox_done = false;
    for _ in 0..50 {
        let row = repo.get_social_upload(&inbox_upload_id).await.unwrap();
        if row.status == clipper_db::SocialUploadStatus::InboxReady {
            inbox_done = true;
            break;
        }
        assert_ne!(row.status, clipper_db::SocialUploadStatus::Failed, "upload failed: {row:?}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(inbox_done, "inbox upload did not finish in time");

    // 2) Direct Post upload — must include `post_info`
    let direct_resp = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{}/tiktok/publish", cands[0].id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "account_id": acc.id,
                        "mode": "direct",
                        "caption": "Tayang langsung #shorts",
                        "privacy_level": "SELF_ONLY",
                        "disable_comment": false,
                        "disable_duet": true,
                        "disable_stitch": false,
                        "clip_id": clip.id,
                        "force_render": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(direct_resp.status(), StatusCode::OK);
    let direct_json: Value =
        serde_json::from_slice(&to_bytes(direct_resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let direct_upload_id = direct_json["upload"]["id"].as_str().unwrap().to_string();

    let mut direct_done = false;
    for _ in 0..50 {
        let row = repo.get_social_upload(&direct_upload_id).await.unwrap();
        if row.status == clipper_db::SocialUploadStatus::Published {
            direct_done = true;
            break;
        }
        assert_ne!(row.status, clipper_db::SocialUploadStatus::Failed, "direct upload failed: {row:?}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(direct_done, "direct upload did not finish in time");

    let inbox_bodies = log.inbox_init_bodies.lock().unwrap();
    assert_eq!(inbox_bodies.len(), 1);
    assert!(inbox_bodies[0].get("post_info").is_none());

    let direct_bodies = log.direct_init_bodies.lock().unwrap();
    assert_eq!(direct_bodies.len(), 1);
    assert_eq!(direct_bodies[0]["post_info"]["title"], "Tayang langsung #shorts");
    assert_eq!(direct_bodies[0]["post_info"]["privacy_level"], "SELF_ONLY");
    assert_eq!(direct_bodies[0]["post_info"]["disable_duet"], true);

    let ranges = log.chunk_ranges.lock().unwrap();
    assert_eq!(ranges.len(), 2);
    assert_eq!(ranges[0], "bytes 0-4095/4096");
    assert_eq!(*log.chunk_bytes.lock().unwrap(), 8192);
    mock_handle.abort();
}

#[tokio::test]
async fn tiktok_one_click_auto_render_chains_into_upload_automatically() {
    let (mock_base, log, mock_handle) = spawn_mock_tiktok_server().await;
    let (ws, repo, mut state) = setup_test_app("tiktok_chained").await;
    state.tiktok_api_base_override = Some(mock_base);
    state.tiktok_poll_interval_ms = 10;

    let slice_mp4 = ws.root.join("source_slice.mp4");
    let mk_status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=24:duration=2.0",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2.0",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&slice_mp4)
        .status()
        .expect("spawn ffmpeg");
    assert!(mk_status.success());

    let project = repo
        .create_project(CreateProject {
            source_url: "https://youtube.com/watch?v=tt_chain".into(),
            platform: "youtube".into(),
            channel_id: None,
            channel_name: Some("Tester".into()),
            title: Some("Chain Test".into()),
            duration_sec: Some(2.0),
            category: Some("podcast".into()),
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Blur,
        })
        .await
        .unwrap();
    let cands = repo
        .insert_candidates(&project.id, &[sample_draft(0.2, 1.8, 0.9, 0.8, None)])
        .await
        .unwrap();
    repo.populate_prepared_cues(
        &cands[0].id,
        &[sample_cue(0.3, 1.5, "halo tiktok")],
        Some(&slice_mp4.to_string_lossy()),
        Some(0.0),
        false,
    )
    .await
    .unwrap();
    repo.update_candidate_studio(
        &cands[0].id,
        clipper_db::CandidateStudioPatch {
            suggested_layout: Some(LayoutMode::Blur),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let acc = repo
        .upsert_social_account(clipper_db::UpsertSocialAccount {
            platform: "tiktok".into(),
            open_id: "open_chain".into(),
            display_name: "Akun Chain".into(),
            avatar_url: String::new(),
            access_token: "tok_valid".into(),
            refresh_token: "ref_valid".into(),
            expires_at: "2099-01-01T00:00:00Z".into(),
            refresh_expires_at: "2099-01-01T00:00:00Z".into(),
            scopes: "user.info.basic,video.upload".into(),
        })
        .await
        .unwrap();

    let worker_handle = spawn_worker(state.clone());
    let router = build_router(state);

    let resp = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/candidates/{}/tiktok/publish", cands[0].id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "account_id": acc.id,
                        "mode": "inbox",
                        "caption": "Auto render lalu upload #fyp",
                        "clip_id": null,
                        "force_render": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["upload"]["status"], "queued_render");
    assert!(!body["render_job"].is_null());
    let upload_id = body["upload"]["id"].as_str().unwrap().to_string();

    let mut reached_inbox = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while tokio::time::Instant::now() < deadline {
        let row = repo.get_social_upload(&upload_id).await.unwrap();
        if row.status == clipper_db::SocialUploadStatus::InboxReady {
            assert!(row.clip_id.is_some());
            reached_inbox = true;
            break;
        }
        assert_ne!(
            row.status,
            clipper_db::SocialUploadStatus::Failed,
            "chained upload failed: {row:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    worker_handle.abort();
    mock_handle.abort();

    assert!(reached_inbox, "chained render->upload did not reach inbox_ready in time");
    assert!(*log.chunk_bytes.lock().unwrap() > 0);
}
