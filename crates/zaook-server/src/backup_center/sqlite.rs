use super::*;
use crate::database::sqlite_directory;
use std::os::unix::fs::MetadataExt;

fn unsafe_path() -> AppError {
    invalid(
        "backup_sqlite_path",
        "SQLite 目录或文件名无效，不能包含链接或面板数据库",
    )
}

pub(super) fn database_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ["db", "sqlite", "sqlite3"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    })
}

fn check_target(path: &Path, panel: &fs::Metadata, restore: bool) -> Result<(), AppError> {
    match path.symlink_metadata() {
        Ok(meta)
            if meta.is_file()
                && meta.nlink() == 1
                && (meta.dev(), meta.ino()) != (panel.dev(), panel.ino()) => {}
        Err(e) if restore && e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(unsafe_path()),
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match fs::symlink_metadata(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Ok(meta)
                if meta.is_file()
                    && meta.nlink() == 1
                    && (!restore || meta.len() == 0 || suffix == "-shm") => {}
            _ => {
                return Err(invalid(
                    "backup_sqlite_busy",
                    "SQLite 存在活动日志或链接，请先停止写入并完成检查点再恢复",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn collect(
    state: &AppState,
    db: &DbInstanceSnapshot,
    staging: &Path,
    entries: &mut Vec<EntrySource>,
) -> Result<BTreeMap<String, String>, AppError> {
    let Some(dir) = sqlite_directory(&db.database_path, false)? else {
        return Ok(BTreeMap::new());
    };
    let panel = state.config.storage.db_path.metadata()?;
    let mut files = BTreeMap::new();
    let mut remaining = MAX_ARCHIVE_BYTES;
    for item in fs::read_dir(dir.path())? {
        let item = item?;
        let name = item.file_name().into_string().map_err(|_| unsafe_path())?;
        if !database_name(&name) {
            continue;
        }
        let entry = format!("sqlite-{name}");
        if !backup::valid_name(&name) || entry.len() > 100 || files.len() >= MAX_ENTRIES - 1 {
            return Err(unsafe_path());
        }
        let path = item.path();
        check_target(&path, &panel, false)?;
        let snapshot = staging.join(&entry);
        // SQLite NOFOLLOW rejects the /proc/self/fd link used to pin the parent.
        // Open the verified absolute path with NOFOLLOW on every component instead.
        let source = Path::new(&db.database_path).join(&name);
        if source.canonicalize()? != source || path.canonicalize()? != source {
            return Err(unsafe_path());
        }
        backup::sqlite_snapshot(&source, &snapshot)?;
        let size = snapshot.metadata()?.len();
        if size > remaining.min(MAX_ENTRY_BYTES) {
            return Err(invalid("backup_too_large", "SQLite 快照大小超过限制"));
        }
        remaining -= size;
        entries.push(EntrySource::from_file(entry.clone(), snapshot)?);
        files.insert(entry, name);
    }
    Ok(files)
}

pub(super) fn restore(
    state: &AppState,
    staging: &Path,
    db: &DbInstanceSnapshot,
    manifest: &CenterManifest,
) -> Result<(), AppError> {
    if manifest.sqlite_files.is_empty() || manifest.entries.len() != manifest.sqlite_files.len() + 1
    {
        return Err(invalid(
            "backup_sqlite_missing",
            "归档中没有完整的 SQLite 数据库快照",
        ));
    }
    let dir = sqlite_directory(&db.database_path, true)?.ok_or_else(unsafe_path)?;
    let panel = state.config.storage.db_path.metadata()?;
    let targets: Vec<_> = manifest
        .sqlite_files
        .values()
        .map(|name| {
            if !backup::valid_name(name) || !database_name(name) {
                return Err(unsafe_path());
            }
            let path = dir.child(name.as_ref());
            check_target(&path, &panel, true)?;
            Ok(path)
        })
        .collect::<Result<_, AppError>>()?;
    let timestamp = now_unix();
    let mut replacements = Vec::with_capacity(targets.len());
    for ((entry, original), target) in manifest.sqlite_files.iter().zip(&targets) {
        if entry != &format!("sqlite-{original}") {
            return Err(unsafe_path());
        }
        let meta = manifest
            .entries
            .iter()
            .find(|e| &e.name == entry)
            .ok_or_else(unsafe_path)?;
        let source = staging.join(entry);
        let staged = backup::Replacement::stage(
            target,
            &source,
            &meta.sha256,
            Some(meta.size_bytes),
            timestamp,
        )?;
        let snapshot = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if snapshot.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? != "ok" {
            return Err(invalid(
                "backup_sqlite_invalid",
                "SQLite 快照完整性校验失败",
            ));
        }
        replacements.push(staged);
    }
    for (i, item) in replacements.iter().enumerate() {
        if let Err(e) = item.install() {
            let mut rollback_error = None;
            for installed in replacements[..i].iter().rev() {
                if let Err(error) = installed.rollback() {
                    rollback_error.get_or_insert(error);
                }
            }
            return Err(rollback_error.unwrap_or(e).into());
        }
    }
    Ok(())
}
