-- Additional observations are separate from the user's declared quota.
CREATE TABLE IF NOT EXISTS muse_allowances (
    connection_id INTEGER PRIMARY KEY REFERENCES connections(id) ON DELETE CASCADE,
    observed_ms INTEGER NOT NULL,
    allowance_json TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('file','import'))
);

CREATE TABLE IF NOT EXISTS connection_usage (
    connection_id INTEGER PRIMARY KEY REFERENCES connections(id) ON DELETE CASCADE,
    imported_at INTEGER,
    token_expires_at INTEGER,
    api_remaining INTEGER,
    api_limit INTEGER,
    api_window INTEGER,
    api_resets_at INTEGER
);

CREATE TABLE IF NOT EXISTS connection_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    connection_id INTEGER NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    status TEXT NOT NULL,
    health TEXT NOT NULL,
    detail TEXT NOT NULL,
    recorded_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_connection_history_recent ON connection_history(connection_id, id DESC);

-- Only the active episode for each threshold is retained. Its stable id also
-- deduplicates retries between inbox delivery and acknowledgement.
CREATE TABLE IF NOT EXISTS connection_reminders (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    connection_id INTEGER NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    threshold TEXT NOT NULL,
    level TEXT NOT NULL CHECK (level IN ('warning','error')),
    title TEXT NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0 CHECK (delivered IN (0,1)),
    UNIQUE(connection_id, kind)
);
