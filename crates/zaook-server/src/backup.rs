//! Maintenance commands never open the live database with Db::open: startup
//! initialization and WAL settings must not run during backup or diagnostics.
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use axum::http::StatusCode;
use rusqlite::{Connection, OpenFlags};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, time::timeout};

use crate::{
    audit::write_audit,
    auth::{now_unix, random_hex},
    config::{Config, ResolvedConfig, ensure_dir, parent_dir, private_file},
    db::Db,
    error::AppError,
};

const DB_FILE: &str = "zaook.db";
const CONFIG_FILE: &str = "config.toml";
const MANIFEST: &str = "manifest.json";

pub(crate) const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

mod keys;

pub(crate) fn snapshot_key_fingerprint(bytes: &[u8]) -> Result<Option<String>, AppError> {
    let manifest: Manifest = serde_json::from_slice(bytes)
        .map_err(|_| AppError::Validation("无法解析系统备份清单".into()))?;
    if let Some(value) = &manifest.master_key_sha256
        && (value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(AppError::Validation("系统备份主密钥指纹无效".into()));
    }
    Ok(manifest.master_key_sha256)
}

pub(crate) fn current_key_matches(db: &Path, expected: &str) -> bool {
    keys::current(db).is_ok_and(|key| key.is_some_and(|(hash, _)| hash == expected))
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    panel_version: String,
    created_at: i64,
    db_file: String,
    db_size: u64,
    db_sha256: String,
    config_file: Option<String>,
    config_sha256: Option<String>,
    source_db_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master_key_sha256: Option<String>,
}

// Hash exactly the bytes written, without loading a full database into memory.
pub(crate) fn copy_hashed(mut source: impl Read, mut dest: impl Write) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buf = [0; 64 * 1024];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dest.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex::encode(hash.finalize())))
}

fn open_source(path: &Path) -> Result<Connection, AppError> {
    if !path.try_exists()? {
        return Err(AppError::Validation(format!(
            "数据库不存在：{}，面板可能尚未初始化",
            path.display()
        )));
    }
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

pub fn backup(resolved: &ResolvedConfig, output: &Path) -> Result<u64, AppError> {
    let cfg = &resolved.config;
    let source = &cfg.storage.db_path;
    ensure_dir(parent_dir(&resolved.config_path), 0o750)?;
    ensure_dir(parent_dir(source), 0o750)?;
    ensure_dir(&cfg.logging.dir, 0o750)?;
    Ok(write_snapshot(source, &resolved.config_path, output)?.db_size)
}

fn write_snapshot(source: &Path, config_path: &Path, output: &Path) -> Result<Manifest, AppError> {
    ensure_dir(output, 0o700)?;
    if fs::read_dir(output)?.next().transpose()?.is_some() {
        return Err(AppError::Validation(format!(
            "备份目录非空：{}",
            output.display()
        )));
    }
    let snapshot = output.join(DB_FILE);
    let config_output = output.join(CONFIG_FILE);
    let manifest_output = output.join(MANIFEST);
    let mut created = [None; 3];
    let result = (|| {
        sqlite_snapshot(source, &snapshot)?;
        created[0] = Some(snapshot.as_path());
        let master_key_sha256 = keys::fingerprint(source, &snapshot)?;
        let (db_size, db_sha256) = copy_hashed(File::open(&snapshot)?, io::sink())?;
        let config_sha256 = if config_path.try_exists()? {
            let input = File::open(config_path)?;
            let output = private_file(&config_output)?;
            created[1] = Some(config_output.as_path());
            let (_, hash) = copy_hashed(input, output)?;
            Some(hash)
        } else {
            None
        };
        let manifest = Manifest {
            format: 1,
            panel_version: env!("CARGO_PKG_VERSION").into(),
            created_at: now_unix(),
            db_file: DB_FILE.into(),
            db_size,
            db_sha256,
            config_file: config_sha256.as_ref().map(|_| CONFIG_FILE.into()),
            config_sha256,
            source_db_path: source.to_owned(),
            master_key_sha256,
        };
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| AppError::Internal(format!("生成备份清单失败：{e}")))?;
        let mut file = private_file(&manifest_output)?;
        created[2] = Some(manifest_output.as_path());
        file.write_all(&bytes)?;
        Ok(manifest)
    })();
    if result.is_err() {
        for path in created.into_iter().rev().flatten() {
            let _ = fs::remove_file(path);
        }
    }
    result
}

