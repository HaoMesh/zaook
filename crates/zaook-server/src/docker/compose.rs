//! Compose 项目发现、路径白名单、编辑校验、差异对比与回滚。

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::extract::{Path as UrlPath, Query};
use axum::http::StatusCode;
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::resources::ContainerView;
use super::*;
use crate::api::json_body;
use crate::auth::{random_hex, sha256_hex};
use crate::error::AppError;
use crate::files::{Directory, StagedFile};

const COMPOSE_MAX_BYTES: u64 = 512 * 1024;
const SCAN_LIMIT: usize = 50;
const DIFF_LINE_LIMIT: usize = 4000;
const DIFF_OUTPUT_LIMIT: usize = 2000;
const DIFF_CONTEXT_LINES: usize = 3;
const SCAN_SKIP_DIRS: &[&str] = &["node_modules", "proc", "sys", "dev", "run", "lost+found"];
const COMPOSE_NAME_PRIORITY: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

static COMPOSE_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn data_dir(access: &DockerAccess) -> PathBuf {
    access
        .0
        .state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn backups_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("backups").join("docker")
}

/// Identifies the compose project directory so backups for different projects
/// sharing a filename (e.g. `docker-compose.yml`) never mix.
pub(super) fn backup_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    sha256_hex(&path_to_string(&canonical))
        .chars()
        .take(16)
        .collect()
}

// ---------------------------------------------------------------------------
// 路径白名单
// ---------------------------------------------------------------------------

pub(super) fn is_compose_filename(name: &str) -> bool {
    matches!(
        name,
        "compose.yml" | "compose.yaml" | "docker-compose.yml" | "docker-compose.yaml"
    )
}

pub(super) fn lexical_absolute_path(raw: &str) -> Result<&Path, AppError> {
    let path = Path::new(raw);
    if !path.is_absolute()
        || raw.contains('\0')
        || path.file_name().is_none()
        || path.components().any(|c| c == Component::ParentDir)
    {
        return Err(bad("compose_invalid_path"));
    }
    Ok(path)
}

pub(super) fn lexical_compose_path(raw: &str) -> Result<PathBuf, AppError> {
    let path = lexical_absolute_path(raw)?;
    if !path
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(is_compose_filename)
    {
        return Err(bad("compose_invalid_path"));
    }
    Ok(path.components().collect())
}

pub(super) fn resolve_compose_path(
    raw: &str,
    roots: &[PathBuf],
) -> Result<(PathBuf, fs::Metadata), AppError> {
    let path = lexical_compose_path(raw)?;
    let canonical = fs::canonicalize(&path).map_err(|_| bad("compose_invalid_path"))?;
    if !canonical
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(is_compose_filename)
    {
        return Err(bad("compose_invalid_path"));
    }
    let allowed = roots.iter().any(|root| {
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        canonical.starts_with(root)
    });
    if !allowed {
        return Err(bad("compose_invalid_path"));
    }
    let meta = fs::metadata(&canonical).map_err(|_| bad("compose_invalid_path"))?;
    if !meta.is_file() {
        return Err(bad("compose_invalid_path"));
    }
    if meta.len() > COMPOSE_MAX_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "compose_file_too_large",
        ));
    }
    Ok((canonical, meta))
}

pub(super) fn scan_roots() -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var("ZAOOK_COMPOSE_ROOTS") {
        let roots: Vec<PathBuf> = raw
            .split(':')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(PathBuf::from)
            .collect();
        if !roots.is_empty() {
            return roots;
        }
    }
    ["/root", "/opt", "/srv", "/home"]
        .iter()
        .map(PathBuf::from)
        .collect()
}

fn add_allowed_root(roots: &mut Vec<PathBuf>, path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    if let Ok(canonical) = fs::canonicalize(path)
        && canonical.is_dir()
        && !roots.contains(&canonical)
    {
        roots.push(canonical);
    }
}

async fn allowed_compose_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for root in scan_roots() {
        add_allowed_root(&mut roots, &root);
    }
    // 容器列表只用于扩展白名单；即使 ps 失败也至少保留扫描根目录。
    let containers = super::resources::containers_list()
        .await
        .unwrap_or_default();
    for container in containers {
        if let Some(workdir) = container.workdir.as_deref().filter(|s| !s.is_empty()) {
            add_allowed_root(&mut roots, Path::new(workdir));
        }
        for file in &container.config_files {
            if let Some(parent) = Path::new(file).parent() {
                add_allowed_root(&mut roots, parent);
            }
        }
    }
    roots
}

fn read_limited(path: &Path, meta: &fs::Metadata) -> Result<Vec<u8>, AppError> {
    if meta.len() > COMPOSE_MAX_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "compose_file_too_large",
        ));
    }
    let file = fs::File::open(path).map_err(|_| bad("compose_invalid_path"))?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    let mut limited = file.take(COMPOSE_MAX_BYTES + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|e| AppError::Internal(format!("read compose file: {e}")))?;
    if bytes.len() as u64 > COMPOSE_MAX_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "compose_file_too_large",
        ));
    }
    Ok(bytes)
}

