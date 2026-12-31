CREATE TABLE IF NOT EXISTS security_findings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code TEXT NOT NULL,
    title TEXT NOT NULL,
    severity TEXT NOT NULL CHECK (severity IN ('critical', 'high', 'medium', 'low', 'info')),
    evidence TEXT NOT NULL,
    poe TEXT NOT NULL CHECK (poe IN ('direct', 'inferred', 'unknown')),
    status TEXT NOT NULL CHECK (status IN ('open', 'verified', 'fixed', 'cannot_confirm', 'ignored')),
    first_seen_at INTEGER NOT NULL,
    last_checked_at INTEGER NOT NULL,
    retest_count INTEGER NOT NULL DEFAULT 0,
    notes TEXT NOT NULL DEFAULT '',
    UNIQUE (user_id, code)
);
CREATE INDEX IF NOT EXISTS security_findings_user_status_severity
    ON security_findings(user_id, status, severity);
CREATE INDEX IF NOT EXISTS security_findings_user_checked
    ON security_findings(user_id, last_checked_at DESC);

CREATE TABLE IF NOT EXISTS security_finding_retests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    finding_id INTEGER NOT NULL REFERENCES security_findings(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    outcome TEXT NOT NULL CHECK (outcome IN ('still_reproducible', 'fixed', 'cannot_confirm')),
    evidence TEXT NOT NULL,
    scan_id INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS security_finding_retests_finding
    ON security_finding_retests(finding_id, id DESC);
CREATE INDEX IF NOT EXISTS security_finding_retests_user
    ON security_finding_retests(user_id, id DESC);
