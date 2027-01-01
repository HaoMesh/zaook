use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    os::fd::AsRawFd,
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

/// Marker of the current schema snapshot. Bump whenever `SCHEMA` changes:
/// databases with an older marker are archived and rebuilt from scratch,
/// with no incremental migration path.
pub(crate) const SCHEMA_EPOCH: i64 = 2;

const SCHEMA: &str = concat!(
    include_str!("schema.sql"),
    "\n",
    include_str!("connections.sql"),
    "\n",
    include_str!("hub.sql"),
    "\n",
    include_str!("tooling/intercept.sql"),
    "\n",
    include_str!("connections/extra.sql"),
    "\n",
    include_str!("channels/schema.sql"),
    "\n",
    include_str!("triggers/hooks.sql"),
    "\n",
    include_str!("backup_center/drills.sql"),
    "\n",
    include_str!("backup_center/targets.sql"),
    "\n",
    include_str!("diskscan/retention.sql"),
    "\n",
    include_str!("servers.sql"),
    "\n",
    include_str!("security_findings.sql"),
    "\n",
    "CREATE TABLE IF NOT EXISTS merge_attempts (
        queue_id INTEGER PRIMARY KEY REFERENCES merge_queue(id) ON DELETE CASCADE,
        attempt INTEGER NOT NULL DEFAULT 1
     );
     CREATE TABLE IF NOT EXISTS daily_subscriptions (
        user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        next_day INTEGER NOT NULL
     );"
);

const REQUIRED_TABLES: &[&str] = &[
    "settings",
    "users",
    "sessions",
    "audit_logs",
    "module_states",
    "metric_samples",
    "alert_rules",
    "notify_channels",
    "alert_events",
    "app_plans",
    "app_operations",
    "app_operation_steps",
    "app_metadata",
    "app_instances",
    "websites",
    "database_instances",
    "mail_domains",
    "mail_mailboxes",
    "ftp_accounts",
    "backup_jobs",
    "cron_jobs",
    "cron_run_logs",
    "ssl_certificates",
    "ip_bans",
    "security_scans",
    "firewall_forwards",
    "process_snapshots",
    "roles",
    "api_keys",
    "login_logs",
    "toolbox_runs",
    "agent_repos",
    "rooms",
    "room_members",
    "room_messages",
    "room_memory",
    "file_locks",
    "merge_queue",
    "mail_accounts",
    "mail_folders",
    "mail_messages",
    "mail_messages_fts",
    "mail_attachments",
    "mail_drafts",
    "mail_outbox",
    "mail_uploads",
    "ssl_acme_accounts",
    "ssl_dns_accounts",
    "ssl_acme_orders",
    "user_resource_scopes",
    "connections",
    "bots",
    "bot_connections",
    "bot_sessions",
    "bot_runs",
    "bot_approvals",
];

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn open_read_only(path: &Path) -> Result<Connection, AppError> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::from_bits_retain(rusqlite::ffi::SQLITE_OPEN_NOFOLLOW),
    )?;
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    Ok(conn)
}

pub(crate) fn matches_current_schema(conn: &Connection) -> Result<bool, AppError> {
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if found != SCHEMA_EPOCH {
        return Ok(false);
    }
    for table in REQUIRED_TABLES {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )?;
        if exists == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Rejects an incompatible database during backup restore; the live database
/// itself is rebuilt on open instead of migrated.
pub(crate) fn ensure_current_schema(conn: &Connection) -> Result<(), AppError> {
    if matches_current_schema(conn)? {
        Ok(())
    } else {
        Err(AppError::Validation(
            "数据库结构与当前快照不兼容，无法恢复此备份".into(),
        ))
    }
}

fn database_file_metadata(path: &Path) -> Result<Option<std::fs::Metadata>, AppError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) if !meta.file_type().is_file() => Err(AppError::Validation(format!(
            "数据库路径不是普通文件：{}",
            path.display()
        ))),
        Ok(meta) => Ok(Some(meta)),
    }
}