fn decode_utf8(bytes: Vec<u8>) -> Result<String, AppError> {
    String::from_utf8(bytes).map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "compose_invalid_path",
            t!("docker.compose_not_utf8").to_string(),
        )
    })
}

fn load_compose(raw: &str, roots: &[PathBuf]) -> Result<(PathBuf, String, fs::Metadata), AppError> {
    let (path, meta) = resolve_compose_path(raw, roots)?;
    let bytes = read_limited(&path, &meta)?;
    let text = decode_utf8(bytes)?;
    Ok((path, text, meta))
}

// ---------------------------------------------------------------------------
// 读取接口
// ---------------------------------------------------------------------------

async fn check_compose_scope(
    access: &DockerAccess,
    raw_path: &str,
    action: &str,
) -> Result<(), AppError> {
    if access.0.role == "admin" {
        return Ok(());
    }
    let parent = Path::new(raw_path)
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str());
    let mut ids: Vec<&str> = vec![raw_path];
    if let Some(name) = parent {
        ids.push(name);
    }
    for id in ids {
        if crate::resource_scope::is_resource_allowed(
            &access.0.state.db,
            access.0.user_id,
            &access.0.role,
            "docker",
            id,
            action,
        )
        .await?
        {
            return Ok(());
        }
    }
    Err(crate::resource_scope::forbidden())
}

pub(super) async fn file(
    access: DockerAccess,
    Query(query): Query<HashMap<String, String>>,
) -> Reply {
    let raw = query.get("path").map(String::as_str).unwrap_or_default();
    lexical_compose_path(raw)?;
    check_compose_scope(&access, raw, "read").await?;
    let roots = allowed_compose_roots().await;
    let (path, content, meta) = load_compose(raw, &roots)?;
    ok(json!({
        "path": path_to_string(&path),
        "content": content,
        "sha256": sha256_hex(&content),
        "size": content.len(),
        "mtime": mtime_secs(&meta),
    }))
}

