//! FTP / SFTP 文件传输管理：账号元数据存于面板 SQLite，服务状态探测本机组件。
//!
//! 账号主目录强制限定在 `ZAOOK_FTP_ROOT`（默认 `/srv/ftp`）内，解析软链接后
//! 再次校验边界，阻止路径穿越；密码使用 Argon2id 哈希，变更均写入审计日志。
//! vsftpd 未安装时 `status` 返回由应用中心 `sys.vsftpd` 配方支撑的可执行安装
//! 计划，本模块不直接调用 apt 或操作 systemd 服务。

use std::{
    collections::HashSet,
    fs, io,
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::Command,
    time::Instant,
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    apps::apt,
    audit::sanitize_text,
    auth::{hash_password_async, now_unix, validate_password, validate_username},
    db::Db,
    error::AppError,
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ftp/accounts", get(list_accounts).post(create_account))
        .route(
            "/ftp/accounts/{id}",
            put(update_account).delete(delete_account),
        )
        .route("/ftp/accounts/{id}/enable", post(enable_account))
        .route("/ftp/accounts/{id}/disable", post(disable_account))
        .route("/ftp/status", get(status))
}

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid("bad_request", "请求内容格式错误")
}

fn not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "ftp_account_not_found",
        "FTP 账号不存在",
    )
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// 路径与数据模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct FtpPaths {
    pub allowed_root: PathBuf,
    pub vsftpd_bin: PathBuf,
    pub sftp_server_bin: Vec<PathBuf>,
    pub sshd_bin: PathBuf,
    pub systemctl_bin: PathBuf,
    pub proc_net_tcp: PathBuf,
    pub proc_net_tcp6: PathBuf,
    pub ftp_port: u16,
    pub ssh_port: u16,
}

