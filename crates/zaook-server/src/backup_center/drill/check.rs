use super::*;
use crate::{config::Config, files::Directory};
use std::os::unix::fs::MetadataExt;

type Check<T> = Result<T, &'static str>;
const INVALID: &str = "清单与归档内容、备份类型或目标不符";
const IO: &str = "无法读取归档或创建私有演练目录，请检查文件和磁盘空间";
const SQL: &str = "SQLite 快照无效或完整性检查失败";
const METADATA: &str = "无法读取当前面板元数据";

struct ArchiveReader {
    file: File,
    hash: Sha256,
    bytes: u64,
}
impl Read for ArchiveReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
}

pub(super) fn rehearse(
    state: &AppState,
    conn: &Connection,
    job: &BackupJob,
    report: &mut Report,
) -> Check<&'static str> {
    let db = &state.config.storage.db_path;
    let path = safe_archive_path(db, &job.filename).map_err(|_| "本机归档缺失或路径不安全")?;
    let data = Directory::open(&parent_dir(db).canonicalize().map_err(|_| IO)?).map_err(|_| IO)?;
    let backups = Directory::open(&data.child("backups".as_ref())).map_err(|_| IO)?;
    let center = Directory::open(&backups.child("center".as_ref())).map_err(|_| IO)?;
    let file = backup_file(&center.child(job.filename.as_ref())).map_err(|_| IO)?;
    let meta = file.metadata().map_err(|_| IO)?;
    if meta.nlink() != 1
        || meta.len() != job.size_bytes
        || meta.len() > MAX_COMPRESSED_ARCHIVE_BYTES
    {
        return Err("归档不是独立文件、大小异常或与备份记录不符");
    }
    let name = format!(".drill-{}", random_hex(16));
    let temp = center.child(name.as_ref());
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&temp)
        .map_err(|_| IO)?;
    let mut guard = StagingGuard(temp);
    // SQLite NOFOLLOW needs the canonical path, not /proc/self/fd. Verify the new directory identity first.
    let dir = parent_dir(&path).join(&name);
    let actual = dir.symlink_metadata().map_err(|_| IO)?;
    let reserved = guard.0.symlink_metadata().map_err(|_| IO)?;
    if !actual.is_dir()
        || (actual.dev(), actual.ino()) != (reserved.dev(), reserved.ino())
        || dir.canonicalize().map_err(|_| IO)? != dir
    {
        return Err(IO);
    }
    let pinned = Directory::open(&guard.0).map_err(|_| IO)?;
    let outcome = unpack(state, conn, job, file, &pinned.path(), report);
    fs::remove_dir_all(&guard.0).map_err(|_| "临时目录清理失败，请检查备份中心目录")?;
    guard.0.clear();
    report
        .checks
        .push("私有目录已清理；未发布、导入或启动服务".into());
    outcome
}

fn unpack(
    state: &AppState,
    conn: &Connection,
    job: &BackupJob,
    file: File,
    dir: &Path,
    report: &mut Report,
) -> Check<&'static str> {
    let mut reader = ArchiveReader {
        file,
        hash: Sha256::new(),
        bytes: 0,
    };
    let manifest = extract_from((&mut reader).take(job.size_bytes + 1), dir)
        .map_err(|_| "归档解压失败：请检查路径、条目、大小、SHA-256、压缩完整性及磁盘空间")?;
    if reader.bytes != job.size_bytes
        || manifest.kind != job.kind
        || manifest.created_at != job.created_at
        || manifest.target_id != job.target_id
        || (job.kind != "database" && !manifest.sqlite_files.is_empty())
    {
        return Err(INVALID);
    }
    report.sha256 = hex::encode(reader.hash.finalize());
    report.entries = manifest.entries.len();
    report.unpacked_bytes = manifest.entries.iter().map(|e| e.size_bytes).sum();
    report
        .checks
        .push("归档结构、记录、gzip 校验和、各条目长度和 SHA-256 一致".into());
    match job.kind.as_str() {
        "system" => system(state, conn, dir, &manifest, report),
        "website" => website_check(conn, dir, &manifest, report),
        "database" => database(conn, dir, &manifest, report),
        _ => Err(INVALID),
    }
}

