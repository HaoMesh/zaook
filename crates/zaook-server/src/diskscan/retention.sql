CREATE TABLE IF NOT EXISTS disk_retention (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    days INTEGER NOT NULL CHECK (days BETWEEN 0 AND 365)
);

-- Keep the recovery manifest even if an account is removed. User IDs are
-- AUTOINCREMENT; a missing owner cannot authorize scheduled work.
CREATE TABLE IF NOT EXISTS disk_quarantine (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 32 AND id NOT GLOB '*[^0-9a-f]*'),
    user_id INTEGER NOT NULL,
    original TEXT NOT NULL,
    stamp TEXT NOT NULL,
    allocated INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER,
    status TEXT NOT NULL CHECK (status IN ('moving','stored','restoring','purging','restored','purged','expired','failed')),
    updated_at INTEGER NOT NULL,
    before_bytes INTEGER,
    after_bytes INTEGER,
    error TEXT
);
CREATE INDEX IF NOT EXISTS disk_quarantine_owner ON disk_quarantine(user_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS disk_quarantine_due ON disk_quarantine(expires_at) WHERE status = 'stored' AND expires_at IS NOT NULL;
