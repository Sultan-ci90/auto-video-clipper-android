use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error as StdError;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::str::FromStr;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use clipper_core::feedback::update_weights_on_feedback;
use clipper_core::types::{
    CandidateDraft, ChannelWeights, FeedbackExample, NormalizedRect, SignalScores,
    SliceFramingAnalysis, SubtitleCue,
};
use sqlx::migrate::{Migration, MigrationSource, MigrationType, Migrator};
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow, SqliteSynchronous,
};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use uuid::Uuid;

use crate::models::{
    layout_from_str, layout_to_str, CandidateRow, CandidateStatus, CandidateStudioPatch,
    ChannelProfileRow, ClipRow, CreateClip, CreateProject, CreateSocialUpload, DbError,
    FeedbackAction, JobRow, JobStatus, JobType, ProjectDiscoveryUpdate, ProjectRow, ProjectStatus,
    RecordFeedback, Result, SocialAccountRow, SocialUploadRow, SocialUploadStatus,
    SocialUploadUpdate, TikTokPublishMode, UpsertSocialAccount,
};

const BUSY_TIMEOUT_MS: u64 = 5_000;
const FILE_POOL_MAX_CONNECTIONS: u32 = 5;

#[derive(Debug)]
struct EmbeddedMigrations;

impl<'s> MigrationSource<'s> for EmbeddedMigrations {
    fn resolve(
        self,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = std::result::Result<Vec<Migration>, Box<dyn StdError + Send + Sync>>,
                > + Send
                + 's,
        >,
    > {
        Box::pin(async move {
            Ok(vec![
                Migration::new(
                    1,
                    Cow::Borrowed("init"),
                    MigrationType::Simple,
                    Cow::Borrowed(include_str!("../../../migrations/0001_init.sql")),
                    false,
                ),
                Migration::new(
                    2,
                    Cow::Borrowed("framing_plan"),
                    MigrationType::Simple,
                    Cow::Borrowed(include_str!("../../../migrations/0002_framing_plan.sql")),
                    false,
                ),
                Migration::new(
                    3,
                    Cow::Borrowed("tiktok_publishing"),
                    MigrationType::Simple,
                    Cow::Borrowed(include_str!("../../../migrations/0003_tiktok_publishing.sql")),
                    false,
                ),
            ])
        })
    }
}

async fn run_embedded_migrations(pool: &SqlitePool) -> Result<()> {
    let migrator = Migrator::new(EmbeddedMigrations).await?;
    migrator.run(pool).await?;
    Ok(())
}

fn now_utc_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn normalize_optional_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn normalize_category(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "general".to_string()
    } else {
        trimmed.to_lowercase()
    }
}

fn channel_profile_key(channel_id: &str) -> String {
    format!("channel:{channel_id}")
}

fn category_profile_key(category: &str) -> String {
    format!("category:{}", normalize_category(category))
}

fn validate_finite_nonneg(value: f64, field: &str) -> Result<f64> {
    if !value.is_finite() || value < 0.0 {
        return Err(DbError::InvalidInput(format!(
            "{field} must be finite and >= 0 (got {value})"
        )));
    }
    Ok(value)
}

fn validate_rect(rect: &NormalizedRect) -> Result<()> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.w.is_finite()
        || !rect.h.is_finite()
        || rect.w <= 0.0
        || rect.h <= 0.0
    {
        return Err(DbError::InvalidInput(
            "facecam_rect must have finite coordinates and positive dimensions".to_string(),
        ));
    }
    Ok(())
}

fn row_to_project(row: &SqliteRow) -> Result<ProjectRow> {
    let status_str: String = row.try_get("status")?;
    let layout_str: String = row.try_get("default_layout")?;

    Ok(ProjectRow {
        id: row.try_get("id")?,
        source_url: row.try_get("source_url")?,
        platform: row.try_get("platform")?,
        channel_id: row.try_get("channel_id")?,
        channel_name: row.try_get("channel_name")?,
        title: row.try_get("title")?,
        duration_sec: row.try_get("duration_sec")?,
        category: row.try_get("category")?,
        status: ProjectStatus::from_str(&status_str)?,
        auto_render_top_n: row.try_get("auto_render_top_n")?,
        translate_lang: row.try_get("translate_lang")?,
        default_layout: layout_from_str(&layout_str)?,
        source_video_path: row.try_get("source_video_path")?,
        audio_path: row.try_get("audio_path")?,
        transcript_json: row.try_get("transcript_json")?,
        error_msg: row.try_get("error_msg")?,
        created_at: row.try_get("created_at")?,
    })
}

fn row_to_candidate(row: &SqliteRow) -> Result<CandidateRow> {
    let hashtags_raw: String = row.try_get("hashtags_json")?;
    let layout_str: String = row.try_get("suggested_layout")?;
    let facecam_raw: Option<String> = row.try_get("facecam_rect_json")?;
    let framing_raw: Option<String> = row.try_get("framing_plan_json")?;
    let cues_raw: Option<String> = row.try_get("subtitle_cues_json")?;
    let cues_locked_int: i64 = row.try_get("cues_locked")?;
    let status_str: String = row.try_get("status")?;

    let hashtags: Vec<String> = serde_json::from_str(&hashtags_raw)?;
    let facecam_rect: Option<NormalizedRect> =
        facecam_raw.as_deref().map(serde_json::from_str).transpose()?;
    let framing_analysis: Option<SliceFramingAnalysis> = framing_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    let subtitle_cues: Option<Vec<SubtitleCue>> =
        cues_raw.as_deref().map(serde_json::from_str).transpose()?;

    Ok(CandidateRow {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        rank: row.try_get("rank")?,
        start_sec: row.try_get("start_sec")?,
        end_sec: row.try_get("end_sec")?,
        final_score: row.try_get("final_score")?,
        llm_score: row.try_get("llm_score")?,
        audio_score: row.try_get("audio_score")?,
        chat_score: row.try_get("chat_score")?,
        reason: row.try_get("reason")?,
        hook_banner: row.try_get("hook_banner")?,
        social_title: row.try_get("social_title")?,
        social_caption: row.try_get("social_caption")?,
        hashtags,
        suggested_layout: layout_from_str(&layout_str)?,
        facecam_rect,
        framing_analysis,
        subtitle_cues,
        cues_locked: cues_locked_int != 0,
        status: CandidateStatus::from_str(&status_str)?,
        slice_video_path: row.try_get("slice_video_path")?,
        actual_slice_start_sec: row.try_get("actual_slice_start_sec")?,
        created_at: row.try_get("created_at")?,
    })
}

fn row_to_clip(row: &SqliteRow) -> Result<ClipRow> {
    let layout_str: String = row.try_get("layout_used")?;

    Ok(ClipRow {
        id: row.try_get("id")?,
        candidate_id: row.try_get("candidate_id")?,
        project_id: row.try_get("project_id")?,
        output_mp4_path: row.try_get("output_mp4_path")?,
        duration_sec: row.try_get("duration_sec")?,
        layout_used: layout_from_str(&layout_str)?,
        file_size_bytes: row.try_get("file_size_bytes")?,
        render_ms: row.try_get("render_ms")?,
        created_at: row.try_get("created_at")?,
    })
}

