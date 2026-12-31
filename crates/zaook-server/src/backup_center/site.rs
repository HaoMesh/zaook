use super::*;
use crate::files::Directory;
use std::{
    ffi::CString,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
};

pub(super) const PREFIX: &str = "website-files/";
pub(super) const TREE: &str = "website-tree.json";
const MAX_DEPTH: usize = 64;
const MAX_TREE_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn valid_entry(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|index| {
        !index.is_empty() && index.len() <= 4 && index.bytes().all(|b| b.is_ascii_digit())
    })
}

fn unsafe_path() -> AppError {
    invalid(
        "backup_website_path",
        "站点路径无效、包含链接、跨文件系统或不是普通文件/目录",
    )
}

fn parent(root: &Path, staging: &Path) -> Result<Directory, AppError> {
    if !root.is_absolute()
        || root.file_name().is_none()
        || root
            .components()
            .any(|p| p == std::path::Component::ParentDir)
        || staging.starts_with(root)
        || root.starts_with(parent_dir(staging))
    {
        return Err(unsafe_path());
    }
    let mut dir = Directory::open(Path::new("/"))?;
    for part in parent_dir(root).iter().skip(1) {
        dir = Directory::open(&dir.child(part)).map_err(|_| unsafe_path())?;
    }
    Ok(dir)
}

// Only numeric IDs enter tar paths; UTF-8 names (including dotfiles), modes and
// empty directories live in a separately hashed, bounded index in preorder.
#[derive(Serialize, Deserialize)]
struct Node {
    path: String,
    directory: bool,
    mode: u32,
}

struct Collector<F> {
    visit: F,
    nodes: Vec<Node>,
    remaining: u64,
    device: u64,
}

impl<F: FnMut(usize, &str, File, u64) -> Result<(), AppError>> Collector<F> {
    fn walk(&mut self, dir: Directory, relative: &Path, depth: usize) -> Result<(), AppError> {
        if depth > MAX_DEPTH {
            return Err(unsafe_path());
        }
        for entry in fs::read_dir(dir.path())? {
            let entry = entry?;
            let name = entry.file_name();
            let path = dir.child(&name);
            let rel = relative.join(&name);
            let text = rel.to_str().ok_or_else(unsafe_path)?;
            if self.nodes.len() >= MAX_ENTRIES || !safe_relative(text) {
                return Err(unsafe_path());
            }
            let meta = path.symlink_metadata()?;
            if meta.dev() != self.device || !(meta.is_dir() || meta.is_file() && meta.nlink() == 1)
            {
                return Err(unsafe_path());
            }
            let id = self.nodes.len();
            self.nodes.push(Node {
                path: text.into(),
                directory: meta.is_dir(),
                mode: meta.mode() & 0o777,
            });
            if meta.is_dir() {
                self.walk(Directory::open(&path)?, &rel, depth + 1)?;
            } else {
                if meta.len() > self.remaining.min(MAX_ENTRY_BYTES) {
                    return Err(invalid("backup_too_large", "站点备份大小超过限制"));
                }
                let input = backup_file(&path)?;
                let actual = input.metadata()?;
                if actual.ino() != meta.ino() || actual.dev() != self.device || actual.nlink() != 1
                {
                    return Err(unsafe_path());
                }
                (self.visit)(id, text, input, meta.len())?;
                self.remaining -= meta.len();
            }
        }
        Ok(())
    }
}

fn safe_relative(path: &str) -> bool {
    path.len() <= 4095
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".." | "master.key") && part.len() <= 255)
}