pub(super) async fn backups(
    access: DockerAccess,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<Items<BackupItem>> {
    let raw = query.get("path").map(String::as_str).unwrap_or_default();
    lexical_compose_path(raw)?;
    check_compose_scope(&access, raw, "read").await?;
    let roots = allowed_compose_roots().await;
    let (path, _meta) = resolve_compose_path(raw, &roots)?;
    let dir = backups_dir(&data_dir(&access));
    let items = list_backups(&dir, &path);
    ok(Items { items })
}

// ---------------------------------------------------------------------------
// 行级差异对比
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(super) struct DiffLine {
    pub(super) kind: &'static str,
    pub(super) old_line: Option<usize>,
    pub(super) new_line: Option<usize>,
    pub(super) text: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct DiffResult {
    pub(super) changed: bool,
    pub(super) added: usize,
    pub(super) removed: usize,
    pub(super) lines: Vec<DiffLine>,
}

fn text_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut parts: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        parts.pop();
    }
    parts
        .into_iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn lcs_row<T: PartialEq>(x: &[T], y: &[T]) -> Vec<u16> {
    let m = y.len();
    let mut prev = vec![0u16; m + 1];
    let mut cur = vec![0u16; m + 1];
    for xi in x {
        cur[0] = 0;
        for (j, yj) in y.iter().enumerate() {
            cur[j + 1] = if xi == yj {
                prev[j] + 1
            } else {
                prev[j + 1].max(cur[j])
            };
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev
}

fn lcs_row_rev<T: PartialEq>(x: &[T], y: &[T]) -> Vec<u16> {
    let m = y.len();
    let mut prev = vec![0u16; m + 1];
    let mut cur = vec![0u16; m + 1];
    for xi in x.iter().rev() {
        for j in (0..m).rev() {
            cur[j] = if xi == &y[j] {
                prev[j + 1] + 1
            } else {
                prev[j].max(cur[j + 1])
            };
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev
}

fn hirschberg<T: PartialEq>(
    a: &[T],
    a_start: usize,
    a_end: usize,
    b: &[T],
    b_start: usize,
    b_end: usize,
    out: &mut Vec<(usize, usize)>,
) {
    let n = a_end.saturating_sub(a_start);
    let m = b_end.saturating_sub(b_start);
    if n == 0 || m == 0 {
        return;
    }
    if n == 1 {
        for (j, item) in b.iter().enumerate().take(b_end).skip(b_start) {
            if a[a_start] == *item {
                out.push((a_start, j));
                break;
            }
        }
        return;
    }
    let a_mid = a_start + n / 2;
    let left = lcs_row(&a[a_start..a_mid], &b[b_start..b_end]);
    let right = lcs_row_rev(&a[a_mid..a_end], &b[b_start..b_end]);
    let mut best = 0usize;
    let mut split = 0usize;
    for j in 0..=m {
        let value = usize::from(left[j]) + usize::from(right[j]);
        if value > best {
            best = value;
            split = j;
        }
    }
    hirschberg(a, a_start, a_mid, b, b_start, b_start + split, out);
    hirschberg(a, a_mid, a_end, b, b_start + split, b_end, out);
}

fn lcs_matches<T: PartialEq>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    hirschberg(a, 0, a.len(), b, 0, b.len(), &mut out);
    out
}

fn build_script(
    old_lines: &[&str],
    new_lines: &[&str],
    matches: &[(usize, usize)],
) -> Vec<DiffLine> {
    let mut ops = Vec::new();
    let mut old_index = 0usize;
    let mut new_index = 0usize;
    for &(match_old, match_new) in matches {
        while old_index < match_old {
            ops.push(DiffLine {
                kind: "del",
                old_line: Some(old_index + 1),
                new_line: None,
                text: old_lines[old_index].to_string(),
            });
            old_index += 1;
        }
        while new_index < match_new {
            ops.push(DiffLine {
                kind: "add",
                old_line: None,
                new_line: Some(new_index + 1),
                text: new_lines[new_index].to_string(),
            });
            new_index += 1;
        }
        ops.push(DiffLine {
            kind: "ctx",
            old_line: Some(old_index + 1),
            new_line: Some(new_index + 1),
            text: old_lines[old_index].to_string(),
        });
        old_index += 1;
        new_index += 1;
    }
    while old_index < old_lines.len() {
        ops.push(DiffLine {
            kind: "del",
            old_line: Some(old_index + 1),
            new_line: None,
            text: old_lines[old_index].to_string(),
        });
        old_index += 1;
    }
    while new_index < new_lines.len() {
        ops.push(DiffLine {
            kind: "add",
            old_line: None,
            new_line: Some(new_index + 1),
            text: new_lines[new_index].to_string(),
        });
        new_index += 1;
    }
    ops
}

fn select_diff_lines(ops: Vec<DiffLine>, context: usize, limit: usize) -> Vec<DiffLine> {
    let mut keep = vec![false; ops.len()];
    for (index, op) in ops.iter().enumerate() {
        if op.kind != "ctx" {
            let start = index.saturating_sub(context);
            let end = (index + context + 1).min(ops.len());
            for flag in &mut keep[start..end] {
                *flag = true;
            }
        }
    }
    ops.into_iter()
        .zip(keep)
        .filter_map(|(op, keep)| keep.then_some(op))
        .take(limit)
        .collect()
}

pub(super) fn line_diff(old: &str, new: &str) -> DiffResult {
    if old == new {
        return DiffResult {
            changed: false,
            added: 0,
            removed: 0,
            lines: Vec::new(),
        };
    }
    let old_lines = text_lines(old);
    let new_lines = text_lines(new);
    if old_lines.len() > DIFF_LINE_LIMIT || new_lines.len() > DIFF_LINE_LIMIT {
        return DiffResult {
            changed: true,
            added: 0,
            removed: 0,
            lines: Vec::new(),
        };
    }
    let matches = lcs_matches(&old_lines, &new_lines);
    let ops = build_script(&old_lines, &new_lines, &matches);
    let added = ops.iter().filter(|op| op.kind == "add").count();
    let removed = ops.iter().filter(|op| op.kind == "del").count();
    let lines = select_diff_lines(ops, DIFF_CONTEXT_LINES, DIFF_OUTPUT_LIMIT);
    DiffResult {
        changed: true,
        added,
        removed,
        lines,
    }
}

#[derive(Deserialize)]
pub(super) struct ComposeDiffBody {
    pub(super) path: String,
    pub(super) content: String,
}

pub(super) async fn diff(access: DockerAccess, payload: Payload<ComposeDiffBody>) -> Reply {
    let body = json_body(payload)?;
    lexical_compose_path(&body.path)?;
    check_compose_scope(&access, &body.path, "read").await?;
    let roots = allowed_compose_roots().await;
    let (_path, old, _meta) = load_compose(&body.path, &roots)?;
    let result = line_diff(&old, &body.content);
    ok(json!({
        "changed": result.changed,
        "added": result.added,
        "removed": result.removed,
        "lines": result.lines,
    }))
}

// ---------------------------------------------------------------------------
// 备份命名与读写
// ---------------------------------------------------------------------------

pub(super) fn backup_file_name(prefix: &str, filename: &str, attempt: u32) -> String {
    if attempt == 0 {
        format!("{prefix}-{filename}")
    } else {
        format!("{prefix}-{filename}-{attempt}")
    }
}

pub(super) fn backup_matches(name: &str, target_filename: &str, key: &str) -> bool {
    if target_filename.is_empty() || key.is_empty() {
        return false;
    }
    let base = format!("-{key}-{target_filename}");
    let stem = match name.rsplit_once('-') {
        Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => name,
    };
    stem.ends_with(&base)
}

fn ensure_backups_dir(dir: &Path) -> Result<(), AppError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .or_else(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Ok(())
            } else {
                Err(e)
            }
        })
        .map_err(|e| AppError::Internal(format!("create docker backup dir: {e}")))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| AppError::Internal(format!("chmod docker backup dir: {e}")))?;
    Ok(())
}

