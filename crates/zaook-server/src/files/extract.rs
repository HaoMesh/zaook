use super::*;
use flate2::bufread::GzDecoder;
use std::io::{BufRead, BufReader, Seek};

mod tar;
use tar::Member;

const ARCHIVE_LIMIT: u64 = 512 * 1024 * 1024;
const EXTRACT_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const ENTRY_LIMIT: usize = 10_000;
const PATHS_LIMIT: usize = 100;

#[derive(Deserialize)]
pub struct ExtractBody {
    pub path: String,
    pub dest: Option<String>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Serialize)]
pub struct Extracted {
    pub dest: PathBuf,
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
    pub paths: Vec<PathBuf>,
}

fn too_large() -> AppError {
    error(StatusCode::PAYLOAD_TOO_LARGE, "archive_too_large")
}

fn unsupported() -> AppError {
    bad("unsupported_archive_entry")
}

fn corrupt() -> AppError {
    bad("archive_corrupt")
}

// 保存原始输入而非膨胀后的 tar，临时空间最多 512 MiB。两遍即使原文件被覆盖
// 也读取同一份快照；打开后立即 unlink，文件句柄释放时由内核回收。
fn snapshot(path: &Path) -> Result<BufReader<File>, AppError> {
    regular(&fs::symlink_metadata(path).map_err(io_error)?)?;
    let (source, meta) = open_file(path)?;
    if meta.len() > ARCHIVE_LIMIT {
        return Err(too_large());
    }
    let temp = std::env::temp_dir().join(format!(".zaook-extract-{}", random_hex(16)));
    let mut copy = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io_error)?;
    fs::remove_file(temp).map_err(io_error)?;
    let size = io::copy(&mut source.take(ARCHIVE_LIMIT + 1), &mut copy).map_err(io_error)?;
    if size > ARCHIVE_LIMIT {
        return Err(too_large());
    }
    copy.rewind().map_err(io_error)?;
    Ok(BufReader::new(copy))
}

fn directory_error(e: io::Error) -> AppError {
    if e.kind() == io::ErrorKind::NotADirectory || e.raw_os_error() == Some(libc::ELOOP) {
        unsupported()
    } else {
        io_error(e)
    }
}

// 每层只对已固定目录下的单个名字执行 O_NOFOLLOW。预检和回滚时绝不创建目录。
fn walk(
    root: &Directory,
    relative: &Path,
    mut created: Option<&mut Vec<PathBuf>>,
) -> Result<Option<Directory>, AppError> {
    let mut dir = Directory(root.0.try_clone().map_err(io_error)?);
    let mut prefix = PathBuf::new();
    for part in relative {
        let child = dir.child(part);
        prefix.push(part);
        dir = match Directory::open(&child) {
            Ok(next) => next,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let Some(dirs) = &mut created else {
                    return Ok(None);
                };
                fs::DirBuilder::new()
                    .mode(0o755)
                    .create(&child)
                    .map_err(io_error)?;
                dirs.push(prefix.clone());
                Directory::open(&child).map_err(directory_error)?
            }
            Err(e) => return Err(directory_error(e)),
        };
    }
    Ok(Some(dir))
}

fn existing_file(dir: &Directory, name: &OsStr) -> Result<Option<(u64, u64)>, AppError> {
    match lstat(&dir.child(name))? {
        Some(meta) if !meta.is_file() => Err(unsupported()),
        meta => Ok(meta.map(|meta| (meta.dev(), meta.ino()))),
    }
}

impl Member {
    fn directory(&self) -> &Path {
        if self.dir {
            &self.path
        } else {
            self.path.parent().unwrap()
        }
    }
}

// 按路径组件排序，同名条目和将普通文件用作父目录的条目必然相邻。
fn validate_tree(members: &[Member]) -> Result<(), AppError> {
    let mut sorted: Vec<_> = members.iter().collect();
    sorted.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let mut directories = 0;
    let mut previous: Option<&Member> = None;
    for item in sorted {
        if let Some(prev) = previous
            && (item.path == prev.path || (!prev.dir && item.path.starts_with(&prev.path)))
        {
            return Err(unsupported());
        }
        // 限制省略了目录头的深层路径，避免少量条目展开为几百万个目录。
        let parent = item.directory();
        let common = previous.map_or(0, |prev| {
            parent
                .iter()
                .zip(prev.directory())
                .take_while(|(a, b)| a == b)
                .count()
        });
        directories += parent.iter().count() - common;
        if directories > ENTRY_LIMIT {
            return Err(too_large());
        }
        previous = Some(item);
    }
    Ok(())
}