pub(super) fn collect(
    site: &Website,
    staging: &Path,
    entries: &mut Vec<EntrySource>,
) -> Result<(), AppError> {
    if site.kind == "proxy" {
        return Ok(());
    }
    if site.kind != "static" {
        return Err(unsafe_path());
    }
    let nodes = inventory(site, staging, |id, _, input, len| {
        let entry = format!("{PREFIX}{id}");
        let copy = staged_path(staging, &entry);
        let mut output = private_file(&copy)?;
        if io::copy(&mut input.take(len + 1), &mut output)? != len {
            return Err(invalid(
                "backup_source_changed",
                "站点文件在备份期间发生变更",
            ));
        }
        entries.push(EntrySource::from_file(entry, copy)?);
        Ok(())
    })?;
    let tree = serde_json::to_vec(&nodes).map_err(|_| unsafe_path())?;
    if tree.len() as u64 > MAX_TREE_BYTES {
        return Err(unsafe_path());
    }
    entries.push(EntrySource::from_bytes(TREE.into(), tree));
    Ok(())
}

fn inventory(
    site: &Website,
    staging: &Path,
    visit: impl FnMut(usize, &str, File, u64) -> Result<(), AppError>,
) -> Result<Vec<Node>, AppError> {
    let root = Path::new(&site.root_dir);
    let parent = parent(root, staging)?;
    let dir = Directory::open(&parent.child(root.file_name().ok_or_else(unsafe_path)?))
        .map_err(|_| invalid("backup_website_root", "静态站点根目录不存在或为符号链接"))?;
    let meta = fs::metadata(dir.path())?;
    let mut collector = Collector {
        visit,
        nodes: vec![Node {
            path: String::new(),
            directory: true,
            mode: meta.mode() & 0o777,
        }],
        remaining: MAX_ARCHIVE_BYTES,
        device: meta.dev(),
    };
    collector.walk(dir, Path::new(""), 0)?;
    Ok(collector.nodes)
}

pub(super) fn compare(
    site: &Website,
    staging: &Path,
    mut files: BTreeMap<String, &EntryMeta>,
) -> Result<String, AppError> {
    let (mut added, mut changed, mut same) = (0, 0, 0);
    inventory(site, &staging.canonicalize()?, |_, path, input, len| {
        match files.remove(path) {
            None => added += 1,
            Some(meta) if meta.size_bytes != len => changed += 1,
            Some(meta) => {
                let (actual, digest) = hash_reader(input.take(len + 1))?;
                if actual != len {
                    return Err(unsafe_path());
                }
                if meta.sha256 == digest {
                    same += 1;
                } else {
                    changed += 1;
                }
            }
        }
        Ok(())
    })?;
    Ok(format!(
        "当前站点相对归档：新增 {added}、缺少 {}、内容变化 {changed}、相同 {same} 个文件（不比较权限和空目录）",
        files.len()
    ))
}

fn exchange(left: &Path, right: &Path) -> Result<(), AppError> {
    let a = CString::new(left.as_os_str().as_bytes()).map_err(|_| unsafe_path())?;
    let b = CString::new(right.as_os_str().as_bytes()).map_err(|_| unsafe_path())?;
    // SAFETY: both NUL-terminated paths remain live across renameat2.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn restore(
    site: &Website,
    staging: &Path,
    manifest: &CenterManifest,
    publish: impl FnOnce() -> Result<(), AppError>,
) -> Result<(), AppError> {
    if site.kind == "proxy" {
        if manifest
            .entries
            .iter()
            .any(|e| e.name == TREE || valid_entry(&e.name))
        {
            return Err(unsafe_path());
        }
        return publish();
    }
    let root = Path::new(&site.root_dir);
    let parent = parent(root, staging)?;
    let target = parent.child(root.file_name().ok_or_else(unsafe_path)?);
    let original = target.symlink_metadata()?;
    if !original.is_dir() {
        return Err(unsafe_path());
    }
    let container = parent.child(format!(".zaook-restore-{}", random_hex(12)).as_ref());
    fs::DirBuilder::new().mode(0o700).create(&container)?;
    let guard = StagingGuard(container.clone());
    let private = Directory::open(&container)?;
    let candidate = private.child("root".as_ref());
    let nodes = materialize(staging, manifest, &candidate, false)?;
    for node in nodes.iter().rev().filter(|n| n.directory) {
        fs::set_permissions(
            candidate.join(&node.path),
            fs::Permissions::from_mode(node.mode & 0o777),
        )?;
    }
    let current = target.symlink_metadata()?;
    if !current.is_dir() || current.dev() != original.dev() || current.ino() != original.ino() {
        return Err(unsafe_path());
    }
    exchange(&candidate, &target)?;
    if let Err(e) = publish() {
        if exchange(&candidate, &target).is_err() {
            // Preserve the old tree for manual recovery instead of deleting it.
            std::mem::forget(guard);
            return Err(invalid(
                "backup_website_rollback",
                "站点回滚失败，原目录已保留，请使用恢复前快照",
            ));
        }
        return Err(e);
    }
    Ok(())
}

