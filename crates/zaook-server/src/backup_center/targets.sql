CREATE TABLE IF NOT EXISTS backup_targets (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id           INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind              TEXT NOT NULL CHECK (kind IN ('s3', 'webdav')),
    name              TEXT NOT NULL,
    config_json       TEXT NOT NULL,
    secret_enc        TEXT NOT NULL DEFAULT '',
    enabled           INTEGER NOT NULL DEFAULT 1,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    last_check_at     INTEGER,
    last_check_status TEXT,
    last_check_detail TEXT,
    UNIQUE(user_id, name)
);
CREATE INDEX IF NOT EXISTS idx_backup_targets_user ON backup_targets(user_id, id DESC);

CREATE TABLE IF NOT EXISTS backup_remote_copies (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    backup_id   INTEGER NOT NULL REFERENCES backup_jobs(id) ON DELETE CASCADE,
    target_id   INTEGER NOT NULL REFERENCES backup_targets(id) ON DELETE CASCADE,
    remote_key  TEXT NOT NULL,
    size_bytes  INTEGER NOT NULL,
    sha256      TEXT NOT NULL,
    uploaded_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_backup_remote_copies_backup ON backup_remote_copies(backup_id);
CREATE INDEX IF NOT EXISTS idx_backup_remote_copies_target ON backup_remote_copies(target_id);
