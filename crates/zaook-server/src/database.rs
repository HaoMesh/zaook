//! 数据库管理：实例元数据存于面板 SQLite，远端操作只调用固定参数的客户端。
//! 客户端命令与 SQLite 默认目录均可由环境变量覆盖，便于测试与定制部署。
//! SQLite 建库、列库、删库直接管理文件，不依赖 sqlite3 客户端。

use std::{
    fs, io,
    net::IpAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{delete, get, post, put},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    audit::sanitize_text,
    auth::now_unix,
    db::Db,
    error::AppError,
    files::Directory,
    secret::SecretStore,
};

fn secret_store(state: &AppState) -> Result<SecretStore, AppError> {
    let dir = state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    SecretStore::open(dir)
}

pub(crate) fn decrypt_password(secrets: &SecretStore, stored: &str) -> Result<String, AppError> {
    if stored.is_empty() {
        Ok(String::new())
    } else if stored.starts_with("v1:") {
        secrets.decrypt(stored)
    } else {
        Ok(stored.to_string())
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/databases", get(list).post(create))
        .route("/databases/{id}", put(update).delete(remove))
        .route("/databases/{id}/test", post(test_connection))
        .route(
            "/databases/{id}/databases",
            get(list_databases).post(create_database),
        )
        .route("/databases/{id}/databases/{name}", delete(drop_database))
}

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid("bad_request", "请求内容格式错误")
}

fn not_found() -> AppError {
    AppError::api(StatusCode::NOT_FOUND, "not_found", "数据库实例不存在")
}

fn database_exists() -> AppError {
    invalid("database_name_exists", "数据库名称已存在")
}

fn invalid_path() -> AppError {
    invalid(
        "invalid_path",
        "SQLite 目录必须为安全的绝对路径，不能包含空白、上级目录或软链接",
    )
}

fn protected() -> AppError {
    invalid("protected_database", "不能删除系统数据库")
}

fn test_error(message: impl Into<String>) -> AppError {
    let message: String = message.into().chars().take(300).collect();
    AppError::api(StatusCode::BAD_REQUEST, "database_test_failed", message)
}

/// 客户端 stderr 可能回显密码或完整命令行；逐词清理敏感值后再截断为单行摘要。
fn clean_client_error(raw: &str, password: &str) -> String {
    let mut text = raw.trim().to_string();
    if !password.is_empty() {
        text = text.replace(password, "***");
    }
    let text = text
        .split_whitespace()
        .map(|word| {
            let upper = word.to_ascii_uppercase();
            if upper.starts_with("MYSQL_PWD=")
                || upper.starts_with("PGPASSWORD=")
                || upper.starts_with("PASSWORD=")
                || upper.starts_with("PASSWORD:")
            {
                "***".to_string()
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let text = sanitize_text(&text);
    let text = if !password.is_empty() {
        text.replace(password, "***")
    } else {
        text
    };
    text.chars().take(300).collect()
}

fn driver_name(driver: &str) -> &'static str {
    match driver {
        "mysql" => "MySQL",
        "postgresql" => "PostgreSQL",
        "sqlite" => "SQLite",
        _ => "数据库",
    }
}

// ---------------------------------------------------------------------------
// 路径与数据模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct DatabasePaths {
    pub mysql_bin: PathBuf,
    pub psql_bin: PathBuf,
    pub sqlite3_bin: PathBuf,
    pub sqlite_dir: PathBuf,
}

impl DatabasePaths {
    pub fn from_env() -> Self {
        let path = |key: &str, default: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(default))
        };
        Self {
            mysql_bin: path("ZAOOK_MYSQL_BIN", "mysql"),
            psql_bin: path("ZAOOK_PSQL_BIN", "psql"),
            sqlite3_bin: path("ZAOOK_SQLITE3_BIN", "sqlite3"),
            sqlite_dir: path("ZAOOK_DB_SQLITE_DIR", "/var/lib/zaook/sqlite"),
        }
    }
}

#[derive(Default, Serialize)]
pub struct DriverStatus {
    pub available: bool,
    pub version: String,
}

#[derive(Serialize)]
pub struct DriversStatus {
    pub mysql: DriverStatus,
    pub postgresql: DriverStatus,
    pub sqlite: DriverStatus,
}

#[derive(Serialize)]
struct DatabaseList {
    drivers: DriversStatus,
    items: Vec<DatabaseInstance>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DatabaseInput {
    name: String,
    driver: String,
    host: String,
    port: Option<i64>,
    username: String,
    password: String,
    database_path: String,
}

#[derive(Serialize)]
pub(crate) struct DatabaseInstance {
    id: i64,
    name: String,
    driver: String,
    host: String,
    port: u16,
    username: String,
    #[serde(skip_serializing)]
    password: String,
    has_password: bool,
    database_path: String,
    created_at: i64,
    updated_at: i64,
}

impl DatabaseInstance {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Deserialize, Serialize)]
struct DatabaseEntry {
    #[serde(default)]
    name: String,
}

#[derive(Serialize)]
struct EntryList {
    items: Vec<DatabaseEntry>,
}

#[derive(Debug, Serialize)]
struct TestResult {
    ok: bool,
    latency_ms: u64,
    message: String,
}

// ---------------------------------------------------------------------------
// 校验
// ---------------------------------------------------------------------------

fn valid_name(name: &str, extra: &[u8]) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || extra.contains(&b))
}

