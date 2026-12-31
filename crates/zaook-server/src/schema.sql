CREATE TABLE settings (
    key        TEXT PRIMARY KEY NOT NULL,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO settings (key, value, updated_at)
VALUES ('ui.theme', 'system', CAST(strftime('%s', 'now') AS INTEGER)),
       ('onboarding.completed', 'false', CAST(strftime('%s', 'now') AS INTEGER));

CREATE TABLE users (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    username      TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role          TEXT NOT NULL DEFAULT 'admin',
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    totp_secret   TEXT NOT NULL DEFAULT '',
    totp_enabled  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE sessions (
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
CREATE INDEX idx_sessions_user_id ON sessions(user_id);
CREATE INDEX idx_sessions_expires_at ON sessions(expires_at);

CREATE TABLE audit_logs (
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
CREATE INDEX idx_audit_logs_created_at ON audit_logs(created_at DESC);
CREATE INDEX idx_audit_logs_action ON audit_logs(action);

CREATE TABLE module_states (
    id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    config_json TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL
);

CREATE TABLE metric_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    cpu_percent REAL NOT NULL,
    mem_used_bytes INTEGER NOT NULL,
    mem_total_bytes INTEGER NOT NULL,
    load1 REAL NOT NULL,
    net_rx_bytes INTEGER NOT NULL,
    net_tx_bytes INTEGER NOT NULL,
    disk_used_bytes INTEGER NOT NULL,
    disk_total_bytes INTEGER NOT NULL,
    top_procs TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX idx_metric_samples_ts ON metric_samples (ts);

CREATE TABLE alert_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts         INTEGER NOT NULL,
    kind       TEXT NOT NULL,
    event      TEXT NOT NULL,
    value      REAL NOT NULL,
    threshold  REAL NOT NULL,
    sent       INTEGER NOT NULL DEFAULT 0,
    failed     INTEGER NOT NULL DEFAULT 0,
    detail     TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    rule_id    INTEGER REFERENCES alert_rules(id) ON DELETE SET NULL,
    metric     TEXT NOT NULL DEFAULT '',
    level      TEXT NOT NULL DEFAULT 'warning',
    message    TEXT NOT NULL DEFAULT '',
    status     TEXT NOT NULL DEFAULT 'open',
    triggered_at INTEGER,
    resolved_at INTEGER
);
CREATE INDEX idx_alert_events_created_at ON alert_events(created_at DESC);
CREATE INDEX idx_alert_events_rule ON alert_events(rule_id, id DESC);
CREATE INDEX idx_alert_events_status ON alert_events(status);

CREATE TABLE app_plans (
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
CREATE INDEX idx_app_plans_expires_at ON app_plans(expires_at);

CREATE TABLE app_operations (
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
CREATE UNIQUE INDEX idx_app_operations_actor_idem
    ON app_operations(actor, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
CREATE INDEX idx_app_operations_created_at
    ON app_operations(created_at DESC);

CREATE TABLE app_operation_steps (
    operation_id TEXT NOT NULL,
    step_index   INTEGER NOT NULL,
    name         TEXT NOT NULL,
    state        TEXT NOT NULL,
    receipt      TEXT NOT NULL DEFAULT '',
    error        TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (operation_id, step_index),
    FOREIGN KEY (operation_id) REFERENCES app_operations(id) ON DELETE CASCADE
);

CREATE TABLE app_metadata (
    key        TEXT PRIMARY KEY NOT NULL,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE app_instances (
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
CREATE UNIQUE INDEX idx_app_instances_app_id ON app_instances(app_id);

CREATE TABLE websites (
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
    updated_at  INTEGER NOT NULL,
    settings    TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE database_instances (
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

CREATE TABLE mail_domains (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    domain     TEXT NOT NULL UNIQUE,
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE mail_mailboxes (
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
CREATE INDEX idx_mail_mailboxes_domain_id ON mail_mailboxes(domain_id);

CREATE TABLE ftp_accounts (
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
CREATE INDEX idx_ftp_accounts_username ON ftp_accounts(username);

CREATE TABLE backup_jobs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    kind        TEXT NOT NULL,
    target_id   TEXT NOT NULL DEFAULT '',
    name        TEXT NOT NULL,
    filename    TEXT NOT NULL UNIQUE,
    size_bytes  INTEGER NOT NULL DEFAULT 0,
    status      TEXT NOT NULL DEFAULT 'completed',
    created_at  INTEGER NOT NULL,
    finished_at INTEGER,
    note        TEXT NOT NULL DEFAULT '',
    cron_job_id INTEGER REFERENCES cron_jobs(id) ON DELETE SET NULL
);
CREATE INDEX idx_backup_jobs_created_at ON backup_jobs(created_at DESC);
CREATE INDEX idx_backup_jobs_kind ON backup_jobs(kind);
CREATE INDEX idx_backup_jobs_owner ON backup_jobs(cron_job_id, kind, target_id, id DESC)
    WHERE cron_job_id IS NOT NULL;

CREATE TABLE cron_jobs (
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
CREATE INDEX idx_cron_jobs_enabled ON cron_jobs(enabled);

CREATE TABLE cron_run_logs (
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
CREATE INDEX idx_cron_run_logs_job_id ON cron_run_logs(job_id, id DESC);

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

CREATE TABLE ip_bans (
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
CREATE INDEX idx_ip_bans_status ON ip_bans(status, created_at DESC);

CREATE TABLE security_scans (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    score       INTEGER NOT NULL DEFAULT 0,
    items_json  TEXT NOT NULL DEFAULT '[]',
    status      TEXT NOT NULL CHECK(status IN ('completed','failed'))
);

CREATE TABLE firewall_forwards (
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

CREATE TABLE alert_rules (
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

CREATE TABLE notify_channels (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK(kind IN ('smtp','webhook','dashboard')),
    config_json TEXT NOT NULL DEFAULT '{}',
    enabled     INTEGER NOT NULL DEFAULT 1,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE TABLE process_snapshots (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    ts   INTEGER NOT NULL,
    pid  INTEGER NOT NULL,
    name TEXT NOT NULL,
    cpu  REAL NOT NULL,
    mem  REAL NOT NULL,
    cmd  TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_process_snapshots_ts ON process_snapshots(ts DESC);

CREATE TABLE roles (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    name             TEXT NOT NULL UNIQUE,
    description      TEXT NOT NULL DEFAULT '',
    permissions_json TEXT NOT NULL DEFAULT '[]',
    builtin          INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);
INSERT INTO roles (name, description, permissions_json, builtin, created_at, updated_at)
VALUES
('admin', '内置管理员角色，拥有全部权限', '["*"]', 1,
 CAST(strftime('%s', 'now') AS INTEGER), CAST(strftime('%s', 'now') AS INTEGER)),
('operator', '内置运维角色，可管理业务模块', '["system.read","audit.read","files.read","files.write","metrics.read","terminal.read","terminal.execute","recordings.manage","network.read","firewall.manage","docker.read","docker.manage","ops.read","processes.manage","ports.read","services.manage","cron.manage","cron.run","apps.read","apps.manage","websites.read","websites.manage","website.read","website.manage","certificates.read","certificates.manage","databases.read","databases.manage","firewalls.read","firewalls.manage","ssh.read","ssh.manage","servers.read","servers.manage","syslog.read","syslog.manage","mail.read","mail.write","mail.send","mail.manage","agents.read","agents.run","agents.merge","agents.manage","bots.read","bots.manage","bots.run","bots.approve","connections.read","connections.manage","ftp.read","ftp.manage","backups.read","backups.manage","tasks.manage","monitor.read","monitor.manage","toolbox.read","toolbox.manage"]', 1,
 CAST(strftime('%s', 'now') AS INTEGER), CAST(strftime('%s', 'now') AS INTEGER)),
('viewer', '内置只读角色，仅可查看', '["system.read","files.read","metrics.read","terminal.read","network.read","docker.read","ops.read","ports.read","apps.read","websites.read","website.read","certificates.read","databases.read","firewalls.read","ssh.read","servers.read","syslog.read","mail.read","agents.read","ftp.read","backups.read","monitor.read","toolbox.read"]', 1,
 CAST(strftime('%s', 'now') AS INTEGER), CAST(strftime('%s', 'now') AS INTEGER));

CREATE TABLE api_keys (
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
CREATE INDEX idx_api_keys_hash ON api_keys(key_hash);

CREATE TABLE login_logs (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    username   TEXT NOT NULL,
    ip         TEXT NOT NULL,
    user_agent TEXT NOT NULL DEFAULT '',
    result     TEXT NOT NULL,
    reason     TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_login_logs_created_at ON login_logs(created_at DESC);
CREATE INDEX idx_login_logs_result ON login_logs(result);
CREATE INDEX idx_login_logs_ip ON login_logs(ip);

CREATE TABLE toolbox_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    kind        TEXT NOT NULL,
    action      TEXT NOT NULL,
    target      TEXT NOT NULL DEFAULT '',
    result      TEXT NOT NULL,
    detail_json TEXT NOT NULL DEFAULT '{}',
    actor       TEXT NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL
);
CREATE INDEX idx_toolbox_runs_created_at ON toolbox_runs(created_at DESC);
CREATE INDEX idx_toolbox_runs_kind ON toolbox_runs(kind);

CREATE TABLE agent_repos (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    root TEXT NOT NULL UNIQUE,
    default_branch TEXT NOT NULL DEFAULT 'main',
    worktree_root TEXT NOT NULL,
    gate_command TEXT NOT NULL DEFAULT 'bash scripts/check.sh',
    created_at INTEGER NOT NULL
);

CREATE TABLE rooms (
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

CREATE TABLE room_members (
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

CREATE TABLE room_messages (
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
CREATE INDEX idx_room_messages_room ON room_messages(room_id, id);

CREATE TABLE room_memory (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE file_locks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES room_members(id) ON DELETE CASCADE,
    path_glob TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(room_id, path_glob)
);

CREATE TABLE merge_queue (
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
CREATE INDEX idx_merge_queue_status ON merge_queue(status, id);

CREATE TABLE mail_accounts (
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

CREATE TABLE mail_folders (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  name TEXT NOT NULL, special_use TEXT NOT NULL DEFAULT '',
  uidvalidity INTEGER NOT NULL DEFAULT 0, uidnext INTEGER NOT NULL DEFAULT 0,
  unread INTEGER NOT NULL DEFAULT 0, total INTEGER NOT NULL DEFAULT 0,
  last_synced_at INTEGER, UNIQUE(account_id, name)
);
CREATE INDEX idx_mail_folders_account ON mail_folders(account_id);

CREATE TABLE mail_messages (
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
CREATE INDEX idx_mail_messages_folder_date ON mail_messages(folder_id, date_ts DESC);
CREATE INDEX idx_mail_messages_account ON mail_messages(account_id);

CREATE TABLE mail_attachments (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  message_id INTEGER NOT NULL REFERENCES mail_messages(id) ON DELETE CASCADE,
  filename TEXT NOT NULL DEFAULT '', mime TEXT NOT NULL DEFAULT '',
  size INTEGER NOT NULL DEFAULT 0, cid TEXT NOT NULL DEFAULT '',
  storage_path TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_mail_attachments_message ON mail_attachments(message_id);

CREATE TABLE mail_drafts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  in_reply_to TEXT NOT NULL DEFAULT '', to_addrs TEXT NOT NULL DEFAULT '',
  cc_addrs TEXT NOT NULL DEFAULT '', bcc_addrs TEXT NOT NULL DEFAULT '',
  subject TEXT NOT NULL DEFAULT '', body_text TEXT NOT NULL DEFAULT '',
  body_html TEXT NOT NULL DEFAULT '', attachments_json TEXT NOT NULL DEFAULT '[]',
  updated_at INTEGER NOT NULL
);
CREATE INDEX idx_mail_drafts_account ON mail_drafts(account_id);

CREATE TABLE mail_outbox (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  draft_id INTEGER REFERENCES mail_drafts(id) ON DELETE SET NULL,
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  idempotency_key TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL DEFAULT 'queued',
  attempts INTEGER NOT NULL DEFAULT 0,
  scheduled_at INTEGER NOT NULL DEFAULT 0,
  last_error TEXT NOT NULL DEFAULT '', sent_at INTEGER,
  created_at INTEGER NOT NULL,
  attachments_json TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX idx_mail_outbox_status ON mail_outbox(status, scheduled_at);

CREATE VIRTUAL TABLE mail_messages_fts USING fts5(
  subject, from_addr, to_addrs, snippet,
  content='mail_messages', content_rowid='id'
);
CREATE TRIGGER mail_messages_ai AFTER INSERT ON mail_messages BEGIN
  INSERT INTO mail_messages_fts(rowid, subject, from_addr, to_addrs, snippet)
  VALUES (new.id, new.subject, new.from_addr, new.to_addrs, new.snippet);
END;
CREATE TRIGGER mail_messages_ad AFTER DELETE ON mail_messages BEGIN
  INSERT INTO mail_messages_fts(mail_messages_fts, rowid, subject, from_addr, to_addrs, snippet)
  VALUES ('delete', old.id, old.subject, old.from_addr, old.to_addrs, old.snippet);
END;
CREATE TRIGGER mail_messages_au AFTER UPDATE ON mail_messages BEGIN
  INSERT INTO mail_messages_fts(mail_messages_fts, rowid, subject, from_addr, to_addrs, snippet)
  VALUES ('delete', old.id, old.subject, old.from_addr, old.to_addrs, old.snippet);
  INSERT INTO mail_messages_fts(rowid, subject, from_addr, to_addrs, snippet)
  VALUES (new.id, new.subject, new.from_addr, new.to_addrs, new.snippet);
END;

CREATE TABLE mail_uploads (
  token TEXT PRIMARY KEY NOT NULL,
  filename TEXT NOT NULL,
  mime TEXT NOT NULL,
  size INTEGER NOT NULL,
  storage_path TEXT NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE TABLE ssl_acme_accounts (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  name        TEXT NOT NULL UNIQUE,
  directory_url TEXT NOT NULL,
  email       TEXT NOT NULL DEFAULT '',
  account_url TEXT NOT NULL DEFAULT '',
  key_pem     TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

CREATE TABLE ssl_dns_accounts (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  name        TEXT NOT NULL UNIQUE,
  provider    TEXT NOT NULL,
  credentials TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

CREATE TABLE ssl_acme_orders (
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

CREATE TABLE user_resource_scopes (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  resource_type TEXT NOT NULL,
  resource_id   TEXT NOT NULL,
  actions_json  TEXT NOT NULL DEFAULT '["read"]',
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  UNIQUE(user_id, resource_type, resource_id)
);
