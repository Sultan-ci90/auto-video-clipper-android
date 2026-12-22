-- Auto Video Clipper Studio initial SQLite schema

CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    source_url TEXT NOT NULL,
    platform TEXT NOT NULL,
    channel_id TEXT,
    channel_name TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    duration_sec REAL NOT NULL DEFAULT 0.0,
    category TEXT NOT NULL DEFAULT 'general',
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'discovering', 'awaiting_review', 'rendering', 'done', 'failed')),
    auto_render_top_n INTEGER NOT NULL DEFAULT 0,
    translate_lang TEXT,
    default_layout TEXT NOT NULL DEFAULT 'auto',
    source_video_path TEXT,
    audio_path TEXT,
    transcript_json TEXT,
    error_msg TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS candidates (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    rank INTEGER NOT NULL,
    start_sec REAL NOT NULL,
    end_sec REAL NOT NULL,
    final_score REAL NOT NULL,
    llm_score REAL NOT NULL,
    audio_score REAL NOT NULL,
    chat_score REAL,
    reason TEXT NOT NULL,
    hook_banner TEXT NOT NULL,
    social_title TEXT NOT NULL,
    social_caption TEXT NOT NULL,
    hashtags_json TEXT NOT NULL DEFAULT '[]',
    suggested_layout TEXT NOT NULL DEFAULT 'auto',
    facecam_rect_json TEXT,
    subtitle_cues_json TEXT,
    cues_locked INTEGER NOT NULL DEFAULT 0 CHECK (cues_locked IN (0, 1)),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'rejected', 'rendering', 'rendered')),
    slice_video_path TEXT,
    actual_slice_start_sec REAL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS clips (
    id TEXT PRIMARY KEY,
    candidate_id TEXT NOT NULL REFERENCES candidates(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    output_mp4_path TEXT NOT NULL,
    duration_sec REAL NOT NULL,
    layout_used TEXT NOT NULL,
    file_size_bytes INTEGER NOT NULL,
    render_ms INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS feedback_events (
    id TEXT PRIMARY KEY,
    channel_id TEXT,
    platform TEXT NOT NULL,
    category TEXT NOT NULL,
    candidate_id TEXT,
    action TEXT NOT NULL CHECK (action IN ('approve', 'reject', 'trim')),
    llm_score REAL NOT NULL,
    audio_score REAL NOT NULL,
    chat_score REAL,
    start_delta_sec REAL,
    end_delta_sec REAL,
    transcript_excerpt TEXT NOT NULL,
    reason TEXT NOT NULL,
    duration_sec REAL NOT NULL DEFAULT 0.0,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS channel_profiles (
    profile_key TEXT PRIMARY KEY,
    w_llm REAL NOT NULL,
    w_audio REAL NOT NULL,
    w_chat REAL NOT NULL,
    mean_start_delta REAL NOT NULL DEFAULT 0.0,
    mean_end_delta REAL NOT NULL DEFAULT 0.0,
    sample_count INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    candidate_id TEXT REFERENCES candidates(id) ON DELETE CASCADE,
    job_type TEXT NOT NULL CHECK (job_type IN ('discover', 'prepare', 'render')),
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'done', 'failed')),
    progress_pct INTEGER NOT NULL DEFAULT 0,
    stage_msg TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0,
    error_msg TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_jobs_status_created
    ON jobs(status, created_at);

CREATE INDEX IF NOT EXISTS idx_candidates_project
    ON candidates(project_id, rank);

CREATE INDEX IF NOT EXISTS idx_feedback_channel_cat
    ON feedback_events(channel_id, category, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_clips_project
    ON clips(project_id, created_at DESC);
