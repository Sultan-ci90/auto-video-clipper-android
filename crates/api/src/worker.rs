use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clipper_ai::{
    score_transcript_candidates, transcribe_audio_tiered, translate_cues_preserving_timing,
    AiConfig, AiError,
};
use clipper_core::ass::{
    map_translated_text_to_cue_words, normalize_non_overlapping_cues,
    regroup_words_into_short_cues, AssOverlaySpec,
};
use clipper_core::scoring::fuse_and_dedupe_candidates;
use clipper_core::signals::{compute_chat_zscores, compute_rms_zscores};
use clipper_core::types::{
    CandidateDraft, LayoutMode, SignalScores, SubtitleCue, TranscriptResult, WordTiming,
};
use clipper_db::{
    CandidateRow, CandidateStatus, CreateClip, JobRow, JobStatus, JobType, ProjectDiscoveryUpdate,
    ProjectRow, ProjectStatus, SocialUploadStatus, SocialUploadUpdate,
};
use clipper_media::{
    analyze_slice_framing, clean_caption_segment_text, download_discovery_assets,
    download_or_slice_candidate_video_opts, estimate_slice_offset_windowed, extract_pcm_mono_16k,
    fetch_optional_livechat, has_audio_stream, natural_asr_word_hold_sec, parse_vtt,
    parse_youtube_json3, probe_metadata, probe_video_stream_info, render_vertical_clip,
    run_system_doctor, CookieAuth, EncoderBackend, RenderClipRequest,
};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::sse::ProgressEvent;
use crate::AppState;

const FALLBACK_POLL_MS: u64 = 500;
const SLICE_PAD_SEC: f64 = 8.0;
const AUTO_PREWARM_TOP_N: usize = 3;
const LONG_VIDEO_THRESHOLD_SEC: f64 = 900.0;
const MAX_CANDIDATES_STORED: usize = 10;

