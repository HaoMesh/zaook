-- Webhook IDs never refer to the scheduler's bot_triggers.
CREATE TABLE IF NOT EXISTS bot_hooks (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id        INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    enabled       INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    cooldown_secs INTEGER NOT NULL CHECK (cooldown_secs BETWEEN 60 AND 86400),
    task          TEXT NOT NULL,
    UNIQUE (bot_id, name)
);

-- Keep the receipt even when its Bot session is deleted. A NULL run_id
-- reserves the event across the asynchronous hand-off to the Bot runner.
CREATE TABLE IF NOT EXISTS bot_hook_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    hook_id    INTEGER NOT NULL REFERENCES bot_hooks(id) ON DELETE CASCADE,
    event_hash TEXT NOT NULL,
    claimed_at INTEGER NOT NULL,
    run_id     INTEGER,
    UNIQUE (hook_id, event_hash)
);
CREATE INDEX IF NOT EXISTS idx_bot_hook_events_latest ON bot_hook_events(hook_id, id DESC);