pub(crate) fn sqlite_snapshot(source: &Path, snapshot: &Path) -> Result<(), AppError> {
    let db = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::from_bits_retain(rusqlite::ffi::SQLITE_OPEN_NOFOLLOW),
    )?;
    // Reserve the destination at 0600. Binding also handles quotes in its path.
    let filename = snapshot
        .to_str()
        .ok_or_else(|| AppError::Validation("备份路径必须为 UTF-8".into()))?;
    private_file(snapshot)?;
    if db.execute("VACUUM INTO ?1", [filename]).is_err() {
        let _ = fs::remove_file(snapshot);
        return Err(AppError::Validation(
            "创建 SQLite 快照失败，请检查数据库完整性和磁盘空间".into(),
        ));
    }
    Ok(())
}

fn backup_root(db_path: &Path) -> io::Result<PathBuf> {
    let root = parent_dir(db_path).canonicalize()?.join("backups");
    if root.is_symlink() {
        return Err(io::Error::other("备份根目录不能是符号链接"));
    }
    Ok(root)
}

#[derive(Serialize)]
pub struct CreatedBackup {
    pub name: String,
    pub created_at: i64,
    pub db_size: u64,
    pub has_config: bool,
    #[serde(skip)]
    pub db_sha256: String,
}

pub(crate) fn create_manual(source: &Path, config_path: &Path) -> Result<CreatedBackup, AppError> {
    if !source.try_exists()? {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "backup_no_database",
            t!("errors.backup_no_database"),
        ));
    }
    let root = backup_root(source)?;
    ensure_dir(&root, 0o700)?;
    let (name, output) = reserve_manual_dir(&root, now_unix())?;
    let manifest = write_snapshot(source, config_path, &output).inspect_err(|_| {
        let _ = fs::remove_dir_all(&output);
    })?;
    Ok(CreatedBackup {
        name,
        created_at: manifest.created_at,
        db_size: manifest.db_size,
        has_config: manifest.config_file.is_some(),
        db_sha256: manifest.db_sha256,
    })
}

// Atomic mkdir keeps concurrent requests from sharing a snapshot directory.
fn reserve_manual_dir(root: &Path, timestamp: i64) -> io::Result<(String, PathBuf)> {
    let mut name = format!("manual-{timestamp}");
    let mut suffix = 0;
    loop {
        let path = root.join(&name);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok((name, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                suffix += 1;
                name = format!("manual-{timestamp}-{suffix}");
            }
            Err(e) => return Err(e),
        }
    }
}

fn validate_filename(name: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name == "."
        || name.contains("..")
        || name.contains(['/', '\\', ':', '\0'])
    {
        return Err(AppError::Validation("备份清单包含非法文件名".into()));
    }
    Ok(())
}

fn backup_file(path: &Path) -> Result<File, AppError> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| AppError::Validation(format!("无法打开备份文件 {}：{e}", path.display())))?;
    if !file.metadata()?.is_file() {
        return Err(AppError::Validation("备份项必须是普通文件".into()));
    }
    Ok(file)
}

fn read_manifest(from: &Path) -> Result<Manifest, AppError> {
    let file = backup_file(&from.join(MANIFEST))?;
    let manifest: Manifest = serde_json::from_slice(&read_limited(file, MAX_MANIFEST_BYTES)?)
        .map_err(|_| AppError::Validation("无法解析备份清单 manifest.json".into()))?;
    if manifest.format != 1 {
        return Err(AppError::Validation("不支持的备份格式版本".into()));
    }
    validate_filename(&manifest.db_file)?;
    if let Some(name) = &manifest.config_file {
        validate_filename(name)?;
    }
    if manifest.config_file.is_some() != manifest.config_sha256.is_some() {
        return Err(AppError::Validation("配置文件与校验值不匹配".into()));
    }
    Ok(manifest)
}

