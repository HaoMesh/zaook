//! 邮局管理：Postfix / Dovecot 虚拟域名与邮箱。
//!
//! 域名与邮箱元数据存于面板 SQLite（迁移 12 `mail_domains` / `mail_mailboxes`），
//! 配置渲染为 `vmail_domains`、`vmail_mailboxes`、`virtual` 三个文件写入
//! 邮局配置目录（默认 `/etc/zaook/mail`，可用 `ZAOOK_MAIL_DIR` 覆盖）。
//! 邮箱密码用 `openssl passwd -6` 生成 `{SHA512-CRYPT}` 哈希，只保存哈希不保存明文。
//! 写入后按可用性执行 `postmap`、`postfix reload`、`doveadm reload`，任一步失败回滚文件。

use std::{
    fs, io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
#[cfg(test)]
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    audit::sanitize_text,
    auth::now_unix,
    db::Db,
    error::AppError,
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/mail", get(list))
        .route("/mail/domains", post(create_domain))
        .route(
            "/mail/domains/{id}",
            put(update_domain).delete(remove_domain),
        )
        .route("/mail/mailboxes", post(create_mailbox))
        .route(
            "/mail/mailboxes/{id}",
            put(update_mailbox).delete(remove_mailbox),
        )
}

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid("bad_request", "请求内容格式错误")
}

fn domain_not_found() -> AppError {
    AppError::api(StatusCode::NOT_FOUND, "mail_domain_not_found", "域名不存在")
}

fn mailbox_not_found() -> AppError {
    AppError::api(StatusCode::NOT_FOUND, "mailbox_not_found", "邮箱不存在")
}

// ---------------------------------------------------------------------------
// 路径与数据模型
// ---------------------------------------------------------------------------

const DOMAINS_FILE: &str = "vmail_domains";
const MAILBOXES_FILE: &str = "vmail_mailboxes";
const VIRTUAL_FILE: &str = "virtual";
const MANAGED_HEADER: &str = "# Managed by zaook mail module. Do not edit by hand.\n";
const DEFAULT_QUOTA_MB: i64 = 1024;
const MAX_QUOTA_MB: i64 = 1_048_576;
const VMAIL_UID: &str = "5000";

#[derive(Clone, Debug)]
pub struct MailPaths {
    pub mail_dir: PathBuf,
    pub openssl_bin: PathBuf,
    pub postmap_bin: PathBuf,
    pub postfix_bin: PathBuf,
    pub doveadm_bin: PathBuf,
}

impl MailPaths {
    pub fn from_env() -> Self {
        let path = |key: &str, default: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(default))
        };
        Self {
            mail_dir: path("ZAOOK_MAIL_DIR", "/etc/zaook/mail"),
            openssl_bin: path("ZAOOK_OPENSSL_BIN", "openssl"),
            postmap_bin: path("ZAOOK_POSTMAP_BIN", "postmap"),
            postfix_bin: path("ZAOOK_POSTFIX_BIN", "postfix"),
            doveadm_bin: path("ZAOOK_DOVEADM_BIN", "doveadm"),
        }
    }
}

#[derive(Default, Serialize)]
pub struct ComponentStatus {
    pub available: bool,
    pub version: String,
}

#[derive(Serialize)]
pub struct MailStatus {
    pub openssl: ComponentStatus,
    pub postfix: ComponentStatus,
    pub dovecot: ComponentStatus,
    pub mail_dir: String,
}