#[derive(Default)]
struct Created<'a> {
    files: Vec<&'a Path>,
    dirs: Vec<PathBuf>,
}

impl Created<'_> {
    fn rollback(&self, root: &Directory) {
        let files = self.files.iter().map(|&path| (path, false));
        let dirs = self.dirs.iter().rev().map(|path| (path.as_path(), true));
        for (path, is_dir) in files.chain(dirs) {
            if let Ok(Some(parent)) = walk(root, path.parent().unwrap(), None) {
                let target = parent.child(path.file_name().unwrap());
                if is_dir {
                    let _ = fs::remove_dir(target);
                } else {
                    let _ = fs::remove_file(target);
                }
            }
        }
    }
}

fn write_members<'a>(
    mut input: impl Read,
    members: &'a [Member],
    originals: Vec<Option<(u64, u64)>>,
    root: &Directory,
    created: &mut Created<'a>,
    result: &mut Extracted,
) -> Result<(), AppError> {
    let mut position = 0;
    for (item, original) in members.iter().zip(originals) {
        let dir = walk(root, item.directory(), Some(&mut created.dirs))?.ok_or_else(unsupported)?;
        if item.dir {
            result.dirs += 1;
            continue;
        }
        let name = basename(&item.path)?;
        tar::skip(&mut input, item.offset - position)?;
        let tmp = format!(".zaook-extract-{}", random_hex(16));
        let (stage, mut out) = StagedFile::new(dir, &tmp)?;
        if io::copy(&mut input.by_ref().take(item.size), &mut out).map_err(io_error)? != item.size {
            return Err(corrupt());
        }
        position = item.offset + item.size;
        out.set_permissions(Permissions::from_mode(item.mode))
            .map_err(io_error)?;
        if original.is_some() && existing_file(&stage.dir, name)? != original {
            return Err(file_changed(&result.dest.join(&item.path)));
        }
        stage.commit(name, original.is_some())?;
        if original.is_none() {
            created.files.push(&item.path);
        }
        result.files += 1;
        result.bytes += item.size;
        if result.paths.len() < PATHS_LIMIT {
            result.paths.push(result.dest.join(&item.path));
        }
    }
    Ok(())
}

pub fn extract(body: ExtractBody) -> Result<Extracted, AppError> {
    confirm(body.confirm)?;
    let path = checked_path(&body.path)?;
    let name = basename(&path)?.to_ascii_lowercase();
    let gzip = match name.as_bytes() {
        n if n.ends_with(b".tar.gz") || n.ends_with(b".tgz") => true,
        n if n.ends_with(b".tar") => false,
        _ => return Err(bad("unsupported_archive")),
    };
    let dest = match body.dest {
        Some(raw) => checked_path(&raw)?,
        None => path.parent().unwrap().to_owned(),
    };
    if let Some(meta) = lstat(&dest)? {
        if meta.is_symlink() {
            return Err(unsupported());
        }
        if !meta.is_dir() {
            return Err(bad("not_directory"));
        }
    }

    let mut archive = snapshot(&path)?;
    let members = if gzip {
        let items = tar::scan(GzDecoder::new(&mut archive))?;
        if !archive.fill_buf().map_err(io_error)?.is_empty() {
            return Err(corrupt());
        }
        items
    } else {
        tar::scan(&mut archive)?
    };
    validate_tree(&members)?;
    archive.rewind().map_err(io_error)?;

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o750)
        .create(&dest)
        .map_err(io_error)?;
    let dest = fs::canonicalize(dest).map_err(io_error)?;
    let root = Directory::open(&dest).map_err(directory_error)?;
    let mut originals = Vec::with_capacity(members.len());
    for item in &members {
        let target = dest.join(&item.path);
        if crate::diskscan::is_vault(&target) || !target.starts_with(&dest) {
            return Err(unsupported());
        }
        let dir = walk(&root, item.directory(), None)?;
        let original = match dir {
            Some(dir) if !item.dir => existing_file(&dir, basename(&item.path)?)?,
            _ => None,
        };
        originals.push(original);
    }

    let mut result = Extracted {
        dest,
        files: 0,
        dirs: 0,
        bytes: 0,
        paths: Vec::new(),
    };
    let mut created = Created::default();
    let mut decoder;
    let input: &mut dyn Read = if gzip {
        decoder = GzDecoder::new(archive);
        &mut decoder
    } else {
        &mut archive
    };
    if let Err(e) = write_members(input, &members, originals, &root, &mut created, &mut result) {
        created.rollback(&root);
        return Err(e);
    }
    Ok(result)
}