fn schema_incompatible(path: &Path) -> Result<bool, AppError> {
    let Some(meta) = database_file_metadata(path)? else {
        return Ok(false);
    };
    if meta.len() == 0 {
        return Ok(false);
    }
    let conn = open_read_only(path)?;
    Ok(!matches_current_schema(&conn)?)
}

fn initialize_fresh(conn: &mut Connection) -> Result<(), AppError> {
    if matches_current_schema(conn)? {
        return Ok(());
    }
    let tx = conn.transaction()?;
    tx.execute_batch(SCHEMA)?;
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_EPOCH};"))?;
    tx.commit()?;
    Ok(())
}

fn db_lock_path(path: &Path) -> PathBuf {
    with_suffix(path, ".lock")
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(db_lock_path(path))
}

fn flock(file: &File, operation: libc::c_int) -> std::io::Result<()> {
    loop {
        // SAFETY: the file descriptor is live for the duration of the call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), operation) };
        if rc == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn acquire_shared_lock(path: &Path) -> Result<Arc<File>, AppError> {
    let file = open_lock_file(path)
        .map_err(|e| AppError::Internal(format!("无法锁定数据库 {}：{e}", path.display())))?;
    flock(&file, libc::LOCK_SH).map_err(|e| {
        AppError::Io(std::io::Error::new(
            e.kind(),
            format!("无法锁定数据库 {}：{e}", path.display()),
        ))
    })?;
    Ok(Arc::new(file))
}

fn acquire_reset_lock(path: &Path) -> Result<File, AppError> {
    let file = open_lock_file(path)?;
    match flock(&file, libc::LOCK_EX | libc::LOCK_NB) {
        Ok(()) => Ok(file),
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == Some(libc::EWOULDBLOCK) =>
        {
            Err(AppError::Validation(format!(
                "数据库正在使用中：{}。请先停止 zaook-server 服务，再执行 db reset --yes",
                path.display()
            )))
        }
        Err(e) => Err(e.into()),
    }
}

fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid source path")
    })?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid target path")
    })?;
    // SAFETY: both C strings remain valid for the call; RENAME_NOREPLACE refuses
    // to overwrite any existing target.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

struct ResetStage {
    path: PathBuf,
}

impl Drop for ResetStage {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal", ".lock"] {
            let _ = std::fs::remove_file(with_suffix(&self.path, suffix));
        }
    }
}

fn reserve_archive_dir(
    parent: &Path,
    db_name: &std::ffi::OsStr,
    timestamp: i64,
) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let base: String = db_name.to_string_lossy().chars().take(64).collect();
    for _ in 0..16 {
        let path = parent.join(format!(
            "{base}.reset-{timestamp}-{}",
            crate::auth::random_hex(4)
        ));
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "无法分配唯一的数据库归档目录",
    ))
}

fn restore_moved(moved: &[(PathBuf, PathBuf)]) -> bool {
    let mut ok = true;
    for (original, archived) in moved.iter().rev() {
        if original.try_exists().unwrap_or(true) {
            ok = false;
            continue;
        }
        if rename_noreplace(archived, original).is_err() {
            ok = false;
        }
    }
    ok
}