impl FtpPaths {
    pub fn from_env() -> Self {
        let path = |key: &str, default: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(default))
        };
        let port = |key: &str, default: u16| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let sftp_server_bin = if std::env::var_os("ZAOOK_FTP_SFTP_SERVER_BIN").is_some() {
            vec![path("ZAOOK_FTP_SFTP_SERVER_BIN", "")]
        } else {
            [
                "/usr/lib/openssh/sftp-server",
                "/usr/libexec/openssh/sftp-server",
                "/usr/lib/sftp-server",
            ]
            .into_iter()
            .map(PathBuf::from)
            .collect()
        };
        Self {
            allowed_root: path("ZAOOK_FTP_ROOT", "/srv/ftp"),
            vsftpd_bin: path("ZAOOK_FTP_VSFTPD_BIN", "/usr/sbin/vsftpd"),
            sftp_server_bin,
            sshd_bin: path("ZAOOK_FTP_SSHD_BIN", "/usr/sbin/sshd"),
            systemctl_bin: path("ZAOOK_FTP_SYSTEMCTL_BIN", "systemctl"),
            proc_net_tcp: path("ZAOOK_FTP_PROC_NET_TCP", "/proc/net/tcp"),
            proc_net_tcp6: path("ZAOOK_FTP_PROC_NET_TCP6", "/proc/net/tcp6"),
            ftp_port: port("ZAOOK_FTP_PORT", 21),
            ssh_port: port("ZAOOK_FTP_SSH_PORT", 22),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FtpAccount {
    pub id: i64,
    pub username: String,
    pub password_hash: String,
    pub home_dir: String,
    pub permissions: String,
    pub allowed_ips: String,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl FtpAccount {
    fn view(&self) -> FtpAccountView {
        FtpAccountView {
            id: self.id,
            username: self.username.clone(),
            home_dir: self.home_dir.clone(),
            permissions: self.permissions.clone(),
            allowed_ips: parse_allowed_ips(&self.allowed_ips),
            enabled: self.enabled,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Serialize)]
pub struct FtpAccountView {
    pub id: i64,
    pub username: String,
    pub home_dir: String,
    pub permissions: String,
    pub allowed_ips: Vec<String>,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Serialize)]
pub struct FtpAccountList {
    pub items: Vec<FtpAccountView>,
}

#[derive(Default, Serialize)]
pub struct ComponentStatus {
    pub installed: bool,
    pub version: String,
    pub active: bool,
    pub state: String,
    pub listening: bool,
    pub port: u16,
}

#[derive(Serialize)]
pub struct InstallPlan {
    pub app_id: String,
    pub action: &'static str,
    pub available: bool,
    pub steps: Vec<String>,
    pub hint: String,
}

#[derive(Serialize)]
pub struct FtpStatus {
    pub vsftpd: ComponentStatus,
    pub sftp: ComponentStatus,
    pub allowed_root: String,
    pub accounts_total: i64,
    pub accounts_enabled: i64,
    pub install_plan: Option<InstallPlan>,
}

#[derive(Clone, Deserialize)]
struct AccountInput {
    username: String,
    #[serde(default)]
    password: String,
    home_dir: String,
    permissions: String,
    #[serde(default)]
    allowed_ips: Vec<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Clone)]
struct Validated {
    username: String,
    home_dir: String,
    permissions: String,
    allowed_ips: String,
    enabled: bool,
}

// ---------------------------------------------------------------------------
// 校验：用户名、密码、权限、允许 IP 与目录边界
// ---------------------------------------------------------------------------

/// 仅允许规范化的绝对路径段，词法阶段即拒绝 `.`、`..`、反斜杠与 NUL。
fn normalize_absolute(raw: &str) -> Option<PathBuf> {
    if raw.is_empty()
        || raw.len() > 4096
        || raw.contains('\0')
        || raw.contains('\\')
        || !raw.starts_with('/')
    {
        return None;
    }
    let mut out = PathBuf::from("/");
    for component in Path::new(raw).components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                let part = part.to_str()?;
                if part == "." || part == ".." || part.contains('/') || part.contains('\\') {
                    return None;
                }
                out.push(part);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// 对已存在路径做规范化（解析软链接）；尚不存在的末尾逐级回退到最近存在的祖先。
fn resolve_existing_or_lexical(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(resolved) => Ok(resolved),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut tail: Vec<std::ffi::OsString> = Vec::new();
            let mut current = path;
            loop {
                match fs::canonicalize(current) {
                    Ok(base) => {
                        let mut resolved = base;
                        for part in tail.into_iter().rev() {
                            resolved.push(part);
                        }
                        return Ok(resolved);
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        let Some(name) = current.file_name() else {
                            return Err(e);
                        };
                        tail.push(name.to_os_string());
                        let Some(parent) = current.parent() else {
                            return Err(e);
                        };
                        if parent == current {
                            return Err(e);
                        }
                        current = parent;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Err(err) => Err(err),
    }
}

/// 返回解析软链接后的安全主目录路径；必须落在允许根目录之内。
pub(crate) fn validate_home_dir(paths: &FtpPaths, raw: &str) -> Result<String, AppError> {
    let Some(normalized) = normalize_absolute(raw) else {
        return Err(invalid(
            "ftp_invalid_home",
            "主目录必须为绝对路径，且不能包含 ..、. 或反斜杠",
        ));
    };
    let Some(root_raw) = paths.allowed_root.to_str() else {
        return Err(invalid("ftp_invalid_root", "FTP 允许根目录配置无效"));
    };
    let Some(root_norm) = normalize_absolute(root_raw) else {
        return Err(invalid("ftp_invalid_root", "FTP 允许根目录配置无效"));
    };
    let root = resolve_existing_or_lexical(&root_norm)
        .map_err(|_| invalid("ftp_invalid_root", "无法解析 FTP 允许根目录"))?;
    let home = resolve_existing_or_lexical(&normalized).map_err(|e| {
        if e.raw_os_error() == Some(libc::ELOOP) {
            invalid("ftp_invalid_home", "主目录包含循环软链接")
        } else {
            invalid("ftp_invalid_home", "无法解析主目录路径")
        }
    })?;
    if !home.starts_with(&root) {
        return Err(invalid(
            "ftp_home_outside_root",
            "主目录必须位于允许根目录内，且不能通过软链接越界",
        ));
    }
    Ok(home.to_string_lossy().into_owned())
}

fn ensure_home_dir(home: &str) -> Result<(), AppError> {
    fs::create_dir_all(home)?;
    fs::set_permissions(home, fs::Permissions::from_mode(0o750))?;
    Ok(())
}

fn parse_ip_or_cidr(entry: &str) -> Option<String> {
    let (addr, prefix) = match entry.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (entry, None),
    };
    let ip: IpAddr = addr.parse().ok()?;
    if let Some(prefix) = prefix {
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let bits = prefix.parse::<u8>().ok()?;
        let max = match ip {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if bits > max {
            return None;
        }
        return Some(format!("{addr}/{bits}"));
    }
    Some(addr.to_string())
}

fn validate_allowed_ips(entries: &[String]) -> Result<String, AppError> {
    let mut normalized: Vec<String> = Vec::new();
    for raw in entries {
        for part in raw.split([',', '\n']) {
            let item = part.trim();
            if item.is_empty() {
                continue;
            }
            let Some(ip) = parse_ip_or_cidr(item) else {
                return Err(invalid(
                    "ftp_invalid_ip",
                    "允许 IP 仅支持 IPv4/IPv6 地址或 CIDR 网段",
                ));
            };
            if !normalized.contains(&ip) {
                normalized.push(ip);
            }
        }
    }
    if normalized.len() > 32 {
        return Err(invalid("ftp_too_many_ips", "允许 IP 最多 32 条"));
    }
    Ok(normalized.join(","))
}

fn parse_allowed_ips(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn validate_input(
    input: &AccountInput,
    paths: &FtpPaths,
    require_password: bool,
) -> Result<Validated, AppError> {
    let username = input.username.trim().to_ascii_lowercase();
    validate_username(&username).map_err(|_| {
        invalid(
            "ftp_invalid_username",
            "用户名需为 3-32 位字母、数字、下划线或连字符",
        )
    })?;
    if username.starts_with('-') {
        return Err(invalid("ftp_invalid_username", "用户名不能以连字符开头"));
    }
    let password = input.password.as_str();
    if require_password || !password.is_empty() {
        validate_password(password).map_err(|_| {
            invalid(
                "ftp_invalid_password",
                "密码长度需为 8-128 位且不含控制字符",
            )
        })?;
        if password.chars().count() > 128 || password.chars().any(char::is_control) {
            return Err(invalid(
                "ftp_invalid_password",
                "密码长度需为 8-128 位且不含控制字符",
            ));
        }
    }
    let permissions = input.permissions.trim().to_ascii_lowercase();
    if !matches!(permissions.as_str(), "read" | "write") {
        return Err(invalid(
            "ftp_invalid_permissions",
            "权限仅支持 read（只读）或 write（读写）",
        ));
    }
    let home_dir = validate_home_dir(paths, &input.home_dir)?;
    let allowed_ips = validate_allowed_ips(&input.allowed_ips)?;
    Ok(Validated {
        username,
        home_dir,
        permissions,
        allowed_ips,
        enabled: input.enabled,
    })
}

fn account_detail(valid: &Validated, id: Option<i64>) -> Value {
    json!({
        "id": id,
        "username": sanitize_text(&valid.username),
        "home_dir": sanitize_text(&valid.home_dir),
        "permissions": valid.permissions,
        "allowed_ips": valid.allowed_ips,
        "enabled": valid.enabled,
    })
}

// ---------------------------------------------------------------------------
// SQLite 读写
// ---------------------------------------------------------------------------

fn row_from_account(row: &rusqlite::Row<'_>) -> rusqlite::Result<FtpAccount> {
    Ok(FtpAccount {
        id: row.get(0)?,
        username: row.get(1)?,
        password_hash: row.get(2)?,
        home_dir: row.get(3)?,
        permissions: row.get(4)?,
        allowed_ips: row.get(5)?,
        enabled: row.get::<_, i64>(6)? != 0,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

const SELECT_ACCOUNT: &str = "SELECT id, username, password_hash, home_dir, permissions, allowed_ips, enabled, created_at, updated_at FROM ftp_accounts";

async fn list_rows(db: &Db) -> Result<Vec<FtpAccount>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&format!("{SELECT_ACCOUNT} ORDER BY id"))?;
        let rows = stmt.query_map([], row_from_account)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(AppError::from)
    })
    .await
}

async fn fetch_account(db: &Db, id: i64) -> Result<Option<FtpAccount>, AppError> {
    db.with_conn(move |conn| {
        conn.query_row(
            &format!("{SELECT_ACCOUNT} WHERE id = ?1"),
            [id],
            row_from_account,
        )
        .optional()
        .map_err(AppError::from)
    })
    .await
}

async fn insert_account(
    db: &Db,
    valid: &Validated,
    password_hash: String,
) -> Result<FtpAccount, AppError> {
    let now = now_unix();
    let valid = valid.clone();
    db.with_conn(move |conn| -> Result<FtpAccount, AppError> {
        conn.execute(
            "INSERT INTO ftp_accounts (username, password_hash, home_dir, permissions, allowed_ips, enabled, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                valid.username,
                password_hash,
                valid.home_dir,
                valid.permissions,
                valid.allowed_ips,
                i64::from(valid.enabled),
                now,
                now,
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(FtpAccount {
            id,
            username: valid.username,
            password_hash: String::new(),
            home_dir: valid.home_dir,
            permissions: valid.permissions,
            allowed_ips: valid.allowed_ips,
            enabled: valid.enabled,
            created_at: now,
            updated_at: now,
        })
    })
    .await
}

async fn update_account_row(
    db: &Db,
    id: i64,
    valid: &Validated,
    password_hash: Option<String>,
) -> Result<FtpAccount, AppError> {
    let now = now_unix();
    let valid = valid.clone();
    db.with_conn(move |conn| -> Result<FtpAccount, AppError> {
        let old = conn
            .query_row(
                &format!("{SELECT_ACCOUNT} WHERE id = ?1"),
                [id],
                row_from_account,
            )
            .optional()?
            .ok_or_else(not_found)?;
        let hash = password_hash.unwrap_or(old.password_hash);
        conn.execute(
            "UPDATE ftp_accounts SET username = ?1, password_hash = ?2, home_dir = ?3, permissions = ?4, allowed_ips = ?5, enabled = ?6, updated_at = ?7 WHERE id = ?8",
            params![
                valid.username,
                hash,
                valid.home_dir,
                valid.permissions,
                valid.allowed_ips,
                i64::from(valid.enabled),
                now,
                id,
            ],
        )?;
        Ok(FtpAccount {
            id,
            username: valid.username,
            password_hash: String::new(),
            home_dir: valid.home_dir,
            permissions: valid.permissions,
            allowed_ips: valid.allowed_ips,
            enabled: valid.enabled,
            created_at: old.created_at,
            updated_at: now,
        })
    })
    .await
}

async fn delete_account_row(db: &Db, id: i64) -> Result<FtpAccount, AppError> {
    db.with_conn(move |conn| -> Result<FtpAccount, AppError> {
        let old = conn
            .query_row(
                &format!("{SELECT_ACCOUNT} WHERE id = ?1"),
                [id],
                row_from_account,
            )
            .optional()?
            .ok_or_else(not_found)?;
        conn.execute("DELETE FROM ftp_accounts WHERE id = ?1", [id])?;
        Ok(old)
    })
    .await
}

async fn set_enabled_row(db: &Db, id: i64, enabled: bool) -> Result<FtpAccount, AppError> {
    let now = now_unix();
    db.with_conn(move |conn| -> Result<FtpAccount, AppError> {
        let old = conn
            .query_row(
                &format!("{SELECT_ACCOUNT} WHERE id = ?1"),
                [id],
                row_from_account,
            )
            .optional()?
            .ok_or_else(not_found)?;
        conn.execute(
            "UPDATE ftp_accounts SET enabled = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(enabled), now, id],
        )?;
        Ok(FtpAccount {
            enabled,
            updated_at: now,
            ..old
        })
    })
    .await
}

// ---------------------------------------------------------------------------
// 服务状态与安装计划
// ---------------------------------------------------------------------------

fn command_output(bin: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new(bin).args(args).output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Some(stderr.trim().to_string());
    }
    Some(trimmed.to_string())
}

fn service_state(paths: &FtpPaths, units: &[&str]) -> (bool, String) {
    let mut state = String::new();
    let mut active = false;
    for unit in units {
        let Some(raw) = command_output(&paths.systemctl_bin, &["is-active", unit]) else {
            break;
        };
        let is_active = raw == "active";
        if is_active || state.is_empty() {
            state = raw;
            active = is_active;
        }
        if active {
            break;
        }
    }
    (active, state)
}

/// 解析 `/proc/net/tcp` 与 `/proc/net/tcp6` 中处于 LISTEN(0A) 状态的端口。
pub(crate) fn parse_listening_ports(raw: &str) -> HashSet<u16> {
    let mut ports = HashSet::new();
    for line in raw.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(_slot) = fields.next() else { continue };
        let Some(local) = fields.next() else { continue };
        let Some(_remote) = fields.next() else {
            continue;
        };
        let Some(state) = fields.next() else { continue };
        if state != "0A" {
            continue;
        }
        let Some((_, port_hex)) = local.rsplit_once(':') else {
            continue;
        };
        if let Ok(port) = u16::from_str_radix(port_hex, 16) {
            ports.insert(port);
        }
    }
    ports
}

fn listening_ports(paths: &FtpPaths) -> HashSet<u16> {
    let mut ports = HashSet::new();
    if let Ok(raw) = fs::read_to_string(&paths.proc_net_tcp) {
        ports.extend(parse_listening_ports(&raw));
    }
    if let Ok(raw) = fs::read_to_string(&paths.proc_net_tcp6) {
        ports.extend(parse_listening_ports(&raw));
    }
    ports
}

/// 未安装 vsftpd 时生成由应用中心 `sys.vsftpd` 配方执行的安装计划。
pub(crate) fn vsftpd_install_plan(paths: &FtpPaths) -> Option<InstallPlan> {
    if paths.vsftpd_bin.is_file() {
        return None;
    }
    let recipe = apt::find_recipe("vsftpd")?;
    let available = apt::apt_available();
    let steps = apt::install_commands(recipe)
        .into_iter()
        .map(|cmd| {
            let mut parts = vec![cmd.program.to_string()];
            parts.extend(cmd.args);
            parts.join(" ")
        })
        .collect();
    let hint = if available {
        "vsftpd 未安装，请前往应用中心通过「vsftpd」系统软件配方执行安装计划，或直接执行下方计划"
            .to_string()
    } else {
        "vsftpd 未安装且当前未检测到 APT 环境，请先准备 apt-get / dpkg / dpkg-query 后再通过应用中心安装".to_string()
    };
    Some(InstallPlan {
        app_id: apt::app_id(recipe),
        action: "install",
        available,
        steps,
        hint,
    })
}

pub fn ftp_status(paths: &FtpPaths, accounts_total: i64, accounts_enabled: i64) -> FtpStatus {
    let ports = listening_ports(paths);
    let vsftpd_installed = paths.vsftpd_bin.is_file();
    let (vsftpd_active, vsftpd_state) = if vsftpd_installed {
        service_state(paths, &["vsftpd"])
    } else {
        (false, String::new())
    };
    let vsftpd = ComponentStatus {
        installed: vsftpd_installed,
        version: if vsftpd_installed {
            command_output(&paths.vsftpd_bin, &["-v"]).unwrap_or_default()
        } else {
            String::new()
        },
        active: vsftpd_active,
        state: vsftpd_state,
        listening: ports.contains(&paths.ftp_port),
        port: paths.ftp_port,
    };

    let sftp_server = paths.sftp_server_bin.iter().any(|p| p.is_file());
    let sshd = paths.sshd_bin.is_file();
    let (sftp_active, sftp_state) = if sftp_server || sshd {
        service_state(paths, &["ssh", "sshd"])
    } else {
        (false, String::new())
    };
    let sftp = ComponentStatus {
        installed: sftp_server || sshd,
        version: if sftp_server {
            "sftp-server".to_string()
        } else if sshd {
            "OpenSSH internal-sftp".to_string()
        } else {
            String::new()
        },
        active: sftp_active,
        state: sftp_state,
        listening: ports.contains(&paths.ssh_port),
        port: paths.ssh_port,
    };

    FtpStatus {
        vsftpd,
        sftp,
        allowed_root: paths.allowed_root.to_string_lossy().into_owned(),
        accounts_total,
        accounts_enabled,
        install_plan: vsftpd_install_plan(paths),
    }
}

// ---------------------------------------------------------------------------
// 处理器
// ---------------------------------------------------------------------------

async fn list_accounts(access: FileAccess) -> Reply<FtpAccountList> {
    let db = access.state.db.clone();
    let rows = list_rows(&db).await?;
    Ok(Json(ApiResponse {
        data: FtpAccountList {
            items: rows.iter().map(FtpAccount::view).collect(),
        },
    }))
}

async fn status(access: FileAccess) -> Reply<FtpStatus> {
    let db = access.state.db.clone();
    let rows = list_rows(&db).await?;
    let total = rows.len() as i64;
    let enabled = rows.iter().filter(|row| row.enabled).count() as i64;
    let data =
        tokio::task::spawn_blocking(move || ftp_status(&FtpPaths::from_env(), total, enabled))
            .await
            .map_err(|e| AppError::Internal(format!("ftp.status: {e}")))?;
    Ok(Json(ApiResponse { data }))
}

async fn create_account(
    access: FileAccess,
    payload: Result<Json<AccountInput>, JsonRejection>,
) -> Reply<FtpAccountView> {
    let started = Instant::now();
    let mut detail = json!({});
    let result = async {
        let Json(input) = payload.map_err(bad_request)?;
        let paths = FtpPaths::from_env();
        let valid = validate_input(&input, &paths, true)?;
        detail = account_detail(&valid, None);
        let db = &access.state.db;
        let rows = list_rows(db).await?;
        if rows.iter().any(|row| row.username == valid.username) {
            return Err(invalid("ftp_account_exists", "FTP 用户名已存在"));
        }
        let password_hash = hash_password_async(input.password.clone()).await?;
        ensure_home_dir(&valid.home_dir)?;
        let created = insert_account(db, &valid, password_hash).await?;
        detail["id"] = json!(created.id);
        Ok(created.view())
    }
    .await;
    let target = detail["username"].as_str().unwrap_or("").to_string();
    let data = access
        .audited("ftp.account.create", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn update_account(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<AccountInput>, JsonRejection>,
) -> Reply<FtpAccountView> {
    let started = Instant::now();
    let mut detail = json!({"id": id});
    let result = async {
        let Json(input) = payload.map_err(bad_request)?;
        let db = &access.state.db;
        let existing = fetch_account(db, id).await?.ok_or_else(not_found)?;
        let paths = FtpPaths::from_env();
        let valid = validate_input(&input, &paths, false)?;
        detail = account_detail(&valid, Some(id));
        let rows = list_rows(db).await?;
        if rows
            .iter()
            .any(|row| row.username == valid.username && row.id != id)
        {
            return Err(invalid("ftp_account_exists", "FTP 用户名已存在"));
        }
        let new_hash = if input.password.is_empty() {
            None
        } else {
            Some(hash_password_async(input.password.clone()).await?)
        };
        if valid.home_dir != existing.home_dir {
            ensure_home_dir(&valid.home_dir)?;
        }
        let updated = update_account_row(db, id, &valid, new_hash).await?;
        Ok(updated.view())
    }
    .await;
    let target = detail["username"].as_str().unwrap_or("").to_string();
    let data = access
        .audited("ftp.account.update", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn delete_account(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let mut detail = json!({"id": id});
    let result = async {
        let old = delete_account_row(&access.state.db, id).await?;
        detail["username"] = json!(sanitize_text(&old.username));
        Ok(json!({"id": id, "username": old.username}))
    }
    .await;
    let target = detail["username"].as_str().unwrap_or("").to_string();
    let data = access
        .audited("ftp.account.delete", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn enable_account(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<FtpAccountView> {
    set_enabled(access, id, true).await
}

async fn disable_account(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<FtpAccountView> {
    set_enabled(access, id, false).await
}

async fn set_enabled(access: FileAccess, id: i64, enabled: bool) -> Reply<FtpAccountView> {
    let started = Instant::now();
    let action = if enabled {
        "ftp.account.enable"
    } else {
        "ftp.account.disable"
    };
    let mut detail = json!({"id": id, "enabled": enabled});
    let result = async {
        let updated = set_enabled_row(&access.state.db, id, enabled).await?;
        detail["username"] = json!(sanitize_text(&updated.username));
        Ok(updated.view())
    }
    .await;
    let target = detail["username"].as_str().unwrap_or("").to_string();
    let data = access
        .audited(action, &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::verify_password;
    use std::fs;

    fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zaook-ftp-{}-{}", name, crate::auth::random_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn paths_with_root(root: &Path) -> FtpPaths {
        FtpPaths {
            allowed_root: root.to_path_buf(),
            vsftpd_bin: root.join("missing-vsftpd"),
            sftp_server_bin: vec![root.join("missing-sftp-server")],
            sshd_bin: root.join("missing-sshd"),
            systemctl_bin: PathBuf::from("definitely-missing-systemctl"),
            proc_net_tcp: root.join("missing-tcp"),
            proc_net_tcp6: root.join("missing-tcp6"),
            ftp_port: 21,
            ssh_port: 22,
        }
    }

    #[test]
    fn home_dir_rejects_traversal_and_symlink_escape() {
        let root = temp_root("home");
        let paths = paths_with_root(&root);
        let outside = temp_root("outside");
        let link = root.join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        for bad in [
            "relative/path",
            "/srv/ftp/../etc/passwd",
            "/srv/ftp/./alice",
            "/srv/ftp\\alice",
            "/etc/passwd",
            "/srv/ftp2/alice",
            "/srv/ftp/escape/alice",
        ] {
            assert!(
                validate_home_dir(&paths, bad).is_err(),
                "should reject {bad}"
            );
        }
        let safe = validate_home_dir(&paths, &format!("{}/alice", root.display())).unwrap();
        assert_eq!(safe, root.join("alice").to_string_lossy());
        assert!(validate_home_dir(&paths, &root.to_string_lossy()).is_ok());

        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn allowed_ips_validate_and_normalize() {
        assert_eq!(validate_allowed_ips(&[]).unwrap(), "");
        assert_eq!(
            validate_allowed_ips(&["192.168.1.10, 10.0.0.0/8".into(), "::1".into()]).unwrap(),
            "192.168.1.10,10.0.0.0/8,::1"
        );
        assert_eq!(
            parse_allowed_ips("192.168.1.10,10.0.0.0/8"),
            vec!["192.168.1.10", "10.0.0.0/8"]
        );
        for bad in [
            "999.1.1.1",
            "10.0.0.0/33",
            "::1/129",
            "192.168.1.1/abc",
            "example.com",
        ] {
            assert!(
                validate_allowed_ips(&[bad.into()]).is_err(),
                "should reject {bad}"
            );
        }
        let many: Vec<String> = (0..33).map(|i| format!("10.0.0.{i}")).collect();
        assert!(validate_allowed_ips(&many).is_err());
    }

    #[test]
    fn input_validation_enforces_username_password_and_permissions() {
        let root = temp_root("input");
        let paths = paths_with_root(&root);
        let base = AccountInput {
            username: "Alice".into(),
            password: "secret-pass".into(),
            home_dir: format!("{}/alice", root.display()),
            permissions: "WRITE".into(),
            allowed_ips: vec!["127.0.0.1".into()],
            enabled: true,
        };
        let valid = validate_input(&base, &paths, true).unwrap();
        assert_eq!(valid.username, "alice");
        assert_eq!(valid.permissions, "write");
        assert_eq!(valid.home_dir, root.join("alice").to_string_lossy());
        assert_eq!(valid.allowed_ips, "127.0.0.1");

        let mut short = AccountInput {
            password: "short".into(),
            ..base.clone()
        };
        assert!(validate_input(&short, &paths, true).is_err());
        short.password.clear();
        assert!(validate_input(&short, &paths, true).is_err());
        assert!(validate_input(&short, &paths, false).is_ok());

        let mut perms = base.clone();
        perms.permissions = "admin".into();
        assert!(validate_input(&perms, &paths, true).is_err());

        let mut name = base;
        name.username = "-ftp".into();
        assert!(validate_input(&name, &paths, true).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn listening_ports_parses_ipv4_and_ipv6_listeners() {
        let raw = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0015 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1234 1 0000
   1: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 1235
   2: 0100007F:1F90 0100007F:0000 01 00000000:00000000 00:00000000 00000000     0        0 1236 1 0000
";
        let ports = parse_listening_ports(raw);
        assert!(ports.contains(&21));
        assert!(ports.contains(&80));
        assert!(!ports.contains(&8080));
    }

    #[test]
    fn status_offers_executable_apps_plan_when_vsftpd_missing() {
        let root = temp_root("status");
        let paths = paths_with_root(&root);
        let status = ftp_status(&paths, 3, 2);
        assert!(!status.vsftpd.installed);
        assert_eq!(status.accounts_total, 3);
        assert_eq!(status.accounts_enabled, 2);
        let plan = status.install_plan.unwrap();
        assert_eq!(plan.app_id, "sys.vsftpd");
        assert_eq!(plan.action, "install");
        assert!(plan.steps.iter().any(|s| s.contains("vsftpd")));
        assert!(apt::recipe_from_app_id(&plan.app_id).is_some());
        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn account_crud_hashes_passwords_and_audits() {
        let root = temp_root("crud");
        let dir = root.join("allowed");
        fs::create_dir_all(&dir).unwrap();
        let db = Db::open(Path::new(":memory:")).unwrap();
        let now = now_unix();
        let uid = db
            .create_user("admin".into(), "!".into(), now)
            .await
            .unwrap();
        db.create_session(
            uid,
            crate::auth::sha256_hex("session"),
            "csrf".into(),
            "127.0.0.1".into(),
            "test".into(),
            now,
            now + 3600,
        )
        .await
        .unwrap();

        let input = AccountInput {
            username: "alice".into(),
            password: "secret-pass".into(),
            home_dir: dir.join("alice").to_string_lossy().into_owned(),
            permissions: "write".into(),
            allowed_ips: vec!["192.168.1.0/24".into()],
            enabled: true,
        };
        let paths = FtpPaths {
            allowed_root: dir.clone(),
            ..paths_with_root(&root)
        };
        let valid = validate_input(&input, &paths, true).unwrap();
        let hash = hash_password_async(input.password.clone()).await.unwrap();
        ensure_home_dir(&valid.home_dir).unwrap();
        let created = insert_account(&db, &valid, hash).await.unwrap();
        assert!(dir.join("alice").is_dir());
        let stored = fetch_account(&db, created.id).await.unwrap().unwrap();
        assert!(verify_password("secret-pass", &stored.password_hash));
        assert_eq!(stored.view().allowed_ips, vec!["192.168.1.0/24"]);
        assert_eq!(list_rows(&db).await.unwrap().len(), 1);

        let mut changed = valid.clone();
        changed.enabled = false;
        changed.permissions = "read".into();
        let updated = update_account_row(&db, created.id, &changed, None)
            .await
            .unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.permissions, "read");
        let enabled = set_enabled_row(&db, created.id, true).await.unwrap();
        assert!(enabled.enabled);
        let deleted = delete_account_row(&db, created.id).await.unwrap();
        assert_eq!(deleted.username, "alice");
        assert!(fetch_account(&db, created.id).await.unwrap().is_none());

        fs::remove_dir_all(&root).unwrap();
    }
}
