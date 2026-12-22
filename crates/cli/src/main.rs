use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use clipper_api::{build_router, spawn_worker, AppState, ProgressEvent};
use clipper_core::types::LayoutMode;
use clipper_db::{CreateProject, DbPool, JobStatus, JobType, ProjectStatus};
use tokio::net::TcpListener;
use tokio::sync::broadcast::error::RecvError;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "clipper", version, about = "Auto Video Clipper Studio")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliLayout {
    Auto,
    Face,
    Split,
    Blur,
    #[value(alias = "passthrough_vertical")]
    PassthroughVertical,
}

impl From<CliLayout> for LayoutMode {
    fn from(value: CliLayout) -> Self {
        match value {
            CliLayout::Auto => LayoutMode::Auto,
            CliLayout::Face => LayoutMode::Face,
            CliLayout::Split => LayoutMode::Split,
            CliLayout::Blur => LayoutMode::Blur,
            CliLayout::PassthroughVertical => LayoutMode::PassthroughVertical,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the Studio REST + SSE server and single-concurrency worker.
    Serve {
        /// Port to listen on (defaults to CLIPPER_PORT or 3000).
        #[arg(long)]
        port: Option<u16>,
        /// Open http://localhost:<port> in the default browser after binding.
        #[arg(long)]
        open: bool,
        /// Directory for SQLite DB, intermediate slices, and rendered clips.
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Process a video URL headlessly and render top clips to MP4.
    Run {
        /// Source video/VOD URL (YouTube, Twitch, Kick, TikTok, Instagram, X).
        url: String,
        /// Automatically render the top N discovered candidates.
        #[arg(long, default_value_t = 3)]
        auto_top: u32,
        /// Optional target subtitle translation language (e.g., "id").
        #[arg(long)]
        translate: Option<String>,
        /// Default framing layout mode.
        #[arg(long, value_enum, default_value_t = CliLayout::Auto)]
        layout: CliLayout,
        /// Content category for channel/category feedback learning.
        #[arg(long)]
        category: Option<String>,
        /// Directory for SQLite DB, intermediate slices, and rendered clips.
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
}

fn resolve_data_dir(cli_opt: Option<PathBuf>) -> PathBuf {
    if let Some(p) = cli_opt {
        return p;
    }
    if let Ok(env_dir) = std::env::var("CLIPPER_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from("data")
}

fn resolve_asset_dir(env_key: &str, rel_path: &str) -> PathBuf {
    if let Ok(val) = std::env::var(env_key) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cand = cwd.join(rel_path);
        if cand.exists() {
            return cand;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let cand = exe_dir.join(rel_path);
            if cand.exists() {
                return cand;
            }
        }
    }
    let workspace_cand = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel_path);
    if workspace_cand.exists() {
        return workspace_cand;
    }
    PathBuf::from(rel_path)
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let res = Command::new("cmd").args(["/C", "start", "", url]).spawn();
    #[cfg(target_os = "macos")]
    let res = Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let res = Command::new("xdg-open").arg(url).spawn();

    if let Err(err) = res {
        tracing::warn!("failed to launch browser for `{url}`: {err}");
    }
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");
}

fn print_progress_event(ev: &ProgressEvent) {
    let cand_tag = ev
        .candidate_id
        .as_deref()
        .map(|id| format!(" ({})", &id[..id.len().min(8)]))
        .unwrap_or_default();
    if let Some(err) = &ev.error_msg {
        eprintln!(
            "[{}{cand_tag}] {} {}% - {}: {}",
            ev.job_type, ev.status, ev.progress_pct, ev.stage_msg, err
        );
    } else {
        println!(
            "[{}{cand_tag}] {} {}% - {}",
            ev.job_type, ev.status, ev.progress_pct, ev.stage_msg
        );
    }
}

async fn init_state(data_dir: PathBuf) -> Result<(DbPool, AppState)> {
    tokio::fs::create_dir_all(&data_dir)
        .await
        .with_context(|| format!("failed to create data directory {}", data_dir.display()))?;

    let db_path = data_dir.join("clipper.db");
    let pool = DbPool::connect_file(&db_path)
        .await
        .with_context(|| format!("failed to connect SQLite database {}", db_path.display()))?;
    let repo = pool.repo();

    let models_dir = resolve_asset_dir("CLIPPER_MODELS_DIR", "models");
    let fonts_dir = resolve_asset_dir("CLIPPER_FONTS_DIR", "assets/fonts");
    let web_dist_dir = resolve_asset_dir("CLIPPER_WEB_DIR", "web/dist");

    let state = AppState::new(repo, data_dir, models_dir, fonts_dir, web_dist_dir);
    Ok((pool, state))
}

async fn cmd_serve(port: Option<u16>, open: bool, data_dir: Option<PathBuf>) -> Result<()> {
    let data_dir = resolve_data_dir(data_dir);
    let port = port
        .or_else(|| {
            std::env::var("CLIPPER_PORT")
                .ok()
                .and_then(|s| s.trim().parse::<u16>().ok())
        })
        .unwrap_or(3000);

    let (pool, state) = init_state(data_dir.clone()).await?;
    let worker_handle = spawn_worker(state.clone());
    let router = build_router(state);

    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("failed to bind 127.0.0.1:{port}"))?;
    let bound_port = listener.local_addr()?.port();
    let url = format!("http://localhost:{bound_port}");
    println!("Auto Video Clipper Studio listening on {url}");
    println!("Data directory: {}", data_dir.display());

    if open {
        open_browser(&url);
    }

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server error")?;

    worker_handle.abort();
    pool.close().await;
    Ok(())
}

async fn cmd_run(
    url: String,
    auto_top: u32,
    translate: Option<String>,
    layout: CliLayout,
    category: Option<String>,
    data_dir: Option<PathBuf>,
) -> Result<()> {
    let trimmed_url = url.trim();
    if trimmed_url.is_empty() {
        bail!("source URL must not be empty");
    }

    let data_dir = resolve_data_dir(data_dir);
    let (pool, state) = init_state(data_dir).await?;
    let mut rx = state.events_tx.subscribe();
    let worker_handle = spawn_worker(state.clone());

    let translate_lang = translate
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let project = state
        .repo
        .create_project(CreateProject {
            source_url: trimmed_url.to_string(),
            platform: "unknown".to_string(),
            channel_id: None,
            channel_name: None,
            title: None,
            duration_sec: None,
            category,
            auto_render_top_n: auto_top,
            translate_lang,
            default_layout: layout.into(),
        })
        .await?;

    let discover_job = state
        .repo
        .enqueue_job(&project.id, None, JobType::Discover)
        .await?;
    println!("Created project {} (job {})", project.id, discover_job.id);
    state.notify_worker();

    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(ev) if ev.project_id == project.id => print_progress_event(&ev),
                    Ok(_) => {}
                    Err(RecvError::Lagged(n)) => {
                        tracing::debug!("cli event stream skipped {n} lagged events");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                let proj = state.repo.get_project(&project.id).await?;
                let jobs = state.repo.list_jobs_for_project(&project.id).await?;
                let any_active = jobs
                    .iter()
                    .any(|j| matches!(j.status, JobStatus::Queued | JobStatus::Running));
                let terminal_proj = matches!(
                    proj.status,
                    ProjectStatus::Done | ProjectStatus::AwaitingReview | ProjectStatus::Failed
                );
                if terminal_proj && !any_active {
                    break;
                }
            }
        }
    }

