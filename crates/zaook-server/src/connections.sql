CREATE TABLE IF NOT EXISTS connections (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL CHECK (kind IN ('cloudflare', 'muse', 'bot', 'llm')),
    name        TEXT NOT NULL,
    account     TEXT NOT NULL DEFAULT '',
    enabled     INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    model       TEXT NOT NULL DEFAULT '',
    token_enc   TEXT NOT NULL DEFAULT '',
    quota_used  INTEGER,
    quota_limit INTEGER,
    quota_unit  TEXT NOT NULL DEFAULT '次',
    quota_period TEXT NOT NULL DEFAULT 'none' CHECK (quota_period IN ('none', 'day', 'month', 'one_time')),
    quota_reset_on TEXT,
    quota_source TEXT NOT NULL DEFAULT 'manual' CHECK (quota_source IN ('manual', 'api')),
    resource_scope TEXT NOT NULL DEFAULT '',
    expires_on  TEXT,
    status      TEXT NOT NULL,
    checked_at  INTEGER,
    zone_count  INTEGER,
    active_zones INTEGER,
    revision    INTEGER NOT NULL DEFAULT 1,
    CHECK ((kind IN ('cloudflare', 'llm')) = (token_enc <> '')),
    CHECK ((kind = 'llm') = (model <> ''))
);
CREATE INDEX IF NOT EXISTS idx_connections_user ON connections(user_id, id);

CREATE TABLE IF NOT EXISTS connection_checks (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    connection_id INTEGER NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    status        TEXT NOT NULL,
    health        TEXT NOT NULL,
    detail        TEXT NOT NULL DEFAULT '',
    checked_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_connection_checks_conn ON connection_checks(connection_id, id DESC);
