//! 文件管理。同步文件操作由接口层放在阻塞线程中运行，不执行 shell 命令。
use std::{
    collections::HashSet,
    ffi::{CString, OsStr},
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::http::StatusCode;
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    auth::{random_hex, sha256_hex},
    error::AppError,
};

mod batch_rename;
mod extract;
mod find;
mod preview;
mod upload;
pub use batch_rename::{BatchRenameBody, BatchRenamed, batch_rename};
pub use extract::{ExtractBody, Extracted, extract};
pub use find::{FindQuery, FindResult, find};
pub use preview::preview;
pub use upload::{UPLOAD_LIMIT, UploadQuery, Uploaded, upload};

const TEXT_LIMIT: u64 = 2 * 1024 * 1024;

fn error(status: StatusCode, code: &'static str) -> AppError {
    AppError::localized(status, "files", code)
}

fn bad(code: &'static str) -> AppError {
    error(StatusCode::BAD_REQUEST, code)
}

fn io_error(e: io::Error) -> AppError {
    match e.kind() {
        io::ErrorKind::NotFound => error(StatusCode::NOT_FOUND, "file_not_found"),
        io::ErrorKind::AlreadyExists => error(StatusCode::CONFLICT, "target_exists"),
        io::ErrorKind::PermissionDenied => error(StatusCode::FORBIDDEN, "permission_denied"),
        io::ErrorKind::NotADirectory => bad("not_directory"),
        io::ErrorKind::IsADirectory => bad("is_directory"),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "file_io_error"),
    }
}

fn confirm(confirmed: bool) -> Result<(), AppError> {
    if !confirmed {
        return Err(bad("confirm_required"));
    }
    Ok(())
}

fn checked_path(raw: &str) -> Result<PathBuf, AppError> {
    if !raw.starts_with('/') || raw.contains('\0') {
        return Err(bad("invalid_path"));
    }
    // 去掉重复分隔符和末尾斜杠，防止 lstat("link/") 跟随链接。
    // 保留 .. 让内核解析中间的符号链接；新目标不要求已存在。
    let path: PathBuf = Path::new(raw).components().collect();
    crate::diskscan::guard_file_path(&path, false)?;
    Ok(path)
}

fn basename(path: &Path) -> Result<&OsStr, AppError> {
    path.file_name().ok_or_else(|| bad("invalid_path"))
}

fn lstat(path: &Path) -> Result<Option<Metadata>, AppError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(e)),
    }
}

fn kind(meta: &Metadata) -> &'static str {
    if meta.is_file() {
        "file"
    } else if meta.is_dir() {
        "dir"
    } else if meta.is_symlink() {
        "symlink"
    } else {
        "other"
    }
}

fn mtime_ms(meta: &Metadata) -> i64 {
    meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000
}

#[derive(Debug, Serialize)]
pub struct Entry {
    name: String,
    path: String,
    kind: &'static str,
    size: u64,
    blocks_bytes: u64,
    mtime_ms: i64,
    mode: String,
    uid: u32,
    gid: u32,
    is_hidden: bool,
    symlink_target: Option<String>,
}

