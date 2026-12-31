//! 网站管理模块：Nginx 站点（静态托管 / 反向代理）的增删改与启停。
//!
//! 站点元数据存于 SQLite `websites` 表，配置由面板生成到 Nginx 的
//! `conf.d/zaook-<name>.conf`；每次变更都先 `nginx -t` 再 `nginx -s reload`，
//! 校验或重载失败时自动回滚到变更前的配置文件。

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    audit::sanitize_text,
    db::Db,
    error::AppError,
};

// 串行化配置写入和 nginx -t / reload，证书绑定与换证也走同一把锁。
pub(crate) static SITE_CHANGES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

mod logs;
mod rules;
pub use rules::{Hotlink, Proxy, Redirect, Settings};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/websites", get(list).post(create))
        .route("/websites/{id}", put(update).delete(remove))
        .route("/websites/{id}/enable", post(enable))
        .route("/websites/{id}/disable", post(disable))
        .route("/website/templates", get(templates))
        .route("/website/preview", post(preview))
        .route("/website/{id}/config", get(config).put(update))
        .route("/website/{id}/logs", get(site_logs))
}

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn bad_request() -> AppError {
    invalid("bad_request", "请求内容格式错误")
}

// ---------------------------------------------------------------------------
// 路径配置
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct WebsitePaths {
    pub conf_dir: PathBuf,
    pub nginx_bin: PathBuf,
    pub pid_file: PathBuf,
}

impl WebsitePaths {
    pub fn from_env() -> Self {
        let conf_dir = std::env::var_os("ZAOOK_WEBSITE_CONF_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/nginx/conf.d"));
        let nginx_bin = std::env::var_os("ZAOOK_NGINX_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("nginx"));
        let pid_file = std::env::var_os("ZAOOK_NGINX_PID")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/run/nginx.pid"));
        Self {
            conf_dir,
            nginx_bin,
            pid_file,
        }
    }
}

fn config_file_name(name: &str) -> String {
    format!("zaook-{name}.conf")
}

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Website {
    pub id: i64,
    pub name: String,
    pub domains: Vec<String>,
    pub kind: String,
    pub root_dir: String,
    pub upstream: String,
    pub listen_port: u16,
    pub ssl_cert: String,
    pub ssl_key: String,
    pub enabled: bool,
    #[serde(default)]
    pub settings: Settings,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NginxStatus {
    pub available: bool,
    pub version: String,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WebsiteList {
    pub nginx: NginxStatus,
    pub items: Vec<Website>,
}

#[derive(Deserialize)]
pub struct WebsiteInput {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub settings: Option<Settings>,
    pub name: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub upstream: String,
    #[serde(default)]
    pub listen_port: u16,
    #[serde(default)]
    pub ssl_cert: String,
    #[serde(default)]
    pub ssl_key: String,
    #[serde(default)]
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// 校验
// ---------------------------------------------------------------------------

fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (2..=32).contains(&bytes.len())
        && bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 {
        return false;
    }
    let host = domain.strip_prefix("*.").unwrap_or(domain);
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn valid_abs_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 200
        && !path.contains("..")
        && !path
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || ";{}#$'\"\\".contains(c))
}

fn valid_upstream(upstream: &str) -> bool {
    let Some((host, port)) = upstream.rsplit_once(':') else {
        return false;
    };
    let port_ok = port.parse::<u16>().is_ok_and(|p| p > 0);
    if !port_ok {
        return false;
    }
    if let Some(ip) = host.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return ip.parse::<std::net::Ipv6Addr>().is_ok();
    }
    !host.contains('*') && valid_domain(host)
}

