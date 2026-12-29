//! 备份与恢复中心：系统 / 网站 / 数据库三类备份的统一管理。
//!
//! 归档采用受限的 gzip + USTAR tar 格式，条目文件名限定为安全字符，恢复前
//! 校验每个条目的大小与 SHA-256；系统备份与恢复直接复用 [`crate::backup`]，
//! 恢复前自动生成一份「恢复前自动快照」并写入审计日志。

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, Read, Write},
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
    backup,
    config::{ResolvedConfig, ensure_dir, parent_dir, private_file},
    error::AppError,
    website::{self, Website, WebsitePaths},
};

const KINDS: [&str; 3] = ["system", "website", "database"];
const TAR_BLOCK: usize = 512;
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const NOTE_MAX: usize = 200;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/backups", get(list).post(create))
        .route("/backups/{id}", get(detail).delete(remove))
        .route("/backups/{id}/restore", post(restore))
        .route("/backups/{id}/download", get(download))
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

/// 数据库实例元数据（含密码，仅存在于 0600 权限的归档与面板数据库中）。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct DbInstanceSnapshot {
    id: i64,
    name: String,
    driver: String,
    host: String,
    port: u16,
    username: String,
    password: String,
    database_path: String,
    created_at: i64,
    updated_at: i64,
}

