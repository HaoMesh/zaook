//! Only the database supplies storage keys. Resolve user paths without symlinks,
//! then operate on a single basename below a pinned directory descriptor.
use super::{AppError, Path, PathBuf, StatusCode, bad, error, fs, io, io_error};
use crate::files::{c_path, rename_new};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CString, OsStr},
    fs::{File, Metadata},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    },
    sync::{Arc, RwLock},
};

pub(super) const NAME: &str = ".zaook-quarantine";
// File handlers are synchronous functions without AppState. Each live server
// registers only its own root; tests and embedded servers can coexist.
static ROOTS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

pub(super) struct Vault {
    root: PathBuf,
    pub gate: tokio::sync::Mutex<()>,
}

impl Vault {
    pub fn register(data_dir: &Path) -> Result<Arc<Self>, AppError> {
        let absolute = if data_dir.as_os_str().is_empty() {
            std::env::current_dir()?
        } else {
            std::path::absolute(data_dir)?
        };
        let data = match fs::canonicalize(&absolute) {
            Ok(path) => path,
            Err(e) if e.kind() == io::ErrorKind::NotFound => absolute,
            Err(e) => return Err(e.into()),
        };
        let root = data.join(NAME);
        ROOTS
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(root.clone());
        Ok(Arc::new(Self {
            root,
            gate: tokio::sync::Mutex::new(()),
        }))
    }

    pub fn check_original(&self, raw: &str) -> Result<(), AppError> {
        let path = Path::new(raw);
        if !raw.starts_with('/')
            || raw.contains('\0')
            || raw[1..]
                .split('/')
                .any(|s| matches!(s, "" | "." | ".." | "…") || s == crate::certificate::PRIVATE_DIR)
            || super::cleanup::is_protected_path(raw, "/")
            || ["/proc", "/sys", "/dev", "/run"]
                .iter()
                .any(|p| path.starts_with(p))
            || path.starts_with(self.root.parent().unwrap())
            || self.root.starts_with(path)
            || is_vault(path)
        {
            return Err(bad("invalid_path"));
        }
        Ok(())
    }

    pub fn open(&self, create: bool) -> Result<Bin, AppError> {
        let parent =
            open_dir(libc::AT_FDCWD, self.root.parent().unwrap(), false).map_err(io_error)?;
        if create
            && let Err(err) = fs::DirBuilder::new()
                .mode(0o700)
                .create(fd_path(&parent).join(NAME))
            && err.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(io_error(err));
        }
        let dir = open_dir(parent.as_raw_fd(), Path::new(NAME), true).map_err(io_error)?;
        let meta = dir.metadata().map_err(io_error)?;
        // SAFETY: geteuid has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
            return Err(error(StatusCode::FORBIDDEN, "permission_denied"));
        }
        Ok(Bin(dir))
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        let mut roots = ROOTS.write().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = roots.iter().position(|p| p == &self.root) {
            roots.swap_remove(i);
        }
    }
}

pub(crate) fn is_vault(path: &Path) -> bool {
    ROOTS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|root| path.starts_with(root))
}

// Protect direct paths, parent symlink aliases, and operations on a whole
// ancestor tree. A final symlink is an object, not its target (e.g. unlink).
pub(crate) fn guard_file_path(path: &Path, recursive: bool) -> Result<(), AppError> {
    let denied = || error(StatusCode::FORBIDDEN, "permission_denied");
    let roots = ROOTS.read().unwrap_or_else(|e| e.into_inner());
    if roots.is_empty() {
        return Ok(());
    }
    let blocked = |p: &Path| {
        roots
            .iter()
            .any(|root| p.starts_with(root) || (recursive && root.starts_with(p)))
    };
    if blocked(path) {
        return Err(denied());
    }
    let mut parent = if path.file_name().is_none() {
        Some(path)
    } else {
        path.parent()
    };
    while let Some(dir) = parent {
        match fs::canonicalize(dir) {
            Ok(resolved) => {
                let actual = resolved.join(path.strip_prefix(dir).unwrap());
                if blocked(&actual) {
                    return Err(denied());
                }
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => parent = dir.parent(),
            Err(_) => break, // The actual file operation reports the original error.
        }
    }
    Ok(())
}

fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

// NO_XDEV also rejects bind mounts below the quarantined directory, even
// when st_dev is unchanged. Never fall back to resolving a link on error.
fn open_dir(parent: i32, path: &Path, no_mounts: bool) -> io::Result<File> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: open_how is a plain integer struct, zero initializes unused fields.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_PATH) as u64;
    how.resolve = libc::RESOLVE_NO_SYMLINKS;
    if no_mounts {
        how.resolve |= libc::RESOLVE_NO_XDEV;
    }
    // SAFETY: path and how remain valid for the syscall; fd is newly owned on success.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent,
            path.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