#[derive(Serialize)]
struct MailList {
    status: MailStatus,
    domains: Vec<MailDomain>,
    mailboxes: Vec<Mailbox>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MailDomain {
    pub id: i64,
    pub domain: String,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Mailbox {
    pub id: i64,
    pub domain_id: i64,
    pub domain: String,
    pub local_part: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub quota_mb: i64,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct DomainInput {
    domain: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct MailboxInput {
    domain_id: i64,
    local_part: String,
    password: String,
    quota_mb: i64,
    #[serde(default = "default_true")]
    enabled: bool,
}

// ---------------------------------------------------------------------------
// 校验
// ---------------------------------------------------------------------------

fn valid_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return false;
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn valid_local_part(local: &str) -> bool {
    let bytes = local.as_bytes();
    (1..=64).contains(&bytes.len())
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

fn valid_password(password: &str) -> bool {
    let len = password.chars().count();
    (8..=128).contains(&len) && !password.chars().any(char::is_control)
}

fn validate_domain_input(input: &DomainInput) -> Result<MailDomain, AppError> {
    let domain = input.domain.trim().to_ascii_lowercase();
    if !valid_domain(&domain) {
        return Err(invalid(
            "mail_invalid_domain",
            "域名格式不正确，需为多级域名（如 example.com），仅含字母、数字、连字符与点",
        ));
    }
    let now = now_unix();
    Ok(MailDomain {
        id: 0,
        domain,
        enabled: input.enabled,
        created_at: now,
        updated_at: now,
    })
}

struct ValidMailbox {
    domain_id: i64,
    local_part: String,
    password: String,
    quota_mb: i64,
    enabled: bool,
}

fn validate_mailbox_input(input: &MailboxInput, creating: bool) -> Result<ValidMailbox, AppError> {
    if input.domain_id <= 0 {
        return Err(invalid("mail_invalid_domain", "请选择所属域名"));
    }
    let local_part = input.local_part.trim().to_ascii_lowercase();
    if !valid_local_part(&local_part) {
        return Err(invalid(
            "mail_invalid_local_part",
            "邮箱前缀需为 1-64 位字母、数字或 ._+-，不能以点开头、结尾或连续出现",
        ));
    }
    let quota_mb = if input.quota_mb == 0 {
        DEFAULT_QUOTA_MB
    } else {
        input.quota_mb
    };
    if !(1..=MAX_QUOTA_MB).contains(&quota_mb) {
        return Err(invalid(
            "mail_invalid_quota",
            "邮箱配额需为 1-1048576 MB 的整数",
        ));
    }
    if creating && input.password.is_empty() {
        return Err(invalid("mail_invalid_password", "新建邮箱必须设置密码"));
    }
    if !input.password.is_empty() && !valid_password(&input.password) {
        return Err(invalid(
            "mail_invalid_password",
            "密码长度需为 8-128 位且不能包含控制字符",
        ));
    }
    Ok(ValidMailbox {
        domain_id: input.domain_id,
        local_part,
        password: input.password.clone(),
        quota_mb,
        enabled: input.enabled,
    })
}

// ---------------------------------------------------------------------------
// 配置渲染
// ---------------------------------------------------------------------------

/// 生成 Postfix `virtual_mailbox_domains` 映射（`domain domain`）。
pub fn render_domains(domains: &[MailDomain]) -> String {
    let mut out = String::from(MANAGED_HEADER);
    for domain in domains.iter().filter(|d| d.enabled) {
        out.push_str(&format!("{} {}\n", domain.domain, domain.domain));
    }
    out
}

/// 生成 Postfix `virtual_alias_maps` 映射（`user@domain user@domain`）。
pub fn render_virtual(domains: &[MailDomain], mailboxes: &[Mailbox]) -> String {
    let enabled: Vec<&str> = domains
        .iter()
        .filter(|d| d.enabled)
        .map(|d| d.domain.as_str())
        .collect();
    let mut out = String::from(MANAGED_HEADER);
    for mailbox in mailboxes
        .iter()
        .filter(|m| m.enabled && enabled.contains(&m.domain.as_str()))
    {
        let address = format!("{}@{}", mailbox.local_part, mailbox.domain);
        out.push_str(&format!("{address} {address}\n"));
    }
    out
}

/// 生成 Dovecot passwd-file 格式的 `vmail_mailboxes`（含 `{SHA512-CRYPT}` 哈希与配额）。
pub fn render_mailboxes(domains: &[MailDomain], mailboxes: &[Mailbox]) -> String {
    let enabled: Vec<&str> = domains
        .iter()
        .filter(|d| d.enabled)
        .map(|d| d.domain.as_str())
        .collect();
    let mut out = String::from(MANAGED_HEADER);
    for mailbox in mailboxes
        .iter()
        .filter(|m| m.enabled && enabled.contains(&m.domain.as_str()))
    {
        out.push_str(&format!(
            "{}@{}:{}:{}:{}::/var/vmail/{}/{}::userdb_quota_rule=*:storage={}M\n",
            mailbox.local_part,
            mailbox.domain,
            mailbox.password_hash,
            VMAIL_UID,
            VMAIL_UID,
            mailbox.domain,
            mailbox.local_part,
            mailbox.quota_mb,
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// 外部命令
// ---------------------------------------------------------------------------

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// 二进制可用性：含路径分隔符按绝对/相对路径判断，否则在 `PATH` 中查找。
fn binary_available(bin: &Path) -> bool {
    if bin.components().count() > 1 || bin.is_absolute() {
        return is_executable(bin);
    }
    let Some(name) = bin.to_str() else {
        return false;
    };
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| is_executable(&dir.join(name)))
    })
}

/// 执行外部命令：二进制不存在时返回 `Ok(None)`；非零退出返回 `Err(详情)`。
fn run_optional(bin: &Path, args: &[&str], input: Option<&str>) -> Result<Option<String>, String> {
    let mut attempt = 0;
    let mut child = loop {
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(child) => break child,
            // 并发写入可执行脚本时 fork 可能短暂继承写句柄导致 ETXTBSY。
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.raw_os_error() == Some(26) && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("无法执行 {}：{e}", bin.display())),
        }
    };
    if let Some(text) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        use std::io::Write;
        let _ = stdin.write_all(text.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("等待 {} 失败：{e}", bin.display()))?;
    if output.status.success() {
        Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = sanitize_text(stderr.trim()).chars().take(300).collect();
        Err(format!(
            "{} 执行失败（{}）：{detail}",
            bin.display(),
            output.status
        ))
    }
}

fn openssl_status(paths: &MailPaths) -> ComponentStatus {
    if !binary_available(&paths.openssl_bin) {
        return ComponentStatus::default();
    }
    match run_optional(&paths.openssl_bin, &["version"], None) {
        Ok(Some(text)) => {
            let version: String = sanitize_text(text.lines().next().unwrap_or_default().trim())
                .chars()
                .take(160)
                .collect();
            ComponentStatus {
                available: !version.is_empty(),
                version,
            }
        }
        Ok(None) => ComponentStatus::default(),
        Err(err) => ComponentStatus {
            available: false,
            version: err.chars().take(160).collect(),
        },
    }
}

fn installed_status(bin: &Path) -> ComponentStatus {
    ComponentStatus {
        available: binary_available(bin),
        version: String::new(),
    }
}

/// 探测 OpenSSL / Postfix / Dovecot 与配置目录。
pub fn mail_status(paths: &MailPaths) -> MailStatus {
    MailStatus {
        openssl: openssl_status(paths),
        postfix: installed_status(&paths.postfix_bin),
        dovecot: installed_status(&paths.doveadm_bin),
        mail_dir: paths.mail_dir.to_string_lossy().into_owned(),
    }
}

/// 用 `openssl passwd -6` 生成 `{SHA512-CRYPT}` 哈希；密码经 stdin 传入，不出现在 argv。
pub fn hash_password(paths: &MailPaths, password: &str) -> Result<String, AppError> {
    if !valid_password(password) {
        return Err(invalid(
            "mail_invalid_password",
            "密码长度需为 8-128 位且不能包含控制字符",
        ));
    }
    let output = run_optional(
        &paths.openssl_bin,
        &["passwd", "-6", "-stdin"],
        Some(password),
    )
    .map_err(|e| {
        AppError::api(
            StatusCode::CONFLICT,
            "mail_hash_failed",
            format!("生成邮箱密码哈希失败：{e}"),
        )
    })?;
    let Some(text) = output else {
        return Err(AppError::api(
            StatusCode::SERVICE_UNAVAILABLE,
            "openssl_unavailable",
            "未检测到 OpenSSL，无法生成邮箱密码哈希",
        ));
    };
    let hash = text.trim();
    if !hash.starts_with("$6$")
        || hash.len() > 256
        || hash.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "mail_hash_failed",
            "OpenSSL 返回的密码哈希格式不正确",
        ));
    }
    Ok(format!("{{SHA512-CRYPT}}{hash}"))
}

// ---------------------------------------------------------------------------
// 文件写入与回滚
// ---------------------------------------------------------------------------

fn managed_paths(dir: &Path) -> Vec<PathBuf> {
    vec![
        dir.join(DOMAINS_FILE),
        dir.join(MAILBOXES_FILE),
        dir.join(VIRTUAL_FILE),
        dir.join(format!("{DOMAINS_FILE}.db")),
        dir.join(format!("{VIRTUAL_FILE}.db")),
    ]
}

fn snapshot(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    managed_paths(dir)
        .into_iter()
        .map(|path| {
            let prev = fs::read(&path).ok();
            (path, prev)
        })
        .collect()
}

fn restore(snap: &[(PathBuf, Option<Vec<u8>>)]) {
    for (path, prev) in snap {
        match prev {
            Some(bytes) => {
                let _ = fs::write(path, bytes);
            }
            None => {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let tmp = path.with_extension("tmp");
    let result = (|| -> io::Result<()> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o640)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o640))?;
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Internal(format!(
            "写入邮局配置失败（{}）：{e}",
            path.display()
        )));
    }
    Ok(())
}

