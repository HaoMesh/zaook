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
use rusqlite::{OptionalExtension, params};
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

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/websites", get(list).post(create))
        .route("/websites/{id}", put(update).delete(remove))
        .route("/websites/{id}/enable", post(enable))
        .route("/websites/{id}/disable", post(disable))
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
            .any(|c| c.is_control() || c == ';' || c == '{' || c == '}')
}

fn valid_upstream(upstream: &str) -> bool {
    let Some((host, port)) = upstream.rsplit_once(':') else {
        return false;
    };
    let port_ok = port.parse::<u16>().is_ok_and(|p| p > 0);
    if !port_ok {
        return false;
    }
    let host = host.trim_matches(|c| c == '[' || c == ']');
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    valid_domain(host)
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
    Ok(Website {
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
    out.push_str("    client_max_body_size 64m;\n");
    if site.kind == "static" {
        out.push_str(&format!("    root {};\n", site.root_dir));
        out.push_str("    index index.html index.htm;\n");
        out.push_str("    location / {\n");
        out.push_str("        try_files $uri $uri/ =404;\n");
        out.push_str("    }\n");
    } else {
        out.push_str("    location / {\n");
        out.push_str(&format!("        proxy_pass http://{};\n", site.upstream));
        out.push_str("        proxy_http_version 1.1;\n");
        out.push_str("        proxy_set_header Host $host;\n");
        out.push_str("        proxy_set_header X-Real-IP $remote_addr;\n");
        out.push_str("        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n");
        out.push_str("        proxy_set_header X-Forwarded-Proto $scheme;\n");
        out.push_str("        proxy_read_timeout 60s;\n");
        out.push_str("    }\n");
    }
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
            format!("Nginx 配置校验失败：{}", sanitize_text(&text)),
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
    let tmp = path.with_extension("conf.tmp");
    fs::write(&tmp, bytes).map_err(|e| {
        AppError::Internal(format!("写入 Nginx 配置失败（{}）：{e}", tmp.display()))
    })?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        AppError::Internal(format!("替换 Nginx 配置失败（{}）：{e}", path.display()))
    })?;
    Ok(())
}

fn restore_file(path: &Path, prev: Option<&[u8]>) {
    match prev {
        Some(bytes) => {
            let _ = fs::write(path, bytes);
        }
        None => {
            let _ = fs::remove_file(path);
        }
    }
}

/// 写入站点配置并校验 / 重载；失败时恢复原配置。
pub fn apply_site(paths: &WebsitePaths, site: &Website) -> Result<(), AppError> {
    fs::create_dir_all(&paths.conf_dir).map_err(|e| {
        AppError::Internal(format!(
            "创建 Nginx 配置目录失败（{}）：{e}",
            paths.conf_dir.display()
        ))
    })?;
    let path = paths.conf_dir.join(config_file_name(&site.name));
    let prev = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let rendered = render_config(site);
    write_file(&path, rendered.as_bytes())?;
    if let Err(err) = nginx_test(paths) {
        restore_file(&path, prev.as_deref());
        return Err(err);
    }
    if let Err(err) = nginx_reload(paths) {
        restore_file(&path, prev.as_deref());
        let _ = nginx_test(paths);
        return Err(err);
    }
    Ok(())
}

/// 移除站点配置并校验 / 重载；失败时恢复原配置。
pub fn remove_site(paths: &WebsitePaths, name: &str) -> Result<(), AppError> {
    let path = paths.conf_dir.join(config_file_name(name));
    let Ok(prev) = fs::read(&path) else {
        return Ok(());
    };
    fs::remove_file(&path).map_err(|e| {
        AppError::Internal(format!("删除 Nginx 配置失败（{}）：{e}", path.display()))
    })?;
    if let Err(err) = nginx_test(paths) {
        restore_file(&path, Some(&prev));
        return Err(err);
    }
    if let Err(err) = nginx_reload(paths) {
        restore_file(&path, Some(&prev));
        let _ = nginx_test(paths);
        return Err(err);
    }
    Ok(())
}