fn valid_host(host: &str) -> bool {
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    host.len() <= 253
        && host.bytes().any(|b| b.is_ascii_alphabetic())
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4095
        && !path.contains("..")
        && path.split('/').all(|part| {
            part != "."
                && part.len() <= 255
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn validate_input(
    mut input: DatabaseInput,
    paths: &DatabasePaths,
) -> Result<DatabaseInstance, AppError> {
    if !valid_name(&input.name, b"-") {
        return Err(invalid(
            "invalid_name",
            "实例名称需为 1-64 位字母、数字、下划线或连字符",
        ));
    }
    let port = match input.driver.as_str() {
        "mysql" | "postgresql" => {
            if !valid_host(&input.host) {
                return Err(invalid("invalid_host", "请填写有效的主机名或 IP 地址"));
            }
            if !valid_name(&input.username, b".@-") {
                return Err(invalid(
                    "invalid_username",
                    "用户名需为 1-64 位字母、数字或 _.@-",
                ));
            }
            if input.password.chars().any(char::is_control) {
                return Err(invalid("invalid_password", "密码不能包含控制字符"));
            }
            input.database_path.clear();
            let default = if input.driver == "mysql" { 3306 } else { 5432 };
            let port = input.port.unwrap_or(default);
            if !(1..=65535).contains(&port) {
                return Err(invalid("invalid_port", "端口需为 1-65535 的整数"));
            }
            port as u16
        }
        "sqlite" => {
            if input.database_path.is_empty() {
                input.database_path = paths
                    .sqlite_dir
                    .to_str()
                    .ok_or_else(invalid_path)?
                    .to_owned();
            }
            if !valid_path(&input.database_path) {
                return Err(invalid_path());
            }
            input.host.clear();
            input.username.clear();
            input.password.clear();
            0
        }
        _ => {
            return Err(invalid(
                "invalid_driver",
                "驱动仅支持 mysql、postgresql 或 sqlite",
            ));
        }
    };
    let now = now_unix();
    Ok(DatabaseInstance {
        id: 0,
        name: input.name,
        driver: input.driver,
        host: input.host,
        port,
        username: input.username,
        has_password: !input.password.is_empty(),
        password: input.password,
        database_path: input.database_path,
        created_at: now,
        updated_at: now,
    })
}

enum Operation {
    List,
    Test,
    Create(String),
    Drop(String),
}

impl Operation {
    fn validate(&self, driver: &str) -> Result<(), AppError> {
        let name = match self {
            Self::List | Self::Test => return Ok(()),
            Self::Create(name) | Self::Drop(name) => name,
        };
        if !valid_name(name, b"") {
            return Err(invalid(
                "invalid_database",
                "库名需为 1-64 位字母、数字或下划线",
            ));
        }
        // PostgreSQL 默认会静默截断过长的标识符，不能让删库命中另一个库。
        if driver == "postgresql" && name.len() > 63 {
            return Err(invalid("invalid_database", "PostgreSQL 库名不能超过 63 位"));
        }
        if matches!(self, Self::Drop(_)) {
            let reserved: &[&str] = match driver {
                "mysql" => &["mysql", "information_schema", "performance_schema", "sys"],
                "postgresql" => &["postgres", "template0", "template1"],
                _ => &[],
            };
            if reserved.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                return Err(protected());
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 客户端探测与命令
// ---------------------------------------------------------------------------

fn probe_driver(bin: &Path) -> DriverStatus {
    // 模块健康检查是同步接口。--version 输出很短，先限时等待，再读取首行。
    let Ok(mut child) = Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return DriverStatus::default();
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return DriverStatus::default(),
            Ok(None) if started.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return DriverStatus::default();
            }
        }
    }
    let Ok(output) = child.wait_with_output() else {
        return DriverStatus::default();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let version = sanitize_text(text.lines().next().unwrap_or_default().trim())
        .chars()
        .take(160)
        .collect::<String>();
    DriverStatus {
        available: !version.is_empty(),
        version,
    }
}

pub fn drivers_status(paths: &DatabasePaths) -> DriversStatus {
    DriversStatus {
        mysql: probe_driver(&paths.mysql_bin),
        postgresql: probe_driver(&paths.psql_bin),
        sqlite: probe_driver(&paths.sqlite3_bin),
    }
}

fn database_command(
    paths: &DatabasePaths,
    instance: &DatabaseInstance,
    op: &Operation,
) -> Result<Command, AppError> {
    op.validate(&instance.driver)?;
    let port = instance.port.to_string();
    let host = instance.host.as_str();
    let user = instance.username.as_str();
    let mut cmd = match instance.driver.as_str() {
        "mysql" => {
            let sql = match op {
                Operation::List => "SHOW DATABASES".to_string(),
                Operation::Test => "SELECT 1".to_string(),
                Operation::Create(name) => format!("CREATE DATABASE `{name}`"),
                Operation::Drop(name) => format!("DROP DATABASE `{name}`"),
            };
            let mut cmd = Command::new(&paths.mysql_bin);
            cmd.args([
                "--protocol=TCP",
                "-h",
                host,
                "-P",
                &port,
                "-u",
                user,
                "-N",
                "-B",
                "-e",
                &sql,
            ])
            .env("MYSQL_PWD", &instance.password);
            cmd
        }
        "postgresql" => {
            let sql = match op {
                Operation::List => {
                    "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname"
                        .to_string()
                }
                Operation::Test => "SELECT 1".to_string(),
                Operation::Create(name) => format!(r#"CREATE DATABASE "{name}""#),
                Operation::Drop(name) => format!(r#"DROP DATABASE "{name}""#),
            };
            let mut cmd = Command::new(&paths.psql_bin);
            cmd.args([
                "-h",
                host,
                "-p",
                &port,
                "-U",
                user,
                "-d",
                "postgres",
                "-At",
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
                &sql,
            ])
            .env("PGPASSWORD", &instance.password);
            cmd
        }
        _ => return Err(invalid("invalid_driver", "不支持的数据库客户端")),
    };
    cmd.stdin(Stdio::null());
    Ok(cmd)
}

async fn run_command(cmd: Command, password: &str, limit: Duration) -> Result<String, AppError> {
    let mut cmd = tokio::process::Command::from(cmd);
    let output = tokio::time::timeout(limit, cmd.kill_on_drop(true).output())
        .await
        .map_err(|_| {
            AppError::api(
                StatusCode::GATEWAY_TIMEOUT,
                "database_timeout",
                "数据库命令执行超时",
            )
        })?
        .map_err(|_| {
            AppError::api(
                StatusCode::SERVICE_UNAVAILABLE,
                "driver_unavailable",
                "无法执行数据库客户端，请检查安装与权限",
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = clean_client_error(&stderr, password);
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "database_command_failed",
            format!("数据库命令执行失败（{}）：{detail}", output.status),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---------------------------------------------------------------------------
// SQLite 文件管理
// ---------------------------------------------------------------------------

const SQLITE_EXTENSIONS: [&str; 3] = ["db", "sqlite", "sqlite3"];

/// 逐级固定目录句柄，不跟随中间或最后一级软链接。
pub(crate) fn sqlite_directory(path: &str, create: bool) -> Result<Option<Directory>, AppError> {
    if !valid_path(path) {
        return Err(invalid_path());
    }
    let mut dir = Directory::open(Path::new("/"))?;
    for name in Path::new(path).iter().skip(1) {
        let child = dir.child(name);
        dir = match Directory::open(&child) {
            Ok(next) => next,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                fs::create_dir_all(&child)?;
                Directory::open(&child).map_err(|_| invalid_path())?
            }
            Err(_) => return Err(invalid_path()),
        };
    }
    Ok(Some(dir))
}

fn sqlite_entries(dir: &Directory) -> Result<Vec<DatabaseEntry>, AppError> {
    let mut items = Vec::new();
    for entry in fs::read_dir(dir.path())? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some((stem, ext)) = name.to_str().and_then(|s| s.rsplit_once('.'))
            && !stem.is_empty()
            && SQLITE_EXTENSIONS.contains(&ext)
            && entry.file_type()?.is_file()
        {
            items.push(DatabaseEntry {
                name: stem.to_owned(),
            });
        }
    }
    items.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

fn sqlite_operation(
    path: &str,
    op: Operation,
    panel_db: &Path,
) -> Result<Vec<DatabaseEntry>, AppError> {
    op.validate("sqlite")?;
    let missing = || AppError::api(StatusCode::NOT_FOUND, "not_found", "数据库不存在");
    let Some(dir) = sqlite_directory(path, matches!(op, Operation::Create(_)))? else {
        return if matches!(op, Operation::List) {
            Ok(Vec::new())
        } else {
            Err(missing())
        };
    };
    let name = match &op {
        Operation::List | Operation::Test => return sqlite_entries(&dir),
        Operation::Create(name) | Operation::Drop(name) => name,
    };
    let mut found = None;
    for ext in SQLITE_EXTENSIONS {
        let file = dir.child(format!("{name}.{ext}").as_ref());
        let meta = match fs::symlink_metadata(&file) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if matches!(op, Operation::Create(_)) {
            return Err(database_exists());
        }
        if !meta.is_file() {
            return Err(invalid_path());
        }
        if found.is_some() {
            return Err(invalid(
                "ambiguous_database",
                "目录中存在多个同名数据库，无法确定要删除的文件",
            ));
        }
        if fs::metadata(panel_db).is_ok_and(|db| db.dev() == meta.dev() && db.ino() == meta.ino()) {
            return Err(protected());
        }
        found = Some(file);
    }
    if let Operation::Create(name) = op {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.child(format!("{name}.db").as_ref()))
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    database_exists()
                } else {
                    e.into()
                }
            })?;
    } else {
        fs::remove_file(found.ok_or_else(missing)?)?;
    }
    Ok(Vec::new())
}

/// 测试 SQLite 目录是否存在、为目录且可读；列出一次目录即完成探测，不创建任何文件。
fn sqlite_test(path: &str) -> Result<(), AppError> {
    let dir = match sqlite_directory(path, false) {
        Ok(Some(dir)) => dir,
        Ok(None) => return Err(test_error(format!("SQLite 目录不存在：{path}"))),
        Err(err) => {
            let detail = clean_client_error(&err.to_string(), "");
            return Err(test_error(format!("SQLite 目录不可访问：{detail}")));
        }
    };
    if let Err(err) = sqlite_entries(&dir) {
        let detail = clean_client_error(&err.to_string(), "");
        return Err(test_error(format!("SQLite 目录不可读：{detail}")));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 实例持久化
// ---------------------------------------------------------------------------

fn row_to_instance(row: &rusqlite::Row<'_>) -> rusqlite::Result<DatabaseInstance> {
    let password: String = row.get("password")?;
    Ok(DatabaseInstance {
        id: row.get("id")?,
        name: row.get("name")?,
        driver: row.get("driver")?,
        host: row.get("host")?,
        port: row.get("port")?,
        username: row.get("username")?,
        has_password: !password.is_empty(),
        password,
        database_path: row.get("database_path")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

async fn list_instances(db: &Db) -> Result<Vec<DatabaseInstance>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare("SELECT * FROM database_instances ORDER BY id")?;
        let rows = stmt.query_map([], row_to_instance)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
    .await
}

pub(crate) async fn instance_name(db: &Db, id: i64) -> Result<Option<String>, AppError> {
    db.with_conn(move |conn| {
        Ok(conn
            .query_row(
                "SELECT name FROM database_instances WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    })
    .await
}

pub(crate) async fn get_instance(
    db: &Db,
    id: i64,
    secrets: &SecretStore,
) -> Result<DatabaseInstance, AppError> {
    let mut instance = db
        .with_conn(move |conn| {
            conn.query_row(
                "SELECT * FROM database_instances WHERE id = ?1",
                [id],
                row_to_instance,
            )
            .optional()?
            .ok_or_else(not_found)
        })
        .await?;
    instance.password = decrypt_password(secrets, &instance.password)?;
    Ok(instance)
}

async fn save_instance(
    db: &Db,
    id: Option<i64>,
    instance: DatabaseInstance,
    secrets: &SecretStore,
) -> Result<DatabaseInstance, AppError> {
    let plain = instance.password.clone();
    let stored = if plain.is_empty() {
        String::new()
    } else {
        secrets.encrypt(&plain)?
    };
    let mut saved = db
        .with_conn(move |conn| {
        // 用同一条语句保留原密码、创建时间并取得最终记录，避免先读再写覆盖并发更新。
        let sql = if id.is_some() {
            "UPDATE database_instances SET name = ?2, driver = ?3, host = ?4, port = ?5,
                    username = ?6, password = CASE WHEN ?7 = '' THEN password ELSE ?7 END,
                    database_path = ?8, updated_at = ?9
             WHERE id = ?1 RETURNING *"
        } else {
            "INSERT INTO database_instances
             (id, name, driver, host, port, username, password, database_path, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9) RETURNING *"
        };
        conn.query_row(
            sql,
            params![
                id,
                instance.name,
                instance.driver,
                instance.host,
                instance.port,
                instance.username,
                stored,
                instance.database_path,
                instance.updated_at,
            ],
            row_to_instance,
        )
        .optional()?
        .ok_or_else(not_found)
    })
    .await
    .map_err(|err| match &err {
        AppError::Db(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            invalid("database_name_exists", "实例名称已存在")
        }
        _ => err,
    })?;
    saved.password = decrypt_password(secrets, &saved.password)?;
    Ok(saved)
}

async fn delete_instance(db: &Db, id: i64) -> Result<String, AppError> {
    db.with_conn(move |conn| {
        conn.query_row(
            "DELETE FROM database_instances WHERE id = ?1 RETURNING name",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(not_found)
    })
    .await
}

// ---------------------------------------------------------------------------
// 处理器
// ---------------------------------------------------------------------------

async fn list(access: FileAccess) -> Reply<DatabaseList> {
    let mut items = list_instances(&access.state.db).await?;
    if access.role != "admin" {
        let mut kept = Vec::with_capacity(items.len());
        for instance in items {
            if crate::resource_scope::is_resource_allowed(
                &access.state.db,
                access.user_id,
                &access.role,
                "database",
                &instance.name,
                "read",
            )
            .await?
            {
                kept.push(instance);
            }
        }
        items = kept;
    }
    let drivers = tokio::task::spawn_blocking(|| drivers_status(&DatabasePaths::from_env()))
        .await
        .map_err(|e| AppError::Internal(format!("database.probe: {e}")))?;
    Ok(Json(ApiResponse {
        data: DatabaseList { drivers, items },
    }))
}

async fn create(
    access: FileAccess,
    payload: Result<Json<DatabaseInput>, JsonRejection>,
) -> Reply<DatabaseInstance> {
    save(access, None, payload).await
}

async fn update(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<DatabaseInput>, JsonRejection>,
) -> Reply<DatabaseInstance> {
    save(access, Some(id), payload).await
}

async fn save(
    access: FileAccess,
    id: Option<i64>,
    payload: Result<Json<DatabaseInput>, JsonRejection>,
) -> Reply<DatabaseInstance> {
    let started = Instant::now();
    let action = if id.is_some() {
        "database.update"
    } else {
        "database.create"
    };
    let mut detail = json!({ "id": id });
    let mut target = id.map(|id| format!("database#{id}")).unwrap_or_default();
    let result = async {
        let Json(input) = payload.map_err(bad_request)?;
        let instance = validate_input(input, &DatabasePaths::from_env())?;
        let secrets = secret_store(&access.state)?;
        if let Some(existing_id) = id {
            let old = get_instance(&access.state.db, existing_id, &secrets).await?;
            if !crate::resource_scope::is_resource_allowed(
                &access.state.db,
                access.user_id,
                &access.role,
                "database",
                &old.name,
                "manage",
            )
            .await?
            {
                return Err(AppError::api(
                    StatusCode::FORBIDDEN,
                    "resource_scope_denied",
                    "resource scope denied",
                ));
            }
        }
        if !crate::resource_scope::is_resource_allowed(
            &access.state.db,
            access.user_id,
            &access.role,
            "database",
            &instance.name,
            "manage",
        )
        .await?
        {
            return Err(AppError::api(
                StatusCode::FORBIDDEN,
                "resource_scope_denied",
                "resource scope denied",
            ));
        }
        target = sanitize_text(&instance.name);
        detail["driver"] = json!(sanitize_text(&instance.driver));
        save_instance(&access.state.db, id, instance, &secrets).await
    }
    .await;
    let data = access
        .audited(action, &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn remove(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply {
    let started = Instant::now();
    let result = delete_instance(&access.state.db, id).await;
    let target = result
        .as_ref()
        .map(|s| sanitize_text(s))
        .unwrap_or_else(|_| format!("database#{id}"));
    access
        .audited(
            "database.delete",
            &target,
            json!({"id": id}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"ok": true}),
    }))
}

async fn execute(state: &AppState, id: i64, op: Operation) -> Result<Vec<DatabaseEntry>, AppError> {
    let instance = get_instance(&state.db, id, &secret_store(state)?).await?;
    if instance.driver == "sqlite" {
        let config = state.config.clone();
        return tokio::task::spawn_blocking(move || {
            sqlite_operation(&instance.database_path, op, &config.storage.db_path)
        })
        .await
        .map_err(|e| AppError::Internal(format!("database.sqlite: {e}")))?;
    }
    let cmd = database_command(&DatabasePaths::from_env(), &instance, &op)?;
    let text = run_command(cmd, &instance.password, Duration::from_secs(10)).await?;
    if !matches!(op, Operation::List) {
        return Ok(Vec::new());
    }
    Ok(text
        .lines()
        .filter(|s| !s.is_empty())
        .map(|name| DatabaseEntry {
            name: name.to_owned(),
        })
        .collect())
}

async fn list_databases(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<EntryList> {
    let items = execute(&access.state, id, Operation::List).await?;
    Ok(Json(ApiResponse {
        data: EntryList { items },
    }))
}

async fn create_database(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<DatabaseEntry>, JsonRejection>,
) -> Reply {
    let name = payload.map(|Json(entry)| entry.name).map_err(bad_request);
    change_database(access, id, name, true).await
}

async fn drop_database(access: FileAccess, AxumPath((id, name)): AxumPath<(i64, String)>) -> Reply {
    change_database(access, id, Ok(name), false).await
}

async fn change_database(
    access: FileAccess,
    id: i64,
    name: Result<String, AppError>,
    create: bool,
) -> Reply {
    let started = Instant::now();
    let action = if create {
        "database.db.create"
    } else {
        "database.db.drop"
    };
    let mut detail = json!({ "id": id });
    let result = async {
        let name = name?;
        if valid_name(&name, b"") {
            detail["name"] = json!(sanitize_text(&name));
        }
        let op = if create {
            Operation::Create(name)
        } else {
            Operation::Drop(name)
        };
        execute(&access.state, id, op).await
    }
    .await;
    access
        .audited(action, &format!("database#{id}"), detail, started, result)
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"ok": true}),
    }))
}

async fn run_test(
    instance: &DatabaseInstance,
    paths: &DatabasePaths,
    limit: Duration,
) -> Result<String, AppError> {
    let label = driver_name(&instance.driver);
    if instance.driver == "sqlite" {
        let path = instance.database_path.clone();
        return tokio::task::spawn_blocking(move || {
            sqlite_test(&path)?;
            Ok(format!("SQLite 目录可访问（{path}）"))
        })
        .await
        .map_err(|e| AppError::Internal(format!("database.sqlite: {e}")))?;
    }
    let cmd = database_command(paths, instance, &Operation::Test)?;
    let password = instance.password.clone();
    let output = match run_command(cmd, &password, limit).await {
        Ok(output) => output,
        Err(err) => {
            let detail = clean_client_error(&err.public_message(), &password);
            return Err(test_error(format!("{label} 连接失败：{detail}")));
        }
    };
    if output.lines().next().unwrap_or_default().trim() != "1" {
        return Err(test_error(format!("{label} 连接测试返回了意外结果")));
    }
    Ok(format!(
        "{label} 连接成功（{}:{}，用户 {}）",
        instance.host, instance.port, instance.username
    ))
}

async fn test_instance(
    db: &Db,
    id: i64,
    secrets: &SecretStore,
    paths: &DatabasePaths,
) -> Result<TestResult, AppError> {
    let started = Instant::now();
    let instance = get_instance(db, id, secrets).await?;
    let message = run_test(&instance, paths, Duration::from_secs(10)).await?;
    Ok(TestResult {
        ok: true,
        latency_ms: started.elapsed().as_millis().max(1) as u64,
        message,
    })
}

async fn test_connection(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<TestResult> {
    let started = Instant::now();
    let result = async {
        let secrets = secret_store(&access.state)?;
        test_instance(&access.state.db, id, &secrets, &DatabasePaths::from_env()).await
    }
    .await;
    let data = access
        .audited(
            "database.test",
            &format!("database#{id}"),
            json!({"id": id}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn paths() -> DatabasePaths {
        DatabasePaths {
            mysql_bin: "/test/mysql".into(),
            psql_bin: "/test/psql".into(),
            sqlite3_bin: "/test/sqlite3".into(),
            sqlite_dir: "/var/lib/zaook/sqlite".into(),
        }
    }

    fn input(driver: &str) -> DatabaseInput {
        DatabaseInput {
            name: "Test_01-prod".into(),
            driver: driver.into(),
            host: "db.example.com".into(),
            username: "test_1-x.a@host".into(),
            password: "private$'value".into(),
            ..Default::default()
        }
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zaook-db-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn instance_names_and_drivers_are_exact() {
        for name in ["a", "_", "1-A_z", &"Z".repeat(64)] {
            assert!(valid_name(name, b"-"));
        }
        for name in [
            "",
            " a",
            "a ",
            "a\n",
            "a/b",
            "..",
            "a;b",
            "a\0",
            &"x".repeat(65),
        ] {
            let mut data = input("mysql");
            data.name = name.into();
            assert_eq!(
                validate_input(data, &paths()).err().unwrap().code(),
                "invalid_name"
            );
        }
        for driver in ["", "postgres", "MySQL", "mysql ", "mysql\n", "oracle"] {
            assert_eq!(
                validate_input(input(driver), &paths())
                    .err()
                    .unwrap()
                    .code(),
                "invalid_driver"
            );
        }
    }

    #[test]
    fn port_defaults_and_bounds() {
        assert_eq!(validate_input(input("mysql"), &paths()).unwrap().port, 3306);
        assert_eq!(
            validate_input(input("postgresql"), &paths()).unwrap().port,
            5432
        );
        for port in [-1, 0, 1, 65535, 65536] {
            let mut data = input("mysql");
            data.port = Some(port);
            let result = validate_input(data, &paths());
            if (1..=65535).contains(&port) {
                assert_eq!(i64::from(result.unwrap().port), port);
            } else {
                assert_eq!(result.err().unwrap().code(), "invalid_port");
            }
        }
    }

    #[test]
    fn rejects_unsafe_hosts_and_users() {
        for host in [
            "localhost",
            "db-1.example",
            "127.0.0.1",
            "::1",
            "2001:db8::5",
        ] {
            assert!(valid_host(host));
        }
        for host in [
            "",
            "127.0.0.999",
            "a::z",
            "a..b",
            "-a",
            "a b",
            "a\nb",
            "a;id",
            "host'",
            "db:123",
            "h\t",
        ] {
            let mut data = input("postgresql");
            data.host = host.into();
            assert_eq!(
                validate_input(data, &paths()).err().unwrap().code(),
                "invalid_host"
            );
        }
        for user in [
            "",
            "bad user",
            "root\n",
            "a;b",
            "a'",
            "a\0",
            &"x".repeat(65),
        ] {
            let mut data = input("mysql");
            data.username = user.into();
            assert_eq!(
                validate_input(data, &paths()).err().unwrap().code(),
                "invalid_username"
            );
        }
    }

    #[test]
    fn sqlite_defaults_and_traversal() {
        let raw: DatabaseInput =
            serde_json::from_value(json!({"name":"demo","driver":"sqlite","port":123})).unwrap();
        let db = validate_input(raw, &paths()).unwrap();
        assert_eq!(db.database_path, "/var/lib/zaook/sqlite");
        assert_eq!(db.port, 0);
        assert!(!db.has_password);
        assert!(valid_path("/srv/dbs-1/db_prod.v2/"));
        for path in [
            "relative",
            "/tmp/../root",
            "/dir..dir",
            "/db\n",
            "/a b",
            "/a;b",
            "/tmp/'a",
            "/tmp/\"a",
            "/tmp/\\b",
            "/a\0",
        ] {
            let mut data = input("sqlite");
            data.database_path = path.into();
            assert_eq!(
                validate_input(data, &paths()).err().unwrap().code(),
                "invalid_path"
            );
        }
        let mut config = paths();
        config.sqlite_dir = "../invalid".into();
        assert!(validate_input(input("sqlite"), &config).is_err());
    }

    #[test]
    fn invalid_identifiers_never_reach_sql_or_file_operations() {
        let db = validate_input(input("mysql"), &paths()).unwrap();
        for name in [
            "",
            "a b",
            "a\n",
            "a;b",
            "a-b",
            "../a",
            "a.b",
            "a`",
            "a\"",
            "t`;DROP DATABASE x",
            &"x".repeat(65),
        ] {
            for op in [Operation::Create(name.into()), Operation::Drop(name.into())] {
                assert_eq!(
                    database_command(&paths(), &db, &op).unwrap_err().code(),
                    "invalid_database"
                );
                assert_eq!(
                    op.validate("sqlite").unwrap_err().code(),
                    "invalid_database"
                );
            }
        }
        assert!(Operation::Create("1".repeat(64)).validate("mysql").is_ok());
        assert!(
            Operation::Drop("x".repeat(64))
                .validate("postgresql")
                .is_err()
        );
    }

    #[test]
    fn protected_databases_are_case_insensitive_and_driver_specific() {
        for (driver, names) in [
            (
                "mysql",
                &["MySQL", "information_schema", "PERFORMANCE_SCHEMA", "sys"][..],
            ),
            ("postgresql", &["postgres", "template0", "Template1"][..]),
        ] {
            let db = validate_input(input(driver), &paths()).unwrap();
            for name in names {
                let op = Operation::Drop((*name).into());
                assert_eq!(
                    database_command(&paths(), &db, &op).unwrap_err().code(),
                    "protected_database"
                );
                assert!(op.validate("sqlite").is_ok());
            }
        }
    }

    fn check_command(driver: &str, run: &Path, args: &[&str], env: &str, sql: [&str; 3]) {
        let db = validate_input(input(driver), &paths()).unwrap();
        let operations = [
            Operation::List,
            Operation::Create("_New2".into()),
            Operation::Drop("_New2".into()),
        ];
        for (op, sql) in operations.into_iter().zip(sql) {
            let cmd = database_command(&paths(), &db, &op).unwrap();
            assert_eq!(cmd.get_program(), run.as_os_str());
            let argv: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(&argv[..argv.len() - 1], args);
            assert_eq!(argv.last(), Some(&sql));
            assert!(argv.iter().all(|s| !s.contains(&db.password)));
            assert_eq!(
                cmd.get_envs().collect::<Vec<_>>(),
                [(env.as_ref(), Some(db.password.as_ref()))]
            );
        }
    }

    #[test]
    fn mysql_uses_tcp_and_backticks() {
        check_command(
            "mysql",
            &paths().mysql_bin,
            &[
                "--protocol=TCP",
                "-h",
                "db.example.com",
                "-P",
                "3306",
                "-u",
                "test_1-x.a@host",
                "-N",
                "-B",
                "-e",
            ],
            "MYSQL_PWD",
            [
                "SHOW DATABASES",
                "CREATE DATABASE `_New2`",
                "DROP DATABASE `_New2`",
            ],
        );
    }

    #[test]
    fn psql_uses_postgres_and_quoted_identifiers() {
        check_command(
            "postgresql",
            &paths().psql_bin,
            &[
                "-h",
                "db.example.com",
                "-p",
                "5432",
                "-U",
                "test_1-x.a@host",
                "-d",
                "postgres",
                "-At",
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
            ],
            "PGPASSWORD",
            [
                "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname",
                r#"CREATE DATABASE "_New2""#,
                r#"DROP DATABASE "_New2""#,
            ],
        );
    }

    #[test]
    fn sqlite_files_are_sorted_and_created_exclusively() {
        let root = temp_dir();
        let dir = root.join("sub/data");
        let apply = |op| sqlite_operation(dir.to_str().unwrap(), op, &root.join("panel.db"));
        assert!(apply(Operation::List).unwrap().is_empty());
        apply(Operation::Create("z".into())).unwrap();
        fs::write(dir.join("z.db"), b"keep").unwrap();
        fs::write(dir.join("b.sqlite3"), b"").unwrap();
        fs::write(dir.join("a.sqlite"), b"").unwrap();
        fs::write(dir.join("other.txt"), b"").unwrap();
        fs::create_dir(dir.join("folder.db")).unwrap();
        symlink(dir.join("z.db"), dir.join("alias.db")).unwrap();
        let items = apply(Operation::List).unwrap();
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            ["a", "b", "z"]
        );
        for name in ["z", "a", "b"] {
            assert_eq!(
                apply(Operation::Create(name.into())).err().unwrap().code(),
                "database_name_exists"
            );
        }
        for name in ["alias", "folder", "../z"] {
            assert!(apply(Operation::Drop(name.into())).is_err());
        }
        assert_eq!(fs::read(dir.join("z.db")).unwrap(), b"keep");
        for name in ["a", "b", "z"] {
            apply(Operation::Drop(name.into())).unwrap();
            assert_eq!(
                apply(Operation::Drop(name.into())).err().unwrap().code(),
                "not_found"
            );
        }
        assert!(apply(Operation::List).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sqlite_rejects_linked_directories_ambiguous_stems_and_panel_file() {
        let root = temp_dir();
        let panel = root.join("panel.db");
        fs::write(&panel, b"panel").unwrap();
        fs::write(root.join("same.db"), b"one").unwrap();
        fs::write(root.join("same.sqlite"), b"two").unwrap();
        symlink(&root, root.join("link")).unwrap();
        let apply = |path: &Path, op| sqlite_operation(path.to_str().unwrap(), op, &panel);
        assert!(apply(&root.join("link/new"), Operation::Create("x".into())).is_err());
        assert!(!root.join("new").exists());
        assert_eq!(
            apply(&root, Operation::Drop("panel".into()))
                .err()
                .unwrap()
                .code(),
            "protected_database"
        );
        assert_eq!(
            apply(&root, Operation::Drop("same".into()))
                .err()
                .unwrap()
                .code(),
            "ambiguous_database"
        );
        assert!(
            panel.exists() && root.join("same.db").exists() && root.join("same.sqlite").exists()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn metadata_preserves_password_and_rejects_duplicate_names() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let secrets = SecretStore::from_hex(&hex::encode([5u8; 32])).unwrap();
        let instance = || validate_input(input("mysql"), &paths()).unwrap();
        let saved = save_instance(&db, None, instance(), &secrets)
            .await
            .unwrap();
        assert_eq!(
            save_instance(&db, None, instance(), &secrets)
                .await
                .err()
                .unwrap()
                .code(),
            "database_name_exists"
        );
        let mut change = input("postgresql");
        change.name = "new_name".into();
        change.password.clear();
        let updated = save_instance(
            &db,
            Some(saved.id),
            validate_input(change, &paths()).unwrap(),
            &secrets,
        )
        .await
        .unwrap();
        assert_eq!(updated.created_at, saved.created_at);
        assert_eq!(updated.password, saved.password);
        let list = serde_json::to_value(list_instances(&db).await.unwrap()).unwrap();
        assert_eq!(list[0]["name"], "new_name");
        assert!(list[0].get("password").is_none());
        assert_eq!(list[0]["has_password"], true);
        // 静态存储中只能是密文。
        let stored: String = db
            .with_conn(move |conn| {
                Ok(conn.query_row(
                    "SELECT password FROM database_instances WHERE id = ?1",
                    [saved.id],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(stored.starts_with("v1:") && !stored.contains("private$'value"));
        delete_instance(&db, saved.id).await.unwrap();
        assert_eq!(
            get_instance(&db, saved.id, &secrets)
                .await
                .err()
                .unwrap()
                .code(),
            "not_found"
        );
        assert_eq!(
            save_instance(&db, Some(saved.id), instance(), &secrets)
                .await
                .err()
                .unwrap()
                .code(),
            "not_found"
        );
    }

    #[tokio::test]
    async fn client_probe_failures_timeout_and_redaction() {
        let dir = temp_dir();
        let script = dir.join("client");
        fs::write(
            &script,
            r#"#!/bin/sh
case "$1" in
  --version) echo 'Client 1.0'; echo 'ignored';;
  slow) exec sleep 2;;
  *) echo 'example-private password=value' >&2; exit 1;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = paths();
        config.mysql_bin = script.clone();
        config.psql_bin = dir.join("missing");
        config.sqlite3_bin = dir.join("failure");
        fs::write(&config.sqlite3_bin, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&config.sqlite3_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let drivers = drivers_status(&config);
        assert!(drivers.mysql.available);
        assert_eq!(drivers.mysql.version, "Client 1.0");
        assert!(!drivers.postgresql.available && !drivers.sqlite.available);
        let error = run_command(
            Command::new(&script),
            "example-private",
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "database_command_failed");
        assert!(
            !error.to_string().contains("example-private") && !error.to_string().contains("value")
        );
        let mut slow = Command::new(&script);
        slow.arg("slow");
        assert_eq!(
            run_command(slow, "", Duration::from_millis(50))
                .await
                .unwrap_err()
                .code(),
            "database_timeout"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    fn fake_client(dir: &Path, name: &str, body: &str) -> PathBuf {
        let script = dir.join(name);
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        script
    }

    fn test_secrets() -> SecretStore {
        SecretStore::from_hex(&hex::encode([5u8; 32])).unwrap()
    }

    #[test]
    fn test_operation_builds_select_one_with_password_only_in_env() {
        for (driver, bin, env) in [
            ("mysql", paths().mysql_bin, "MYSQL_PWD"),
            ("postgresql", paths().psql_bin, "PGPASSWORD"),
        ] {
            let db = validate_input(input(driver), &paths()).unwrap();
            let cmd = database_command(&paths(), &db, &Operation::Test).unwrap();
            assert_eq!(cmd.get_program(), bin.as_os_str());
            let argv: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(argv.last(), Some(&"SELECT 1"));
            assert!(argv.iter().all(|s| !s.contains(&db.password)));
            assert_eq!(
                cmd.get_envs().collect::<Vec<_>>(),
                [(env.as_ref(), Some(db.password.as_ref()))]
            );
        }
    }

    #[tokio::test]
    async fn test_connection_succeeds_for_mysql_and_postgresql() {
        let dir = temp_dir();
        let paths = DatabasePaths {
            mysql_bin: fake_client(&dir, "mysql", "#!/bin/sh\necho 1\n"),
            psql_bin: fake_client(&dir, "psql", "#!/bin/sh\necho 1\n"),
            ..paths()
        };
        let db = Db::open(Path::new(":memory:")).unwrap();
        let secrets = test_secrets();
        for driver in ["mysql", "postgresql"] {
            let mut data = input(driver);
            data.name = format!("Test_{driver}");
            data.password = "s3cret!".into();
            let instance =
                save_instance(&db, None, validate_input(data, &paths).unwrap(), &secrets)
                    .await
                    .unwrap();
            let result = test_instance(&db, instance.id, &secrets, &paths)
                .await
                .unwrap();
            let value = serde_json::to_value(&result).unwrap();
            assert_eq!(value["ok"], true);
            assert!(value["latency_ms"].as_u64().unwrap() >= 1);
            assert!(
                result.message.contains("连接成功")
                    && result
                        .message
                        .contains(&format!("{}:{}", instance.host, instance.port))
                    && result.message.contains(&instance.username)
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn test_connection_failure_redacts_password_and_maps_timeout() {
        let dir = temp_dir();
        let secret = "sup3r-secret-pw";
        let failing = fake_client(
            &dir,
            "mysql",
            r#"#!/bin/sh
echo "mysql: access denied for user 'u' (using password: YES) password=sup3r-secret-pw MYSQL_PWD=sup3r-secret-pw --protocol=TCP" >&2
exit 1
"#,
        );
        let slow = fake_client(&dir, "psql", "#!/bin/sh\nsleep 3\n");
        let paths = DatabasePaths {
            mysql_bin: failing,
            psql_bin: slow,
            ..paths()
        };
        let db = Db::open(Path::new(":memory:")).unwrap();
        let secrets = test_secrets();
        let mut failing_input = input("mysql");
        failing_input.name = "Failing_MySQL".into();
        failing_input.password = secret.into();
        let failing_instance = save_instance(
            &db,
            None,
            validate_input(failing_input, &paths).unwrap(),
            &secrets,
        )
        .await
        .unwrap();
        let err = test_instance(&db, failing_instance.id, &secrets, &paths)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "database_test_failed");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        let message = err.to_string();
        assert!(!message.contains(secret));
        assert!(message.contains("***"));
        assert!(!message.contains('\n'));
        assert!(message.chars().count() <= 300);

        let mut slow_input = input("postgresql");
        slow_input.name = "Slow_Pg".into();
        let slow_instance = save_instance(
            &db,
            None,
            validate_input(slow_input, &paths).unwrap(),
            &secrets,
        )
        .await
        .unwrap();
        let err = run_test(&slow_instance, &paths, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "database_test_failed");
        assert!(err.to_string().contains("超时"));

        let mut missing_input = input("postgresql");
        missing_input.name = "Missing_Pg".into();
        let missing = save_instance(
            &db,
            None,
            validate_input(missing_input, &paths).unwrap(),
            &secrets,
        )
        .await
        .unwrap();
        let missing_paths = DatabasePaths {
            psql_bin: dir.join("missing"),
            ..paths
        };
        let err = test_instance(&db, missing.id, &secrets, &missing_paths)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "database_test_failed");
        assert!(err.to_string().contains("客户端"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn test_connection_checks_sqlite_directory_and_unknown_id() {
        let dir = temp_dir();
        let existing = dir.join("sqlite_data");
        fs::create_dir(&existing).unwrap();
        let file = dir.join("plain.txt");
        fs::write(&file, b"not a directory").unwrap();
        let missing = dir.join("absent");
        let db = Db::open(Path::new(":memory:")).unwrap();
        let secrets = test_secrets();
        let save_path = |name: &str, path: &Path| {
            let mut data = input("sqlite");
            data.name = name.into();
            data.database_path = path.to_str().unwrap().into();
            save_instance(&db, None, validate_input(data, &paths()).unwrap(), &secrets)
        };
        let ok_instance = save_path("Sqlite_Ok", &existing).await.unwrap();
        let result = test_instance(&db, ok_instance.id, &secrets, &paths())
            .await
            .unwrap();
        assert!(result.ok && result.latency_ms >= 1);
        assert!(result.message.contains("可访问") && result.message.contains("SQLite"));
        assert!(fs::read_dir(&existing).unwrap().next().is_none());

        let missing_instance = save_path("Sqlite_Missing", &missing).await.unwrap();
        let err = test_instance(&db, missing_instance.id, &secrets, &paths())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "database_test_failed");
        assert!(err.to_string().contains("不存在"));
        assert!(!missing.exists());

        let file_instance = save_path("Sqlite_File", &file).await.unwrap();
        let err = test_instance(&db, file_instance.id, &secrets, &paths())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "database_test_failed");

        let err = test_instance(&db, missing_instance.id + 1000, &secrets, &paths())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "not_found");
        assert_eq!(err.status(), StatusCode::NOT_FOUND);
        fs::remove_dir_all(dir).unwrap();
    }
}