fn reset_sync(path: &Path) -> Result<ResetSummary, AppError> {
    if path == Path::new(":memory:") {
        return Err(AppError::Validation(
            "db reset 需要磁盘上的数据库文件".into(),
        ));
    }
    ensure_dir(parent_dir(path), 0o750)?;
    let _lock = acquire_reset_lock(path)?;

    let mut originals = Vec::new();
    for candidate in [
        path.to_path_buf(),
        with_suffix(path, "-wal"),
        with_suffix(path, "-shm"),
        with_suffix(path, "-journal"),
    ] {
        if database_file_metadata(&candidate)?.is_some() {
            originals.push(candidate);
        }
    }

    let parent = parent_dir(path);
    let db_name = path
        .file_name()
        .ok_or_else(|| AppError::Validation("数据库路径缺少文件名".into()))?;
    let stage = parent.join(format!(
        ".{}.reset-stage-{}",
        db_name
            .to_string_lossy()
            .chars()
            .take(64)
            .collect::<String>(),
        crate::auth::random_hex(8)
    ));
    drop(crate::config::private_file(&stage)?);
    let _stage_guard = ResetStage {
        path: stage.clone(),
    };

    {
        let staged = Db::open_unchecked(&stage)?;
        let busy: i64 = {
            let conn = Db::lock_conn(&staged.conn)?;
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?
        };
        if busy != 0 {
            return Err(AppError::Internal(format!(
                "初始化新数据库失败：WAL checkpoint 返回 busy={busy}"
            )));
        }
    }
    let stage_wal = with_suffix(&stage, "-wal");
    if std::fs::metadata(&stage_wal).is_ok_and(|meta| meta.len() > 0) {
        return Err(AppError::Internal(
            "初始化新数据库失败：WAL 未完全落盘".into(),
        ));
    }

    let archive = if originals.is_empty() {
        None
    } else {
        Some(reserve_archive_dir(parent, db_name, now_unix())?)
    };
    let mut moved = Vec::new();
    if let Some(dir) = &archive {
        for original in &originals {
            let archived = dir.join(original.file_name().unwrap_or(db_name));
            if let Err(error) = rename_noreplace(original, &archived) {
                let restored = restore_moved(&moved);
                if restored {
                    let _ = std::fs::remove_dir(dir);
                }
                return Err(if restored {
                    AppError::Io(error)
                } else {
                    AppError::Internal(format!(
                        "归档旧数据库失败：{error}。部分原文件保留在 {}",
                        dir.display()
                    ))
                });
            }
            moved.push((original.clone(), archived));
        }
    }

    if let Err(error) = rename_noreplace(&stage, path) {
        let restored = restore_moved(&moved);
        if restored && let Some(dir) = &archive {
            let _ = std::fs::remove_dir(dir);
        }
        return Err(if restored {
            AppError::Io(error)
        } else {
            AppError::Internal(format!(
                "安装新数据库失败：{error}。原数据库文件保留在 {}",
                archive
                    .as_ref()
                    .map_or_else(|| String::from("归档目录"), |dir| dir.display().to_string())
            ))
        });
    }
    Ok(ResetSummary { archive })
}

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

/// 图表序列与原始导出的硬性内存上限：SQLite 侧用 LIMIT 约束，避免整批物化。
pub const MAX_HISTORY_SERIES_POINTS: usize = 720;
pub const MAX_HISTORY_EXPORT_POINTS: usize = 20_000;

const METRIC_POINT_COLUMNS: &str = "ts, cpu_percent, mem_used_bytes, mem_total_bytes, load1,
     net_rx_bytes, net_tx_bytes, disk_used_bytes, disk_total_bytes, top_procs";

fn metric_point_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricPoint> {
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
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    data_dir: Arc<std::sync::RwLock<PathBuf>>,
    _lock: Option<Arc<File>>,
}