pub(super) fn create_backup(
    dir: &Path,
    prefix: &str,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, AppError> {
    ensure_backups_dir(dir)?;
    let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    for attempt in 0..1000u32 {
        let name = backup_file_name(prefix, filename, attempt);
        let path = dir.join(&name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                let write_result = file.write_all(bytes).and_then(|_| file.sync_all());
                drop(file);
                if let Err(e) = write_result {
                    let _ = fs::remove_file(&path);
                    return Err(AppError::Internal(format!("write docker backup: {e}")));
                }
                if let Err(e) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
                    let _ = fs::remove_file(&path);
                    return Err(AppError::Internal(format!("chmod docker backup: {e}")));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(AppError::Internal(format!("create docker backup: {e}"))),
        }
    }
    Err(AppError::Internal(
        "create docker backup: too many collisions".into(),
    ))
}

pub(super) fn list_backups(dir: &Path, path: &Path) -> Vec<BackupItem> {
    let Some(target_filename) = path.file_name().and_then(OsStr::to_str) else {
        return Vec::new();
    };
    let key = backup_key(path);
    let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !backup_matches(&name, target_filename, &key) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        items.push(BackupItem {
            name,
            path: path_to_string(&entry.path()),
            size: meta.len(),
            mtime: mtime_secs(&meta),
        });
    }
    items.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| b.name.cmp(&a.name)));
    items
}

pub(super) fn validate_backup_file(
    raw: &str,
    backups: &Path,
    path: &Path,
) -> Result<(PathBuf, fs::Metadata), AppError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(bad("compose_invalid_path"));
    }
    let Ok(canon_dir) = fs::canonicalize(backups) else {
        return Err(error(StatusCode::NOT_FOUND, "compose_backup_not_found"));
    };
    // The UI submits the backup's filename from `list_backups`; accept either
    // that bare filename or a full path inside the backup directory.
    let candidate = if !raw.contains('/') && !raw.contains('\\') && raw != "." && raw != ".." {
        canon_dir.join(raw)
    } else {
        let path = Path::new(raw);
        for component in path.components() {
            if !matches!(
                component,
                Component::RootDir | Component::Normal(_) | Component::CurDir
            ) {
                return Err(bad("compose_invalid_path"));
            }
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            return Err(bad("compose_invalid_path"));
        };
        let Some(parent) = path.parent() else {
            return Err(bad("compose_invalid_path"));
        };
        let Ok(canon_parent) = fs::canonicalize(parent) else {
            return Err(bad("compose_invalid_path"));
        };
        if canon_parent != canon_dir {
            return Err(bad("compose_invalid_path"));
        }
        canon_parent.join(name)
    };
    let meta = match fs::symlink_metadata(&candidate) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(error(StatusCode::NOT_FOUND, "compose_backup_not_found"));
        }
        Err(_) => return Err(bad("compose_invalid_path")),
    };
    if !meta.is_file() || meta.len() > COMPOSE_MAX_BYTES {
        return Err(bad("compose_invalid_path"));
    }
    let name = candidate
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    let target_filename = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    if !backup_matches(name, target_filename, &backup_key(path)) {
        return Err(error(StatusCode::NOT_FOUND, "compose_backup_not_found"));
    }
    Ok((candidate, meta))
}

// ---------------------------------------------------------------------------
// 写入与回滚
// ---------------------------------------------------------------------------

fn preserved_mode(meta: &fs::Metadata) -> u32 {
    let mode = meta.permissions().mode() & 0o7777;
    if mode & 0o777 == 0 { 0o644 } else { mode }
}

fn write_temp(dir: &Path, content: &str) -> Result<PathBuf, AppError> {
    for _ in 0..8 {
        let path = dir.join(format!(".zaook-compose-{}.tmp", random_hex(8)));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                let write_result = file
                    .write_all(content.as_bytes())
                    .and_then(|_| file.sync_all());
                drop(file);
                if let Err(e) = write_result {
                    let _ = fs::remove_file(&path);
                    return Err(AppError::Internal(format!("write compose temp: {e}")));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(AppError::Internal(format!("create compose temp: {e}"))),
        }
    }
    Err(AppError::Internal(
        "create compose temp: name collision".into(),
    ))
}

fn replace_file(tmp: &Path, target: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(tmp, target)
}

async fn compose_validate(bin: &OsStr, tmp: &Path, dir: &Path) -> Result<(), AppError> {
    if run(
        command_with(bin, &["compose", "version"]),
        QUERY,
        Failure::Command,
    )
    .await
    .is_err()
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "compose_validate_failed",
            t!("docker.compose_plugin_missing").to_string(),
        ));
    }
    let tmp = path_to_string(tmp);
    let dir = path_to_string(dir);
    let args = [
        "compose",
        "-f",
        tmp.as_str(),
        "--project-directory",
        dir.as_str(),
        "config",
        "-q",
    ];
    run(command_with(bin, &args), ACTION, Failure::Validate)
        .await
        .map(|_| ())
}

