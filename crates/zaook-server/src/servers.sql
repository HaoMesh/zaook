CREATE TABLE IF NOT EXISTS servers (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    host            TEXT NOT NULL,
    port            INTEGER NOT NULL DEFAULT 22 CHECK (port >= 1 AND port <= 65535),
    username        TEXT NOT NULL,
    auth_kind       TEXT NOT NULL DEFAULT 'key' CHECK (auth_kind IN ('key')),
    private_key_enc TEXT NOT NULL DEFAULT '',
    group_name      TEXT NOT NULL DEFAULT '',
    enabled         INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    inspect_interval_secs INTEGER NOT NULL DEFAULT 0 CHECK (inspect_interval_secs IN (0) OR (inspect_interval_secs BETWEEN 60 AND 86400)),
    last_inspect_at INTEGER,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    last_check_at   INTEGER,
    last_status     TEXT NOT NULL DEFAULT 'unknown' CHECK (last_status IN ('unknown', 'ok', 'error')),
    last_detail     TEXT NOT NULL DEFAULT '',
    UNIQUE (user_id, name)
);
CREATE INDEX IF NOT EXISTS idx_servers_user ON servers(user_id, id DESC);

CREATE TABLE IF NOT EXISTS server_inspections (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    server_id  INTEGER NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status     TEXT NOT NULL CHECK (status IN ('ok', 'error')),
    data_json  TEXT NOT NULL DEFAULT '{}',
    error      TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_server_inspections_server ON server_inspections(server_id, id DESC);