/// 校验输入并归一化（去空白、默认端口 80、去重域名）。
pub fn validate_input(input: &WebsiteInput) -> Result<Website, AppError> {
    let name = input.name.trim().to_ascii_lowercase();
    if !valid_name(&name) {
        return Err(invalid(
            "website_invalid_name",
            "站点名称需为 2-32 位小写字母、数字或连字符，且不能以连字符开头或结尾",
        ));
    }
    let mut domains: Vec<String> = Vec::new();
    for raw in &input.domains {
        let domain = raw.trim().to_ascii_lowercase();
        if domain.is_empty() {
            continue;
        }
        if !valid_domain(&domain) {
            return Err(invalid(
                "website_invalid_domain",
                format!("域名不合法：{}", sanitize_text(raw)),
            ));
        }
        if !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    if domains.is_empty() || domains.len() > 20 {
        return Err(invalid(
            "website_invalid_domains",
            "至少填写 1 个、最多 20 个域名",
        ));
    }
    let kind = input.kind.trim().to_ascii_lowercase();
    if kind != "static" && kind != "proxy" {
        return Err(invalid(
            "website_invalid_kind",
            "站点类型只能是 static 或 proxy",
        ));
    }
    let listen_port = if input.listen_port == 0 {
        80
    } else {
        input.listen_port
    };
    let root_dir = input.root_dir.trim().to_string();
    let upstream = input.upstream.trim().to_string();
    if kind == "static" {
        if !valid_abs_path(&root_dir) {
            return Err(invalid(
                "website_invalid_root",
                "静态站点的根目录必须是绝对路径（不含 .. 与控制字符）",
            ));
        }
    } else if !valid_upstream(&upstream) {
        return Err(invalid(
            "website_invalid_upstream",
            "反向代理上游需为 host:port 或 IP:port，端口 1-65535",
        ));
    }
    let ssl_cert = input.ssl_cert.trim().to_string();
    let ssl_key = input.ssl_key.trim().to_string();
    if ssl_cert.is_empty() != ssl_key.is_empty() {
        return Err(invalid(
            "website_invalid_ssl",
            "证书路径与私钥路径必须同时填写或同时留空",
        ));
    }
    if !ssl_cert.is_empty() && (!valid_abs_path(&ssl_cert) || !valid_abs_path(&ssl_key)) {
        return Err(invalid(
            "website_invalid_ssl",
            "证书与私钥路径必须是绝对路径（不含 .. 与控制字符）",
        ));
    }
    let now = now_unix();
    let is_static = kind == "static";
    let mut settings = input.settings.clone().unwrap_or_default();
    settings.validate()?;
    Ok(Website {
        settings,
        id: 0,
        name,
        domains,
        kind,
        root_dir: if is_static { root_dir } else { String::new() },
        upstream: if is_static { String::new() } else { upstream },
        listen_port,
        ssl_cert,
        ssl_key,
        enabled: input.enabled,
        created_at: now,
        updated_at: now,
    })
}

// ---------------------------------------------------------------------------
// Nginx 配置渲染
// ---------------------------------------------------------------------------

/// 生成站点 Nginx 配置文本；所有字段均已通过 [`validate_input`] 校验。
pub fn render_config(site: &Website) -> String {
    let mut out = String::new();
    out.push_str("# Managed by zaook website module. Do not edit by hand.\n");
    out.push_str(&format!("# site: {}\n", site.name));
    out.push_str("server {\n");
    if site.ssl_cert.is_empty() {
        out.push_str(&format!("    listen {};\n", site.listen_port));
        out.push_str(&format!("    listen [::]:{};\n", site.listen_port));
    } else {
        out.push_str(&format!("    listen {} ssl;\n", site.listen_port));
        out.push_str(&format!("    listen [::]:{} ssl;\n", site.listen_port));
    }
    out.push_str(&format!("    server_name {};\n", site.domains.join(" ")));
    if !site.ssl_cert.is_empty() {
        out.push_str(&format!("    ssl_certificate {};\n", site.ssl_cert));
        out.push_str(&format!("    ssl_certificate_key {};\n", site.ssl_key));
        out.push_str("    ssl_protocols TLSv1.2 TLSv1.3;\n");
    }
    rules::render(&mut out, site);
    out.push_str("}\n");
    out
}

// ---------------------------------------------------------------------------
// Nginx 执行层
// ---------------------------------------------------------------------------

fn run_nginx(paths: &WebsitePaths, args: &[&str]) -> Result<(i32, String), AppError> {
    // 并发写入可执行脚本时，fork 可能短暂继承写句柄导致 ETXTBSY，重试几次即可。
    let mut attempt = 0;
    let output = loop {
        match Command::new(&paths.nginx_bin).args(args).output() {
            Ok(output) => break output,
            Err(e) if e.raw_os_error() == Some(26) && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(e) => {
                return Err(AppError::api(
                    StatusCode::BAD_REQUEST,
                    "nginx_unavailable",
                    format!("无法执行 Nginx（{}）：{e}", paths.nginx_bin.display()),
                ));
            }
        }
    };
    let mut text = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if text.is_empty() {
        text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    }
    Ok((output.status.code().unwrap_or(-1), text))
}

fn nginx_test(paths: &WebsitePaths) -> Result<(), AppError> {
    let (code, text) = run_nginx(paths, &["-t"])?;
    if code == 0 {
        Ok(())
    } else {
        Err(invalid(
            "nginx_config_invalid",
            format!("nginx -t 校验失败：{}", sanitize_text(&text)),
        ))
    }
}

fn nginx_reload(paths: &WebsitePaths) -> Result<(), AppError> {
    let (code, text) = run_nginx(paths, &["-s", "reload"])?;
    if code == 0 {
        Ok(())
    } else {
        Err(AppError::api(
            StatusCode::INTERNAL_SERVER_ERROR,
            "nginx_reload_failed",
            format!("Nginx 重载失败：{}", sanitize_text(&text)),
        ))
    }
}

pub(crate) fn test_and_reload(paths: &WebsitePaths) -> Result<(), AppError> {
    nginx_test(paths)?;
    nginx_reload(paths)
}

fn parse_version(text: &str) -> String {
    text.split_whitespace()
        .find(|part| part.starts_with("nginx/"))
        .map(|part| part.trim_start_matches("nginx/").to_string())
        .unwrap_or_else(|| text.to_string())
}

/// 探测 Nginx 是否可用、版本号与进程状态。
pub fn nginx_status(paths: &WebsitePaths) -> NginxStatus {
    match run_nginx(paths, &["-v"]) {
        Ok((0, text)) => NginxStatus {
            available: true,
            version: parse_version(&text),
            running: paths.pid_file.exists(),
        },
        Ok((_, text)) => NginxStatus {
            available: false,
            version: sanitize_text(&text),
            running: false,
        },
        Err(err) => NginxStatus {
            available: false,
            version: err.public_message(),
            running: false,
        },
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    use std::io::Write;
    let tmp = path.with_extension("conf.tmp");
    let mut file = fs::File::create_new(&tmp)?;
    if let Err(err) = file.write_all(bytes).and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(err.into());
    }
    Ok(())
}

fn unlink(path: &Path) -> Result<(), AppError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

struct Snapshot {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl Snapshot {
    fn capture(paths: &WebsitePaths, name: &str) -> Result<Self, AppError> {
        if !valid_name(name) {
            return Err(invalid("website_invalid_name", "非法站点名称"));
        }
        let path = paths.conf_dir.join(config_file_name(name));
        let bytes = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => Some(fs::read(&path)?),
            Ok(_) => return Err(invalid("website_config_path", "站点配置不是普通文件")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, bytes })
    }

    fn restore(&self) -> Result<(), AppError> {
        match &self.bytes {
            Some(bytes) => write_file(&self.path, bytes),
            None => unlink(&self.path),
        }
    }
}

// The caller holds the SQLite write transaction until after reload. Stage both
// names together, so a failed rename never removes the live site's config.
fn publish(
    paths: &WebsitePaths,
    name: &str,
    candidate: Option<&Website>,
    commit: impl FnOnce() -> Result<(), AppError>,
) -> Result<bool, AppError> {
    if candidate.is_some() {
        fs::create_dir_all(&paths.conf_dir)?;
    }
    let old = Snapshot::capture(paths, name)?;
    let renamed = candidate
        .filter(|s| s.name != name)
        .map(|s| Snapshot::capture(paths, &s.name))
        .transpose()?;
    let target = renamed.as_ref().unwrap_or(&old);
    let had_config = old.bytes.is_some();
    let mut reloaded = false;
    let change = (|| {
        if had_config && (renamed.is_some() || candidate.is_none()) {
            unlink(&old.path)?;
        }
        if let Some(site) = candidate {
            write_file(&target.path, render_config(site).as_bytes())?;
            nginx_test(paths)?;
            if !site.enabled {
                // A disabled draft must also pass -t but must never be loaded.
                if renamed.is_some() {
                    target.restore()?;
                } else {
                    unlink(&old.path)?;
                }
            }
        }
        let active = candidate.is_some_and(|s| s.enabled);
        if active || had_config {
            if !active {
                nginx_test(paths)?;
            }
            nginx_reload(paths)?;
            reloaded = true;
        }
        commit()
    })();
    if let Err(err) = change {
        let restored = renamed
            .as_ref()
            .map_or(Ok(()), Snapshot::restore)
            .and(old.restore());
        let rollback = restored.and_then(|_| {
            if reloaded {
                nginx_test(paths)?;
                nginx_reload(paths)?;
            }
            Ok(())
        });
        if let Err(failure) = rollback {
            return Err(AppError::Internal(format!(
                "配置应用失败：{err}；回滚失败：{failure}"
            )));
        }
        return Err(err);
    }
    Ok(had_config)
}

pub fn apply_site(paths: &WebsitePaths, site: &Website) -> Result<(), AppError> {
    publish(paths, &site.name, Some(site), || Ok(())).map(|_| ())
}

pub fn remove_site(paths: &WebsitePaths, name: &str) -> Result<(), AppError> {
    publish(paths, name, None, || Ok(())).map(|_| ())
}

fn config_exists(paths: &WebsitePaths, name: &str) -> bool {
    paths.conf_dir.join(config_file_name(name)).exists()
}

// ---------------------------------------------------------------------------
// 数据库
// ---------------------------------------------------------------------------

pub(crate) fn row_to_site(row: &rusqlite::Row<'_>) -> rusqlite::Result<Website> {
    let index = row.as_ref().column_index("settings")?;
    let settings = serde_json::from_str(&row.get::<_, String>(index)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(Website {
        id: row.get("id")?,
        name: row.get("name")?,
        domains: serde_json::from_str(&row.get::<_, String>("domains")?).unwrap_or_default(),
        kind: row.get("kind")?,
        root_dir: row.get("root_dir")?,
        upstream: row.get("upstream")?,
        listen_port: row.get("listen_port")?,
        ssl_cert: row.get("ssl_cert")?,
        ssl_key: row.get("ssl_key")?,
        enabled: row.get("enabled")?,
        settings,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub async fn list_sites(db: &Db) -> Result<Vec<Website>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare("SELECT * FROM websites ORDER BY id ASC")?;
        Ok(stmt
            .query_map([], row_to_site)?
            .collect::<rusqlite::Result<_>>()?)
    })
    .await
}

pub(crate) fn load_website(conn: &Connection, id: i64) -> Result<Option<Website>, AppError> {
    Ok(conn
        .query_row("SELECT * FROM websites WHERE id = ?1", [id], row_to_site)
        .optional()?)
}

pub async fn get_site(db: &Db, id: i64) -> Result<Option<Website>, AppError> {
    db.with_conn(move |conn| load_website(conn, id)).await
}

fn not_found() -> AppError {
    AppError::api(StatusCode::NOT_FOUND, "website_not_found", "站点不存在")
}

pub(crate) fn upsert_website(conn: &Connection, site: &Website) -> Result<i64, AppError> {
    let settings =
        serde_json::to_string(&site.settings).map_err(|e| AppError::Internal(e.to_string()))?;
    conn.query_row(
        "INSERT INTO websites (id,name,domains,kind,root_dir,upstream,listen_port,
                               ssl_cert,ssl_key,enabled,created_at,updated_at,settings)
         VALUES (NULLIF(?1,0), ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(id) DO UPDATE SET
             name = excluded.name, domains = excluded.domains, kind = excluded.kind,
             root_dir = excluded.root_dir, upstream = excluded.upstream,
             listen_port = excluded.listen_port, ssl_cert = excluded.ssl_cert,
             ssl_key = excluded.ssl_key, enabled = excluded.enabled,
             created_at = excluded.created_at, updated_at = excluded.updated_at,
             settings = excluded.settings RETURNING id",
        params![
            site.id,
            site.name,
            json!(site.domains).to_string(),
            site.kind,
            site.root_dir,
            site.upstream,
            site.listen_port,
            site.ssl_cert,
            site.ssl_key,
            site.enabled,
            site.created_at,
            site.updated_at,
            settings
        ],
        |row| row.get(0),
    )
    .map_err(|err| {
        if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
            invalid("website_duplicate_name", "站点名称已存在")
        } else {
            err.into()
        }
    })
}

pub(crate) fn save_site(
    conn: &Connection,
    paths: &WebsitePaths,
    id: i64,
    build: impl FnOnce(Option<&Website>) -> Result<Website, AppError>,
) -> Result<Website, AppError> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let old = if id == 0 {
        None
    } else {
        load_website(&tx, id)?
    };
    let mut site = build(old.as_ref())?;
    site.id = id;
    site.id = upsert_website(&tx, &site)?;
    let name = old.as_ref().map_or(&site.name, |s| &s.name);
    publish(paths, name, Some(&site), || Ok(tx.commit()?))?;
    Ok(site)
}

