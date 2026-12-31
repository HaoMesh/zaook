//! A panel instance denotes a server, not a database named after its display label.
use super::*;
use crate::database::{DatabasePaths, decrypt_password};
use std::{
    collections::BTreeSet,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};

const DEADLINE: Duration = Duration::from_secs(300);
const LIST_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy)]
enum Tool {
    Mysql,
    MysqlDump,
    MariaDump,
    Psql,
    PgDump,
    PgRestore,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Self::Mysql => "mysql",
            Self::MysqlDump => "mysqldump",
            Self::MariaDump => "mariadb-dump",
            Self::Psql => "psql",
            Self::PgDump => "pg_dump",
            Self::PgRestore => "pg_restore",
        }
    }

    fn path(self) -> PathBuf {
        let var = match self {
            Self::Mysql => return DatabasePaths::from_env().mysql_bin,
            Self::Psql => return DatabasePaths::from_env().psql_bin,
            Self::MysqlDump => "ZAOOK_MYSQLDUMP_BIN",
            Self::MariaDump => "ZAOOK_MARIADB_DUMP_BIN",
            Self::PgDump => "ZAOOK_PG_DUMP_BIN",
            Self::PgRestore => "ZAOOK_PG_RESTORE_BIN",
        };
        std::env::var_os(var).map_or_else(|| self.name().into(), PathBuf::from)
    }
}

struct Client<'a> {
    db: &'a DbInstanceSnapshot,
    password: String,
    started: Instant,
    mysql: bool,
}

impl<'a> Client<'a> {
    fn new(state: &AppState, db: &'a DbInstanceSnapshot) -> Result<Self, AppError> {
        let mysql = match db.driver.as_str() {
            "mysql" => true,
            "postgresql" => false,
            _ => return Err(invalid("invalid_driver", "不支持的数据库驱动")),
        };
        let password = decrypt_password(&state.db.secret_store()?, &db.password)?;
        Ok(Self {
            db,
            password,
            started: Instant::now(),
            mysql,
        })
    }

    fn command(&self, tool: Tool) -> Command {
        let mut cmd = Command::new(tool.path());
        cmd.env_remove("ZAOOK_MASTER_KEY")
            .env_remove("MYSQL_PWD")
            .env_remove("PGPASSWORD")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let port = self.db.port.to_string();
        if self.mysql {
            cmd.args([
                "--no-defaults",
                "--protocol=TCP",
                "-h",
                &self.db.host,
                "-P",
                &port,
                "-u",
                &self.db.username,
            ])
            .env("MYSQL_PWD", &self.password);
        } else {
            cmd.args([
                "-w",
                "-h",
                &self.db.host,
                "-p",
                &port,
                "-U",
                &self.db.username,
            ])
            .env("PGPASSWORD", &self.password);
        }
        cmd
    }

    fn list(&self, staging: &Path) -> Result<Vec<String>, AppError> {
        let tool = if self.mysql { Tool::Mysql } else { Tool::Psql };
        let mut cmd = self.command(tool);
        // Hex-encode names server-side so embedded newlines cannot become extra targets.
        if self.mysql {
            cmd.args(["-N", "-B", "-e", "SELECT HEX(SCHEMA_NAME) FROM information_schema.SCHEMATA WHERE LOWER(SCHEMA_NAME) NOT IN ('mysql','sys','information_schema','performance_schema') ORDER BY SCHEMA_NAME"]);
        } else {
            cmd.args(["-X", "-At", "-v", "ON_ERROR_STOP=1", "-d", "postgres", "-c", "SELECT encode(convert_to(datname,'UTF8'),'hex') FROM pg_database WHERE NOT datistemplate ORDER BY datname"]);
        }
        let path = staging.join(".database-list");
        cmd.stdout(private_file(&path)?);
        run(tool, cmd, self.started, LIST_BYTES)?;
        let raw = fs::read_to_string(path)?;
        let names = raw
            .lines()
            .map(|line| {
                hex::decode(line)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .ok_or_else(invalid_list)
            })
            .collect::<Result<Vec<_>, _>>()?;
        validate_names(self.mysql, &names)?;
        Ok(names)
    }
}

pub(super) fn validate_names(mysql: bool, names: &[String]) -> Result<(), AppError> {
    let mut unique = BTreeSet::new();
    let reserved: &[&str] = if mysql {
        &["mysql", "sys", "information_schema", "performance_schema"]
    } else {
        &["template0", "template1"]
    };
    if names.len() >= MAX_ENTRIES
        || names.iter().any(|name| {
            name.is_empty()
                || name.len() > if mysql { 64 } else { 63 }
                || name.starts_with('-')
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
                || reserved.iter().any(|s| name.eq_ignore_ascii_case(s))
                || !unique.insert(name)
        })
    {
        return Err(invalid_list());
    }
    Ok(())
}

