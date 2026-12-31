CREATE TABLE IF NOT EXISTS hub_channels (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind           TEXT NOT NULL CHECK (kind IN ('telegram', 'feishu', 'slack', 'github', 'mcp')),
    name           TEXT NOT NULL,
    config_enc     TEXT NOT NULL CHECK (config_enc <> ''),
    updated_at     INTEGER NOT NULL,
    preview_hash   TEXT,
    preview_until  INTEGER
);
CREATE INDEX IF NOT EXISTS idx_hub_channels_user ON hub_channels(user_id, id DESC);
