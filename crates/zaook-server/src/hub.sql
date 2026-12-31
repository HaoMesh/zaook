-- Hub domain: bots, memory, triggers, approvals, tool calls and hub events.
-- Loaded by the current schema snapshot after connections.sql.

CREATE TABLE IF NOT EXISTS bots (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id             INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name                TEXT NOT NULL,
    enabled             INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    runtime             TEXT NOT NULL DEFAULT 'local',
    connection_id       INTEGER REFERENCES connections(id) ON DELETE RESTRICT,
    tools_json          TEXT NOT NULL DEFAULT '[]',
    connection_ids_json TEXT NOT NULL DEFAULT '[]',
    description         TEXT NOT NULL DEFAULT '',
    instructions        TEXT NOT NULL DEFAULT '',
    skills_json         TEXT NOT NULL DEFAULT '[]',
    memory_enabled      INTEGER NOT NULL DEFAULT 1 CHECK (memory_enabled IN (0, 1)),
    max_tool_calls      INTEGER NOT NULL DEFAULT 20 CHECK (max_tool_calls BETWEEN 1 AND 100),
    created_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL,
    UNIQUE(user_id, name)
);
CREATE INDEX IF NOT EXISTS idx_bots_user ON bots(user_id, id);

CREATE TABLE IF NOT EXISTS bot_connections (
    bot_id         INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    connection_id  INTEGER NOT NULL REFERENCES connections(id) ON DELETE RESTRICT,
    PRIMARY KEY (bot_id, connection_id)
);
CREATE INDEX IF NOT EXISTS idx_bot_connections_account ON bot_connections(connection_id);

CREATE TABLE IF NOT EXISTS bot_sessions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id      INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title       TEXT NOT NULL,
    summary     TEXT NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_sessions_bot ON bot_sessions(user_id, bot_id, id DESC);