    while let Ok(ev) = rx.try_recv() {
        if ev.project_id == project.id {
            print_progress_event(&ev);
        }
    }

    let final_project = state.repo.get_project(&project.id).await?;
    let candidates = state.repo.list_candidates_for_project(&project.id).await?;
    let clips = state.repo.list_clips_for_project(&project.id).await?;
    let jobs = state.repo.list_jobs_for_project(&project.id).await?;

    worker_handle.abort();
    pool.close().await;

    if final_project.status == ProjectStatus::Failed {
        bail!(
            "project {} failed: {}",
            final_project.id,
            final_project
                .error_msg
                .unwrap_or_else(|| "unknown error".to_string())
        );
    }

    println!("\nProject: {} ({})", final_project.title, final_project.platform);
    println!("Candidates discovered: {}", candidates.len());
    for cand in &candidates {
        println!(
            "  #{} [{:.1}s - {:.1}s] score={:.2} layout={} status={} | {}",
            cand.rank,
            cand.start_sec,
            cand.end_sec,
            cand.final_score,
            cand.suggested_layout_label(),
            cand.status,
            cand.social_title
        );
    }

    if !clips.is_empty() {
        println!("\nRendered MP4 clips ({}):", clips.len());
        for clip in &clips {
            println!(
                "  - {} ({:.1}s, {} bytes)",
                clip.output_mp4_path, clip.duration_sec, clip.file_size_bytes
            );
        }
    } else if auto_top > 0 {
        let failed_msgs: Vec<String> = jobs
            .iter()
            .filter(|j| j.status == JobStatus::Failed)
            .filter_map(|j| j.error_msg.clone())
            .collect();
        if !failed_msgs.is_empty() {
            bail!("all render jobs failed: {}", failed_msgs.join("; "));
        }
    }

    Ok(())
}

trait LayoutLabelExt {
    fn suggested_layout_label(&self) -> &'static str;
}

impl LayoutLabelExt for clipper_db::CandidateRow {
    fn suggested_layout_label(&self) -> &'static str {
        match self.suggested_layout {
            LayoutMode::Auto => "auto",
            LayoutMode::Face => "face",
            LayoutMode::Split => "split",
            LayoutMode::Blur => "blur",
            LayoutMode::PassthroughVertical => "passthrough_vertical",
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Serve {
            port,
            open,
            data_dir,
        } => cmd_serve(port, open, data_dir).await,
        Commands::Run {
            url,
            auto_top,
            translate,
            layout,
            category,
            data_dir,
        } => cmd_run(url, auto_top, translate, layout, category, data_dir).await,
    }
}