pub(super) fn entry_name(mysql: bool, index: usize) -> String {
    if mysql {
        format!("mysql-{index}.sql")
    } else {
        format!("postgresql-{index}.dump")
    }
}

impl Client<'_> {
    fn export(&self, tool: Tool, name: &str, file: File, limit: u64) -> Result<(), AppError> {
        let mut cmd = self.command(tool);
        if self.mysql {
            cmd.args([
                "--single-transaction",
                "--quick",
                "--hex-blob",
                "--routines",
                "--events",
                "--triggers",
                "--skip-lock-tables",
                "--",
                name,
            ]);
        } else {
            cmd.args(["--format=custom", "--no-acl", "--dbname", name]);
        }
        cmd.stdout(file);
        run(tool, cmd, self.started, limit)
    }

    fn create(&self, name: &str) -> Result<(), AppError> {
        // Names have already passed the strict identifier whitelist above.
        let tool = if self.mysql { Tool::Mysql } else { Tool::Psql };
        let mut cmd = self.command(tool);
        if self.mysql {
            cmd.args(["-e", &format!("CREATE DATABASE `{name}`")]);
        } else {
            cmd.args([
                "-X",
                "-v",
                "ON_ERROR_STOP=1",
                "-d",
                "postgres",
                "-c",
                &format!("CREATE DATABASE \"{name}\""),
            ]);
        }
        run(tool, cmd, self.started, 0)
    }

    fn import(&self, name: &str, file: File) -> Result<(), AppError> {
        let tool = if self.mysql {
            Tool::Mysql
        } else {
            Tool::PgRestore
        };
        let mut cmd = self.command(tool);
        if self.mysql {
            cmd.args(["--binary-mode", "--local-infile=0", "--database", name]);
        } else {
            cmd.args([
                "--clean",
                "--if-exists",
                "--single-transaction",
                "--no-owner",
                "--no-acl",
                "--dbname",
                name,
            ]);
        }
        cmd.stdin(file);
        run(tool, cmd, self.started, 0)
    }
}

fn invalid_list() -> AppError {
    invalid(
        "backup_database_list",
        "数据库列表无效、名称不安全或数量超限",
    )
}

