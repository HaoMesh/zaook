//! 备份与恢复中心：系统 / 网站 / 数据库三类备份的统一管理。
//!
//! 归档采用受限的 gzip + USTAR tar 格式，条目文件名限定为安全字符，恢复前
//! 校验每个条目的大小与 SHA-256；系统备份与恢复直接复用 [`crate::backup`]，
//! 恢复前自动生成一份「恢复前自动快照」并写入审计日志。

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Instant,
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, rejection::JsonRejection},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    api::{ApiResponse, AppState, FileAccess, stream_download},
    auth::{now_unix, random_hex},
    backup::{self, MAX_MANIFEST_BYTES},
    config::{ResolvedConfig, ensure_dir, parent_dir, private_file},
    error::AppError,
    website::{self, Website, WebsitePaths, load_website},
};

mod backup_target;
mod drill;
pub(crate) use drill::spawn_drills;
mod remote;
pub(crate) mod retention;
mod site;
mod sqlite;

const MAX_ENTRIES: usize = 1500;

const KINDS: [&str; 3] = ["system", "website", "database"];
const TAR_BLOCK: usize = 512;
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
// The on-disk gzip may include tar headers, padding and compression overhead.
const MAX_COMPRESSED_ARCHIVE_BYTES: u64 = MAX_ARCHIVE_BYTES + 16 * 1024 * 1024;
const NOTE_MAX: usize = 200;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/backups", get(list).post(create))
        .route("/backups/{id}", get(detail).delete(remove))
        .route("/backups/{id}/restore", post(restore))
        .route("/backups/{id}/download", get(download))
        .merge(drill::routes())
        .merge(backup_target::routes())
}

// ---------------------------------------------------------------------------
// 数据模型与持久化
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupJob {
    pub id: i64,
    pub kind: String,
    pub target_id: String,
    pub name: String,
    pub filename: String,
    pub size_bytes: u64,
    pub status: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub note: String,
}

#[derive(Serialize)]
pub struct BackupJobView {
    #[serde(flatten)]
    pub job: BackupJob,
    pub target_name: String,
    pub download_url: String,
}

#[derive(Serialize)]
pub struct BackupList {
    pub items: Vec<BackupJobView>,
}

#[derive(Serialize)]
pub struct BackupDetail {
    #[serde(flatten)]
    pub view: BackupJobView,
    pub sha256: String,
    pub entries: Vec<EntryMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_compatible: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EntryMeta {
    name: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
struct CenterManifest {
    format: u32,
    kind: String,
    target_id: String,
    panel_version: String,
    created_at: i64,
    entries: Vec<EntryMeta>,
    #[serde(default)]
    sqlite_files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct CreateBody {
    kind: String,
    #[serde(default)]
    target_id: Value,
    #[serde(default)]
    name: String,
    #[serde(default)]
    note: String,
}

#[derive(Deserialize)]
pub(crate) struct RestoreBody {
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    digest: String,
    #[serde(default)]
    restore_config: Option<bool>,
}

#[derive(Serialize)]
pub struct RestoreResult {
    pub job_id: i64,
    pub kind: String,
    pub rollback_job_id: Option<i64>,
    pub rollback_snapshot: Option<String>,
    pub message: String,
}

// Restore only against the registered endpoint, using its current credentials.
#[derive(Clone, Serialize, Deserialize)]
struct DbInstanceSnapshot {
    id: i64,
    name: String,
    driver: String,
    host: String,
    port: u16,
    username: String,
    #[serde(skip)]
    password: String,
    database_path: String,
    #[serde(default)]
    databases: Vec<String>,
    created_at: i64,
    updated_at: i64,
}

impl DbInstanceSnapshot {
    fn same_target(&self, live: &Self) -> bool {
        self.driver == live.driver
            && self.database_path == live.database_path
            && self.host == live.host
            && self.port == live.port
            && self.username == live.username
            && self.created_at == live.created_at
    }
}

enum TargetData {
    System,
    Website(Box<Website>),
    Database(DbInstanceSnapshot),
}

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "backup_not_found",
        rust_i18n::t!("errors.backup_not_found").to_string(),
    )
}

fn confirm_required() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "confirm_required",
        rust_i18n::t!("ops.confirm_required").to_string(),
    )
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid("bad_request", "请求内容格式错误")
}

fn parse_id(raw: String) -> Result<i64, AppError> {
    let id = raw.parse::<i64>().map_err(|_| not_found())?;
    if id <= 0 {
        return Err(not_found());
    }
    Ok(id)
}

fn normalize_target(kind: &str, value: &Value) -> Result<String, AppError> {
    if kind == "system" {
        return Ok(String::new());
    }
    let raw = match value {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return Err(invalid("backup_invalid_target", "请选择有效的备份目标")),
    };
    if raw.is_empty() {
        return Err(invalid("backup_invalid_target", "请选择有效的备份目标"));
    }
    parse_id(raw).map(|id| id.to_string())
}