/// Spawns the background job worker supervisor respecting `MAX_CONCURRENT_JOBS` (default `1`).
pub fn spawn_worker(state: AppState) -> JoinHandle<()> {
    let max_jobs = std::env::var("MAX_CONCURRENT_JOBS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);

    tokio::spawn(async move {
        if let Err(err) = state.repo.requeue_stale_running_jobs().await {
            tracing::warn!("failed to re-queue stale running jobs at startup: {err}");
        }

        let semaphore = Arc::new(Semaphore::new(max_jobs));
        loop {
            let Ok(permit) = semaphore.clone().acquire_owned().await else {
                break;
            };

            match state.repo.claim_next_queued_job().await {
                Ok(Some(job)) => {
                    let st = state.clone();
                    if max_jobs == 1 {
                        execute_claimed_job(&st, job).await;
                        drop(permit);
                    } else {
                        tokio::spawn(async move {
                            execute_claimed_job(&st, job).await;
                            drop(permit);
                        });
                    }
                }
                Ok(None) => {
                    drop(permit);
                    tokio::select! {
                        _ = state.worker_notify.notified() => {}
                        _ = tokio::time::sleep(Duration::from_millis(FALLBACK_POLL_MS)) => {}
                    }
                }
                Err(err) => {
                    drop(permit);
                    tracing::error!("worker failed to claim queued job: {err}");
                    tokio::time::sleep(Duration::from_millis(FALLBACK_POLL_MS)).await;
                }
            }
        }
    })
}

async fn emit_stage(state: &AppState, job: &JobRow, pct: u8, msg: &str) {
    let _ = state.repo.update_job_progress(&job.id, pct, msg).await;
    state.emit_progress(ProgressEvent {
        job_id: job.id.clone(),
        project_id: job.project_id.clone(),
        candidate_id: job.candidate_id.clone(),
        job_type: job.job_type,
        status: JobStatus::Running,
        progress_pct: pct,
        stage_msg: msg.to_string(),
        error_msg: None,
    });
}

fn has_other_active_render_job(jobs: &[JobRow], current_job_id: &str) -> bool {
    jobs.iter().any(|j| {
        j.id != current_job_id
            && j.job_type == JobType::Render
            && matches!(j.status, JobStatus::Queued | JobStatus::Running)
    })
}

async fn execute_claimed_job(state: &AppState, job: JobRow) {
    state.emit_progress(ProgressEvent {
        job_id: job.id.clone(),
        project_id: job.project_id.clone(),
        candidate_id: job.candidate_id.clone(),
        job_type: job.job_type,
        status: JobStatus::Running,
        progress_pct: 0,
        stage_msg: "Starting job...".to_string(),
        error_msg: None,
    });

    let res = match job.job_type {
        JobType::Discover => run_discover_job(state, &job).await,
        JobType::Prepare => run_prepare_job(state, &job).await,
        JobType::Render => run_render_job(state, &job).await,
    };

    match res {
        Ok(done_msg) => {
            let _ = state.repo.complete_job(&job.id, Some(&done_msg)).await;
            state.emit_progress(ProgressEvent {
                job_id: job.id.clone(),
                project_id: job.project_id.clone(),
                candidate_id: job.candidate_id.clone(),
                job_type: job.job_type,
                status: JobStatus::Done,
                progress_pct: 100,
                stage_msg: done_msg,
                error_msg: None,
            });
        }
        Err(err) => {
            tracing::error!(job_id = %job.id, job_type = %job.job_type, "job failed: {err}");
            let _ = state.repo.fail_job(&job.id, &err).await;
            state.emit_progress(ProgressEvent {
                job_id: job.id.clone(),
                project_id: job.project_id.clone(),
                candidate_id: job.candidate_id.clone(),
                job_type: job.job_type,
                status: JobStatus::Failed,
                progress_pct: 100,
                stage_msg: "Failed".to_string(),
                error_msg: Some(err.clone()),
            });

            match job.job_type {
                JobType::Discover => {
                    let _ = state
                        .repo
                        .update_project_status(&job.project_id, ProjectStatus::Failed, Some(&err))
                        .await;
                }
                JobType::Render => {
                    if let Some(cid) = &job.candidate_id {
                        if let Ok(cand) = state.repo.get_candidate(cid).await {
                            if cand.status == CandidateStatus::Rendering {
                                let _ = state
                                    .repo
                                    .update_candidate_status(cid, CandidateStatus::Approved)
                                    .await;
                            }
                        }
                        if let Ok(waiting_uploads) =
                            state.repo.list_queued_render_uploads_for_candidate(cid).await
                        {
                            let upload_err = format!("Render gagal sebelum upload: {err}");
                            for up in waiting_uploads {
                                let _ = state
                                    .repo
                                    .update_social_upload(
                                        &up.id,
                                        SocialUploadUpdate {
                                            status: Some(SocialUploadStatus::Failed),
                                            stage_msg: Some("Render gagal sebelum upload".to_string()),
                                            error_msg: Some(upload_err.clone()),
                                            ..Default::default()
                                        },
                                    )
                                    .await;
                            }
                        }
                    }
                    if let Ok(jobs) = state.repo.list_jobs_for_project(&job.project_id).await {
                        if !has_other_active_render_job(&jobs, &job.id) {
                            let clips = state
                                .repo
                                .list_clips_for_project(&job.project_id)
                                .await
                                .unwrap_or_default();
                            let next_proj_status = if clips.is_empty() {
                                ProjectStatus::AwaitingReview
                            } else {
                                ProjectStatus::Done
                            };
                            let _ = state
                                .repo
                                .update_project_status(&job.project_id, next_proj_status, Some(&err))
                                .await;
                        }
                    }
                }
                JobType::Prepare => {}
            }
        }
    }
}

fn non_empty_setting(settings: &HashMap<String, String>, key: &str, env_key: &str) -> Option<String> {
    settings
        .get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var(env_key)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn build_ai_config(settings: &HashMap<String, String>) -> AiConfig {
    AiConfig {
        gemini_api_key: non_empty_setting(settings, "gemini_api_key", "GEMINI_API_KEY"),
        groq_api_key: non_empty_setting(settings, "groq_api_key", "GROQ_API_KEY"),
        custom_openai_url: non_empty_setting(settings, "custom_openai_url", "CUSTOM_OPENAI_URL"),
        custom_openai_key: non_empty_setting(settings, "custom_openai_key", "CUSTOM_OPENAI_KEY"),
        custom_llm_model: non_empty_setting(settings, "custom_llm_model", "CUSTOM_LLM_MODEL"),
        whisper_cli_path: non_empty_setting(settings, "whisper_cli_path", "WHISPER_CLI_PATH")
            .map(PathBuf::from),
        whisper_model_path: non_empty_setting(settings, "whisper_model_path", "WHISPER_MODEL_PATH")
            .map(PathBuf::from),
        gemini_base_url: std::env::var("GEMINI_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty()),
        groq_base_url: std::env::var("GROQ_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty()),
        retry_base_delay_ms: None,
    }
}

fn build_cookie_auth(settings: &HashMap<String, String>, data_dir: &Path) -> CookieAuth {
    let mode = settings
        .get("cookie_mode")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "none".to_string());

    match mode.as_str() {
        "cookies_file" => {
            let path = settings
                .get("cookies_file_path")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("cookies.txt"));
            if path.is_file() {
                CookieAuth::CookiesFile(path)
            } else {
                CookieAuth::None
            }
        }
        "firefox" => CookieAuth::FirefoxBrowser,
        _ => CookieAuth::None,
    }
}

async fn resolve_encoder_backend(
    state: &AppState,
    settings: &HashMap<String, String>,
) -> EncoderBackend {
    let pref = settings
        .get("preferred_encoder")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "auto".to_string());

    match pref.as_str() {
        "qsv" => return EncoderBackend::Qsv,
        "nvenc" => return EncoderBackend::Nvenc,
        "libx264" => return EncoderBackend::Libx264,
        _ => {}
    }

    if let Some(report) = state.doctor_cache.read().await.clone() {
        return report.encoder;
    }

    let models_dir = state.models_dir.clone();
    match tokio::task::spawn_blocking(move || run_system_doctor(&models_dir)).await {
        Ok(report) => {
            let enc = report.encoder;
            *state.doctor_cache.write().await = Some(report);
            enc
        }
        Err(_) => EncoderBackend::Libx264,
    }
}

fn z_to_unit(z: f64) -> f64 {
    if !z.is_finite() {
        0.0
    } else {
        (1.0 / (1.0 + (-z).exp())).clamp(0.0, 1.0)
    }
}

fn nearest_z_at(series: &[(f64, f64)], target_sec: f64) -> Option<f64> {
    series
        .iter()
        .filter(|(t, z)| t.is_finite() && z.is_finite() && (t - target_sec).abs() <= 10.0)
        .min_by(|a, b| (a.0 - target_sec).abs().total_cmp(&(b.0 - target_sec).abs()))
        .map(|(_, z)| *z)
}

fn fallback_peak_candidates(
    audio_z: &[(f64, f64)],
    chat_z: Option<&[(f64, f64)]>,
    duration_sec: f64,
    title: &str,
    default_layout: LayoutMode,
) -> Vec<CandidateDraft> {
    let mut ranked: Vec<(f64, f64, f64, Option<f64>)> = audio_z
        .iter()
        .filter(|(t, z)| t.is_finite() && z.is_finite())
        .map(|&(center, az)| {
            let a_unit = z_to_unit(az);
            let c_unit = chat_z.and_then(|cz| nearest_z_at(cz, center)).map(z_to_unit);
            let score = match c_unit {
                Some(c) => 0.55 * a_unit + 0.45 * c,
                None => a_unit,
            };
            (score, center, a_unit, c_unit)
        })
        .collect();

    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut drafts = Vec::new();
    let max_end = if duration_sec.is_finite() && duration_sec > 0.0 {
        duration_sec
    } else {
        f64::INFINITY
    };

    for (idx, (combined, center, a_unit, c_unit)) in ranked.into_iter().take(16).enumerate() {
        let mut start_sec = (center - 17.5).max(0.0);
        let mut end_sec = (start_sec + 35.0).min(max_end);
        if end_sec - start_sec < 20.0 && max_end >= 20.0 {
            start_sec = (end_sec - 20.0).max(0.0);
        }
        if end_sec <= start_sec {
            end_sec = start_sec + 5.0;
        }

        let clean_title = if title.trim().is_empty() {
            "Highlight"
        } else {
            title.trim()
        };

        drafts.push(CandidateDraft {
            start_sec,
            end_sec,
            scores: SignalScores {
                llm: 0.0,
                audio: a_unit,
                chat: c_unit,
            },
            final_score: combined,
            reason: "Peak audio/chat activity detected (offline fallback)".to_string(),
            hook_banner: "HIGHLIGHT MOMENT".to_string(),
            social_title: format!("{clean_title} — Clip #{}", idx + 1),
            social_caption: "Moment terbaik dari video ini!".to_string(),
            hashtags: vec!["#shorts".to_string(), "#highlight".to_string()],
            suggested_layout: default_layout,
        });
    }

    if drafts.is_empty() {
        let end_sec = if duration_sec.is_finite() && duration_sec > 0.0 {
            duration_sec.min(35.0).max(1.0)
        } else {
            30.0
        };
        drafts.push(CandidateDraft {
            start_sec: 0.0,
            end_sec,
            scores: SignalScores {
                llm: 0.0,
                audio: 0.5,
                chat: None,
            },
            final_score: 0.5,
            reason: "Opening segment fallback".to_string(),
            hook_banner: "HIGHLIGHT MOMENT".to_string(),
            social_title: if title.trim().is_empty() {
                "Video Highlight".to_string()
            } else {
                title.trim().to_string()
            },
            social_caption: String::new(),
            hashtags: vec!["#shorts".to_string()],
            suggested_layout: default_layout,
        });
    }

    drafts
}

async fn run_discover_job(state: &AppState, job: &JobRow) -> Result<String, String> {
    let project = state
        .repo
        .get_project(&job.project_id)
        .await
        .map_err(|e| e.to_string())?;
    let settings = state.repo.get_settings().await.map_err(|e| e.to_string())?;
    let ai_cfg = build_ai_config(&settings);
    let auth = build_cookie_auth(&settings, &state.data_dir);

    state
        .repo
        .update_project_status(&project.id, ProjectStatus::Discovering, None)
        .await
        .map_err(|e| e.to_string())?;

    emit_stage(state, job, 5, "Probing video metadata...").await;
    let url = project.source_url.clone();
    let auth_probe = auth.clone();
    let meta = tokio::task::spawn_blocking(move || probe_metadata(&url, &auth_probe))
        .await
        .map_err(|e| format!("probe task panicked: {e}"))?
        .map_err(|e| e.to_string())?;

    state
        .repo
        .update_project_discovery(
            &project.id,
            ProjectDiscoveryUpdate {
                platform: Some(meta.platform.clone()),
                channel_id: meta.channel_id.clone(),
                channel_name: Some(meta.channel_name.clone()),
                title: Some(meta.title.clone()),
                duration_sec: Some(meta.duration_sec),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    emit_stage(state, job, 20, "Downloading discovery audio & captions...").await;
    let proj_dir = state.data_dir.join("projects").join(&project.id);
    let url_dl = project.source_url.clone();
    let meta_dl = meta.clone();
    let proj_dir_dl = proj_dir.clone();
    let auth_dl = auth.clone();
    let assets = tokio::task::spawn_blocking(move || {
        download_discovery_assets(&url_dl, &meta_dl, &proj_dir_dl, &auth_dl)
    })
    .await
    .map_err(|e| format!("download task panicked: {e}"))?
    .map_err(|e| e.to_string())?;

    state
        .repo
        .update_project_discovery(
            &project.id,
            ProjectDiscoveryUpdate {
                source_video_path: assets
                    .full_video_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                audio_path: Some(assets.audio_ogg_path.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    emit_stage(state, job, 42, "Analyzing audio energy spikes...").await;
    let ogg_path = assets.audio_ogg_path.clone();
    let pcm = tokio::task::spawn_blocking(move || extract_pcm_mono_16k(&ogg_path))
        .await
        .map_err(|e| format!("pcm extraction task panicked: {e}"))?
        .map_err(|e| e.to_string())?;
    let audio_z = compute_rms_zscores(&pcm, 10, 5);

    emit_stage(state, job, 55, "Fetching live chat signals...").await;
    let chat_msgs = fetch_optional_livechat(&meta, assets.live_chat_path.as_deref()).await;
    let chat_z_vec = compute_chat_zscores(&chat_msgs, meta.duration_sec, 10, 5);
    let chat_z_opt = if chat_z_vec.is_empty() {
        None
    } else {
        Some(chat_z_vec.as_slice())
    };

    emit_stage(state, job, 65, "Parsing or transcribing VOD transcript...").await;
    let native_transcript = if let (Some(cap_path), Some(fmt)) =
        (assets.caption_path.as_ref(), assets.caption_format.as_deref())
    {
        if let Ok(raw) = tokio::fs::read_to_string(cap_path).await {
            match fmt {
                "json3" => parse_youtube_json3(&raw).ok(),
                "vtt" => parse_vtt(&raw).ok(),
                _ => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    let source_has_audio = match assets.full_video_path.clone() {
        Some(video_path) => tokio::task::spawn_blocking(move || has_audio_stream(&video_path))
            .await
            .unwrap_or(true),
        None => true,
    };

    let transcript = if !source_has_audio && native_transcript.is_none() {
        TranscriptResult {
            language: meta.original_lang.clone().unwrap_or_default(),
            has_word_timestamps: false,
            cues: Vec::new(),
        }
    } else {
        match transcribe_audio_tiered(
            native_transcript,
            &assets.audio_ogg_path,
            false,
            &ai_cfg,
        )
        .await
        {
            Ok(t) => t,
            Err(AiError::MissingCredentials) => TranscriptResult {
                language: meta.original_lang.clone().unwrap_or_default(),
                has_word_timestamps: false,
                cues: Vec::new(),
            },
            Err(err) => return Err(err.to_string()),
        }
    };

    state
        .repo
        .update_project_discovery(
            &project.id,
            ProjectDiscoveryUpdate {
                transcript: Some(transcript.clone()),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    emit_stage(state, job, 80, "Scoring viral moment candidates...").await;
    let weights = state
        .repo
        .get_channel_weights(
            meta.channel_id.as_deref(),
            &project.category,
            chat_z_opt.is_some(),
        )
        .await
        .map_err(|e| e.to_string())?;

    let (approved_ex, rejected_ex) = state
        .repo
        .get_few_shot_examples(meta.channel_id.as_deref(), &project.category, 5)
        .await
        .map_err(|e| e.to_string())?;

    let raw_drafts = if transcript.cues.is_empty() {
        fallback_peak_candidates(
            &audio_z,
            chat_z_opt,
            meta.duration_sec,
            &meta.title,
            project.default_layout,
        )
    } else {
        match score_transcript_candidates(
            &transcript.cues,
            &audio_z,
            chat_z_opt,
            &approved_ex,
            &rejected_ex,
            &ai_cfg,
        )
        .await
        {
            Ok(cands) if !cands.is_empty() => cands,
            Ok(_) | Err(AiError::MissingCredentials) => fallback_peak_candidates(
                &audio_z,
                chat_z_opt,
                meta.duration_sec,
                &meta.title,
                project.default_layout,
            ),
            Err(err) => return Err(err.to_string()),
        }
    };

    let raw_drafts: Vec<CandidateDraft> = raw_drafts
        .into_iter()
        .map(|mut d| {
            // Text-only LLM discovery cannot inspect video frames; let visual YuNet Auto framing
            // choose the layout unless the user explicitly forced a project default layout.
            d.suggested_layout = project.default_layout;
            d
        })
        .collect();

    let min_dur = if meta.duration_sec > 0.0 && meta.duration_sec < 20.0 {
        meta.duration_sec.max(1.0)
    } else {
        20.0
    };

    let mut fused = fuse_and_dedupe_candidates(
        raw_drafts,
        &transcript.cues,
        &weights,
        min_dur,
        60.0,
    );
    if meta.duration_sec.is_finite() && meta.duration_sec > 0.0 {
        for cand in &mut fused {
            if cand.end_sec > meta.duration_sec {
                cand.end_sec = meta.duration_sec;
                if cand.end_sec <= cand.start_sec {
                    cand.start_sec = (cand.end_sec - 1.0).max(0.0);
                }
            }
        }
    }
    fused.truncate(MAX_CANDIDATES_STORED);

    let inserted = state
        .repo
        .insert_candidates(&project.id, &fused)
        .await
        .map_err(|e| e.to_string())?;

    let auto_n = usize::try_from(project.auto_render_top_n.max(0)).unwrap_or(0);
    if auto_n > 0 && !inserted.is_empty() {
        for cand in inserted.iter().take(auto_n) {
            state
                .repo
                .update_candidate_status(&cand.id, CandidateStatus::Approved)
                .await
                .map_err(|e| e.to_string())?;
            let render_job = state
                .repo
                .enqueue_job(&project.id, Some(&cand.id), JobType::Render)
                .await
                .map_err(|e| e.to_string())?;
            state.emit_progress(ProgressEvent {
                job_id: render_job.id,
                project_id: render_job.project_id,
                candidate_id: render_job.candidate_id,
                job_type: JobType::Render,
                status: JobStatus::Queued,
                progress_pct: 0,
                stage_msg: "Queued for auto-render".to_string(),
                error_msg: None,
            });
        }
        state.notify_worker();
        state
            .repo
            .update_project_status(&project.id, ProjectStatus::Rendering, None)
            .await
            .map_err(|e| e.to_string())?;
    } else {
        state
            .repo
            .update_project_status(&project.id, ProjectStatus::AwaitingReview, None)
            .await
            .map_err(|e| e.to_string())?;

        // Automatically pre-warm Top N candidate slices in the background at low priority
        // so clicking #1-#3 in Studio opens near-instantly without blocking interactive clicks.
        if !inserted.is_empty() {
            for cand in inserted.iter().take(AUTO_PREWARM_TOP_N) {
                if let Ok(prewarm_job) = state
                    .repo
                    .enqueue_or_promote_prepare_job(&project.id, &cand.id, "prewarm")
                    .await
                {
                    if prewarm_job.status == JobStatus::Queued {
                        state.emit_progress(ProgressEvent {
                            job_id: prewarm_job.id,
                            project_id: prewarm_job.project_id,
                            candidate_id: prewarm_job.candidate_id,
                            job_type: JobType::Prepare,
                            status: JobStatus::Queued,
                            progress_pct: 0,
                            stage_msg: "Menyiapkan preview otomatis di latar belakang...".to_string(),
                            error_msg: None,
                        });
                    }
                }
            }
            state.notify_worker();
        }
    }

    Ok(format!("Discovered {} candidates", inserted.len()))
}

fn base_lang(code: &str) -> String {
    code.trim()
        .to_ascii_lowercase()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_string()
}

fn extract_slice_audio_ogg(slice_mp4: &Path, audio_out: &Path) -> Result<bool, String> {
    if !has_audio_stream(slice_mp4) {
        return Ok(false);
    }

    let output = clipper_core::runtime::ffmpeg_command_std()
        .args(["-y", "-v", "error", "-i"])
        .arg(slice_mp4)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "libopus",
            "-b:a",
            "24k",
        ])
        .arg(audio_out)
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg for slice audio: {e}"))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(true)
}

fn slice_native_transcript(
    project: &ProjectRow,
    slice_start_sec: f64,
    slice_end_sec: f64,
) -> Option<TranscriptResult> {
    let parsed = project.parse_transcript().ok().flatten()?;
    let mut cues = Vec::new();
    for cue in parsed.cues {
        if cue.end_sec <= slice_start_sec || cue.start_sec >= slice_end_sec {
            continue;
        }
        if !cue.words.is_empty() {
            let mut words: Vec<WordTiming> = Vec::with_capacity(cue.words.len());
            let mut idx = 0;
            while idx < cue.words.len() {
                let w = &cue.words[idx];
                // Collapse legacy DB split tokens "[", "__", "]" back into a single "***" word
                if w.word.trim() == "["
                    && idx + 2 < cue.words.len()
                    && cue.words[idx + 1].word.trim().chars().all(|c| c == '_')
                    && !cue.words[idx + 1].word.trim().is_empty()
                    && cue.words[idx + 2].word.trim() == "]"
                {
                    if w.start_sec >= slice_start_sec - 0.08 && w.start_sec < slice_end_sec {
                        let ws = (w.start_sec - slice_start_sec).max(0.0);
                        let raw_end = (cue.words[idx + 2].end_sec.min(slice_end_sec)
                            - slice_start_sec)
                            .max(ws);
                        let we = raw_end.min(ws + natural_asr_word_hold_sec(&["***"]));
                        words.push(WordTiming {
                            word: "***".to_string(),
                            start_sec: ws,
                            end_sec: we,
                        });
                    }
                    idx += 3;
                    continue;
                }

                if w.start_sec >= slice_start_sec - 0.08 && w.start_sec < slice_end_sec {
                    let cleaned = clean_caption_segment_text(&w.word);
                    if !cleaned.is_empty() {
                        let ws = (w.start_sec - slice_start_sec).max(0.0);
                        let raw_end = (w.end_sec.min(slice_end_sec) - slice_start_sec).max(ws);
                        let we = raw_end.min(ws + natural_asr_word_hold_sec(&[cleaned.as_str()]));
                        words.push(WordTiming {
                            word: cleaned,
                            start_sec: ws,
                            end_sec: we,
                        });
                    }
                }
                idx += 1;
            }
            if words.is_empty() {
                continue;
            }
            let s = words.first().map(|w| w.start_sec).unwrap_or(0.0);
            let e = words.iter().map(|w| w.end_sec).fold(s, f64::max);
            let text = words
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            cues.push(SubtitleCue {
                start_sec: s,
                end_sec: e,
                text,
                words,
            });
        } else {
            if cue.start_sec < slice_start_sec - 0.25 {
                continue;
            }
            let cleaned = clean_caption_segment_text(&cue.text);
            if cleaned.is_empty() {
                continue;
            }
            let s = (cue.start_sec.max(slice_start_sec) - slice_start_sec).max(0.0);
            let e = (cue.end_sec.min(slice_end_sec) - slice_start_sec).max(s);
            cues.push(SubtitleCue {
                start_sec: s,
                end_sec: e,
                text: cleaned,
                words: Vec::new(),
            });
        }
    }

    let cues = normalize_non_overlapping_cues(cues);

    if cues.is_empty() {
        None
    } else {
        Some(TranscriptResult {
            language: parsed.language,
            has_word_timestamps: parsed.has_word_timestamps,
            cues,
        })
    }
}

/// Flattens word timings across cues for regrouping. When a transcript mixes word-timed cues
/// with wordless cues (e.g. a caption line without per-word `tOffsetMs`), synthesizes proportional
/// word timings for the wordless cues instead of silently dropping them.
fn collect_regroupable_words(cues: &[SubtitleCue]) -> Vec<WordTiming> {
    if !cues.iter().any(|c| !c.words.is_empty()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for cue in cues {
        if !cue.words.is_empty() {
            out.extend(cue.words.iter().cloned());
        } else if !cue.text.trim().is_empty() {
            let mapped = map_translated_text_to_cue_words(cue, &cue.text);
            out.extend(mapped.words);
        }
    }
    out
}

/// Shifts locked slice-relative cues by `old_origin - new_origin` after a slice window move,
/// clamping timestamps `>= 0.0` and dropping cues that end `<= 0.0`.
pub fn shift_locked_cues_for_reslice(
    cues: &[SubtitleCue],
    old_origin: f64,
    new_origin: f64,
) -> Vec<SubtitleCue> {
    let shift = old_origin - new_origin;
    if !shift.is_finite() || shift.abs() <= 1e-4 {
        return cues.to_vec();
    }

    let mut out = Vec::with_capacity(cues.len());
    for cue in cues {
        if !cue.start_sec.is_finite() || !cue.end_sec.is_finite() {
            continue;
        }
        let end_sec = cue.end_sec + shift;
        if end_sec <= 0.0 {
            continue;
        }
        let start_sec = (cue.start_sec + shift).max(0.0);

        let had_words = !cue.words.is_empty();
        let words: Vec<WordTiming> = cue
            .words
            .iter()
            .filter(|w| w.start_sec.is_finite() && w.end_sec.is_finite())
            .filter_map(|w| {
                let w_end = w.end_sec + shift;
                if w_end <= 0.0 {
                    return None;
                }
                let w_start = (w.start_sec + shift).max(0.0);
                Some(WordTiming {
                    word: w.word.clone(),
                    start_sec: w_start,
                    end_sec: w_end.max(w_start),
                })
            })
            .collect();

        let text = if had_words && words.len() < cue.words.len() && !words.is_empty() {
            words
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            cue.text.clone()
        };

        out.push(SubtitleCue {
            start_sec,
            end_sec: end_sec.max(start_sec),
            text,
            words,
        });
    }
    out
}

async fn ensure_prepared_candidate(
    state: &AppState,
    job: &JobRow,
    candidate_id: &str,
    force_cues: bool,
    prefer_whisper: bool,
) -> Result<CandidateRow, String> {
    let candidate = state
        .repo
        .get_candidate(candidate_id)
        .await
        .map_err(|e| e.to_string())?;
    let project = state
        .repo
        .get_project(&candidate.project_id)
        .await
        .map_err(|e| e.to_string())?;
    let settings = state.repo.get_settings().await.map_err(|e| e.to_string())?;
    let ai_cfg = build_ai_config(&settings);
    let auth = build_cookie_auth(&settings, &state.data_dir);

    let old_slice_origin = candidate.actual_slice_start_sec;
    let mut slice_path_opt: Option<PathBuf> = candidate
        .slice_video_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    let mut actual_slice_start = candidate.actual_slice_start_sec;
    let mut slice_dur_sec = 0.0_f64;
    let mut resliced = false;

    if let (Some(ref p), Some(s0)) = (&slice_path_opt, actual_slice_start) {
        let p_clone = p.clone();
        if let Ok(Ok(info)) =
            tokio::task::spawn_blocking(move || probe_video_stream_info(&p_clone)).await
        {
            slice_dur_sec = info.duration_sec;
            let covers = s0 <= candidate.start_sec + 0.25
                && (s0 + info.duration_sec) >= candidate.end_sec - 0.25;
            if !covers {
                slice_path_opt = None;
            }
        } else {
            slice_path_opt = None;
        }
    } else {
        slice_path_opt = None;
    }

    let slice_path = if let Some(existing_slice) = slice_path_opt {
        existing_slice
    } else {
        emit_stage(state, job, 18, "Slicing candidate video window...").await;
        resliced = true;
        let pad_start = (candidate.start_sec - SLICE_PAD_SEC).max(0.0);
        let pad_end = if project.duration_sec.is_finite() && project.duration_sec > 0.0 {
            (candidate.end_sec + SLICE_PAD_SEC)
                .min(project.duration_sec)
                .max(pad_start + 0.5)
        } else {
            (candidate.end_sec + SLICE_PAD_SEC).max(pad_start + 0.5)
        };

        let slices_dir = state
            .data_dir
            .join("projects")
            .join(&project.id)
            .join("slices");
        let target_slice = slices_dir.join(format!("{}.mp4", candidate.id));
        let url_dl = project.source_url.clone();
        let full_vid = project.source_video_path.as_deref().map(PathBuf::from);
        let target_clone = target_slice.clone();
        let auth_dl = auth.clone();
        let allow_full_fallback =
            project.duration_sec > 0.0 && project.duration_sec <= LONG_VIDEO_THRESHOLD_SEC;

        let created_slice = tokio::task::spawn_blocking(move || {
            download_or_slice_candidate_video_opts(
                &url_dl,
                full_vid.as_deref(),
                pad_start,
                pad_end,
                &target_clone,
                &auth_dl,
                allow_full_fallback,
            )
        })
        .await
        .map_err(|e| format!("slice download task panicked: {e}"))?
        .map_err(|e| e.to_string())?;

        emit_stage(state, job, 45, "Synchronizing slice audio offset...").await;
        let full_audio_opt = project
            .audio_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        let slice_for_sync = created_slice.clone();
        let synced_start = tokio::task::spawn_blocking(move || {
            let dur = probe_video_stream_info(&slice_for_sync)
                .map(|i| i.duration_sec)
                .unwrap_or(pad_end - pad_start);
            let actual = if let Some(full_audio) = full_audio_opt {
                estimate_slice_offset_windowed(&full_audio, &slice_for_sync, pad_start)
            } else {
                pad_start
            };
            (actual, dur)
        })
        .await
        .map_err(|e| format!("slice sync task panicked: {e}"))?;

        actual_slice_start = Some(synced_start.0);
        slice_dur_sec = synced_start.1;
        created_slice
    };

    let slice_str = slice_path.to_string_lossy().into_owned();
    let slice_origin = actual_slice_start.unwrap_or(0.0);

    // Honor `cues_locked` unless explicit `force_cues == true`.
    let mut prepared = if candidate.cues_locked && !force_cues {
        if resliced {
            if let (Some(existing_cues), Some(old_origin), Some(new_origin)) = (
                candidate.subtitle_cues.as_deref(),
                old_slice_origin,
                actual_slice_start,
            ) {
                if (old_origin - new_origin).abs() > 1e-4 {
                    let shifted =
                        shift_locked_cues_for_reslice(existing_cues, old_origin, new_origin);
                    state
                        .repo
                        .update_resliced_locked_cues(
                            &candidate.id,
                            &shifted,
                            &slice_str,
                            actual_slice_start,
                        )
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    state
                        .repo
                        .populate_prepared_cues(
                            &candidate.id,
                            &[],
                            Some(&slice_str),
                            actual_slice_start,
                            false,
                        )
                        .await
                        .map_err(|e| e.to_string())?
                }
            } else {
                state
                    .repo
                    .populate_prepared_cues(
                        &candidate.id,
                        &[],
                        Some(&slice_str),
                        actual_slice_start,
                        false,
                    )
                    .await
                    .map_err(|e| e.to_string())?
            }
        } else {
            candidate
        }
    } else {
        let needs_cue_gen = force_cues || candidate.subtitle_cues.is_none() || resliced;
        if !needs_cue_gen {
            candidate
        } else {
            let slice_end = slice_origin + slice_dur_sec.max(candidate.end_sec - slice_origin);
            let slice_native = if prefer_whisper {
                None
            } else {
                slice_native_transcript(&project, slice_origin, slice_end)
            };
            let use_native_directly = slice_native
                .as_ref()
                .is_some_and(|t| !t.cues.is_empty() && t.has_word_timestamps);

            let mut cues: Vec<SubtitleCue> = Vec::new();
            let mut detected_lang = String::new();

            if use_native_directly {
                emit_stage(state, job, 75, "Menyelaraskan subtitle kata-per-kata...").await;
                let transcript = slice_native.unwrap();
                detected_lang = transcript.language;
                let all_words = collect_regroupable_words(&transcript.cues);
                cues = if !all_words.is_empty() {
                    regroup_words_into_short_cues(&all_words, 4, 0.8)
                } else {
                    normalize_non_overlapping_cues(transcript.cues)
                };
            } else {
                emit_stage(state, job, 58, "Extracting clip audio for word subtitles...").await;
                let clip_audio_ogg = slice_path.with_extension("ogg");
                let slice_clone = slice_path.clone();
                let audio_clone = clip_audio_ogg.clone();
                let has_audio = tokio::task::spawn_blocking(move || {
                    extract_slice_audio_ogg(&slice_clone, &audio_clone)
                })
                .await
                .map_err(|e| format!("slice audio task panicked: {e}"))??;

                if has_audio {
                    emit_stage(
                        state,
                        job,
                        72,
                        if prefer_whisper {
                            "Mentranskrip ulang dengan Whisper AI..."
                        } else {
                            "Transcribing word-level subtitles..."
                        },
                    )
                    .await;
                    let transcript = match transcribe_audio_tiered(
                        slice_native,
                        &clip_audio_ogg,
                        true,
                        &ai_cfg,
                    )
                    .await
                    {
                        Ok(t) => t,
                        Err(AiError::MissingCredentials) if prefer_whisper => {
                            let _ = tokio::fs::remove_file(&clip_audio_ogg).await;
                            return Err(
                                "Whisper AI belum dikonfigurasi. Isi Groq/OpenAI API Key atau path whisper-cli lokal di menu Pengaturan."
                                    .to_string(),
                            );
                        }
                        Err(AiError::MissingCredentials) => TranscriptResult {
                            language: String::new(),
                            has_word_timestamps: false,
                            cues: Vec::new(),
                        },
                        Err(err) => {
                            let _ = tokio::fs::remove_file(&clip_audio_ogg).await;
                            return Err(err.to_string());
                        }
                    };
                    let _ = tokio::fs::remove_file(&clip_audio_ogg).await;

                    detected_lang = transcript.language;
                    let all_words = collect_regroupable_words(&transcript.cues);
                    cues = if !all_words.is_empty() {
                        regroup_words_into_short_cues(&all_words, 4, 0.8)
                    } else {
                        normalize_non_overlapping_cues(transcript.cues)
                    };
                }
            }

            if let Some(target_lang) = project
                .translate_lang
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let same_lang = !detected_lang.is_empty()
                    && base_lang(&detected_lang) == base_lang(target_lang);
                if !cues.is_empty() && !same_lang {
                    emit_stage(state, job, 86, "Translating subtitles...").await;
                    match translate_cues_preserving_timing(&cues, target_lang, &ai_cfg).await {
                        Ok(translated) => cues = translated,
                        Err(AiError::MissingCredentials) => {}
                        Err(err) => return Err(err.to_string()),
                    }
                }
            }

            state
                .repo
                .populate_prepared_cues(
                    &candidate.id,
                    &cues,
                    Some(&slice_str),
                    actual_slice_start,
                    force_cues,
                )
                .await
                .map_err(|e| e.to_string())?
        }
    };

    if resliced || prepared.framing_analysis.is_none() {
        emit_stage(state, job, 90, "Menganalisis wajah & framing 9:16 (YuNet)...").await;
        let slice_for_yunet = slice_path.clone();
        let models_dir = state.models_dir.clone();
        match tokio::task::spawn_blocking(move || {
            analyze_slice_framing(&slice_for_yunet, &models_dir)
        })
        .await
        {
            Ok(Ok(analysis)) => {
                prepared = state
                    .repo
                    .update_candidate_framing_analysis(&prepared.id, Some(&analysis))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    "YuNet framing analysis skipped for candidate {}: {err}",
                    prepared.id
                );
            }
            Err(err) => {
                tracing::warn!(
                    "YuNet framing analysis task panicked for candidate {}: {err}",
                    prepared.id
                );
            }
        }
    }

    Ok(prepared)
}

async fn run_prepare_job(state: &AppState, job: &JobRow) -> Result<String, String> {
    let cand_id = job
        .candidate_id
        .as_deref()
        .ok_or_else(|| "prepare job missing candidate_id".to_string())?;
    let stage = job.stage_msg.trim();
    let prefer_whisper = stage.eq_ignore_ascii_case("force_whisper");
    let force = prefer_whisper || stage.eq_ignore_ascii_case("force");
    let cand = ensure_prepared_candidate(state, job, cand_id, force, prefer_whisper).await?;
    let cue_count = cand.subtitle_cues.as_ref().map_or(0, Vec::len);
    Ok(format!("Prepared candidate slice ({cue_count} cues)"))
}

/// Shifts slice-relative subtitle cues to a `0.0`-based clip timeline bounded by `[rel_start, rel_end]`.
pub fn shift_cues_to_clip_timeline(
    cues: &[SubtitleCue],
    rel_start: f64,
    rel_end: f64,
) -> Vec<SubtitleCue> {
    let start_bound = if rel_start.is_finite() {
        rel_start.max(0.0)
    } else {
        0.0
    };
    let end_bound = if rel_end.is_finite() {
        rel_end.max(start_bound)
    } else {
        start_bound
    };
    if end_bound <= start_bound {
        return Vec::new();
    }

    let mut out = Vec::new();
    for cue in cues {
        if !cue.start_sec.is_finite() || !cue.end_sec.is_finite() {
            continue;
        }
        if cue.end_sec <= start_bound || cue.start_sec >= end_bound {
            continue;
        }

        if !cue.words.is_empty() {
            let words: Vec<WordTiming> = cue
                .words
                .iter()
                .filter(|w| {
                    w.start_sec.is_finite()
                        && w.end_sec.is_finite()
                        && w.end_sec > start_bound
                        && w.start_sec < end_bound
                })
                .filter_map(|w| {
                    let ws = (w.start_sec.max(start_bound) - start_bound).max(0.0);
                    let we = (w.end_sec.min(end_bound) - start_bound).max(ws);
                    let word = w.word.trim();
                    if word.is_empty() || we <= ws + 1e-4 {
                        None
                    } else {
                        Some(WordTiming {
                            word: word.to_string(),
                            start_sec: ws,
                            end_sec: we,
                        })
                    }
                })
                .collect();

            if words.is_empty() {
                continue;
            }
            let c_start = words.first().map(|w| w.start_sec).unwrap_or(0.0);
            let c_end = words
                .iter()
                .map(|w| w.end_sec)
                .fold(c_start, f64::max);
            let text = words
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            out.push(SubtitleCue {
                start_sec: c_start,
                end_sec: c_end,
                text,
                words,
            });
        } else {
            let c_start = (cue.start_sec.max(start_bound) - start_bound).max(0.0);
            let c_end = (cue.end_sec.min(end_bound) - start_bound).max(c_start);
            let text = cue.text.trim();
            if text.is_empty() || c_end <= c_start + 1e-4 {
                continue;
            }
            out.push(SubtitleCue {
                start_sec: c_start,
                end_sec: c_end,
                text: text.to_string(),
                words: Vec::new(),
            });
        }
    }

    out
}

async fn run_render_job(state: &AppState, job: &JobRow) -> Result<String, String> {
    let cand_id = job
        .candidate_id
        .as_deref()
        .ok_or_else(|| "render job missing candidate_id".to_string())?;

    state
        .repo
        .update_candidate_status(cand_id, CandidateStatus::Rendering)
        .await
        .map_err(|e| e.to_string())?;
    state
        .repo
        .update_project_status(&job.project_id, ProjectStatus::Rendering, None)
        .await
        .map_err(|e| e.to_string())?;

    emit_stage(state, job, 10, "Ensuring candidate slice & cues...").await;
    let candidate = ensure_prepared_candidate(state, job, cand_id, false, false).await?;
    let project = state
        .repo
        .get_project(&candidate.project_id)
        .await
        .map_err(|e| e.to_string())?;
    let settings = state.repo.get_settings().await.map_err(|e| e.to_string())?;

    let slice_path = candidate
        .slice_video_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or_else(|| "prepared slice video missing for render".to_string())?;

    let slice_origin = candidate.actual_slice_start_sec.unwrap_or(0.0);
    let rel_start = (candidate.start_sec - slice_origin).max(0.0);
    let rel_end = (candidate.end_sec - slice_origin).max(rel_start + 0.05);

    let clip_cues = shift_cues_to_clip_timeline(
        candidate.subtitle_cues.as_deref().unwrap_or(&[]),
        rel_start,
        rel_end,
    );

    let watermark = settings
        .get("watermark_text")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let show_credit = settings
        .get("show_source_credit")
        .map(|v| v != "false" && v != "0")
        .unwrap_or(true);
    let source_credit = if show_credit && !project.channel_name.trim().is_empty() {
        Some(format!("Sumber: {}", project.channel_name.trim()))
    } else {
        None
    };

    let hook_banner = if candidate.hook_banner.trim().is_empty() {
        None
    } else {
        Some(candidate.hook_banner.trim().to_string())
    };

    let overlay_spec = AssOverlaySpec {
        hook_banner,
        watermark,
        source_credit,
        font_name: "Plus Jakarta Sans ExtraBold".to_string(),
    };

    let preferred_encoder = resolve_encoder_backend(state, &settings).await;

    let clip_uuid = Uuid::new_v4().to_string();
    let clips_dir = state.data_dir.join("clips");
    tokio::fs::create_dir_all(&clips_dir)
        .await
        .map_err(|e| format!("failed to create clips dir: {e}"))?;
    let output_mp4 = clips_dir.join(format!("{clip_uuid}.mp4"));
    let job_dir = state.data_dir.join("work").join(&job.id);

    emit_stage(state, job, 45, "Tracking framing & rendering 1080x1920 MP4...").await;
    let render_req = RenderClipRequest {
        source_video: slice_path,
        trim_start_sec: rel_start,
        trim_end_sec: rel_end,
        output_mp4: output_mp4.clone(),
        job_dir: job_dir.clone(),
        fonts_src_dir: state.fonts_dir.clone(),
        models_dir: state.models_dir.clone(),
        requested_layout: candidate.suggested_layout,
        manual_facecam: candidate.facecam_rect,
        slice_framing: candidate.framing_analysis.clone(),
        cues: clip_cues,
        overlay_spec,
        preferred_encoder,
    };

    let render_res = tokio::task::spawn_blocking(move || render_vertical_clip(render_req))
        .await
        .map_err(|e| format!("render task panicked: {e}"))?;
    let _ = tokio::fs::remove_dir_all(&job_dir).await;
    let render_out = render_res.map_err(|e| e.to_string())?;

    emit_stage(state, job, 92, "Finalizing clip record...").await;
    let clip = state
        .repo
        .insert_clip(CreateClip {
            candidate_id: candidate.id.clone(),
            project_id: project.id.clone(),
            output_mp4_path: render_out.output_mp4.to_string_lossy().into_owned(),
            duration_sec: render_out.duration_sec,
            layout_used: render_out.layout_used,
            file_size_bytes: i64::try_from(render_out.file_size_bytes).unwrap_or(i64::MAX),
            render_ms: i64::try_from(render_out.render_ms).unwrap_or(i64::MAX),
        })
        .await
        .map_err(|e| e.to_string())?;

    state
        .repo
        .update_candidate_status(&candidate.id, CandidateStatus::Rendered)
        .await
        .map_err(|e| e.to_string())?;

    let jobs = state
        .repo
        .list_jobs_for_project(&project.id)
        .await
        .map_err(|e| e.to_string())?;
    if !has_other_active_render_job(&jobs, &job.id) {
        state
            .repo
            .update_project_status(&project.id, ProjectStatus::Done, None)
            .await
            .map_err(|e| e.to_string())?;
    }

    // Automatically chain any queued TikTok uploads waiting for this candidate's render.
    if let Ok(waiting_uploads) = state
        .repo
        .list_queued_render_uploads_for_candidate(&candidate.id)
        .await
    {
        for up in waiting_uploads {
            let _ = state
                .repo
                .update_social_upload(
                    &up.id,
                    SocialUploadUpdate {
                        clip_id: Some(clip.id.clone()),
                        status: Some(SocialUploadStatus::Initializing),
                        progress_pct: Some(5),
                        stage_msg: Some("Render selesai, memulai upload ke TikTok...".to_string()),
                        clear_error: true,
                        ..Default::default()
                    },
                )
                .await;
            crate::tiktok::spawn_tiktok_upload_task(state.clone(), up.id);
        }
    }

    Ok(format!("Rendered clip {}", clip.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_cues_to_clip_timeline_clips_and_offsets_to_zero() {
        let cues = vec![
            SubtitleCue {
                start_sec: 8.0,
                end_sec: 10.0,
                text: "before clip".into(),
                words: vec![],
            },
            SubtitleCue {
                start_sec: 14.0,
                end_sec: 17.0,
                text: "cut across start".into(),
                words: vec![
                    WordTiming {
                        word: "cut".into(),
                        start_sec: 14.0,
                        end_sec: 14.8,
                    },
                    WordTiming {
                        word: "across".into(),
                        start_sec: 15.2,
                        end_sec: 15.9,
                    },
                    WordTiming {
                        word: "start".into(),
                        start_sec: 16.0,
                        end_sec: 17.0,
                    },
                ],
            },
            SubtitleCue {
                start_sec: 20.0,
                end_sec: 22.0,
                text: "inside".into(),
                words: vec![],
            },
            SubtitleCue {
                start_sec: 46.0,
                end_sec: 48.0,
                text: "after clip".into(),
                words: vec![],
            },
        ];

        let shifted = shift_cues_to_clip_timeline(&cues, 15.0, 45.0);
        assert_eq!(shifted.len(), 2);
        assert_eq!(shifted[0].text, "across start");
        assert!((shifted[0].start_sec - 0.2).abs() < 1e-6);
        assert!((shifted[0].end_sec - 2.0).abs() < 1e-6);
        assert_eq!(shifted[0].words.len(), 2);
        assert!((shifted[0].words[0].start_sec - 0.2).abs() < 1e-6);
        assert_eq!(shifted[1].text, "inside");
        assert!((shifted[1].start_sec - 5.0).abs() < 1e-6);
        assert!((shifted[1].end_sec - 7.0).abs() < 1e-6);
    }

    #[test]
    fn shift_locked_cues_for_reslice_shifts_clamps_and_drops_expired_cues() {
        let cues = vec![
            SubtitleCue {
                start_sec: 1.0,
                end_sec: 4.0,
                text: "completely before new origin".into(),
                words: vec![WordTiming {
                    word: "completely".into(),
                    start_sec: 1.0,
                    end_sec: 4.0,
                }],
            },
            SubtitleCue {
                start_sec: 8.0,
                end_sec: 13.0,
                text: "before and inside".into(),
                words: vec![
                    WordTiming {
                        word: "before".into(),
                        start_sec: 8.0,
                        end_sec: 9.5,
                    },
                    WordTiming {
                        word: "and".into(),
                        start_sec: 9.5,
                        end_sec: 11.0,
                    },
                    WordTiming {
                        word: "inside".into(),
                        start_sec: 11.0,
                        end_sec: 13.0,
                    },
                ],
            },
            SubtitleCue {
                start_sec: 15.0,
                end_sec: 18.0,
                text: "fully preserved".into(),
                words: vec![
                    WordTiming {
                        word: "fully".into(),
                        start_sec: 15.0,
                        end_sec: 16.5,
                    },
                    WordTiming {
                        word: "preserved".into(),
                        start_sec: 16.5,
                        end_sec: 18.0,
                    },
                ],
            },
        ];

        // old_origin = 20.0, new_origin = 30.0 -> shift = -10.0
        let shifted_neg = shift_locked_cues_for_reslice(&cues, 20.0, 30.0);
        assert_eq!(shifted_neg.len(), 2);
        assert!((shifted_neg[0].start_sec - 0.0).abs() < 1e-9);
        assert!((shifted_neg[0].end_sec - 3.0).abs() < 1e-9);
        assert_eq!(shifted_neg[0].text, "and inside");
        assert_eq!(shifted_neg[0].words.len(), 2);
        assert!((shifted_neg[0].words[0].start_sec - 0.0).abs() < 1e-9);
        assert!((shifted_neg[0].words[0].end_sec - 1.0).abs() < 1e-9);
        assert!((shifted_neg[1].start_sec - 5.0).abs() < 1e-9);
        assert!((shifted_neg[1].end_sec - 8.0).abs() < 1e-9);
        assert_eq!(shifted_neg[1].text, "fully preserved");
        assert!((shifted_neg[1].words[0].start_sec - 5.0).abs() < 1e-9);
        assert!((shifted_neg[1].words[1].end_sec - 8.0).abs() < 1e-9);

        // old_origin = 30.0, new_origin = 25.0 -> shift = +5.0
        let shifted_pos = shift_locked_cues_for_reslice(&cues, 30.0, 25.0);
        assert_eq!(shifted_pos.len(), 3);
        assert!((shifted_pos[0].start_sec - 6.0).abs() < 1e-9);
        assert!((shifted_pos[0].end_sec - 9.0).abs() < 1e-9);
        assert!((shifted_pos[0].words[0].start_sec - 6.0).abs() < 1e-9);

        // Tiny diff <= 1e-4 -> unchanged
        let unchanged = shift_locked_cues_for_reslice(&cues, 10.0, 10.00001);
        assert_eq!(unchanged, cues);
    }

    #[test]
    fn slice_native_transcript_drops_pre_slice_words_and_eliminates_overlaps() {
        let transcript = TranscriptResult {
            language: "id".into(),
            has_word_timestamps: true,
            cues: vec![
                SubtitleCue {
                    start_sec: 6251.04,
                    end_sec: 6256.119,
                    text: "apa sih? [tertawa]".into(),
                    words: vec![
                        WordTiming {
                            word: "apa".into(),
                            start_sec: 6251.04,
                            end_sec: 6251.28,
                        },
                        WordTiming {
                            word: "sih?".into(),
                            start_sec: 6251.28,
                            end_sec: 6251.391,
                        },
                        WordTiming {
                            word: "[tertawa]".into(),
                            start_sec: 6251.391,
                            end_sec: 6256.119,
                        },
                    ],
                },
                SubtitleCue {
                    start_sec: 6252.52,
                    end_sec: 6258.28,
                    text: "Apa sih jadi".into(),
                    words: vec![
                        WordTiming {
                            word: "Apa".into(),
                            start_sec: 6252.52,
                            end_sec: 6252.76,
                        },
                        WordTiming {
                            word: "sih".into(),
                            start_sec: 6252.76,
                            end_sec: 6253.04,
                        },
                        WordTiming {
                            word: "jadi".into(),
                            start_sec: 6254.28,
                            end_sec: 6258.28,
                        },
                    ],
                },
                SubtitleCue {
                    start_sec: 6256.119,
                    end_sec: 6259.0,
                    text: "kita bakal".into(),
                    words: vec![
                        WordTiming {
                            word: "kita".into(),
                            start_sec: 6256.119,
                            end_sec: 6256.32,
                        },
                        WordTiming {
                            word: "bakal".into(),
                            start_sec: 6256.32,
                            end_sec: 6256.60,
                        },
                    ],
                },
            ],
        };

        let project = ProjectRow {
            id: "p1".into(),
            source_url: "https://youtu.be/test".into(),
            platform: "youtube".into(),
            channel_id: None,
            channel_name: "Tester".into(),
            title: "Test".into(),
            duration_sec: 10_000.0,
            category: "gaming".into(),
            status: ProjectStatus::AwaitingReview,
            auto_render_top_n: 0,
            translate_lang: None,
            default_layout: LayoutMode::Auto,
            source_video_path: None,
            audio_path: None,
            transcript_json: Some(serde_json::to_string(&transcript).unwrap()),
            error_msg: None,
            created_at: "2026-12-07T00:00:00Z".into(),
        };

        let sliced = slice_native_transcript(&project, 6252.599, 6265.0)
            .expect("expected sliced transcript");
        let words: Vec<&WordTiming> = sliced.cues.iter().flat_map(|c| c.words.iter()).collect();
        assert!(
            !words.iter().any(|w| w.word == "[tertawa]"),
            "word starting 1.2s before slice_start must not leak into slice: {words:?}"
        );
        let jadi = words.iter().find(|w| w.word == "jadi").expect("word 'jadi'");
        assert!(
            jadi.end_sec < 2.6,
            "legacy bloated end_sec for 'jadi' must be capped naturally, got {}",
            jadi.end_sec
        );
        for pair in sliced.cues.windows(2) {
            assert!(
                pair[0].end_sec <= pair[1].start_sec + 1e-9,
                "sliced cues must not overlap: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn collect_regroupable_words_preserves_wordless_cues_in_mixed_transcripts() {
        let mixed = vec![
            SubtitleCue {
                start_sec: 0.0,
                end_sec: 1.0,
                text: "Halo semua".into(),
                words: vec![
                    WordTiming {
                        word: "Halo".into(),
                        start_sec: 0.0,
                        end_sec: 0.4,
                    },
                    WordTiming {
                        word: "semua".into(),
                        start_sec: 0.4,
                        end_sec: 1.0,
                    },
                ],
            },
            SubtitleCue {
                start_sec: 1.2,
                end_sec: 2.4,
                text: "Baris tanpa offset".into(),
                words: vec![],
            },
        ];

        let words = collect_regroupable_words(&mixed);
        let joined: Vec<&str> = words.iter().map(|w| w.word.as_str()).collect();
        assert_eq!(joined, vec!["Halo", "semua", "Baris", "tanpa", "offset"]);
        assert!((words[2].start_sec - 1.2).abs() < 1e-6);
        assert!((words[4].end_sec - 2.4).abs() < 1e-6);
    }
}