pub(super) fn scan_path(raw: &str) -> Result<PathBuf, AppError> {
    if raw.split('/').any(|s| s == "..") {
        return Err(bad("invalid_path"));
    }
    let path: PathBuf = Path::new(raw).components().collect();
    if is_vault(&path) {
        return Err(error(StatusCode::FORBIDDEN, "permission_denied"));
    }
    open_dir(libc::AT_FDCWD, &path, false).map_err(io_error)?;
    Ok(path)
}

pub(super) fn read_scan_dir(path: &Path) -> io::Result<fs::ReadDir> {
    let pinned = open_dir(libc::AT_FDCWD, path, false)?;
    fs::read_dir(fd_path(&pinned))
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Stamp {
    dev: u64,
    ino: u64,
    pub(super) size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
    pub is_dir: bool,
}

fn changed() -> AppError {
    AppError::api(
        StatusCode::CONFLICT,
        "file_changed",
        "对象已变化，请重新检查。",
    )
}

impl Stamp {
    fn read(path: &Path) -> Result<Self, AppError> {
        let meta = fs::symlink_metadata(path).map_err(io_error)?;
        if !meta.is_dir() && !meta.is_file() {
            return Err(bad("not_regular_file"));
        }
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
            is_dir: meta.is_dir(),
        })
    }

    fn matches(self, actual: &Metadata) -> bool {
        self.dev == actual.dev() && self.ino == actual.ino() && self.is_dir == actual.is_dir()
    }

    fn verify_identity(self, path: &Path) -> Result<(), AppError> {
        let meta = fs::symlink_metadata(path).map_err(io_error)?;
        if (!meta.is_file() && !meta.is_dir()) || !self.matches(&meta) {
            return Err(changed());
        }
        Ok(())
    }
}

pub(super) struct Original {
    parent: File,
    path: PathBuf,
}

impl Original {
    pub fn open(path: &str) -> Result<Self, AppError> {
        let path = Path::new(path);
        let parent = open_dir(
            libc::AT_FDCWD,
            path.parent().ok_or_else(|| bad("invalid_path"))?,
            false,
        )
        .map_err(io_error)?;
        let path = fd_path(&parent).join(path.file_name().ok_or_else(|| bad("invalid_path"))?);
        Ok(Self { parent, path })
    }

    pub fn verify_identity(&self, stamp: Stamp) -> Result<(), AppError> {
        stamp.verify_identity(&self.path)
    }

    pub fn stamp(&self) -> Result<Stamp, AppError> {
        Stamp::read(&self.path)
    }
}

pub(super) struct Bin(File);

