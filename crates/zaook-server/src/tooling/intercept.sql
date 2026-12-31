CREATE TABLE IF NOT EXISTS tool_intercept_rules (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('tool', 'argv_prefix')),
    pattern    TEXT NOT NULL,
    action     TEXT NOT NULL CHECK (action IN ('ask', 'deny')),
    enabled    INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at INTEGER NOT NULL,
    UNIQUE(user_id, kind, pattern)
);

-- A per-owner generation also invalidates a pending approval after edit + undo.
CREATE TABLE IF NOT EXISTS tool_gate_revisions (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS tool_rule_added AFTER INSERT ON tool_intercept_rules BEGIN
    INSERT INTO tool_gate_revisions VALUES (NEW.user_id, 1)
    ON CONFLICT(user_id) DO UPDATE SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS tool_rule_changed AFTER UPDATE ON tool_intercept_rules BEGIN
    UPDATE tool_gate_revisions SET revision = revision + 1 WHERE user_id = NEW.user_id;
END;
CREATE TRIGGER IF NOT EXISTS tool_rule_removed AFTER DELETE ON tool_intercept_rules BEGIN
    UPDATE tool_gate_revisions SET revision = revision + 1 WHERE user_id = OLD.user_id;
END;

-- Keep historical IDs when a rule, bot or run is removed.
CREATE TABLE IF NOT EXISTS tool_gate_decisions (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id         INTEGER NOT NULL,
    run_id         INTEGER NOT NULL,
    tool_id        TEXT NOT NULL,
    rule_id        INTEGER,
    decision       TEXT NOT NULL CHECK (decision IN ('allow','deny','ask')),
    decided_by     TEXT NOT NULL CHECK (decided_by IN ('human','rule','system')),
    arguments_hash TEXT NOT NULL,
    created_at     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tool_gate_decisions_user ON tool_gate_decisions(user_id, id DESC);