fn open_conn(state: &AppState) -> Result<Connection, AppError> {
    let conn = Connection::open_with_flags(
        &state.config.storage.db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<BackupJob> {
    Ok(BackupJob {
        id: row.get("id")?,
        kind: row.get("kind")?,
        target_id: row.get("target_id")?,
        name: row.get("name")?,
        filename: row.get("filename")?,
        size_bytes: row.get::<_, i64>("size_bytes")? as u64,
        status: row.get("status")?,
        created_at: row.get("created_at")?,
        finished_at: row.get("finished_at")?,
        note: row.get("note")?,
    })
}

fn get_job(conn: &Connection, id: i64) -> Result<Option<BackupJob>, AppError> {
    Ok(conn
        .query_row("SELECT * FROM backup_jobs WHERE id = ?1", [id], row_to_job)
        .optional()?)
}

fn list_jobs(conn: &Connection) -> Result<Vec<BackupJob>, AppError> {
    let mut stmt =
        conn.prepare("SELECT * FROM backup_jobs ORDER BY created_at DESC, id DESC LIMIT 200")?;
    let rows = stmt.query_map([], row_to_job)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn insert_job(conn: &Connection, job: &BackupJob) -> Result<i64, AppError> {
    conn.execute(
        "INSERT INTO backup_jobs (kind, target_id, name, filename, size_bytes, status,
                                  created_at, finished_at, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            job.kind,
            job.target_id,
            job.name,
            job.filename,
            job.size_bytes as i64,
            job.status,
            job.created_at,
            job.finished_at,
            job.note,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn delete_job(conn: &Connection, id: i64) -> Result<bool, AppError> {
    Ok(conn.execute("DELETE FROM backup_jobs WHERE id = ?1", [id])? > 0)
}

fn row_to_db_instance(row: &rusqlite::Row<'_>) -> rusqlite::Result<DbInstanceSnapshot> {
    Ok(DbInstanceSnapshot {
        id: row.get("id")?,
        name: row.get("name")?,
        driver: row.get("driver")?,
        host: row.get("host")?,
        port: row.get::<_, i64>("port")? as u16,
        username: row.get("username")?,
        password: row.get("password")?,
        databases: Vec::new(),
        database_path: row.get("database_path")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn load_db_instance(conn: &Connection, id: i64) -> Result<Option<DbInstanceSnapshot>, AppError> {
    Ok(conn
        .query_row(
            "SELECT * FROM database_instances WHERE id = ?1",
            [id],
            row_to_db_instance,
        )
        .optional()?)
}

fn load_target(conn: &Connection, kind: &str, target_id: &str) -> Result<TargetData, AppError> {
    match kind {
        "system" => Ok(TargetData::System),
        "website" => {
            let site = load_website(conn, parse_id(target_id.to_string())?)?
                .ok_or_else(|| invalid("backup_target_missing", "站点不存在"))?;
            Ok(TargetData::Website(Box::new(site)))
        }
        "database" => {
            let instance = load_db_instance(conn, parse_id(target_id.to_string())?)?
                .ok_or_else(|| invalid("backup_target_missing", "数据库实例不存在"))?;
            Ok(TargetData::Database(instance))
        }
        _ => Err(invalid("backup_invalid_kind", "不支持的备份类型")),
    }
}

#[cfg(test)]
fn insert_db_instance(conn: &Connection, db: &DbInstanceSnapshot) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO database_instances (id, name, driver, database_path, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            db.id,
            db.name,
            db.driver,
            db.database_path,
            db.created_at,
            db.updated_at
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 受控归档（gzip + USTAR tar，条目名称仅限安全字符）
// ---------------------------------------------------------------------------

fn hash_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn hash_file(path: &Path) -> Result<(u64, String), AppError> {
    hash_reader(backup_file(path)?)
}

fn hash_reader(file: impl Read) -> Result<(u64, String), AppError> {
    Ok(backup::copy_hashed(file, io::sink())?)
}

fn open_archive(path: &Path) -> Result<File, AppError> {
    let file = backup_file(path)?;
    if file.metadata()?.len() > MAX_COMPRESSED_ARCHIVE_BYTES {
        return Err(invalid("backup_too_large", "备份归档大小超过限制"));
    }
    Ok(file)
}

fn hash_archive(file: &mut File) -> Result<(u64, String), AppError> {
    let (size, digest) = hash_reader((&mut *file).take(MAX_COMPRESSED_ARCHIVE_BYTES + 1))?;
    if size > MAX_COMPRESSED_ARCHIVE_BYTES {
        return Err(invalid("backup_too_large", "备份归档大小超过限制"));
    }
    file.rewind()?;
    Ok((size, digest))
}

fn backup_file(path: &Path) -> Result<File, AppError> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| not_found())?;
    if !file.metadata().map_err(|_| not_found())?.is_file() {
        return Err(not_found());
    }
    Ok(file)
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct StagingGuard(PathBuf);

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn center_root(db_path: &Path) -> Result<PathBuf, AppError> {
    let parent = parent_dir(db_path)
        .canonicalize()
        .map_err(|e| AppError::Internal(format!("解析备份根目录失败：{e}")))?;
    let backups = parent.join("backups");
    let root = backups.join("center");
    if backups.is_symlink() || root.is_symlink() {
        return Err(AppError::Validation("备份根目录不能是符号链接".into()));
    }
    ensure_dir(&root, 0o700)?;
    Ok(root)
}

pub(crate) fn safe_archive_path(db_path: &Path, filename: &str) -> Result<PathBuf, AppError> {
    if !backup::valid_name(filename) {
        return Err(not_found());
    }
    let root = center_root(db_path)?;
    let path = root.join(filename);
    let canonical = path.canonicalize().map_err(|_| not_found())?;
    if canonical != path || canonical.parent() != Some(root.as_path()) {
        return Err(not_found());
    }
    Ok(path)
}

fn unlink_archive(root: &Path, filename: &str) -> Result<(), AppError> {
    if !backup::valid_name(filename) {
        return Err(not_found());
    }
    let path = root.join(filename);
    match path.symlink_metadata() {
        Ok(_) => {
            let canonical = path.canonicalize().map_err(|_| not_found())?;
            if canonical != path || canonical.parent() != Some(root) {
                return Err(not_found());
            }
            match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn write_octal(slot: &mut [u8], value: u64) -> io::Result<()> {
    let text = format!("{value:0width$o}\0", width = slot.len() - 1);
    if text.len() != slot.len() {
        return Err(io::Error::other("归档数值超出范围"));
    }
    slot.copy_from_slice(text.as_bytes());
    Ok(())
}

fn parse_octal(raw: &[u8]) -> io::Result<u64> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| io::Error::other("归档头包含非法字节"))?
        .trim_end_matches(['\0', ' ']);
    if text.is_empty() || !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(io::Error::other("归档头包含非法八进制数值"));
    }
    u64::from_str_radix(text, 8).map_err(|_| io::Error::other("归档大小超出范围"))
}

fn tar_header(name: &str, size: u64) -> io::Result<[u8; TAR_BLOCK]> {
    if size > MAX_ENTRY_BYTES || name.len() > 100 {
        return Err(io::Error::other("归档条目超出限制"));
    }
    let mut header = [0u8; TAR_BLOCK];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(b"0000600\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    write_octal(&mut header[124..136], size)?;
    write_octal(&mut header[136..148], 0)?;
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    header[148..156].copy_from_slice(b"        ");
    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let text = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(text.as_bytes());
    Ok(header)
}

fn verify_header(header: &[u8; TAR_BLOCK]) -> io::Result<(String, u64)> {
    if &header[257..263] != b"ustar\0"
        || header[156] != b'0'
        || header[345..500].iter().any(|&b| b != 0)
    {
        return Err(io::Error::other("不支持的归档条目类型"));
    }
    let recorded = parse_octal(&header[148..156])?;
    let mut copy = *header;
    copy[148..156].copy_from_slice(b"        ");
    let actual: u32 = copy.iter().map(|&b| u32::from(b)).sum();
    if u64::from(actual) != recorded {
        return Err(io::Error::other("归档头校验失败"));
    }
    let name = std::str::from_utf8(&header[..100])
        .map_err(|_| io::Error::other("归档名称不是 UTF-8"))?
        .trim_end_matches('\0')
        .to_string();
    if !backup::valid_name(&name) && !site::valid_entry(&name) {
        return Err(io::Error::other("归档包含非法文件名"));
    }
    let size = parse_octal(&header[124..136])?;
    if size > MAX_ENTRY_BYTES {
        return Err(io::Error::other("归档条目过大"));
    }
    Ok((name, size))
}

fn write_tar_entry<W: Write>(
    out: &mut W,
    name: &str,
    mut source: impl Read,
    size: u64,
) -> io::Result<()> {
    out.write_all(&tar_header(name, size)?)?;
    let mut remaining = size;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = source.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::other("归档源文件提前结束"));
        }
        out.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    let pad = (TAR_BLOCK - (size as usize % TAR_BLOCK)) % TAR_BLOCK;
    out.write_all(&[0u8; TAR_BLOCK][..pad])?;
    Ok(())
}

fn skip_padding<R: Read>(src: &mut R, size: u64) -> io::Result<()> {
    let pad = (TAR_BLOCK - (size as usize % TAR_BLOCK)) % TAR_BLOCK;
    let mut sink = [0u8; TAR_BLOCK];
    src.read_exact(&mut sink[..pad])?;
    Ok(())
}

struct EntrySource {
    name: String,
    bytes: Option<Vec<u8>>,
    file: Option<PathBuf>,
    size: u64,
    sha256: String,
}

impl EntrySource {
    fn from_bytes(name: String, bytes: Vec<u8>) -> Self {
        let size = bytes.len() as u64;
        let sha256 = hash_bytes(&bytes);
        Self {
            name,
            bytes: Some(bytes),
            file: None,
            size,
            sha256,
        }
    }

    fn from_file(name: String, path: PathBuf) -> Result<Self, AppError> {
        let file = backup_file(&path)?;
        if file.metadata()?.len() > MAX_ENTRY_BYTES {
            return Err(AppError::Validation("备份文件超过单条目大小限制".into()));
        }
        let (size, sha256) = hash_reader(file.take(MAX_ENTRY_BYTES + 1))?;
        if size > MAX_ENTRY_BYTES {
            return Err(AppError::Validation("备份文件超过单条目大小限制".into()));
        }
        Ok(Self {
            name,
            bytes: None,
            file: Some(path),
            size,
            sha256,
        })
    }

    fn meta(&self) -> EntryMeta {
        EntryMeta {
            name: self.name.clone(),
            size_bytes: self.size,
            sha256: self.sha256.clone(),
        }
    }
}

fn write_archive(
    dest: &Path,
    manifest: &CenterManifest,
    entries: &[EntrySource],
) -> Result<u64, AppError> {
    let manifest_bytes = serde_json::to_vec(manifest)
        .map_err(|e| AppError::Internal(format!("生成备份清单失败：{e}")))?;
    if entries.len() > MAX_ENTRIES
        || manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES
        || entries.iter().map(|e| e.size).sum::<u64>() > MAX_ARCHIVE_BYTES
    {
        return Err(AppError::Validation("备份数量或大小超出限制".into()));
    }
    let temp = dest.with_file_name(format!(
        ".{}.tmp-{}",
        dest.file_name()
            .ok_or_else(|| AppError::Validation("归档文件名无效".into()))?
            .to_string_lossy(),
        random_hex(10)
    ));
    let file = private_file(&temp)?;
    let temp = TempFileGuard(temp);
    let mut gz = GzEncoder::new(file, Compression::fast());
    write_tar_entry(
        &mut gz,
        "manifest.json",
        manifest_bytes.as_slice(),
        manifest_bytes.len() as u64,
    )?;
    for entry in entries {
        match (&entry.bytes, &entry.file) {
            (Some(bytes), _) => {
                write_tar_entry(&mut gz, &entry.name, bytes.as_slice(), entry.size)?;
            }
            (_, Some(path)) => {
                write_tar_entry(&mut gz, &entry.name, backup_file(path)?, entry.size)?;
            }
            (None, None) => return Err(AppError::Internal("备份条目没有内容".into())),
        }
    }
    gz.write_all(&[0u8; TAR_BLOCK * 2])?;
    let size = gz.finish()?.metadata()?.len();
    fs::hard_link(&temp.0, dest)?;
    Ok(size)
}

fn read_next_header<R: Read>(src: &mut R) -> io::Result<Option<(String, u64)>> {
    let mut header = [0u8; TAR_BLOCK];
    let mut read = 0;
    while read < TAR_BLOCK {
        let n = src.read(&mut header[read..])?;
        if n == 0 {
            if read == 0 {
                return Ok(None);
            }
            return Err(io::Error::other("归档尾部不完整"));
        }
        read += n;
    }
    if header.iter().all(|&b| b == 0) {
        return Ok(None);
    }
    verify_header(&header).map(Some)
}

fn read_manifest_from<R: Read>(src: &mut R) -> Result<CenterManifest, AppError> {
    let Some((name, size)) =
        read_next_header(src).map_err(|e| AppError::Validation(format!("归档解析失败：{e}")))?
    else {
        return Err(AppError::Validation("归档缺少备份清单".into()));
    };
    if name != "manifest.json" || size > MAX_MANIFEST_BYTES {
        return Err(AppError::Validation("归档清单不合法".into()));
    }
    let mut raw = vec![0u8; size as usize];
    src.read_exact(&mut raw)
        .map_err(|e| AppError::Validation(format!("读取备份清单失败：{e}")))?;
    skip_padding(src, size).map_err(|e| AppError::Validation(format!("读取备份清单失败：{e}")))?;
    let manifest: CenterManifest = serde_json::from_slice(&raw)
        .map_err(|_| AppError::Validation("无法解析备份清单".into()))?;
    if manifest.format != 1
        || manifest.entries.len() > MAX_ENTRIES
        || !KINDS.contains(&manifest.kind.as_str())
    {
        return Err(AppError::Validation("不支持的备份格式或类型".into()));
    }
    Ok(manifest)
}

fn archive_manifest(input: impl Read) -> Result<(CenterManifest, Option<String>), AppError> {
    let mut gz = GzDecoder::new(input.take(MAX_COMPRESSED_ARCHIVE_BYTES + 1));
    let manifest = read_manifest_from(&mut gz)?;
    let fingerprint = if manifest.kind == "system" {
        // The writer always puts the system snapshot manifest first, before the DB.
        let (name, size) = read_next_header(&mut gz)?.ok_or_else(not_found)?;
        let meta = manifest.entries.first().ok_or_else(not_found)?;
        if name != "snapshot.json"
            || name != meta.name
            || size != meta.size_bytes
            || size > MAX_MANIFEST_BYTES
        {
            return Err(AppError::Validation("系统快照清单无效".into()));
        }
        let mut bytes = vec![0; size as usize];
        gz.read_exact(&mut bytes)?;
        if hash_bytes(&bytes) != meta.sha256 {
            return Err(AppError::Validation("系统快照清单校验失败".into()));
        }
        backup::snapshot_key_fingerprint(&bytes)?
    } else {
        None
    };
    Ok((manifest, fingerprint))
}

fn extract_from(input: impl Read, dest: &Path) -> Result<CenterManifest, AppError> {
    use std::io::BufRead;
    let mut gz = flate2::bufread::GzDecoder::new(BufReader::new(
        input.take(MAX_COMPRESSED_ARCHIVE_BYTES + 1),
    ));
    let manifest = read_manifest_from(&mut gz)?;
    let meta: BTreeMap<&str, &EntryMeta> = manifest
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect();
    let mut total = 0u64;
    let mut seen = std::collections::BTreeSet::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let Some((name, size)) = read_next_header(&mut gz)
            .map_err(|e| AppError::Validation(format!("归档解析失败：{e}")))?
        else {
            break;
        };
        if name == "manifest.json" {
            return Err(AppError::Validation("归档清单重复".into()));
        }
        let expected = meta
            .get(name.as_str())
            .ok_or_else(|| AppError::Validation(format!("归档包含未声明条目：{name}")))?;
        if !seen.insert(name.clone()) {
            return Err(AppError::Validation(format!("归档包含重复条目：{name}")));
        }
        if expected.size_bytes != size {
            return Err(AppError::Validation(format!(
                "归档条目大小校验失败：{name}"
            )));
        }
        total = total.saturating_add(size);
        if total > MAX_ARCHIVE_BYTES {
            return Err(AppError::Validation("归档解压总大小超出限制".into()));
        }
        let out_path = staged_path(dest, &name);
        let mut out = private_file(&out_path)?;
        let mut hash = Sha256::new();
        let mut remaining = size;
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let n = gz
                .read(&mut buf[..want])
                .map_err(|e| AppError::Validation(format!("归档解压失败：{e}")))?;
            if n == 0 {
                return Err(AppError::Validation(format!("归档内容不完整：{name}")));
            }
            out.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            remaining -= n as u64;
        }
        if hex::encode(hash.finalize()) != expected.sha256 {
            return Err(AppError::Validation(format!(
                "归档条目 SHA-256 校验失败：{name}"
            )));
        }
        skip_padding(&mut gz, size)
            .map_err(|e| AppError::Validation(format!("归档解析失败：{e}")))?;
    }
    if seen.len() != manifest.entries.len() {
        return Err(AppError::Validation("归档条目数量与清单不匹配".into()));
    }
    // Drain the gzip trailer so CRC / length corruption is detected too.
    let mut trailer = [0u8; TAR_BLOCK];
    gz.read_exact(&mut trailer)?;
    if trailer.iter().any(|&b| b != 0)
        || gz.read(&mut [0])? != 0
        || !gz.get_mut().fill_buf()?.is_empty()
        || gz.get_ref().get_ref().limit() == 0
    {
        return Err(AppError::Validation("归档尾部损坏".into()));
    }
    Ok(manifest)
}

// ---------------------------------------------------------------------------
// 备份生成
// ---------------------------------------------------------------------------

// Keep extraction flat even for the tightly constrained website-files/ prefix.
fn staged_path(dir: &Path, name: &str) -> PathBuf {
    match name.strip_prefix(site::PREFIX) {
        Some(index) => dir.join(format!(".website-{index}")),
        None => dir.join(name),
    }
}

fn payloads_for_target(
    state: &AppState,
    target: TargetData,
    staging: &Path,
) -> Result<(Vec<EntrySource>, BTreeMap<String, String>), AppError> {
    let mut entries = Vec::new();
    let mut sqlite_files = BTreeMap::new();
    match target {
        TargetData::System => {
            let resolved = ResolvedConfig {
                config: (*state.config).clone(),
                config_path: (*state.config_path).clone(),
                using_defaults: false,
            };
            backup::backup(&resolved, staging)?;
            for (archive_name, file_name) in [
                ("snapshot.json", "manifest.json"),
                ("zaook.db", "zaook.db"),
                ("config.toml", "config.toml"),
            ] {
                let path = staging.join(file_name);
                if path.try_exists()? {
                    entries.push(EntrySource::from_file(archive_name.into(), path)?);
                }
            }
        }
        TargetData::Website(site) => {
            let bytes = serde_json::to_vec_pretty(&site)
                .map_err(|e| AppError::Internal(format!("序列化站点配置失败：{e}")))?;
            entries.push(EntrySource::from_bytes("website.json".into(), bytes));
            let conf = website::render_config(&site).into_bytes();
            entries.push(EntrySource::from_bytes("nginx.conf".into(), conf));
            site::collect(&site, staging, &mut entries)?;
        }
        TargetData::Database(mut instance) => {
            if instance.driver == "sqlite" {
                sqlite_files = sqlite::collect(state, &instance, staging, &mut entries)?;
            } else {
                instance.databases = remote::dump(state, &instance, staging, &mut entries)?;
            }
            let bytes = serde_json::to_vec(&instance)
                .map_err(|_| AppError::Internal("序列化数据库实例失败".into()))?;
            entries.push(EntrySource::from_bytes("database.json".into(), bytes));
        }
    }
    Ok((entries, sqlite_files))
}

fn save_archive(
    conn: &Connection,
    mut job: BackupJob,
    archive: &Path,
) -> Result<BackupJobView, AppError> {
    job.id = match insert_job(conn, &job) {
        Ok(id) => id,
        Err(err) => {
            if let Err(cleanup) = fs::remove_file(archive)
                && cleanup.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!(
                    kind = ?cleanup.kind(),
                    "failed to remove unregistered backup archive"
                );
            }
            return Err(err);
        }
    };
    Ok(view_for(conn, job))
}

fn view_for(conn: &Connection, job: BackupJob) -> BackupJobView {
    let target_name = match job.kind.as_str() {
        "system" => rust_i18n::t!("backups.kind_system").to_string(),
        "website" => job
            .target_id
            .parse::<i64>()
            .ok()
            .and_then(|id| load_website(conn, id).ok().flatten())
            .map(|site| site.name)
            .unwrap_or_else(|| job.target_id.clone()),
        "database" => job
            .target_id
            .parse::<i64>()
            .ok()
            .and_then(|id| load_db_instance(conn, id).ok().flatten())
            .map(|db| db.name)
            .unwrap_or_else(|| job.target_id.clone()),
        _ => job.target_id.clone(),
    };
    BackupJobView {
        job,
        target_name,
        download_url: String::new(),
    }
}

/// 供计划任务调用：按给定类型与目标创建备份并持久化备份记录。
pub(crate) fn create_for_cron(
    state: &AppState,
    kind: &str,
    target_id: &str,
    name: &str,
) -> Result<BackupJobView, AppError> {
    let target_id = normalize_target(kind, &Value::String(target_id.to_string()))?;
    build_backup(state, kind, &target_id, name, "计划任务", None)
}

/// 供计划任务保存前校验目标是否存在。
pub(crate) fn validate_target_for_cron(
    state: &AppState,
    kind: &str,
    target_id: &str,
) -> Result<(), AppError> {
    if !KINDS.contains(&kind) {
        return Err(invalid("backup_invalid_kind", "不支持的备份类型"));
    }
    let target_id = normalize_target(kind, &Value::String(target_id.to_string()))?;
    let conn = open_conn(state)?;
    load_target(&conn, kind, &target_id)?;
    Ok(())
}

fn build_backup(
    state: &AppState,
    kind: &str,
    target_id: &str,
    name: &str,
    note: &str,
    target: Option<TargetData>,
) -> Result<BackupJobView, AppError> {
    if !KINDS.contains(&kind) {
        return Err(invalid("backup_invalid_kind", "不支持的备份类型"));
    }
    if !backup::valid_name(name) {
        return Err(invalid(
            "backup_invalid_name",
            "备份名称仅支持 1-128 位字母、数字、点、下划线或连字符",
        ));
    }
    let conn = open_conn(state)?;
    let resolved_target = match target {
        Some(data) => data,
        None => load_target(&conn, kind, target_id)?,
    };
    let root = center_root(&state.config.storage.db_path)?;
    let filename = format!("{kind}-{}-{}.tar.gz", now_unix(), random_hex(6));
    let dest = root.join(&filename);
    let staging = root.join(format!(".stage-{}", random_hex(12)));
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    let _guard = StagingGuard(staging.clone());
    let (entries, sqlite_files) = payloads_for_target(state, resolved_target, &staging)?;
    if kind == "database" && entries.len() == 1 {
        return Err(invalid(
            "backup_no_databases",
            "没有可备份的数据库，请检查实例及账号权限",
        ));
    }
    let created_at = now_unix();
    let manifest = CenterManifest {
        format: 1,
        kind: kind.to_string(),
        target_id: target_id.to_string(),
        panel_version: env!("CARGO_PKG_VERSION").into(),
        created_at,
        entries: entries.iter().map(EntrySource::meta).collect(),
        sqlite_files,
    };
    let size_bytes = write_archive(&dest, &manifest, &entries)?;
    let job = BackupJob {
        id: 0,
        kind: kind.to_string(),
        target_id: target_id.to_string(),
        name: name.to_string(),
        filename,
        size_bytes,
        status: "completed".into(),
        created_at,
        finished_at: Some(now_unix()),
        note: note.to_string(),
    };
    save_archive(&conn, job, &dest)
}

// ---------------------------------------------------------------------------
// 恢复
// ---------------------------------------------------------------------------

fn archived_site(staging: &Path, id: i64) -> Result<Website, AppError> {
    #[derive(Deserialize)]
    struct SiteBackup {
        #[serde(flatten)]
        input: website::WebsiteInput,
        created_at: i64,
        updated_at: i64,
    }
    let file = backup_file(&staging.join("website.json"))?;
    let bytes = backup::read_limited(file, MAX_MANIFEST_BYTES)?;
    let snapshot: SiteBackup = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Validation("无法解析站点配置".into()))?;
    if snapshot.input.id != id {
        return Err(AppError::Validation("站点备份与目标不匹配".into()));
    }
    Ok(Website {
        id,
        created_at: snapshot.created_at,
        updated_at: snapshot.updated_at,
        ..website::validate_input(&snapshot.input)?
    })
}

async fn perform_restore(
    state: AppState,
    job: BackupJob,
    archive: File,
    restore_config: bool,
    paths: WebsitePaths,
) -> Result<RestoreResult, AppError> {
    let root = center_root(&state.config.storage.db_path)?;
    let staging = root.join(format!(".restore-{}", random_hex(12)));
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    let _guard = StagingGuard(staging.clone());

    let manifest = extract_from(archive, &staging)?;
    if manifest.kind != job.kind || manifest.target_id != job.target_id {
        return Err(AppError::Validation(
            "归档与备份记录的类型或目标不一致".into(),
        ));
    }
    let conn = open_conn(&state)?;
    let rollback_name = format!("rollback-{}-{}-{}", job.kind, job.id, now_unix());
    let mut rollback_job_id = None;
    let mut rollback_snapshot: Option<String> = None;
    let message = rust_i18n::t!("backups.restored").to_string();

    match job.kind.as_str() {
        "system" => {
            let active_system: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM backup_jobs WHERE kind = 'system' AND status = 'completed')",
                [],
                |row| row.get(0),
            )?;
            if active_system {
                let snap =
                    build_backup(&state, "system", "", &rollback_name, "恢复前自动快照", None)?;
                rollback_job_id = Some(snap.job.id);
                rollback_snapshot = Some(snap.job.filename);
            }
            let snapshot_manifest = staging.join("snapshot.json");
            if snapshot_manifest.exists() {
                fs::rename(&snapshot_manifest, staging.join("manifest.json"))?;
            }
            let resolved = ResolvedConfig {
                config: (*state.config).clone(),
                config_path: (*state.config_path).clone(),
                using_defaults: false,
            };
            let summary = backup::restore(&resolved, &staging, restore_config).await?;
            // 系统恢复会替换整个数据库文件，因此恢复前落盘的 .pre-restore-* 快照
            // 才是真正可回溯的文件；新建的回滚任务记录会随旧库一起被替换。
            if let Some(previous) = &summary.pre_restore_backup {
                rollback_snapshot = Some(previous.display().to_string());
            }
        }
        "website" => {
            let id = parse_id(job.target_id.clone())?;
            let site = archived_site(&staging, id)?;
            let prev = load_website(&conn, id)?
                .ok_or_else(|| invalid("backup_target_missing", "站点不存在"))?;
            if prev.kind != site.kind
                || prev.root_dir != site.root_dir
                || prev.created_at != site.created_at
            {
                return Err(AppError::Validation(
                    "站点类型、根目录或创建时间与备份不一致".into(),
                ));
            }
            let snap = build_backup(
                &state,
                "website",
                &job.target_id,
                &rollback_name,
                "恢复前自动快照",
                Some(TargetData::Website(Box::new(prev.clone()))),
            )?;
            rollback_job_id = Some(snap.job.id);
            rollback_snapshot = Some(snap.job.filename);
            site::restore(&site, &staging, &manifest, || {
                website::save_site(&conn, &paths, id, |current| {
                    if current != Some(&prev) {
                        return Err(AppError::Validation("站点在恢复期间发生变更".into()));
                    }
                    Ok(site.clone())
                })?;
                Ok(())
            })?;
        }
        "database" => {
            let file = backup_file(&staging.join("database.json"))
                .map_err(|_| AppError::Validation("数据库实例配置缺失".into()))?;
            let bytes = backup::read_limited(file, MAX_MANIFEST_BYTES)?;
            let instance: DbInstanceSnapshot = serde_json::from_slice(&bytes)
                .map_err(|_| AppError::Validation("无法解析数据库实例配置".into()))?;
            let id = parse_id(job.target_id.clone())?;
            if instance.id != id {
                return Err(AppError::Validation("数据库备份与目标不匹配".into()));
            }
            let live = load_db_instance(&conn, id)?
                .ok_or_else(|| invalid("backup_target_missing", "数据库实例不存在"))?;
            if !instance.same_target(&live) {
                return Err(AppError::Validation("数据库备份与当前实例不匹配".into()));
            }
            match build_backup(
                &state,
                "database",
                &job.target_id,
                &rollback_name,
                "恢复前自动快照",
                Some(TargetData::Database(live.clone())),
            ) {
                Ok(snap) => {
                    rollback_job_id = Some(snap.job.id);
                    rollback_snapshot = Some(snap.job.filename);
                }
                // Listing succeeded but there is no existing data to snapshot.
                Err(err) if err.code() == "backup_no_databases" => {}
                Err(err) => return Err(err),
            }
            if live.driver == "sqlite" {
                sqlite::restore(&state, &staging, &live, &manifest)?;
            } else {
                remote::restore(&state, &live, &instance.databases, &staging, &manifest)?;
            }
        }
        _ => return Err(invalid("backup_invalid_kind", "不支持的备份类型")),
    }
    Ok(RestoreResult {
        job_id: job.id,
        kind: job.kind.clone(),
        rollback_job_id,
        rollback_snapshot,
        message,
    })
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

pub(crate) async fn list(
    access: FileAccess,
    Query(query): Query<ListQuery>,
) -> Result<Json<ApiResponse<BackupList>>, AppError> {
    let kind = query.kind.unwrap_or_default();
    if !kind.is_empty() && !KINDS.contains(&kind.as_str()) {
        return Err(invalid("backup_invalid_kind", "不支持的备份类型"));
    }
    let state = access.state.clone();
    let items = tokio::task::spawn_blocking(move || -> Result<Vec<BackupJobView>, AppError> {
        let conn = open_conn(&state)?;
        let mut views = Vec::new();
        for job in list_jobs(&conn)? {
            if !kind.is_empty() && job.kind != kind {
                continue;
            }
            let mut view = view_for(&conn, job);
            view.download_url = format!("/api/v1/backups/{}/download", view.job.id);
            views.push(view);
        }
        Ok(views)
    })
    .await
    .map_err(|e| AppError::Internal(format!("list backups: {e}")))??;
    Ok(Json(ApiResponse {
        data: BackupList { items },
    }))
}

pub(crate) async fn detail(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<BackupDetail>>, AppError> {
    let id = parse_id(id)?;
    let state = access.state.clone();
    let data = tokio::task::spawn_blocking(move || -> Result<BackupDetail, AppError> {
        let conn = open_conn(&state)?;
        let job = get_job(&conn, id)?.ok_or_else(not_found)?;
        let path = safe_archive_path(&state.config.storage.db_path, &job.filename)?;
        let mut file = open_archive(&path)?;
        let (manifest, key_fingerprint) = archive_manifest(&mut file)?;
        file.rewind()?;
        let (_, sha256) = hash_archive(&mut file)?;
        let mut view = view_for(&conn, job);
        view.download_url = format!("/api/v1/backups/{}/download", view.job.id);
        Ok(BackupDetail {
            view,
            sha256,
            entries: manifest.entries,
            key_compatible: key_fingerprint.as_ref().map(|fingerprint| {
                backup::current_key_matches(&state.config.storage.db_path, fingerprint)
            }),
            key_fingerprint,
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("backup detail: {e}")))??;
    Ok(Json(ApiResponse { data }))
}

pub(crate) async fn create(
    access: FileAccess,
    payload: Result<Json<CreateBody>, JsonRejection>,
) -> Result<Json<ApiResponse<BackupJobView>>, AppError> {
    let Json(body) = payload.map_err(bad_request)?;
    if !KINDS.contains(&body.kind.as_str()) {
        return Err(invalid(
            "backup_invalid_kind",
            "备份类型仅支持 system、website、database",
        ));
    }
    let target_id = normalize_target(&body.kind, &body.target_id)?;
    let name = body.name.trim().to_string();
    let name = if name.is_empty() {
        let suffix = if target_id.is_empty() {
            now_unix().to_string()
        } else {
            format!("{}-{}", target_id, now_unix())
        };
        format!("{}-{suffix}", body.kind)
    } else {
        name
    };
    let note: String = body.note.trim().chars().take(NOTE_MAX).collect();
    let state = access.state.clone();
    let kind = body.kind;
    let started = Instant::now();
    let (task_kind, task_target, task_name) = (kind.clone(), target_id.clone(), name.clone());
    let result = tokio::task::spawn_blocking(move || {
        build_backup(&state, &task_kind, &task_target, &task_name, &note, None)
    })
    .await
    .map_err(|e| AppError::Internal(format!("create backup: {e}")))?;
    let detail = match &result {
        Ok(view) => json!({
            "kind": kind,
            "target_id": target_id,
            "name": view.job.name,
            "filename": view.job.filename,
            "size_bytes": view.job.size_bytes,
        }),
        Err(_) => json!({"kind": kind, "target_id": target_id, "name": name}),
    };
    let mut view = access
        .audited("backups.create", &name, detail, started, result)
        .await?;
    view.download_url = format!("/api/v1/backups/{}/download", view.job.id);
    Ok(Json(ApiResponse { data: view }))
}

pub(crate) async fn download(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, AppError> {
    let id = parse_id(id)?;
    let state = access.state.clone();
    let (input, disposition) = access
        .run(
            "backups.download",
            id.to_string(),
            json!({"id": id}),
            move || {
                let conn = open_conn(&state)?;
                let job = get_job(&conn, id)?.ok_or_else(not_found)?;
                let path = safe_archive_path(&state.config.storage.db_path, &job.filename)?;
                let file = backup_file(&path)?;
                let disposition = format!("attachment; filename=\"{}\"", job.filename);
                Ok((file, disposition))
            },
        )
        .await?;
    Ok(stream_download(input, &disposition))
}

pub(crate) async fn restore(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<RestoreBody>, JsonRejection>,
) -> Result<Json<ApiResponse<RestoreResult>>, AppError> {
    let Json(body) = payload.map_err(bad_request)?;
    if !body.confirm {
        return Err(confirm_required());
    }
    let id = parse_id(id)?;
    let state = access.state.clone();
    let (job, archive, digest) = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let conn = open_conn(&state)?;
        let job = get_job(&conn, id)?.ok_or_else(not_found)?;
        if job.status != "completed" {
            return Err(invalid("backup_not_ready", "该备份尚未完成，无法恢复"));
        }
        let path = safe_archive_path(&state.config.storage.db_path, &job.filename)?;
        let mut archive = open_archive(&path)?;
        let (_, digest) = hash_archive(&mut archive)?;
        Ok((job, archive, digest))
    })
    .await
    .map_err(|e| AppError::Internal(format!("prepare restore: {e}")))??;
    if !body.digest.trim().is_empty() && body.digest.trim() != digest {
        return Err(invalid("backup_digest_mismatch", "备份校验值不匹配"));
    }
    let restore_config = body.restore_config.unwrap_or(true);
    let started = Instant::now();
    let paths = WebsitePaths::from_env();
    let worker_state = access.state.clone();
    let worker_job = job.clone();
    let result = tokio::task::spawn_blocking(move || {
        tokio::runtime::Handle::current().block_on(perform_restore(
            worker_state,
            worker_job,
            archive,
            restore_config,
            paths,
        ))
    })
    .await
    .map_err(|e| AppError::Internal(format!("restore backup: {e}")))?;
    let detail = json!({
        "kind": job.kind,
        "name": job.name,
        "filename": job.filename,
        "digest": digest,
        "rollback_job_id": result.as_ref().ok().and_then(|r| r.rollback_job_id),
        "rollback_snapshot": result.as_ref().ok().and_then(|r| r.rollback_snapshot.clone()),
    });
    let data = access
        .audited("backups.restore", &job.name, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub(crate) async fn remove(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let id = parse_id(id)?;
    let state = access.state.clone();
    let started = Instant::now();
    let lookup = access.state.clone();
    let job = tokio::task::spawn_blocking(move || -> Result<BackupJob, AppError> {
        let conn = open_conn(&lookup)?;
        get_job(&conn, id)?.ok_or_else(not_found)
    })
    .await
    .map_err(|e| AppError::Internal(format!("delete backup: {e}")))??;
    let detail = json!({
        "kind": job.kind,
        "name": job.name,
        "filename": job.filename,
        "size_bytes": job.size_bytes,
    });
    let result = tokio::task::spawn_blocking(move || -> Result<(), AppError> {
        let conn = open_conn(&state)?;
        let root = center_root(&state.config.storage.db_path)?;
        unlink_archive(&root, &job.filename)?;
        delete_job(&conn, id)?;
        Ok(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("delete backup: {e}")))?;
    access
        .audited("backups.delete", &job.name, detail, started, result)
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"id": job.id, "name": job.name, "deleted": true}),
    }))
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::{now_unix, random_hex, sha256_hex},
        config::Config,
        db::Db,
        metrics::MetricsHub,
    };
    use std::net::SocketAddr;
    use tokio::net::{TcpListener, TcpStream};

    const SESSION: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";

    struct App {
        root: PathBuf,
        state: AppState,
        addr: SocketAddr,
    }

    impl Drop for App {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl App {
        async fn new() -> Self {
            let root = std::env::temp_dir().join(format!("zaook-backups-{}", random_hex(12)));
            let resolved =
                Config::load_or_init(Some(&root.join("panel.toml")), Some(&root.join("data")))
                    .unwrap();
            let db = Db::open(&resolved.config.storage.db_path).unwrap();
            let now = now_unix();
            let uid = db
                .create_user("admin".into(), "!".into(), now)
                .await
                .unwrap();
            db.create_session(
                uid,
                sha256_hex("session"),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
            let state = AppState::new(resolved.config, resolved.config_path, db, MetricsHub::new())
                .await
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = crate::api_router(state.clone());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self { root, state, addr }
        }

        async fn request(
            &self,
            method: &str,
            path: &str,
            headers: &str,
            body: &str,
        ) -> (String, Vec<u8>) {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let content_type = if body.is_empty() {
                String::new()
            } else {
                "Content-Type: application/json\r\n".to_string()
            };
            let request = format!(
                "{method} /api/v1{path} HTTP/1.0\r\nHost: localhost\r\n{headers}{content_type}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.unwrap();
            let end = response.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
            let payload = response.split_off(end + 4);
            let head = String::from_utf8(response).unwrap();
            (head, payload)
        }

        async fn json(&self, method: &str, path: &str, status: u16, body: &str) -> Value {
            let headers = if method == "GET" {
                "Cookie: zaook_session=session\r\n"
            } else {
                SESSION
            };
            let (head, payload) = self.request(method, path, headers, body).await;
            let code = head
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            assert_eq!(
                code,
                status,
                "{method} {path}: {head}\n{}",
                String::from_utf8_lossy(&payload)
            );
            if payload.is_empty() {
                return Value::Null;
            }
            serde_json::from_slice(&payload).unwrap()
        }
    }

    #[test]
    fn tar_roundtrip_preserves_bytes_and_checks_digest() {
        let dir = std::env::temp_dir().join(format!("zaook-tar-{}", random_hex(10)));
        ensure_dir(&dir, 0o700).unwrap();
        let archive = dir.join("sample.tar.gz");
        let entries = vec![
            EntrySource::from_bytes("hello.txt".into(), b"hello world".to_vec()),
            EntrySource::from_bytes("data.json".into(), b"{\"ok\":true}".to_vec()),
        ];
        let manifest = CenterManifest {
            format: 1,
            kind: "website".into(),
            target_id: "1".into(),
            panel_version: env!("CARGO_PKG_VERSION").into(),
            created_at: now_unix(),
            entries: entries.iter().map(EntrySource::meta).collect(),
            sqlite_files: BTreeMap::new(),
        };
        write_archive(&archive, &manifest, &entries).unwrap();
        let file = open_archive(&archive).unwrap();
        assert_eq!(archive_manifest(file).unwrap().0.entries.len(), 2);
        let staging = dir.join("out");
        fs::create_dir(&staging).unwrap();
        let parsed = extract_from(open_archive(&archive).unwrap(), &staging).unwrap();
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(fs::read(staging.join("hello.txt")).unwrap(), b"hello world");
        assert_eq!(
            fs::read(staging.join("data.json")).unwrap(),
            b"{\"ok\":true}"
        );
        // Corrupting one byte must fail SHA-256 verification.
        let mut raw = fs::read(&archive).unwrap();
        let pos = raw.len() / 3;
        raw[pos] ^= 0x01;
        fs::write(&archive, raw).unwrap();
        let bad = dir.join("bad");
        fs::create_dir(&bad).unwrap();
        assert!(extract_from(open_archive(&archive).unwrap(), &bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn drill_rejects_trailing_data_and_tree_escape_even_with_valid_hashes() {
        let dir = std::env::temp_dir().join(random_hex(12));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let _guard = StagingGuard(dir.clone());
        let archive = dir.join("site.tar.gz");
        let tree = json!([{"path":"","directory":true,"mode":493},{"path":"../../outside","directory":false,"mode":511}]);
        let entries = vec![
            EntrySource::from_bytes(site::TREE.into(), serde_json::to_vec(&tree).unwrap()),
            EntrySource::from_bytes("website-files/1".into(), b"bytes".to_vec()),
        ];
        let manifest = CenterManifest {
            format: 1,
            kind: "website".into(),
            target_id: "1".into(),
            panel_version: "1".into(),
            created_at: 1,
            entries: entries.iter().map(EntrySource::meta).collect(),
            sqlite_files: BTreeMap::new(),
        };
        write_archive(&archive, &manifest, &entries).unwrap();
        let staging = dir.join("stage");
        fs::create_dir(&staging).unwrap();
        let parsed = extract_from(open_archive(&archive).unwrap(), &staging).unwrap();
        assert!(site::rehearse(&staging, &parsed).is_err());
        assert!(!dir.join("outside").exists());
        File::options()
            .append(true)
            .open(&archive)
            .unwrap()
            .write_all(b"unverified trailing data")
            .unwrap();
        let second = dir.join("second");
        fs::create_dir(&second).unwrap();
        assert!(extract_from(open_archive(&archive).unwrap(), &second).is_err());
    }

    #[test]
    fn safe_archive_path_blocks_traversal_and_links() {
        let dir = std::env::temp_dir().join(format!("zaook-safe-{}", random_hex(10)));
        let db_path = dir.join("data/zaook.db");
        ensure_dir(parent_dir(&db_path), 0o700).unwrap();
        let root = center_root(&db_path).unwrap();
        for bad in [
            "",
            ".",
            "..",
            "../zaook.db",
            "a/b",
            "a\\b",
            "a..b",
            ".hidden",
            "a:b",
        ] {
            assert!(safe_archive_path(&db_path, bad).is_err(), "bad {bad}");
        }
        let file = root.join("good.tar.gz");
        fs::write(&file, b"ok").unwrap();
        assert_eq!(safe_archive_path(&db_path, "good.tar.gz").unwrap(), file);
        let outside = dir.join("outside.tar.gz");
        fs::write(&outside, b"ok").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link.tar.gz")).unwrap();
        assert!(safe_archive_path(&db_path, "link.tar.gz").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn drills_keep_live_state_report_failures_and_clean_temporary_files() {
        let app = App::new().await;
        let job = build_backup(&app.state, "system", "", "drill-source", "", None)
            .unwrap()
            .job;
        app.state
            .db
            .set_setting("drill.live", "unchanged")
            .await
            .unwrap();
        let endpoint = format!("/backups/{}/drill", job.id);
        let (head, _) = app
            .request("POST", &endpoint, "Cookie: zaook_session=session\r\n", "{}")
            .await;
        assert!(head.contains("403"));
        let report = app.json("POST", &endpoint, 200, "{}").await;
        assert_eq!(report["data"]["status"], "succeeded", "{report}");
        let report_id = report["data"]["id"].as_i64().unwrap();
        let (head, body) = app
            .request(
                "GET",
                &format!("/backups/drills/{report_id}/download"),
                SESSION,
                "",
            )
            .await;
        assert!(head.contains("attachment;"));
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            report["data"]
        );
        assert_eq!(
            app.state
                .db
                .get_setting("drill.live")
                .await
                .unwrap()
                .as_deref(),
            Some("unchanged")
        );
        let root = center_root(&app.state.config.storage.db_path).unwrap();
        let archive = root.join(&job.filename);
        let mut bytes = fs::read(&archive).unwrap();
        let crc = bytes.len() - 8;
        bytes[crc] ^= 1;
        fs::write(&archive, bytes).unwrap();
        let failed = app.json("POST", &endpoint, 200, "{}").await;
        assert_eq!(failed["data"]["status"], "failed");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        app.json("DELETE", &format!("/backups/{}", job.id), 200, "")
            .await;
        let history = app.json("GET", "/backups/drills", 200, "").await;
        assert_eq!(history["data"]["items"][0], failed["data"]);
        assert_eq!(history["data"]["items"][1], report["data"]);
    }

    #[tokio::test]
    async fn system_backup_lifecycle_requires_confirm_and_creates_rollback_snapshot() {
        let app = App::new().await;
        app.state
            .db
            .set_setting("backups.test", "first")
            .await
            .unwrap();
        let created = app
            .json(
                "POST",
                "/backups",
                200,
                &json!({"kind": "system", "name": "daily"}).to_string(),
            )
            .await;
        let id = created["data"]["id"].as_i64().unwrap();
        assert_eq!(created["data"]["kind"], "system");
        assert_eq!(created["data"]["name"], "daily");
        assert_eq!(created["data"]["status"], "completed");
        assert!(
            created["data"]["filename"]
                .as_str()
                .unwrap()
                .ends_with(".tar.gz")
        );
        assert!(created["data"]["size_bytes"].as_u64().unwrap() > 0);

        let listed = app.json("GET", "/backups", 200, "").await;
        assert_eq!(listed["data"]["items"].as_array().unwrap().len(), 1);
        let detail = app.json("GET", &format!("/backups/{id}"), 200, "").await;
        assert_eq!(detail["data"]["sha256"].as_str().unwrap().len(), 64);
        assert_eq!(detail["data"]["key_compatible"], true);
        assert_eq!(
            detail["data"]["key_fingerprint"].as_str().unwrap().len(),
            64
        );
        assert!(
            detail["data"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == "zaook.db")
        );
        assert!(
            detail["data"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == "snapshot.json")
        );

        let (head, bytes) = app
            .request(
                "GET",
                &format!("/backups/{id}/download"),
                "Cookie: zaook_session=session\r\n",
                "",
            )
            .await;
        assert!(head.contains("content-type: application/octet-stream"));
        let filename = created["data"]["filename"].as_str().unwrap();
        assert!(head.contains(&format!("filename=\"{filename}\"")));
        assert_eq!(&bytes[..2], b"\x1f\x8b");

        let missing = app
            .json("POST", &format!("/backups/{id}/restore"), 400, "{}")
            .await;
        assert_eq!(missing["error"]["code"], "confirm_required");
        let digest = detail["data"]["sha256"].as_str().unwrap();
        let bad = app
            .json(
                "POST",
                &format!("/backups/{id}/restore"),
                400,
                &json!({"confirm": true, "digest": "0".repeat(64)}).to_string(),
            )
            .await;
        assert_eq!(bad["error"]["code"], "backup_digest_mismatch");

        app.state
            .db
            .set_setting("backups.test", "second")
            .await
            .unwrap();
        let restored = app
            .json(
                "POST",
                &format!("/backups/{id}/restore"),
                200,
                &json!({"confirm": true, "digest": digest}).to_string(),
            )
            .await;
        assert_eq!(restored["data"]["kind"], "system");
        assert!(restored["data"]["rollback_job_id"].as_i64().unwrap() > 0);
        let reopened = Db::open(&app.state.config.storage.db_path).unwrap();
        assert_eq!(
            reopened
                .get_setting("backups.test")
                .await
                .unwrap()
                .as_deref(),
            Some("first")
        );
        let logs = app
            .state
            .db
            .list_audit(1, 50, Some("backups.".into()))
            .await
            .unwrap();
        assert!(logs.1 >= 3);
        assert!(
            logs.0
                .iter()
                .any(|row| row.action == "backups.restore" && row.result == "success")
        );
        // 系统快照包含创建时刻的数据库状态，不含备份任务自身的记录行。
        let after = app.json("GET", "/backups", 200, "").await;
        assert_eq!(after["data"]["items"].as_array().unwrap().len(), 0);
        let fresh = app
            .json(
                "POST",
                "/backups",
                200,
                &json!({"kind": "system", "name": "after-restore"}).to_string(),
            )
            .await;
        let fresh_id = fresh["data"]["id"].as_i64().unwrap();
        let deleted = app
            .json("DELETE", &format!("/backups/{fresh_id}"), 200, "")
            .await;
        assert_eq!(deleted["data"]["deleted"], true);
        app.json("GET", &format!("/backups/{fresh_id}"), 404, "")
            .await;
    }

    #[tokio::test]
    async fn website_and_database_backups_restore_target_and_snapshot() {
        let app = App::new().await;
        let site = Website {
            settings: website::Settings {
                extra: "client_max_body_size 25m;".into(),
                ..Default::default()
            },
            id: 7,
            name: "demo".into(),
            domains: vec!["demo.example".into()],
            kind: "static".into(),
            root_dir: app.root.join("www").display().to_string(),
            upstream: String::new(),
            listen_port: 80,
            ssl_cert: String::new(),
            ssl_key: String::new(),
            enabled: true,
            created_at: now_unix(),
            updated_at: now_unix(),
        };
        let conn = open_conn(&app.state).unwrap();
        website::upsert_website(&conn, &site).unwrap();
        let db_file = app.root.join("data/sqlite/app.db");
        ensure_dir(parent_dir(&db_file), 0o700).unwrap();
        let root = Path::new(&site.root_dir);
        ensure_dir(&root.join("nested/空目录"), 0o755).unwrap();
        let index = root.join("nested/.index html");
        fs::write(&index, b"original").unwrap();
        let db = Connection::open(&db_file).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(n); INSERT INTO t VALUES (42);")
            .unwrap();
        let instance = DbInstanceSnapshot {
            id: 3,
            name: "local".into(),
            driver: "sqlite".into(),
            host: String::new(),
            port: 0,
            username: String::new(),
            password: String::new(),
            databases: Vec::new(),
            database_path: app.root.join("data/sqlite").display().to_string(),
            created_at: now_unix(),
            updated_at: now_unix(),
        };
        insert_db_instance(&conn, &instance).unwrap();
        drop(conn);

        let site_job = app
            .json(
                "POST",
                "/backups",
                200,
                &json!({"kind": "website", "target_id": 7, "name": "site-demo"}).to_string(),
            )
            .await;
        let site_id = site_job["data"]["id"].as_i64().unwrap();
        let db_job = app
            .json(
                "POST",
                "/backups",
                200,
                &json!({"kind": "database", "target_id": "3", "name": "db-local"}).to_string(),
            )
            .await;
        let db_id = db_job["data"]["id"].as_i64().unwrap();
        assert_eq!(site_job["data"]["target_name"], "demo");
        assert_eq!(db_job["data"]["target_name"], "local");
        let listed = app.json("GET", "/backups?kind=website", 200, "").await;
        assert_eq!(listed["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(listed["data"]["items"][0]["name"], "site-demo");

        let conn = open_conn(&app.state).unwrap();
        let mut changed = site.clone();
        changed.domains = vec!["changed.example".into()];
        fs::write(&index, b"changed").unwrap();
        fs::write(root.join("obsolete"), b"extra").unwrap();
        let extracted = app.root.join("archives/extracted");
        let original = safe_archive_path(
            &app.state.config.storage.db_path,
            site_job["data"]["filename"].as_str().unwrap(),
        )
        .unwrap();
        let tree = extract_archive(&original, &extracted).unwrap();
        assert!(
            site::restore(&site, &extracted, &tree, || {
                assert_eq!(fs::read(&index).unwrap(), b"original");
                Err(invalid("publish_failed", "nginx failed"))
            })
            .is_err()
        );
        assert_eq!(fs::read(&index).unwrap(), b"changed");
        changed.settings = Default::default();
        website::upsert_website(&conn, &changed).unwrap();
        let drill = app
            .json("POST", &format!("/backups/{site_id}/drill"), 200, "{}")
            .await;
        assert_eq!(drill["data"]["status"], "succeeded", "{drill}");
        let diff = drill["data"]["difference"].as_str().unwrap();
        assert!(diff.contains("新增 1") && diff.contains("内容变化 1"));
        assert_eq!(fs::read(&index).unwrap(), b"changed");
        assert!(root.join("obsolete").exists());
        let result = perform_restore(
            app.state.clone(),
            get_job(&conn, site_id).unwrap().unwrap(),
            safe_archive_path(
                &app.state.config.storage.db_path,
                site_job["data"]["filename"].as_str().unwrap(),
            )
            .unwrap(),
            true,
            WebsitePaths {
                conf_dir: app.root.join("nginx"),
                nginx_bin: "/bin/true".into(),
                pid_file: app.root.join("nginx.pid"),
                app_unit_dir: app.root.join("units"),
                systemctl_bin: "/bin/true".into(),
                journalctl_bin: "/bin/true".into(),
                htpasswd_dir: app.root.join("htpasswd"),
                openssl_bin: "openssl".into(),
            },
        )
        .await
        .unwrap();
        assert!(result.rollback_job_id.is_some());
        assert_eq!(fs::read(&index).unwrap(), b"original");
        assert!(root.join("nested/空目录").is_dir());
        assert!(!root.join("obsolete").exists());
        assert_eq!(
            load_website(&conn, 7).unwrap().unwrap().domains,
            vec!["demo.example"]
        );
        assert_eq!(
            load_website(&conn, 7).unwrap().unwrap().settings,
            site.settings
        );
        assert!(
            fs::read_to_string(app.root.join("nginx/zaook-demo.conf"))
                .unwrap()
                .contains("demo.example")
        );
        drop(conn);

        db.execute_batch("UPDATE t SET n=17").unwrap();
        drop(db);
        let drill = app
            .json("POST", &format!("/backups/{db_id}/drill"), 200, "{}")
            .await;
        assert_eq!(drill["data"]["status"], "succeeded", "{drill}");
        assert!(
            drill["data"]["difference"]
                .as_str()
                .unwrap()
                .contains("同名 1")
        );
        let extracted = app.root.join("sqlite-restore");
        let original = safe_archive_path(
            &app.state.config.storage.db_path,
            db_job["data"]["filename"].as_str().unwrap(),
        )
        .unwrap();
        let mut manifest = extract_archive(&original, &extracted).unwrap();
        let item = manifest
            .entries
            .iter()
            .position(|e| e.name == "sqlite-app.db")
            .unwrap();
        manifest.entries[item].size_bytes += 1;
        assert!(sqlite::restore(&app.state, &extracted, &instance, &manifest).is_err());
        manifest.entries[item].size_bytes -= 1;
        manifest.entries[item].sha256 = "0".repeat(64);
        assert!(sqlite::restore(&app.state, &extracted, &instance, &manifest).is_err());
        let current = Connection::open(&db_file).unwrap();
        assert_eq!(
            current
                .query_row("SELECT n FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            17
        );
        drop(current);
        let conn = open_conn(&app.state).unwrap();
        let db_result = perform_restore(
            app.state.clone(),
            get_job(&conn, db_id).unwrap().unwrap(),
            safe_archive_path(
                &app.state.config.storage.db_path,
                db_job["data"]["filename"].as_str().unwrap(),
            )
            .unwrap(),
            true,
            WebsitePaths::from_env(),
        )
        .await
        .unwrap();
        assert!(db_result.rollback_job_id.is_some());
        let db = Connection::open(&db_file).unwrap();
        assert_eq!(
            db.query_row("SELECT n FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
        assert_eq!(load_db_instance(&conn, 3).unwrap().unwrap().name, "local");
        drop(conn);

        let invalid = app
            .json(
                "POST",
                "/backups",
                400,
                &json!({"kind": "website", "target_id": 999}).to_string(),
            )
            .await;
        assert_eq!(invalid["error"]["code"], "backup_target_missing");
        let invalid_name = app
            .json(
                "POST",
                "/backups",
                400,
                &json!({"kind": "system", "name": "../escape"}).to_string(),
            )
            .await;
        assert_eq!(invalid_name["error"]["code"], "backup_invalid_name");
        app.json("GET", "/backups/999999", 404, "").await;
    }
}