#[derive(Deserialize)]
pub(super) struct ComposeCreateBody {
    name: String,
    dir: String,
    content: String,
}

pub(super) fn check_project_name(name: &str) -> Result<(), AppError> {
    if name.len() <= 63
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        Ok(())
    } else {
        Err(bad("docker_invalid_name"))
    }
}

pub(super) fn check_create_content(content: &str) -> Result<(), AppError> {
    if content.len() as u64 > COMPOSE_MAX_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "compose_file_too_large",
        ));
    }
    if content.trim().is_empty() {
        return Err(Failure::Validate.error(&t!("docker.compose_content_empty")));
    }
    if content.contains('\0') {
        return Err(Failure::Validate.error(&t!("docker.compose_content_invalid")));
    }
    Ok(())
}

// 从最近的已存在祖先开始，固定白名单内的目录句柄。悬空链接不能当作缺失目录。
fn create_base<'a>(dir: &'a Path, roots: &[PathBuf]) -> Result<(Directory, &'a Path), AppError> {
    let invalid = |_| bad("compose_invalid_path");
    for base in dir.ancestors() {
        match fs::symlink_metadata(base) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(bad("compose_invalid_path")),
            Ok(_) => {}
        }
        let canonical = fs::canonicalize(base).map_err(invalid)?;
        let handle = Directory::open(&canonical).map_err(invalid)?;
        let resolved = fs::canonicalize(handle.path()).map_err(invalid)?;
        let missing = dir.strip_prefix(base).expect("ancestor");
        if (missing.as_os_str().is_empty() && resolved == Path::new("/"))
            || !roots.iter().any(|root| resolved.starts_with(root))
        {
            return Err(bad("compose_invalid_path"));
        }
        return Ok((handle, missing));
    }
    Err(bad("compose_invalid_path"))
}

const CREATE_FILE: &str = "compose.yaml";

pub(super) async fn create_project(
    bin: &OsStr,
    dir: &Path,
    roots: &[PathBuf],
    content: &str,
) -> Result<(), AppError> {
    let (mut handle, missing) = create_base(dir, roots)?;
    let mut created = Vec::new();
    let result = async {
        for part in missing {
            let child = handle.child(part);
            fs::DirBuilder::new().mode(0o755).create(&child)?;
            let next = Directory::open(&child).map_err(|_| bad("compose_invalid_path"))?;
            // 保留父目录句柄，失败时只尝试删除自己新建的空目录。
            created.push((handle, child));
            handle = next;
            fs::set_permissions(handle.path(), fs::Permissions::from_mode(0o755))?;
        }

        let target = OsStr::new(CREATE_FILE);
        if fs::symlink_metadata(handle.child(target)).is_ok() {
            return Err(error(StatusCode::CONFLICT, "compose_exists"));
        }
        if fs::read_dir(handle.path())?.next().is_some() {
            return Err(bad("dir_not_empty"));
        }

        let temp = format!(".zaook-compose-create-{}.tmp", random_hex(8));
        let (staged, mut file) = StagedFile::new(handle, &temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        compose_validate(bin, &dir.join(temp), dir).await?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        staged.commit(target, false).map_err(|err| {
            if err.code() == "target_exists" {
                error(StatusCode::CONFLICT, "compose_exists")
            } else {
                err
            }
        })
    }
    .await;
    if result.is_err() {
        for (_parent, path) in created.into_iter().rev() {
            let _ = fs::remove_dir(path);
        }
    }
    result
}

pub(super) async fn create(access: DockerAccess, payload: Payload<ComposeCreateBody>) -> Reply {
    if let Err(err) = &payload
        && err.status() == StatusCode::PAYLOAD_TOO_LARGE
    {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "compose_file_too_large",
        ));
    }
    let body = json_body(payload)?;
    check_project_name(&body.name)?;
    if access.0.role != "admin"
        && !crate::resource_scope::is_resource_allowed(
            &access.0.state.db,
            access.0.user_id,
            &access.0.role,
            "docker",
            &body.name,
            "manage",
        )
        .await?
    {
        return Err(crate::resource_scope::forbidden());
    }
    let dir = lexical_absolute_path(&body.dir)?;
    check_create_content(&body.content)?;
    let data = json!({
        "name": body.name,
        "dir": body.dir,
        "path": dir.join(CREATE_FILE),
        "sha256": sha256_hex(&body.content),
    });
    access
        .change(
            "docker.compose.create".into(),
            body.name,
            data.clone(),
            async move {
                let _guard = COMPOSE_WRITE_LOCK.lock().await;
                let roots = allowed_compose_roots().await;
                create_project(&binary(), Path::new(&body.dir), &roots, &body.content).await?;
                Ok(data)
            },
        )
        .await
}

#[derive(Deserialize)]
pub(super) struct ComposeSaveBody {
    pub(super) path: String,
    pub(super) content: String,
    pub(super) expected_sha256: String,
}