// No pipes to fill or collect: STDOUT is a private file capped in the child;
// STDERR is discarded because diagnostics can echo secrets and SQL row values.
fn run(tool: Tool, mut cmd: Command, started: Instant, limit: u64) -> Result<(), AppError> {
    let name = tool.name();
    if limit != 0 {
        // SAFETY: setrlimit is async-signal-safe; the closure uses only stack data.
        unsafe {
            cmd.pre_exec(move || {
                let cap = limit as libc::rlim_t;
                let bound = libc::rlimit {
                    rlim_cur: cap,
                    rlim_max: cap,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &bound) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let timeout = || {
        AppError::api(
            StatusCode::GATEWAY_TIMEOUT,
            "database_timeout",
            format!("{name} 执行超时"),
        )
    };
    if started.elapsed() >= DEADLINE {
        return Err(timeout());
    }
    let mut child = cmd.spawn().map_err(|e| {
        let code = if e.kind() == io::ErrorKind::NotFound {
            "backup_tool_missing"
        } else {
            "driver_unavailable"
        };
        AppError::api(
            StatusCode::SERVICE_UNAVAILABLE,
            code,
            format!("无法执行 {name}，请检查安装和执行权限"),
        )
    })?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                return Err(AppError::api(
                    StatusCode::CONFLICT,
                    "database_command_failed",
                    format!("{name} 执行失败，请检查连接、权限、工具版本及备份大小限制"),
                ));
            }
            Ok(None) if started.elapsed() < DEADLINE => {
                std::thread::sleep(Duration::from_millis(10))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                return Err(timeout());
            }
        }
    }
}

pub(super) fn dump(
    state: &AppState,
    db: &DbInstanceSnapshot,
    staging: &Path,
    entries: &mut Vec<EntrySource>,
) -> Result<Vec<String>, AppError> {
    let client = Client::new(state, db)?;
    let names = client.list(staging)?;
    let mut tool = if client.mysql {
        Tool::MysqlDump
    } else {
        Tool::PgDump
    };
    let mut remaining = MAX_ARCHIVE_BYTES;
    for (index, name) in names.iter().enumerate() {
        let entry = entry_name(client.mysql, index);
        let path = staging.join(&entry);
        let limit = remaining.min(MAX_ENTRY_BYTES);
        if limit == 0 {
            return Err(invalid("backup_too_large", "数据库备份过大"));
        }
        let file = private_file(&path)?;
        if let Err(e) = client.export(tool, name, file, limit) {
            if !matches!(tool, Tool::MysqlDump) || e.code() != "backup_tool_missing" {
                return Err(e);
            }
            tool = Tool::MariaDump;
            fs::remove_file(&path)?;
            client.export(tool, name, private_file(&path)?, limit)?;
        }
        let source = EntrySource::from_file(entry, path)?;
        if source.size == 0 || source.size > limit {
            return Err(invalid(
                "backup_dump_invalid",
                "数据库导出内容为空或超过限制",
            ));
        }
        remaining -= source.size;
        entries.push(source);
    }
    Ok(names)
}

pub(super) fn restore(
    state: &AppState,
    db: &DbInstanceSnapshot,
    names: &[String],
    staging: &Path,
    manifest: &CenterManifest,
) -> Result<(), AppError> {
    let client = Client::new(state, db)?;
    validate_names(client.mysql, names)?;
    if names.is_empty()
        || !manifest.sqlite_files.is_empty()
        || manifest.entries.len() != names.len() + 1
    {
        return Err(invalid(
            "backup_dump_missing",
            "归档缺少数据库导出内容，无法恢复",
        ));
    }
    for index in 0..names.len() {
        let entry = entry_name(client.mysql, index);
        if !manifest
            .entries
            .iter()
            .any(|e| e.name == entry && e.size_bytes > 0)
        {
            return Err(invalid(
                "backup_dump_missing",
                "归档缺少数据库导出内容，无法恢复",
            ));
        }
    }
    if !client.mysql {
        let mut probe = Command::new(Tool::PgRestore.path());
        probe
            .arg("--version")
            .env_remove("ZAOOK_MASTER_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        run(Tool::PgRestore, probe, client.started, 0)?;
    }
    let existing = client.list(staging)?;
    for (index, name) in names.iter().enumerate() {
        if !existing.contains(name) {
            client.create(name)?;
        }
        client.import(
            name,
            backup_file(&staging.join(entry_name(client.mysql, index)))?,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_not_archived_or_passed_in_arguments() {
        let db = DbInstanceSnapshot {
            id: 1,
            name: "label".into(),
            driver: "mysql".into(),
            host: "localhost".into(),
            port: 3306,
            username: "app".into(),
            password: "secret'$(value)".into(),
            database_path: String::new(),
            databases: Vec::new(),
            created_at: 1,
            updated_at: 1,
        };
        assert!(!serde_json::to_string(&db).unwrap().contains("secret"));
        for (tool, mysql, env) in [
            (Tool::MysqlDump, true, "MYSQL_PWD"),
            (Tool::PgRestore, false, "PGPASSWORD"),
        ] {
            let client = Client {
                db: &db,
                password: db.password.clone(),
                started: Instant::now(),
                mysql,
            };
            let cmd = client.command(tool);
            assert!(
                !cmd.get_args()
                    .any(|v| v.to_string_lossy().contains("secret"))
            );
            assert!(
                cmd.get_envs()
                    .any(|(k, v)| k == env && v == Some(db.password.as_ref()))
            );
            for bad in ["bad;cmd", "--help", "db=other", "a\nb"] {
                assert!(validate_names(mysql, &[bad.into()]).is_err());
            }
        }
    }

    #[test]
    fn absent_and_failing_tools_report_only_safe_diagnostics() {
        let mut missing = Command::new(std::env::temp_dir().join(random_hex(20)));
        missing.env("MYSQL_PWD", "secret");
        let error = run(Tool::MysqlDump, missing, Instant::now(), 0).unwrap_err();
        assert_eq!(error.code(), "backup_tool_missing");
        assert!(error.to_string().contains("mysqldump"));
        assert!(!error.to_string().contains("secret"));
        let error = run(Tool::PgDump, Command::new("/bin/false"), Instant::now(), 0).unwrap_err();
        assert_eq!(error.code(), "database_command_failed");
        let error = run(
            Tool::PgDump,
            Command::new("/bin/true"),
            Instant::now() - DEADLINE,
            0,
        )
        .unwrap_err();
        assert_eq!(error.code(), "database_timeout");
    }
}