#[derive(Debug, Clone)]
pub struct ResetSummary {
    pub archive: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
pub struct DbCheckReport {
    pub size: u64,
    pub schema_epoch: i64,
}

/// Offline reset: initialize a fresh database, then archive the old database
/// and its SQLite sidecars together. Existing data is never deleted.
pub async fn reset(path: PathBuf, confirmed: bool) -> Result<ResetSummary, AppError> {
    if !confirmed {
        return Err(AppError::Validation(
            "重置数据库会替换当前数据库，请加 --yes 确认；原数据库会被归档保留".into(),
        ));
    }
    tokio::task::spawn_blocking(move || reset_sync(&path))
        .await
        .map_err(|e| AppError::Internal(format!("db reset task failed: {e}")))?
}

/// Read-only consistency check for an offline database file.
pub fn check_database(path: &Path) -> Result<DbCheckReport, AppError> {
    if path == Path::new(":memory:") {
        return Err(AppError::Validation(
            "db check 需要磁盘上的数据库文件".into(),
        ));
    }
    let meta = database_file_metadata(path)?
        .ok_or_else(|| AppError::Validation(format!("数据库不存在：{}", path.display())))?;
    let conn = open_read_only(path)?;
    if !matches_current_schema(&conn)? {
        return Err(AppError::Validation(format!(
            "数据库结构与当前快照不兼容：{}",
            path.display()
        )));
    }
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(AppError::Validation(format!(
            "数据库完整性检查失败：{integrity}"
        )));
    }
    let violations: i64 =
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if violations != 0 {
        return Err(AppError::Validation(format!(
            "数据库外键检查失败：{violations} 条异常"
        )));
    }
    Ok(DbCheckReport {
        size: meta.len(),
        schema_epoch: SCHEMA_EPOCH,
    })
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        if path != Path::new(":memory:") {
            ensure_dir(parent_dir(path), 0o750)?;
            // Old or partial databases are not migrated: archive them and build
            // a fresh database from the current snapshot.
            if schema_incompatible(path)? {
                reset_sync(path)?;
            }
        }
        Self::open_unchecked(path)
    }

    /// Opens an existing database without ever archiving or rebuilding it.
    /// An incompatible on-disk schema must be reset explicitly with `db reset --yes`.
    pub fn open_existing(path: &Path) -> Result<Self, AppError> {
        if path != Path::new(":memory:") {
            ensure_dir(parent_dir(path), 0o750)?;
            if schema_incompatible(path)? {
                return Err(AppError::Validation(format!(
                    "数据库结构与当前快照不兼容，原库已保留（未归档或重建）：{}；请先备份并显式执行 `zaook-server db reset --yes` 重置数据库",
                    path.display()
                )));
            }
        }
        Self::open_unchecked(path)
    }

    fn open_unchecked(path: &Path) -> Result<Self, AppError> {
        let is_memory = path == Path::new(":memory:");
        let lock = if is_memory {
            None
        } else {
            if schema_incompatible(path)? {
                return Err(AppError::Validation(format!(
                    "数据库结构与当前快照不兼容：{}",
                    path.display()
                )));
            }
            let lock = acquire_shared_lock(path)?;
            if schema_incompatible(path)? {
                return Err(AppError::Validation(format!(
                    "数据库在打开期间被替换，请重试：{}",
                    path.display()
                )));
            }
            Some(lock)
        };
        let mut conn = if is_memory {
            Connection::open_in_memory()?
        } else {
            Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                    | rusqlite::OpenFlags::from_bits_retain(rusqlite::ffi::SQLITE_OPEN_NOFOLLOW),
            )?
        };
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        initialize_fresh(&mut conn)?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        let data_dir = parent_dir(path).to_path_buf();
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            data_dir: Arc::new(std::sync::RwLock::new(data_dir)),
            _lock: lock,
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

    pub async fn open_existing_async(path: PathBuf) -> Result<Self, AppError> {
        tokio::task::spawn_blocking(move || Self::open_existing(&path))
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

    /// 保留的短区间/小数据量原始查询；调用方需自行确认范围足够小。
    pub async fn metric_samples(
        &self,
        from_ts: i64,
        to_ts: i64,
    ) -> Result<Vec<MetricPoint>, AppError> {
        self.with_conn(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {METRIC_POINT_COLUMNS} FROM metric_samples
                 WHERE ts BETWEEN ?1 AND ?2 ORDER BY ts, id"
            ))?;
            let rows = stmt.query_map([from_ts, to_ts], metric_point_from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// 最多读取 `limit` 行原始点，调用方可通过多取一行检测溢出。
    async fn metric_samples_limit(
        &self,
        from_ts: i64,
        to_ts: i64,
        limit: usize,
    ) -> Result<Vec<MetricPoint>, AppError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.with_conn(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {METRIC_POINT_COLUMNS} FROM metric_samples
                 WHERE ts BETWEEN ?1 AND ?2 ORDER BY ts, id LIMIT ?3"
            ))?;
            let rows = stmt.query_map([from_ts, to_ts, limit], metric_point_from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// 有界图表序列：小数据量返回原始点；超限时按步长在 SQLite 内分段聚合，
    /// 每桶保留 CPU 峰值与谷值两条真实记录，缺测桶不合成点，返回 <= 720 行。
    pub async fn metric_history_series(
        &self,
        from_ts: i64,
        to_ts: i64,
        max_points: usize,
    ) -> Result<Vec<MetricPoint>, AppError> {
        let max_points = max_points.clamp(1, MAX_HISTORY_SERIES_POINTS);
        // 多取一行用于检测溢出，避免截断尾部采样点。
        let raw = self
            .metric_samples_limit(from_ts, to_ts, max_points + 1)
            .await?;
        if raw.len() <= max_points {
            return Ok(raw);
        }
        let max_buckets = (max_points / 2).max(1) as i64;
        let width = (to_ts.saturating_sub(from_ts).max(1) / max_buckets).max(1);
        let limit = max_points as i64;
        self.with_conn(move |c| {
            let sql = format!(
                "WITH bucketed AS (
                   SELECT id, {METRIC_POINT_COLUMNS},
                          min((ts - ?1) / ?3, ?4 - 1) AS bucket
                   FROM metric_samples WHERE ts BETWEEN ?1 AND ?2
                 ),
                 ranked AS (
                   SELECT *,
                     row_number() OVER (PARTITION BY bucket ORDER BY cpu_percent DESC, ts ASC, id ASC) AS peak_rank,
                     row_number() OVER (PARTITION BY bucket ORDER BY cpu_percent ASC,  ts ASC, id ASC) AS valley_rank
                   FROM bucketed
                 )
                 SELECT {METRIC_POINT_COLUMNS} FROM ranked
                 WHERE peak_rank = 1 OR valley_rank = 1
                 ORDER BY bucket, ts, peak_rank LIMIT ?5"
            );
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(
                [from_ts, to_ts, width, max_buckets, limit],
                metric_point_from_row,
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// 有界原始点导出：最多物化 `max_points + 1` 行，调用方据此判断是否超限。
    pub async fn metric_history_export(
        &self,
        from_ts: i64,
        to_ts: i64,
        max_points: usize,
    ) -> Result<Vec<MetricPoint>, AppError> {
        let max_points = max_points.clamp(1, MAX_HISTORY_EXPORT_POINTS);
        self.metric_samples_limit(from_ts, to_ts, max_points + 1)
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
    /// Debug builds seed the documented local dev administrator on an empty
    /// database so repeated schema resets never force the onboarding wizard.
    /// Callers must gate this on `cfg!(debug_assertions)`; release builds never
    /// ship a default credential.
    pub async fn ensure_dev_admin(&self) -> Result<bool, AppError> {
        if self.count_users().await? > 0 {
            return Ok(false);
        }
        let hash = crate::auth::hash_password_async("passw0rd!".into()).await?;
        let now = crate::auth::now_unix();
        self.create_user("admin".into(), hash, now).await?;
        self.set_setting(ONBOARDING_KEY, "true").await?;
        Ok(true)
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

    fn schema_version(db: &Db) -> i64 {
        db.conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn opens_with_wal_and_seeds_theme() {
        block_on(async {
            let path = temp_db("wal");
            let db = Db::open(&path).unwrap();
            assert_eq!(db.journal_mode().await.unwrap(), "wal");
            assert_eq!(schema_version(&db), SCHEMA_EPOCH);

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
            assert_eq!(schema_version(&reopened), SCHEMA_EPOCH);
            let settings = reopened.all_settings().await.unwrap();
            assert_eq!(
                settings.get(DEFAULT_THEME_KEY).map(String::as_str),
                Some("dark")
            );
            drop(reopened);
            let report = check_database(&path).unwrap();
            assert_eq!(report.schema_epoch, SCHEMA_EPOCH);
            assert!(report.size > 0);
            let _ = fs::remove_dir_all(path.parent().unwrap());
        });
    }

    #[test]
    fn open_existing_rejects_incompatible_schema_without_archiving() {
        let path = temp_db("open-existing");
        ensure_dir(parent_dir(&path), 0o750).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE old_only (id INTEGER); PRAGMA user_version = 1;")
                .unwrap();
        }
        let before = fs::read(&path).unwrap();
        let err = match Db::open_existing(&path) {
            Ok(_) => panic!("不兼容数据库不应被静默重建"),
            Err(err) => err,
        };
        assert!(matches!(err, AppError::Validation(_)), "{err:?}");
        let text = err.to_string();
        assert!(text.contains("原库已保留"), "{text}");
        assert!(text.contains("zaook-server db reset --yes"), "{text}");
        assert_eq!(fs::read(&path).unwrap(), before, "原库文件内容不得改变");
        let entries: Vec<_> = fs::read_dir(parent_dir(&path))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1, "不得生成归档文件");
        let _ = fs::remove_dir_all(parent_dir(&path));
    }

    #[test]
    fn open_existing_initializes_fresh_database() {
        let path = temp_db("open-existing-fresh");
        let db = Db::open_existing(&path).unwrap();
        assert_eq!(schema_version(&db), SCHEMA_EPOCH);
        drop(db);
        let _ = fs::remove_dir_all(parent_dir(&path));
    }

    #[test]
    fn fresh_snapshot_seeds_roles_and_hub_tables() {
        block_on(async {
            let path = temp_db("roles");
            let db = Db::open(&path).unwrap();
            let operator = db.find_role_by_name("operator").await.unwrap().unwrap();
            let permissions: Vec<String> =
                serde_json::from_str(&operator.permissions_json).unwrap();
            for permission in [
                "bots.read",
                "bots.manage",
                "bots.run",
                "bots.approve",
                "connections.read",
                "connections.manage",
            ] {
                assert!(permissions.iter().any(|p| p == permission), "{permission}");
            }
            let viewer = db.find_role_by_name("viewer").await.unwrap().unwrap();
            let viewer_permissions: Vec<String> =
                serde_json::from_str(&viewer.permissions_json).unwrap();
            assert!(!viewer_permissions.iter().any(|p| p.starts_with("bots.")));
            assert!(
                !viewer_permissions
                    .iter()
                    .any(|p| p.starts_with("connections."))
            );
            drop(db);
            let _ = fs::remove_dir_all(path.parent().unwrap());
        });
    }

    #[test]
    fn incompatible_database_is_archived_and_rebuilt() {
        let path = temp_db("legacy");
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY NOT NULL, applied_at INTEGER NOT NULL);
                 INSERT INTO schema_migrations VALUES (27, 100);",
            )
            .unwrap();
        }
        let before = fs::read(&path).unwrap();
        assert!(check_database(&path).is_err());

        let db = Db::open(&path).expect("incompatible database is rebuilt");
        assert!(matches_current_schema(&db.conn.lock().unwrap()).unwrap());
        drop(db);
        assert!(check_database(&path).is_ok());
        let archived = fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.path().join("zaook.db").exists()
                    && fs::read(e.path().join("zaook.db")).unwrap() == before
            });
        assert!(
            archived,
            "original database must be archived before rebuild"
        );
        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn missing_table_triggers_full_rebuild() {
        let path = temp_db("missing-table");
        let db = Db::open(&path).unwrap();
        drop(db);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("DROP TABLE bot_approvals;").unwrap();
        }
        assert!(check_database(&path).is_err());
        let db = Db::open(&path).expect("partial database is rebuilt");
        assert!(matches_current_schema(&db.conn.lock().unwrap()).unwrap());
        drop(db);
        assert!(check_database(&path).is_ok());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn reset_archives_database_and_sidecars_before_fresh_install() {
        let path = temp_db("reset-archive");
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE legacy (value TEXT NOT NULL);
                 INSERT INTO legacy VALUES ('keep-me');",
            )
            .unwrap();
        }
        let wal = with_suffix(&path, "-wal");
        let shm = with_suffix(&path, "-shm");
        let journal = with_suffix(&path, "-journal");
        fs::write(&wal, b"legacy-wal").unwrap();
        fs::write(&shm, b"legacy-shm").unwrap();
        fs::write(&journal, b"legacy-journal").unwrap();
        let before = fs::read(&path).unwrap();

        let summary = reset(path.clone(), true).await.unwrap();
        let archive = summary.archive.expect("old database must be archived");
        assert_eq!(fs::read(archive.join("zaook.db")).unwrap(), before);
        assert_eq!(
            fs::read(archive.join("zaook.db-wal")).unwrap(),
            b"legacy-wal"
        );
        assert_eq!(
            fs::read(archive.join("zaook.db-shm")).unwrap(),
            b"legacy-shm"
        );
        assert_eq!(
            fs::read(archive.join("zaook.db-journal")).unwrap(),
            b"legacy-journal"
        );
        assert!(!wal.exists() && !shm.exists() && !journal.exists());

        let fresh = Db::open(&path).unwrap();
        assert_eq!(schema_version(&fresh), SCHEMA_EPOCH);
        assert_eq!(fresh.count_users().await.unwrap(), 0);
        drop(fresh);
        assert!(archive.try_exists().unwrap());
        for entry in fs::read_dir(parent).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.contains("reset-stage"), "leftover stage file: {name}");
        }
        let _ = fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn dev_admin_seed_is_idempotent_and_only_fills_empty_databases() {
        let path = temp_db("dev-seed");
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        let db = Db::open(&path).unwrap();
        assert!(db.ensure_dev_admin().await.unwrap());
        assert!(!db.ensure_dev_admin().await.unwrap());
        let admin = db
            .find_user_by_username("admin")
            .await
            .unwrap()
            .expect("dev admin exists");
        assert_eq!(admin.role, "admin");
        assert!(crate::auth::verify_password(
            "passw0rd!",
            &admin.password_hash
        ));
        db.create_user("second".into(), "!".into(), 1)
            .await
            .unwrap();
        assert!(!db.ensure_dev_admin().await.unwrap());
        drop(db);
        let _ = fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn reset_refuses_live_database_and_requires_confirmation() {
        let path = temp_db("reset-live");
        let parent = path.parent().unwrap();
        let db = Db::open(&path).unwrap();
        db.create_user("admin".into(), "hash".into(), 100)
            .await
            .unwrap();
        assert_eq!(
            reset(path.clone(), false).await.unwrap_err().code(),
            "invalid_setting"
        );
        let error = reset(path.clone(), true).await.unwrap_err();
        assert_eq!(error.code(), "invalid_setting");
        assert!(error.to_string().contains("停止"));
        assert_eq!(db.count_users().await.unwrap(), 1);

        drop(db);
        let summary = reset(path.clone(), true).await.unwrap();
        assert!(summary.archive.is_some());
        let fresh = Db::open(&path).unwrap();
        assert_eq!(fresh.count_users().await.unwrap(), 0);
        drop(fresh);
        let _ = fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn metric_samples_roundtrip_and_expire_at_24_hours() {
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