fn entry(path: PathBuf, meta: &Metadata) -> Result<Entry, AppError> {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let symlink_target = if meta.is_symlink() {
        Some(
            fs::read_link(&path)
                .map_err(io_error)?
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    };
    Ok(Entry {
        is_hidden: name.starts_with('.'),
        name,
        path: path
            .into_os_string()
            .into_string()
            .map_err(|_| bad("invalid_path"))?,
        kind: kind(meta),
        size: meta.size(),
        blocks_bytes: meta.blocks() * 512,
        mtime_ms: mtime_ms(meta),
        mode: format!("{:04o}", meta.mode() & 0o7777),
        uid: meta.uid(),
        gid: meta.gid(),
        symlink_target,
    })
}

pub fn stat(raw: &str) -> Result<Entry, AppError> {
    let path = checked_path(raw)?;
    let meta = fs::symlink_metadata(&path).map_err(io_error)?;
    entry(path, &meta)
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct ListQuery {
    pub path: String,
    page: usize,
    page_size: usize,
    sort: String,
    order: String,
    q: String,
    ext: String,
    show_hidden: Option<String>,
}

impl Default for ListQuery {
    fn default() -> Self {
        Self {
            path: "/".into(),
            page: 1,
            page_size: 80,
            sort: "name".into(),
            order: "asc".into(),
            q: String::new(),
            ext: String::new(),
            show_hidden: None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct FileList {
    path: PathBuf,
    page: usize,
    page_size: usize,
    total: usize,
    entries: Vec<Entry>,
}

impl ListQuery {
    fn filter(&self) -> impl Fn(&str, bool) -> bool {
        let needle = self.q.to_lowercase();
        move |name, is_dir| {
            (needle.is_empty() || name.to_lowercase().contains(&needle))
                && (is_dir
                    || self.ext.is_empty()
                    || Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case(OsStr::new(&self.ext))))
        }
    }

    fn paginate(&self, path: PathBuf, mut entries: Vec<Entry>) -> FileList {
        entries.sort_unstable_by(|a, b| {
            let order = match self.sort.as_str() {
                "size" => a.size.cmp(&b.size),
                "mtime" => a.mtime_ms.cmp(&b.mtime_ms),
                _ => a
                    .name
                    .chars()
                    .flat_map(char::to_lowercase)
                    .cmp(b.name.chars().flat_map(char::to_lowercase)),
            }
            .then_with(|| a.name.cmp(&b.name));
            if self.order == "desc" {
                order.reverse()
            } else {
                order
            }
        });
        let page = self.page.max(1);
        let page_size = self.page_size.clamp(1, 200);
        let total = entries.len();
        let offset = (page - 1).saturating_mul(page_size);
        let entries = entries.into_iter().skip(offset).take(page_size).collect();
        FileList {
            path,
            page,
            page_size,
            total,
            entries,
        }
    }
}

pub fn list(query: ListQuery) -> Result<FileList, AppError> {
    let path = checked_path(&query.path)?;
    if !matches!(query.sort.as_str(), "name" | "size" | "mtime")
        || !matches!(query.order.as_str(), "asc" | "desc")
    {
        return Err(bad("invalid_sort"));
    }
    if !fs::symlink_metadata(&path).map_err(io_error)?.is_dir() {
        return Err(bad("not_directory"));
    }
    let matches = query.filter();
    let show_hidden = !matches!(query.show_hidden.as_deref(), Some("0" | "false"));
    let mut entries = Vec::new();
    for child in fs::read_dir(&path).map_err(io_error)? {
        let child = child.map_err(io_error)?.path();
        // 目录枚举期间文件可能已消失。不可逆的非 UTF-8 名称不能作为操作路径返回。
        let Some(name) = child.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if crate::diskscan::is_vault(&child) || (!show_hidden && name.starts_with('.')) {
            continue;
        }
        let Some(meta) = lstat(&child)? else { continue };
        if matches(name, meta.is_dir()) {
            match entry(child, &meta) {
                Ok(item) => entries.push(item),
                Err(e) if e.code() == "file_not_found" => continue,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(query.paginate(path, entries))
}

fn regular(meta: &Metadata) -> Result<(), AppError> {
    if meta.is_dir() {
        return Err(bad("is_directory"));
    }
    if !meta.is_file() {
        return Err(bad("not_regular_file"));
    }
    Ok(())
}

// 即使在 lstat 和 open 之间路径被替换，也不跟随软链或阻塞在 FIFO 上。
fn open_file(path: &Path) -> Result<(File, Metadata), AppError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(io_error)?;
    // 文件预览、下载及归档均在打开后按实际路径拒绝读取面板 TLS 私钥，
    // 包括经上层软链接访问的文件；根 CA 的公开证书仍可下载。
    let actual = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(io_error)?;
    crate::diskscan::guard_file_path(&actual, false)?;
    if actual
        .components()
        .any(|part| part.as_os_str() == crate::certificate::PRIVATE_DIR)
        && actual
            .file_name()
            .is_some_and(|n| n == "key.pem" || n == "ca.key")
    {
        return Err(error(StatusCode::FORBIDDEN, "permission_denied"));
    }
    let meta = file.metadata().map_err(io_error)?;
    regular(&meta)?;
    Ok((file, meta))
}

#[derive(Debug, Serialize)]
pub struct TextFile {
    path: PathBuf,
    content: String,
    sha256: String,
    size: u64,
    mtime_ms: i64,
}

pub fn read(raw: &str) -> Result<TextFile, AppError> {
    let path = checked_path(raw)?;
    regular(&fs::symlink_metadata(&path).map_err(io_error)?)?;
    let (file, meta) = open_file(&path)?;
    let too_large = || error(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large");
    if meta.size() > TEXT_LIMIT {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(meta.size() as usize);
    file.take(TEXT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    let size = bytes.len() as u64;
    if size > TEXT_LIMIT {
        return Err(too_large());
    }
    let content = String::from_utf8(bytes)
        .map_err(|_| error(StatusCode::UNPROCESSABLE_ENTITY, "file_not_text"))?;
    Ok(TextFile {
        path,
        sha256: sha256_hex(&content),
        content,
        size,
        mtime_ms: mtime_ms(&meta),
    })
}

#[derive(Deserialize)]
pub struct WriteBody {
    pub path: String,
    content: String,
    base_sha256: Option<String>,
    #[serde(default)]
    confirm: bool,
}

// 固定目录句柄，后续只拼接单个文件名，避免校验后重新解析可能被换成软链的父目录。
pub(crate) struct Directory(File);

impl Directory {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map(Self)
    }

    pub(crate) fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    pub(crate) fn child(&self, name: &OsStr) -> PathBuf {
        debug_assert_eq!(Path::new(name).file_name(), Some(name));
        self.path().join(name)
    }
}

// 只在独占创建成功后持有清理责任，包括上传 future 被取消的情况。
pub(crate) struct StagedFile {
    dir: Directory,
    path: PathBuf,
}

impl StagedFile {
    pub(crate) fn new(dir: Directory, name: &str) -> Result<(Self, File), AppError> {
        let path = dir.child(OsStr::new(name));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(io_error)?;
        Ok((Self { dir, path }, file))
    }

    pub(crate) fn commit(mut self, name: &OsStr, replace: bool) -> Result<(), AppError> {
        let target = self.dir.child(name);
        if replace {
            fs::rename(&self.path, target).map_err(io_error)?;
        } else {
            rename_new(&self.path, &target)?;
        }
        self.path.clear();
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

// 独占创建，失败时仅清理本次创建的文件。
fn create_new(
    path: &Path,
    write: impl FnOnce(&mut File) -> Result<(), AppError>,
) -> Result<(), AppError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(io_error)?;
    if let Err(e) = write(&mut file) {
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

fn backup(path: &Path, dir: &Path, base: Option<&str>) -> Result<PathBuf, AppError> {
    let (mut source, _) = open_file(path)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = basename(path)?.to_string_lossy();
    let prefix = format!("{ts}-");
    let suffix = ".bak";
    let max_name = 255 - prefix.len() - suffix.len();
    let end = name.floor_char_boundary(max_name);
    let target = dir.join(format!("{prefix}{}{suffix}", &name[..end]));
    fs::create_dir_all(dir).map_err(io_error)?;
    create_new(&target, |out| {
        if let Some(expected) = base {
            // 校验和备份使用相同的字节流，无需把整个旧文件载入内存。
            let mut sha = Sha256::new();
            let mut buf = [0; 64 * 1024];
            loop {
                let n = source.read(&mut buf).map_err(io_error)?;
                if n == 0 {
                    break;
                }
                sha.update(&buf[..n]);
                out.write_all(&buf[..n]).map_err(io_error)?;
            }
            if hex::encode(sha.finalize()) != expected {
                return Err(error(StatusCode::CONFLICT, "file_conflict"));
            }
        } else {
            io::copy(&mut source, out).map_err(io_error)?;
        }
        out.sync_all().map_err(io_error)
    })?;
    Ok(target)
}

pub fn write(body: WriteBody, data_dir: &Path) -> Result<Value, AppError> {
    confirm(body.confirm)?;
    let path = checked_path(&body.path)?;
    let name = basename(&path)?;
    // 避免两个面板请求同时通过相同的 base_sha256 校验。
    static WRITES: Mutex<()> = Mutex::new(());
    let _guard = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let parent = fs::canonicalize(path.parent().unwrap()).map_err(io_error)?;
    let dir = Directory::open(&parent).map_err(io_error)?;
    let target = dir.child(name);
    crate::diskscan::guard_file_path(&target, false)?;
    let original = lstat(&target)?;
    if let Some(meta) = &original {
        regular(meta)?;
    } else if body.base_sha256.is_some() {
        return Err(error(StatusCode::CONFLICT, "file_conflict"));
    }
    let tmp = format!(".zaook-{}", random_hex(16));
    let (staged, mut file) = StagedFile::new(dir, &tmp)?;
    file.write_all(body.content.as_bytes()).map_err(io_error)?;
    let permissions = match &original {
        Some(meta) => {
            std::os::unix::fs::fchown(&file, Some(meta.uid()), Some(meta.gid())).map_err(io_error)?;
            meta.permissions()
        }
        None => Permissions::from_mode(0o644),
    };
    file.set_permissions(permissions).map_err(io_error)?;
    file.sync_all().map_err(io_error)?;
    let backup_path = if let Some(old) = &original {
        let backup_path = backup(
            &target,
            &data_dir.join("backups/files"),
            body.base_sha256.as_deref(),
        )?;
        let commit = lstat(&target).and_then(|current| {
            if !current.is_some_and(|current| same_version(&current, old)) {
                return Err(error(StatusCode::CONFLICT, "file_conflict"));
            }
            staged.commit(name, true)
        });
        if let Err(err) = commit {
            let _ = fs::remove_file(backup_path);
            return Err(err);
        }
        Some(backup_path)
    } else {
        staged.commit(name, false)?;
        None
    };
    Ok(
        json!({"ok": true, "path": path, "sha256": sha256_hex(&body.content), "backup_path": backup_path}),
    )
}

pub fn new_file(raw: &str) -> Result<Value, AppError> {
    let path = checked_path(raw)?;
    if raw.ends_with('/') || raw.ends_with("/.") || path.file_name().is_none() {
        return Err(bad("invalid_name"));
    }
    // 由内核在同一次创建中检查父目录和目标，含悬空软链在内均不覆盖。
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&path)
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => error(StatusCode::NOT_FOUND, "parent_not_found"),
            _ if e.raw_os_error() == Some(libc::ENAMETOOLONG) => bad("invalid_name"),
            _ => io_error(e),
        })?;
    Ok(json!({"path": path, "size": 0}))
}

pub fn mkdir(raw: &str) -> Result<(), AppError> {
    fs::create_dir(checked_path(raw)?).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            error(StatusCode::NOT_FOUND, "parent_not_found")
        } else {
            io_error(e)
        }
    })
}

#[derive(Deserialize)]
pub struct RenameBody {
    pub from: String,
    pub to: String,
    #[serde(default)]
    confirm: bool,
}

pub(crate) fn c_path(path: &Path) -> Result<CString, AppError> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| bad("invalid_path"))
}

pub(crate) fn rename_new(from: &Path, to: &Path) -> Result<(), AppError> {
    let from = c_path(from)?;
    let to = c_path(to)?;
    // SAFETY: 两个 C 字符串在调用期间有效。内核在重命名的同时检查目标不存在。
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc != 0 {
        return Err(move_error(io::Error::last_os_error()));
    }
    Ok(())
}

pub fn rename(body: RenameBody) -> Result<(), AppError> {
    confirm(body.confirm)?;
    let from = checked_path(&body.from)?;
    crate::diskscan::guard_file_path(&from, true)?;
    let to = checked_path(&body.to)?;
    rename_new(&from, &to)
}

#[derive(Deserialize)]
pub struct ChmodBody {
    pub path: String,
    pub mode: String,
}

fn parse_mode(mode: &str) -> Result<u32, AppError> {
    if !(mode.len() == 3 || (mode.len() == 4 && mode.starts_with('0')))
        || !mode.bytes().all(|b| matches!(b, b'0'..=b'7'))
    {
        return Err(bad("invalid_mode"));
    }
    u32::from_str_radix(mode, 8).map_err(|_| bad("invalid_mode"))
}

pub fn chmod(body: ChmodBody) -> Result<(), AppError> {
    let path = checked_path(&body.path)?;
    let mode = parse_mode(&body.mode)?;
    if fs::symlink_metadata(&path).map_err(io_error)?.is_symlink() {
        return Err(bad("not_regular_file"));
    }
    fs::set_permissions(path, Permissions::from_mode(mode)).map_err(io_error)
}

#[derive(Deserialize)]
pub struct PathsBody {
    pub paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ms: i64,
}

impl From<&Metadata> for Stamp {
    fn from(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ms: mtime_ms(meta),
        }
    }
}

fn same_version(current: &Metadata, old: &Metadata) -> bool {
    Stamp::from(current) == Stamp::from(old)
        && current.ctime() == old.ctime()
        && current.ctime_nsec() == old.ctime_nsec()
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeleteItem {
    pub path: String,
    #[serde(flatten)]
    stamp: Stamp,
}

#[derive(Debug, Serialize)]
struct PlanItem {
    #[serde(flatten)]
    item: DeleteItem,
    exists: bool,
    kind: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct DeletePlan {
    items: Vec<PlanItem>,
}

pub fn delete_plan(paths: Vec<String>) -> Result<DeletePlan, AppError> {
    if paths.is_empty() {
        return Err(bad("invalid_path"));
    }
    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        let meta = lstat(&checked_path(&path)?)?;
        items.push(PlanItem {
            item: DeleteItem {
                path,
                stamp: meta.as_ref().map(Stamp::from).unwrap_or_default(),
            },
            exists: meta.is_some(),
            kind: meta.as_ref().map(kind),
        });
    }
    Ok(DeletePlan { items })
}

#[derive(Deserialize)]
pub struct DeleteBody {
    pub items: Vec<DeleteItem>,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub recursive: bool,
    /// 普通删除移入回收站；仅在显式确认后传入 true 才直接永久删除。
    #[serde(default)]
    pub permanent: bool,
}

fn file_changed(path: &Path) -> AppError {
    AppError::api(
        StatusCode::CONFLICT,
        "file_changed",
        rust_i18n::t!("files.file_changed", path = path.display().to_string()).to_string(),
    )
    .with_detail(json!({"path": path}))
}

fn verify_item(path: &Path, expected: Stamp, recursive: bool) -> Result<bool, AppError> {
    let Some(meta) = lstat(path)? else {
        return Err(file_changed(path));
    };
    if Stamp::from(&meta) != expected {
        return Err(file_changed(path));
    }
    if meta.is_dir() && !recursive {
        return Err(bad("is_directory"));
    }
    Ok(meta.is_dir())
}

pub fn delete(body: DeleteBody) -> Result<(), AppError> {
    confirm(body.confirm)?;
    if body.items.is_empty() {
        return Err(bad("invalid_path"));
    }
    let mut checked = Vec::with_capacity(body.items.len());
    let mut seen = HashSet::with_capacity(body.items.len());
    for item in body.items {
        let path = checked_path(&item.path)?;
        // 不允许对根目录或末尾为 .. 的目录执行递归删除。
        let name = basename(&path)?;
        crate::diskscan::guard_file_path(&path, true)?;
        verify_item(&path, item.stamp, body.recursive)?;
        let parent = fs::metadata(path.parent().unwrap()).map_err(io_error)?;
        if !seen.insert((parent.dev(), parent.ino(), name.to_owned())) {
            return Err(bad("bad_request"));
        }
        checked.push((path, item.stamp));
    }
    for (path, stamp) in checked {
        // 批次预检后，紧邻实际删除再次 lstat（目录只校验顶层）。
        let is_dir = verify_item(&path, stamp, body.recursive)?;
        if !body.permanent && crate::diskscan::quarantine::recycle_enabled() {
            let meta = fs::symlink_metadata(&path).map_err(io_error)?;
            // 只允许普通文件与目录进入回收站；软链等特殊对象按原样 unlink。
            if meta.is_file() || meta.is_dir() {
                let raw = path.to_str().ok_or_else(|| bad("invalid_path"))?;
                crate::diskscan::quarantine::recycle_put(raw)?;
                continue;
            }
        }
        if is_dir {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        }
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                file_changed(&path)
            } else {
                io_error(e)
            }
        })?;
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct TransferBody {
    pub sources: Vec<String>,
    pub dest_dir: String,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Copy,
    Move,
}

fn move_error(e: io::Error) -> AppError {
    if e.raw_os_error() == Some(libc::EXDEV) {
        bad("cross_device_move")
    } else {
        io_error(e)
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), AppError> {
    let meta = fs::symlink_metadata(from).map_err(io_error)?;
    if meta.is_symlink() {
        let link = c_path(&fs::read_link(from).map_err(io_error)?)?;
        let dest = c_path(to)?;
        // SAFETY: 两个 C 字符串在调用期间有效，保留链接的原始相对或绝对目标。
        if unsafe { libc::symlink(link.as_ptr(), dest.as_ptr()) } != 0 {
            return Err(io_error(io::Error::last_os_error()));
        }
    } else if meta.is_dir() {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(to)
            .map_err(io_error)?;
        for child in fs::read_dir(from).map_err(io_error)? {
            let child = child.map_err(io_error)?;
            copy_tree(&child.path(), &to.join(child.file_name()))?;
        }
        fs::set_permissions(to, Permissions::from_mode(meta.mode() & 0o777)).map_err(io_error)?;
    } else {
        regular(&meta)?;
        let (mut source, _) = open_file(from)?;
        create_new(to, |file| {
            io::copy(&mut source, file).map_err(io_error)?;
            file.set_permissions(Permissions::from_mode(meta.mode() & 0o777))
                .map_err(io_error)
        })?;
    }
    Ok(())
}

fn copy_into(from: &Path, to: &Path) -> Result<(), AppError> {
    if !fs::symlink_metadata(from).map_err(io_error)?.is_dir() {
        return copy_tree(from, to);
    }
    // Publish a directory only after the entire tree has been copied.
    let stage = to.with_file_name(format!(".zaook-copy-{}", random_hex(16)));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .map_err(io_error)?;
    let tree = stage.join("tree");
    let result = copy_tree(from, &tree).and_then(|()| rename_new(&tree, to));
    let _ = fs::remove_dir_all(stage);
    result
}

pub fn transfer(body: TransferBody, op: Transfer) -> Result<(), AppError> {
    confirm(body.confirm)?;
    let dest = checked_path(&body.dest_dir)?;
    if body.sources.is_empty() {
        return Err(bad("invalid_path"));
    }
    let dest_meta = fs::metadata(&dest).map_err(io_error)?;
    if !dest_meta.is_dir() {
        return Err(bad("not_directory"));
    }
    // 只解析已存在的目录，避免经软链别名把目录复制到自己里面。
    let dest = fs::canonicalize(dest).map_err(io_error)?;
    crate::diskscan::guard_file_path(&dest, false)?;
    let directory = Directory::open(&dest).map_err(io_error)?;
    let mut names = HashSet::new();
    let mut plan = Vec::with_capacity(body.sources.len());
    for raw in &body.sources {
        let source = checked_path(raw)?;
        crate::diskscan::guard_file_path(&source, true)?;
        let name = basename(&source)?;
        let target = directory.child(name);
        crate::diskscan::guard_file_path(&target, false)?;
        if !names.insert(name.to_owned()) || lstat(&target)?.is_some() {
            return Err(error(StatusCode::CONFLICT, "target_exists"));
        }
        let meta = fs::symlink_metadata(&source).map_err(io_error)?;
        if meta.is_dir() && dest.starts_with(fs::canonicalize(&source).map_err(io_error)?) {
            return Err(bad("invalid_destination"));
        }
        if op == Transfer::Move && meta.dev() != dest_meta.dev() {
            return Err(bad("cross_device_move"));
        }
        if op == Transfer::Copy && !meta.is_dir() && !meta.is_symlink() {
            regular(&meta)?;
        }
        plan.push((source, target));
    }
    for (source, target) in plan {
        match op {
            Transfer::Copy => copy_into(&source, &target)?,
            Transfer::Move => rename_new(&source, &target)?,
        }
    }
    Ok(())
}

pub fn download(raw: &str) -> Result<(File, String), AppError> {
    let path = checked_path(raw)?;
    if !fs::symlink_metadata(&path).map_err(io_error)?.is_file() {
        return Err(error(StatusCode::NOT_FOUND, "file_not_found"));
    }
    const ESCAPE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    let name = percent_encoding::percent_encode(basename(&path)?.as_bytes(), ESCAPE);
    Ok((
        open_file(&path)?.0,
        format!("attachment; filename*=UTF-8''{name}"),
    ))
}

// ---------------------------------------------------------------------------
// tar.gz：相对路径、512 字节块，按条目输出，不生成中间 tar 文件。
// ---------------------------------------------------------------------------

pub struct Archive {
    roots: Vec<PathBuf>,
}

pub fn archive(paths: Vec<String>) -> Result<Archive, AppError> {
    if paths.is_empty() {
        return Err(bad("invalid_path"));
    }
    let mut names = HashSet::new();
    let mut roots = Vec::with_capacity(paths.len());
    for raw in paths {
        let path = checked_path(&raw)?;
        crate::diskscan::guard_file_path(&path, true)?;
        if !names.insert(basename(&path)?.to_owned()) {
            return Err(error(StatusCode::CONFLICT, "target_exists"));
        }
        let meta = fs::symlink_metadata(&path).map_err(io_error)?;
        if !meta.is_file() && !meta.is_dir() && !meta.is_symlink() {
            return Err(bad("not_regular_file"));
        }
        roots.push(path);
    }
    Ok(Archive { roots })
}

impl Archive {
    pub fn write(self, out: impl Write) -> Result<(), AppError> {
        let mut gzip = GzEncoder::new(out, Compression::fast());
        for path in self.roots {
            append_tar(&mut gzip, &path, &path, Path::new(basename(&path)?))?;
        }
        gzip.write_all(&[0; 1024]).map_err(io_error)?;
        gzip.finish().map_err(io_error)?;
        Ok(())
    }
}

fn tar_number(field: &mut [u8], mut value: u64) {
    let len = field.len();
    if value >= 1 << (3 * (len - 1)) {
        // 超过八进制字段范围（例如 >= 8 GiB 的文件）使用 GNU base-256。
        for byte in field.iter_mut().rev() {
            *byte = value as u8;
            value >>= 8;
        }
        field[0] |= 0x80;
    } else {
        for byte in field[..len - 1].iter_mut().rev() {
            *byte = b'0' + (value & 7) as u8;
            value >>= 3;
        }
    }
}

fn tar_header(name: &[u8], meta: &Metadata, flag: u8, size: u64, link: &[u8]) -> [u8; 512] {
    let mut block = [0; 512];
    let n = name.len().min(100);
    block[..n].copy_from_slice(&name[..n]);
    tar_number(&mut block[100..108], (meta.mode() & 0o7777) as u64);
    tar_number(&mut block[108..116], meta.uid() as u64);
    tar_number(&mut block[116..124], meta.gid() as u64);
    tar_number(&mut block[124..136], size);
    tar_number(&mut block[136..148], meta.mtime().max(0) as u64);
    block[148..156].fill(b' ');
    block[156] = flag;
    let n = link.len().min(100);
    block[157..157 + n].copy_from_slice(&link[..n]);
    block[257..265].copy_from_slice(b"ustar\x0000");
    let checksum = block.iter().map(|&byte| byte as u64).sum();
    tar_number(&mut block[148..155], checksum);
    block[154] = 0;
    block
}

fn pad_tar(out: &mut impl Write, len: u64) -> io::Result<()> {
    let padding = (512 - len % 512) % 512;
    out.write_all(&[0; 512][..padding as usize])
}

fn append_tar(
    out: &mut impl Write,
    path: &Path,
    display_path: &Path,
    relative: &Path,
) -> Result<(), AppError> {
    let mut meta = fs::symlink_metadata(path).map_err(io_error)?;
    let mut link = PathBuf::new();
    let mut file = None;
    let mut directory = None;
    let (flag, size) = if meta.is_file() {
        let (opened, opened_meta) = open_file(path)?;
        file = Some(opened);
        meta = opened_meta;
        (b'0', meta.size())
    } else if meta.is_dir() {
        let opened = Directory::open(path).map_err(io_error)?;
        crate::diskscan::guard_file_path(&fs::canonicalize(opened.path()).map_err(io_error)?, true)?;
        meta = opened.0.metadata().map_err(io_error)?;
        directory = Some(opened);
        (b'5', 0)
    } else if meta.is_symlink() {
        link = fs::read_link(path).map_err(io_error)?;
        (b'2', 0)
    } else {
        // 不打开目录树内的设备、管道或套接字。
        return Ok(());
    };
    let name = relative.as_os_str().as_bytes();
    let target = link.as_os_str().as_bytes();
    for (data, extension) in [(name, b'L'), (target, b'K')] {
        if data.len() > 100 {
            let len = data.len() as u64 + 1;
            out.write_all(&tar_header(b"././@LongLink", &meta, extension, len, &[]))?;
            out.write_all(data)?;
            out.write_all(&[0])?;
            pad_tar(out, len)?;
        }
    }
    out.write_all(&tar_header(name, &meta, flag, size, target))?;
    if let Some(dir) = directory {
        for child in fs::read_dir(dir.path()).map_err(io_error)? {
            let child = child.map_err(io_error)?;
            let name = child.file_name();
            append_tar(
                out,
                &child.path(),
                &display_path.join(&name),
                &relative.join(name),
            )?;
        }
    } else if let Some(file) = file {
        let mut input = file.take(size);
        if io::copy(&mut input, out)? != size {
            return Err(file_changed(display_path));
        }
        pad_tar(out, size)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod recycle_tests {
    use super::tests::Temp;
    use super::*;
    use crate::{
        api::AppState,
        auth::now_unix,
        config::Config,
        db::Db,
        diskscan::quarantine::{
            RECYCLE_SUFFIX, recycle_put_as, recycle_restore, set_recycle_state,
        },
        metrics::MetricsHub,
    };
    use std::os::unix::fs::symlink;

    static RECYCLE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct StateGuard;

    impl Drop for StateGuard {
        fn drop(&mut self) {
            set_recycle_state(None);
        }
    }

    async fn fixture(dir: &Temp) -> StateGuard {
        fs::create_dir(dir.path("panel")).unwrap();
        let db = Db::open(Path::new(":memory:")).unwrap();
        let _owner = db
            .create_user("owner".into(), "!".into(), now_unix())
            .await
            .unwrap();
        let mut config = Config::default();
        config.storage.db_path = dir.0.join("panel/state.db");
        let state = AppState::new(
            config,
            dir.0.join("panel/config.toml"),
            db,
            MetricsHub::new(),
        )
        .await
        .unwrap();
        state
            .modules
            .change(&state, "files", crate::modules::Change::Enable)
            .await
            .unwrap();
        set_recycle_state(Some(state));
        StateGuard
    }

    fn deletion(paths: Vec<String>, permanent: bool, confirm: bool) -> DeleteBody {
        let plan = delete_plan(paths).unwrap();
        let mut json = serde_json::to_value(plan).unwrap();
        json["recursive"] = json!(false);
        json["confirm"] = json!(confirm);
        json["permanent"] = json!(permanent);
        serde_json::from_value(json).unwrap()
    }

    fn rejected<T>(result: Result<T, AppError>, status: StatusCode, code: &str) {
        let err = result.err().expect("request should fail");
        assert_eq!(err.status(), status);
        assert_eq!(err.code(), code);
    }

    async fn delete_async(body: DeleteBody) -> Result<(), AppError> {
        tokio::task::spawn_blocking(move || delete(body))
            .await
            .unwrap()
    }

    async fn restore_async(id: &str) -> Result<(), AppError> {
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || recycle_restore(&id))
            .await
            .unwrap()
    }

    async fn put_as_async(id: &str, path: &str) -> Result<(), AppError> {
        let id = id.to_owned();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || recycle_put_as(&id, &path))
            .await
            .unwrap()
    }

    fn bin_dir(dir: &Temp) -> PathBuf {
        dir.path("panel/.zaook-quarantine").into()
    }

    fn manifests(dir: &Temp) -> Vec<Value> {
        let bin = bin_dir(dir);
        let entries = match fs::read_dir(&bin) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => panic!("{e}"),
        };
        entries
            .filter_map(|entry| {
                let path = entry.unwrap().path();
                let name = path.file_name()?.to_str()?;
                name.strip_suffix(RECYCLE_SUFFIX)?;
                Some(serde_json::from_slice(&fs::read(path).unwrap()).unwrap())
            })
            .collect()
    }

    #[tokio::test]
    async fn recycle_delete_restores_without_overwriting_existing_items() {
        let _serial = RECYCLE_LOCK.lock().await;
        let temp = Temp::new();
        let _guard = fixture(&temp).await;
        assert!(crate::diskscan::quarantine::recycle_enabled());
        let path = temp.path("item");
        fs::write(&path, b"original").unwrap();
        delete_async(deletion(vec![path.clone()], false, true))
            .await
            .unwrap();
        assert!(!Path::new(&path).exists());

        let items = manifests(&temp);
        assert_eq!(items.len(), 1);
        let meta = &items[0];
        assert_eq!(meta["original"], path);
        assert_eq!(meta["size"], 8);
        assert!(meta["created_at"].as_i64().unwrap() > 0);
        assert!(meta["expires_at"].as_i64().unwrap() > meta["created_at"].as_i64().unwrap());
        assert!(meta["stamp"].as_str().unwrap().contains("dev"));
        let id = meta["id"].as_str().unwrap().to_owned();
        assert_eq!(fs::read(bin_dir(&temp).join(&id)).unwrap(), b"original");

        // A same-name replacement is preserved: restore never overwrites it.
        fs::write(&path, b"replacement").unwrap();
        let err = restore_async(&id).await.unwrap_err();
        assert_eq!(err.status(), StatusCode::CONFLICT);
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        assert_eq!(fs::read(bin_dir(&temp).join(&id)).unwrap(), b"original");

        fs::remove_file(&path).unwrap();
        restore_async(&id).await.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(manifests(&temp).is_empty());
        assert!(!bin_dir(&temp).join(&id).exists());

        // A second deletion gets its own id; reusing an active id is rejected.
        let other = temp.path("other");
        fs::write(&other, b"second").unwrap();
        delete_async(deletion(vec![other.clone()], false, true))
            .await
            .unwrap();
        let id2 = manifests(&temp)[0]["id"].as_str().unwrap().to_owned();
        assert_ne!(id, id2);
        let third = temp.path("third");
        fs::write(&third, b"third").unwrap();
        let err = put_as_async(&id2, &third).await.unwrap_err();
        assert_eq!(err.status(), StatusCode::CONFLICT);
        assert_eq!(fs::read(&third).unwrap(), b"third");
        assert_eq!(fs::read(bin_dir(&temp).join(&id2)).unwrap(), b"second");
        assert_eq!(manifests(&temp).len(), 1);
    }

    #[tokio::test]
    async fn permanent_delete_requires_confirm_and_bypasses_recycle() {
        let _serial = RECYCLE_LOCK.lock().await;
        let temp = Temp::new();
        let _guard = fixture(&temp).await;
        let path = temp.path("gone");
        fs::write(&path, b"data").unwrap();
        rejected(
            delete_async(deletion(vec![path.clone()], true, false)).await,
            StatusCode::BAD_REQUEST,
            "confirm_required",
        );
        assert_eq!(fs::read(&path).unwrap(), b"data");
        delete_async(deletion(vec![path.clone()], true, true))
            .await
            .unwrap();
        assert!(!Path::new(&path).exists());
        assert!(manifests(&temp).is_empty());

        // Symlinks are unlinked directly; the vault only holds regular objects.
        let link = temp.path("link");
        symlink(temp.path("gone"), &link).unwrap();
        delete_async(deletion(vec![link.clone()], false, true))
            .await
            .unwrap();
        assert!(lstat(Path::new(&link)).unwrap().is_none());
        assert!(manifests(&temp).is_empty());
    }
}