fn config_exists(paths: &WebsitePaths, name: &str) -> bool {
    paths.conf_dir.join(config_file_name(name)).exists()
}

// ---------------------------------------------------------------------------
// 数据库
// ---------------------------------------------------------------------------

pub(crate) fn row_to_site(row: &rusqlite::Row<'_>) -> rusqlite::Result<Website> {
    let domains_raw: String = row.get("domains")?;
    let domains: Vec<String> = serde_json::from_str(&domains_raw).unwrap_or_default();
    Ok(Website {
        id: row.get("id")?,
        name: row.get("name")?,
        domains,
        kind: row.get("kind")?,
        root_dir: row.get("root_dir")?,
        upstream: row.get("upstream")?,
        listen_port: row.get::<_, i64>("listen_port")?.clamp(0, u16::MAX as i64) as u16,
        ssl_cert: row.get("ssl_cert")?,
        ssl_key: row.get("ssl_key")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub async fn list_sites(db: &Db) -> Result<Vec<Website>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, domains, kind, root_dir, upstream, listen_port, ssl_cert, ssl_key,
                    enabled, created_at, updated_at
             FROM websites ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_site)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    })
    .await
}

pub async fn get_site(db: &Db, id: i64) -> Result<Option<Website>, AppError> {
    db.with_conn(move |conn| {
        Ok(conn
            .query_row(
                "SELECT id, name, domains, kind, root_dir, upstream, listen_port, ssl_cert,
                        ssl_key, enabled, created_at, updated_at
                 FROM websites WHERE id = ?1",
                params![id],
                row_to_site,
            )
            .optional()?)
    })
    .await
}

fn is_unique_violation(err: &AppError) -> bool {
    matches!(err, AppError::Db(e) if e.to_string().contains("UNIQUE"))
}