async fn perform_save(
    access: &DockerAccess,
    body: ComposeSaveBody,
) -> Result<(Value, Value), AppError> {
    lexical_compose_path(&body.path)?;
    if body.content.len() as u64 > COMPOSE_MAX_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "compose_file_too_large",
        ));
    }
    if body.content.contains('\0') {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "compose_invalid_content",
            t!("docker.compose_content_invalid").to_string(),
        ));
    }
    let _guard = COMPOSE_WRITE_LOCK.lock().await;
    let roots = allowed_compose_roots().await;
    let (path, meta) = resolve_compose_path(&body.path, &roots)?;
    let old_bytes = read_limited(&path, &meta)?;
    let old_text = decode_utf8(old_bytes)?;
    let old_sha = sha256_hex(&old_text);
    if !old_sha.eq_ignore_ascii_case(body.expected_sha256.trim()) {
        return Err(error(StatusCode::CONFLICT, "sha256_conflict"));
    }
    let dir = path
        .parent()
        .ok_or_else(|| bad("compose_invalid_path"))?
        .to_path_buf();
    let tmp = write_temp(&dir, &body.content)?;
    if let Err(err) = compose_validate(&binary(), &tmp, &dir).await {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let filename = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("compose.yml")
        .to_string();
    let key = backup_key(&path);
    let prefix = format!("{}-{key}", unix_secs());
    let backup_root = backups_dir(&data_dir(access));
    let backup = match create_backup(&backup_root, &prefix, &filename, old_text.as_bytes()) {
        Ok(backup) => backup,
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    };
    let mode = preserved_mode(&meta);
    if let Err(e) = replace_file(&tmp, &path, mode) {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Internal(format!("replace compose file: {e}")));
    }
    let new_text = fs::read_to_string(&path)
        .map_err(|e| AppError::Internal(format!("read saved compose file: {e}")))?;
    let new_sha = sha256_hex(&new_text);
    let delta = line_diff(&old_text, &new_text);
    let path_str = path_to_string(&path);
    let backup_str = path_to_string(&backup);
    let size = body.content.len();
    let data = json!({
        "path": path_str,
        "sha256": new_sha,
        "backup": backup_str.clone(),
        "added": delta.added,
        "removed": delta.removed,
    });
    let detail = json!({
        "backup": backup_str,
        "added": delta.added,
        "removed": delta.removed,
        "size": size,
    });
    Ok((data, detail))
}

pub(super) async fn save(access: DockerAccess, payload: Payload<ComposeSaveBody>) -> Reply {
    let body = json_body(payload)?;
    check_compose_scope(&access, &body.path, "manage").await?;
    let started = Instant::now();
    let fallback = body.path.clone();
    let result = perform_save(&access, body).await;
    let (result, detail) = match result {
        Ok((data, detail)) => (Ok(data), detail),
        Err(err) => (Err(err), json!({})),
    };
    let target = match &result {
        Ok(data) => data
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or(&fallback)
            .to_string(),
        Err(_) => fallback.clone(),
    };
    let data = access
        .0
        .audited("docker.compose.write", &target, detail, started, result)
        .await?;
    ok(data)
}

#[derive(Deserialize)]
pub(super) struct ComposeRollbackBody {
    pub(super) path: String,
    pub(super) backup: String,
}

async fn perform_rollback(
    access: &DockerAccess,
    body: ComposeRollbackBody,
) -> Result<(Value, Value), AppError> {
    lexical_compose_path(&body.path)?;
    let _guard = COMPOSE_WRITE_LOCK.lock().await;
    let roots = allowed_compose_roots().await;
    let (path, meta) = resolve_compose_path(&body.path, &roots)?;
    let backup_root = backups_dir(&data_dir(access));
    let (backup_path, backup_meta) = validate_backup_file(&body.backup, &backup_root, &path)?;
    let backup_bytes = read_limited(&backup_path, &backup_meta)?;
    let backup_text = decode_utf8(backup_bytes)?;
    let dir = path
        .parent()
        .ok_or_else(|| bad("compose_invalid_path"))?
        .to_path_buf();
    let tmp = write_temp(&dir, &backup_text)?;
    if let Err(err) = compose_validate(&binary(), &tmp, &dir).await {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let current_bytes =
        fs::read(&path).map_err(|e| AppError::Internal(format!("read compose file: {e}")))?;
    let filename = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("compose.yml")
        .to_string();
    let key = backup_key(&path);
    let prefix = format!("{}-pre-rollback-{key}", unix_secs());
    let pre_backup = match create_backup(&backup_root, &prefix, &filename, &current_bytes) {
        Ok(backup) => backup,
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    };
    let mode = preserved_mode(&meta);
    if let Err(e) = replace_file(&tmp, &path, mode) {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Internal(format!("replace compose file: {e}")));
    }
    let new_text = fs::read_to_string(&path)
        .map_err(|e| AppError::Internal(format!("read restored compose file: {e}")))?;
    let new_sha = sha256_hex(&new_text);
    let path_str = path_to_string(&path);
    let restored_from = path_to_string(&backup_path);
    let pre_str = path_to_string(&pre_backup);
    let data = json!({
        "path": path_str,
        "sha256": new_sha,
        "restored_from": restored_from.clone(),
        "pre_rollback_backup": pre_str.clone(),
    });
    let detail = json!({
        "backup": restored_from,
        "pre_rollback_backup": pre_str,
    });
    Ok((data, detail))
}

