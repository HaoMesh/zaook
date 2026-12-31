CREATE TABLE IF NOT EXISTS backup_drill_schedules (
    owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    job_id INTEGER NOT NULL REFERENCES backup_jobs(id) ON DELETE CASCADE,
    interval_days INTEGER NOT NULL CHECK (interval_days IN (1, 7, 30)),
    next_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, job_id)
);
CREATE INDEX IF NOT EXISTS backup_drill_due ON backup_drill_schedules(next_at);

-- Keep the report available when retention removes the source archive.
CREATE TABLE IF NOT EXISTS backup_drill_reports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    job_id INTEGER NOT NULL,
    report_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS backup_drill_history ON backup_drill_reports(owner_id, id DESC);
