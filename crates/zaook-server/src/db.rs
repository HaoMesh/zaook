use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::{
    alert::{
        AlertEventRecord, AlertRule, ChannelConfig, NotifyChannel, ProcessSnapshotRow, RuleInput,
    },
    config::{ensure_dir, parent_dir},
    error::AppError,
    metrics::history::MetricPoint,
    notify::{AlertEvent, AlertEventRow},
};

#[allow(dead_code)]
pub const DEFAULT_THEME_KEY: &str = "ui.theme";
#[allow(dead_code)]
pub const DEFAULT_THEME_VALUE: &str = "system";
pub const ONBOARDING_KEY: &str = "onboarding.completed";

/// Ordered schema migrations. Append only; never edit an applied entry.
const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        r#"
CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY NOT NULL,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT OR IGNORE INTO settings (key, value, updated_at)
VALUES ('ui.theme', 'system', CAST(strftime('%s', 'now') AS INTEGER));
"#,
    ),
    (
        2,
        r#"
CREATE TABLE IF NOT EXISTS users (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    username      TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role          TEXT NOT NULL DEFAULT 'admin',
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    id             TEXT PRIMARY KEY NOT NULL,
    user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash     TEXT NOT NULL UNIQUE,
    csrf_token     TEXT NOT NULL,
    ip             TEXT NOT NULL,
    user_agent     TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    last_active_at INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at);
CREATE TABLE IF NOT EXISTS audit_logs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    actor       TEXT NOT NULL,
    ip          TEXT NOT NULL,
    action      TEXT NOT NULL,
    target      TEXT NOT NULL,
    result      TEXT NOT NULL,
    detail      TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_logs_created_at ON audit_logs(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_audit_logs_action ON audit_logs(action);
INSERT OR IGNORE INTO settings (key, value, updated_at)
VALUES ('onboarding.completed', 'false', CAST(strftime('%s', 'now') AS INTEGER));
"#,
    ),
    (
        3,
        r#"
CREATE TABLE IF NOT EXISTS module_states (
    id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    config_json TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL
);
"#,
    ),
    (
        4,
        r#"
CREATE TABLE IF NOT EXISTS metric_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    cpu_percent REAL NOT NULL,
    mem_used_bytes INTEGER NOT NULL,
    mem_total_bytes INTEGER NOT NULL,
    load1 REAL NOT NULL,
    net_rx_bytes INTEGER NOT NULL,
    net_tx_bytes INTEGER NOT NULL,
    disk_used_bytes INTEGER NOT NULL,
    disk_total_bytes INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_metric_samples_ts ON metric_samples (ts);
"#,
    ),
    (
        5,
        r#"
CREATE TABLE IF NOT EXISTS alert_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts         INTEGER NOT NULL,
    kind       TEXT NOT NULL,
    event      TEXT NOT NULL,
    value      REAL NOT NULL,
    threshold  REAL NOT NULL,
    sent       INTEGER NOT NULL DEFAULT 0,
    failed     INTEGER NOT NULL DEFAULT 0,
    detail     TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_alert_events_created_at ON alert_events(created_at DESC);
"#,
    ),
    (
        6,
        r#"
ALTER TABLE metric_samples ADD COLUMN top_procs TEXT NOT NULL DEFAULT '[]';
"#,
    ),
    (
        7,
        r#"
CREATE TABLE IF NOT EXISTS app_plans (
    id         TEXT PRIMARY KEY NOT NULL,
    actor      TEXT NOT NULL,
    app_id     TEXT NOT NULL,
    variant_id TEXT NOT NULL,
    driver     TEXT NOT NULL,
    action     TEXT NOT NULL,
    executable INTEGER NOT NULL,
    digest     TEXT NOT NULL,
    plan_json  TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_app_plans_expires_at ON app_plans(expires_at);

CREATE TABLE IF NOT EXISTS app_operations (
    id              TEXT PRIMARY KEY NOT NULL,
    plan_id         TEXT NOT NULL UNIQUE,
    task_id         TEXT NOT NULL,
    app_id          TEXT NOT NULL,
    variant_id      TEXT NOT NULL,
    action          TEXT NOT NULL,
    actor           TEXT NOT NULL,
    state           TEXT NOT NULL,
    error           TEXT NOT NULL DEFAULT '',
    idempotency_key TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_app_operations_actor_idem
    ON app_operations(actor, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_app_operations_created_at
    ON app_operations(created_at DESC);

CREATE TABLE IF NOT EXISTS app_operation_steps (
    operation_id TEXT NOT NULL,
    step_index   INTEGER NOT NULL,
    name         TEXT NOT NULL,
    state        TEXT NOT NULL,
    receipt      TEXT NOT NULL DEFAULT '',
    error        TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (operation_id, step_index),
    FOREIGN KEY (operation_id) REFERENCES app_operations(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS app_metadata (
    key        TEXT PRIMARY KEY NOT NULL,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
"#,
    ),
    (
        8,
        r#"
CREATE TABLE IF NOT EXISTS app_instances (
    id           TEXT PRIMARY KEY NOT NULL,
    app_id       TEXT NOT NULL,
    variant_id   TEXT NOT NULL,
    driver       TEXT NOT NULL,
    ownership    TEXT NOT NULL,
    display_name TEXT NOT NULL,
    version      TEXT NOT NULL DEFAULT '',
    config_json  TEXT NOT NULL DEFAULT '{}',
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_app_instances_app_id ON app_instances(app_id);
"#,
    ),
    (
        9,
        r#"
ALTER TABLE users ADD COLUMN totp_secret TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN totp_enabled INTEGER NOT NULL DEFAULT 0;
"#,
    ),
    (
        10,
        r#"
CREATE TABLE IF NOT EXISTS websites (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL UNIQUE,
    domains     TEXT NOT NULL,
    kind        TEXT NOT NULL,
    root_dir    TEXT NOT NULL DEFAULT '',
    upstream    TEXT NOT NULL DEFAULT '',
    listen_port INTEGER NOT NULL DEFAULT 80,
    ssl_cert    TEXT NOT NULL DEFAULT '',
    ssl_key     TEXT NOT NULL DEFAULT '',
    enabled     INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
"#,
    ),
    (
        11,
        r#"
CREATE TABLE IF NOT EXISTS database_instances (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL UNIQUE,
    driver        TEXT NOT NULL,
    host          TEXT NOT NULL DEFAULT '',
    port          INTEGER NOT NULL DEFAULT 0,
    username      TEXT NOT NULL DEFAULT '',
    password      TEXT NOT NULL DEFAULT '',
    database_path TEXT NOT NULL DEFAULT '',
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
"#,
    ),
    (
        12,
        r#"
CREATE TABLE IF NOT EXISTS mail_domains (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    domain     TEXT NOT NULL UNIQUE,
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS mail_mailboxes (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    domain_id     INTEGER NOT NULL REFERENCES mail_domains(id) ON DELETE CASCADE,
    local_part    TEXT NOT NULL,
    password_hash TEXT NOT NULL DEFAULT '',
    quota_mb      INTEGER NOT NULL DEFAULT 1024,
    enabled       INTEGER NOT NULL DEFAULT 1,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    UNIQUE(domain_id, local_part)
);
CREATE INDEX IF NOT EXISTS idx_mail_mailboxes_domain_id ON mail_mailboxes(domain_id);
"#,
    ),
    (
        13,
        r#"
CREATE TABLE IF NOT EXISTS ftp_accounts (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    username      TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    home_dir      TEXT NOT NULL,
    permissions   TEXT NOT NULL DEFAULT 'read',
    allowed_ips   TEXT NOT NULL DEFAULT '',
    enabled       INTEGER NOT NULL DEFAULT 1,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ftp_accounts_username ON ftp_accounts(username);
"#,
    ),
    (
        14,
        r#"
CREATE TABLE IF NOT EXISTS backup_jobs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    kind        TEXT NOT NULL,
    target_id   TEXT NOT NULL DEFAULT '',
    name        TEXT NOT NULL,
    filename    TEXT NOT NULL UNIQUE,
    size_bytes  INTEGER NOT NULL DEFAULT 0,
    status      TEXT NOT NULL DEFAULT 'completed',
    created_at  INTEGER NOT NULL,
    finished_at INTEGER,
    note        TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_backup_jobs_created_at ON backup_jobs(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_backup_jobs_kind ON backup_jobs(kind);
"#,
    ),
    (
        15,
        r#"
CREATE TABLE IF NOT EXISTS cron_jobs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    kind          TEXT NOT NULL,
    name          TEXT NOT NULL,
    schedule      TEXT NOT NULL,
    enabled       INTEGER NOT NULL DEFAULT 1,
    params_json   TEXT NOT NULL DEFAULT '{}',
    timeout_secs  INTEGER NOT NULL DEFAULT 300,
    last_status   TEXT,
    last_run_at   INTEGER,
    last_run_id   INTEGER,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cron_jobs_enabled ON cron_jobs(enabled);
CREATE TABLE IF NOT EXISTS cron_run_logs (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id       INTEGER NOT NULL REFERENCES cron_jobs(id) ON DELETE CASCADE,
    started_at   INTEGER NOT NULL,
    finished_at  INTEGER,
    status       TEXT NOT NULL,
    exit_code    INTEGER,
    stdout       TEXT NOT NULL DEFAULT '',
    stderr       TEXT NOT NULL DEFAULT '',
    triggered_by TEXT NOT NULL DEFAULT '',
    duration_ms  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_cron_run_logs_job_id ON cron_run_logs(job_id, id DESC);
"#,
    ),
    (
        16,
        r#"
CREATE TABLE ssl_certificates (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    name           TEXT NOT NULL,
    primary_domain TEXT NOT NULL,
    san_domains    TEXT NOT NULL,
    subject        TEXT NOT NULL,
    issuer         TEXT NOT NULL,
    key_type       TEXT NOT NULL,
    cert_pem       TEXT NOT NULL,
    cert_path      TEXT NOT NULL UNIQUE,
    key_path       TEXT NOT NULL DEFAULT '',
    valid_from     INTEGER NOT NULL,
    valid_to       INTEGER NOT NULL,
    source         TEXT NOT NULL CHECK(source IN ('upload','selfsigned','acme')),
    discovered     INTEGER NOT NULL DEFAULT 0,
    auto_renew     INTEGER NOT NULL DEFAULT 0,
    website_ids    TEXT NOT NULL DEFAULT '[]',
    created_at     INTEGER NOT NULL
);
CREATE INDEX idx_ssl_expiry ON ssl_certificates(valid_to);
CREATE INDEX idx_websites_ssl_cert ON websites(ssl_cert);

-- 站点编辑、换绑和删除均以 websites.ssl_cert 为准，在同一事务维护反向关联。
CREATE TRIGGER ssl_site_insert AFTER INSERT ON websites WHEN NEW.ssl_cert <> ''
BEGIN
    UPDATE ssl_certificates SET website_ids = json_insert(website_ids, '$[#]', NEW.id)
    WHERE cert_path = NEW.ssl_cert;
END;
CREATE TRIGGER ssl_site_change AFTER UPDATE OF ssl_cert ON websites
WHEN OLD.ssl_cert <> NEW.ssl_cert
BEGIN
    UPDATE ssl_certificates SET website_ids = (
        SELECT json_group_array(id) FROM websites WHERE ssl_cert = cert_path
    ) WHERE cert_path IN (OLD.ssl_cert, NEW.ssl_cert);
END;
CREATE TRIGGER ssl_site_delete AFTER DELETE ON websites WHEN OLD.ssl_cert <> ''
BEGIN
    UPDATE ssl_certificates SET website_ids = (
        SELECT json_group_array(id) FROM websites WHERE ssl_cert = OLD.ssl_cert
    ) WHERE cert_path = OLD.ssl_cert;
END;
"#,
    ),
    (
        17,
        "ALTER TABLE websites ADD COLUMN settings TEXT NOT NULL DEFAULT '{}';",
    ),
    (
        18,
        r#"
CREATE TABLE IF NOT EXISTS ip_bans (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    ip           TEXT NOT NULL UNIQUE,
    reason       TEXT NOT NULL DEFAULT '',
    source       TEXT NOT NULL CHECK(source IN ('login','ssh','firewall','manual')),
    failed_count INTEGER NOT NULL DEFAULT 1,
    status       TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','active','expired')),
    plan         TEXT NOT NULL DEFAULT '',
    rule_ref     TEXT NOT NULL DEFAULT '',
    expires_at   INTEGER,
    created_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ip_bans_status ON ip_bans(status, created_at DESC);
CREATE TABLE IF NOT EXISTS security_scans (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    score       INTEGER NOT NULL DEFAULT 0,
    items_json  TEXT NOT NULL DEFAULT '[]',
    status      TEXT NOT NULL CHECK(status IN ('completed','failed'))
);
CREATE TABLE IF NOT EXISTS firewall_forwards (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    listen_port  INTEGER NOT NULL,
    target_host  TEXT NOT NULL,
    target_port  INTEGER NOT NULL,
    protocol     TEXT NOT NULL CHECK(protocol IN ('tcp','udp')),
    enabled      INTEGER NOT NULL DEFAULT 1,
    plan         TEXT NOT NULL DEFAULT '',
    applied      INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL,
    UNIQUE(listen_port, protocol)
);
"#,
    ),
    (
        19,
        r#"
CREATE TABLE IF NOT EXISTS alert_rules (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    name              TEXT NOT NULL,
    metric            TEXT NOT NULL CHECK(metric IN ('cpu','mem','disk','net','load','process')),
    operator          TEXT NOT NULL CHECK(operator IN ('gt','lt')),
    threshold         REAL NOT NULL,
    duration_sec      INTEGER NOT NULL DEFAULT 60,
    level             TEXT NOT NULL DEFAULT 'warning' CHECK(level IN ('info','warning','critical')),
    enabled           INTEGER NOT NULL DEFAULT 1,
    channels_json     TEXT NOT NULL DEFAULT '[]',
    last_triggered_at INTEGER,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notify_channels (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK(kind IN ('smtp','webhook','dashboard')),
    config_json TEXT NOT NULL DEFAULT '{}',
    enabled     INTEGER NOT NULL DEFAULT 1,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
ALTER TABLE alert_events ADD COLUMN rule_id INTEGER REFERENCES alert_rules(id) ON DELETE SET NULL;
ALTER TABLE alert_events ADD COLUMN metric TEXT NOT NULL DEFAULT '';
ALTER TABLE alert_events ADD COLUMN level TEXT NOT NULL DEFAULT 'warning';
ALTER TABLE alert_events ADD COLUMN message TEXT NOT NULL DEFAULT '';
ALTER TABLE alert_events ADD COLUMN status TEXT NOT NULL DEFAULT 'open';
ALTER TABLE alert_events ADD COLUMN triggered_at INTEGER;
ALTER TABLE alert_events ADD COLUMN resolved_at INTEGER;
CREATE INDEX IF NOT EXISTS idx_alert_events_rule ON alert_events(rule_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_alert_events_status ON alert_events(status);
CREATE TABLE IF NOT EXISTS process_snapshots (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    ts   INTEGER NOT NULL,
    pid  INTEGER NOT NULL,
    name TEXT NOT NULL,
    cpu  REAL NOT NULL,
    mem  REAL NOT NULL,
    cmd  TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_process_snapshots_ts ON process_snapshots(ts DESC);
"#,
    ),
    (
        20,
        r#"
CREATE TABLE IF NOT EXISTS roles (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    name             TEXT NOT NULL UNIQUE,
    description      TEXT NOT NULL DEFAULT '',
    permissions_json TEXT NOT NULL DEFAULT '[]',
    builtin          INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);
INSERT OR IGNORE INTO roles (name, description, permissions_json, builtin, created_at, updated_at)
VALUES
('admin', '内置管理员角色，拥有全部权限', '["*"]', 1,
 CAST(strftime('%s', 'now') AS INTEGER), CAST(strftime('%s', 'now') AS INTEGER)),
('operator', '内置运维角色，可管理业务模块', '["system.read","audit.read","files.read","files.write","metrics.read","terminal.read","terminal.execute","recordings.manage","network.read","firewall.manage","docker.read","docker.manage","ops.read","processes.manage","ports.read","services.manage","cron.manage","cron.run","apps.read","apps.manage","websites.read","websites.manage","website.read","website.manage","certificates.read","certificates.manage","databases.read","databases.manage","firewalls.read","firewalls.manage","ssh.read","ssh.manage","syslog.read","syslog.manage","mail.read","mail.write","mail.send","mail.manage","agents.read","agents.run","agents.merge","agents.manage","ftp.read","ftp.manage","backups.read","backups.manage","tasks.manage","monitor.read","monitor.manage","toolbox.read","toolbox.manage"]', 1,
 CAST(strftime('%s', 'now') AS INTEGER), CAST(strftime('%s', 'now') AS INTEGER)),
('viewer', '内置只读角色，仅可查看', '["system.read","files.read","metrics.read","terminal.read","network.read","docker.read","ops.read","ports.read","apps.read","websites.read","website.read","certificates.read","databases.read","firewalls.read","ssh.read","syslog.read","mail.read","agents.read","ftp.read","backups.read","monitor.read","toolbox.read"]', 1,
 CAST(strftime('%s', 'now') AS INTEGER), CAST(strftime('%s', 'now') AS INTEGER));

CREATE TABLE IF NOT EXISTS api_keys (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name         TEXT NOT NULL,
    key_prefix   TEXT NOT NULL,
    key_hash     TEXT NOT NULL UNIQUE,
    role         TEXT NOT NULL,
    scopes_json  TEXT NOT NULL DEFAULT '[]',
    expires_at   INTEGER,
    last_used_at INTEGER,
    created_at   INTEGER NOT NULL,
    revoked_at   INTEGER
);
CREATE INDEX IF NOT EXISTS idx_api_keys_hash ON api_keys(key_hash);

CREATE TABLE IF NOT EXISTS login_logs (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    username   TEXT NOT NULL,
    ip         TEXT NOT NULL,
    user_agent TEXT NOT NULL DEFAULT '',
    result     TEXT NOT NULL,
    reason     TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_login_logs_created_at ON login_logs(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_login_logs_result ON login_logs(result);
CREATE INDEX IF NOT EXISTS idx_login_logs_ip ON login_logs(ip);
CREATE TABLE IF NOT EXISTS toolbox_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    kind        TEXT NOT NULL,
    action      TEXT NOT NULL,
    target      TEXT NOT NULL DEFAULT '',
    result      TEXT NOT NULL,
    detail_json TEXT NOT NULL DEFAULT '{}',
    actor       TEXT NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_toolbox_runs_created_at ON toolbox_runs(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_toolbox_runs_kind ON toolbox_runs(kind);
"#,
    ),
    (
        21,
        r#"
CREATE TABLE IF NOT EXISTS agent_repos (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    root TEXT NOT NULL UNIQUE,
    default_branch TEXT NOT NULL DEFAULT 'main',
    worktree_root TEXT NOT NULL,
    gate_command TEXT NOT NULL DEFAULT 'bash scripts/check.sh',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS rooms (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id INTEGER NOT NULL REFERENCES agent_repos(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    branch TEXT NOT NULL,
    base_branch TEXT NOT NULL,
    worktree_path TEXT NOT NULL,
    mode TEXT NOT NULL DEFAULT 'p2p',
    auto_merge INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',
    created_at INTEGER NOT NULL,
    UNIQUE(repo_id, branch),
    UNIQUE(worktree_path)
);

CREATE TABLE IF NOT EXISTS room_members (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    display_name TEXT NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    role_prompt TEXT NOT NULL DEFAULT '',
    isolated_worktree TEXT,
    is_leader INTEGER NOT NULL DEFAULT 0,
    native_session_id TEXT,
    status TEXT NOT NULL DEFAULT 'idle',
    budget_tokens INTEGER NOT NULL DEFAULT 0,
    used_tokens INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    UNIQUE(room_id, display_name)
);

CREATE TABLE IF NOT EXISTS room_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    member_id INTEGER REFERENCES room_members(id) ON DELETE SET NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    mentions TEXT NOT NULL DEFAULT '[]',
    parent_message_id INTEGER,
    parent_task_id TEXT,
    silent INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_room_messages_room ON room_messages(room_id, id);

CREATE TABLE IF NOT EXISTS room_memory (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS file_locks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES room_members(id) ON DELETE CASCADE,
    path_glob TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(room_id, path_glob)
);

CREATE TABLE IF NOT EXISTS merge_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    repo_id INTEGER NOT NULL REFERENCES agent_repos(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    gate_output TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_merge_queue_status ON merge_queue(status, id);
"#,
    ),
    (
        22,
        r#"
CREATE TABLE IF NOT EXISTS mail_accounts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  email TEXT NOT NULL,
  provider TEXT NOT NULL DEFAULT 'custom',
  imap_host TEXT NOT NULL DEFAULT '', imap_port INTEGER NOT NULL DEFAULT 993,
  imap_tls TEXT NOT NULL DEFAULT 'tls',
  smtp_host TEXT NOT NULL DEFAULT '', smtp_port INTEGER NOT NULL DEFAULT 465,
  smtp_tls TEXT NOT NULL DEFAULT 'tls',
  pop3_host TEXT NOT NULL DEFAULT '', pop3_port INTEGER NOT NULL DEFAULT 995,
  username TEXT NOT NULL,
  password_enc TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  sync_interval_sec INTEGER NOT NULL DEFAULT 60,
  cache_limit_mb INTEGER NOT NULL DEFAULT 200,
  last_sync_at INTEGER, last_error TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS mail_folders (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  name TEXT NOT NULL, special_use TEXT NOT NULL DEFAULT '',
  uidvalidity INTEGER NOT NULL DEFAULT 0, uidnext INTEGER NOT NULL DEFAULT 0,
  unread INTEGER NOT NULL DEFAULT 0, total INTEGER NOT NULL DEFAULT 0,
  last_synced_at INTEGER, UNIQUE(account_id, name)
);
CREATE INDEX IF NOT EXISTS idx_mail_folders_account ON mail_folders(account_id);

CREATE TABLE IF NOT EXISTS mail_messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  folder_id INTEGER NOT NULL REFERENCES mail_folders(id) ON DELETE CASCADE,
  uid INTEGER NOT NULL, message_id TEXT NOT NULL DEFAULT '',
  subject TEXT NOT NULL DEFAULT '', from_addr TEXT NOT NULL DEFAULT '',
  to_addrs TEXT NOT NULL DEFAULT '', cc_addrs TEXT NOT NULL DEFAULT '',
  date_ts INTEGER NOT NULL DEFAULT 0, size INTEGER NOT NULL DEFAULT 0,
  snippet TEXT NOT NULL DEFAULT '',
  flags TEXT NOT NULL DEFAULT '',
  has_attachments INTEGER NOT NULL DEFAULT 0,
  body_state TEXT NOT NULL DEFAULT 'none',
  body_path TEXT NOT NULL DEFAULT '',
  headers_json TEXT NOT NULL DEFAULT '{}',
  created_at INTEGER NOT NULL,
  UNIQUE(account_id, folder_id, uid)
);
CREATE INDEX IF NOT EXISTS idx_mail_messages_folder_date ON mail_messages(folder_id, date_ts DESC);
CREATE INDEX IF NOT EXISTS idx_mail_messages_account ON mail_messages(account_id);

CREATE TABLE IF NOT EXISTS mail_attachments (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  message_id INTEGER NOT NULL REFERENCES mail_messages(id) ON DELETE CASCADE,
  filename TEXT NOT NULL DEFAULT '', mime TEXT NOT NULL DEFAULT '',
  size INTEGER NOT NULL DEFAULT 0, cid TEXT NOT NULL DEFAULT '',
  storage_path TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_mail_attachments_message ON mail_attachments(message_id);

CREATE TABLE IF NOT EXISTS mail_drafts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  in_reply_to TEXT NOT NULL DEFAULT '', to_addrs TEXT NOT NULL DEFAULT '',
  cc_addrs TEXT NOT NULL DEFAULT '', bcc_addrs TEXT NOT NULL DEFAULT '',
  subject TEXT NOT NULL DEFAULT '', body_text TEXT NOT NULL DEFAULT '',
  body_html TEXT NOT NULL DEFAULT '', attachments_json TEXT NOT NULL DEFAULT '[]',
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mail_drafts_account ON mail_drafts(account_id);

CREATE TABLE IF NOT EXISTS mail_outbox (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  draft_id INTEGER REFERENCES mail_drafts(id) ON DELETE SET NULL,
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  idempotency_key TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL DEFAULT 'queued',
  attempts INTEGER NOT NULL DEFAULT 0,
  scheduled_at INTEGER NOT NULL DEFAULT 0,
  last_error TEXT NOT NULL DEFAULT '', sent_at INTEGER,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mail_outbox_status ON mail_outbox(status, scheduled_at);

CREATE VIRTUAL TABLE IF NOT EXISTS mail_messages_fts USING fts5(
  subject, from_addr, to_addrs, snippet,
  content='mail_messages', content_rowid='id'
);
CREATE TRIGGER IF NOT EXISTS mail_messages_ai AFTER INSERT ON mail_messages BEGIN
  INSERT INTO mail_messages_fts(rowid, subject, from_addr, to_addrs, snippet)
  VALUES (new.id, new.subject, new.from_addr, new.to_addrs, new.snippet);
END;
CREATE TRIGGER IF NOT EXISTS mail_messages_ad AFTER DELETE ON mail_messages BEGIN
  INSERT INTO mail_messages_fts(mail_messages_fts, rowid, subject, from_addr, to_addrs, snippet)
  VALUES ('delete', old.id, old.subject, old.from_addr, old.to_addrs, old.snippet);
END;
CREATE TRIGGER IF NOT EXISTS mail_messages_au AFTER UPDATE ON mail_messages BEGIN
  INSERT INTO mail_messages_fts(mail_messages_fts, rowid, subject, from_addr, to_addrs, snippet)
  VALUES ('delete', old.id, old.subject, old.from_addr, old.to_addrs, old.snippet);
  INSERT INTO mail_messages_fts(rowid, subject, from_addr, to_addrs, snippet)
  VALUES (new.id, new.subject, new.from_addr, new.to_addrs, new.snippet);
END;
"#,
    ),
    (
        23,
        r#"
CREATE TABLE IF NOT EXISTS mail_uploads (
  token TEXT PRIMARY KEY NOT NULL,
  filename TEXT NOT NULL,
  mime TEXT NOT NULL,
  size INTEGER NOT NULL,
  storage_path TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
ALTER TABLE mail_outbox ADD COLUMN attachments_json TEXT NOT NULL DEFAULT '[]';
"#,
    ),
    (
        24,
        r#"
UPDATE roles SET permissions_json = '["system.read","audit.read","files.read","files.write","metrics.read","terminal.read","terminal.execute","recordings.manage","network.read","firewall.manage","docker.read","docker.manage","ops.read","processes.manage","ports.read","services.manage","cron.manage","cron.run","apps.read","apps.manage","websites.read","websites.manage","website.read","website.manage","certificates.read","certificates.manage","databases.read","databases.manage","firewalls.read","firewalls.manage","ssh.read","ssh.manage","syslog.read","syslog.manage","mail.read","mail.write","mail.send","mail.manage","agents.read","agents.run","agents.merge","agents.manage","ftp.read","ftp.manage","backups.read","backups.manage","tasks.manage","monitor.read","monitor.manage","toolbox.read","toolbox.manage"]', updated_at = CAST(strftime('%s', 'now') AS INTEGER) WHERE name = 'operator' AND builtin = 1;
UPDATE roles SET permissions_json = '["system.read","files.read","metrics.read","terminal.read","network.read","docker.read","ops.read","ports.read","apps.read","websites.read","website.read","certificates.read","databases.read","firewalls.read","ssh.read","syslog.read","mail.read","agents.read","ftp.read","backups.read","monitor.read","toolbox.read"]', updated_at = CAST(strftime('%s', 'now') AS INTEGER) WHERE name = 'viewer' AND builtin = 1;
"#,
    ),
    (
        25,
        r#"
CREATE TABLE IF NOT EXISTS ssl_acme_accounts (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  name        TEXT NOT NULL UNIQUE,
  directory_url TEXT NOT NULL,
  email       TEXT NOT NULL DEFAULT '',
  account_url TEXT NOT NULL DEFAULT '',
  key_pem     TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS ssl_dns_accounts (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  name        TEXT NOT NULL UNIQUE,
  provider    TEXT NOT NULL,
  credentials TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS ssl_acme_orders (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  certificate_id INTEGER,
  account_id    INTEGER NOT NULL,
  dns_account_id INTEGER,
  name          TEXT NOT NULL,
  domains       TEXT NOT NULL,
  challenge     TEXT NOT NULL CHECK(challenge IN ('http-01','dns-01')),
  status        TEXT NOT NULL,
  detail        TEXT NOT NULL DEFAULT '',
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
);
"#,
    ),
    (
        26,
        r#"
CREATE TABLE IF NOT EXISTS user_resource_scopes (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  resource_type TEXT NOT NULL,
  resource_id   TEXT NOT NULL,
  actions_json  TEXT NOT NULL DEFAULT '["read"]',
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  UNIQUE(user_id, resource_type, resource_id)
);
"#,
    ),
];

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SchemaMigration {
    pub version: i64,
    pub applied_at: i64,
}

#[derive(Debug, Clone)]
pub struct AppInstanceRow {
    pub id: String,
    pub app_id: String,
    pub variant_id: String,
    pub driver: String,
    pub ownership: String,
    pub display_name: String,
    pub version: String,
    pub config_json: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl AppInstanceRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            app_id: row.get(1)?,
            variant_id: row.get(2)?,
            driver: row.get(3)?,
            ownership: row.get(4)?,
            display_name: row.get(5)?,
            version: row.get(6)?,
            config_json: row.get(7)?,
            created_at: row.get(8)?,
            updated_at: row.get(9)?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct AppPlanRow {
    pub id: String,
    pub actor: String,
    pub app_id: String,
    pub variant_id: String,
    pub driver: String,
    pub action: String,
    pub executable: bool,
    pub digest: String,
    pub plan_json: String,
    pub expires_at: i64,
    pub created_at: i64,
}

impl AppPlanRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            actor: row.get(1)?,
            app_id: row.get(2)?,
            variant_id: row.get(3)?,
            driver: row.get(4)?,
            action: row.get(5)?,
            executable: row.get::<_, i64>(6)? != 0,
            digest: row.get(7)?,
            plan_json: row.get(8)?,
            expires_at: row.get(9)?,
            created_at: row.get(10)?,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ModuleStateRow {
    pub id: String,
    pub enabled: bool,
    pub config_json: String,
    pub updated_at: i64,
}

impl ModuleStateRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            enabled: row.get(1)?,
            config_json: row.get(2)?,
            updated_at: row.get(3)?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: i64,
    pub username: String,
    pub password_hash: String,
    pub role: String,
    pub totp_secret: String,
    pub totp_enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct RoleRow {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub permissions_json: String,
    pub builtin: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub user_count: u64,
}

#[derive(Debug, Clone)]
pub struct ApiKeyRow {
    pub id: i64,
    pub name: String,
    pub key_prefix: String,
    pub key_hash: String,
    pub role: String,
    pub scopes_json: String,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LoginLogRow {
    pub id: i64,
    pub username: String,
    pub ip: String,
    pub user_agent: String,
    pub result: String,
    pub reason: String,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SessionRow {
    pub id: String,
    pub user_id: i64,
    pub username: String,
    pub role: String,
    pub csrf_token: String,
    pub ip: String,
    pub user_agent: String,
    pub created_at: i64,
    pub last_active_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub ip: String,
    pub user_agent: String,
    pub created_at: i64,
    pub last_active_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolboxRunRow {
    pub id: i64,
    pub kind: String,
    pub action: String,
    pub target: String,
    pub result: String,
    pub detail_json: String,
    pub actor: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditRow {
    pub id: i64,
    pub actor: String,
    pub ip: String,
    pub action: String,
    pub target: String,
    pub result: String,
    pub detail: String,
    pub duration_ms: i64,
    pub created_at: i64,
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    data_dir: Arc<std::sync::RwLock<PathBuf>>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        ensure_dir(parent_dir(path), 0o750)?;
        let mut conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        run_migrations(&mut conn)?;
        let data_dir = parent_dir(path).to_path_buf();
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            data_dir: Arc::new(std::sync::RwLock::new(data_dir)),
        })
    }

    pub(crate) fn set_data_dir(&self, dir: &Path) {
        if let Ok(mut slot) = self.data_dir.write() {
            *slot = dir.to_path_buf();
        }
    }

    pub(crate) fn secret_store(&self) -> Result<crate::secret::SecretStore, AppError> {
        let dir = self
            .data_dir
            .read()
            .map_err(|_| AppError::Internal("database data dir lock poisoned".into()))?
            .clone();
        crate::secret::SecretStore::open(&dir)
    }

    pub async fn open_async(path: PathBuf) -> Result<Self, AppError> {
        tokio::task::spawn_blocking(move || Self::open(&path))
            .await
            .map_err(|e| AppError::Internal(format!("db open task failed: {e}")))?
    }

    fn lock_conn(
        conn: &Arc<Mutex<Connection>>,
    ) -> Result<std::sync::MutexGuard<'_, Connection>, AppError> {
        conn.lock()
            .map_err(|_| AppError::Internal("database lock poisoned".into()))
    }

    pub(crate) async fn with_conn<F, T>(&self, f: F) -> Result<T, AppError>
    where
        F: FnOnce(&Connection) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<T, AppError> {
            let c = Self::lock_conn(&conn)?;
            f(&c)
        })
        .await
        .map_err(|e| AppError::Internal(format!("db task failed: {e}")))?
    }

    pub async fn ping(&self) -> Result<(), AppError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            let c = Self::lock_conn(&conn)?;
            c.query_row("SELECT 1", [], |_| Ok(()))?;
            Ok(())
        })
        .await
        .map_err(|e| AppError::Internal(format!("db ping task failed: {e}")))?
    }

    pub async fn journal_mode(&self) -> Result<String, AppError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<String, AppError> {
            let c = Self::lock_conn(&conn)?;
            let mode: String = c.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
            Ok(mode.to_ascii_lowercase())
        })
        .await
        .map_err(|e| AppError::Internal(format!("db pragma task failed: {e}")))?
    }

    #[allow(dead_code)]
    pub async fn migrations(&self) -> Result<Vec<SchemaMigration>, AppError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<SchemaMigration>, AppError> {
            let c = Self::lock_conn(&conn)?;
            let mut stmt =
                c.prepare("SELECT version, applied_at FROM schema_migrations ORDER BY version")?;
            let rows = stmt.query_map([], |row| {
                Ok(SchemaMigration {
                    version: row.get(0)?,
                    applied_at: row.get(1)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
        .await
        .map_err(|e| AppError::Internal(format!("db migrations task failed: {e}")))?
    }

    pub async fn all_settings(&self) -> Result<BTreeMap<String, String>, AppError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || -> Result<BTreeMap<String, String>, AppError> {
            let c = Self::lock_conn(&conn)?;
            let mut stmt = c.prepare("SELECT key, value FROM settings ORDER BY key")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut map = BTreeMap::new();
            for r in rows {
                let (k, v) = r?;
                map.insert(k, v);
            }
            Ok(map)
        })
        .await
        .map_err(|e| AppError::Internal(format!("db settings task failed: {e}")))?
    }

    pub async fn get_setting(&self, key: &str) -> Result<Option<String>, AppError> {
        let conn = self.conn.clone();
        let key = key.to_string();
        tokio::task::spawn_blocking(move || -> Result<Option<String>, AppError> {
            let c = Self::lock_conn(&conn)?;
            let v = c
                .query_row(
                    "SELECT value FROM settings WHERE key = ?1",
                    params![key],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            Ok(v)
        })
        .await
        .map_err(|e| AppError::Internal(format!("db setting task failed: {e}")))?
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> Result<(), AppError> {
        let db = self.clone();
        let key = key.to_owned();
        let value = value.to_owned();
        tokio::task::spawn_blocking(move || db.set_setting_blocking(&key, &value))
            .await
            .map_err(|e| AppError::Internal(format!("db write task failed: {e}")))?
    }

    pub fn set_setting_blocking(&self, key: &str, value: &str) -> Result<(), AppError> {
        Self::lock_conn(&self.conn)?.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now_unix()],
        )?;
        Ok(())
    }

    pub async fn record_metric(&self, point: MetricPoint) -> Result<(), AppError> {
        self.record_metric_with_retention(point, 86_400).await
    }

    pub async fn record_metric_with_retention(
        &self,
        point: MetricPoint,
        retention_secs: i64,
    ) -> Result<(), AppError> {
        let retention_secs = retention_secs.max(3600);
        self.with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            let top_procs = serde_json::to_string(&point.top_procs).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT INTO metric_samples
                 (ts, cpu_percent, mem_used_bytes, mem_total_bytes, load1,
                  net_rx_bytes, net_tx_bytes, disk_used_bytes, disk_total_bytes, top_procs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    point.ts,
                    point.cpu_percent,
                    point.mem_used_bytes,
                    point.mem_total_bytes,
                    point.load1,
                    point.net_rx_bytes,
                    point.net_tx_bytes,
                    point.disk_used_bytes,
                    point.disk_total_bytes,
                    top_procs,
                ],
            )?;
            tx.execute(
                "DELETE FROM metric_samples WHERE ts < ?1",
                [point.ts - retention_secs],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn metric_samples(
        &self,
        from_ts: i64,
        to_ts: i64,
    ) -> Result<Vec<MetricPoint>, AppError> {
        self.with_conn(move |c| {
            let mut stmt = c.prepare(
                "SELECT ts, cpu_percent, mem_used_bytes, mem_total_bytes, load1,
                        net_rx_bytes, net_tx_bytes, disk_used_bytes, disk_total_bytes, top_procs
                 FROM metric_samples WHERE ts BETWEEN ?1 AND ?2 ORDER BY ts",
            )?;
            let rows = stmt.query_map([from_ts, to_ts], |row| {
                let top_raw: String = row.get(9)?;
                Ok(MetricPoint {
                    ts: row.get(0)?,
                    cpu_percent: row.get(1)?,
                    mem_used_bytes: row.get(2)?,
                    mem_total_bytes: row.get(3)?,
                    load1: row.get(4)?,
                    net_rx_bytes: row.get(5)?,
                    net_tx_bytes: row.get(6)?,
                    disk_used_bytes: row.get(7)?,
                    disk_total_bytes: row.get(8)?,
                    top_procs: serde_json::from_str(&top_raw).unwrap_or_default(),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn recent_alerts(&self) -> Result<Vec<(i64, String)>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT created_at, detail FROM audit_logs
                 WHERE action = 'system.alert' ORDER BY id DESC LIMIT 20",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn insert_alert_event(
        &self,
        event: &AlertEvent,
        sent: i64,
        failed: i64,
        detail: &str,
    ) -> Result<(), AppError> {
        let event = event.clone();
        let detail = detail.to_owned();
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO alert_events (ts, kind, event, value, threshold, sent, failed, detail, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    event.ts,
                    event.kind,
                    event.event,
                    event.value,
                    event.threshold,
                    sent,
                    failed,
                    detail,
                    now_unix()
                ],
            )?;
            c.execute(
                "DELETE FROM alert_events WHERE id NOT IN (SELECT id FROM alert_events ORDER BY id DESC LIMIT 200)",
                [],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn list_alert_events(&self, limit: usize) -> Result<Vec<AlertEventRow>, AppError> {
        let limit = limit.clamp(1, 200) as i64;
        self.with_conn(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, ts, kind, event, value, threshold, sent, failed, detail
                 FROM alert_events ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map([limit], |row| {
                Ok(AlertEventRow {
                    id: row.get(0)?,
                    ts: row.get(1)?,
                    kind: row.get(2)?,
                    event: row.get(3)?,
                    value: row.get(4)?,
                    threshold: row.get(5)?,
                    sent: row.get(6)?,
                    failed: row.get(7)?,
                    detail: row.get(8)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn count_alert_notifications_since(&self, since_ts: i64) -> Result<u32, AppError> {
        self.with_conn(move |c| {
            let count: i64 = c.query_row(
                "SELECT COUNT(*) FROM alert_events WHERE ts >= ?1 AND sent > 0",
                [since_ts],
                |row| row.get(0),
            )?;
            Ok(u32::try_from(count.max(0)).unwrap_or(u32::MAX))
        })
        .await
    }

    // -----------------------------------------------------------------------
    // 告警规则 / 通知渠道 / 告警记录 / Top 进程快照
    // -----------------------------------------------------------------------

    pub async fn list_alert_rules(&self) -> Result<Vec<AlertRule>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT id, name, metric, operator, threshold, duration_sec, level, enabled,
                        channels_json, last_triggered_at, created_at, updated_at
                 FROM alert_rules ORDER BY id",
            )?;
            let rows = stmt.query_map([], alert_rule_from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn get_alert_rule(&self, id: i64) -> Result<Option<AlertRule>, AppError> {
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT id, name, metric, operator, threshold, duration_sec, level, enabled,
                        channels_json, last_triggered_at, created_at, updated_at
                 FROM alert_rules WHERE id = ?1",
                [id],
                alert_rule_from_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn insert_alert_rule(&self, input: &RuleInput) -> Result<AlertRule, AppError> {
        let name = input.name.clone();
        let metric = input.metric.clone();
        let operator = input.operator.clone();
        let threshold = input.threshold;
        let duration_sec = input.duration_sec;
        let level = input.level.clone();
        let enabled = input.enabled;
        let channels_json = serde_json::to_string(&input.channels).unwrap_or_else(|_| "[]".into());
        let now = now_unix();
        let id = self
            .with_conn(move |c| {
                c.execute(
                    "INSERT INTO alert_rules
                     (name, metric, operator, threshold, duration_sec, level, enabled, channels_json,
                      last_triggered_at, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?9)",
                    params![
                        name,
                        metric,
                        operator,
                        threshold,
                        duration_sec,
                        level,
                        enabled,
                        channels_json,
                        now
                    ],
                )?;
                Ok(c.last_insert_rowid())
            })
            .await?;
        self.get_alert_rule(id)
            .await?
            .ok_or_else(|| AppError::Internal("inserted alert rule missing".into()))
    }

    pub async fn update_alert_rule(
        &self,
        id: i64,
        input: &RuleInput,
    ) -> Result<Option<AlertRule>, AppError> {
        let name = input.name.clone();
        let metric = input.metric.clone();
        let operator = input.operator.clone();
        let threshold = input.threshold;
        let duration_sec = input.duration_sec;
        let level = input.level.clone();
        let enabled = input.enabled;
        let channels_json = serde_json::to_string(&input.channels).unwrap_or_else(|_| "[]".into());
        let updated = self
            .with_conn(move |c| {
                Ok(c.execute(
                    "UPDATE alert_rules SET name = ?2, metric = ?3, operator = ?4, threshold = ?5,
                        duration_sec = ?6, level = ?7, enabled = ?8, channels_json = ?9,
                        updated_at = ?10
                     WHERE id = ?1",
                    params![
                        id,
                        name,
                        metric,
                        operator,
                        threshold,
                        duration_sec,
                        level,
                        enabled,
                        channels_json,
                        now_unix()
                    ],
                )?)
            })
            .await?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_alert_rule(id).await
    }

    pub async fn delete_alert_rule(&self, id: i64) -> Result<bool, AppError> {
        let deleted = self
            .with_conn(move |c| Ok(c.execute("DELETE FROM alert_rules WHERE id = ?1", [id])?))
            .await?;
        Ok(deleted > 0)
    }

    pub async fn set_alert_rule_triggered(&self, id: i64, ts: i64) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "UPDATE alert_rules SET last_triggered_at = ?2 WHERE id = ?1",
                params![id, ts],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn list_notify_channels(&self) -> Result<Vec<NotifyChannel>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT id, name, kind, config_json, enabled, created_at, updated_at
                 FROM notify_channels ORDER BY id",
            )?;
            let rows = stmt.query_map([], notify_channel_from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn get_notify_channel(&self, id: i64) -> Result<Option<NotifyChannel>, AppError> {
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT id, name, kind, config_json, enabled, created_at, updated_at
                 FROM notify_channels WHERE id = ?1",
                [id],
                notify_channel_from_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn insert_notify_channel(
        &self,
        name: &str,
        kind: &str,
        enabled: bool,
        config: &ChannelConfig,
    ) -> Result<NotifyChannel, AppError> {
        let name = name.to_owned();
        let kind = kind.to_owned();
        let config_json = serde_json::to_string(config)
            .map_err(|e| AppError::Internal(format!("serialize channel config: {e}")))?;
        let now = now_unix();
        let id = self
            .with_conn(move |c| {
                c.execute(
                    "INSERT INTO notify_channels (name, kind, config_json, enabled, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    params![name, kind, config_json, enabled, now],
                )?;
                Ok(c.last_insert_rowid())
            })
            .await?;
        self.get_notify_channel(id)
            .await?
            .ok_or_else(|| AppError::Internal("inserted notify channel missing".into()))
    }

    pub async fn update_notify_channel(
        &self,
        id: i64,
        name: &str,
        kind: &str,
        enabled: bool,
        config: &ChannelConfig,
    ) -> Result<Option<NotifyChannel>, AppError> {
        let name = name.to_owned();
        let kind = kind.to_owned();
        let config_json = serde_json::to_string(config)
            .map_err(|e| AppError::Internal(format!("serialize channel config: {e}")))?;
        let updated = self
            .with_conn(move |c| {
                Ok(c.execute(
                    "UPDATE notify_channels SET name = ?2, kind = ?3, config_json = ?4,
                        enabled = ?5, updated_at = ?6
                     WHERE id = ?1",
                    params![id, name, kind, config_json, enabled, now_unix()],
                )?)
            })
            .await?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_notify_channel(id).await
    }

    pub async fn delete_notify_channel(&self, id: i64) -> Result<bool, AppError> {
        let deleted = self
            .with_conn(move |c| Ok(c.execute("DELETE FROM notify_channels WHERE id = ?1", [id])?))
            .await?;
        Ok(deleted > 0)
    }

    pub async fn insert_rule_alert_event(
        &self,
        rule: &AlertRule,
        event: &str,
        value: f64,
        ts: i64,
        status: &str,
        message: &str,
    ) -> Result<i64, AppError> {
        let rule_id = rule.id;
        let metric = rule.metric.clone();
        let threshold = rule.threshold;
        let level = rule.level.clone();
        let event = event.to_owned();
        let status = status.to_owned();
        let message = message.to_owned();
        let resolved_at = (status == "resolved").then_some(ts);
        self.with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            tx.execute(
                "INSERT INTO alert_events
                 (ts, kind, event, value, threshold, sent, failed, detail, created_at,
                  rule_id, metric, level, message, status, triggered_at, resolved_at)
                 VALUES (?1, ?7, ?2, ?3, ?4, 0, 0, '{}', ?5, ?6, ?7, ?8, ?9, ?10, ?1, ?11)",
                params![
                    ts,
                    event,
                    value,
                    threshold,
                    now_unix(),
                    rule_id,
                    metric,
                    level,
                    message,
                    status,
                    resolved_at
                ],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "DELETE FROM alert_events WHERE id NOT IN
                 (SELECT id FROM alert_events ORDER BY id DESC LIMIT 500)",
                [],
            )?;
            tx.commit()?;
            Ok(id)
        })
        .await
    }

    pub async fn latest_open_rule_event(
        &self,
        rule_id: i64,
    ) -> Result<Option<AlertEventRecord>, AppError> {
        let sql = format!(
            "{ALERT_EVENT_SELECT} WHERE e.rule_id = ?1 AND e.status = 'open' ORDER BY e.id DESC LIMIT 1"
        );
        self.with_conn(move |c| {
            let mut stmt = c.prepare(&sql)?;
            Ok(stmt.query_row([rule_id], alert_event_from_row).optional()?)
        })
        .await
    }

    pub async fn get_alert_event(&self, id: i64) -> Result<Option<AlertEventRecord>, AppError> {
        let sql = format!("{ALERT_EVENT_SELECT} WHERE e.id = ?1");
        self.with_conn(move |c| {
            let mut stmt = c.prepare(&sql)?;
            Ok(stmt.query_row([id], alert_event_from_row).optional()?)
        })
        .await
    }

    pub async fn list_alert_events_filtered(
        &self,
        status: Option<&str>,
        level: Option<&str>,
        metric: Option<&str>,
        rule_id: Option<i64>,
        limit: usize,
    ) -> Result<Vec<AlertEventRecord>, AppError> {
        let status = status.map(str::to_owned);
        let level = level.map(str::to_owned);
        let metric = metric.map(str::to_owned);
        let limit = limit.clamp(1, 500) as i64;
        let sql = format!(
            "{ALERT_EVENT_SELECT}
             WHERE (?1 IS NULL OR
                    (CASE WHEN e.status = 'open' AND e.event = 'resolved' THEN 'resolved' ELSE e.status END) = ?1)
               AND (?2 IS NULL OR e.level = ?2)
               AND (?3 IS NULL OR (CASE WHEN e.metric = '' THEN e.kind ELSE e.metric END) = ?3)
               AND (?4 IS NULL OR e.rule_id = ?4)
             ORDER BY e.id DESC LIMIT ?5"
        );
        self.with_conn(move |c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(
                params![status, level, metric, rule_id, limit],
                alert_event_from_row,
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_rule_event_delivery(
        &self,
        id: i64,
        value: f64,
        ts: i64,
        message: &str,
        sent: i64,
        failed: i64,
        detail: &str,
    ) -> Result<(), AppError> {
        let message = message.to_owned();
        let detail = detail.to_owned();
        self.with_conn(move |c| {
            c.execute(
                "UPDATE alert_events SET value = ?2, ts = ?3, message = ?4, sent = ?5,
                    failed = ?6, detail = ?7
                 WHERE id = ?1",
                params![id, value, ts, message, sent, failed, detail],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn mark_rule_event_resolved(&self, id: i64, ts: i64) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "UPDATE alert_events SET status = 'resolved', event = 'resolved', resolved_at = ?2
                 WHERE id = ?1",
                params![id, ts],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn update_rule_event_resolution(
        &self,
        id: i64,
        ts: i64,
        value: f64,
        sent: i64,
        failed: i64,
        detail: &str,
    ) -> Result<(), AppError> {
        let detail = detail.to_owned();
        self.with_conn(move |c| {
            c.execute(
                "UPDATE alert_events SET status = 'resolved', event = 'resolved', resolved_at = ?2,
                    value = ?3, sent = ?4, failed = ?5, detail = ?6
                 WHERE id = ?1",
                params![id, ts, value, sent, failed, detail],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn ack_alert_event(&self, id: i64, ts: i64) -> Result<bool, AppError> {
        let updated = self
            .with_conn(move |c| {
                Ok(c.execute(
                    "UPDATE alert_events SET status = 'resolved', event = 'resolved', resolved_at = ?2
                     WHERE id = ?1 AND status = 'open'",
                    params![id, ts],
                )?)
            })
            .await?;
        Ok(updated > 0)
    }

    pub async fn delete_alert_event(&self, id: i64) -> Result<bool, AppError> {
        let deleted = self
            .with_conn(move |c| Ok(c.execute("DELETE FROM alert_events WHERE id = ?1", [id])?))
            .await?;
        Ok(deleted > 0)
    }

    pub async fn insert_process_snapshots(
        &self,
        ts: i64,
        rows: &[ProcessSnapshotRow],
    ) -> Result<(), AppError> {
        self.insert_process_snapshots_with_retention(ts, rows, 86_400)
            .await
    }

    pub async fn insert_process_snapshots_with_retention(
        &self,
        ts: i64,
        rows: &[ProcessSnapshotRow],
        retention_secs: i64,
    ) -> Result<(), AppError> {
        let rows = rows.to_vec();
        let retention_secs = retention_secs.max(3600);
        self.with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            for row in &rows {
                tx.execute(
                    "INSERT INTO process_snapshots (ts, pid, name, cpu, mem, cmd)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![ts, row.pid, row.name, row.cpu, row.mem, row.cmd],
                )?;
            }
            tx.execute(
                "DELETE FROM process_snapshots WHERE ts < ?1",
                [ts - retention_secs],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn list_process_snapshots(
        &self,
        from_ts: i64,
        to_ts: i64,
        frames: usize,
    ) -> Result<Vec<ProcessSnapshotRow>, AppError> {
        let frames = frames.clamp(1, 100) as i64;
        self.with_conn(move |c| {
            let mut stmt = c.prepare(
                "SELECT ts, pid, name, cpu, mem, cmd FROM process_snapshots
                 WHERE ts IN (
                     SELECT DISTINCT ts FROM process_snapshots
                     WHERE ts BETWEEN ?1 AND ?2 ORDER BY ts DESC LIMIT ?3
                 )
                 ORDER BY ts DESC, cpu DESC, pid ASC",
            )?;
            let rows = stmt.query_map(params![from_ts, to_ts, frames], |row| {
                Ok(ProcessSnapshotRow {
                    ts: row.get(0)?,
                    pid: row.get(1)?,
                    name: row.get(2)?,
                    cpu: row.get(3)?,
                    mem: row.get(4)?,
                    cmd: row.get(5)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn delete_process_snapshots(
        &self,
        before_ts: Option<i64>,
    ) -> Result<usize, AppError> {
        let deleted = self
            .with_conn(move |c| match before_ts {
                Some(ts) => Ok(c.execute("DELETE FROM process_snapshots WHERE ts < ?1", [ts])?),
                None => Ok(c.execute("DELETE FROM process_snapshots", [])?),
            })
            .await?;
        Ok(deleted)
    }

    // -----------------------------------------------------------------------
    // Modules
    // -----------------------------------------------------------------------

    pub async fn list_module_states(&self) -> Result<Vec<ModuleStateRow>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT id, enabled, config_json, updated_at FROM module_states ORDER BY id",
            )?;
            let rows = stmt.query_map([], ModuleStateRow::from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn get_module_state(&self, id: &str) -> Result<Option<ModuleStateRow>, AppError> {
        let id = id.to_owned();
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT id, enabled, config_json, updated_at FROM module_states WHERE id = ?1",
                [id],
                ModuleStateRow::from_row,
            )
            .optional()?)
        })
        .await
    }

    /// Another instance may have seeded or changed the row since our initial read.
    pub async fn seed_module_state(&self, row: ModuleStateRow) -> Result<ModuleStateRow, AppError> {
        let (row, inserted) = self
            .with_conn(move |c| {
                let inserted = c.execute(
                    "INSERT INTO module_states (id, enabled, config_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(id) DO NOTHING",
                    params![row.id, row.enabled, row.config_json, row.updated_at],
                )?;
                Ok((row, inserted))
            })
            .await?;
        if inserted == 1 {
            return Ok(row);
        }
        self.get_module_state(&row.id)
            .await?
            .ok_or_else(|| AppError::Internal(format!("missing module: {}", row.id)))
    }

    pub async fn upsert_app_instance(&self, row: AppInstanceRow) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO app_instances (id, app_id, variant_id, driver, ownership, display_name, version, config_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(app_id) DO UPDATE SET
                   id = excluded.id, variant_id = excluded.variant_id, driver = excluded.driver,
                   ownership = excluded.ownership, display_name = excluded.display_name,
                   version = excluded.version, config_json = excluded.config_json,
                   updated_at = excluded.updated_at",
                params![
                    row.id,
                    row.app_id,
                    row.variant_id,
                    row.driver,
                    row.ownership,
                    row.display_name,
                    row.version,
                    row.config_json,
                    row.created_at,
                    row.updated_at
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_app_instance(&self, app_id: &str) -> Result<bool, AppError> {
        let app_id = app_id.to_owned();
        self.with_conn(move |c| {
            let removed = c.execute(
                "DELETE FROM app_instances WHERE app_id = ?1",
                params![app_id],
            )?;
            Ok(removed > 0)
        })
        .await
    }

    pub async fn list_app_instances(&self) -> Result<Vec<AppInstanceRow>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT id, app_id, variant_id, driver, ownership, display_name, version, config_json, created_at, updated_at
                 FROM app_instances ORDER BY app_id",
            )?;
            let rows = stmt.query_map([], AppInstanceRow::from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn get_app_meta(&self, key: &str) -> Result<Option<String>, AppError> {
        let key = key.to_owned();
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT value FROM app_metadata WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
        })
        .await
    }

    pub async fn set_app_meta(&self, key: &str, value: &str) -> Result<(), AppError> {
        let key = key.to_owned();
        let value = value.to_owned();
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO app_metadata (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, value, now_unix()],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn insert_app_plan(&self, row: AppPlanRow) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO app_plans (id, actor, app_id, variant_id, driver, action, executable, digest, plan_json, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    row.id,
                    row.actor,
                    row.app_id,
                    row.variant_id,
                    row.driver,
                    row.action,
                    i64::from(row.executable),
                    row.digest,
                    row.plan_json,
                    row.expires_at,
                    row.created_at
                ],
            )?;
            // 顺带清理已过期超过 1 小时的旧计划，避免表膨胀
            let cutoff = now_unix() - 3600;
            let _ = c.execute("DELETE FROM app_plans WHERE expires_at < ?1", params![cutoff]);
            Ok(())
        })
        .await
    }

    pub async fn get_app_plan(&self, id: &str) -> Result<Option<AppPlanRow>, AppError> {
        let id = id.to_owned();
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT id, actor, app_id, variant_id, driver, action, executable, digest, plan_json, expires_at, created_at
                 FROM app_plans WHERE id = ?1",
                params![id],
                AppPlanRow::from_row,
            )
            .optional()?)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_app_operation(
        &self,
        id: &str,
        plan_id: &str,
        task_id: &str,
        app_id: &str,
        variant_id: &str,
        action: &str,
        actor: &str,
        state: &str,
        idempotency_key: Option<&str>,
        now: i64,
    ) -> Result<(), AppError> {
        let id = id.to_owned();
        let plan_id = plan_id.to_owned();
        let task_id = task_id.to_owned();
        let app_id = app_id.to_owned();
        let variant_id = variant_id.to_owned();
        let action = action.to_owned();
        let actor = actor.to_owned();
        let state = state.to_owned();
        let idem = idempotency_key.map(str::to_owned);
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO app_operations (id, plan_id, task_id, app_id, variant_id, action, actor, state, error, idempotency_key, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '', ?9, ?10, ?11)",
                params![id, plan_id, task_id, app_id, variant_id, action, actor, state, idem, now, now],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn update_app_operation_state(
        &self,
        id: &str,
        state: &str,
        error: &str,
        updated_at: i64,
    ) -> Result<(), AppError> {
        let id = id.to_owned();
        let state = state.to_owned();
        let error = error.to_owned();
        self.with_conn(move |c| {
            c.execute(
                "UPDATE app_operations SET state = ?2, error = ?3, updated_at = ?4 WHERE id = ?1",
                params![id, state, error, updated_at],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn replace_app_operation_steps(
        &self,
        op_id: &str,
        steps: &[crate::apps::model::OperationStepView],
    ) -> Result<(), AppError> {
        let op_id = op_id.to_owned();
        let steps = steps.to_vec();
        self.with_conn(move |c| {
            c.execute(
                "DELETE FROM app_operation_steps WHERE operation_id = ?1",
                params![op_id],
            )?;
            for step in steps {
                c.execute(
                    "INSERT INTO app_operation_steps (operation_id, step_index, name, state, receipt, error)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        op_id,
                        step.step_index,
                        step.name,
                        step.state,
                        step.receipt,
                        step.error
                    ],
                )?;
            }
            Ok(())
        })
        .await
    }

    fn load_app_operation_steps(
        c: &Connection,
        op_id: &str,
    ) -> Result<Vec<crate::apps::model::OperationStepView>, rusqlite::Error> {
        let mut stmt = c.prepare(
            "SELECT step_index, name, state, receipt, error
             FROM app_operation_steps WHERE operation_id = ?1 ORDER BY step_index ASC",
        )?;
        let rows = stmt.query_map(params![op_id], |row| {
            Ok(crate::apps::model::OperationStepView {
                step_index: row.get(0)?,
                name: row.get(1)?,
                state: row.get(2)?,
                receipt: row.get(3)?,
                error: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    fn read_app_operation_row(
        c: &Connection,
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<crate::apps::model::OperationView> {
        let id: String = row.get(0)?;
        let steps = Self::load_app_operation_steps(c, &id)?;
        Ok(crate::apps::model::OperationView {
            id,
            plan_id: row.get(1)?,
            task_id: row.get(2)?,
            app_id: row.get(3)?,
            variant_id: row.get(4)?,
            action: row.get(5)?,
            actor: row.get(6)?,
            state: row.get(7)?,
            error: row.get(8)?,
            created_at: row.get(9)?,
            updated_at: row.get(10)?,
            steps,
        })
    }

    pub async fn get_app_operation(
        &self,
        op_id: &str,
    ) -> Result<Option<crate::apps::model::OperationView>, AppError> {
        let op_id = op_id.to_owned();
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT id, plan_id, task_id, app_id, variant_id, action, actor, state, error, created_at, updated_at
                 FROM app_operations WHERE id = ?1",
                params![op_id],
                |row| Self::read_app_operation_row(c, row),
            )
            .optional()?)
        })
        .await
    }

    pub async fn find_app_operation_by_plan(
        &self,
        plan_id: &str,
    ) -> Result<Option<crate::apps::model::OperationView>, AppError> {
        let plan_id = plan_id.to_owned();
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT id, plan_id, task_id, app_id, variant_id, action, actor, state, error, created_at, updated_at
                 FROM app_operations WHERE plan_id = ?1",
                params![plan_id],
                |row| Self::read_app_operation_row(c, row),
            )
            .optional()?)
        })
        .await
    }

    pub async fn find_app_operation_by_idempotency(
        &self,
        actor: &str,
        key: &str,
    ) -> Result<Option<crate::apps::model::OperationView>, AppError> {
        let actor = actor.to_owned();
        let key = key.to_owned();
        self.with_conn(move |c| {
            Ok(c.query_row(
                "SELECT id, plan_id, task_id, app_id, variant_id, action, actor, state, error, created_at, updated_at
                 FROM app_operations WHERE actor = ?1 AND idempotency_key = ?2",
                params![actor, key],
                |row| Self::read_app_operation_row(c, row),
            )
            .optional()?)
        })
        .await
    }

    pub async fn upsert_module_state(
        &self,
        id: &str,
        enabled: bool,
        config_json: &str,
        updated_at: i64,
    ) -> Result<(), AppError> {
        let id = id.to_owned();
        let config_json = config_json.to_owned();
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO module_states (id, enabled, config_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(id) DO UPDATE SET
                 enabled = excluded.enabled, config_json = excluded.config_json,
                 updated_at = excluded.updated_at",
                params![id, enabled, config_json, updated_at],
            )?;
            Ok(())
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Users
    // -----------------------------------------------------------------------

    pub async fn count_users(&self) -> Result<i64, AppError> {
        self.with_conn(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
            Ok(n)
        })
        .await
    }

    pub async fn create_user(
        &self,
        username: String,
        password_hash: String,
        now: i64,
    ) -> Result<i64, AppError> {
        self.create_user_with_role(username, password_hash, "admin", now)
            .await
    }

    pub async fn create_user_with_role(
        &self,
        username: String,
        password_hash: String,
        role: &str,
        now: i64,
    ) -> Result<i64, AppError> {
        let role = role.to_string();
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO users (username, password_hash, role, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![username, password_hash, role, now],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    fn map_user_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UserRow> {
        Ok(UserRow {
            id: row.get(0)?,
            username: row.get(1)?,
            password_hash: row.get(2)?,
            role: row.get(3)?,
            totp_secret: row.get(4)?,
            totp_enabled: row.get::<_, i64>(5)? != 0,
            created_at: row.get(6)?,
            updated_at: row.get(7)?,
        })
    }

    const USER_COLUMNS: &'static str =
        "id, username, password_hash, role, totp_secret, totp_enabled, created_at, updated_at";

    pub async fn find_user_by_username(&self, username: &str) -> Result<Option<UserRow>, AppError> {
        let username = username.to_string();
        self.with_conn(move |c| {
            let u = c
                .query_row(
                    &format!(
                        "SELECT {} FROM users WHERE username = ?1",
                        Self::USER_COLUMNS
                    ),
                    params![username],
                    Self::map_user_row,
                )
                .optional()?;
            Ok(u)
        })
        .await
    }

    pub async fn find_user_by_id(&self, user_id: i64) -> Result<Option<UserRow>, AppError> {
        self.with_conn(move |c| {
            let u = c
                .query_row(
                    &format!("SELECT {} FROM users WHERE id = ?1", Self::USER_COLUMNS),
                    params![user_id],
                    Self::map_user_row,
                )
                .optional()?;
            Ok(u)
        })
        .await
    }

    pub async fn list_users(&self) -> Result<Vec<UserRow>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {} FROM users ORDER BY id ASC",
                Self::USER_COLUMNS
            ))?;
            let rows = stmt
                .query_map([], Self::map_user_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn count_admins(&self) -> Result<i64, AppError> {
        self.with_conn(|c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM users WHERE role = 'admin'",
                [],
                |row| row.get(0),
            )?;
            Ok(n)
        })
        .await
    }

    pub async fn update_user_role(&self, user_id: i64, role: String) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute(
                "UPDATE users SET role = ?1, updated_at = ?2 WHERE id = ?3",
                params![role, now_unix(), user_id],
            )?;
            Ok(n)
        })
        .await
    }

    pub async fn delete_user(&self, user_id: i64) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute("DELETE FROM users WHERE id = ?1", params![user_id])?;
            Ok(n)
        })
        .await
    }

    pub async fn set_totp(
        &self,
        user_id: i64,
        secret: String,
        enabled: bool,
    ) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "UPDATE users SET totp_secret = ?1, totp_enabled = ?2, updated_at = ?3 WHERE id = ?4",
                params![secret, i64::from(enabled), now_unix(), user_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn update_password(
        &self,
        user_id: i64,
        password_hash: String,
    ) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "UPDATE users SET password_hash = ?1, updated_at = ?2 WHERE id = ?3",
                params![password_hash, now_unix(), user_id],
            )?;
            Ok(())
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Roles
    // -----------------------------------------------------------------------

    fn map_role_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoleRow> {
        Ok(RoleRow {
            id: row.get(0)?,
            name: row.get(1)?,
            description: row.get(2)?,
            permissions_json: row.get(3)?,
            builtin: row.get::<_, i64>(4)? != 0,
            created_at: row.get(5)?,
            updated_at: row.get(6)?,
            user_count: row.get::<_, i64>(7)?.max(0) as u64,
        })
    }

    const ROLE_COLUMNS: &'static str = "r.id, r.name, r.description, r.permissions_json, r.builtin, r.created_at, r.updated_at, (SELECT COUNT(*) FROM users u WHERE u.role = r.name)";

    pub async fn list_roles(&self) -> Result<Vec<RoleRow>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {} FROM roles r ORDER BY r.builtin DESC, r.id ASC",
                Self::ROLE_COLUMNS
            ))?;
            let rows = stmt
                .query_map([], Self::map_role_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn find_role_by_id(&self, id: i64) -> Result<Option<RoleRow>, AppError> {
        self.with_conn(move |c| {
            Ok(c.query_row(
                &format!("SELECT {} FROM roles r WHERE r.id = ?1", Self::ROLE_COLUMNS),
                params![id],
                Self::map_role_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn find_role_by_name(&self, name: &str) -> Result<Option<RoleRow>, AppError> {
        let name = name.to_string();
        self.with_conn(move |c| {
            Ok(c.query_row(
                &format!(
                    "SELECT {} FROM roles r WHERE r.name = ?1",
                    Self::ROLE_COLUMNS
                ),
                params![name],
                Self::map_role_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn create_role(
        &self,
        name: String,
        description: String,
        permissions_json: String,
        now: i64,
    ) -> Result<i64, AppError> {
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO roles (name, description, permissions_json, builtin, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 0, ?4, ?4)",
                params![name, description, permissions_json, now],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    /// Updates a custom role and keeps user assignments in sync when renamed.
    pub async fn update_role(
        &self,
        id: i64,
        name: String,
        description: String,
        permissions_json: String,
        now: i64,
    ) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            let old_name: Option<String> = tx
                .query_row(
                    "SELECT name FROM roles WHERE id = ?1 AND builtin = 0",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(old_name) = old_name else {
                return Ok(0);
            };
            let changed = tx.execute(
                "UPDATE roles SET name = ?1, description = ?2, permissions_json = ?3, updated_at = ?4
                 WHERE id = ?5 AND builtin = 0",
                params![name, description, permissions_json, now, id],
            )?;
            if old_name != name {
                tx.execute(
                    "UPDATE users SET role = ?1, updated_at = ?2 WHERE role = ?3",
                    params![name, now, old_name],
                )?;
                tx.execute(
                    "UPDATE api_keys SET role = ?1 WHERE role = ?2",
                    params![name, old_name],
                )?;
            }
            tx.commit()?;
            Ok(changed)
        })
        .await
    }

    pub async fn delete_role(&self, id: i64) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute(
                "DELETE FROM roles WHERE id = ?1 AND builtin = 0",
                params![id],
            )?;
            Ok(n)
        })
        .await
    }

    // -----------------------------------------------------------------------
    // API keys
    // -----------------------------------------------------------------------

    fn map_api_key_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApiKeyRow> {
        Ok(ApiKeyRow {
            id: row.get(0)?,
            name: row.get(1)?,
            key_prefix: row.get(2)?,
            key_hash: row.get(3)?,
            role: row.get(4)?,
            scopes_json: row.get(5)?,
            expires_at: row.get(6)?,
            last_used_at: row.get(7)?,
            created_at: row.get(8)?,
            revoked_at: row.get(9)?,
        })
    }

    const API_KEY_COLUMNS: &'static str = "id, name, key_prefix, key_hash, role, scopes_json, expires_at, last_used_at, created_at, revoked_at";

    pub async fn list_api_keys(&self) -> Result<Vec<ApiKeyRow>, AppError> {
        self.with_conn(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {} FROM api_keys ORDER BY id DESC",
                Self::API_KEY_COLUMNS
            ))?;
            let rows = stmt
                .query_map([], Self::map_api_key_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn find_api_key_by_id(&self, id: i64) -> Result<Option<ApiKeyRow>, AppError> {
        self.with_conn(move |c| {
            Ok(c.query_row(
                &format!(
                    "SELECT {} FROM api_keys WHERE id = ?1",
                    Self::API_KEY_COLUMNS
                ),
                params![id],
                Self::map_api_key_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn find_api_key_by_hash(
        &self,
        key_hash: String,
    ) -> Result<Option<ApiKeyRow>, AppError> {
        self.with_conn(move |c| {
            Ok(c.query_row(
                &format!(
                    "SELECT {} FROM api_keys WHERE key_hash = ?1",
                    Self::API_KEY_COLUMNS
                ),
                params![key_hash],
                Self::map_api_key_row,
            )
            .optional()?)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_api_key(
        &self,
        name: String,
        key_prefix: String,
        key_hash: String,
        role: String,
        scopes_json: String,
        expires_at: Option<i64>,
        now: i64,
    ) -> Result<i64, AppError> {
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO api_keys (name, key_prefix, key_hash, role, scopes_json, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![name, key_prefix, key_hash, role, scopes_json, expires_at, now],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    pub async fn update_api_key(
        &self,
        id: i64,
        name: String,
        role: String,
        scopes_json: String,
        expires_at: Option<i64>,
    ) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute(
                "UPDATE api_keys SET name = ?1, role = ?2, scopes_json = ?3, expires_at = ?4
                 WHERE id = ?5 AND revoked_at IS NULL",
                params![name, role, scopes_json, expires_at, id],
            )?;
            Ok(n)
        })
        .await
    }

    pub async fn revoke_api_key(&self, id: i64, now: i64) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute(
                "UPDATE api_keys SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                params![now, id],
            )?;
            Ok(n)
        })
        .await
    }

    pub async fn delete_api_key(&self, id: i64) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute("DELETE FROM api_keys WHERE id = ?1", params![id])?;
            Ok(n)
        })
        .await
    }

    pub async fn touch_api_key(&self, id: i64, now: i64) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "UPDATE api_keys SET last_used_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
            Ok(())
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Login logs
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_login_log(
        &self,
        username: String,
        ip: String,
        user_agent: String,
        result: String,
        reason: String,
        created_at: i64,
    ) -> Result<i64, AppError> {
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO login_logs (username, ip, user_agent, result, reason, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![username, ip, user_agent, result, reason, created_at],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_login_logs(
        &self,
        page: u64,
        page_size: u64,
        result: Option<String>,
        ip: Option<String>,
        username: Option<String>,
        from: Option<i64>,
        to: Option<i64>,
    ) -> Result<(Vec<LoginLogRow>, u64), AppError> {
        let result = result.unwrap_or_default();
        let ip_pattern = ip
            .map(|v| format!("%{}%", escape_like(&v)))
            .unwrap_or_default();
        let username_pattern = username
            .map(|v| format!("%{}%", escape_like(&v)))
            .unwrap_or_default();
        let from = from.unwrap_or(0);
        let to = to.unwrap_or(0);
        self.with_conn(move |c| {
            let where_sql = "WHERE (?1 = '' OR result = ?1)
                AND (?2 = '' OR ip LIKE ?2 ESCAPE '\\')
                AND (?3 = '' OR username LIKE ?3 ESCAPE '\\')
                AND (?4 <= 0 OR created_at >= ?4)
                AND (?5 <= 0 OR created_at <= ?5)";
            let total: i64 = c.query_row(
                &format!("SELECT COUNT(*) FROM login_logs {where_sql}"),
                params![result, ip_pattern, username_pattern, from, to],
                |row| row.get(0),
            )?;
            let mut stmt = c.prepare(&format!(
                "SELECT id, username, ip, user_agent, result, reason, created_at
                 FROM login_logs {where_sql}
                 ORDER BY created_at DESC, id DESC LIMIT ?6 OFFSET ?7"
            ))?;
            let rows = stmt
                .query_map(
                    params![
                        result,
                        ip_pattern,
                        username_pattern,
                        from,
                        to,
                        page_size as i64,
                        ((page - 1) * page_size) as i64
                    ],
                    |row| {
                        Ok(LoginLogRow {
                            id: row.get(0)?,
                            username: row.get(1)?,
                            ip: row.get(2)?,
                            user_agent: row.get(3)?,
                            result: row.get(4)?,
                            reason: row.get(5)?,
                            created_at: row.get(6)?,
                        })
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok((rows, total.max(0) as u64))
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Sessions
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn create_session(
        &self,
        user_id: i64,
        token_hash: String,
        csrf_token: String,
        ip: String,
        user_agent: String,
        created_at: i64,
        expires_at: i64,
    ) -> Result<String, AppError> {
        let id = crate::auth::random_hex(16);
        let session_id = id.clone();
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO sessions
                 (id, user_id, token_hash, csrf_token, ip, user_agent, created_at, last_active_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
                params![
                    session_id,
                    user_id,
                    token_hash,
                    csrf_token,
                    ip,
                    user_agent,
                    created_at,
                    expires_at
                ],
            )?;
            Ok(())
        })
        .await?;
        Ok(id)
    }

    pub async fn find_session_by_token_hash(
        &self,
        token_hash: String,
    ) -> Result<Option<SessionRow>, AppError> {
        self.with_conn(move |c| {
            let s = c
                .query_row(
                    "SELECT s.id, s.user_id, u.username, u.role, s.csrf_token, s.ip, s.user_agent,
                            s.created_at, s.last_active_at, s.expires_at
                     FROM sessions s JOIN users u ON u.id = s.user_id
                     WHERE s.token_hash = ?1",
                    params![token_hash],
                    |row| {
                        Ok(SessionRow {
                            id: row.get(0)?,
                            user_id: row.get(1)?,
                            username: row.get(2)?,
                            role: row.get(3)?,
                            csrf_token: row.get(4)?,
                            ip: row.get(5)?,
                            user_agent: row.get(6)?,
                            created_at: row.get(7)?,
                            last_active_at: row.get(8)?,
                            expires_at: row.get(9)?,
                        })
                    },
                )
                .optional()?;
            Ok(s)
        })
        .await
    }

    pub async fn touch_session(&self, session_id: String, now: i64) -> Result<(), AppError> {
        self.with_conn(move |c| {
            c.execute(
                "UPDATE sessions SET last_active_at = ?1 WHERE id = ?2",
                params![now, session_id],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn delete_all_sessions(&self) -> Result<(), AppError> {
        self.with_conn(|c| {
            c.execute("DELETE FROM sessions", [])?;
            Ok(())
        })
        .await
    }

    pub async fn delete_session_by_token_hash(
        &self,
        token_hash: String,
    ) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute(
                "DELETE FROM sessions WHERE token_hash = ?1",
                params![token_hash],
            )?;
            Ok(n)
        })
        .await
    }

    pub async fn delete_session_for_user(
        &self,
        session_id: String,
        user_id: i64,
    ) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute(
                "DELETE FROM sessions WHERE id = ?1 AND user_id = ?2",
                params![session_id, user_id],
            )?;
            Ok(n)
        })
        .await
    }

    pub async fn delete_other_sessions(
        &self,
        user_id: i64,
        keep_session_id: String,
    ) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND id <> ?2",
                params![user_id, keep_session_id],
            )?;
            Ok(n)
        })
        .await
    }

    #[allow(dead_code)]
    pub async fn delete_user_sessions(&self, user_id: i64) -> Result<usize, AppError> {
        self.with_conn(move |c| {
            let n = c.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?;
            Ok(n)
        })
        .await
    }

    pub async fn list_sessions(&self, user_id: i64) -> Result<Vec<SessionInfo>, AppError> {
        self.with_conn(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, ip, user_agent, created_at, last_active_at, expires_at
                 FROM sessions WHERE user_id = ?1 ORDER BY last_active_at DESC",
            )?;
            let rows = stmt.query_map(params![user_id], |row| {
                Ok(SessionInfo {
                    id: row.get(0)?,
                    ip: row.get(1)?,
                    user_agent: row.get(2)?,
                    created_at: row.get(3)?,
                    last_active_at: row.get(4)?,
                    expires_at: row.get(5)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Audit logs
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_toolbox_run(
        &self,
        kind: String,
        action: String,
        target: String,
        result: String,
        detail_json: String,
        actor: String,
    ) -> Result<i64, AppError> {
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO toolbox_runs
                 (kind, action, target, result, detail_json, actor, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![kind, action, target, result, detail_json, actor, now_unix()],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    pub async fn list_toolbox_runs(&self, limit: u32) -> Result<Vec<ToolboxRunRow>, AppError> {
        let limit = i64::from(limit.clamp(1, 500));
        self.with_conn(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, kind, action, target, result, detail_json, actor, created_at
                 FROM toolbox_runs ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit], |row| {
                Ok(ToolboxRunRow {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    action: row.get(2)?,
                    target: row.get(3)?,
                    result: row.get(4)?,
                    detail_json: row.get(5)?,
                    actor: row.get(6)?,
                    created_at: row.get(7)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_audit(
        &self,
        actor: String,
        ip: String,
        action: String,
        target: String,
        result: String,
        detail: String,
        duration_ms: i64,
        created_at: i64,
    ) -> Result<i64, AppError> {
        self.with_conn(move |c| {
            c.execute(
                "INSERT INTO audit_logs
                 (actor, ip, action, target, result, detail, duration_ms, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    actor,
                    ip,
                    action,
                    target,
                    result,
                    detail,
                    duration_ms,
                    created_at
                ],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    pub async fn list_audit(
        &self,
        page: u64,
        page_size: u64,
        action: Option<String>,
    ) -> Result<(Vec<AuditRow>, u64), AppError> {
        self.with_conn(move |c| {
            let (total, mut rows): (u64, Vec<AuditRow>) = match action.as_deref() {
                Some(a) if !a.is_empty() => {
                    if let Some(stem) = a.strip_suffix('.') {
                        let upper = format!("{stem}/");
                        let total: i64 = c.query_row(
                            "SELECT COUNT(*) FROM audit_logs WHERE action >= ?1 AND action < ?2",
                            params![a, upper],
                            |row| row.get(0),
                        )?;
                        let mut stmt = c.prepare(
                            "SELECT id, actor, ip, action, target, result, detail, duration_ms, created_at
                             FROM audit_logs WHERE action >= ?1 AND action < ?2
                             ORDER BY id DESC LIMIT ?3 OFFSET ?4",
                        )?;
                        let mapped = stmt.query_map(
                            params![a, upper, page_size as i64, ((page - 1) * page_size) as i64],
                            |row| {
                                Ok(AuditRow {
                                    id: row.get(0)?,
                                    actor: row.get(1)?,
                                    ip: row.get(2)?,
                                    action: row.get(3)?,
                                    target: row.get(4)?,
                                    result: row.get(5)?,
                                    detail: row.get(6)?,
                                    duration_ms: row.get(7)?,
                                    created_at: row.get(8)?,
                                })
                            },
                        )?;
                        let mut v = Vec::new();
                        for r in mapped {
                            v.push(r?);
                        }
                        (total.max(0) as u64, v)
                    } else {
                        let total: i64 = c.query_row(
                            "SELECT COUNT(*) FROM audit_logs WHERE action = ?1",
                            params![a],
                            |row| row.get(0),
                        )?;
                        let mut stmt = c.prepare(
                            "SELECT id, actor, ip, action, target, result, detail, duration_ms, created_at
                             FROM audit_logs WHERE action = ?1
                             ORDER BY id DESC LIMIT ?2 OFFSET ?3",
                        )?;
                        let mapped = stmt.query_map(
                            params![a, page_size as i64, ((page - 1) * page_size) as i64],
                            |row| {
                                Ok(AuditRow {
                                    id: row.get(0)?,
                                    actor: row.get(1)?,
                                    ip: row.get(2)?,
                                    action: row.get(3)?,
                                    target: row.get(4)?,
                                    result: row.get(5)?,
                                    detail: row.get(6)?,
                                    duration_ms: row.get(7)?,
                                    created_at: row.get(8)?,
                                })
                            },
                        )?;
                        let mut v = Vec::new();
                        for r in mapped {
                            v.push(r?);
                        }
                        (total.max(0) as u64, v)
                    }
                }
                _ => {
                    let total: i64 =
                        c.query_row("SELECT COUNT(*) FROM audit_logs", [], |row| row.get(0))?;
                    let mut stmt = c.prepare(
                        "SELECT id, actor, ip, action, target, result, detail, duration_ms, created_at
                         FROM audit_logs ORDER BY id DESC LIMIT ?1 OFFSET ?2",
                    )?;
                    let mapped = stmt.query_map(
                        params![page_size as i64, ((page - 1) * page_size) as i64],
                        |row| {
                            Ok(AuditRow {
                                id: row.get(0)?,
                                actor: row.get(1)?,
                                ip: row.get(2)?,
                                action: row.get(3)?,
                                target: row.get(4)?,
                                result: row.get(5)?,
                                detail: row.get(6)?,
                                duration_ms: row.get(7)?,
                                created_at: row.get(8)?,
                            })
                        },
                    )?;
                    let mut v = Vec::new();
                    for r in mapped {
                        v.push(r?);
                    }
                    (total.max(0) as u64, v)
                }
            };
            rows.shrink_to_fit();
            Ok((rows, total))
        })
        .await
    }
}

const ALERT_EVENT_SELECT: &str =
    "SELECT e.id, e.rule_id, COALESCE(r.name, ''), e.ts, e.kind, e.event,
    CASE WHEN e.metric = '' THEN e.kind ELSE e.metric END,
    e.value, e.threshold, e.level, e.message, e.status,
    COALESCE(e.triggered_at, e.ts), e.resolved_at, e.sent, e.failed, e.detail, e.created_at
    FROM alert_events e LEFT JOIN alert_rules r ON r.id = e.rule_id";

fn alert_rule_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AlertRule> {
    let raw: String = row.get(8)?;
    Ok(AlertRule {
        id: row.get(0)?,
        name: row.get(1)?,
        metric: row.get(2)?,
        operator: row.get(3)?,
        threshold: row.get(4)?,
        duration_sec: row.get(5)?,
        level: row.get(6)?,
        enabled: row.get::<_, i64>(7)? != 0,
        channels: serde_json::from_str(&raw).unwrap_or_default(),
        last_triggered_at: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

fn notify_channel_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NotifyChannel> {
    let raw: String = row.get(3)?;
    Ok(NotifyChannel {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: row.get(2)?,
        config: serde_json::from_str(&raw).unwrap_or_default(),
        enabled: row.get::<_, i64>(4)? != 0,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn alert_event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AlertEventRecord> {
    let event: String = row.get(5)?;
    let raw_status: String = row.get(11)?;
    let status = if raw_status == "open" && event == "resolved" {
        "resolved".to_string()
    } else {
        raw_status
    };
    Ok(AlertEventRecord {
        id: row.get(0)?,
        rule_id: row.get(1)?,
        rule_name: row.get(2)?,
        ts: row.get(3)?,
        kind: row.get(4)?,
        event,
        metric: row.get(6)?,
        value: row.get(7)?,
        threshold: row.get(8)?,
        level: row.get(9)?,
        message: row.get(10)?,
        status,
        triggered_at: row.get(12)?,
        resolved_at: row.get(13)?,
        sent: row.get(14)?,
        failed: row.get(15)?,
        detail: row.get(16)?,
        created_at: row.get(17)?,
    })
}

fn run_migrations(conn: &mut Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY NOT NULL,
            applied_at INTEGER NOT NULL
        );",
    )?;
    let mut applied: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT version FROM schema_migrations ORDER BY version")?;
        let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
        let mut v = Vec::new();
        for r in rows {
            v.push(r?);
        }
        v
    };
    for (version, sql) in MIGRATIONS {
        if applied.contains(version) {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            params![version, now_unix()],
        )?;
        tx.commit()?;
        applied.push(*version);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, future::Future};

    fn block_on<F: Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    fn temp_db(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zaook-db-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("zaook.db")
    }

    #[test]
    fn opens_with_wal_and_seeds_theme() {
        block_on(async {
            let path = temp_db("wal");
            let db = Db::open(&path).unwrap();
            assert_eq!(db.journal_mode().await.unwrap(), "wal");
            let migrations = db.migrations().await.unwrap();
            assert_eq!(migrations.len(), MIGRATIONS.len());
            assert_eq!(migrations[1].version, 2);

            let settings = db.all_settings().await.unwrap();
            assert_eq!(
                settings.get(DEFAULT_THEME_KEY).map(String::as_str),
                Some(DEFAULT_THEME_VALUE)
            );
            assert_eq!(
                settings.get(ONBOARDING_KEY).map(String::as_str),
                Some("false")
            );
            db.ping().await.unwrap();

            db.set_setting(DEFAULT_THEME_KEY, "dark").await.unwrap();
            let settings = db.all_settings().await.unwrap();
            assert_eq!(
                settings.get(DEFAULT_THEME_KEY).map(String::as_str),
                Some("dark")
            );

            drop(db);
            let reopened = Db::open(&path).unwrap();
            assert_eq!(reopened.migrations().await.unwrap(), migrations);
            let settings = reopened.all_settings().await.unwrap();
            assert_eq!(
                settings.get(DEFAULT_THEME_KEY).map(String::as_str),
                Some("dark")
            );
            let _ = fs::remove_dir_all(path.parent().unwrap());
        });
    }

    #[tokio::test]
    async fn metric_samples_migrate_roundtrip_and_expire_at_24_hours() {
        let path = temp_db("metrics");
        let db = Db::open(&path).unwrap();
        let index: String = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT name FROM pragma_index_info('idx_metric_samples_ts')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index, "ts");
        let point = |ts| MetricPoint {
            ts,
            cpu_percent: 12.3,
            mem_used_bytes: 123456,
            mem_total_bytes: 456789,
            load1: 0.42,
            net_rx_bytes: 1000,
            net_tx_bytes: 2000,
            disk_used_bytes: 3000,
            disk_total_bytes: 4000,
            top_procs: Vec::new(),
        };
        for ts in [101, 100, 86_500] {
            db.record_metric(point(ts)).await.unwrap();
        }
        assert_eq!(
            db.metric_samples(100, 101).await.unwrap(),
            [point(100), point(101)]
        );
        db.record_metric(point(86_501)).await.unwrap();
        drop(db);
        let reopened = Db::open(&path).unwrap();
        assert_eq!(
            reopened.metric_samples(0, 86_501).await.unwrap(),
            [point(101), point(86_500), point(86_501)]
        );
        drop(reopened);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn user_session_and_audit_roundtrip() {
        block_on(async {
            let path = temp_db("auth");
            let db = Db::open(&path).unwrap();
            assert_eq!(db.count_users().await.unwrap(), 0);
            let uid = db
                .create_user("admin".into(), "hash".into(), 100)
                .await
                .unwrap();
            assert_eq!(db.count_users().await.unwrap(), 1);
            let u = db.find_user_by_username("admin").await.unwrap().unwrap();
            assert_eq!(u.id, uid);
            assert_eq!(u.password_hash, "hash");

            let sid = db
                .create_session(
                    uid,
                    "token-hash".into(),
                    "csrf".into(),
                    "127.0.0.1".into(),
                    "ua".into(),
                    100,
                    1000,
                )
                .await
                .unwrap();
            let s = db
                .find_session_by_token_hash("token-hash".into())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(s.id, sid);
            assert_eq!(s.username, "admin");
            assert_eq!(db.list_sessions(uid).await.unwrap().len(), 1);

            let sid2 = db
                .create_session(
                    uid,
                    "token-hash-2".into(),
                    "csrf2".into(),
                    "127.0.0.1".into(),
                    "ua".into(),
                    100,
                    2000,
                )
                .await
                .unwrap();
            assert_eq!(db.delete_other_sessions(uid, sid).await.unwrap(), 1);
            assert!(
                db.find_session_by_token_hash("token-hash-2".into())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(db.list_sessions(uid).await.unwrap().len(), 1);
            assert_eq!(db.delete_session_for_user(sid2, uid).await.unwrap(), 0);

            db.insert_audit(
                "admin".into(),
                "127.0.0.1".into(),
                "login".into(),
                "admin".into(),
                "success".into(),
                "{}".into(),
                5,
                100,
            )
            .await
            .unwrap();
            db.insert_audit(
                "admin".into(),
                "127.0.0.1".into(),
                "logout".into(),
                "admin".into(),
                "success".into(),
                "{}".into(),
                3,
                101,
            )
            .await
            .unwrap();
            let (rows, total) = db.list_audit(1, 20, None).await.unwrap();
            assert_eq!(total, 2);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].action, "logout");
            let (rows, total) = db.list_audit(1, 20, Some("login".into())).await.unwrap();
            assert_eq!(total, 1);
            assert_eq!(rows.len(), 1);

            let _ = fs::remove_dir_all(path.parent().unwrap());
        });
    }

    #[test]
    fn audit_action_prefix_and_exact_filter() {
        block_on(async {
            let path = temp_db("audit-filter");
            let db = Db::open(&path).unwrap();

            let actions = [
                "process.signal",
                "process_other",
                "service.action",
                "service.unit_save",
                "service.unit_rollback",
                "foo%bar.x",
                "fooXbar.x",
                "foo_bar.y",
            ];
            for (i, act) in actions.iter().enumerate() {
                db.insert_audit(
                    "admin".into(),
                    "127.0.0.1".into(),
                    (*act).into(),
                    "target".into(),
                    "success".into(),
                    "{}".into(),
                    1,
                    100 + i as i64,
                )
                .await
                .unwrap();
            }

            // Prefix match: "process." matches only "process.signal"
            let (rows, total) = db.list_audit(1, 20, Some("process.".into())).await.unwrap();
            assert_eq!(total, 1);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].action, "process.signal");

            // Prefix match with pagination and DESC order: "service."
            let (rows, total) = db.list_audit(1, 2, Some("service.".into())).await.unwrap();
            assert_eq!(total, 3);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].action, "service.unit_rollback");
            assert_eq!(rows[1].action, "service.unit_save");

            let (rows, total) = db.list_audit(2, 2, Some("service.".into())).await.unwrap();
            assert_eq!(total, 3);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].action, "service.action");

            // Exact match: "service.action" matches only itself; "service" matches none
            let (rows, total) = db
                .list_audit(1, 20, Some("service.action".into()))
                .await
                .unwrap();
            assert_eq!(total, 1);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].action, "service.action");

            let (rows, total) = db.list_audit(1, 20, Some("service".into())).await.unwrap();
            assert_eq!(total, 0);
            assert!(rows.is_empty());

            // Wildcard characters in prefix must not over-match
            let (rows, total) = db.list_audit(1, 20, Some("foo%bar.".into())).await.unwrap();
            assert_eq!(total, 1);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].action, "foo%bar.x");

            let (rows, total) = db.list_audit(1, 20, Some("foo_bar.".into())).await.unwrap();
            assert_eq!(total, 1);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].action, "foo_bar.y");

            let _ = fs::remove_dir_all(path.parent().unwrap());
        });
    }
}