pub async fn create_site(
    db: &Db,
    paths: &WebsitePaths,
    site: &Website,
) -> Result<Website, AppError> {
    let paths = paths.clone();
    let site = site.clone();
    db.with_conn(move |conn| save_site(conn, &paths, 0, |_| Ok(site)))
        .await
}

fn edited(input: &WebsiteInput, old: &Website) -> Result<Website, AppError> {
    let mut site = validate_input(input)?;
    if input.settings.is_none() {
        site.settings.clone_from(&old.settings);
    }
    site.id = old.id;
    site.created_at = old.created_at;
    Ok(site)
}

async fn scope_allows(access: &FileAccess, site: &Website, action: &str) -> Result<bool, AppError> {
    for domain in &site.domains {
        if crate::resource_scope::is_resource_allowed(
            &access.state.db,
            access.user_id,
            &access.role,
            "website",
            domain,
            action,
        )
        .await?
        {
            return Ok(true);
        }
    }
    crate::resource_scope::is_resource_allowed(
        &access.state.db,
        access.user_id,
        &access.role,
        "website",
        &site.name,
        action,
    )
    .await
}

async fn list(access: FileAccess) -> Reply<WebsiteList> {
    let mut items = list_sites(&access.state.db).await?;
    if access.role != "admin" {
        let mut kept = Vec::with_capacity(items.len());
        for site in items {
            if scope_allows(&access, &site, "read").await? {
                kept.push(site);
            }
        }
        items = kept;
    }
    let paths = WebsitePaths::from_env();
    let nginx = tokio::task::spawn_blocking(move || nginx_status(&paths))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(ApiResponse {
        data: WebsiteList { nginx, items },
    }))
}