fn materialize(
    staging: &Path,
    manifest: &CenterManifest,
    candidate: &Path,
    rehearsal: bool,
) -> Result<Vec<Node>, AppError> {
    let tree = backup_file(&staging.join(TREE))
        .map_err(|_| invalid("backup_website_missing", "归档缺少站点文件清单，无法恢复"))?;
    if tree.metadata()?.len() > MAX_TREE_BYTES {
        return Err(unsafe_path());
    }
    let nodes: Vec<Node> =
        serde_json::from_reader(BufReader::new(tree)).map_err(|_| unsafe_path())?;
    if nodes.len() > MAX_ENTRIES
        || nodes
            .first()
            .is_none_or(|n| !n.directory || !n.path.is_empty())
        || nodes.iter().filter(|n| !n.directory).count()
            != manifest
                .entries
                .iter()
                .filter(|e| valid_entry(&e.name))
                .count()
    {
        return Err(unsafe_path());
    }
    for (id, node) in nodes.iter().enumerate() {
        if id != 0 && (!safe_relative(&node.path) || node.path.split('/').count() > MAX_DEPTH + 1) {
            return Err(unsafe_path());
        }
        let path = if id == 0 {
            candidate.to_owned()
        } else {
            candidate.join(&node.path)
        };
        if node.directory {
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        } else {
            let source = staged_path(staging, &format!("{PREFIX}{id}"));
            if rehearsal {
                // Staging and the private candidate share a filesystem. Keep 0600, even for scripts.
                // A hard link also guarantees exclusive creation and rejects duplicate paths.
                fs::hard_link(&source, &path)?;
                fs::remove_file(source)?;
            } else {
                let mut input = backup_file(&source)?;
                let mut out = private_file(&path)?;
                io::copy(&mut input, &mut out)?;
                out.set_permissions(fs::Permissions::from_mode(node.mode & 0o777))?;
            }
        }
    }
    Ok(nodes)
}

pub(super) fn rehearse<'a>(
    staging: &Path,
    manifest: &'a CenterManifest,
) -> Result<BTreeMap<String, &'a EntryMeta>, AppError> {
    let candidate = staging.join(".site");
    let nodes = materialize(staging, manifest, &candidate, true)?;
    let index: BTreeMap<_, _> = manifest
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect();
    let mut files = BTreeMap::new();
    for (id, node) in nodes.into_iter().enumerate().filter(|(_, n)| !n.directory) {
        let entry = format!("{PREFIX}{id}");
        let meta = *index.get(entry.as_str()).ok_or_else(unsafe_path)?;
        let (size, digest) = hash_file(&candidate.join(&node.path))?;
        if size != meta.size_bytes || digest != meta.sha256 {
            return Err(unsafe_path());
        }
        files.insert(node.path, meta);
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn rejects_unsafe_tree_paths_and_symlink_ancestors() {
        for name in ["../x", "/etc/passwd", "a/./b", "a//b", "a\\b", "master.key"] {
            assert!(!safe_relative(name));
        }
        assert!(!valid_entry("website-files/../x"));
        let dir = std::env::temp_dir().join(random_hex(12));
        fs::create_dir(&dir).unwrap();
        let _guard = StagingGuard(dir.clone());
        symlink("/", dir.join("link")).unwrap();
        assert!(parent(&dir.join("link/etc"), &dir.join("backups/staging")).is_err());
    }
}