fn row_to_job(row: &SqliteRow) -> Result<JobRow> {
    let job_type_str: String = row.try_get("job_type")?;
    let status_str: String = row.try_get("status")?;

    Ok(JobRow {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        candidate_id: row.try_get("candidate_id")?,
        job_type: JobType::from_str(&job_type_str)?,
        status: JobStatus::from_str(&status_str)?,
        progress_pct: row.try_get("progress_pct")?,
        stage_msg: row.try_get("stage_msg")?,
        attempts: row.try_get("attempts")?,
        error_msg: row.try_get("error_msg")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn row_to_channel_profile(row: &SqliteRow) -> Result<ChannelProfileRow> {
    let sample_count_raw: i64 = row.try_get("sample_count")?;

    Ok(ChannelProfileRow {
        profile_key: row.try_get("profile_key")?,
        w_llm: row.try_get("w_llm")?,
        w_audio: row.try_get("w_audio")?,
        w_chat: row.try_get("w_chat")?,
        mean_start_delta: row.try_get("mean_start_delta")?,
        mean_end_delta: row.try_get("mean_end_delta")?,
        sample_count: u32::try_from(sample_count_raw.max(0)).unwrap_or(u32::MAX),
        updated_at: row.try_get("updated_at")?,
    })
}

fn row_to_social_account(row: &SqliteRow) -> Result<SocialAccountRow> {
    Ok(SocialAccountRow {
        id: row.try_get("id")?,
        platform: row.try_get("platform")?,
        open_id: row.try_get("open_id")?,
        display_name: row.try_get("display_name")?,
        avatar_url: row.try_get("avatar_url")?,
        access_token: row.try_get("access_token")?,
        refresh_token: row.try_get("refresh_token")?,
        expires_at: row.try_get("expires_at")?,
        refresh_expires_at: row.try_get("refresh_expires_at")?,
        scopes: row.try_get("scopes")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn row_to_social_upload(row: &SqliteRow) -> Result<SocialUploadRow> {
    let mode_str: String = row.try_get("mode")?;
    let status_str: String = row.try_get("status")?;
    let disable_comment_int: i64 = row.try_get("disable_comment")?;
    let disable_duet_int: i64 = row.try_get("disable_duet")?;
    let disable_stitch_int: i64 = row.try_get("disable_stitch")?;

    Ok(SocialUploadRow {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        candidate_id: row.try_get("candidate_id")?,
        clip_id: row.try_get("clip_id")?,
        account_id: row.try_get("account_id")?,
        platform: row.try_get("platform")?,
        mode: TikTokPublishMode::from_str(&mode_str)?,
        status: SocialUploadStatus::from_str(&status_str)?,
        caption: row.try_get("caption")?,
        privacy_level: row.try_get("privacy_level")?,
        disable_comment: disable_comment_int != 0,
        disable_duet: disable_duet_int != 0,
        disable_stitch: disable_stitch_int != 0,
        publish_id: row.try_get("publish_id")?,
        progress_pct: row.try_get("progress_pct")?,
        stage_msg: row.try_get("stage_msg")?,
        error_msg: row.try_get("error_msg")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// Managed SQLite connection pool configured with WAL, foreign keys, and embedded migrations.
#[derive(Debug, Clone)]
pub struct DbPool {
    pool: SqlitePool,
}

impl DbPool {
    /// Connects to a file-backed SQLite database (creating parent directories and DB file if needed).
    pub async fn connect_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }

        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS));

        let pool = SqlitePoolOptions::new()
            .max_connections(FILE_POOL_MAX_CONNECTIONS)
            .connect_with(opts)
            .await?;

        run_embedded_migrations(&pool).await?;
        Ok(Self { pool })
    }

    /// Connects to a single-connection in-memory SQLite database for isolated tests.
    pub async fn connect_in_memory() -> Result<Self> {
        let opts = SqliteConnectOptions::new()
            .in_memory(true)
            .foreign_keys(true)
            .busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS));

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await?;

        // Tolerate SQLite keeping `memory` journal_mode on `:memory:` databases.
        let _ = sqlx::query("PRAGMA journal_mode=WAL;")
            .execute(&pool)
            .await;

        run_embedded_migrations(&pool).await?;
        Ok(Self { pool })
    }

    pub fn inner(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn repo(&self) -> ClipperRepo {
        ClipperRepo::new(self.clone())
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }
}

/// Persistence repository for projects, candidates, clips, jobs, feedback, and settings.
#[derive(Debug, Clone)]
pub struct ClipperRepo {
    pool: DbPool,
}

impl ClipperRepo {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }

    async fn begin_immediate(&self) -> Result<Transaction<'static, Sqlite>> {
        self.pool
            .inner()
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(DbError::from)
    }

    pub async fn create_project(&self, input: CreateProject) -> Result<ProjectRow> {
        let source_url = input.source_url.trim();
        if source_url.is_empty() {
            return Err(DbError::InvalidInput(
                "source_url must not be empty".to_string(),
            ));
        }
        let duration_sec = validate_finite_nonneg(input.duration_sec.unwrap_or(0.0), "duration_sec")?;

        let id = new_id();
        let platform = {
            let trimmed = input.platform.trim();
            if trimmed.is_empty() {
                "unknown".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let channel_id = normalize_optional_id(input.channel_id.as_deref());
        let channel_name = input.channel_name.unwrap_or_default();
        let title = input.title.unwrap_or_default();
        let category = normalize_category(input.category.as_deref().unwrap_or("general"));
        let translate_lang = normalize_optional_id(input.translate_lang.as_deref());
        let created_at = now_utc_rfc3339();

        let row = sqlx::query(
            r#"
            INSERT INTO projects (
                id, source_url, platform, channel_id, channel_name, title,
                duration_sec, category, status, auto_render_top_n,
                translate_lang, default_layout, created_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING *
            "#,
        )
        .bind(&id)
        .bind(source_url)
        .bind(&platform)
        .bind(channel_id)
        .bind(channel_name)
        .bind(title)
        .bind(duration_sec)
        .bind(&category)
        .bind(ProjectStatus::Queued.as_str())
        .bind(i64::from(input.auto_render_top_n))
        .bind(translate_lang)
        .bind(layout_to_str(input.default_layout))
        .bind(&created_at)
        .fetch_one(self.pool.inner())
        .await?;

        row_to_project(&row)
    }

    pub async fn get_project(&self, id: &str) -> Result<ProjectRow> {
        let row = sqlx::query("SELECT * FROM projects WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool.inner())
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "project",
                id: id.to_string(),
            })?;

        row_to_project(&row)
    }

    pub async fn delete_project(&self, id: &str) -> Result<()> {
        let res = sqlx::query("DELETE FROM projects WHERE id = ?")
            .bind(id)
            .execute(self.pool.inner())
            .await?;
        if res.rows_affected() == 0 {
            return Err(DbError::NotFound {
                entity: "project",
                id: id.to_string(),
            });
        }
        Ok(())
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectRow>> {
        let rows = sqlx::query("SELECT * FROM projects ORDER BY created_at DESC, rowid DESC")
            .fetch_all(self.pool.inner())
            .await?;

        rows.iter().map(row_to_project).collect()
    }

    pub async fn update_project_discovery(
        &self,
        id: &str,
        update: ProjectDiscoveryUpdate,
    ) -> Result<ProjectRow> {
        if let Some(dur) = update.duration_sec {
            validate_finite_nonneg(dur, "duration_sec")?;
        }
        let transcript_json = update
            .transcript
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let category = update.category.as_deref().map(normalize_category);
        let channel_id = normalize_optional_id(update.channel_id.as_deref());
        let status_str = update.status.map(ProjectStatus::as_str);

        let row = sqlx::query(
            r#"
            UPDATE projects
            SET
                platform = COALESCE(?, platform),
                channel_id = COALESCE(?, channel_id),
                channel_name = COALESCE(?, channel_name),
                title = COALESCE(?, title),
                duration_sec = COALESCE(?, duration_sec),
                category = COALESCE(?, category),
                source_video_path = COALESCE(?, source_video_path),
                audio_path = COALESCE(?, audio_path),
                transcript_json = COALESCE(?, transcript_json),
                status = COALESCE(?, status)
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(update.platform)
        .bind(channel_id)
        .bind(update.channel_name)
        .bind(update.title)
        .bind(update.duration_sec)
        .bind(category)
        .bind(update.source_video_path)
        .bind(update.audio_path)
        .bind(transcript_json)
        .bind(status_str)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "project",
            id: id.to_string(),
        })?;

        row_to_project(&row)
    }

    pub async fn update_project_status(
        &self,
        id: &str,
        status: ProjectStatus,
        error_msg: Option<&str>,
    ) -> Result<ProjectRow> {
        let row = sqlx::query(
            r#"
            UPDATE projects
            SET status = ?, error_msg = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(status.as_str())
        .bind(error_msg)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "project",
            id: id.to_string(),
        })?;

        row_to_project(&row)
    }

    pub async fn insert_candidates(
        &self,
        project_id: &str,
        drafts: &[CandidateDraft],
    ) -> Result<Vec<CandidateRow>> {
        if drafts.is_empty() {
            return Ok(Vec::new());
        }

        let mut tx = self.begin_immediate().await?;

        let project_exists: Option<String> =
            sqlx::query_scalar("SELECT id FROM projects WHERE id = ?")
                .bind(project_id)
                .fetch_optional(&mut *tx)
                .await?;
        if project_exists.is_none() {
            return Err(DbError::NotFound {
                entity: "project",
                id: project_id.to_string(),
            });
        }

        let max_rank: i64 =
            sqlx::query_scalar("SELECT COALESCE(MAX(rank), 0) FROM candidates WHERE project_id = ?")
                .bind(project_id)
                .fetch_one(&mut *tx)
                .await?;

        let created_at = now_utc_rfc3339();
        let mut inserted = Vec::with_capacity(drafts.len());

        for (idx, draft) in drafts.iter().enumerate() {
            let start = validate_finite_nonneg(draft.start_sec, "start_sec")?;
            let end = validate_finite_nonneg(draft.end_sec, "end_sec")?;
            if end <= start {
                return Err(DbError::InvalidInput(format!(
                    "candidate end_sec ({end}) must be > start_sec ({start})"
                )));
            }

            let id = new_id();
            let rank = max_rank + i64::try_from(idx).unwrap_or(i64::MAX) + 1;
            let hashtags_json = serde_json::to_string(&draft.hashtags)?;

            let row = sqlx::query(
                r#"
                INSERT INTO candidates (
                    id, project_id, rank, start_sec, end_sec, final_score,
                    llm_score, audio_score, chat_score, reason, hook_banner,
                    social_title, social_caption, hashtags_json, suggested_layout,
                    cues_locked, status, created_at
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)
                RETURNING *
                "#,
            )
            .bind(&id)
            .bind(project_id)
            .bind(rank)
            .bind(start)
            .bind(end)
            .bind(draft.final_score)
            .bind(draft.scores.llm)
            .bind(draft.scores.audio)
            .bind(draft.scores.chat)
            .bind(&draft.reason)
            .bind(&draft.hook_banner)
            .bind(&draft.social_title)
            .bind(&draft.social_caption)
            .bind(hashtags_json)
            .bind(layout_to_str(draft.suggested_layout))
            .bind(CandidateStatus::Pending.as_str())
            .bind(&created_at)
            .fetch_one(&mut *tx)
            .await?;

            inserted.push(row_to_candidate(&row)?);
        }

        tx.commit().await?;
        Ok(inserted)
    }

    pub async fn get_candidate(&self, id: &str) -> Result<CandidateRow> {
        let row = sqlx::query("SELECT * FROM candidates WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool.inner())
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "candidate",
                id: id.to_string(),
            })?;

        row_to_candidate(&row)
    }

    pub async fn list_candidates_for_project(&self, project_id: &str) -> Result<Vec<CandidateRow>> {
        let rows = sqlx::query(
            "SELECT * FROM candidates WHERE project_id = ? ORDER BY rank ASC, rowid ASC",
        )
        .bind(project_id)
        .fetch_all(self.pool.inner())
        .await?;

        rows.iter().map(row_to_candidate).collect()
    }

    pub async fn update_candidate_status(
        &self,
        id: &str,
        status: CandidateStatus,
    ) -> Result<CandidateRow> {
        let row = sqlx::query("UPDATE candidates SET status = ? WHERE id = ? RETURNING *")
            .bind(status.as_str())
            .bind(id)
            .fetch_optional(self.pool.inner())
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "candidate",
                id: id.to_string(),
            })?;

        row_to_candidate(&row)
    }

    pub async fn update_candidate_studio(
        &self,
        id: &str,
        patch: CandidateStudioPatch,
    ) -> Result<CandidateRow> {
        if let Some(rect) = &patch.facecam_rect {
            validate_rect(rect)?;
        }

        let mut tx = self.begin_immediate().await?;

        let existing_row = sqlx::query("SELECT * FROM candidates WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "candidate",
                id: id.to_string(),
            })?;

        let existing_start: f64 = existing_row.try_get("start_sec")?;
        let existing_end: f64 = existing_row.try_get("end_sec")?;
        let existing_hook: String = existing_row.try_get("hook_banner")?;
        let existing_social_title: String = existing_row.try_get("social_title")?;
        let existing_social_caption: String = existing_row.try_get("social_caption")?;
        let existing_hashtags_json: String = existing_row.try_get("hashtags_json")?;
        let existing_layout_str: String = existing_row.try_get("suggested_layout")?;
        let existing_facecam_json: Option<String> = existing_row.try_get("facecam_rect_json")?;
        let existing_cues_json: Option<String> = existing_row.try_get("subtitle_cues_json")?;
        let existing_locked: i64 = existing_row.try_get("cues_locked")?;

        let next_start = validate_finite_nonneg(patch.start_sec.unwrap_or(existing_start), "start_sec")?;
        let next_end = validate_finite_nonneg(patch.end_sec.unwrap_or(existing_end), "end_sec")?;
        if next_end <= next_start {
            return Err(DbError::InvalidInput(format!(
                "end_sec ({next_end}) must be > start_sec ({next_start})"
            )));
        }

        let next_hook = patch.hook_banner.unwrap_or(existing_hook);
        let next_social_title = patch.social_title.unwrap_or(existing_social_title);
        let next_social_caption = patch.social_caption.unwrap_or(existing_social_caption);
        let next_hashtags_json = match &patch.hashtags {
            Some(tags) => serde_json::to_string(tags)?,
            None => existing_hashtags_json,
        };
        let next_layout = match patch.suggested_layout {
            Some(layout) => layout_to_str(layout).to_string(),
            None => existing_layout_str,
        };

        let next_facecam_json = if patch.clear_facecam_rect {
            None
        } else if let Some(rect) = &patch.facecam_rect {
            Some(serde_json::to_string(rect)?)
        } else {
            existing_facecam_json
        };

        let (next_cues_json, next_cues_locked) = match &patch.subtitle_cues {
            Some(cues) => (Some(serde_json::to_string(cues)?), 1_i64),
            None => (existing_cues_json, existing_locked),
        };

        let updated = sqlx::query(
            r#"
            UPDATE candidates
            SET
                start_sec = ?,
                end_sec = ?,
                hook_banner = ?,
                social_title = ?,
                social_caption = ?,
                hashtags_json = ?,
                suggested_layout = ?,
                facecam_rect_json = ?,
                subtitle_cues_json = ?,
                cues_locked = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(next_start)
        .bind(next_end)
        .bind(next_hook)
        .bind(next_social_title)
        .bind(next_social_caption)
        .bind(next_hashtags_json)
        .bind(next_layout)
        .bind(next_facecam_json)
        .bind(next_cues_json)
        .bind(next_cues_locked)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        row_to_candidate(&updated)
    }

    pub async fn populate_prepared_cues(
        &self,
        id: &str,
        cues: &[SubtitleCue],
        slice_video_path: Option<&str>,
        actual_slice_start_sec: Option<f64>,
        force_overwrite: bool,
    ) -> Result<CandidateRow> {
        if let Some(start) = actual_slice_start_sec {
            validate_finite_nonneg(start, "actual_slice_start_sec")?;
        }

        let cues_json = serde_json::to_string(cues)?;
        let row = sqlx::query(
            r#"
            UPDATE candidates
            SET
                slice_video_path = COALESCE(?, slice_video_path),
                actual_slice_start_sec = COALESCE(?, actual_slice_start_sec),
                subtitle_cues_json = CASE
                    WHEN cues_locked = 0 OR ? THEN ?
                    ELSE subtitle_cues_json
                END,
                cues_locked = CASE
                    WHEN ? THEN 0
                    ELSE cues_locked
                END
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(slice_video_path)
        .bind(actual_slice_start_sec)
        .bind(force_overwrite)
        .bind(cues_json)
        .bind(force_overwrite)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "candidate",
            id: id.to_string(),
        })?;

        row_to_candidate(&row)
    }

    /// Atomically updates slice metadata and shifted subtitle cues after a reslice while keeping `cues_locked = 1`.
    pub async fn update_resliced_locked_cues(
        &self,
        id: &str,
        cues: &[SubtitleCue],
        slice_video_path: &str,
        actual_slice_start_sec: Option<f64>,
    ) -> Result<CandidateRow> {
        if let Some(start) = actual_slice_start_sec {
            validate_finite_nonneg(start, "actual_slice_start_sec")?;
        }

        let cues_json = serde_json::to_string(cues)?;
        let row = sqlx::query(
            r#"
            UPDATE candidates
            SET
                slice_video_path = ?,
                actual_slice_start_sec = ?,
                subtitle_cues_json = ?,
                cues_locked = 1
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(slice_video_path)
        .bind(actual_slice_start_sec)
        .bind(cues_json)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "candidate",
            id: id.to_string(),
        })?;

        row_to_candidate(&row)
    }

    pub async fn update_candidate_framing_analysis(
        &self,
        id: &str,
        analysis: Option<&SliceFramingAnalysis>,
    ) -> Result<CandidateRow> {
        let framing_json = analysis.map(serde_json::to_string).transpose()?;
        let row = sqlx::query(
            r#"
            UPDATE candidates
            SET framing_plan_json = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(framing_json)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "candidate",
            id: id.to_string(),
        })?;

        row_to_candidate(&row)
    }

    pub async fn upsert_social_account(
        &self,
        input: UpsertSocialAccount,
    ) -> Result<SocialAccountRow> {
        let id = new_id();
        let now = now_utc_rfc3339();
        let platform = input.platform.trim().to_ascii_lowercase();
        if platform.is_empty() {
            return Err(DbError::InvalidInput("platform must not be empty".to_string()));
        }
        let open_id = input.open_id.trim();
        if open_id.is_empty() {
            return Err(DbError::InvalidInput("open_id must not be empty".to_string()));
        }

        let row = sqlx::query(
            r#"
            INSERT INTO social_accounts (
                id, platform, open_id, display_name, avatar_url,
                access_token, refresh_token, expires_at, refresh_expires_at,
                scopes, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(platform, open_id) DO UPDATE SET
                display_name = excluded.display_name,
                avatar_url = excluded.avatar_url,
                access_token = excluded.access_token,
                refresh_token = excluded.refresh_token,
                expires_at = excluded.expires_at,
                refresh_expires_at = excluded.refresh_expires_at,
                scopes = excluded.scopes,
                updated_at = excluded.updated_at
            RETURNING *
            "#,
        )
        .bind(&id)
        .bind(&platform)
        .bind(open_id)
        .bind(input.display_name.trim())
        .bind(input.avatar_url.trim())
        .bind(&input.access_token)
        .bind(&input.refresh_token)
        .bind(&input.expires_at)
        .bind(&input.refresh_expires_at)
        .bind(input.scopes.trim())
        .bind(&now)
        .bind(&now)
        .fetch_one(self.pool.inner())
        .await?;

        row_to_social_account(&row)
    }

    pub async fn list_social_accounts(
        &self,
        platform: Option<&str>,
    ) -> Result<Vec<SocialAccountRow>> {
        let rows = if let Some(plat) = platform.map(str::trim).filter(|s| !s.is_empty()) {
            sqlx::query(
                "SELECT * FROM social_accounts WHERE platform = ? ORDER BY created_at ASC, rowid ASC",
            )
            .bind(plat.to_ascii_lowercase())
            .fetch_all(self.pool.inner())
            .await?
        } else {
            sqlx::query("SELECT * FROM social_accounts ORDER BY created_at ASC, rowid ASC")
                .fetch_all(self.pool.inner())
                .await?
        };
        rows.iter().map(row_to_social_account).collect()
    }

    pub async fn get_social_account(&self, id: &str) -> Result<SocialAccountRow> {
        let row = sqlx::query("SELECT * FROM social_accounts WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool.inner())
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "social_account",
                id: id.to_string(),
            })?;
        row_to_social_account(&row)
    }

    pub async fn update_social_account_tokens(
        &self,
        id: &str,
        access_token: &str,
        refresh_token: &str,
        expires_at: &str,
        refresh_expires_at: &str,
        scopes: Option<&str>,
    ) -> Result<SocialAccountRow> {
        let now = now_utc_rfc3339();
        let row = sqlx::query(
            r#"
            UPDATE social_accounts
            SET
                access_token = ?,
                refresh_token = ?,
                expires_at = ?,
                refresh_expires_at = ?,
                scopes = COALESCE(?, scopes),
                updated_at = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(access_token)
        .bind(refresh_token)
        .bind(expires_at)
        .bind(refresh_expires_at)
        .bind(scopes.map(str::trim).filter(|s| !s.is_empty()))
        .bind(&now)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "social_account",
            id: id.to_string(),
        })?;
        row_to_social_account(&row)
    }

    pub async fn delete_social_account(&self, id: &str) -> Result<()> {
        let res = sqlx::query("DELETE FROM social_accounts WHERE id = ?")
            .bind(id)
            .execute(self.pool.inner())
            .await?;
        if res.rows_affected() == 0 {
            return Err(DbError::NotFound {
                entity: "social_account",
                id: id.to_string(),
            });
        }
        Ok(())
    }

    pub async fn create_social_upload(&self, input: CreateSocialUpload) -> Result<SocialUploadRow> {
        let id = new_id();
        let now = now_utc_rfc3339();
        let pct = input.progress_pct.clamp(0, 100);
        let platform = input.platform.trim().to_ascii_lowercase();

        let row = sqlx::query(
            r#"
            INSERT INTO social_uploads (
                id, project_id, candidate_id, clip_id, account_id,
                platform, mode, status, caption, privacy_level,
                disable_comment, disable_duet, disable_stitch,
                publish_id, progress_pct, stage_msg, error_msg,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, NULL, ?, ?)
            RETURNING *
            "#,
        )
        .bind(&id)
        .bind(&input.project_id)
        .bind(&input.candidate_id)
        .bind(&input.clip_id)
        .bind(&input.account_id)
        .bind(&platform)
        .bind(input.mode.as_str())
        .bind(input.status.as_str())
        .bind(&input.caption)
        .bind(&input.privacy_level)
        .bind(if input.disable_comment { 1_i64 } else { 0_i64 })
        .bind(if input.disable_duet { 1_i64 } else { 0_i64 })
        .bind(if input.disable_stitch { 1_i64 } else { 0_i64 })
        .bind(pct)
        .bind(&input.stage_msg)
        .bind(&now)
        .bind(&now)
        .fetch_one(self.pool.inner())
        .await?;

        row_to_social_upload(&row)
    }

    pub async fn get_social_upload(&self, id: &str) -> Result<SocialUploadRow> {
        let row = sqlx::query("SELECT * FROM social_uploads WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool.inner())
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "social_upload",
                id: id.to_string(),
            })?;
        row_to_social_upload(&row)
    }

    pub async fn list_social_uploads_for_project(
        &self,
        project_id: &str,
    ) -> Result<Vec<SocialUploadRow>> {
        let rows = sqlx::query(
            "SELECT * FROM social_uploads WHERE project_id = ? ORDER BY created_at DESC, rowid DESC",
        )
        .bind(project_id)
        .fetch_all(self.pool.inner())
        .await?;
        rows.iter().map(row_to_social_upload).collect()
    }

    pub async fn list_queued_render_uploads_for_candidate(
        &self,
        candidate_id: &str,
    ) -> Result<Vec<SocialUploadRow>> {
        let rows = sqlx::query(
            "SELECT * FROM social_uploads WHERE candidate_id = ? AND status = 'queued_render' ORDER BY created_at ASC, rowid ASC",
        )
        .bind(candidate_id)
        .fetch_all(self.pool.inner())
        .await?;
        rows.iter().map(row_to_social_upload).collect()
    }

    pub async fn update_social_upload(
        &self,
        id: &str,
        patch: SocialUploadUpdate,
    ) -> Result<SocialUploadRow> {
        let now = now_utc_rfc3339();
        let row = sqlx::query(
            r#"
            UPDATE social_uploads
            SET
                clip_id = COALESCE(?, clip_id),
                status = COALESCE(?, status),
                publish_id = COALESCE(?, publish_id),
                progress_pct = COALESCE(?, progress_pct),
                stage_msg = COALESCE(?, stage_msg),
                error_msg = CASE
                    WHEN ? THEN NULL
                    WHEN ? IS NOT NULL THEN ?
                    ELSE error_msg
                END,
                updated_at = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(patch.clip_id)
        .bind(patch.status.map(|s| s.as_str()))
        .bind(patch.publish_id)
        .bind(patch.progress_pct.map(|p| p.clamp(0, 100)))
        .bind(patch.stage_msg)
        .bind(if patch.clear_error { 1_i64 } else { 0_i64 })
        .bind(&patch.error_msg)
        .bind(&patch.error_msg)
        .bind(&now)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "social_upload",
            id: id.to_string(),
        })?;

        row_to_social_upload(&row)
    }

    pub async fn insert_clip(&self, input: CreateClip) -> Result<ClipRow> {
        let duration_sec = validate_finite_nonneg(input.duration_sec, "duration_sec")?;
        if input.file_size_bytes < 0 || input.render_ms < 0 {
            return Err(DbError::InvalidInput(
                "file_size_bytes and render_ms must be >= 0".to_string(),
            ));
        }

        let id = new_id();
        let created_at = now_utc_rfc3339();

        let row = sqlx::query(
            r#"
            INSERT INTO clips (
                id, candidate_id, project_id, output_mp4_path,
                duration_sec, layout_used, file_size_bytes, render_ms, created_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING *
            "#,
        )
        .bind(&id)
        .bind(&input.candidate_id)
        .bind(&input.project_id)
        .bind(&input.output_mp4_path)
        .bind(duration_sec)
        .bind(layout_to_str(input.layout_used))
        .bind(input.file_size_bytes)
        .bind(input.render_ms)
        .bind(&created_at)
        .fetch_one(self.pool.inner())
        .await?;

        row_to_clip(&row)
    }

    pub async fn list_clips_for_project(&self, project_id: &str) -> Result<Vec<ClipRow>> {
        let rows = sqlx::query(
            "SELECT * FROM clips WHERE project_id = ? ORDER BY created_at DESC, rowid DESC",
        )
        .bind(project_id)
        .fetch_all(self.pool.inner())
        .await?;

        rows.iter().map(row_to_clip).collect()
    }

    pub async fn get_clip(&self, id: &str) -> Result<ClipRow> {
        let row = sqlx::query("SELECT * FROM clips WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool.inner())
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "clip",
                id: id.to_string(),
            })?;

        row_to_clip(&row)
    }

    pub async fn enqueue_job(
        &self,
        project_id: &str,
        candidate_id: Option<&str>,
        job_type: JobType,
    ) -> Result<JobRow> {
        self.enqueue_job_with_stage(project_id, candidate_id, job_type, "")
            .await
    }

    pub async fn enqueue_job_with_stage(
        &self,
        project_id: &str,
        candidate_id: Option<&str>,
        job_type: JobType,
        stage_msg: &str,
    ) -> Result<JobRow> {
        let id = new_id();
        let now = now_utc_rfc3339();

        let row = sqlx::query(
            r#"
            INSERT INTO jobs (
                id, project_id, candidate_id, job_type, status,
                progress_pct, stage_msg, attempts, error_msg, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, 0, ?, 0, NULL, ?, ?)
            RETURNING *
            "#,
        )
        .bind(&id)
        .bind(project_id)
        .bind(candidate_id)
        .bind(job_type.as_str())
        .bind(JobStatus::Queued.as_str())
        .bind(stage_msg)
        .bind(&now)
        .bind(&now)
        .fetch_one(self.pool.inner())
        .await?;

        row_to_job(&row)
    }

    /// Enqueues a `Prepare` job for `candidate_id` or promotes an existing queued `Prepare` job
    /// (e.g. upgrading background `"prewarm"` to interactive `""`, `"force"`, or `"force_whisper"`)
    /// without creating duplicate queued/running prepare rows for the same candidate.
    pub async fn enqueue_or_promote_prepare_job(
        &self,
        project_id: &str,
        candidate_id: &str,
        stage_flag: &str,
    ) -> Result<JobRow> {
        let mut tx = self.begin_immediate().await?;
        let now = now_utc_rfc3339();
        let req_stage = stage_flag.trim();
        let wants_force = req_stage.eq_ignore_ascii_case("force")
            || req_stage.eq_ignore_ascii_case("force_whisper");

        let queued_existing = sqlx::query(
            r#"
            SELECT * FROM jobs
            WHERE project_id = ? AND candidate_id = ? AND job_type = 'prepare' AND status = 'queued'
            ORDER BY created_at ASC, rowid ASC
            LIMIT 1
            "#,
        )
        .bind(project_id)
        .bind(candidate_id)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(row) = queued_existing {
            let existing = row_to_job(&row)?;
            let cur_stage = existing.stage_msg.trim();
            let next_stage = if cur_stage.eq_ignore_ascii_case("prewarm") {
                req_stage
            } else if req_stage.eq_ignore_ascii_case("force_whisper") {
                "force_whisper"
            } else if req_stage.eq_ignore_ascii_case("force")
                && !cur_stage.eq_ignore_ascii_case("force_whisper")
            {
                "force"
            } else {
                cur_stage
            };

            let updated = if next_stage != cur_stage {
                let u = sqlx::query(
                    "UPDATE jobs SET stage_msg = ?, updated_at = ? WHERE id = ? RETURNING *",
                )
                .bind(next_stage)
                .bind(&now)
                .bind(&existing.id)
                .fetch_one(&mut *tx)
                .await?;
                row_to_job(&u)?
            } else {
                existing
            };
            tx.commit().await?;
            return Ok(updated);
        }

        if !wants_force {
            let running_existing = sqlx::query(
                r#"
                SELECT * FROM jobs
                WHERE project_id = ? AND candidate_id = ? AND job_type = 'prepare' AND status = 'running'
                ORDER BY created_at DESC, rowid DESC
                LIMIT 1
                "#,
            )
            .bind(project_id)
            .bind(candidate_id)
            .fetch_optional(&mut *tx)
            .await?;

            if let Some(row) = running_existing {
                let existing = row_to_job(&row)?;
                tx.commit().await?;
                return Ok(existing);
            }
        }

        let id = new_id();
        let inserted = sqlx::query(
            r#"
            INSERT INTO jobs (
                id, project_id, candidate_id, job_type, status,
                progress_pct, stage_msg, attempts, error_msg, created_at, updated_at
            )
            VALUES (?, ?, ?, 'prepare', 'queued', 0, ?, 0, NULL, ?, ?)
            RETURNING *
            "#,
        )
        .bind(&id)
        .bind(project_id)
        .bind(candidate_id)
        .bind(req_stage)
        .bind(&now)
        .bind(&now)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        row_to_job(&inserted)
    }

    /// Re-queues any jobs left in `running` state from an interrupted worker process.
    pub async fn requeue_stale_running_jobs(&self) -> Result<u64> {
        let now = now_utc_rfc3339();
        let res = sqlx::query(
            "UPDATE jobs SET status = 'queued', updated_at = ? WHERE status = 'running'",
        )
        .bind(&now)
        .execute(self.pool.inner())
        .await?;
        Ok(res.rows_affected())
    }

    /// Atomically claims the next queued job, prioritizing interactive/render/discover jobs ahead
    /// of background `prewarm` prepare jobs while preserving FIFO order within each priority tier.
    pub async fn claim_next_queued_job(&self) -> Result<Option<JobRow>> {
        let now = now_utc_rfc3339();

        let row = sqlx::query(
            r#"
            UPDATE jobs
            SET
                status = 'running',
                attempts = attempts + 1,
                updated_at = ?
            WHERE id = (
                SELECT id
                FROM jobs
                WHERE status = 'queued'
                ORDER BY
                    CASE WHEN job_type = 'prepare' AND stage_msg = 'prewarm' THEN 1 ELSE 0 END ASC,
                    created_at ASC,
                    rowid ASC
                LIMIT 1
            )
            RETURNING *
            "#,
        )
        .bind(&now)
        .fetch_optional(self.pool.inner())
        .await?;

        row.as_ref().map(row_to_job).transpose()
    }

    pub async fn update_job_progress(
        &self,
        id: &str,
        progress_pct: u8,
        stage_msg: &str,
    ) -> Result<JobRow> {
        let clamped_pct = i64::from(progress_pct.min(100));
        let now = now_utc_rfc3339();

        let row = sqlx::query(
            r#"
            UPDATE jobs
            SET progress_pct = ?, stage_msg = ?, updated_at = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(clamped_pct)
        .bind(stage_msg)
        .bind(&now)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "job",
            id: id.to_string(),
        })?;

        row_to_job(&row)
    }

    pub async fn complete_job(&self, id: &str, stage_msg: Option<&str>) -> Result<JobRow> {
        let now = now_utc_rfc3339();

        let row = sqlx::query(
            r#"
            UPDATE jobs
            SET
                status = 'done',
                progress_pct = 100,
                stage_msg = COALESCE(?, stage_msg),
                error_msg = NULL,
                updated_at = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(stage_msg)
        .bind(&now)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "job",
            id: id.to_string(),
        })?;

        row_to_job(&row)
    }

    pub async fn fail_job(&self, id: &str, error_msg: &str) -> Result<JobRow> {
        let now = now_utc_rfc3339();

        let row = sqlx::query(
            r#"
            UPDATE jobs
            SET
                status = 'failed',
                error_msg = ?,
                updated_at = ?
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(error_msg)
        .bind(&now)
        .bind(id)
        .fetch_optional(self.pool.inner())
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "job",
            id: id.to_string(),
        })?;

        row_to_job(&row)
    }

    pub async fn get_job(&self, id: &str) -> Result<JobRow> {
        let row = sqlx::query("SELECT * FROM jobs WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool.inner())
            .await?
            .ok_or_else(|| DbError::NotFound {
                entity: "job",
                id: id.to_string(),
            })?;

        row_to_job(&row)
    }

    pub async fn list_jobs_for_project(&self, project_id: &str) -> Result<Vec<JobRow>> {
        let rows = sqlx::query(
            "SELECT * FROM jobs WHERE project_id = ? ORDER BY created_at ASC, rowid ASC",
        )
        .bind(project_id)
        .fetch_all(self.pool.inner())
        .await?;

        rows.iter().map(row_to_job).collect()
    }

    pub async fn get_channel_weights(
        &self,
        channel_id: Option<&str>,
        category: &str,
        has_chat: bool,
    ) -> Result<ChannelWeights> {
        let mut loaded = None;

        if let Some(cid) = normalize_optional_id(channel_id) {
            let key = channel_profile_key(&cid);
            if let Some(row) = sqlx::query("SELECT * FROM channel_profiles WHERE profile_key = ?")
                .bind(key)
                .fetch_optional(self.pool.inner())
                .await?
            {
                loaded = Some(row_to_channel_profile(&row)?.to_channel_weights());
            }
        }

        if loaded.is_none() {
            let cat_key = category_profile_key(category);
            if let Some(row) = sqlx::query("SELECT * FROM channel_profiles WHERE profile_key = ?")
                .bind(cat_key)
                .fetch_optional(self.pool.inner())
                .await?
            {
                loaded = Some(row_to_channel_profile(&row)?.to_channel_weights());
            }
        }

        match loaded {
            Some(mut weights) => {
                // If earlier feedback came exclusively from non-chat VODs (`w_chat == 0.0`),
                // restore default chat weight while preserving the learned `w_llm : w_audio` ratio.
                if has_chat && weights.w_chat <= 1e-9 {
                    let two_sum = weights.w_llm + weights.w_audio;
                    if two_sum > 1e-9 {
                        weights.w_llm = (weights.w_llm / two_sum) * 0.70;
                        weights.w_audio = (weights.w_audio / two_sum) * 0.70;
                        weights.w_chat = 0.30;
                    } else {
                        let def = ChannelWeights::default_with_chat();
                        weights.w_llm = def.w_llm;
                        weights.w_audio = def.w_audio;
                        weights.w_chat = def.w_chat;
                    }
                }
                Ok(weights)
            }
            None => Ok(if has_chat {
                ChannelWeights::default_with_chat()
            } else {
                ChannelWeights::default_without_chat()
            }),
        }
    }

    pub async fn record_feedback_and_update_weights(
        &self,
        input: RecordFeedback,
    ) -> Result<ChannelWeights> {
        let channel_id = normalize_optional_id(input.channel_id.as_deref());
        let category = normalize_category(&input.category);
        let candidate_id = normalize_optional_id(input.candidate_id.as_deref());
        let duration_sec = if input.duration_sec.is_finite() && input.duration_sec >= 0.0 {
            input.duration_sec
        } else {
            0.0
        };

        let now = now_utc_rfc3339();
        let event_id = new_id();
        let (start_delta, end_delta) = match input.trim_delta {
            Some((ds, de)) => (Some(ds), Some(de)),
            None => (None, None),
        };

        let mut tx = self.begin_immediate().await?;

        sqlx::query(
            r#"
            INSERT INTO feedback_events (
                id, channel_id, platform, category, candidate_id, action,
                llm_score, audio_score, chat_score, start_delta_sec, end_delta_sec,
                transcript_excerpt, reason, duration_sec, created_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&event_id)
        .bind(&channel_id)
        .bind(input.platform.trim())
        .bind(&category)
        .bind(&candidate_id)
        .bind(input.action.as_str())
        .bind(input.scores.llm)
        .bind(input.scores.audio)
        .bind(input.scores.chat)
        .bind(start_delta)
        .bind(end_delta)
        .bind(&input.transcript_excerpt)
        .bind(&input.reason)
        .bind(duration_sec)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let approved = !matches!(input.action, FeedbackAction::Reject);
        let defaults = if input.scores.chat.is_some() {
            ChannelWeights::default_with_chat()
        } else {
            ChannelWeights::default_without_chat()
        };

        let cat_key = category_profile_key(&category);
        let category_weights = upsert_profile_in_tx(
            &mut tx,
            &cat_key,
            &input.scores,
            approved,
            input.trim_delta,
            defaults,
            &now,
        )
        .await?;

        let primary = if let Some(cid) = &channel_id {
            let chan_key = channel_profile_key(cid);
            upsert_profile_in_tx(
                &mut tx,
                &chan_key,
                &input.scores,
                approved,
                input.trim_delta,
                defaults,
                &now,
            )
            .await?
        } else {
            category_weights
        };

        tx.commit().await?;
        Ok(primary)
    }

    pub async fn get_few_shot_examples(
        &self,
        channel_id: Option<&str>,
        category: &str,
        limit: usize,
    ) -> Result<(Vec<FeedbackExample>, Vec<FeedbackExample>)> {
        if limit == 0 {
            return Ok((Vec::new(), Vec::new()));
        }

        let norm_channel = normalize_optional_id(channel_id);
        let norm_category = normalize_category(category);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

        let approved = query_examples_by_action(
            self.pool.inner(),
            FeedbackAction::Approve.as_str(),
            norm_channel.as_deref(),
            &norm_category,
            limit_i64,
        )
        .await?;

        let rejected = query_examples_by_action(
            self.pool.inner(),
            FeedbackAction::Reject.as_str(),
            norm_channel.as_deref(),
            &norm_category,
            limit_i64,
        )
        .await?;

        Ok((approved, rejected))
    }

    pub async fn get_settings(&self) -> Result<HashMap<String, String>> {
        let rows = sqlx::query("SELECT key, value FROM settings")
            .fetch_all(self.pool.inner())
            .await?;

        let mut map = HashMap::with_capacity(rows.len());
        for row in rows {
            let k: String = row.try_get("key")?;
            let v: String = row.try_get("value")?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub async fn upsert_settings(&self, entries: &HashMap<String, String>) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }

        let mut tx = self.begin_immediate().await?;
        for (key, value) in entries {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                return Err(DbError::InvalidInput(
                    "setting key must not be empty".to_string(),
                ));
            }
            sqlx::query(
                r#"
                INSERT INTO settings (key, value)
                VALUES (?, ?)
                ON CONFLICT(key) DO UPDATE SET value = excluded.value
                "#,
            )
            .bind(trimmed)
            .bind(value)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

async fn upsert_profile_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    profile_key: &str,
    scores: &SignalScores,
    approved: bool,
    trim_delta: Option<(f64, f64)>,
    defaults: ChannelWeights,
    updated_at: &str,
) -> Result<ChannelWeights> {
    let existing = sqlx::query("SELECT * FROM channel_profiles WHERE profile_key = ?")
        .bind(profile_key)
        .fetch_optional(&mut **tx)
        .await?;

    let current = match existing {
        Some(row) => row_to_channel_profile(&row)?.to_channel_weights(),
        None => defaults,
    };

    let next = update_weights_on_feedback(&current, scores, approved, trim_delta);

    sqlx::query(
        r#"
        INSERT INTO channel_profiles (
            profile_key, w_llm, w_audio, w_chat,
            mean_start_delta, mean_end_delta, sample_count, updated_at
        )
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(profile_key) DO UPDATE SET
            w_llm = excluded.w_llm,
            w_audio = excluded.w_audio,
            w_chat = excluded.w_chat,
            mean_start_delta = excluded.mean_start_delta,
            mean_end_delta = excluded.mean_end_delta,
            sample_count = excluded.sample_count,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(profile_key)
    .bind(next.w_llm)
    .bind(next.w_audio)
    .bind(next.w_chat)
    .bind(next.mean_start_delta)
    .bind(next.mean_end_delta)
    .bind(i64::from(next.sample_count))
    .bind(updated_at)
    .execute(&mut **tx)
    .await?;

    Ok(next)
}

async fn query_examples_by_action(
    pool: &SqlitePool,
    action: &str,
    channel_id: Option<&str>,
    category: &str,
    limit: i64,
) -> Result<Vec<FeedbackExample>> {
    let rows = match channel_id {
        Some(cid) => {
            sqlx::query(
                r#"
                SELECT
                    fe.action,
                    fe.transcript_excerpt,
                    fe.reason,
                    CASE
                        WHEN fe.duration_sec > 0.0 THEN fe.duration_sec
                        WHEN c.id IS NOT NULL AND c.end_sec > c.start_sec THEN c.end_sec - c.start_sec
                        ELSE 0.0
                    END AS duration_sec
                FROM feedback_events fe
                LEFT JOIN candidates c ON c.id = fe.candidate_id
                WHERE fe.action = ?
                  AND (fe.channel_id = ? OR fe.category = ?)
                ORDER BY
                    CASE WHEN fe.channel_id = ? THEN 0 ELSE 1 END ASC,
                    fe.created_at DESC,
                    fe.rowid DESC
                LIMIT ?
                "#,
            )
            .bind(action)
            .bind(cid)
            .bind(category)
            .bind(cid)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query(
                r#"
                SELECT
                    fe.action,
                    fe.transcript_excerpt,
                    fe.reason,
                    CASE
                        WHEN fe.duration_sec > 0.0 THEN fe.duration_sec
                        WHEN c.id IS NOT NULL AND c.end_sec > c.start_sec THEN c.end_sec - c.start_sec
                        ELSE 0.0
                    END AS duration_sec
                FROM feedback_events fe
                LEFT JOIN candidates c ON c.id = fe.candidate_id
                WHERE fe.action = ?
                  AND fe.category = ?
                ORDER BY fe.created_at DESC, fe.rowid DESC
                LIMIT ?
                "#,
            )
            .bind(action)
            .bind(category)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
    };

    rows.into_iter()
        .map(|row| {
            Ok(FeedbackExample {
                action: row.try_get("action")?,
                transcript_excerpt: row.try_get("transcript_excerpt")?,
                reason: row.try_get("reason")?,
                duration_sec: row.try_get("duration_sec")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use clipper_core::types::{
        CandidateDraft, ChannelWeights, LayoutMode, NormalizedRect, SignalScores, SubtitleCue,
        TranscriptResult, WordTiming,
    };

    use super::*;
    use crate::models::{FeedbackAction, JobStatus};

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

    fn sample_draft(start: f64, end: f64, score: f64) -> CandidateDraft {
        CandidateDraft {
            start_sec: start,
            end_sec: end,
            scores: SignalScores {
                llm: score,
                audio: 0.75,
                chat: Some(0.80),
            },
            final_score: score,
            reason: "Strong clutch play".to_string(),
            hook_banner: "INSANE CLUTCH".to_string(),
            social_title: "Clutch of the week".to_string(),
            social_caption: "Watch until the end".to_string(),
            hashtags: vec!["#gaming".to_string(), "#clutch".to_string()],
            suggested_layout: LayoutMode::Split,
        }
    }

    #[tokio::test]
    async fn concurrent_claim_next_queued_job_never_double_claims() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=abc"))
            .await
            .unwrap();

        let mut created_ids = Vec::new();
        for _ in 0..5 {
            let job = repo
                .enqueue_job(&project.id, None, JobType::Discover)
                .await
                .unwrap();
            created_ids.push(job.id);
        }

        let mut handles = Vec::new();
        for _ in 0..12 {
            let r = repo.clone();
            handles.push(tokio::spawn(async move { r.claim_next_queued_job().await.unwrap() }));
        }

        let mut claimed = Vec::new();
        for h in handles {
            if let Some(job) = h.await.unwrap() {
                assert_eq!(job.status, JobStatus::Running);
                assert_eq!(job.attempts, 1);
                claimed.push(job.id);
            }
        }

        let unique: HashSet<&String> = claimed.iter().collect();
        assert_eq!(claimed.len(), 5);
        assert_eq!(unique.len(), 5);
        for id in &created_ids {
            assert!(unique.contains(id));
        }

        assert!(repo.claim_next_queued_job().await.unwrap().is_none());

        let running = repo
            .update_job_progress(&claimed[0], 55, "downloading")
            .await
            .unwrap();
        assert_eq!(running.progress_pct, 55);
        assert_eq!(running.stage_msg, "downloading");

        let done = repo.complete_job(&claimed[0], Some("finished")).await.unwrap();
        assert_eq!(done.status, JobStatus::Done);
        assert_eq!(done.progress_pct, 100);
        assert_eq!(done.stage_msg, "finished");

        let failed = repo.fail_job(&claimed[1], "boom").await.unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.error_msg.as_deref(), Some("boom"));

        let fetched = repo.get_job(&claimed[0]).await.unwrap();
        assert_eq!(fetched.status, JobStatus::Done);
        assert_eq!(repo.list_jobs_for_project(&project.id).await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn concurrent_file_wal_claim_never_double_claims_across_connections() {
        let temp_dir = std::env::temp_dir().join(format!("clipper-db-test-{}", Uuid::new_v4()));
        let db_path = temp_dir.join("test.db");

        let pool = DbPool::connect_file(&db_path).await.unwrap();
        let repo = pool.repo();

        let project = repo
            .create_project(CreateProject::new("https://twitch.tv/videos/123"))
            .await
            .unwrap();

        let mut expected = HashSet::new();
        for _ in 0..8 {
            let job = repo
                .enqueue_job(&project.id, None, JobType::Prepare)
                .await
                .unwrap();
            expected.insert(job.id);
        }

        let mut handles = Vec::new();
        for _ in 0..20 {
            let r = repo.clone();
            handles.push(tokio::spawn(async move { r.claim_next_queued_job().await.unwrap() }));
        }

        let mut claimed = Vec::new();
        for h in handles {
            if let Some(job) = h.await.unwrap() {
                assert_eq!(job.status, JobStatus::Running);
                assert_eq!(job.attempts, 1);
                claimed.push(job.id);
            }
        }

        let unique: HashSet<String> = claimed.iter().cloned().collect();
        assert_eq!(claimed.len(), 8);
        assert_eq!(unique, expected);

        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode;")
            .fetch_one(pool.inner())
            .await
            .unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");

        let fk_enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys;")
            .fetch_one(pool.inner())
            .await
            .unwrap();
        assert_eq!(fk_enabled, 1);

        let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout;")
            .fetch_one(pool.inner())
            .await
            .unwrap();
        assert_eq!(busy_timeout, 5_000);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn claim_next_queued_job_preserves_fifo_order() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=fifo"))
            .await
            .unwrap();

        let j1 = repo
            .enqueue_job(&project.id, None, JobType::Discover)
            .await
            .unwrap();
        let j2 = repo
            .enqueue_job(&project.id, None, JobType::Prepare)
            .await
            .unwrap();
        let j3 = repo
            .enqueue_job(&project.id, None, JobType::Render)
            .await
            .unwrap();

        assert_eq!(repo.claim_next_queued_job().await.unwrap().unwrap().id, j1.id);
        assert_eq!(repo.claim_next_queued_job().await.unwrap().unwrap().id, j2.id);
        assert_eq!(repo.claim_next_queued_job().await.unwrap().unwrap().id, j3.id);
        assert!(repo.claim_next_queued_job().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn cues_locked_protects_user_edited_cues_until_force_overwrite() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=xyz"))
            .await
            .unwrap();

        let inserted = repo
            .insert_candidates(&project.id, &[sample_draft(10.0, 42.0, 0.91)])
            .await
            .unwrap();
        assert_eq!(inserted.len(), 1);
        let cand_id = &inserted[0].id;
        assert!(!inserted[0].cues_locked);

        // Initial automatic population succeeds when cues_locked == false.
        let initial_cues = vec![sample_cue(0.0, 2.5, "auto generated")];
        let populated = repo
            .populate_prepared_cues(
                cand_id,
                &initial_cues,
                Some("data/slice_1.mp4"),
                Some(8.2),
                false,
            )
            .await
            .unwrap();
        assert!(!populated.cues_locked);
        assert_eq!(populated.subtitle_cues.as_ref(), Some(&initial_cues));
        assert_eq!(populated.slice_video_path.as_deref(), Some("data/slice_1.mp4"));
        assert_eq!(populated.actual_slice_start_sec, Some(8.2));

        // User edits cues in Studio -> cues_locked becomes true.
        let user_cues = vec![sample_cue(0.1, 2.4, "user custom edit")];
        let patched = repo
            .update_candidate_studio(
                cand_id,
                CandidateStudioPatch {
                    hook_banner: Some("EDITED HOOK".to_string()),
                    facecam_rect: Some(NormalizedRect {
                        x: 0.7,
                        y: 0.05,
                        w: 0.25,
                        h: 0.30,
                    }),
                    subtitle_cues: Some(user_cues.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(patched.cues_locked);
        assert_eq!(patched.hook_banner, "EDITED HOOK");
        assert_eq!(patched.subtitle_cues.as_ref(), Some(&user_cues));

        // Subsequent non-cue Studio edit preserves cues_locked = true and facecam_rect.
        let patched_trim = repo
            .update_candidate_studio(
                cand_id,
                CandidateStudioPatch {
                    start_sec: Some(11.0),
                    end_sec: Some(41.0),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(patched_trim.cues_locked);
        assert_eq!(patched_trim.subtitle_cues.as_ref(), Some(&user_cues));
        assert!(patched_trim.facecam_rect.is_some());

        // Subsequent automatic preparation with force_overwrite = false MUST preserve user cues
        // while still updating slice_video_path / actual_slice_start_sec.
        let whisper_retry = vec![sample_cue(0.0, 2.5, "should not overwrite")];
        let guarded = repo
            .populate_prepared_cues(
                cand_id,
                &whisper_retry,
                Some("data/slice_1_v2.mp4"),
                Some(7.9),
                false,
            )
            .await
            .unwrap();
        assert!(guarded.cues_locked);
        assert_eq!(guarded.subtitle_cues.as_ref(), Some(&user_cues));
        assert_eq!(guarded.slice_video_path.as_deref(), Some("data/slice_1_v2.mp4"));
        assert_eq!(guarded.actual_slice_start_sec, Some(7.9));

        // Explicit force_overwrite = true overwrites cues and resets cues_locked = false.
        let forced = repo
            .populate_prepared_cues(cand_id, &whisper_retry, None, None, true)
            .await
            .unwrap();
        assert!(!forced.cues_locked);
        assert_eq!(forced.subtitle_cues.as_ref(), Some(&whisper_retry));
        assert_eq!(forced.slice_video_path.as_deref(), Some("data/slice_1_v2.mp4"));
    }

    #[tokio::test]
    async fn feedback_updates_channel_and_category_weights_and_returns_few_shot_examples() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let defaults = repo
            .get_channel_weights(Some("UC_alpha"), "gaming", true)
            .await
            .unwrap();
        assert_eq!(defaults, ChannelWeights::default_with_chat());

        let defaults_no_chat = repo
            .get_channel_weights(None, "podcast", false)
            .await
            .unwrap();
        assert_eq!(defaults_no_chat, ChannelWeights::default_without_chat());

        // Approve a high-audio/high-chat clip with trim delta on UC_alpha.
        let updated = repo
            .record_feedback_and_update_weights(RecordFeedback {
                channel_id: Some("UC_alpha".to_string()),
                platform: "youtube".to_string(),
                category: "gaming".to_string(),
                candidate_id: None,
                action: FeedbackAction::Approve,
                scores: SignalScores {
                    llm: 0.40,
                    audio: 0.95,
                    chat: Some(0.90),
                },
                trim_delta: Some((-1.5, 2.0)),
                transcript_excerpt: "OMG no way he hit that shot!".to_string(),
                reason: "Insane reaction + chat explosion".to_string(),
                duration_sec: 31.5,
            })
            .await
            .unwrap();

        let base = ChannelWeights::default_with_chat();
        assert!(updated.w_audio > base.w_audio);
        assert!(updated.w_chat > base.w_chat);
        assert!((updated.w_llm + updated.w_audio + updated.w_chat - 1.0).abs() < 1e-6);
        assert_eq!(updated.sample_count, 1);
        assert!(updated.mean_start_delta < 0.0 && updated.mean_end_delta > 0.0);

        // Channel weights persist and match returned weights.
        let loaded_channel = repo
            .get_channel_weights(Some("UC_alpha"), "gaming", true)
            .await
            .unwrap();
        assert_eq!(loaded_channel, updated);

        // New channel in same category falls back to learned category:gaming weights.
        let fallback_category = repo
            .get_channel_weights(Some("UC_other"), "gaming", true)
            .await
            .unwrap();
        assert_eq!(fallback_category, updated);

        // Record a rejected example on category:gaming (another channel) and a second approved on UC_other.
        repo.record_feedback_and_update_weights(RecordFeedback {
            channel_id: Some("UC_other".to_string()),
            platform: "youtube".to_string(),
            category: "gaming".to_string(),
            candidate_id: None,
            action: FeedbackAction::Reject,
            scores: SignalScores {
                llm: 0.90,
                audio: 0.15,
                chat: Some(0.10),
            },
            trim_delta: None,
            transcript_excerpt: "Just walking around looting.".to_string(),
            reason: "Too slow, no payoff".to_string(),
            duration_sec: 24.0,
        })
        .await
        .unwrap();

        repo.record_feedback_and_update_weights(RecordFeedback {
            channel_id: Some("UC_other".to_string()),
            platform: "youtube".to_string(),
            category: "gaming".to_string(),
            candidate_id: None,
            action: FeedbackAction::Approve,
            scores: SignalScores {
                llm: 0.85,
                audio: 0.85,
                chat: Some(0.85),
            },
            trim_delta: None,
            transcript_excerpt: "Category fallback approved moment".to_string(),
            reason: "Great team wipe".to_string(),
            duration_sec: 28.0,
        })
        .await
        .unwrap();

        // Trim feedback updates trim delta without polluting approve/reject few-shot examples.
        repo.record_feedback_and_update_weights(RecordFeedback {
            channel_id: Some("UC_alpha".to_string()),
            platform: "youtube".to_string(),
            category: "gaming".to_string(),
            candidate_id: None,
            action: FeedbackAction::Trim,
            scores: SignalScores {
                llm: 0.70,
                audio: 0.70,
                chat: Some(0.70),
            },
            trim_delta: Some((-0.5, 1.0)),
            transcript_excerpt: "Trimmed excerpt".to_string(),
            reason: "Tightened start".to_string(),
            duration_sec: 25.0,
        })
        .await
        .unwrap();

        let (approved, rejected) = repo
            .get_few_shot_examples(Some("UC_alpha"), "gaming", 5)
            .await
            .unwrap();
        assert_eq!(approved.len(), 2);
        // Channel match ("UC_alpha") is prioritized before category fallback ("UC_other").
        assert_eq!(approved[0].transcript_excerpt, "OMG no way he hit that shot!");
        assert!((approved[0].duration_sec - 31.5).abs() < 1e-6);
        assert_eq!(approved[1].transcript_excerpt, "Category fallback approved moment");

        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].action, "reject");
        assert_eq!(rejected[0].transcript_excerpt, "Just walking around looting.");

        // Non-chat VOD feedback followed by chat-enabled query restores 0.30 chat weight
        // while keeping the learned w_llm : w_audio ratio.
        repo.record_feedback_and_update_weights(RecordFeedback {
            channel_id: Some("UC_nochat".to_string()),
            platform: "youtube".to_string(),
            category: "podcast".to_string(),
            candidate_id: None,
            action: FeedbackAction::Approve,
            scores: SignalScores {
                llm: 0.95,
                audio: 0.25,
                chat: None,
            },
            trim_delta: None,
            transcript_excerpt: "Deep insight".to_string(),
            reason: "Great quote".to_string(),
            duration_sec: 40.0,
        })
        .await
        .unwrap();

        let no_chat_w = repo
            .get_channel_weights(Some("UC_nochat"), "podcast", false)
            .await
            .unwrap();
        assert!((no_chat_w.w_chat - 0.0).abs() < 1e-9);

        let with_chat_w = repo
            .get_channel_weights(Some("UC_nochat"), "podcast", true)
            .await
            .unwrap();
        assert!((with_chat_w.w_chat - 0.30).abs() < 1e-9);
        assert!((with_chat_w.w_llm + with_chat_w.w_audio + with_chat_w.w_chat - 1.0).abs() < 1e-9);
        assert!(with_chat_w.w_llm > with_chat_w.w_audio);
    }

    #[tokio::test]
    async fn project_clip_and_settings_crud_roundtrip() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let mut create = CreateProject::new("https://youtube.com/watch?v=crud1");
        create.auto_render_top_n = 2;
        create.translate_lang = Some("id".to_string());
        create.default_layout = LayoutMode::Face;
        let project = repo.create_project(create).await.unwrap();
        assert_eq!(project.status, ProjectStatus::Queued);
        assert_eq!(project.auto_render_top_n, 2);
        assert_eq!(project.translate_lang.as_deref(), Some("id"));
        assert_eq!(project.default_layout, LayoutMode::Face);

        let transcript = TranscriptResult {
            language: "en".to_string(),
            has_word_timestamps: true,
            cues: vec![sample_cue(0.0, 3.0, "hello world")],
        };

        let updated_proj = repo
            .update_project_discovery(
                &project.id,
                ProjectDiscoveryUpdate {
                    platform: Some("youtube".to_string()),
                    channel_id: Some("UC123".to_string()),
                    channel_name: Some("StreamerOne".to_string()),
                    title: Some("Epic Stream".to_string()),
                    duration_sec: Some(1850.5),
                    category: Some("gaming".to_string()),
                    source_video_path: None,
                    audio_path: Some("data/audio.ogg".to_string()),
                    transcript: Some(transcript.clone()),
                    status: Some(ProjectStatus::AwaitingReview),
                },
            )
            .await
            .unwrap();
        assert_eq!(updated_proj.status, ProjectStatus::AwaitingReview);
        assert_eq!(updated_proj.platform, "youtube");
        assert_eq!(updated_proj.channel_name, "StreamerOne");
        assert_eq!(updated_proj.parse_transcript().unwrap(), Some(transcript));

        let failed_proj = repo
            .update_project_status(&project.id, ProjectStatus::Failed, Some("network timeout"))
            .await
            .unwrap();
        assert_eq!(failed_proj.status, ProjectStatus::Failed);
        assert_eq!(failed_proj.error_msg.as_deref(), Some("network timeout"));

        let recovered_proj = repo
            .update_project_status(&project.id, ProjectStatus::AwaitingReview, None)
            .await
            .unwrap();
        assert_eq!(recovered_proj.status, ProjectStatus::AwaitingReview);
        assert_eq!(recovered_proj.error_msg, None);

        let fetched = repo.get_project(&project.id).await.unwrap();
        assert_eq!(fetched.id, project.id);
        let all_projects = repo.list_projects().await.unwrap();
        assert_eq!(all_projects.len(), 1);

        let drafts = vec![
            sample_draft(5.0, 35.0, 0.92),
            sample_draft(120.0, 155.0, 0.84),
        ];
        let candidates = repo.insert_candidates(&project.id, &drafts).await.unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].rank, 1);
        assert_eq!(candidates[1].rank, 2);
        assert_eq!(candidates[0].signal_scores(), drafts[0].scores);

        let listed_cands = repo.list_candidates_for_project(&project.id).await.unwrap();
        assert_eq!(listed_cands, candidates);

        let cand_approved = repo
            .update_candidate_status(&candidates[0].id, CandidateStatus::Approved)
            .await
            .unwrap();
        assert_eq!(cand_approved.status, CandidateStatus::Approved);
        assert_eq!(repo.get_candidate(&candidates[0].id).await.unwrap(), cand_approved);

        // Feedback referencing candidate_id with duration_sec=0.0 resolves candidate duration via JOIN.
        repo.record_feedback_and_update_weights(RecordFeedback {
            channel_id: Some("UC123".to_string()),
            platform: "youtube".to_string(),
            category: "gaming".to_string(),
            candidate_id: Some(candidates[0].id.clone()),
            action: FeedbackAction::Approve,
            scores: candidates[0].signal_scores(),
            trim_delta: None,
            transcript_excerpt: "Clipped clutch".to_string(),
            reason: "Clean finish".to_string(),
            duration_sec: 0.0,
        })
        .await
        .unwrap();
        let (examples, _) = repo
            .get_few_shot_examples(Some("UC123"), "gaming", 3)
            .await
            .unwrap();
        assert_eq!(examples.len(), 1);
        assert!((examples[0].duration_sec - 30.0).abs() < 1e-6);

        let clip = repo
            .insert_clip(CreateClip {
                candidate_id: candidates[0].id.clone(),
                project_id: project.id.clone(),
                output_mp4_path: "data/out_1.mp4".to_string(),
                duration_sec: 30.0,
                layout_used: LayoutMode::Split,
                file_size_bytes: 4_500_000,
                render_ms: 8_200,
            })
            .await
            .unwrap();
        assert_eq!(clip.layout_used, LayoutMode::Split);
        assert_eq!(repo.get_clip(&clip.id).await.unwrap(), clip);
        assert_eq!(
            repo.list_clips_for_project(&project.id).await.unwrap(),
            vec![clip]
        );

        let mut settings = HashMap::new();
        settings.insert("gemini_api_key".to_string(), "AIza-test".to_string());
        settings.insert("watermark".to_string(), "@clipperstudio".to_string());
        repo.upsert_settings(&settings).await.unwrap();

        let mut update = HashMap::new();
        update.insert("watermark".to_string(), "@mychannel".to_string());
        repo.upsert_settings(&update).await.unwrap();

        let loaded_settings = repo.get_settings().await.unwrap();
        assert_eq!(
            loaded_settings.get("gemini_api_key").map(String::as_str),
            Some("AIza-test")
        );
        assert_eq!(
            loaded_settings.get("watermark").map(String::as_str),
            Some("@mychannel")
        );

        assert!(matches!(
            repo.get_project("missing").await,
            Err(DbError::NotFound { entity: "project", .. })
        ));
    }

    #[tokio::test]
    async fn foreign_keys_and_invalid_studio_bounds_are_enforced() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        // Inserting a job for a non-existent project fails FK check.
        let fk_err = repo
            .enqueue_job("nonexistent-project", None, JobType::Discover)
            .await;
        assert!(fk_err.is_err());

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=bounds"))
            .await
            .unwrap();
        let inserted = repo
            .insert_candidates(&project.id, &[sample_draft(10.0, 30.0, 0.8)])
            .await
            .unwrap();

        let bad_bounds = repo
            .update_candidate_studio(
                &inserted[0].id,
                CandidateStudioPatch {
                    start_sec: Some(25.0),
                    end_sec: Some(20.0),
                    ..Default::default()
                },
            )
            .await;
        assert!(matches!(bad_bounds, Err(DbError::InvalidInput(_))));
    }

    #[tokio::test]
    async fn delete_project_cascades_and_returns_not_found_when_missing() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=del"))
            .await
            .unwrap();
        let cands = repo
            .insert_candidates(&project.id, &[sample_draft(5.0, 25.0, 0.8)])
            .await
            .unwrap();
        let job = repo
            .enqueue_job_with_stage(&project.id, Some(&cands[0].id), JobType::Prepare, "force")
            .await
            .unwrap();
        assert_eq!(job.stage_msg, "force");

        // Running job can be re-queued on startup recovery
        let claimed = repo.claim_next_queued_job().await.unwrap().unwrap();
        assert_eq!(claimed.status, JobStatus::Running);
        let requeued = repo.requeue_stale_running_jobs().await.unwrap();
        assert_eq!(requeued, 1);

        // Social fields patch cleanly without clearing unrelated fields
        let updated = repo
            .update_candidate_studio(
                &cands[0].id,
                CandidateStudioPatch {
                    social_title: Some("New Title".into()),
                    social_caption: Some("New Caption".into()),
                    hashtags: Some(vec!["#one".into(), "#two".into()]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.social_title, "New Title");
        assert_eq!(updated.social_caption, "New Caption");
        assert_eq!(updated.hashtags, vec!["#one", "#two"]);

        repo.delete_project(&project.id).await.unwrap();
        assert!(matches!(
            repo.get_project(&project.id).await,
            Err(DbError::NotFound { .. })
        ));
        assert!(repo.list_candidates_for_project(&project.id).await.unwrap().is_empty());
        assert!(repo.list_jobs_for_project(&project.id).await.unwrap().is_empty());

        let missing = repo.delete_project(&project.id).await;
        assert!(matches!(missing, Err(DbError::NotFound { .. })));
    }

    #[tokio::test]
    async fn claim_next_queued_job_prioritizes_interactive_over_prewarm_and_promotes_without_duplicates() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=prio"))
            .await
            .unwrap();
        let cands = repo
            .insert_candidates(
                &project.id,
                &[
                    sample_draft(10.0, 30.0, 0.9),
                    sample_draft(40.0, 60.0, 0.8),
                    sample_draft(70.0, 90.0, 0.7),
                ],
            )
            .await
            .unwrap();

        let prewarm_1 = repo
            .enqueue_or_promote_prepare_job(&project.id, &cands[0].id, "prewarm")
            .await
            .unwrap();
        let prewarm_2 = repo
            .enqueue_or_promote_prepare_job(&project.id, &cands[1].id, "prewarm")
            .await
            .unwrap();
        let interactive_3 = repo
            .enqueue_or_promote_prepare_job(&project.id, &cands[2].id, "")
            .await
            .unwrap();

        // Interactive prepare (#3) MUST be claimed ahead of queued prewarm jobs (#1, #2)
        let first = repo.claim_next_queued_job().await.unwrap().unwrap();
        assert_eq!(first.id, interactive_3.id);
        assert_eq!(first.candidate_id.as_deref(), Some(cands[2].id.as_str()));

        // Clicking #2 promotes its queued prewarm job in-place (no duplicate) ahead of #1
        let promoted_2 = repo
            .enqueue_or_promote_prepare_job(&project.id, &cands[1].id, "")
            .await
            .unwrap();
        assert_eq!(promoted_2.id, prewarm_2.id);
        assert_eq!(promoted_2.stage_msg, "");

        let second = repo.claim_next_queued_job().await.unwrap().unwrap();
        assert_eq!(second.id, prewarm_2.id);

        // Requesting normal prepare again while #2 is already running returns the running job without duplicating
        let running_dup = repo
            .enqueue_or_promote_prepare_job(&project.id, &cands[1].id, "")
            .await
            .unwrap();
        assert_eq!(running_dup.id, prewarm_2.id);
        assert_eq!(running_dup.status, JobStatus::Running);

        // Remaining queued prewarm (#1) is claimed last
        let third = repo.claim_next_queued_job().await.unwrap().unwrap();
        assert_eq!(third.id, prewarm_1.id);
        assert_eq!(repo.list_jobs_for_project(&project.id).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn update_candidate_framing_analysis_persists_and_clears_json() {
        use clipper_core::types::{DualSpeakerRects, FaceShot, LayoutMode};

        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=frame"))
            .await
            .unwrap();
        let cands = repo
            .insert_candidates(&project.id, &[sample_draft(5.0, 35.0, 0.85)])
            .await
            .unwrap();
        assert!(cands[0].framing_analysis.is_none());

        let analysis = SliceFramingAnalysis {
            source_width: 1920,
            source_height: 1080,
            slice_duration_sec: 46.0,
            auto_recommended_layout: LayoutMode::Split,
            detected_pip_facecam: Some(NormalizedRect {
                x: 0.0,
                y: 0.54,
                w: 0.28,
                h: 0.26,
            }),
            pip_content_center_x_norm: 0.55,
            detected_dual_speaker: Some(DualSpeakerRects {
                upper: NormalizedRect {
                    x: 0.04,
                    y: 0.08,
                    w: 0.42,
                    h: 0.66,
                },
                lower: NormalizedRect {
                    x: 0.54,
                    y: 0.08,
                    w: 0.42,
                    h: 0.66,
                },
            }),
            face_tracking_shots: vec![FaceShot {
                start_sec: 0.0,
                end_sec: 46.0,
                crop_center_x_norm: Some(0.30),
            }],
            auto_hybrid_shots: vec![FaceShot {
                start_sec: 0.0,
                end_sec: 46.0,
                crop_center_x_norm: None,
            }],
        };

        let updated = repo
            .update_candidate_framing_analysis(&cands[0].id, Some(&analysis))
            .await
            .unwrap();
        assert_eq!(updated.framing_analysis.as_ref(), Some(&analysis));

        let fetched = repo.get_candidate(&cands[0].id).await.unwrap();
        assert_eq!(fetched.framing_analysis.as_ref(), Some(&analysis));

        let cleared = repo
            .update_candidate_framing_analysis(&cands[0].id, None)
            .await
            .unwrap();
        assert!(cleared.framing_analysis.is_none());
    }

    #[tokio::test]
    async fn social_accounts_and_uploads_crud_and_public_masking_work() {
        let pool = DbPool::connect_in_memory().await.unwrap();
        let repo = pool.repo();

        let acc1 = repo
            .upsert_social_account(UpsertSocialAccount {
                platform: "tiktok".into(),
                open_id: "open_123".into(),
                display_name: "Akun Podcast".into(),
                avatar_url: "https://example.com/a.jpg".into(),
                access_token: "secret_access_1".into(),
                refresh_token: "secret_refresh_1".into(),
                expires_at: "2026-12-21T00:00:00Z".into(),
                refresh_expires_at: "2027-12-20T00:00:00Z".into(),
                scopes: "user.info.basic,video.upload".into(),
            })
            .await
            .unwrap();

        // Upserting same (platform, open_id) updates tokens in place without duplicating
        let acc1_updated = repo
            .upsert_social_account(UpsertSocialAccount {
                platform: "tiktok".into(),
                open_id: "open_123".into(),
                display_name: "Akun Podcast Updated".into(),
                avatar_url: "https://example.com/b.jpg".into(),
                access_token: "secret_access_2".into(),
                refresh_token: "secret_refresh_2".into(),
                expires_at: "2026-12-22T00:00:00Z".into(),
                refresh_expires_at: "2027-12-21T00:00:00Z".into(),
                scopes: "user.info.basic,video.upload,video.publish".into(),
            })
            .await
            .unwrap();
        assert_eq!(acc1.id, acc1_updated.id);
        assert_eq!(acc1_updated.display_name, "Akun Podcast Updated");

        let public_json = serde_json::to_value(acc1_updated.to_public()).unwrap();
        assert!(public_json.get("access_token").is_none());
        assert!(public_json.get("refresh_token").is_none());
        assert_eq!(public_json["display_name"], "Akun Podcast Updated");

        let accounts = repo.list_social_accounts(Some("tiktok")).await.unwrap();
        assert_eq!(accounts.len(), 1);

        let project = repo
            .create_project(CreateProject::new("https://youtube.com/watch?v=tt"))
            .await
            .unwrap();
        let cands = repo
            .insert_candidates(&project.id, &[sample_draft(0.0, 20.0, 0.9)])
            .await
            .unwrap();

        let upload = repo
            .create_social_upload(CreateSocialUpload {
                project_id: project.id.clone(),
                candidate_id: cands[0].id.clone(),
                clip_id: None,
                account_id: acc1.id.clone(),
                platform: "tiktok".into(),
                mode: TikTokPublishMode::Inbox,
                status: SocialUploadStatus::QueuedRender,
                caption: "Judul #fyp".into(),
                privacy_level: None,
                disable_comment: false,
                disable_duet: false,
                disable_stitch: false,
                progress_pct: 0,
                stage_msg: "Menunggu render...".into(),
            })
            .await
            .unwrap();

        let queued = repo
            .list_queued_render_uploads_for_candidate(&cands[0].id)
            .await
            .unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].id, upload.id);

        let updated = repo
            .update_social_upload(
                &upload.id,
                SocialUploadUpdate {
                    status: Some(SocialUploadStatus::InboxReady),
                    publish_id: Some("v_inbox_01".into()),
                    progress_pct: Some(100),
                    stage_msg: Some("Terkirim ke Inbox".into()),
                    clear_error: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.status, SocialUploadStatus::InboxReady);
        assert_eq!(updated.publish_id.as_deref(), Some("v_inbox_01"));
        assert_eq!(updated.progress_pct, 100);

        let queued_after = repo
            .list_queued_render_uploads_for_candidate(&cands[0].id)
            .await
            .unwrap();
        assert!(queued_after.is_empty());

        repo.delete_social_account(&acc1.id).await.unwrap();
        assert!(repo.list_social_accounts(Some("tiktok")).await.unwrap().is_empty());
        assert!(repo
            .list_social_uploads_for_project(&project.id)
            .await
            .unwrap()
            .is_empty());
    }
}