pub(super) async fn rollback(access: DockerAccess, payload: Payload<ComposeRollbackBody>) -> Reply {
    let body = json_body(payload)?;
    check_compose_scope(&access, &body.path, "manage").await?;
    let started = Instant::now();
    let fallback = body.path.clone();
    let result = perform_rollback(&access, body).await;
    let (result, detail) = match result {
        Ok((data, detail)) => (Ok(data), detail),
        Err(err) => (Err(err), json!({})),
    };
    let target = match &result {
        Ok(data) => data
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or(&fallback)
            .to_string(),
        Err(_) => fallback.clone(),
    };
    let data = access
        .0
        .audited("docker.compose.rollback", &target, detail, started, result)
        .await?;
    ok(data)
}

// ---------------------------------------------------------------------------
// 项目发现
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub(super) struct ComposeContainer {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) state: String,
    pub(super) service: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ComposeProject {
    pub(super) name: String,
    pub(super) working_dir: String,
    pub(super) config_files: Vec<String>,
    pub(super) status: String,
    pub(super) services: Vec<String>,
    pub(super) containers: Vec<ComposeContainer>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct BackupItem {
    pub(super) name: String,
    pub(super) path: String,
    pub(super) size: u64,
    pub(super) mtime: i64,
}

pub(super) fn scan_compose_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        if found.len() >= SCAN_LIMIT {
            break;
        }
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if !root.is_dir() {
            continue;
        }
        walk_compose_dir(&root, 0, &mut found, &mut seen);
    }
    found.truncate(SCAN_LIMIT);
    found
}

fn walk_compose_dir(
    dir: &Path,
    depth: usize,
    found: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
) {
    if found.len() >= SCAN_LIMIT || depth > 3 {
        return;
    }
    if !seen.insert(dir.to_path_buf()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<String> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if file_type.is_file() {
            if is_compose_filename(&name) {
                files.push(name);
            }
        } else if file_type.is_dir() && depth < 3 && !SCAN_SKIP_DIRS.contains(&name.as_str()) {
            subdirs.push(entry.path());
        }
    }
    if let Some(name) = COMPOSE_NAME_PRIORITY
        .iter()
        .find(|candidate| files.iter().any(|file| file == *candidate))
    {
        found.push(dir.join(name));
        if found.len() >= SCAN_LIMIT {
            return;
        }
    }
    subdirs.sort();
    for subdir in subdirs {
        walk_compose_dir(&subdir, depth + 1, found, seen);
        if found.len() >= SCAN_LIMIT {
            break;
        }
    }
}