enum TargetData {
    System,
    Website(Website),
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

fn row_to_website(row: &rusqlite::Row<'_>) -> rusqlite::Result<Website> {
    Ok(Website {
        id: row.get("id")?,
        name: row.get("name")?,
        domains: serde_json::from_str(&row.get::<_, String>("domains")?).unwrap_or_default(),
        kind: row.get("kind")?,
        root_dir: row.get("root_dir")?,
        upstream: row.get("upstream")?,
        listen_port: row.get::<_, i64>("listen_port")? as u16,
        ssl_cert: row.get("ssl_cert")?,
        ssl_key: row.get("ssl_key")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn load_website(conn: &Connection, id: i64) -> Result<Option<Website>, AppError> {
    Ok(conn
        .query_row(
            "SELECT id, name, domains, kind, root_dir, upstream, listen_port, ssl_cert,
                    ssl_key, enabled, created_at, updated_at
             FROM websites WHERE id = ?1",
            [id],
            row_to_website,
        )
        .optional()?)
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
            Ok(TargetData::Website(site))
        }
        "database" => {
            let instance = load_db_instance(conn, parse_id(target_id.to_string())?)?
                .ok_or_else(|| invalid("backup_target_missing", "数据库实例不存在"))?;
            Ok(TargetData::Database(instance))
        }
        _ => Err(invalid("backup_invalid_kind", "不支持的备份类型")),
    }
}

fn upsert_website(conn: &Connection, site: &Website) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO websites (id, name, domains, kind, root_dir, upstream, listen_port,
                               ssl_cert, ssl_key, enabled, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET
             name = excluded.name, domains = excluded.domains, kind = excluded.kind,
             root_dir = excluded.root_dir, upstream = excluded.upstream,
             listen_port = excluded.listen_port, ssl_cert = excluded.ssl_cert,
             ssl_key = excluded.ssl_key, enabled = excluded.enabled,
             created_at = excluded.created_at, updated_at = excluded.updated_at",
        params![
            site.id,
            site.name,
            serde_json::to_string(&site.domains).unwrap_or_else(|_| "[]".into()),
            site.kind,
            site.root_dir,
            site.upstream,
            site.listen_port as i64,
            site.ssl_cert,
            site.ssl_key,
            i64::from(site.enabled),
            site.created_at,
            site.updated_at,
        ],
    )?;
    Ok(())
}

fn upsert_db_instance(conn: &Connection, db: &DbInstanceSnapshot) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO database_instances (id, name, driver, host, port, username, password,
                                         database_path, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
             name = excluded.name, driver = excluded.driver, host = excluded.host,
             port = excluded.port, username = excluded.username,
             password = excluded.password, database_path = excluded.database_path,
             created_at = excluded.created_at, updated_at = excluded.updated_at",
        params![
            db.id,
            db.name,
            db.driver,
            db.host,
            db.port as i64,
            db.username,
            db.password,
            db.database_path,
            db.created_at,
            db.updated_at,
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
    let mut file = backup_file(path)?;
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex::encode(hash.finalize())))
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

struct StagingGuard(PathBuf);

impl Drop for StagingGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn center_root(db_path: &Path) -> Result<PathBuf, AppError> {
    let parent = parent_dir(db_path)
        .canonicalize()
        .map_err(|e| AppError::Internal(format!("解析备份根目录失败：{e}")))?;
    let root = parent.join("backups").join("center");
    ensure_dir(&root, 0o700)?;
    if root.is_symlink() {
        return Err(AppError::Validation("备份根目录不能是符号链接".into()));
    }
    Ok(root)
}

fn safe_archive_path(db_path: &Path, filename: &str) -> Result<PathBuf, AppError> {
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
    if &header[257..263] != b"ustar\0" || header[156] != b'0' {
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
    if !backup::valid_name(&name) {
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
    out.write_all(&vec![0u8; pad])?;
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
        let (size, sha256) = hash_file(&path)?;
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
) -> Result<(u64, String), AppError> {
    let temp = dest.with_file_name(format!(
        ".{}.tmp-{}",
        dest.file_name()
            .ok_or_else(|| AppError::Validation("归档文件名无效".into()))?
            .to_string_lossy(),
        random_hex(10)
    ));
    let result = (|| -> Result<(u64, String), AppError> {
        let file = private_file(&temp)?;
        let mut gz = GzEncoder::new(file, Compression::fast());
        let manifest_bytes = serde_json::to_vec_pretty(manifest)
            .map_err(|e| AppError::Internal(format!("生成备份清单失败：{e}")))?;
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
        gz.finish()?;
        hash_file(&temp)
    })();
    match result {
        Ok(ok) => {
            if let Err(e) = fs::rename(&temp, dest) {
                let _ = fs::remove_file(&temp);
                return Err(e.into());
            }
            Ok(ok)
        }
        Err(err) => {
            let _ = fs::remove_file(&temp);
            Err(err)
        }
    }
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
    if name != "manifest.json" || size > 256 * 1024 {
        return Err(AppError::Validation("归档清单不合法".into()));
    }
    let mut raw = vec![0u8; size as usize];
    src.read_exact(&mut raw)
        .map_err(|e| AppError::Validation(format!("读取备份清单失败：{e}")))?;
    skip_padding(src, size).map_err(|e| AppError::Validation(format!("读取备份清单失败：{e}")))?;
    let manifest: CenterManifest = serde_json::from_slice(&raw)
        .map_err(|_| AppError::Validation("无法解析备份清单".into()))?;
    if manifest.format != 1 || !KINDS.contains(&manifest.kind.as_str()) {
        return Err(AppError::Validation("不支持的备份格式或类型".into()));
    }
    Ok(manifest)
}

fn archive_manifest(path: &Path) -> Result<CenterManifest, AppError> {
    let file = backup_file(path)?;
    let mut gz = GzDecoder::new(BufReader::new(file));
    read_manifest_from(&mut gz)
}

fn extract_archive(path: &Path, dest: &Path) -> Result<CenterManifest, AppError> {
    ensure_dir(dest, 0o700)?;
    let file = backup_file(path)?;
    let mut gz = GzDecoder::new(BufReader::new(file));
    let manifest = read_manifest_from(&mut gz)?;
    let meta: BTreeMap<&str, &EntryMeta> = manifest
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect();
    let mut total = 0u64;
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let Some((name, size)) = read_next_header(&mut gz)
            .map_err(|e| AppError::Validation(format!("归档解析失败：{e}")))?
        else {
            break;
        };
        if name == "manifest.json" {
            skip_padding(&mut gz, size)
                .map_err(|e| AppError::Validation(format!("归档解析失败：{e}")))?;
            continue;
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
        let out_path = dest.join(&name);
        let mut out = private_file(&out_path)?;
        let mut hash = Sha256::new();
        let mut remaining = size;
        let mut buf = [0u8; 64 * 1024];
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
    io::copy(&mut gz, &mut io::sink())
        .map_err(|e| AppError::Validation(format!("归档尾部损坏：{e}")))?;
    Ok(manifest)
}

// ---------------------------------------------------------------------------
// 备份生成
// ---------------------------------------------------------------------------

fn sqlite_source_files(dir: &Path) -> Result<Vec<(String, PathBuf)>, AppError> {
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    if dir.is_symlink() || !dir.is_dir() {
        return Err(AppError::Validation("SQLite 数据库目录无效".into()));
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !backup::valid_name(&name)
            || !matches!(
                Path::new(&name)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("db" | "sqlite" | "sqlite3")
            )
        {
            continue;
        }
        let path = entry.path();
        if path.symlink_metadata()?.file_type().is_symlink() {
            continue;
        }
        out.push((format!("sqlite-{name}"), path));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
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
        }
        TargetData::Database(instance) => {
            let bytes = serde_json::to_vec_pretty(&instance)
                .map_err(|e| AppError::Internal(format!("序列化数据库实例失败：{e}")))?;
            entries.push(EntrySource::from_bytes("database.json".into(), bytes));
            if instance.driver == "sqlite" && !instance.database_path.is_empty() {
                for (name, path) in sqlite_source_files(Path::new(&instance.database_path))? {
                    let original = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default()
                        .to_string();
                    sqlite_files.insert(name.clone(), original);
                    entries.push(EntrySource::from_file(name, path)?);
                }
            }
        }
    }
    Ok((entries, sqlite_files))
}

fn view_for(state: &AppState, job: BackupJob) -> Result<BackupJobView, AppError> {
    let conn = open_conn(state)?;
    let target_name = match job.kind.as_str() {
        "system" => rust_i18n::t!("backups.kind_system").to_string(),
        "website" => job
            .target_id
            .parse::<i64>()
            .ok()
            .and_then(|id| load_website(&conn, id).ok().flatten())
            .map(|site| site.name)
            .unwrap_or_else(|| job.target_id.clone()),
        "database" => job
            .target_id
            .parse::<i64>()
            .ok()
            .and_then(|id| load_db_instance(&conn, id).ok().flatten())
            .map(|db| db.name)
            .unwrap_or_else(|| job.target_id.clone()),
        _ => job.target_id.clone(),
    };
    Ok(BackupJobView {
        job,
        target_name,
        download_url: String::new(),
    })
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
    let outcome = (|| -> Result<BackupJob, AppError> {
        let (entries, sqlite_files) = payloads_for_target(state, resolved_target, &staging)?;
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
        let (size_bytes, _) = write_archive(&dest, &manifest, &entries)?;
        let mut job = BackupJob {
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
        job.id = insert_job(&conn, &job)?;
        Ok(job)
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&dest);
    }
    view_for(state, outcome?)
}

// ---------------------------------------------------------------------------
// 恢复
// ---------------------------------------------------------------------------

struct InstalledSqlite {
    path: PathBuf,
    previous: Option<PathBuf>,
}

fn restore_sqlite_files(
    staging: &Path,
    instance: &DbInstanceSnapshot,
    manifest: &CenterManifest,
) -> Result<(), AppError> {
    if manifest.sqlite_files.is_empty() {
        return Ok(());
    }
    if instance.driver != "sqlite" || instance.database_path.is_empty() {
        return Err(AppError::Validation(
            "数据库实例不是本地 SQLite 目录".into(),
        ));
    }
    let dir = Path::new(&instance.database_path);
    if !dir.is_absolute()
        || dir
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(AppError::Validation("SQLite 目录路径无效".into()));
    }
    if dir.is_symlink() {
        return Err(AppError::Validation("SQLite 目录不能是符号链接".into()));
    }
    ensure_dir(dir, 0o750)?;
    let canonical_dir = dir.canonicalize()?;
    let timestamp = now_unix();
    let mut installed = Vec::new();
    let result = (|| -> Result<(), AppError> {
        for (entry_name, original) in &manifest.sqlite_files {
            if !backup::valid_name(entry_name) || !backup::valid_name(original) {
                return Err(AppError::Validation("SQLite 备份文件名无效".into()));
            }
            let source = staging.join(entry_name);
            let (_, hash) = hash_file(&source)?;
            let declared = manifest
                .entries
                .iter()
                .find(|e| &e.name == entry_name)
                .ok_or_else(|| AppError::Validation("SQLite 备份条目缺失".into()))?;
            if hash != declared.sha256 {
                return Err(AppError::Validation("SQLite 备份校验失败".into()));
            }
            let target = canonical_dir.join(original);
            if target.symlink_metadata().is_ok() && !target.symlink_metadata()?.is_file() {
                return Err(AppError::Validation("恢复目标不是普通文件".into()));
            }
            let temp = canonical_dir.join(format!(".{}.tmp-{}", original, random_hex(10)));
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            let mut input = backup_file(&source)?;
            io::copy(&mut input, &mut out)?;
            let previous = if target.try_exists()? {
                let saved = canonical_dir.join(format!(".{}.pre-restore-{}", original, timestamp));
                if saved.try_exists()? {
                    return Err(AppError::Validation("恢复前备份已存在".into()));
                }
                fs::rename(&target, &saved)?;
                Some(saved)
            } else {
                None
            };
            if let Err(err) = fs::rename(&temp, &target) {
                if let Some(saved) = previous {
                    let _ = fs::rename(saved, &target);
                }
                let _ = fs::remove_file(&temp);
                return Err(err.into());
            }
            installed.push(InstalledSqlite {
                path: target,
                previous,
            });
        }
        Ok(())
    })();
    if let Err(err) = result {
        for item in installed.into_iter().rev() {
            if let Some(previous) = item.previous {
                let _ = fs::rename(previous, &item.path);
            } else {
                let _ = fs::remove_file(&item.path);
            }
        }
        return Err(err);
    }
    Ok(())
}

async fn perform_restore(
    state: AppState,
    job: BackupJob,
    archive: PathBuf,
    restore_config: bool,
    paths: WebsitePaths,
) -> Result<RestoreResult, AppError> {
    let root = center_root(&state.config.storage.db_path)?;
    let staging = root.join(format!(".restore-{}", random_hex(12)));
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    let _guard = StagingGuard(staging.clone());

    let manifest = extract_archive(&archive, &staging)?;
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
            let existing = list_jobs(&conn)?;
            let active_system = existing
                .iter()
                .any(|row| row.kind == "system" && row.status == "completed");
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
            let bytes = fs::read(staging.join("website.json"))
                .map_err(|e| AppError::Validation(format!("站点配置缺失：{e}")))?;
            let site: Website = serde_json::from_slice(&bytes)
                .map_err(|_| AppError::Validation("无法解析站点配置".into()))?;
            let id = parse_id(job.target_id.clone())?;
            if site.id != id
                || site.name.is_empty()
                || site.name.contains(['/', '\\', '\0'])
                || site.name.contains("..")
            {
                return Err(AppError::Validation("站点备份与目标不匹配".into()));
            }
            let prev = load_website(&conn, id)?;
            if prev.is_some() {
                let snap = build_backup(
                    &state,
                    "website",
                    &job.target_id,
                    &rollback_name,
                    "恢复前自动快照",
                    None,
                )?;
                rollback_job_id = Some(snap.job.id);
                rollback_snapshot = Some(snap.job.filename);
            }
            upsert_website(&conn, &site)?;
            if let Err(err) = website::apply_site(&paths, &site) {
                match &prev {
                    Some(old) => {
                        let _ = upsert_website(&conn, old);
                    }
                    None => {
                        let _ = conn.execute("DELETE FROM websites WHERE id = ?1", [id]);
                    }
                }
                return Err(err);
            }
        }
        "database" => {
            let bytes = fs::read(staging.join("database.json"))
                .map_err(|e| AppError::Validation(format!("数据库实例配置缺失：{e}")))?;
            let instance: DbInstanceSnapshot = serde_json::from_slice(&bytes)
                .map_err(|_| AppError::Validation("无法解析数据库实例配置".into()))?;
            let id = parse_id(job.target_id.clone())?;
            if instance.id != id {
                return Err(AppError::Validation("数据库备份与目标不匹配".into()));
            }
            let prev = load_db_instance(&conn, id)?;
            if prev.is_some() {
                let snap = build_backup(
                    &state,
                    "database",
                    &job.target_id,
                    &rollback_name,
                    "恢复前自动快照",
                    None,
                )?;
                rollback_job_id = Some(snap.job.id);
                rollback_snapshot = Some(snap.job.filename);
            }
            upsert_db_instance(&conn, &instance)?;
            if let Err(err) = restore_sqlite_files(&staging, &instance, &manifest) {
                match &prev {
                    Some(old) => {
                        let _ = upsert_db_instance(&conn, old);
                    }
                    None => {
                        let _ = conn.execute("DELETE FROM database_instances WHERE id = ?1", [id]);
                    }
                }
                return Err(err);
            }
            if manifest.sqlite_files.is_empty() && prev.is_none() {
                rollback_snapshot = Some("无现有目标，无需回滚快照".into());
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
            let mut view = view_for(&state, job)?;
            view.download_url = format!("/api/v1/backups/{}", view.job.id);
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
        let manifest = archive_manifest(&path)?;
        let (_, sha256) = hash_file(&path)?;
        let mut view = view_for(&state, job)?;
        view.download_url = format!("/api/v1/backups/{}", view.job.id);
        Ok(BackupDetail {
            view,
            sha256,
            entries: manifest.entries,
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
    view.download_url = format!("/api/v1/backups/{}", view.job.id);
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
    let (job, path, digest) = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let conn = open_conn(&state)?;
        let job = get_job(&conn, id)?.ok_or_else(not_found)?;
        if job.status != "completed" {
            return Err(invalid("backup_not_ready", "该备份尚未完成，无法恢复"));
        }
        let path = safe_archive_path(&state.config.storage.db_path, &job.filename)?;
        let (_, digest) = hash_file(&path)?;
        Ok((job, path, digest))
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
        perform_restore(worker_state, worker_job, path, restore_config, paths)
    })
    .await
    .map_err(|e| AppError::Internal(format!("restore backup: {e}")))?
    .await;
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
        let path = root.join(&job.filename);
        if path.symlink_metadata().is_ok() {
            let canonical = path.canonicalize().map_err(|_| not_found())?;
            if canonical != path || canonical.parent() != Some(root.as_path()) {
                return Err(not_found());
            }
            match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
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
        let (size, digest) = write_archive(&archive, &manifest, &entries).unwrap();
        assert!(size > 0 && digest.len() == 64);
        assert_eq!(archive_manifest(&archive).unwrap().entries.len(), 2);
        let staging = dir.join("out");
        let parsed = extract_archive(&archive, &staging).unwrap();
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
        assert!(extract_archive(&archive, &dir.join("bad")).is_err());
        let _ = fs::remove_dir_all(&dir);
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
            id: 7,
            name: "demo".into(),
            domains: vec!["demo.example".into()],
            kind: "static".into(),
            root_dir: "/srv/www/demo".into(),
            upstream: String::new(),
            listen_port: 80,
            ssl_cert: String::new(),
            ssl_key: String::new(),
            enabled: true,
            created_at: now_unix(),
            updated_at: now_unix(),
        };
        let conn = open_conn(&app.state).unwrap();
        upsert_website(&conn, &site).unwrap();
        let db_file = app.root.join("data/sqlite/app.db");
        ensure_dir(parent_dir(&db_file), 0o700).unwrap();
        fs::write(&db_file, b"sqlite-database-content").unwrap();
        let instance = DbInstanceSnapshot {
            id: 3,
            name: "local".into(),
            driver: "sqlite".into(),
            host: String::new(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database_path: app.root.join("data/sqlite").display().to_string(),
            created_at: now_unix(),
            updated_at: now_unix(),
        };
        upsert_db_instance(&conn, &instance).unwrap();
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
        upsert_website(&conn, &changed).unwrap();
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
            },
        )
        .await
        .unwrap();
        assert!(result.rollback_job_id.is_some());
        assert_eq!(
            load_website(&conn, 7).unwrap().unwrap().domains,
            vec!["demo.example"]
        );
        assert!(
            fs::read_to_string(app.root.join("nginx/zaook-demo.conf"))
                .unwrap()
                .contains("demo.example")
        );
        drop(conn);

        fs::write(&db_file, b"changed-database").unwrap();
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
        assert_eq!(fs::read(&db_file).unwrap(), b"sqlite-database-content");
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