impl Bin {
    fn object(&self, id: &str) -> Result<PathBuf, AppError> {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad("invalid_path"));
        }
        Ok(fd_path(&self.0).join(id))
    }

    pub fn available(&self) -> Result<i64, AppError> {
        // SAFETY: fstatvfs writes to a valid struct, fd is held throughout.
        let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::fstatvfs(self.0.as_raw_fd(), st.as_mut_ptr()) } != 0 {
            return Err(io_error(io::Error::last_os_error()));
        }
        let st = unsafe { st.assume_init() };
        i64::try_from(st.f_bavail.saturating_mul(st.f_frsize))
            .map_err(|_| AppError::Validation("可用空间超出计量范围".into()))
    }

    pub fn preflight(&self, src: &Original, stamp: Stamp) -> Result<(), AppError> {
        if src.stamp()? != stamp {
            return Err(changed());
        }
        if stamp.dev != self.0.metadata().map_err(io_error)?.dev() && stamp.is_dir {
            return Err(AppError::Validation(
                "不支持跨设备移入目录，请使用同分区目录或先压缩后再移入回收站".into(),
            ));
        }
        if stamp.is_dir {
            let dir = open_dir(
                src.parent.as_raw_fd(),
                Path::new(src.path.file_name().unwrap()),
                true,
            )
            .map_err(io_error)?;
            if !stamp.matches(&dir.metadata().map_err(io_error)?) {
                return Err(changed());
            }
            walk(&dir, 0, false)?;
        }
        Ok(())
    }

    pub fn put(&self, id: &str, src: &Original, stamp: Stamp) -> Result<Stamp, AppError> {
        let target = self.object(id)?;
        if src.stamp()? != stamp {
            return Err(changed());
        }
        let same_device = stamp.dev == self.0.metadata().map_err(io_error)?.dev();
        if same_device {
            rename_new(&src.path, &target)?;
            stamp.verify_identity(&target)?;
            return Stamp::read(&target);
        }
        if stamp.is_dir {
            return Err(AppError::Validation(
                "不支持跨设备移入目录，请使用同分区目录或先压缩后再移入回收站".into(),
            ));
        }
        let temp = fd_path(&self.0).join(format!(".copy-{id}"));
        let copy = (|| -> Result<(), AppError> {
            let mut reader = File::open(&src.path).map_err(io_error)?;
            let mode = reader.metadata().map_err(io_error)?.permissions();
            let mut writer = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)
                .map_err(io_error)?;
            io::copy(&mut reader, &mut writer).map_err(io_error)?;
            writer.sync_all().map_err(io_error)?;
            drop(writer);
            let path = c_path(&temp)?;
            let times = libc::timespec {
                tv_sec: stamp.mtime.0,
                tv_nsec: stamp.mtime.1,
            };
            // SAFETY: path is a valid NUL-terminated C string; times is two valid timespecs.
            if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), [times, times].as_ptr(), 0) }
                != 0
            {
                return Err(io_error(io::Error::last_os_error()));
            }
            fs::set_permissions(&temp, mode).map_err(io_error)?;
            let copied = Stamp::read(&temp)?;
            if copied.size != stamp.size || copied.mtime != stamp.mtime {
                return Err(changed());
            }
            src.verify_identity(stamp)?;
            rename_new(&temp, &target)?;
            fs::remove_file(&src.path).map_err(io_error)?;
            Ok(())
        })();
        if copy.is_err() {
            let _ = fs::remove_file(&temp);
            copy?;
        }
        Stamp::read(&target)
    }

    pub fn exists(&self, id: &str) -> Result<bool, AppError> {
        match fs::symlink_metadata(self.object(id)?) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(io_error(err)),
        }
    }

    pub fn restore(&self, id: &str, stamp: Stamp, dest: &Original) -> Result<(), AppError> {
        let path = self.object(id)?;
        stamp.verify_identity(&path)?;
        let dest_meta = match fs::symlink_metadata(&dest.path) {
            Ok(meta) => Some(meta),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(io_error(err)),
        };
        if dest_meta
            .as_ref()
            .is_some_and(|m| stamp.dev == m.dev() && stamp.ino == m.ino())
        {
            return Ok(());
        }
        if dest_meta.is_none_or(|m| stamp.dev != m.dev()) {
            if stamp.is_dir {
                return Err(AppError::Validation(
                    "不支持跨设备恢复目录，请先将文件复制到目标分区".into(),
                ));
            }
            let mut reader = File::open(&path).map_err(io_error)?;
            let mode = reader.metadata().map_err(io_error)?.permissions();
            let mut writer = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&dest.path)
                .map_err(io_error)?;
            io::copy(&mut reader, &mut writer).map_err(io_error)?;
            writer.sync_all().map_err(io_error)?;
            drop(writer);
            fs::set_permissions(&dest.path, mode).map_err(io_error)?;
            let times = libc::timespec {
                tv_sec: stamp.mtime.0,
                tv_nsec: stamp.mtime.1,
            };
            let c_dest = c_path(&dest.path)?;
            // SAFETY: c_dest is a valid NUL-terminated path; times holds two timespecs.
            if unsafe {
                libc::utimensat(libc::AT_FDCWD, c_dest.as_ptr(), [times, times].as_ptr(), 0)
            } != 0
            {
                return Err(io_error(io::Error::last_os_error()));
            }
            fs::remove_file(&path).map_err(io_error)?;
            return Ok(());
        }
        rename_new(&path, &dest.path)?;
        stamp.verify_identity(&dest.path)
    }

    pub fn purge(&self, id: &str, stamp: Stamp, automatic: bool) -> Result<(), AppError> {
        let path = self.object(id)?;
        stamp.verify_identity(&path)?;
        if automatic && Stamp::read(&path)? != stamp {
            return Err(changed());
        }
        if stamp.is_dir {
            let root = open_dir(self.0.as_raw_fd(), Path::new(id), true).map_err(io_error)?;
            if !stamp.matches(&root.metadata().map_err(io_error)?) {
                return Err(changed());
            }
            walk(&root, 0, false)?;
            walk(&root, 0, true)?;
            stamp.verify_identity(&path)?;
            fs::remove_dir(path).map_err(io_error)
        } else {
            fs::remove_file(path).map_err(io_error)
        }
    }
}

fn walk(dir: &File, depth: usize, remove: bool) -> Result<(), AppError> {
    if depth >= 256 {
        return Err(bad("invalid_path"));
    }
    for entry in fs::read_dir(fd_path(dir)).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name();
        if name == OsStr::new(crate::certificate::PRIVATE_DIR) {
            return Err(error(StatusCode::FORBIDDEN, "permission_denied"));
        }
        if entry.file_type().map_err(io_error)?.is_dir() {
            let child = open_dir(dir.as_raw_fd(), Path::new(&name), true).map_err(io_error)?;
            walk(&child, depth + 1, remove)?;
            if remove {
                fs::remove_dir(entry.path()).map_err(io_error)?;
            }
        } else if remove {
            // unlink removes the directory entry itself, including dangling symlinks.
            fs::remove_file(entry.path()).map_err(io_error)?;
        }
    }
    Ok(())
}