pub(crate) fn read_limited(file: File, limit: u64) -> Result<Vec<u8>, AppError> {
    let size = file.metadata()?.len();
    if size > limit {
        return Err(AppError::Validation("备份元数据超过大小限制".into()));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(AppError::Validation("备份元数据超过大小限制".into()));
    }
    Ok(bytes)
}

#[derive(Serialize)]
pub struct BackupList {
    items: Vec<BackupItem>,
}

#[derive(Serialize)]
struct BackupItem {
    name: String,
    created_at: i64,
    panel_version: String,
    db_size: u64,
    has_config: bool,
    kind: &'static str,
}

pub(crate) fn list(db_path: &Path) -> Result<BackupList, AppError> {
    const LIMIT: usize = 100;
    let mut items: Vec<BackupItem> = Vec::new();
    let entries = match backup_root(db_path).and_then(fs::read_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BackupList { items }),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Ok(manifest) = read_manifest(&entry.path()) else {
            continue;
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Keep only the newest entries; use the directory name to break ties.
        let key = (manifest.created_at, &name);
        let index = items.partition_point(|item| (item.created_at, &item.name) > key);
        if index == LIMIT {
            continue;
        }
        if items.len() == LIMIT {
            items.pop();
        }
        let kind = if name.starts_with("manual-") {
            "manual"
        } else if name.starts_with("pre-upgrade-") {
            "pre-upgrade"
        } else {
            "other"
        };
        items.insert(
            index,
            BackupItem {
                name,
                created_at: manifest.created_at,
                panel_version: manifest.panel_version,
                db_size: manifest.db_size,
                has_config: manifest.config_file.is_some(),
                kind,
            },
        );
    }
    Ok(BackupList { items })
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BackupFile {
    #[default]
    Db,
    Config,
}

fn safe_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

pub(crate) fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && !name.contains("..")
        && name.chars().all(safe_char)
}

fn not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "backup_not_found",
        t!("errors.backup_not_found"),
    )
}

pub(crate) fn download(
    db_path: &Path,
    name: &str,
    file: BackupFile,
) -> Result<(File, String), AppError> {
    let root = backup_root(db_path).map_err(|_| not_found())?;
    let dir = root.join(name);
    // The root's parent is canonical. Reject links in the directory and file
    // components, including aliases to other backups under the same root.
    let canonical = dir.canonicalize().map_err(|_| not_found())?;
    if canonical.parent() != Some(root.as_path()) || canonical != dir {
        return Err(not_found());
    }
    let manifest = read_manifest(&dir).map_err(|_| not_found())?;
    let filename = match file {
        BackupFile::Db => &manifest.db_file,
        BackupFile::Config if manifest.config_file.as_deref() == Some(CONFIG_FILE) => CONFIG_FILE,
        BackupFile::Config => return Err(not_found()),
    };
    let path = dir.join(filename);
    if path.canonicalize().map_err(|_| not_found())? != path {
        return Err(not_found());
    }
    let input = backup_file(&path).map_err(|_| not_found())?;
    let filename = filename.replace(|c| !safe_char(c), "_");
    Ok((input, format!("attachment; filename=\"{name}-{filename}\"")))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

pub(crate) struct Replacement<'a> {
    target: &'a Path,
    temp: PathBuf,
    temp_dir: PathBuf,
    previous: Option<PathBuf>,
}

