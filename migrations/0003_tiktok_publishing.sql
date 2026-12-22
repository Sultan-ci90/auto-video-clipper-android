-- Multi-account social publishing (TikTok OAuth2 accounts and upload queue/history)

CREATE TABLE IF NOT EXISTS social_accounts (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL DEFAULT 'tiktok',
    open_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    avatar_url TEXT NOT NULL DEFAULT '',
    access_token TEXT NOT NULL,
    refresh_token TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    refresh_expires_at TEXT NOT NULL,
    scopes TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(platform, open_id)
);

CREATE TABLE IF NOT EXISTS social_uploads (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    candidate_id TEXT NOT NULL REFERENCES candidates(id) ON DELETE CASCADE,
    clip_id TEXT REFERENCES clips(id) ON DELETE SET NULL,
    account_id TEXT NOT NULL REFERENCES social_accounts(id) ON DELETE CASCADE,
    platform TEXT NOT NULL DEFAULT 'tiktok',
    mode TEXT NOT NULL CHECK (mode IN ('inbox', 'direct')),
    status TEXT NOT NULL CHECK (status IN (
        'queued_render', 'initializing', 'uploading', 'processing',
        'inbox_ready', 'published', 'failed'
    )),
    caption TEXT NOT NULL DEFAULT '',
    privacy_level TEXT,
    disable_comment INTEGER NOT NULL DEFAULT 0,
    disable_duet INTEGER NOT NULL DEFAULT 0,
    disable_stitch INTEGER NOT NULL DEFAULT 0,
    publish_id TEXT,
    progress_pct INTEGER NOT NULL DEFAULT 0,
    stage_msg TEXT NOT NULL DEFAULT '',
    error_msg TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_social_uploads_candidate
    ON social_uploads(candidate_id, created_at DESC);