async fn create(
    access: FileAccess,
    payload: Result<Json<WebsiteInput>, JsonRejection>,
) -> Reply<Website> {
    let started = Instant::now();
    let Json(input) = payload.map_err(|_| bad_request())?;
    let detail = json!({"domains":input.domains,"kind":input.kind,"listen_port":input.listen_port,"enabled":input.enabled});
    let result = async {
        let site = validate_input(&input)?;
        for domain in &site.domains {
            if !crate::resource_scope::is_resource_allowed(
                &access.state.db,
                access.user_id,
                &access.role,
                "website",
                domain,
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
        let db = access.state.db.clone();
        let paths = WebsitePaths::from_env();
        let _guard = SITE_CHANGES.lock().await;
        create_site(&db, &paths, &site).await
    }
    .await;
    let data = access
        .audited(
            "website.create",
            &sanitize_text(&input.name),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn update(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<WebsiteInput>, JsonRejection>,
) -> Reply<Website> {
    let _guard = SITE_CHANGES.lock().await;
    let started = Instant::now();
    let Json(input) = payload.map_err(|_| bad_request())?;
    let name = sanitize_text(&input.name);
    let old = get_site(&access.state.db, id)
        .await?
        .ok_or_else(not_found)?;
    if !scope_allows(&access, &old, "manage").await? {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "resource_scope_denied",
            "resource scope denied",
        ));
    }
    let candidate = validate_input(&input)?;
    for domain in &candidate.domains {
        if !crate::resource_scope::is_resource_allowed(
            &access.state.db,
            access.user_id,
            &access.role,
            "website",
            domain,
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
    let result = access
        .state
        .db
        .with_conn(move |conn| {
            save_site(conn, &WebsitePaths::from_env(), id, |old| {
                edited(&input, old.ok_or_else(not_found)?)
            })
        })
        .await;
    let data = access
        .audited("website.update", &name, json!({"id":id}), started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn remove(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply {
    let _guard = SITE_CHANGES.lock().await;
    let started = Instant::now();
    let result = access
        .state
        .db
        .with_conn(move |conn| {
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            let site = load_website(&tx, id)?.ok_or_else(not_found)?;
            tx.execute("DELETE FROM websites WHERE id = ?1", [id])?;
            let removed = publish(&WebsitePaths::from_env(), &site.name, None, || {
                Ok(tx.commit()?)
            })?;
            Ok(json!({"deleted":true,"config_removed":removed}))
        })
        .await;
    let data = access
        .audited(
            "website.delete",
            &format!("website#{id}"),
            json!({"id":id}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn set_enabled(access: FileAccess, id: i64, enable: bool) -> Reply<Website> {
    let _guard = SITE_CHANGES.lock().await;
    let started = Instant::now();
    let result = access
        .state
        .db
        .with_conn(move |conn| {
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            let mut site = load_website(&tx, id)?.ok_or_else(not_found)?;
            site.enabled = enable;
            site.updated_at = now_unix();
            upsert_website(&tx, &site)?;
            publish(
                &WebsitePaths::from_env(),
                &site.name,
                enable.then_some(&site),
                || Ok(tx.commit()?),
            )?;
            Ok(site)
        })
        .await;
    let action = if enable {
        "website.enable"
    } else {
        "website.disable"
    };
    let data = access
        .audited(
            action,
            &format!("website#{id}"),
            json!({"id":id}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn templates(_access: FileAccess) -> Reply {
    Ok(Json(ApiResponse {
        data: json!(rules::TEMPLATES),
    }))
}

async fn config(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply {
    let site = get_site(&access.state.db, id)
        .await?
        .ok_or_else(not_found)?;
    Ok(Json(ApiResponse {
        data: json!({"site":site,"config":render_config(&site)}),
    }))
}

async fn preview(
    _access: FileAccess,
    payload: Result<Json<WebsiteInput>, JsonRejection>,
) -> Reply<String> {
    let Json(input) = payload.map_err(|_| bad_request())?;
    let mut site = validate_input(&input)?;
    site.id = input.id;
    Ok(Json(ApiResponse {
        data: render_config(&site),
    }))
}

async fn site_logs(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<logs::Logs> {
    get_site(&access.state.db, id)
        .await?
        .ok_or_else(not_found)?;
    let data = tokio::task::spawn_blocking(move || logs::read(Path::new("/var/log/nginx"), id))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    Ok(Json(ApiResponse { data }))
}

async fn enable(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Website> {
    set_enabled(access, id, true).await
}

async fn disable(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Website> {
    set_enabled(access, id, false).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    pub(super) fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("zaook-website-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_nginx(dir: &Path, test_code: i32, reload_code: i32) -> PathBuf {
        let script = dir.join("nginx");
        let body = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"-v\" ]; then echo 'nginx version: nginx/1.24.0' >&2; exit 0; fi\n\
             if [ \"$1\" = \"-t\" ]; then echo 'nginx: configuration file test failed' >&2; exit {test_code}; fi\n\
             if [ \"$1\" = \"-s\" ]; then echo 'reload failed' >&2; exit {reload_code}; fi\n\
             exit 0\n"
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn paths(dir: &Path, test_code: i32, reload_code: i32) -> WebsitePaths {
        WebsitePaths {
            conf_dir: dir.join("conf.d"),
            nginx_bin: fake_nginx(dir, test_code, reload_code),
            pid_file: dir.join("nginx.pid"),
        }
    }

    fn sample_input() -> WebsiteInput {
        WebsiteInput {
            id: 0,
            settings: None,
            name: "blog".into(),
            domains: vec!["Example.com".into(), "www.example.com".into()],
            kind: "static".into(),
            root_dir: "/var/www/blog".into(),
            upstream: String::new(),
            listen_port: 80,
            ssl_cert: String::new(),
            ssl_key: String::new(),
            enabled: true,
        }
    }

    #[test]
    fn validation_normalizes_and_rejects_bad_input() {
        let site = validate_input(&sample_input()).unwrap();
        assert_eq!(site.name, "blog");
        assert_eq!(site.domains, vec!["example.com", "www.example.com"]);
        assert_eq!(site.listen_port, 80);

        let mut bad = sample_input();
        bad.name = "-bad".into();
        assert!(validate_input(&bad).is_err());

        let mut bad = sample_input();
        bad.domains = vec!["bad domain".into()];
        assert!(validate_input(&bad).is_err());

        let mut bad = sample_input();
        bad.domains = vec!["*.example.com".into()];
        assert!(validate_input(&bad).is_ok());

        let mut bad = sample_input();
        bad.root_dir = "/var/www/../etc".into();
        assert!(validate_input(&bad).is_err());

        let mut bad = sample_input();
        bad.kind = "proxy".into();
        bad.upstream = "127.0.0.1:8080".into();
        assert!(validate_input(&bad).is_ok());

        let mut bad = sample_input();
        bad.kind = "proxy".into();
        bad.upstream = "http://127.0.0.1:8080".into();
        assert!(validate_input(&bad).is_err());

        let mut bad = sample_input();
        bad.ssl_cert = "/etc/ssl/a.pem".into();
        assert!(validate_input(&bad).is_err());
    }

    #[test]
    fn renders_static_proxy_and_tls_configs() {
        let site = validate_input(&sample_input()).unwrap();
        let cfg = render_config(&site);
        assert!(cfg.contains("listen 80;"));
        assert!(cfg.contains("server_name example.com www.example.com;"));
        assert!(cfg.contains("root /var/www/blog;"));
        assert!(cfg.contains("try_files $uri $uri/ =404;"));

        let mut proxy = sample_input();
        proxy.kind = "proxy".into();
        proxy.upstream = "127.0.0.1:3000".into();
        proxy.listen_port = 8080;
        let site = validate_input(&proxy).unwrap();
        let cfg = render_config(&site);
        assert!(cfg.contains("listen 8080;"));
        assert!(cfg.contains("proxy_pass http://127.0.0.1:3000;"));
        assert!(!cfg.contains("root /var/www/blog;"));

        let mut tls = sample_input();
        tls.ssl_cert = "/etc/ssl/fullchain.pem".into();
        tls.ssl_key = "/etc/ssl/privkey.pem".into();
        let site = validate_input(&tls).unwrap();
        let cfg = render_config(&site);
        assert!(cfg.contains("listen 80 ssl;"));
        assert!(cfg.contains("ssl_certificate /etc/ssl/fullchain.pem;"));
        assert!(cfg.contains("ssl_certificate_key /etc/ssl/privkey.pem;"));
    }

    #[test]
    fn templates_custom_rules_and_routing_render_together() {
        let mut input = sample_input();
        for (template, expected) in [
            ("WordPress", "/index.php?$args"),
            ("Halo", "/archives/$1 permanent"),
            ("Typecho", "/index.php$uri$is_args$args"),
            ("ThinkPHP", "/index.php?s=$uri&$args"),
            ("Laravel", "/index.php?$query_string"),
        ] {
            input.settings = Some(Settings {
                template: template.into(),
                ..Default::default()
            });
            assert!(
                render_config(&validate_input(&input).unwrap()).contains(expected),
                "{template}"
            );
        }
        input.settings = Some(serde_json::from_value(json!({
            "template":"custom","rewrite":"try_files $uri /app.html;",
            "proxies":[{"path":"/api/","target":"https://app.example/","host":"app.example"},
                       {"path":"/ws","target":"http://127.0.0.1:8001","websocket":true}],
            "redirects":[{"path":"/old","target":"/new","code":301},
                         {"path":"/temp","target":"https://example.com$request_uri","code":302}],
            "hotlink":{"enabled":true,"suffixes":["png","mp4"],"referers":["*.cdn.test"],"code":404},
            "extra":"client_max_body_size 2m;","access_log":false,"error_log":false
        })).unwrap());
        let cfg = render_config(&validate_input(&input).unwrap());
        for fragment in [
            "try_files $uri /app.html;",
            "location ^~ /api/",
            "proxy_pass https://app.example/;",
            "proxy_set_header Host app.example;",
            "location ^~ /ws",
            "proxy_set_header Upgrade $http_upgrade;",
            "location = /old { return 301 /new; }",
            "return 302 https://example.com$request_uri;",
            "valid_referers server_names none *.cdn.test;",
            "\\.(png|mp4)$",
            "if ($zaook_block) { return 404; }",
            "client_max_body_size 2m;",
            "access_log off;",
            "error_log /dev/null emerg;",
        ] {
            assert!(cfg.contains(fragment), "{fragment}");
        }
        assert!(!cfg.contains("64m"));
        assert_eq!(cfg.matches("Upgrade $http_upgrade").count(), 1);
    }

    #[test]
    fn rules_reject_traversal_injection_and_unsupported_codes() {
        for value in [
            json!({"proxies":[{"path":"/../etc","target":"http://localhost"}]}),
            json!({"proxies":[{"path":"/a","target":"http://a/%2e%2e/x"}]}),
            json!({"proxies":[{"path":"/a","target":"https://a","host":"host; root /etc"}]}),
            json!({"redirects":[{"path":"/a/../b","target":"https://a","code":302}]}),
            json!({"redirects":[{"path":"/a","target":"//evil","code":301}]}),
            json!({"redirects":[{"path":"/a","target":"/b","code":307}]}),
            json!({"hotlink":{"enabled":true,"suffixes":["jpg|.*"]}}),
            json!({"hotlink":{"enabled":true,"referers":["*.bad;"]}}),
            json!({"hotlink":{"code":200}}),
            json!({"rewrite":"try_files $uri /../../secret;"}),
            json!({"rewrite":"return 200; } server { listen 443;"}),
            json!({"extra":"include /etc/nginx/*.conf;"}),
        ] {
            let mut input = sample_input();
            input.settings = Some(serde_json::from_value(value.clone()).unwrap());
            assert!(validate_input(&input).is_err(), "{value}");
        }
        assert!(!valid_abs_path("/tmp/a\nroot /etc"));
        assert!(!valid_abs_path("/tmp/a #"));
    }

    #[tokio::test]
    async fn failed_update_restores_both_names_settings_and_disabled_drafts() {
        let dir = temp_dir("update");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let mut input = sample_input();
        input.settings = Some(Settings {
            template: "WordPress".into(),
            ..Default::default()
        });
        let p = paths(&dir, 0, 0);
        let saved = create_site(&db, &p, &validate_input(&input).unwrap())
            .await
            .unwrap();
        let original_path = p.conf_dir.join("zaook-blog.conf");
        let original = fs::read(&original_path).unwrap();
        input.settings = None;
        assert_eq!(edited(&input, &saved).unwrap().settings, saved.settings);
        for (test, reload, enabled) in [(1, 0, true), (1, 0, false), (0, 1, true)] {
            let bad = paths(&dir, test, reload);
            let mut change = sample_input();
            change.name = "renamed".into();
            change.enabled = enabled;
            change.settings = Some(Settings {
                template: "Laravel".into(),
                ..Default::default()
            });
            let id = saved.id;
            let error = db
                .with_conn(move |conn| {
                    save_site(conn, &bad, id, |old| edited(&change, old.unwrap()))
                })
                .await
                .unwrap_err();
            assert_eq!(
                error.code(),
                if test != 0 {
                    "nginx_config_invalid"
                } else {
                    "nginx_reload_failed"
                }
            );
            assert_eq!(get_site(&db, id).await.unwrap().unwrap(), saved);
            assert_eq!(fs::read(&original_path).unwrap(), original);
            assert!(!p.conf_dir.join("zaook-renamed.conf").exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn apply_writes_config_and_rolls_back_on_failure() {
        let dir = temp_dir("apply");
        let ok_paths = paths(&dir, 0, 0);
        let site = validate_input(&sample_input()).unwrap();
        apply_site(&ok_paths, &site).unwrap();
        let file = ok_paths.conf_dir.join("zaook-blog.conf");
        let original = fs::read_to_string(&file).unwrap();
        assert!(original.contains("root /var/www/blog;"));

        // nginx -t 失败：新配置回滚为旧内容。
        let bad_test = paths(&dir, 1, 0);
        let mut changed = site.clone();
        changed.root_dir = "/var/www/new".into();
        let err = apply_site(&bad_test, &changed).unwrap_err();
        assert_eq!(err.code(), "nginx_config_invalid");
        assert_eq!(fs::read_to_string(&file).unwrap(), original);

        // reload 失败：同样回滚。
        let bad_reload = paths(&dir, 0, 1);
        let err = apply_site(&bad_reload, &changed).unwrap_err();
        assert_eq!(err.code(), "nginx_reload_failed");
        assert_eq!(fs::read_to_string(&file).unwrap(), original);

        // 新站点首次写入失败时不残留配置文件。
        let fresh_dir = temp_dir("apply-fresh");
        let fresh = paths(&fresh_dir, 1, 0);
        assert!(apply_site(&fresh, &site).is_err());
        assert!(!fresh.conf_dir.join("zaook-blog.conf").exists());
    }

    #[test]
    fn remove_restores_config_when_nginx_rejects_change() {
        let dir = temp_dir("remove");
        let ok_paths = paths(&dir, 0, 0);
        let site = validate_input(&sample_input()).unwrap();
        apply_site(&ok_paths, &site).unwrap();
        let file = ok_paths.conf_dir.join("zaook-blog.conf");
        let original = fs::read_to_string(&file).unwrap();

        let bad_dir = temp_dir("remove-bad");
        let mut bad = paths(&bad_dir, 1, 0);
        bad.conf_dir = ok_paths.conf_dir.clone();
        assert!(remove_site(&bad, "blog").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), original);

        remove_site(&ok_paths, "blog").unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn nginx_status_reports_version_and_running_state() {
        let dir = temp_dir("status");
        let p = paths(&dir, 0, 0);
        let status = nginx_status(&p);
        assert!(status.available);
        assert_eq!(status.version, "1.24.0");
        assert!(!status.running);
        fs::write(&p.pid_file, "1234").unwrap();
        assert!(nginx_status(&p).running);
    }

    #[tokio::test]
    async fn create_site_rolls_back_row_when_nginx_apply_fails() {
        let dir = temp_dir("create-rollback");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let bad = paths(&dir, 1, 0);
        let site = validate_input(&sample_input()).unwrap();
        let err = create_site(&db, &bad, &site).await.unwrap_err();
        assert_eq!(err.code(), "nginx_config_invalid");
        assert!(list_sites(&db).await.unwrap().is_empty());
        assert!(!bad.conf_dir.join("zaook-blog.conf").exists());

        let ok = paths(&dir, 0, 0);
        let saved = create_site(&db, &ok, &site).await.unwrap();
        assert!(saved.id > 0);
        assert_eq!(list_sites(&db).await.unwrap().len(), 1);
        assert!(ok.conf_dir.join("zaook-blog.conf").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn database_roundtrip_enforces_unique_names() {
        let dir = temp_dir("db");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let site = validate_input(&sample_input()).unwrap();
        let p = paths(&dir, 0, 0);
        let saved = create_site(&db, &p, &site).await.unwrap();
        assert!(saved.id > 0);
        assert_eq!(list_sites(&db).await.unwrap().len(), 1);
        assert_eq!(get_site(&db, saved.id).await.unwrap().unwrap().name, "blog");

        let dup = create_site(&db, &p, &site).await.unwrap_err();
        assert_eq!(dup.code(), "website_duplicate_name");

        let mut updated = saved.clone();
        updated.domains = vec!["blog.example.com".into()];
        updated.enabled = false;
        db.with_conn(move |c| save_site(c, &p, updated.id, |_| Ok(updated)))
            .await
            .unwrap();
        let loaded = get_site(&db, saved.id).await.unwrap().unwrap();
        assert_eq!(loaded.domains, vec!["blog.example.com"]);
        assert!(!loaded.enabled);

        assert!(!dir.join("conf.d/zaook-blog.conf").exists());
        let id = saved.id;
        db.with_conn(move |c| Ok(c.execute("DELETE FROM websites WHERE id=?1", [id])?))
            .await
            .unwrap();
        assert!(get_site(&db, saved.id).await.unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