async fn insert_site(db: &Db, site: &Website) -> Result<Website, AppError> {
    let domains = serde_json::to_string(&site.domains).unwrap_or_else(|_| "[]".into());
    let name = site.name.clone();
    let kind = site.kind.clone();
    let root_dir = site.root_dir.clone();
    let upstream = site.upstream.clone();
    let listen_port = site.listen_port as i64;
    let ssl_cert = site.ssl_cert.clone();
    let ssl_key = site.ssl_key.clone();
    let enabled = if site.enabled { 1i64 } else { 0i64 };
    let created_at = site.created_at;
    let updated_at = site.updated_at;
    let id = db
        .with_conn(move |conn| {
            conn.execute(
                "INSERT INTO websites
                 (name, domains, kind, root_dir, upstream, listen_port, ssl_cert, ssl_key,
                  enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    name,
                    domains,
                    kind,
                    root_dir,
                    upstream,
                    listen_port,
                    ssl_cert,
                    ssl_key,
                    enabled,
                    created_at,
                    updated_at,
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .map_err(|e| {
            if is_unique_violation(&e) {
                invalid("website_duplicate_name", "站点名称已存在")
            } else {
                e
            }
        })?;
    let mut saved = site.clone();
    saved.id = id;
    Ok(saved)
}

async fn update_site_row(db: &Db, site: &Website) -> Result<(), AppError> {
    let site = site.clone();
    let domains = serde_json::to_string(&site.domains).unwrap_or_else(|_| "[]".into());
    db.with_conn(move |conn| {
        conn.execute(
            "UPDATE websites SET
                name = ?2, domains = ?3, kind = ?4, root_dir = ?5, upstream = ?6,
                listen_port = ?7, ssl_cert = ?8, ssl_key = ?9, enabled = ?10, updated_at = ?11
             WHERE id = ?1",
            params![
                site.id,
                site.name,
                domains,
                site.kind,
                site.root_dir,
                site.upstream,
                site.listen_port as i64,
                site.ssl_cert,
                site.ssl_key,
                if site.enabled { 1i64 } else { 0i64 },
                site.updated_at,
            ],
        )?;
        Ok(())
    })
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            invalid("website_duplicate_name", "站点名称已存在")
        } else {
            e
        }
    })
}

async fn delete_site_row(db: &Db, id: i64) -> Result<bool, AppError> {
    db.with_conn(move |conn| {
        let changed = conn.execute("DELETE FROM websites WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    })
    .await
}

// ---------------------------------------------------------------------------
// 处理器
// ---------------------------------------------------------------------------

/// 新建站点：写入数据库；若立即启用则应用 Nginx 配置，应用失败时删除记录。
pub async fn create_site(
    db: &Db,
    paths: &WebsitePaths,
    site: &Website,
) -> Result<Website, AppError> {
    let saved = insert_site(db, site).await?;
    if saved.enabled {
        let p = paths.clone();
        let s = saved.clone();
        let applied = tokio::task::spawn_blocking(move || apply_site(&p, &s))
            .await
            .map_err(|e| AppError::Internal(format!("website.apply: {e}")));
        let err = match applied {
            Ok(Ok(())) => None,
            Ok(Err(err)) => Some(err),
            Err(err) => Some(err),
        };
        if let Some(err) = err {
            // 首次应用失败时不保留数据库记录，避免出现“已启用但无配置”的站点。
            let _ = delete_site_row(db, saved.id).await;
            return Err(err);
        }
    }
    Ok(saved)
}

async fn list(access: FileAccess) -> Reply<WebsiteList> {
    let db = access.state.db.clone();
    let items = list_sites(&db).await?;
    let paths = WebsitePaths::from_env();
    let nginx = tokio::task::spawn_blocking(move || nginx_status(&paths))
        .await
        .unwrap_or(NginxStatus {
            available: false,
            version: "nginx 状态探测失败".into(),
            running: false,
        });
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
    let site = validate_input(&input)?;
    let db = access.state.db.clone();
    let paths = WebsitePaths::from_env();
    let name = site.name.clone();
    let detail = json!({
        "name": site.name,
        "domains": site.domains,
        "kind": site.kind,
        "listen_port": site.listen_port,
        "enabled": site.enabled,
    });
    let _guard = SITE_CHANGES.lock().await;
    let result = create_site(&db, &paths, &site).await;
    let data = access
        .audited("website.create", &name, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn update(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<WebsiteInput>, JsonRejection>,
) -> Reply<Website> {
    let started = Instant::now();
    let Json(input) = payload.map_err(|_| bad_request())?;
    let db = access.state.db.clone();
    let paths = WebsitePaths::from_env();
    let existing = get_site(&db, id).await?;
    let mut site = validate_input(&input)?;
    let target = existing
        .as_ref()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| format!("website#{id}"));
    let result = async {
        let Some(existing) = existing else {
            return Err(AppError::api(
                StatusCode::NOT_FOUND,
                "website_not_found",
                "站点不存在",
            ));
        };
        site.id = id;
        site.created_at = existing.created_at;
        site.updated_at = now_unix();
        let renamed = existing.name != site.name;
        update_site_row(&db, &site).await?;
        let paths_for_apply = paths.clone();
        let site_for_apply = site.clone();
        let old_name = existing.name.clone();
        let old_existed = existing.enabled;
        let applied = tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            if renamed && old_existed {
                remove_site(&paths_for_apply, &old_name)?;
            }
            if site_for_apply.enabled {
                apply_site(&paths_for_apply, &site_for_apply)?;
            } else if !renamed && old_existed {
                remove_site(&paths_for_apply, &site_for_apply.name)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| AppError::Internal(format!("website.apply: {e}")))?;
        if let Err(err) = applied {
            // 配置应用失败时恢复数据库记录，保持数据库与磁盘一致。
            let _ = update_site_row(&db, &existing).await;
            return Err(err);
        }
        Ok(site)
    }
    .await;
    let detail = json!({ "id": id, "name": input.name.trim().to_ascii_lowercase() });
    let data = access
        .audited("website.update", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn remove(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let db = access.state.db.clone();
    let paths = WebsitePaths::from_env();
    let existing = get_site(&db, id).await?;
    let target = existing
        .as_ref()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| format!("website#{id}"));
    let result = async {
        let Some(existing) = existing else {
            return Err(AppError::api(
                StatusCode::NOT_FOUND,
                "website_not_found",
                "站点不存在",
            ));
        };
        let paths_for_remove = paths.clone();
        let name_for_remove = existing.name.clone();
        let had_config = tokio::task::spawn_blocking(move || -> Result<bool, AppError> {
            let had = config_exists(&paths_for_remove, &name_for_remove);
            if had {
                remove_site(&paths_for_remove, &name_for_remove)?;
            }
            Ok(had)
        })
        .await
        .map_err(|e| AppError::Internal(format!("website.remove: {e}")))??;
        delete_site_row(&db, id).await?;
        Ok(json!({ "deleted": true, "config_removed": had_config }))
    }
    .await;
    let data = access
        .audited(
            "website.delete",
            &target,
            json!({ "id": id }),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn set_enabled(access: FileAccess, id: i64, enable: bool) -> Reply<Website> {
    let started = Instant::now();
    let db = access.state.db.clone();
    let paths = WebsitePaths::from_env();
    let existing = get_site(&db, id).await?;
    let target = existing
        .as_ref()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| format!("website#{id}"));
    let result = async {
        let Some(mut site) = existing else {
            return Err(AppError::api(
                StatusCode::NOT_FOUND,
                "website_not_found",
                "站点不存在",
            ));
        };
        if site.enabled == enable && (enable || !config_exists(&paths, &site.name)) {
            if !enable && config_exists(&paths, &site.name) {
                let p = paths.clone();
                let n = site.name.clone();
                tokio::task::spawn_blocking(move || remove_site(&p, &n))
                    .await
                    .map_err(|e| AppError::Internal(format!("website.apply: {e}")))??;
            }
            return Ok(site);
        }
        let previous = site.clone();
        site.enabled = enable;
        site.updated_at = now_unix();
        let p = paths.clone();
        let s = site.clone();
        let applied = tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            if enable {
                apply_site(&p, &s)
            } else {
                remove_site(&p, &s.name)
            }
        })
        .await
        .map_err(|e| AppError::Internal(format!("website.apply: {e}")))?;
        if let Err(err) = applied {
            let _ = update_site_row(&db, &previous).await;
            return Err(err);
        }
        update_site_row(&db, &site).await?;
        Ok(site)
    }
    .await;
    let action = if enable {
        "website.enable"
    } else {
        "website.disable"
    };
    let data = access
        .audited(action, &target, json!({ "id": id }), started, result)
        .await?;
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

    fn temp_dir(label: &str) -> PathBuf {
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
        let saved = insert_site(&db, &site).await.unwrap();
        assert!(saved.id > 0);
        assert_eq!(list_sites(&db).await.unwrap().len(), 1);
        assert_eq!(get_site(&db, saved.id).await.unwrap().unwrap().name, "blog");

        let dup = insert_site(&db, &site).await.unwrap_err();
        assert_eq!(dup.code(), "website_duplicate_name");

        let mut updated = saved.clone();
        updated.domains = vec!["blog.example.com".into()];
        updated.enabled = false;
        update_site_row(&db, &updated).await.unwrap();
        let loaded = get_site(&db, saved.id).await.unwrap().unwrap();
        assert_eq!(loaded.domains, vec!["blog.example.com"]);
        assert!(!loaded.enabled);

        assert!(delete_site_row(&db, saved.id).await.unwrap());
        assert!(get_site(&db, saved.id).await.unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