fn read_small(path: &Path) -> Check<Vec<u8>> {
    let mut file = backup_file(path).map_err(|_| INVALID)?;
    let len = file.metadata().map_err(|_| IO)?.len();
    if len > MAX_MANIFEST_BYTES {
        return Err(INVALID);
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact(&mut bytes).map_err(|_| IO)?;
    Ok(bytes)
}

fn integrity(path: &Path) -> Check<Connection> {
    // SQLite regards an empty file as a new empty DB. Only accept actual standalone snapshots.
    let mut header = [0u8; 16];
    let mut source = backup_file(path).map_err(|_| SQL)?;
    if source.metadata().map_err(|_| SQL)?.len() < 512 {
        return Err(SQL);
    }
    source.read_exact(&mut header).map_err(|_| SQL)?;
    if &header != b"SQLite format 3\0" {
        return Err(SQL);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::from_bits_retain(rusqlite::ffi::SQLITE_OPEN_NOFOLLOW);
    let real = parent_dir(path)
        .canonicalize()
        .map_err(|_| SQL)?
        .join(path.file_name().ok_or(SQL)?);
    let db = Connection::open_with_flags(&real, flags).map_err(|_| SQL)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;")
        .map_err(|_| SQL)?;
    if db
        .query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))
        .map_err(|_| SQL)?
        != "ok"
    {
        return Err(SQL);
    }
    Ok(db)
}

#[derive(Deserialize)]
struct Snapshot {
    format: u32,
    db_file: String,
    db_size: u64,
    db_sha256: String,
    config_file: Option<String>,
    config_sha256: Option<String>,
}

fn system(
    state: &AppState,
    live: &Connection,
    dir: &Path,
    manifest: &CenterManifest,
    report: &mut Report,
) -> Check<&'static str> {
    let raw = read_small(&dir.join("snapshot.json"))?;
    let snap: Snapshot = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
    let fingerprint = backup::snapshot_key_fingerprint(&raw).map_err(|_| INVALID)?;
    if !manifest.target_id.is_empty()
        || snap.format != 1
        || snap.db_file != "zaook.db"
        || manifest.entries.len() != 2 + usize::from(snap.config_file.is_some())
        || manifest
            .entries
            .first()
            .is_none_or(|m| m.name != "snapshot.json")
    {
        return Err(INVALID);
    }
    let path = dir.join("zaook.db");
    let (size, digest) = hash_file(&path).map_err(|_| INVALID)?;
    if snap.db_size != size || snap.db_sha256 != digest {
        return Err("系统快照内层数据库大小或 SHA-256 不匹配");
    }
    let config_diff = match (snap.config_file.as_deref(), snap.config_sha256) {
        (None, None) => "归档未含配置文件",
        (Some("config.toml"), Some(expected)) => {
            let bytes = read_small(&dir.join("config.toml"))?;
            if hash_bytes(&bytes) != expected {
                return Err(INVALID);
            }
            let cfg: Config = toml::from_str(std::str::from_utf8(&bytes).map_err(|_| INVALID)?)
                .map_err(|_| "归档配置不是有效的 TOML")?;
            cfg.validate().map_err(|_| "归档配置校验失败")?;
            report.checks.push("配置摘要、TOML 与配置项校验通过".into());
            match read_small(&state.config_path) {
                Ok(current) if current == bytes => "配置文件相同",
                Ok(_) => "配置文件已变化",
                Err(_) => "当前配置文件不可比较",
            }
        }
        _ => return Err(INVALID),
    };
    let db = integrity(&path)?;
    crate::db::ensure_current_schema(&db).map_err(|_| "系统库架构与当前面板不兼容")?;
    let mut fk = db.prepare("PRAGMA foreign_key_check").map_err(|_| SQL)?;
    if fk.exists([]).map_err(|_| SQL)? {
        return Err("系统库外键检查失败");
    }
    report
        .checks
        .push("内层数据库摘要、SQLite integrity_check、外键和面板架构校验通过".into());
    let counts = |db: &Connection| {
        db.query_row("SELECT (SELECT COUNT(*) FROM users),(SELECT COUNT(*) FROM websites),(SELECT COUNT(*) FROM database_instances),(SELECT COUNT(*) FROM cron_jobs)",[],|r|Ok([r.get::<_,i64>(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))
    };
    let before = counts(&db).map_err(|_| SQL)?;
    let now = counts(live).map_err(|_| METADATA)?;
    report.difference = format!(
        "系统记录数（归档 → 当前）：用户 {} → {}，站点 {} → {}，数据库实例 {} → {}，计划任务 {} → {}；{config_diff}。仅比较数量，不比较行内容。",
        before[0], now[0], before[1], now[1], before[2], now[2], before[3], now[3]
    );
    match fingerprint {
        Some(fp) if backup::current_key_matches(&state.config.storage.db_path, &fp) => report
            .checks
            .push("当前主密钥指纹匹配，未尝试解密业务数据".into()),
        Some(_) => return Err("主密钥缺失或指纹不符，不能确认可恢复"),
        None => {
            report
                .checks
                .push("旧备份缺少主密钥指纹，不能确认加密数据可恢复".into());
            return Ok("needs_attention");
        }
    }
    Ok("succeeded")
}

fn website_check(
    conn: &Connection,
    dir: &Path,
    manifest: &CenterManifest,
    report: &mut Report,
) -> Check<&'static str> {
    let id = parse_id(manifest.target_id.clone()).map_err(|_| INVALID)?;
    let site = archived_site(dir, id).map_err(|_| "站点配置无效或与目标不匹配")?;
    let rendered = website::render_config(&site);
    if read_small(&dir.join("nginx.conf"))? != rendered.as_bytes() {
        return Err("站点配置与归档的 Nginx 配置不一致");
    }
    report
        .checks
        .push("站点配置校验、Nginx 配置离线重建比对通过，未运行 Nginx".into());
    let files = if site.kind == "static" {
        if manifest.entries.iter().any(|e| {
            !matches!(e.name.as_str(), "nginx.conf" | "website.json" | site::TREE)
                && !site::valid_entry(&e.name)
        }) {
            return Err(INVALID);
        }
        let files =
            site::rehearse(dir, manifest).map_err(|_| "站点树路径、文件映射或落盘内容校验失败")?;
        report.checks.push(format!(
            "隔离重建站点目录及 {} 个文件，逐文件回读摘要一致，未授予执行权限",
            files.len()
        ));
        Some(files)
    } else if manifest.entries.len() == 2 {
        None
    } else {
        return Err(INVALID);
    };
    let Some(live) = load_website(conn, id)
        .map_err(|_| METADATA)?
        .filter(|live| {
            live.kind == site.kind
                && live.root_dir == site.root_dir
                && live.created_at == site.created_at
        })
    else {
        report.difference = "站点不存在或身份、类型、根目录已变化，未访问原目录".into();
        return Ok("needs_attention");
    };
    report.difference = if website::render_config(&live) == rendered {
        "面板站点配置渲染结果相同"
    } else {
        "面板站点配置渲染结果已变化"
    }
    .into();
    if let Some(files) = files {
        report.difference.push('；');
        match site::compare(&live, dir, files) {
            Ok(diff) => report.difference.push_str(&diff),
            Err(_) => {
                report
                    .difference
                    .push_str("当前站点目录缺失、不安全、正在变化或超限，无法完整比较");
                return Ok("needs_attention");
            }
        }
    }
    Ok("succeeded")
}