pub(super) fn normalize_project_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '_' || lower == '-' {
            out.push(lower);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c: char| c == '-' || c == '_');
    if trimmed.is_empty() {
        "compose".to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_project_name(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let mut index = 2u32;
    loop {
        let candidate = format!("{base}-{index}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        index += 1;
    }
}

fn status_rank(status: &str) -> u8 {
    match status {
        "running" => 0,
        "partial" => 1,
        _ => 2,
    }
}

#[derive(Default)]
struct ProjectAcc {
    working_dir: Option<String>,
    config_files: Vec<String>,
    services: BTreeSet<String>,
    containers: Vec<ComposeContainer>,
}

pub(super) fn build_projects(
    containers: &[ContainerView],
    scanned: &[PathBuf],
) -> Vec<ComposeProject> {
    let mut groups: BTreeMap<String, ProjectAcc> = BTreeMap::new();
    for container in containers {
        let Some(project) = container.project.as_deref().filter(|name| !name.is_empty()) else {
            continue;
        };
        let acc = groups.entry(project.to_string()).or_default();
        if acc.working_dir.is_none()
            && let Some(workdir) = container.workdir.as_deref().filter(|s| !s.is_empty())
        {
            acc.working_dir = Some(workdir.to_string());
        }
        for file in &container.config_files {
            if !acc.config_files.contains(file) {
                acc.config_files.push(file.clone());
            }
        }
        if let Some(service) = container.service.as_deref().filter(|s| !s.is_empty()) {
            acc.services.insert(service.to_string());
        }
        acc.containers.push(ComposeContainer {
            id: short_id(&container.id),
            name: container.name.clone(),
            state: container.state.clone(),
            service: container.service.clone().unwrap_or_default(),
        });
    }

    let mut known_dirs: HashSet<PathBuf> = HashSet::new();
    let mut projects = Vec::new();
    for (name, mut acc) in groups {
        let mut working_dir = acc.working_dir.take().unwrap_or_default();
        if working_dir.is_empty()
            && let Some(parent) = acc
                .config_files
                .first()
                .and_then(|file| Path::new(file).parent())
        {
            working_dir = path_to_string(parent);
        }
        if !working_dir.is_empty() {
            known_dirs.insert(PathBuf::from(&working_dir));
            if let Ok(canonical) = fs::canonicalize(&working_dir) {
                known_dirs.insert(canonical);
            }
        }
        acc.containers
            .sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        let running = acc
            .containers
            .iter()
            .filter(|container| container.state == "running")
            .count();
        let status = if !acc.containers.is_empty() && running == acc.containers.len() {
            "running"
        } else if running > 0 {
            "partial"
        } else {
            "stopped"
        };
        projects.push(ComposeProject {
            name,
            working_dir,
            config_files: acc.config_files,
            status: status.to_string(),
            services: acc.services.into_iter().collect(),
            containers: acc.containers,
        });
    }

    let mut used_names: HashSet<String> = projects.iter().map(|p| p.name.clone()).collect();
    let mut scanned_dirs: HashSet<PathBuf> = HashSet::new();
    for file in scanned {
        let Some(dir) = file.parent() else {
            continue;
        };
        let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if !scanned_dirs.insert(canonical_dir.clone()) {
            continue;
        }
        if known_dirs.contains(&canonical_dir) || known_dirs.contains(dir) {
            continue;
        }
        let raw_name = canonical_dir
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("compose");
        let base = normalize_project_name(raw_name);
        let name = unique_project_name(&base, &mut used_names);
        let file_path = canonical_dir.join(file.file_name().unwrap_or_default());
        known_dirs.insert(canonical_dir.clone());
        projects.push(ComposeProject {
            name,
            working_dir: path_to_string(&canonical_dir),
            config_files: vec![path_to_string(&file_path)],
            status: "stopped".to_string(),
            services: Vec::new(),
            containers: Vec::new(),
        });
    }

    projects.sort_by(|a, b| {
        status_rank(&a.status)
            .cmp(&status_rank(&b.status))
            .then_with(|| a.name.cmp(&b.name))
    });
    projects
}

pub(super) async fn project_list() -> Result<Vec<ComposeProject>, AppError> {
    let containers = super::resources::containers_list().await?;
    tokio::task::spawn_blocking(move || {
        let roots = scan_roots();
        let files = scan_compose_files(&roots);
        build_projects(&containers, &files)
    })
    .await
    .map_err(|e| AppError::Internal(format!("compose project scan: {e}")))
}

pub(super) async fn list(access: DockerAccess) -> Reply<Items<ComposeProject>> {
    let mut items = project_list().await?;
    if access.0.role != "admin" {
        let mut kept = Vec::with_capacity(items.len());
        for item in items {
            if super::resources::docker_allowed(&access, &[&item.name, &item.working_dir]).await? {
                kept.push(item);
            }
        }
        items = kept;
    }
    ok(Items { items })
}

// ---------------------------------------------------------------------------
// 项目动作
// ---------------------------------------------------------------------------

const COMPOSE_ACTIONS: [&str; 6] = ["up", "down", "restart", "stop", "start", "pull"];

pub(super) async fn action(
    access: DockerAccess,
    UrlPath(project): UrlPath<String>,
    payload: Payload<Action>,
) -> Reply {
    let body = json_body(payload)?;
    check_id(&project)?;
    let action = body.action.trim().to_ascii_lowercase();
    if !COMPOSE_ACTIONS.contains(&action.as_str()) {
        return Err(bad("invalid_action"));
    }
    let projects = project_list().await?;
    let Some(project_info) = projects.into_iter().find(|item| item.name == project) else {
        return Err(error(StatusCode::NOT_FOUND, "compose_project_not_found"));
    };
    if project_info.config_files.is_empty() {
        return Err(bad("compose_no_config"));
    }
    let confirmed = body.confirm;
    let detail = json!({
        "action": action.clone(),
        "config_files": project_info.config_files.clone(),
    });
    let audit_action = format!("docker.compose.{action}");
    let working_dir = project_info.working_dir;
    let config_files = project_info.config_files;
    access
        .change(audit_action, project.clone(), detail, async move {
            if action == "down" {
                confirm(confirmed)?;
            }
            let out_action = action.clone();
            let out_project = project.clone();
            let mut args: Vec<String> = vec!["compose".into(), "-p".into(), project];
            for file in &config_files {
                args.push("-f".into());
                args.push(file.clone());
            }
            if !working_dir.is_empty() {
                args.push("--project-directory".into());
                args.push(working_dir.clone());
            }
            args.push(action);
            if out_action == "up" {
                args.push("-d".into());
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let mut cmd = command(&refs);
            if !working_dir.is_empty() && Path::new(&working_dir).is_dir() {
                cmd.current_dir(&working_dir);
            }
            let out = run(cmd, ACTION, Failure::Command).await?;
            Ok(json!({
                "project": out_project,
                "action": out_action,
                "message": out.message(),
            }))
        })
        .await
}