impl<'a> Replacement<'a> {
    pub(crate) fn stage(
        target: &'a Path,
        source: &Path,
        sha256: &str,
        size: Option<u64>,
        timestamp: i64,
    ) -> Result<Self, AppError> {
        let invalid_snapshot = || {
            AppError::Validation(format!(
                "备份文件 SHA-256 或大小校验失败：{}",
                source.display()
            ))
        };
        let input = backup_file(source)?;
        if let Some(expected) = size
            && input.metadata()?.len() != expected
        {
            return Err(invalid_snapshot());
        }
        if target.is_symlink() {
            return Err(AppError::Validation("恢复目标不能是符号链接".into()));
        }
        let previous = if target.try_exists()? {
            if !target.symlink_metadata()?.is_file() {
                return Err(AppError::Validation(format!(
                    "恢复目标不是普通文件：{}",
                    target.display()
                )));
            }
            let path = with_suffix(target, &format!(".pre-restore-{timestamp}"));
            if path.is_symlink() || path.try_exists()? {
                return Err(AppError::Validation(format!(
                    "恢复前备份已存在：{}",
                    path.display()
                )));
            }
            Some(path)
        } else {
            None
        };
        let name = target
            .file_name()
            .ok_or_else(|| AppError::Validation("恢复目标文件名无效".into()))?;
        ensure_dir(parent_dir(target), 0o750)?;
        let temp_dir = target.with_file_name(format!(".zaook-restore-{}", random_hex(12)));
        fs::DirBuilder::new().mode(0o700).create(&temp_dir)?;
        let staged = Self {
            target,
            temp: temp_dir.join(name),
            temp_dir,
            previous,
        };
        let limit = size.map_or(u64::MAX, |size| size.saturating_add(1));
        let (actual_size, actual_hash) = copy_hashed(input.take(limit), private_file(&staged.temp)?)?;
        if actual_hash != sha256 || size.is_some_and(|expected| expected != actual_size) {
            return Err(invalid_snapshot());
        }
        Ok(staged)
    }

    pub(crate) fn install(&self) -> io::Result<()> {
        if let Some(path) = &self.previous {
            fs::rename(self.target, path)?;
        }
        if let Err(error) = fs::rename(&self.temp, self.target) {
            if let Some(path) = &self.previous {
                fs::rename(path, self.target)?;
            }
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn rollback(&self) -> io::Result<()> {
        match &self.previous {
            Some(path) => fs::rename(path, self.target),
            None => fs::remove_file(self.target),
        }
    }
}

impl Drop for Replacement<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temp_dir);
    }
}