/// 写入三个邮局配置文件，执行 postmap / postfix reload / doveadm reload；失败时回滚全部文件。
pub fn apply_files(
    paths: &MailPaths,
    domains: &[MailDomain],
    mailboxes: &[Mailbox],
) -> Result<(), AppError> {
    fs::create_dir_all(&paths.mail_dir).map_err(|e| {
        AppError::Internal(format!(
            "创建邮局配置目录失败（{}）：{e}",
            paths.mail_dir.display()
        ))
    })?;
    let snap = snapshot(&paths.mail_dir);
    let result = (|| -> Result<(), AppError> {
        write_private(
            &paths.mail_dir.join(DOMAINS_FILE),
            render_domains(domains).as_bytes(),
        )?;
        write_private(
            &paths.mail_dir.join(MAILBOXES_FILE),
            render_mailboxes(domains, mailboxes).as_bytes(),
        )?;
        write_private(
            &paths.mail_dir.join(VIRTUAL_FILE),
            render_virtual(domains, mailboxes).as_bytes(),
        )?;
        for name in [DOMAINS_FILE, VIRTUAL_FILE] {
            let file = paths.mail_dir.join(name);
            let Some(arg) = file.to_str() else {
                return Err(AppError::Internal("邮局配置目录路径不是合法 UTF-8".into()));
            };
            run_optional(&paths.postmap_bin, &[arg], None).map_err(|e| {
                AppError::api(
                    StatusCode::CONFLICT,
                    "mail_postmap_failed",
                    format!("postmap 执行失败：{e}"),
                )
            })?;
        }
        run_optional(&paths.postfix_bin, &["reload"], None).map_err(|e| {
            AppError::api(
                StatusCode::CONFLICT,
                "mail_reload_failed",
                format!("Postfix 重载失败：{e}"),
            )
        })?;
        run_optional(&paths.doveadm_bin, &["reload"], None).map_err(|e| {
            AppError::api(
                StatusCode::CONFLICT,
                "mail_reload_failed",
                format!("Dovecot 重载失败：{e}"),
            )
        })?;
        Ok(())
    })();
    if result.is_err() {
        restore(&snap);
    }
    result
}

async fn apply_state(
    _state: &AppState,
    domains: &[MailDomain],
    mailboxes: &[Mailbox],
) -> Result<(), AppError> {
    let paths = MailPaths::from_env();
    let domains = domains.to_vec();
    let mailboxes = mailboxes.to_vec();
    tokio::task::spawn_blocking(move || apply_files(&paths, &domains, &mailboxes))
        .await
        .map_err(|e| AppError::Internal(format!("mail.apply: {e}")))?
}

// ---------------------------------------------------------------------------
// 数据库
// ---------------------------------------------------------------------------