CREATE TABLE IF NOT EXISTS bot_runs (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id              INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    session_id          INTEGER NOT NULL REFERENCES bot_sessions(id) ON DELETE CASCADE,
    user_id             INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status              TEXT NOT NULL,
    runtime             TEXT NOT NULL,
    content             TEXT NOT NULL DEFAULT '',
    output              TEXT NOT NULL DEFAULT '',
    destination         TEXT NOT NULL DEFAULT '',
    events_json         TEXT NOT NULL DEFAULT '[]',
    tools_json          TEXT NOT NULL DEFAULT '[]',
    connection_ids_json TEXT NOT NULL DEFAULT '[]',
    tool_params_json    TEXT NOT NULL DEFAULT '{}',
    approval_id         INTEGER,
    trigger             TEXT NOT NULL DEFAULT 'manual'
        CHECK (trigger IN ('manual', 'schedule', 'health', 'retry')),
    trigger_id          INTEGER,
    retry_of            INTEGER,
    skill_id            TEXT NOT NULL DEFAULT '',
    created_at          INTEGER NOT NULL,
    finished_at         INTEGER
);
CREATE INDEX IF NOT EXISTS idx_bot_runs_session ON bot_runs(user_id, session_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_bot_runs_status ON bot_runs(status, created_at);
CREATE INDEX IF NOT EXISTS idx_bot_runs_trigger ON bot_runs(trigger_id, status);

CREATE TABLE IF NOT EXISTS bot_memory (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id        INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    session_id    INTEGER REFERENCES bot_sessions(id) ON DELETE SET NULL,
    kind          TEXT NOT NULL DEFAULT 'fact'
        CHECK (kind IN ('fact', 'preference', 'summary', 'instruction')),
    content       TEXT NOT NULL,
    source_run_id INTEGER,
    pinned        INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_memory_bot ON bot_memory(user_id, bot_id, id DESC);

CREATE TABLE IF NOT EXISTS bot_triggers (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id        INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('interval', 'health')),
    enabled       INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    interval_secs INTEGER,
    check_ids_json TEXT NOT NULL DEFAULT '[]',
    condition     TEXT NOT NULL DEFAULT 'any_alert'
        CHECK (condition IN ('any_alert', 'any_critical')),
    cooldown_secs INTEGER NOT NULL DEFAULT 1800,
    task          TEXT NOT NULL DEFAULT '',
    session_id    INTEGER REFERENCES bot_sessions(id) ON DELETE SET NULL,
    last_fired_at INTEGER,
    next_run_at   INTEGER,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    UNIQUE(bot_id, name)
);
CREATE INDEX IF NOT EXISTS idx_bot_triggers_due ON bot_triggers(enabled, next_run_at);
CREATE INDEX IF NOT EXISTS idx_bot_triggers_bot ON bot_triggers(user_id, bot_id, id DESC);

CREATE TABLE IF NOT EXISTS bot_approvals (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id              INTEGER NOT NULL REFERENCES bot_runs(id) ON DELETE CASCADE,
    bot_id              INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    user_id             INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind                TEXT NOT NULL DEFAULT 'model_share'
        CHECK (kind IN ('model_share', 'tool_call')),
    status              TEXT NOT NULL
        CHECK (status IN ('pending', 'approved', 'denied', 'expired')),
    runtime             TEXT NOT NULL DEFAULT '',
    destination         TEXT NOT NULL DEFAULT '',
    tool_id             TEXT NOT NULL DEFAULT '',
    classification      TEXT NOT NULL DEFAULT 'read'
        CHECK (classification IN ('read', 'write', 'sensitive_write')),
    params_json         TEXT NOT NULL DEFAULT '{}',
    summary             TEXT NOT NULL DEFAULT '',
    connection_id       INTEGER,
    connection_revision INTEGER,
    arguments_hash      TEXT NOT NULL DEFAULT '',
    prompt              TEXT NOT NULL DEFAULT '',
    created_at          INTEGER NOT NULL,
    expires_at          INTEGER NOT NULL,
    decided_at          INTEGER
);
CREATE INDEX IF NOT EXISTS idx_bot_approvals_user ON bot_approvals(user_id, status, id DESC);

CREATE TABLE IF NOT EXISTS bot_tool_calls (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id          INTEGER NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    run_id          INTEGER NOT NULL REFERENCES bot_runs(id) ON DELETE CASCADE,
    tool_id         TEXT NOT NULL,
    classification  TEXT NOT NULL
        CHECK (classification IN ('read', 'write', 'sensitive_write')),
    status          TEXT NOT NULL
        CHECK (status IN ('succeeded', 'failed', 'unknown', 'needs_approval', 'denied', 'cancelled')),
    idempotency_key TEXT NOT NULL DEFAULT '',
    arguments_hash  TEXT NOT NULL DEFAULT '',
    summary         TEXT NOT NULL DEFAULT '',
    alert           TEXT NOT NULL DEFAULT '',
    evidence_json   TEXT NOT NULL DEFAULT '[]',
    started_at      INTEGER NOT NULL,
    finished_at     INTEGER
);
CREATE INDEX IF NOT EXISTS idx_bot_tool_calls_run ON bot_tool_calls(run_id, id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_bot_tool_calls_idem
    ON bot_tool_calls(user_id, idempotency_key) WHERE idempotency_key <> '';

CREATE TABLE IF NOT EXISTS hub_events (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL,
    title         TEXT NOT NULL,
    detail        TEXT NOT NULL DEFAULT '',
    level         TEXT NOT NULL DEFAULT 'info' CHECK (level IN ('info', 'warning', 'error')),
    bot_id        INTEGER,
    run_id        INTEGER,
    approval_id   INTEGER,
    connection_id INTEGER,
    trigger_id    INTEGER,
    dedupe_key    TEXT NOT NULL DEFAULT '',
    read_at       INTEGER,
    created_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_events_user ON hub_events(user_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_hub_events_unread ON hub_events(user_id, read_at, id DESC);
CREATE INDEX IF NOT EXISTS idx_hub_events_dedupe ON hub_events(user_id, dedupe_key);