fn database(
    conn: &Connection,
    dir: &Path,
    manifest: &CenterManifest,
    report: &mut Report,
) -> Check<&'static str> {
    let instance: DbInstanceSnapshot =
        serde_json::from_slice(&read_small(&dir.join("database.json"))?).map_err(|_| INVALID)?;
    if parse_id(manifest.target_id.clone()).map_err(|_| INVALID)? != instance.id {
        return Err(INVALID);
    }
    let matched = load_db_instance(conn, instance.id)
        .map_err(|_| METADATA)?
        .is_some_and(|live| instance.same_target(&live));
    report.difference = if matched {
        "当前实例登记信息与归档目标匹配"
    } else {
        "当前实例已删除或目标信息已变化"
    }
    .into();
    if instance.driver != "sqlite" {
        verify_external(&instance, dir, manifest)?;
        report.checks.push(format!("仅校验 {} 的 {} 份导出文件：库名、映射、大小、摘要和文件头；未连接外部数据库、执行 SQL 或验证导入，不能证明可恢复",instance.driver,instance.databases.len()));
        report.difference.push_str("；未比较外部服务数据");
        return Ok("verified_only");
    }
    let files = &manifest.sqlite_files;
    if !instance.databases.is_empty()
        || files.is_empty()
        || files.len() + 1 != manifest.entries.len()
    {
        return Err(INVALID);
    }
    let restored = dir.join(".sqlite");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&restored)
        .map_err(|_| IO)?;
    for (entry, name) in files {
        if !backup::valid_name(name)
            || !sqlite::database_name(name)
            || entry != &format!("sqlite-{name}")
        {
            return Err(INVALID);
        }
        let path = restored.join(name);
        fs::rename(dir.join(entry), &path).map_err(|_| INVALID)?;
        integrity(&path)?;
    }
    report.checks.push(format!(
        "隔离还原 {} 份 SQLite 快照，逐库 integrity_check 通过",
        files.len()
    ));
    report.difference.push_str("；未打开当前业务库或比较行内容");
    if !matched {
        return Ok("needs_attention");
    }
    match sqlite_diff(&instance.database_path, files) {
        Ok(diff) => {
            report.difference.push_str(&diff);
            Ok("succeeded")
        }
        Err(_) => {
            report.difference.push_str("；当前目录无法安全比较");
            Ok("needs_attention")
        }
    }
}