// With the service stopped, fold any committed WAL pages left by an unclean
// shutdown into the old database before saving it as a standalone file.
fn retire_sidecars(path: &Path) -> Result<(), AppError> {
    let wal = with_suffix(path, "-wal");
    if path.try_exists()? && wal.try_exists()? {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let busy: i64 = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        if busy != 0 {
            return Err(AppError::Validation(
                "数据库繁忙，请先停止服务再恢复".into(),
            ));
        }
    }
    for file in [wal, with_suffix(path, "-shm")] {
        match fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

pub struct RestoreSummary {
    pub panel_version: String,
    pub pre_restore_backup: Option<PathBuf>,
    pub pre_restore_config: Option<PathBuf>,
    pub config_restored: bool,
}

pub async fn restore(
    resolved: &ResolvedConfig,
    from: &Path,
    restore_config: bool,
) -> Result<RestoreSummary, AppError> {
    let manifest = read_manifest(from)?;
    let timestamp = now_unix();
    let db_path = &resolved.config.storage.db_path;
    let db_file = Replacement::stage(
        db_path,
        &from.join(&manifest.db_file),
        &manifest.db_sha256,
        Some(manifest.db_size),
        timestamp,
    )?;
    crate::db::ensure_current_schema(&open_source(&db_file.temp)?)?;
    keys::preflight(
        db_path,
        &db_file.temp,
        manifest.master_key_sha256.as_deref(),
    )?;
    let config = match (
        restore_config,
        &manifest.config_file,
        &manifest.config_sha256,
    ) {
        (true, Some(name), Some(hash)) => Some(Replacement::stage(
            &resolved.config_path,
            &from.join(name),
            hash,
            None,
            timestamp,
        )?),
        _ => None,
    };

    // Prepare and close the recovered DB before exposing it at the live path.
    // A bad schema or failed audit must never leave old tokens usable.
    {
        let db = Db::open_existing(&db_file.temp)?;
        db.delete_all_sessions().await?;
        let directory = from.canonicalize()?;
        let target = directory.file_name().unwrap_or_default().to_string_lossy();
        write_audit(
            &db,
            "cli",
            "127.0.0.1",
            "system.restore",
            &target,
            "success",
            &json!({
                "panel_version": manifest.panel_version,
                "pre_restore_backup": db_file.previous,
                "config_restored": config.is_some(),
            }),
            0,
        )
        .await?;
    }

    retire_sidecars(&db_file.temp)?;
    retire_sidecars(db_path)?;
    db_file.install()?;
    if let Some(file) = &config
        && let Err(e) = file.install()
    {
        db_file.rollback()?;
        return Err(e.into());
    }
    Ok(RestoreSummary {
        panel_version: manifest.panel_version,
        pre_restore_backup: db_file.previous.clone(),
        pre_restore_config: config.as_ref().and_then(|file| file.previous.clone()),
        config_restored: config.is_some(),
    })
}

fn check_database(path: &Path) -> Result<u64, AppError> {
    let db = open_source(path)?;
    crate::db::ensure_current_schema(&db)?;
    let result: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if result != "ok" {
        return Err(AppError::Validation("数据库完整性检查失败".into()));
    }
    Ok(path.metadata()?.len())
}

fn writable_dir(dir: &Path) -> io::Result<()> {
    ensure_dir(dir, 0o750)?;
    // A probe checks effective permissions, ACLs and read-only mounts.
    let probe = dir.join(format!(".zaook-check-{}", random_hex(12)));
    private_file(&probe)?;
    fs::remove_file(probe)
}

#[derive(Serialize)]
pub(crate) struct CheckItem {
    level: &'static str,
    message: String,
}

impl CheckItem {
    fn new(level: &'static str, message: String) -> Self {
        Self { level, message }
    }

    pub(crate) fn failed(&self) -> bool {
        self.level == "fail"
    }
}

fn check_files(path: &Path, db: &Path, log_dir: &Path) -> Vec<CheckItem> {
    // The file may have changed since startup. Check it without overriding
    // the live database or log paths resolved from --data-dir.
    let mut items = vec![match Config::load_readonly(Some(path), None) {
        Ok(config) if config.using_defaults => CheckItem::new(
            "warn",
            format!("配置文件不存在，将使用默认值：{}", path.display()),
        ),
        Ok(_) => CheckItem::new("ok", format!("配置文件可读，校验通过：{}", path.display())),
        Err(e) => CheckItem::new("fail", format!("配置文件检查失败：{e}")),
    }];
    if let Err(e) = ensure_dir(parent_dir(path), 0o750) {
        items.push(CheckItem::new(
            "fail",
            format!("无法创建配置目录 {}：{e}", parent_dir(path).display()),
        ));
    }
    for (label, dir) in [("数据库目录", parent_dir(db)), ("日志目录", log_dir)] {
        items.push(match writable_dir(dir) {
            Ok(()) => CheckItem::new("ok", format!("{label}可写：{}", dir.display())),
            Err(e) => CheckItem::new("fail", format!("{label}不可写：{}：{e}", dir.display())),
        });
    }
    items.push(match check_database(db) {
        Ok(size) => CheckItem::new(
            "ok",
            format!("数据库完整性正常：{}（{size} 字节）", db.display()),
        ),
        Err(e) => CheckItem::new("fail", format!("数据库检查失败：{}：{e}", db.display())),
    });
    items
}

pub(crate) async fn check_items(
    cfg: &Config,
    config_path: &Path,
) -> Result<Vec<CheckItem>, AppError> {
    let path = config_path.to_owned();
    let db = cfg.storage.db_path.clone();
    let log_dir = cfg.logging.dir.clone();
    let mut items = tokio::task::spawn_blocking(move || check_files(&path, &db, &log_dir))
        .await
        .map_err(|e| AppError::Internal(format!("system.check: {e}")))?;
    let port = cfg.server.port;
    let bind = TcpListener::bind((cfg.server.host.as_str(), port));
    items.push(match timeout(Duration::from_secs(1), bind).await {
        Ok(Ok(_)) => CheckItem::new("ok", format!("端口可用：{port}")),
        Ok(Err(e)) if e.kind() == io::ErrorKind::AddrInUse => {
            CheckItem::new("warn", format!("端口 {port} 已被占用（服务可能正在运行）"))
        }
        Ok(Err(e)) => CheckItem::new("warn", format!("端口 {port} 绑定失败：{e}")),
        Err(_) => CheckItem::new("warn", format!("端口 {port} 绑定超时")),
    });
    Ok(items)
}

pub async fn check(resolved: &ResolvedConfig) -> Result<(), AppError> {
    let items = check_items(&resolved.config, &resolved.config_path).await?;
    for item in &items {
        println!("[{}] {}", item.level, item.message);
    }
    if items.iter().any(CheckItem::failed) {
        return Err(AppError::Validation("自检未通过".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        root: PathBuf,
        resolved: ResolvedConfig,
        output: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("zaook-backup-{}", random_hex(12)));
            let resolved = Config::load_or_init(None, Some(&root)).unwrap();
            let output = root.join("today's snapshot");
            Self {
                root,
                resolved,
                output,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn same_second_reservations_never_reuse_empty_directories() {
        let fixture = Fixture::new();
        for expected in ["manual-123", "manual-123-1", "manual-123-2"] {
            let (name, path) = reserve_manual_dir(&fixture.root, 123).unwrap();
            assert_eq!(name, expected);
            assert!(path.is_dir());
        }
    }

    #[tokio::test]
    async fn live_wal_roundtrip_revokes_sessions_and_saves_previous_files() {
        let fixture = Fixture::new();
        let cfg = &fixture.resolved;
        let path = &cfg.config.storage.db_path;
        let output = &fixture.output;
        let original_config = fs::read(&cfg.config_path).unwrap();
        let db = Db::open(path).unwrap();
        let now = now_unix();
        let id = db
            .create_user("admin".into(), "!".into(), now)
            .await
            .unwrap();
        db.create_session(
            id,
            "hash".into(),
            "csrf".into(),
            "127.0.0.1".into(),
            "test".into(),
            now,
            now + 60,
        )
        .await
        .unwrap();
        db.set_setting("ui.theme", "dark").await.unwrap();
        assert!(with_suffix(path, "-wal").metadata().unwrap().len() > 0);
        backup(cfg, output).unwrap();
        assert!(backup(cfg, output).is_err());
        let manifest = read_manifest(output).unwrap();
        assert_eq!(
            manifest.db_size,
            output.join(DB_FILE).metadata().unwrap().len()
        );
        assert_eq!(manifest.db_sha256.len(), 64);
        assert_eq!(
            output.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            output
                .join(CONFIG_FILE)
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let snapshot = open_source(&output.join(DB_FILE)).unwrap();
        let count: i64 = snapshot
            .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        drop(snapshot);
        db.set_setting("ui.theme", "light").await.unwrap();
        drop(db);
        fs::write(&cfg.config_path, "[server]\nport = 9000").unwrap();

        let result = restore(cfg, output, true).await.unwrap();
        let previous = result.pre_restore_backup.unwrap();
        let old = Db::open(&previous).unwrap();
        assert_eq!(
            old.get_setting("ui.theme").await.unwrap().as_deref(),
            Some("light")
        );
        assert_eq!(
            fs::read_to_string(result.pre_restore_config.unwrap()).unwrap(),
            "[server]\nport = 9000"
        );
        assert_eq!(fs::read(&cfg.config_path).unwrap(), original_config);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!with_suffix(path, "-wal").exists());
        assert!(!with_suffix(path, "-shm").exists());
        let restored = Db::open(path).unwrap();
        assert_eq!(
            restored.get_setting("ui.theme").await.unwrap().as_deref(),
            Some("dark")
        );
        assert!(
            restored
                .find_session_by_token_hash("hash".into())
                .await
                .unwrap()
                .is_none()
        );
        let detail: String = open_source(path)
            .unwrap()
            .query_row(
                "SELECT detail FROM audit_logs WHERE action='system.restore' AND actor='cli'
             AND ip='127.0.0.1' AND result='success' AND target=?1",
                ["today's snapshot"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&detail).unwrap(),
            json!({
                "panel_version": env!("CARGO_PKG_VERSION"),
                "pre_restore_backup": previous,
                "config_restored": true,
            })
        );
    }

    #[test]
    fn legacy_channel_snapshot_requires_the_original_key() {
        let fixture = Fixture::new();
        let live = &fixture.resolved.config.storage.db_path;
        let snapshot = fixture.root.join("legacy.db");
        let store = crate::secret::SecretStore::open(parent_dir(live)).unwrap();
        let db = Connection::open(&snapshot).unwrap();
        db.execute_batch("CREATE TABLE hub_channels(config_enc TEXT NOT NULL)")
            .unwrap();
        db.execute(
            "INSERT INTO hub_channels VALUES (?1)",
            [store.encrypt("channel").unwrap()],
        )
        .unwrap();
        keys::preflight(live, &snapshot, None).unwrap();
        let other = crate::secret::SecretStore::from_hex(&random_hex(32)).unwrap();
        db.execute(
            "UPDATE hub_channels SET config_enc=?1",
            [other.encrypt("channel").unwrap()],
        )
        .unwrap();
        assert_eq!(
            keys::preflight(live, &snapshot, None).unwrap_err().code(),
            "backup_master_key"
        );
    }

    #[tokio::test]
    async fn key_preflight_precedes_install_and_handles_legacy_snapshots() {
        let fixture = Fixture::new();
        let cfg = &fixture.resolved;
        let path = &cfg.config.storage.db_path;
        let output = &fixture.output;
        let key_path = parent_dir(path).join("master.key");
        let store = crate::secret::SecretStore::open(parent_dir(path)).unwrap();
        let db = Db::open(path).unwrap();
        let encrypted = store.encrypt("private").unwrap();
        db.set_setting(
            "security.ext_auth",
            &json!({"oidc": {"client_secret_enc": encrypted}}).to_string(),
        )
        .await
        .unwrap();
        drop(db);
        backup(cfg, output).unwrap();
        let mut manifest = read_manifest(output).unwrap();
        assert_eq!(manifest.master_key_sha256.as_ref().unwrap().len(), 64);
        let original = fs::read(path).unwrap();
        let original_key = fs::read(&key_path).ok();
        if let Some(key) = &original_key {
            let bytes = fs::read(output.join(MANIFEST)).unwrap();
            assert!(!bytes.windows(key.len()).any(|window| window == key));
            fs::remove_file(&key_path).unwrap();
            let err = restore(cfg, output, false).await.err().unwrap();
            assert_eq!(err.code(), "backup_master_key");
            assert!(!key_path.exists());
            fs::write(&key_path, "00".repeat(32)).unwrap();
        } else {
            manifest.master_key_sha256 = Some("0".repeat(64));
            fs::write(
                output.join(MANIFEST),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
        }
        assert!(restore(cfg, output, false).await.is_err());
        assert_eq!(fs::read(path).unwrap(), original);
        manifest.master_key_sha256 = None;
        fs::write(
            output.join(MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        if let Some(key) = original_key {
            assert!(restore(cfg, output, false).await.is_err());
            fs::write(&key_path, key).unwrap();
        }
        restore(cfg, output, false).await.unwrap();
    }

    #[test]
    fn failed_snapshot_can_be_retried_in_same_directory() {
        let fixture = Fixture::new();
        let cfg = &fixture.resolved;
        drop(Db::open(&cfg.config.storage.db_path).unwrap());
        let config = fs::read(&cfg.config_path).unwrap();
        fs::remove_file(&cfg.config_path).unwrap();
        fs::create_dir(&cfg.config_path).unwrap();

        assert!(backup(cfg, &fixture.output).is_err());
        assert!(fs::read_dir(&fixture.output).unwrap().next().is_none());

        fs::remove_dir(&cfg.config_path).unwrap();
        fs::write(&cfg.config_path, &config).unwrap();
        backup(cfg, &fixture.output).unwrap();
        assert_eq!(fs::read(fixture.output.join(CONFIG_FILE)).unwrap(), config);
    }

    #[tokio::test]
    async fn invalid_manifest_or_hash_never_replaces_live_files() {
        let fixture = Fixture::new();
        let cfg = &fixture.resolved;
        let output = &fixture.output;
        let path = &cfg.config.storage.db_path;
        assert!(backup(cfg, output).is_err());
        assert!(!path.exists());
        drop(Db::open(path).unwrap());
        backup(cfg, output).unwrap();
        let manifest_path = output.join(MANIFEST);
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        let db = Db::open(path).unwrap();
        db.set_setting("ui.theme", "light").await.unwrap();
        drop(db);
        let current = fs::read(path).unwrap();
        let config = fs::read(&cfg.config_path).unwrap();
        fs::remove_file(&manifest_path).unwrap();
        assert!(restore(cfg, output, true).await.is_err());
        fs::write(&manifest_path, "{").unwrap();
        assert!(restore(cfg, output, true).await.is_err());
        for (key, value) in [
            ("format", json!(2)),
            ("db_file", json!("../zaook.db")),
            ("config_file", json!("sub\\file")),
            ("db_sha256", json!("0".repeat(64))),
            ("config_sha256", json!("f".repeat(64))),
        ] {
            let mut bad = original.clone();
            bad[key] = value;
            fs::write(&manifest_path, serde_json::to_vec(&bad).unwrap()).unwrap();
            assert!(restore(cfg, output, true).await.is_err());
            assert_eq!(fs::read(path).unwrap(), current);
            assert_eq!(fs::read(&cfg.config_path).unwrap(), config);
        }
        fs::write(&manifest_path, serde_json::to_vec(&original).unwrap()).unwrap();
        fs::write(&cfg.config_path, "[server]\nport = 9100").unwrap();
        let result = restore(cfg, output, false).await.unwrap();
        assert!(!result.config_restored);
        assert_eq!(
            fs::read_to_string(&cfg.config_path).unwrap(),
            "[server]\nport = 9100"
        );
    }

    #[tokio::test]
    async fn missing_config_and_occupied_port_are_warnings_only() {
        let fixture = Fixture::new();
        fs::remove_file(&fixture.resolved.config_path).unwrap();
        let mut cfg = Config::load_readonly(None, Some(&fixture.root)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        cfg.config.server.host = "127.0.0.1".into();
        cfg.config.server.port = listener.local_addr().unwrap().port();
        assert!(check(&cfg).await.is_err());
        let path = &cfg.config.storage.db_path;
        assert!(!path.exists());
        drop(Db::open(path).unwrap());
        check(&cfg).await.unwrap();
        backup(&cfg, &fixture.output).unwrap();
        let manifest = read_manifest(&fixture.output).unwrap();
        assert!(manifest.config_file.is_none() && manifest.config_sha256.is_none());
        fs::remove_file(path).unwrap();
        let result = restore(&cfg, &fixture.output, true).await.unwrap();
        assert!(result.pre_restore_backup.is_none());
        assert!(!result.config_restored);
        assert!(!cfg.config_path.exists());
        drop(listener);
        check(&cfg).await.unwrap();
        fs::write(path, "not a database").unwrap();
        assert!(check(&cfg).await.is_err());
    }
}