fn row_to_domain(row: &rusqlite::Row<'_>) -> rusqlite::Result<MailDomain> {
    Ok(MailDomain {
        id: row.get("id")?,
        domain: row.get("domain")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_mailbox(row: &rusqlite::Row<'_>) -> rusqlite::Result<Mailbox> {
    Ok(Mailbox {
        id: row.get("id")?,
        domain_id: row.get("domain_id")?,
        domain: row.get("domain")?,
        local_part: row.get("local_part")?,
        password_hash: row.get("password_hash")?,
        quota_mb: row.get("quota_mb")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

async fn list_domains(db: &Db) -> Result<Vec<MailDomain>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare("SELECT * FROM mail_domains ORDER BY domain, id")?;
        let rows = stmt.query_map([], row_to_domain)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
    .await
}

#[cfg(test)]
async fn get_domain(db: &Db, id: i64) -> Result<Option<MailDomain>, AppError> {
    db.with_conn(move |conn| {
        Ok(conn
            .query_row(
                "SELECT * FROM mail_domains WHERE id = ?1",
                [id],
                row_to_domain,
            )
            .optional()?)
    })
    .await
}

async fn list_mailboxes(db: &Db) -> Result<Vec<Mailbox>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT m.id, m.domain_id, d.domain AS domain, m.local_part, m.password_hash,
                    m.quota_mb, m.enabled, m.created_at, m.updated_at
             FROM mail_mailboxes m JOIN mail_domains d ON d.id = m.domain_id
             ORDER BY d.domain, m.local_part, m.id",
        )?;
        let rows = stmt.query_map([], row_to_mailbox)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
    .await
}

#[cfg(test)]
async fn get_mailbox(db: &Db, id: i64) -> Result<Option<Mailbox>, AppError> {
    db.with_conn(move |conn| {
        Ok(conn
            .query_row(
                "SELECT m.id, m.domain_id, d.domain AS domain, m.local_part, m.password_hash,
                        m.quota_mb, m.enabled, m.created_at, m.updated_at
                 FROM mail_mailboxes m JOIN mail_domains d ON d.id = m.domain_id
                 WHERE m.id = ?1",
                [id],
                row_to_mailbox,
            )
            .optional()?)
    })
    .await
}

fn is_unique_violation(err: &AppError) -> bool {
    matches!(
        err,
        AppError::Db(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}

async fn insert_domain_row(db: &Db, domain: &MailDomain) -> Result<MailDomain, AppError> {
    let name = domain.domain.clone();
    let enabled = if domain.enabled { 1i64 } else { 0i64 };
    let now = domain.updated_at;
    let id = db
        .with_conn(move |conn| {
            conn.execute(
                "INSERT INTO mail_domains (domain, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?3)",
                params![name, enabled, now],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .map_err(|e| {
            if is_unique_violation(&e) {
                invalid("mail_domain_exists", "域名已存在")
            } else {
                e
            }
        })?;
    let mut saved = domain.clone();
    saved.id = id;
    Ok(saved)
}

async fn update_domain_row(db: &Db, domain: &MailDomain) -> Result<bool, AppError> {
    let id = domain.id;
    let name = domain.domain.clone();
    let enabled = if domain.enabled { 1i64 } else { 0i64 };
    let now = domain.updated_at;
    db.with_conn(move |conn| {
        let changed = conn.execute(
            "UPDATE mail_domains SET domain = ?2, enabled = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, name, enabled, now],
        )?;
        Ok(changed > 0)
    })
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            invalid("mail_domain_exists", "域名已存在")
        } else {
            e
        }
    })
}

async fn delete_domain_row(db: &Db, id: i64) -> Result<bool, AppError> {
    db.with_conn(move |conn| {
        let changed = conn.execute("DELETE FROM mail_domains WHERE id = ?1", [id])?;
        Ok(changed > 0)
    })
    .await
}

async fn insert_mailbox_row(db: &Db, mailbox: &Mailbox) -> Result<Mailbox, AppError> {
    let domain_id = mailbox.domain_id;
    let local_part = mailbox.local_part.clone();
    let password_hash = mailbox.password_hash.clone();
    let quota_mb = mailbox.quota_mb;
    let enabled = if mailbox.enabled { 1i64 } else { 0i64 };
    let now = mailbox.updated_at;
    let id = db
        .with_conn(move |conn| {
            conn.execute(
                "INSERT INTO mail_mailboxes
                 (domain_id, local_part, password_hash, quota_mb, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![domain_id, local_part, password_hash, quota_mb, enabled, now],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .map_err(|e| {
            if is_unique_violation(&e) {
                invalid("mailbox_exists", "该域名下已存在同名邮箱")
            } else {
                e
            }
        })?;
    let mut saved = mailbox.clone();
    saved.id = id;
    Ok(saved)
}

async fn update_mailbox_row(db: &Db, mailbox: &Mailbox) -> Result<bool, AppError> {
    let id = mailbox.id;
    let domain_id = mailbox.domain_id;
    let local_part = mailbox.local_part.clone();
    let password_hash = mailbox.password_hash.clone();
    let quota_mb = mailbox.quota_mb;
    let enabled = if mailbox.enabled { 1i64 } else { 0i64 };
    let now = mailbox.updated_at;
    db.with_conn(move |conn| {
        let changed = conn.execute(
            "UPDATE mail_mailboxes SET domain_id = ?2, local_part = ?3, password_hash = ?4,
                    quota_mb = ?5, enabled = ?6, updated_at = ?7
             WHERE id = ?1",
            params![
                id,
                domain_id,
                local_part,
                password_hash,
                quota_mb,
                enabled,
                now
            ],
        )?;
        Ok(changed > 0)
    })
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            invalid("mailbox_exists", "该域名下已存在同名邮箱")
        } else {
            e
        }
    })
}

async fn delete_mailbox_row(db: &Db, id: i64) -> Result<bool, AppError> {
    db.with_conn(move |conn| {
        let changed = conn.execute("DELETE FROM mail_mailboxes WHERE id = ?1", [id])?;
        Ok(changed > 0)
    })
    .await
}

// ---------------------------------------------------------------------------
// 处理器
// ---------------------------------------------------------------------------

async fn list(access: FileAccess) -> Reply<MailList> {
    let db = access.state.db.clone();
    let domains = list_domains(&db).await?;
    let mailboxes = list_mailboxes(&db).await?;
    let status = tokio::task::spawn_blocking(|| mail_status(&MailPaths::from_env()))
        .await
        .map_err(|e| AppError::Internal(format!("mail.status: {e}")))?;
    Ok(Json(ApiResponse {
        data: MailList {
            status,
            domains,
            mailboxes,
        },
    }))
}

async fn create_domain(
    access: FileAccess,
    payload: Result<Json<DomainInput>, JsonRejection>,
) -> Reply<MailDomain> {
    save_domain(access, None, payload).await
}

async fn update_domain(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<DomainInput>, JsonRejection>,
) -> Reply<MailDomain> {
    save_domain(access, Some(id), payload).await
}

async fn save_domain(
    access: FileAccess,
    id: Option<i64>,
    payload: Result<Json<DomainInput>, JsonRejection>,
) -> Reply<MailDomain> {
    let started = Instant::now();
    let action = if id.is_some() {
        "mail.domain.update"
    } else {
        "mail.domain.create"
    };
    let mut target = id.map(|id| format!("mail-domain#{id}")).unwrap_or_default();
    let mut detail = json!({ "id": id });
    let result = async {
        let Json(input) = payload.map_err(bad_request)?;
        let domain = validate_domain_input(&input)?;
        target = sanitize_text(&domain.domain);
        detail["domain"] = json!(sanitize_text(&domain.domain));
        detail["enabled"] = json!(domain.enabled);
        let db = &access.state.db;
        let (mut domains, mailboxes) = (list_domains(db).await?, list_mailboxes(db).await?);
        if let Some(id) = id
            && !domains.iter().any(|d| d.id == id)
        {
            return Err(domain_not_found());
        }
        if domains
            .iter()
            .any(|d| d.domain == domain.domain && Some(d.id) != id)
        {
            return Err(invalid("mail_domain_exists", "域名已存在"));
        }
        let prev_domains = domains.clone();
        match id {
            Some(id) => {
                let existing = domains
                    .iter()
                    .find(|d| d.id == id)
                    .cloned()
                    .ok_or_else(domain_not_found)?;
                let mut updated = domain;
                updated.id = id;
                updated.created_at = existing.created_at;
                updated.updated_at = now_unix();
                if let Some(slot) = domains.iter_mut().find(|d| d.id == id) {
                    *slot = updated.clone();
                }
                apply_state(&access.state, &domains, &mailboxes).await?;
                match update_domain_row(db, &updated).await {
                    Ok(true) => Ok(updated),
                    Ok(false) => Err(domain_not_found()),
                    Err(err) => {
                        let _ = apply_state(&access.state, &prev_domains, &mailboxes).await;
                        Err(err)
                    }
                }
            }
            None => {
                domains.push(domain.clone());
                apply_state(&access.state, &domains, &mailboxes).await?;
                match insert_domain_row(db, &domain).await {
                    Ok(saved) => Ok(saved),
                    Err(err) => {
                        let _ = apply_state(&access.state, &prev_domains, &mailboxes).await;
                        Err(err)
                    }
                }
            }
        }
    }
    .await;
    let data = access
        .audited(action, &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn remove_domain(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let mut target = format!("mail-domain#{id}");
    let result = async {
        let db = &access.state.db;
        let (mut domains, mailboxes) = (list_domains(db).await?, list_mailboxes(db).await?);
        let existing = domains
            .iter()
            .find(|d| d.id == id)
            .cloned()
            .ok_or_else(domain_not_found)?;
        target = sanitize_text(&existing.domain);
        if mailboxes.iter().any(|m| m.domain_id == id) {
            return Err(invalid(
                "mail_domain_in_use",
                "该域名下仍有邮箱，请先删除对应邮箱",
            ));
        }
        let prev_domains = domains.clone();
        domains.retain(|d| d.id != id);
        apply_state(&access.state, &domains, &mailboxes).await?;
        match delete_domain_row(db, id).await {
            Ok(true) => Ok(json!({ "ok": true })),
            Ok(false) => Err(domain_not_found()),
            Err(err) => {
                let _ = apply_state(&access.state, &prev_domains, &mailboxes).await;
                Err(err)
            }
        }
    }
    .await;
    let data = access
        .audited(
            "mail.domain.delete",
            &target,
            json!({ "id": id }),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn create_mailbox(
    access: FileAccess,
    payload: Result<Json<MailboxInput>, JsonRejection>,
) -> Reply<Mailbox> {
    save_mailbox(access, None, payload).await
}

async fn update_mailbox(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<MailboxInput>, JsonRejection>,
) -> Reply<Mailbox> {
    save_mailbox(access, Some(id), payload).await
}

async fn save_mailbox(
    access: FileAccess,
    id: Option<i64>,
    payload: Result<Json<MailboxInput>, JsonRejection>,
) -> Reply<Mailbox> {
    let started = Instant::now();
    let action = if id.is_some() {
        "mail.mailbox.update"
    } else {
        "mail.mailbox.create"
    };
    let mut target = id.map(|id| format!("mailbox#{id}")).unwrap_or_default();
    let mut detail = json!({ "id": id });
    let result = async {
        let Json(input) = payload.map_err(bad_request)?;
        let valid = validate_mailbox_input(&input, id.is_none())?;
        let db = &access.state.db;
        let (domains, mut mailboxes) = (list_domains(db).await?, list_mailboxes(db).await?);
        let domain = domains
            .iter()
            .find(|d| d.id == valid.domain_id)
            .cloned()
            .ok_or_else(|| invalid("mail_invalid_domain", "所属域名不存在"))?;
        target = sanitize_text(&format!("{}@{}", valid.local_part, domain.domain));
        detail["domain_id"] = json!(domain.id);
        detail["domain"] = json!(sanitize_text(&domain.domain));
        detail["local_part"] = json!(sanitize_text(&valid.local_part));
        detail["quota_mb"] = json!(valid.quota_mb);
        detail["enabled"] = json!(valid.enabled);
        if let Some(id) = id
            && !mailboxes.iter().any(|m| m.id == id)
        {
            return Err(mailbox_not_found());
        }
        if mailboxes.iter().any(|m| {
            m.domain_id == valid.domain_id && m.local_part == valid.local_part && Some(m.id) != id
        }) {
            return Err(invalid("mailbox_exists", "该域名下已存在同名邮箱"));
        }
        let paths = MailPaths::from_env();
        let password = valid.password.clone();
        let new_hash = if password.is_empty() {
            None
        } else {
            let hashed = tokio::task::spawn_blocking(move || hash_password(&paths, &password))
                .await
                .map_err(|e| AppError::Internal(format!("mail.hash: {e}")))??;
            Some(hashed)
        };
        let prev_mailboxes = mailboxes.clone();
        let now = now_unix();
        match id {
            Some(id) => {
                let existing = mailboxes
                    .iter()
                    .find(|m| m.id == id)
                    .cloned()
                    .ok_or_else(mailbox_not_found)?;
                let updated = Mailbox {
                    id,
                    domain_id: valid.domain_id,
                    domain: domain.domain.clone(),
                    local_part: valid.local_part.clone(),
                    password_hash: new_hash.unwrap_or(existing.password_hash),
                    quota_mb: valid.quota_mb,
                    enabled: valid.enabled,
                    created_at: existing.created_at,
                    updated_at: now,
                };
                if let Some(slot) = mailboxes.iter_mut().find(|m| m.id == id) {
                    *slot = updated.clone();
                }
                apply_state(&access.state, &domains, &mailboxes).await?;
                match update_mailbox_row(db, &updated).await {
                    Ok(true) => Ok(updated),
                    Ok(false) => Err(mailbox_not_found()),
                    Err(err) => {
                        let _ = apply_state(&access.state, &domains, &prev_mailboxes).await;
                        Err(err)
                    }
                }
            }
            None => {
                let password_hash = new_hash
                    .ok_or_else(|| invalid("mail_invalid_password", "新建邮箱必须设置密码"))?;
                let mailbox = Mailbox {
                    id: 0,
                    domain_id: valid.domain_id,
                    domain: domain.domain.clone(),
                    local_part: valid.local_part.clone(),
                    password_hash,
                    quota_mb: valid.quota_mb,
                    enabled: valid.enabled,
                    created_at: now,
                    updated_at: now,
                };
                mailboxes.push(mailbox.clone());
                apply_state(&access.state, &domains, &mailboxes).await?;
                match insert_mailbox_row(db, &mailbox).await {
                    Ok(saved) => Ok(saved),
                    Err(err) => {
                        let _ = apply_state(&access.state, &domains, &prev_mailboxes).await;
                        Err(err)
                    }
                }
            }
        }
    }
    .await;
    let data = access
        .audited(action, &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn remove_mailbox(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let mut target = format!("mailbox#{id}");
    let result = async {
        let db = &access.state.db;
        let (domains, mut mailboxes) = (list_domains(db).await?, list_mailboxes(db).await?);
        let existing = mailboxes
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(mailbox_not_found)?;
        target = sanitize_text(&format!("{}@{}", existing.local_part, existing.domain));
        let prev_mailboxes = mailboxes.clone();
        mailboxes.retain(|m| m.id != id);
        apply_state(&access.state, &domains, &mailboxes).await?;
        match delete_mailbox_row(db, id).await {
            Ok(true) => Ok(json!({ "ok": true })),
            Ok(false) => Err(mailbox_not_found()),
            Err(err) => {
                let _ = apply_state(&access.state, &domains, &prev_mailboxes).await;
                Err(err)
            }
        }
    }
    .await;
    let data = access
        .audited(
            "mail.mailbox.delete",
            &target,
            json!({ "id": id }),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(dir: &Path) -> MailPaths {
        MailPaths {
            mail_dir: dir.join("mail"),
            openssl_bin: dir.join("openssl"),
            postmap_bin: dir.join("postmap"),
            postfix_bin: dir.join("postfix"),
            doveadm_bin: dir.join("doveadm"),
        }
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn ok_scripts(dir: &Path) {
        script(
            dir,
            "openssl",
            "#!/bin/sh\nif [ \"$1\" = \"version\" ]; then echo 'OpenSSL 3.5.5 4 Jul 2025'; exit 0; fi\ncat >/dev/null\necho '$6$testsalt$testhash'\n",
        );
        script(dir, "postmap", "#!/bin/sh\nexit 0\n");
        script(dir, "postfix", "#!/bin/sh\nexit 0\n");
        script(dir, "doveadm", "#!/bin/sh\nexit 0\n");
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zaook-mail-{label}-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn domain(name: &str, enabled: bool) -> MailDomain {
        MailDomain {
            id: 1,
            domain: name.into(),
            enabled,
            created_at: 1,
            updated_at: 1,
        }
    }

    fn mailbox(domain: &str, local: &str, enabled: bool) -> Mailbox {
        Mailbox {
            id: 1,
            domain_id: 1,
            domain: domain.into(),
            local_part: local.into(),
            password_hash: "{SHA512-CRYPT}$6$salt$hash".into(),
            quota_mb: 2048,
            enabled,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn domains_and_local_parts_are_strictly_validated() {
        for name in ["example.com", "mail.example.com", "a-b.example.co"] {
            assert!(valid_domain(name));
        }
        for name in [
            "",
            "localhost",
            ".example.com",
            "example.com.",
            "exa mple.com",
            "exa_mple.com",
            "-bad.com",
            "bad-.com",
            "a..b.com",
            "example.com\n",
            "example.com;id",
            &format!("{}.com", "a".repeat(64)),
        ] {
            assert!(!valid_domain(name), "should reject {name:?}");
        }
        for local in ["alice", "a.b-c_d+e", "A1", &"x".repeat(64)] {
            assert!(valid_local_part(local));
        }
        for local in [
            "",
            ".alice",
            "alice.",
            "a..b",
            "a b",
            "a@b",
            "a\nb",
            "a:b",
            &"x".repeat(65),
        ] {
            assert!(!valid_local_part(local), "should reject {local:?}");
        }
    }

    #[test]
    fn input_validation_normalizes_and_rejects_bad_values() {
        let input = DomainInput {
            domain: " Example.COM ".into(),
            enabled: true,
        };
        let parsed = validate_domain_input(&input).unwrap();
        assert_eq!(parsed.domain, "example.com");

        let bad = DomainInput {
            domain: "bad_domain".into(),
            enabled: true,
        };
        assert_eq!(
            validate_domain_input(&bad).err().unwrap().code(),
            "mail_invalid_domain"
        );

        let ok = MailboxInput {
            domain_id: 3,
            local_part: " Alice ".into(),
            password: "secret-pass".into(),
            quota_mb: 0,
            enabled: true,
        };
        let parsed = validate_mailbox_input(&ok, true).unwrap();
        assert_eq!(parsed.local_part, "alice");
        assert_eq!(parsed.quota_mb, DEFAULT_QUOTA_MB);

        let mut bad = ok.clone();
        bad.domain_id = 0;
        assert_eq!(
            validate_mailbox_input(&bad, true).err().unwrap().code(),
            "mail_invalid_domain"
        );
        let mut bad = ok.clone();
        bad.local_part = "a b".into();
        assert_eq!(
            validate_mailbox_input(&bad, true).err().unwrap().code(),
            "mail_invalid_local_part"
        );
        let mut bad = ok.clone();
        bad.quota_mb = MAX_QUOTA_MB + 1;
        assert_eq!(
            validate_mailbox_input(&bad, true).err().unwrap().code(),
            "mail_invalid_quota"
        );
        let mut bad = ok.clone();
        bad.password = "short".into();
        assert_eq!(
            validate_mailbox_input(&bad, true).err().unwrap().code(),
            "mail_invalid_password"
        );
        let mut bad = ok.clone();
        bad.password.clear();
        assert_eq!(
            validate_mailbox_input(&bad, true).err().unwrap().code(),
            "mail_invalid_password"
        );
        // 编辑时留空密码表示保留原密码。
        assert!(validate_mailbox_input(&bad, false).is_ok());
    }

    #[test]
    fn renders_maps_and_dovecot_passwd_file() {
        let domains = [domain("example.com", true), domain("off.example", false)];
        let mailboxes = [
            mailbox("example.com", "alice", true),
            mailbox("example.com", "bob", false),
            mailbox("off.example", "carol", true),
        ];
        let domains_text = render_domains(&domains);
        assert!(domains_text.contains("example.com example.com\n"));
        assert!(!domains_text.contains("off.example"));

        let virtual_text = render_virtual(&domains, &mailboxes);
        assert!(virtual_text.contains("alice@example.com alice@example.com\n"));
        assert!(!virtual_text.contains("bob@example.com"));
        assert!(!virtual_text.contains("carol@off.example"));

        let mailboxes_text = render_mailboxes(&domains, &mailboxes);
        assert!(mailboxes_text.contains(
            "alice@example.com:{SHA512-CRYPT}$6$salt$hash:5000:5000::/var/vmail/example.com/alice::userdb_quota_rule=*:storage=2048M\n"
        ));
        assert!(!mailboxes_text.contains("bob@example.com"));
        assert!(!mailboxes_text.contains("carol@off.example"));
        assert!(!mailboxes_text.contains("example.com/example.com"));
    }

    #[test]
    fn hashes_password_with_openssl_and_rejects_bad_output() {
        let dir = temp_dir("hash");
        ok_scripts(&dir);
        let p = paths(&dir);
        let hash = hash_password(&p, "secret-pass").unwrap();
        assert_eq!(hash, "{SHA512-CRYPT}$6$testsalt$testhash");
        assert_eq!(
            hash_password(&p, "short").err().unwrap().code(),
            "mail_invalid_password"
        );
        script(
            &dir,
            "openssl",
            "#!/bin/sh\ncat >/dev/null\necho 'not-a-hash'\n",
        );
        assert_eq!(
            hash_password(&p, "secret-pass").err().unwrap().code(),
            "mail_hash_failed"
        );
        fs::remove_file(dir.join("openssl")).unwrap();
        assert_eq!(
            hash_password(&p, "secret-pass").err().unwrap().code(),
            "openssl_unavailable"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn apply_writes_files_and_rolls_back_on_reload_failure() {
        let dir = temp_dir("apply");
        ok_scripts(&dir);
        let p = paths(&dir);
        let domains = vec![domain("example.com", true)];
        let mailboxes = vec![mailbox("example.com", "alice", true)];
        apply_files(&p, &domains, &mailboxes).unwrap();
        let domains_file = p.mail_dir.join(DOMAINS_FILE);
        let virtual_file = p.mail_dir.join(VIRTUAL_FILE);
        let mailboxes_file = p.mail_dir.join(MAILBOXES_FILE);
        let before_domains = fs::read_to_string(&domains_file).unwrap();
        let before_virtual = fs::read_to_string(&virtual_file).unwrap();
        let before_mailboxes = fs::read_to_string(&mailboxes_file).unwrap();
        assert!(before_domains.contains("example.com example.com"));
        assert!(before_virtual.contains("alice@example.com"));
        assert!(before_mailboxes.contains("{SHA512-CRYPT}"));
        let mode = fs::metadata(&mailboxes_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);

        // postfix reload 失败：三个文件恢复为旧内容。
        script(
            &dir,
            "postfix",
            "#!/bin/sh\necho 'postfix reload failed' >&2\nexit 1\n",
        );
        let mut changed_domains = domains.clone();
        changed_domains.push(domain("new.example", true));
        let mut changed_mailboxes = mailboxes.clone();
        changed_mailboxes.push(mailbox("new.example", "bob", true));
        let err = apply_files(&p, &changed_domains, &changed_mailboxes).unwrap_err();
        assert_eq!(err.code(), "mail_reload_failed");
        assert_eq!(fs::read_to_string(&domains_file).unwrap(), before_domains);
        assert_eq!(fs::read_to_string(&virtual_file).unwrap(), before_virtual);
        assert_eq!(
            fs::read_to_string(&mailboxes_file).unwrap(),
            before_mailboxes
        );

        // 首次写入失败时不残留任何配置文件。
        let fresh = temp_dir("apply-fresh");
        ok_scripts(&fresh);
        script(&fresh, "doveadm", "#!/bin/sh\nexit 1\n");
        let fp = paths(&fresh);
        let err = apply_files(&fp, &domains, &mailboxes).unwrap_err();
        assert_eq!(err.code(), "mail_reload_failed");
        for name in [DOMAINS_FILE, MAILBOXES_FILE, VIRTUAL_FILE] {
            assert!(!fp.mail_dir.join(name).exists(), "{name} should be removed");
        }

        // 外部命令全部缺失时仅写文件，不报错。
        let bare = temp_dir("apply-bare");
        let bp = paths(&bare);
        apply_files(&bp, &domains, &mailboxes).unwrap();
        assert!(bp.mail_dir.join(DOMAINS_FILE).is_file());

        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(fresh).unwrap();
        fs::remove_dir_all(bare).unwrap();
    }

    #[test]
    fn status_reports_components_and_missing_binaries() {
        let dir = temp_dir("status");
        ok_scripts(&dir);
        let p = paths(&dir);
        let status = mail_status(&p);
        assert!(status.openssl.available);
        assert_eq!(status.openssl.version, "OpenSSL 3.5.5 4 Jul 2025");
        assert!(status.postfix.available && status.dovecot.available);
        assert!(status.mail_dir.ends_with("mail"));

        fs::remove_file(dir.join("doveadm")).unwrap();
        fs::remove_file(dir.join("openssl")).unwrap();
        let status = mail_status(&p);
        assert!(!status.openssl.available && !status.dovecot.available);
        assert!(status.postfix.available);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn database_roundtrip_preserves_hash_and_enforces_uniqueness() {
        let dir = temp_dir("db");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let saved_domain = insert_domain_row(&db, &domain("example.com", true))
            .await
            .unwrap();
        assert!(saved_domain.id > 0);
        assert_eq!(
            insert_domain_row(&db, &domain("example.com", true))
                .await
                .err()
                .unwrap()
                .code(),
            "mail_domain_exists"
        );
        let mut mb = mailbox("example.com", "alice", true);
        mb.domain_id = saved_domain.id;
        mb.password_hash = "{SHA512-CRYPT}$6$one".into();
        let saved_mb = insert_mailbox_row(&db, &mb).await.unwrap();
        assert!(saved_mb.id > 0);
        assert_eq!(
            insert_mailbox_row(&db, &mb).await.err().unwrap().code(),
            "mailbox_exists"
        );

        let list = list_mailboxes(&db).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].domain, "example.com");
        assert_eq!(list[0].local_part, "alice");
        assert_eq!(list[0].password_hash, "{SHA512-CRYPT}$6$one");
        let serialized = serde_json::to_value(&list[0]).unwrap();
        assert!(serialized.get("password_hash").is_none());

        let mut updated = saved_mb.clone();
        updated.quota_mb = 4096;
        updated.password_hash = "{SHA512-CRYPT}$6$two".into();
        updated.updated_at = 99;
        assert!(update_mailbox_row(&db, &updated).await.unwrap());
        let loaded = get_mailbox(&db, saved_mb.id).await.unwrap().unwrap();
        assert_eq!(loaded.quota_mb, 4096);
        assert_eq!(loaded.password_hash, "{SHA512-CRYPT}$6$two");

        let mut renamed = saved_domain.clone();
        renamed.domain = "renamed.example".into();
        renamed.enabled = false;
        renamed.updated_at = 50;
        assert!(update_domain_row(&db, &renamed).await.unwrap());
        assert_eq!(
            get_domain(&db, saved_domain.id)
                .await
                .unwrap()
                .unwrap()
                .domain,
            "renamed.example"
        );

        assert!(delete_mailbox_row(&db, saved_mb.id).await.unwrap());
        assert!(get_mailbox(&db, saved_mb.id).await.unwrap().is_none());
        assert!(delete_domain_row(&db, saved_domain.id).await.unwrap());
        assert!(get_domain(&db, saved_domain.id).await.unwrap().is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