fn sqlite_diff(root: &str, files: &BTreeMap<String, String>) -> Result<String, AppError> {
    let Some(dir) = crate::database::sqlite_directory(root, false)? else {
        return Err(not_found());
    };
    let (mut same, mut added) = (0, 0);
    for (index, item) in fs::read_dir(dir.path())?.enumerate() {
        if index >= MAX_ENTRIES * 4 {
            return Err(not_found());
        }
        let item = item?;
        let name = item.file_name().into_string().map_err(|_| not_found())?;
        if sqlite::database_name(&name) {
            if !item.file_type()?.is_file() {
                return Err(not_found());
            }
            if files.contains_key(&format!("sqlite-{name}")) {
                same += 1;
            } else {
                added += 1;
            }
        }
    }
    Ok(format!(
        "；按文件名比较：当前新增 {added}、缺少 {}、同名 {same} 份",
        files.len() - same
    ))
}

fn verify_external(
    instance: &DbInstanceSnapshot,
    dir: &Path,
    manifest: &CenterManifest,
) -> Check<()> {
    let mysql = match instance.driver.as_str() {
        "mysql" => true,
        "postgresql" => false,
        _ => return Err(INVALID),
    };
    let names = &instance.databases;
    remote::validate_names(mysql, names).map_err(|_| INVALID)?;
    if names.is_empty()
        || !manifest.sqlite_files.is_empty()
        || manifest.entries.len() != names.len() + 1
    {
        return Err(INVALID);
    }
    for index in 0..names.len() {
        let mut file =
            backup_file(&dir.join(remote::entry_name(mysql, index))).map_err(|_| INVALID)?;
        let mut head = [0; 256];
        let n = file.read(&mut head).map_err(|_| IO)?;
        let valid = if mysql {
            let text = head[..n].trim_ascii_start();
            text.starts_with(b"--")
                || text.starts_with(b"/*")
                || text.starts_with(b"SET ")
                || text.starts_with(b"CREATE ")
        } else {
            n > 10 && head.starts_with(b"PGDMP")
        };
        if !valid {
            return Err("数据库导出文件为空或文件头异常");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_is_never_imported_and_invalid_sqlite_cannot_pass_integrity() {
        let dir = std::env::temp_dir().join(random_hex(12));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let _guard = StagingGuard(dir.clone());
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE database_instances(id INTEGER PRIMARY KEY);")
            .unwrap();
        let db = DbInstanceSnapshot {
            id: 8,
            name: "example".into(),
            driver: "mysql".into(),
            host: "example.invalid".into(),
            port: 3306,
            username: "user".into(),
            password: String::new(),
            database_path: String::new(),
            databases: vec!["shop".into()],
            created_at: 1,
            updated_at: 1,
        };
        let entries = vec![
            EntrySource::from_bytes("database.json".into(), serde_json::to_vec(&db).unwrap()),
            EntrySource::from_bytes(
                "mysql-0.sql".into(),
                b"-- dump\nDROP TABLE database_instances;".to_vec(),
            ),
        ];
        let manifest = CenterManifest {
            format: 1,
            kind: "database".into(),
            target_id: "8".into(),
            panel_version: "1".into(),
            created_at: 1,
            entries: entries.iter().map(EntrySource::meta).collect(),
            sqlite_files: BTreeMap::new(),
        };
        let archive = dir.join("backup.tar.gz");
        let size_bytes = write_archive(&archive, &manifest, &entries).unwrap();
        let job = BackupJob {
            id: 1,
            kind: "database".into(),
            target_id: "8".into(),
            name: "example".into(),
            filename: "backup.tar.gz".into(),
            size_bytes,
            status: "completed".into(),
            created_at: 1,
            finished_at: Some(1),
            note: String::new(),
        };
        let stage = dir.join("stage");
        fs::create_dir(&stage).unwrap();
        let parsed = extract_from(open_archive(&archive).unwrap(), &stage).unwrap();
        let mut report = Report::new(&job, false);
        assert_eq!(
            database(&conn, &stage, &parsed, &mut report),
            Ok("verified_only")
        );
        assert!(report.checks[0].contains("不能证明可恢复"));
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("DROP TABLE")
        );
        let file = stage.join("mysql-0.sql");
        fs::write(&file, []).unwrap();
        assert!(database(&conn, &stage, &parsed, &mut report).is_err());
        assert!(integrity(&file).is_err());
        let mut invalid = [0u8; 512];
        invalid[..16].copy_from_slice(b"SQLite format 3\0");
        fs::write(&file, invalid).unwrap();
        assert!(integrity(&file).is_err());
    }
}
