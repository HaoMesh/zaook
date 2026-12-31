//! 网站管理模块：Nginx 站点（静态托管 / 反向代理）的增删改与启停。
//!
//! 站点元数据存于 SQLite `websites` 表，配置由面板生成到 Nginx 的
//! `conf.d/zaook-<name>.conf`；每次变更都先 `nginx -t` 再 `nginx -s reload`，
//! 校验或重载失败时自动回滚到变更前的配置文件。

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, rejection::JsonRejection},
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

mod app;
mod logs;
mod rules;
mod runtimes;
pub use app::{AppLogs, AppStateItem};
pub use rules::{Access, App, Auth, Hotlink, Proxy, RateLimit, Redirect, Settings, Waf};
pub use runtimes::{RuntimeInventory, RuntimeTool};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/websites", get(list).post(create))
        .route("/websites/{id}", put(update).delete(remove))
        .route("/websites/{id}/enable", post(enable))
        .route("/websites/{id}/disable", post(disable))
        .route("/websites/{id}/app/{action}", post(app_action))
        .route("/website/templates", get(templates))
        .route("/website/preview", post(preview))
        .route("/website/runtimes", get(runtimes))
        .route("/website/{id}/config", get(config).put(update))
        .route("/website/{id}/logs", get(site_logs).delete(clear_site_logs))
        .route("/website/{id}/app/logs", get(app_logs))
        .route("/website/nginx/test", post(nginx_test_handler))
        .route("/website/nginx/reload", post(nginx_reload_handler))
        .route("/website/waf/test", post(waf_test))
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
    pub app_unit_dir: PathBuf,
    pub systemctl_bin: PathBuf,
    pub journalctl_bin: PathBuf,
    pub htpasswd_dir: PathBuf,
    pub openssl_bin: PathBuf,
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
        let app_unit_dir = std::env::var_os("ZAOOK_APP_UNIT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/systemd/system"));
        let systemctl_bin = std::env::var_os("ZAOOK_SYSTEMCTL_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("systemctl"));
        let journalctl_bin = std::env::var_os("ZAOOK_JOURNALCTL_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("journalctl"));
        let htpasswd_dir = std::env::var_os("ZAOOK_WEBSITE_HTPASSWD_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/nginx/zaook-htpasswd"));
        let openssl_bin = std::env::var_os("ZAOOK_OPENSSL_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("openssl"));
        Self {
            conf_dir,
            nginx_bin,
            pid_file,
            app_unit_dir,
            systemctl_bin,
            journalctl_bin,
            htpasswd_dir,
            openssl_bin,
        }
    }
}

const KINDS: [&str; 7] = ["static", "php", "proxy", "node", "python", "go", "other"];

fn config_file_name(name: &str) -> String {
    format!("zaook-{name}.conf")
}

const RATE_LIMIT_ZONES_FILE: &str = "zaook-rate-limits.conf";
const RATE_LIMIT_ZONE_HEADER: &str =
    "# Managed by zaook website module (global limit_req_zone). Do not edit by hand.\n";

fn rate_limit_zones_path(paths: &WebsitePaths) -> PathBuf {
    paths.conf_dir.join(RATE_LIMIT_ZONES_FILE)
}

fn render_rate_limit_zones(zones: &BTreeMap<String, u16>) -> String {
    let mut out = String::from(RATE_LIMIT_ZONE_HEADER);
    for (zone, rps) in zones {
        out.push_str(&format!(
            "limit_req_zone $binary_remote_addr zone={zone}:1m rate={rps}r/s;\n"
        ));
    }
    out
}

fn parse_rate_limit_zones(text: &str) -> BTreeMap<String, u16> {
    let mut zones = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("limit_req_zone $binary_remote_addr zone=") else {
            continue;
        };
        let Some(body) = rest.strip_suffix(';') else {
            continue;
        };
        let Some((zone, rate)) = body.split_once(":1m rate=") else {
            continue;
        };
        let Some(rps) = rate.strip_suffix("r/s").and_then(|v| v.parse::<u16>().ok()) else {
            continue;
        };
        zones.insert(zone.to_string(), rps);
    }
    zones
}

/// Build the entire global `limit_req_zone` file from the authoritative site set
/// plus the candidate being published. Sorted and deduplicated by zone name.
pub(super) fn generate_rate_limit_zones<'a>(
    sites: impl IntoIterator<Item = &'a Website>,
    candidate: Option<&Website>,
) -> String {
    let mut zones = BTreeMap::new();
    for site in sites {
        let effective = candidate.filter(|c| c.name == site.name).unwrap_or(site);
        if effective.enabled && effective.settings.rate_limit.enabled {
            zones.insert(
                rules::zone_name(&effective.name),
                effective.settings.rate_limit.requests_per_sec,
            );
        }
    }
    if let Some(site) = candidate
        && site.enabled
        && site.settings.rate_limit.enabled
    {
        zones.insert(
            rules::zone_name(&site.name),
            site.settings.rate_limit.requests_per_sec,
        );
    }
    render_rate_limit_zones(&zones)
}

/// Fallback for callers without a database connection: keep every other site's
/// existing zone and apply only this publish's candidate change.
fn update_rate_limit_zones(existing: &str, name: &str, candidate: Option<&Website>) -> String {
    let mut zones = parse_rate_limit_zones(existing);
    zones.remove(&rules::zone_name(name));
    if let Some(site) = candidate {
        zones.remove(&rules::zone_name(&site.name));
        if site.enabled && site.settings.rate_limit.enabled {
            zones.insert(
                rules::zone_name(&site.name),
                site.settings.rate_limit.requests_per_sec,
            );
        }
    }
    render_rate_limit_zones(&zones)
}

fn htpasswd_file_name(name: &str) -> String {
    format!("{name}.htpasswd")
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
    #[serde(default)]
    pub apps: Vec<AppStateItem>,
}

#[derive(Deserialize)]
struct AppLogsQuery {
    lines: Option<usize>,
}

#[derive(Clone, Default, Deserialize)]
pub struct WebsiteInput {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub seed_index: bool,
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

// ---------------------------------------------------------------------------
// Basic Auth / APR1
// ---------------------------------------------------------------------------

fn valid_auth_username(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && !bytes.starts_with(b"-")
        && !bytes.ends_with(b"-")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_.".contains(b))
}

fn valid_apr1(hash: &str) -> bool {
    let Some(rest) = hash.strip_prefix("$apr1$") else {
        return false;
    };
    let Some((salt, digest)) = rest.split_once('$') else {
        return false;
    };
    let apr1_char = |b: u8| b.is_ascii_alphanumeric() || b == b'.' || b == b'/';
    !salt.is_empty()
        && salt.len() <= 8
        && salt.bytes().all(apr1_char)
        && digest.len() == 22
        && digest.bytes().all(apr1_char)
}

fn apr1_salt() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if state == 0 {
        state = 1;
    }
    let mut salt = String::with_capacity(8);
    for _ in 0..8 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        salt.push(ALPHABET[(state as usize) % ALPHABET.len()] as char);
    }
    salt
}

/// Hash a password with `openssl passwd -apr1 -salt <8 alnum> -stdin`.
/// The password is passed only on stdin, never in argv or error messages.
fn apr1_hash(paths: &WebsitePaths, password: &str) -> Result<String, AppError> {
    let fail = || {
        invalid(
            "website_auth_hash_failed",
            "密码哈希生成失败，请检查 openssl 是否可用",
        )
    };
    let salt = apr1_salt();
    let mut child = Command::new(&paths.openssl_bin)
        .args(["passwd", "-apr1", "-salt", &salt, "-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| fail())?;
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(password.as_bytes()).is_err()
    {
        let _ = child.wait();
        return Err(fail());
    }
    let output = child.wait_with_output().map_err(|_| fail())?;
    let hash = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || !valid_apr1(&hash) {
        return Err(fail());
    }
    Ok(hash)
}

/// Consume the write-only `password` field, validate credentials and store APR1 only.
fn normalize_auth(auth: &mut Auth) -> Result<(), AppError> {
    let password = std::mem::take(&mut auth.password);
    if !auth.enabled {
        auth.username.clear();
        auth.password_hash.clear();
        return Ok(());
    }
    if !valid_auth_username(&auth.username) {
        return Err(invalid(
            "website_auth_username",
            "保护用户名需为 1-64 字节，仅允许字母、数字及 _ . -，且不能以 - 开头或结尾",
        ));
    }
    if !password.is_empty() {
        if !(8..=128).contains(&password.len()) || password.chars().any(char::is_control) {
            return Err(invalid(
                "website_auth_password",
                "保护密码需为 8-128 字节且不含控制字符",
            ));
        }
        auth.password_hash = apr1_hash(&WebsitePaths::from_env(), &password)?;
    }
    if auth.password_hash.is_empty() {
        return Err(invalid(
            "website_auth_password_required",
            "启用目录保护时必须设置密码",
        ));
    }
    if auth.password_hash.contains(':') || auth.password_hash.chars().any(char::is_control) {
        return Err(invalid("website_auth_hash_failed", "密码哈希格式不合法"));
    }
    Ok(())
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
    if !KINDS.contains(&kind.as_str()) {
        return Err(invalid(
            "website_invalid_kind",
            "站点类型只能是 static、php、proxy、node、python、go 或 other",
        ));
    }
    let listen_port = if input.listen_port == 0 {
        80
    } else {
        input.listen_port
    };
    let root_dir = input.root_dir.trim().to_string();
    let upstream = input.upstream.trim().to_string();
    let (root_dir, upstream) = if kind == "proxy" {
        if !valid_upstream(&upstream) {
            return Err(invalid(
                "website_invalid_upstream",
                "反向代理上游需为 host:port 或 IP:port，端口 1-65535",
            ));
        }
        (String::new(), upstream)
    } else {
        if !valid_abs_path(&root_dir) {
            return Err(invalid(
                "website_invalid_root",
                "站点根目录必须是绝对路径（不含 .. 与控制字符）",
            ));
        }
        (root_dir, String::new())
    };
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
    let mut settings = input.settings.clone().unwrap_or_default();
    // Only PHP sites use PHP-FPM; clear stale/invalid values from other kinds
    // before generic validation so switching kind never blocks saving.
    if kind != "php" {
        settings.php_fpm.clear();
    }
    if ssl_cert.is_empty() {
        settings.http2 = false;
        settings.force_https = false;
        settings.hsts = false;
    } else if settings.force_https && listen_port == 80 {
        return Err(invalid(
            "website_force_https_port",
            "开启强制 HTTPS 时，站点监听端口不能为 80（通常设为 443）",
        ));
    }
    settings.validate()?;
    normalize_auth(&mut settings.auth)?;
    if kind == "php" && settings.php_fpm.trim().is_empty() {
        return Err(invalid(
            "website_php_fpm_required",
            "PHP 站点必须填写 PHP-FPM 地址（host:port 或 unix:/绝对路径.sock）",
        ));
    }
    if app::is_runtime_kind(&kind) {
        settings.app.validate(listen_port)?;
    } else {
        settings.app = App::default();
    }
    Ok(Website {
        settings,
        id: 0,
        name,
        domains,
        kind,
        root_dir,
        upstream,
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
    render_config_in(site, &rules::htpasswd_dir())
}

fn render_config_in(site: &Website, htpasswd_dir: &Path) -> String {
    let mut out = String::new();
    out.push_str("# Managed by zaook website module. Do not edit by hand.\n");
    out.push_str(&format!("# site: {}\n", site.name));
    let domains = site.domains.join(" ");
    if !site.ssl_cert.is_empty() && site.settings.force_https && site.listen_port != 80 {
        let port_suffix = if site.listen_port == 443 {
            String::new()
        } else {
            format!(":{}", site.listen_port)
        };
        out.push_str("server {\n");
        out.push_str("    listen 80;\n");
        out.push_str("    listen [::]:80;\n");
        out.push_str(&format!("    server_name {domains};\n"));
        out.push_str(&format!(
            "    return 301 https://$host{port_suffix}$request_uri;\n"
        ));
        out.push_str("}\n\n");
    }
    out.push_str("server {\n");
    if site.ssl_cert.is_empty() {
        out.push_str(&format!("    listen {};\n", site.listen_port));
        out.push_str(&format!("    listen [::]:{};\n", site.listen_port));
    } else {
        out.push_str(&format!("    listen {} ssl;\n", site.listen_port));
        out.push_str(&format!("    listen [::]:{} ssl;\n", site.listen_port));
        if site.settings.http2 {
            out.push_str("    http2 on;\n");
        }
    }
    out.push_str(&format!("    server_name {domains};\n"));
    if !site.ssl_cert.is_empty() {
        out.push_str(&format!("    ssl_certificate {};\n", site.ssl_cert));
        out.push_str(&format!("    ssl_certificate_key {};\n", site.ssl_key));
        out.push_str("    ssl_protocols TLSv1.2 TLSv1.3;\n");
        if site.settings.hsts {
            out.push_str(
                "    add_header Strict-Transport-Security \"max-age=31536000; includeSubDomains\" always;\n",
            );
        }
    }
    rules::render(&mut out, site, htpasswd_dir);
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

/// Best-effort default landing page for newly created traditional sites.
/// Never overwrites an existing file or follows symlinks.
fn seed_index_file(site: &Website) -> std::io::Result<()> {
    use std::io::Write;
    let filename = if site.kind == "php" {
        "index.php"
    } else if site.kind == "static" {
        "index.html"
    } else {
        return Ok(());
    };
    let path = Path::new(&site.root_dir).join(filename);
    if let Ok(meta) = path.symlink_metadata()
        && (meta.file_type().is_symlink() || meta.is_file())
    {
        return Ok(());
    }
    let body = if site.kind == "php" {
        format!(
            "<?php echo '<!doctype html><html lang=\"zh\"><meta charset=\"utf-8\"><title>zaook · {}</title><h1>{}</h1><p>PHP-FPM 已连接，编辑 index.php 开始构建站点。</p></html>';\n",
            site.name, site.name
        )
    } else {
        format!(
            "<!doctype html>\n<html lang=\"zh\">\n<meta charset=\"utf-8\">\n<title>zaook · {}</title>\n<h1>{}</h1>\n<p>由 zaook 面板托管的静态站点，编辑 index.html 即可发布内容。</p>\n</html>\n",
            site.name, site.name
        )
    };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(body.as_bytes())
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

/// Snapshot of `<htpasswd_dir>/<name>.htpasswd`, 0644 (APR1 hash only, nginx
/// workers must be able to read it), no symlinks.
struct HtpasswdSnapshot {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl HtpasswdSnapshot {
    fn capture(paths: &WebsitePaths, name: &str) -> Result<Self, AppError> {
        if !valid_name(name) {
            return Err(invalid("website_invalid_name", "非法站点名称"));
        }
        let dir = &paths.htpasswd_dir;
        if let Ok(meta) = dir.symlink_metadata()
            && (meta.file_type().is_symlink() || !meta.is_dir())
        {
            return Err(invalid(
                "website_auth_path",
                "htpasswd 目录不能是软链接或非目录",
            ));
        }
        let path = dir.join(htpasswd_file_name(name));
        let bytes = match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(invalid(
                    "website_auth_path",
                    "htpasswd 文件不能是软链接或非普通文件",
                ));
            }
            Ok(_) => Some(fs::read(&path)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, bytes })
    }

    fn write(&self, bytes: &[u8]) -> Result<(), AppError> {
        if let Ok(meta) = self.path.symlink_metadata()
            && (meta.file_type().is_symlink() || !meta.is_file())
        {
            return Err(invalid(
                "website_auth_path",
                "htpasswd 文件不能是软链接或非普通文件",
            ));
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("htpasswd.tmp");
        if let Ok(meta) = tmp.symlink_metadata() {
            if meta.file_type().is_symlink() {
                return Err(invalid(
                    "website_auth_path",
                    "htpasswd 临时文件不能是软链接",
                ));
            }
            fs::remove_file(&tmp)?;
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp)?;
        let result = file.write_all(bytes).and_then(|_| {
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
            fs::rename(&tmp, &self.path)
        });
        if let Err(err) = result {
            let _ = fs::remove_file(tmp);
            return Err(err.into());
        }
        Ok(())
    }

    fn remove(&self) -> Result<(), AppError> {
        unlink(&self.path)
    }

    fn restore(&self) -> Result<(), AppError> {
        match &self.bytes {
            Some(bytes) => self.write(bytes),
            None => self.remove(),
        }
    }
}

/// Snapshot of the global `zaook-rate-limits.conf` (never deleted as part of a
/// normal publish: nginx.conf includes `conf.d/*.conf` and must keep the file).
/// Rejects symlinks and uses atomic same-directory tmp + rename.
struct RateLimitZonesSnapshot {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl RateLimitZonesSnapshot {
    fn capture(paths: &WebsitePaths) -> Result<Self, AppError> {
        let path = rate_limit_zones_path(paths);
        let bytes = match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(invalid(
                    "website_rate_limit_path",
                    "全局速率限制配置不能是软链接或非普通文件",
                ));
            }
            Ok(_) => Some(fs::read(&path)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, bytes })
    }

    fn write(&self, bytes: &[u8]) -> Result<(), AppError> {
        if let Ok(meta) = self.path.symlink_metadata()
            && (meta.file_type().is_symlink() || !meta.is_file())
        {
            return Err(invalid(
                "website_rate_limit_path",
                "全局速率限制配置不能是软链接或非普通文件",
            ));
        }
        let tmp = self.path.with_extension("conf.tmp");
        if let Ok(meta) = tmp.symlink_metadata() {
            if meta.file_type().is_symlink() {
                return Err(invalid(
                    "website_rate_limit_path",
                    "全局速率限制临时文件不能是软链接",
                ));
            }
            fs::remove_file(&tmp)?;
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp)?;
        let result = file.write_all(bytes).and_then(|_| {
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
            fs::rename(&tmp, &self.path)
        });
        if let Err(err) = result {
            let _ = fs::remove_file(tmp);
            return Err(err.into());
        }
        Ok(())
    }

    fn restore(&self) -> Result<(), AppError> {
        match &self.bytes {
            Some(bytes) => self.write(bytes),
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
    sites: Option<&[Website]>,
    commit: impl FnOnce() -> Result<(), AppError>,
) -> Result<bool, AppError> {
    fs::create_dir_all(&paths.conf_dir)?;
    let zones_old = RateLimitZonesSnapshot::capture(paths)?;
    let old = Snapshot::capture(paths, name)?;
    let renamed = candidate
        .filter(|s| s.name != name)
        .map(|s| Snapshot::capture(paths, &s.name))
        .transpose()?;
    let auth_old = HtpasswdSnapshot::capture(paths, name)?;
    let auth_renamed = candidate
        .filter(|s| s.name != name)
        .map(|s| HtpasswdSnapshot::capture(paths, &s.name))
        .transpose()?;
    let target = renamed.as_ref().unwrap_or(&old);
    let auth_target = auth_renamed.as_ref().unwrap_or(&auth_old);
    let had_config = old.bytes.is_some();
    let zones_content = match sites {
        Some(sites) => generate_rate_limit_zones(sites.iter(), candidate),
        None => update_rate_limit_zones(
            zones_old
                .bytes
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .unwrap_or(""),
            name,
            candidate,
        ),
    };
    let mut reloaded = false;
    let change = (|| {
        zones_old.write(zones_content.as_bytes())?;
        if had_config && (renamed.is_some() || candidate.is_none()) {
            unlink(&old.path)?;
        }
        if renamed.is_some() || candidate.is_none() {
            auth_old.remove()?;
        }
        if let Some(site) = candidate {
            if site.enabled && site.settings.auth.enabled {
                let content = format!(
                    "{}:{}\n",
                    site.settings.auth.username, site.settings.auth.password_hash
                );
                if auth_target.bytes.as_deref() != Some(content.as_bytes()) {
                    auth_target.write(content.as_bytes())?;
                }
            }
            write_file(
                &target.path,
                render_config_in(site, &paths.htpasswd_dir).as_bytes(),
            )?;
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
        let restored = zones_old
            .restore()
            .and(renamed.as_ref().map_or(Ok(()), Snapshot::restore))
            .and(
                auth_renamed
                    .as_ref()
                    .map_or(Ok(()), HtpasswdSnapshot::restore),
            )
            .and(old.restore())
            .and(auth_old.restore());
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
    publish(paths, &site.name, Some(site), None, || Ok(())).map(|_| ())
}

pub fn remove_site(paths: &WebsitePaths, name: &str) -> Result<(), AppError> {
    publish(paths, name, None, None, || Ok(())).map(|_| ())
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

fn all_sites(conn: &Connection) -> Result<Vec<Website>, AppError> {
    let mut stmt = conn.prepare("SELECT * FROM websites ORDER BY id ASC")?;
    Ok(stmt
        .query_map([], row_to_site)?
        .collect::<rusqlite::Result<_>>()?)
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
    if site.kind != "proxy" {
        // A file at the root path is a definite configuration error; creating
        // the directory is best-effort because the panel may run unprivileged
        // or the path may be on a volume that is not mounted yet.
        if fs::metadata(&site.root_dir).is_ok_and(|meta| !meta.is_dir()) {
            return Err(invalid(
                "website_root_unavailable",
                format!("站点目录不可用：{}", sanitize_text(&site.root_dir)),
            ));
        }
        let _ = fs::create_dir_all(&site.root_dir);
    }
    site.id = upsert_website(&tx, &site)?;
    let name = old.as_ref().map_or(&site.name, |s| &s.name);
    let old_app = old
        .as_ref()
        .filter(|s| app::is_runtime_kind(&s.kind))
        .cloned();
    let new_runtime = app::is_runtime_kind(&site.kind);
    let final_site = site.clone();
    let sites = all_sites(&tx)?;
    publish(paths, name, Some(&site), Some(&sites), || {
        if let Some(prev) = &old_app {
            let remove_old = !new_runtime || !site.enabled || prev.name != site.name;
            if remove_old {
                app::remove_unit(paths, &prev.name)?;
            }
        }
        if new_runtime && site.enabled {
            app::apply_unit(paths, &final_site)?;
        }
        Ok(tx.commit()?)
    })?;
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

fn strip_auth_password(input: &mut WebsiteInput) {
    if let Some(settings) = input.settings.as_mut() {
        settings.auth.password.clear();
    }
}

fn edited(input: &WebsiteInput, old: &Website) -> Result<Website, AppError> {
    let mut input = input.clone();
    if let Some(settings) = input.settings.as_mut()
        && settings.auth.password.is_empty()
        && settings.auth.password_hash.is_empty()
    {
        settings
            .auth
            .password_hash
            .clone_from(&old.settings.auth.password_hash);
    }
    let mut site = validate_input(&input)?;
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
    let status_paths = paths.clone();
    let nginx = tokio::task::spawn_blocking(move || nginx_status(&paths))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let targets: Vec<(i64, String)> = items
        .iter()
        .filter(|s| app::is_runtime_kind(&s.kind))
        .map(|s| (s.id, s.name.clone()))
        .collect();
    let apps = if targets.is_empty() {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || app::status_all(&status_paths, &targets))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
    };
    Ok(Json(ApiResponse {
        data: WebsiteList { nginx, items, apps },
    }))
}

async fn create(
    access: FileAccess,
    payload: Result<Json<WebsiteInput>, JsonRejection>,
) -> Reply<Website> {
    let started = Instant::now();
    let Json(mut input) = payload.map_err(|_| bad_request())?;
    let detail = json!({"domains":input.domains,"kind":input.kind,"listen_port":input.listen_port,"enabled":input.enabled});
    let result = async {
        let site = validate_input(&input)?;
        strip_auth_password(&mut input);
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
        let created = create_site(&db, &paths, &site).await?;
        if input.seed_index {
            let _ = seed_index_file(&created);
        }
        Ok(created)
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
    let Json(mut input) = payload.map_err(|_| bad_request())?;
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
    if let Some(settings) = input.settings.as_mut() {
        settings.auth.password.clear();
        settings
            .auth
            .password_hash
            .clone_from(&candidate.settings.auth.password_hash);
    }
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
            let paths = WebsitePaths::from_env();
            let runtime = app::is_runtime_kind(&site.kind);
            let name = site.name.clone();
            let sites = all_sites(&tx)?;
            let removed = publish(&paths, &site.name, None, Some(&sites), || {
                if runtime {
                    app::remove_unit(&paths, &name)?;
                }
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
            let paths = WebsitePaths::from_env();
            let runtime = app::is_runtime_kind(&site.kind);
            let final_site = site.clone();
            let sites = all_sites(&tx)?;
            publish(
                &paths,
                &site.name,
                enable.then_some(&site),
                Some(&sites),
                || {
                    if runtime {
                        if enable {
                            app::apply_unit(&paths, &final_site)?;
                        } else {
                            app::remove_unit(&paths, &final_site.name)?;
                        }
                    }
                    Ok(tx.commit()?)
                },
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

async fn runtimes(_access: FileAccess) -> Reply<RuntimeInventory> {
    let data = tokio::task::spawn_blocking(runtimes::detect)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(ApiResponse { data }))
}

async fn app_action(
    access: FileAccess,
    AxumPath((id, action)): AxumPath<(i64, String)>,
) -> Reply<AppStateItem> {
    if !matches!(action.as_str(), "start" | "stop" | "restart") {
        return Err(invalid(
            "app_invalid_action",
            "应用操作仅支持 start、stop 或 restart",
        ));
    }
    let _guard = SITE_CHANGES.lock().await;
    let started = Instant::now();
    let site = get_site(&access.state.db, id)
        .await?
        .ok_or_else(not_found)?;
    if !app::is_runtime_kind(&site.kind) {
        return Err(invalid(
            "website_not_runtime",
            "该站点不是由面板托管的应用站点",
        ));
    }
    if !site.enabled {
        return Err(invalid("website_disabled", "站点已禁用，请先启用"));
    }
    let name = site.name.clone();
    let result = async {
        let paths = WebsitePaths::from_env();
        let control_paths = paths.clone();
        let target = site.clone();
        let act = action.clone();
        let _: () =
            tokio::task::spawn_blocking(move || app::control(&control_paths, &target, &act))
                .await
                .map_err(|e| AppError::Internal(e.to_string()))??;
        tokio::task::spawn_blocking(move || {
            let states = app::status_all(&paths, &[(id, name)]);
            states.into_iter().next().unwrap_or(AppStateItem {
                id,
                state: "unknown".into(),
            })
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))
    }
    .await;
    let data = access
        .audited(
            &format!("website.app.{action}"),
            &sanitize_text(&site.name),
            json!({"id":id}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn app_logs(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    Query(query): Query<AppLogsQuery>,
) -> Reply<AppLogs> {
    let site = get_site(&access.state.db, id)
        .await?
        .ok_or_else(not_found)?;
    if !app::is_runtime_kind(&site.kind) {
        return Err(invalid(
            "website_not_runtime",
            "该站点不是由面板托管的应用站点",
        ));
    }
    let name = site.name.clone();
    let lines = query.lines.unwrap_or(200);
    let data =
        tokio::task::spawn_blocking(move || app::journal(&WebsitePaths::from_env(), &name, lines))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;
    Ok(Json(ApiResponse { data }))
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

async fn clear_site_logs(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<logs::Cleared> {
    clear_site_logs_at(access, id, Path::new("/var/log/nginx")).await
}

async fn clear_site_logs_at(access: FileAccess, id: i64, dir: &Path) -> Reply<logs::Cleared> {
    let started = Instant::now();
    let site = get_site(&access.state.db, id)
        .await?
        .ok_or_else(not_found)?;
    let target = format!("{}/{}", sanitize_text(&site.name), id);
    let dir = dir.to_path_buf();
    let result = async {
        let _guard = SITE_CHANGES.lock().await;
        let cleared = tokio::task::spawn_blocking(move || logs::clear(&dir, id))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;
        Ok::<_, AppError>(cleared)
    }
    .await;
    let detail = result.as_ref().map_or_else(
        |_| json!({"id": id}),
        |cleared| {
            json!({
                "id": id,
                "access_bytes": cleared.access_bytes,
                "error_bytes": cleared.error_bytes,
            })
        },
    );
    let data = access
        .audited("website.logs.clear", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn enable(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Website> {
    set_enabled(access, id, true).await
}

async fn disable(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Website> {
    set_enabled(access, id, false).await
}

#[derive(Serialize)]
struct NginxActionResult {
    ok: bool,
    version: String,
    running: bool,
    message: String,
}

async fn nginx_action(access: FileAccess, action: &'static str) -> Reply<NginxActionResult> {
    let started = Instant::now();
    let paths = WebsitePaths::from_env();
    let result = async {
        let _guard = SITE_CHANGES.lock().await;
        let data = tokio::task::spawn_blocking(move || {
            if action == "website.nginx.test" {
                nginx_test(&paths)?;
            } else {
                test_and_reload(&paths)?;
            }
            let status = nginx_status(&paths);
            Ok::<_, AppError>(NginxActionResult {
                ok: true,
                version: status.version,
                running: status.running,
                message: if action == "website.nginx.test" {
                    "nginx -t 校验通过".to_string()
                } else {
                    "配置校验通过，Nginx 已重载".to_string()
                },
            })
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
        Ok::<_, AppError>(data)
    }
    .await;
    let data = access
        .audited(action, "nginx", json!({"action":action}), started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn nginx_test_handler(access: FileAccess) -> Reply<NginxActionResult> {
    nginx_action(access, "website.nginx.test").await
}

async fn nginx_reload_handler(access: FileAccess) -> Reply<NginxActionResult> {
    nginx_action(access, "website.nginx.reload").await
}

#[derive(Deserialize)]
struct WafTestInput {
    waf: Waf,
    #[serde(default)]
    method: String,
    #[serde(default)]
    uri: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    user_agent: String,
}

/// Local preview of the fixed Nginx WAF rules; never issues a real HTTP request.
#[derive(Serialize)]
struct WafTestResult {
    blocked: bool,
    status: u16,
    rule: String,
}

async fn waf_test(
    access: FileAccess,
    payload: Result<Json<WafTestInput>, JsonRejection>,
) -> Reply<WafTestResult> {
    let started = Instant::now();
    let Json(mut input) = payload.map_err(|_| {
        invalid(
            "website_waf_test_invalid",
            "WAF 自测请求格式错误：请检查 waf 配置与请求字段",
        )
    })?;
    let result = async {
        for field in [&input.method, &input.uri, &input.query, &input.user_agent] {
            if field.len() > 4096 || field.chars().any(char::is_control) {
                return Err(invalid(
                    "website_waf_test_invalid",
                    "method、uri、query、user_agent 均须不超过 4096 字节且不含控制字符",
                ));
            }
        }
        let method = input.method.as_bytes();
        if !(3..=16).contains(&method.len()) || !method.iter().all(|b| b.is_ascii_alphabetic()) {
            return Err(invalid(
                "website_waf_test_invalid",
                "请求方法须匹配 [A-Za-z]{3,16}",
            ));
        }
        input.waf.validate()?;
        let hit = rules::evaluate_waf(
            &input.waf,
            &input.method,
            &input.uri,
            &input.query,
            &input.user_agent,
        );
        Ok(WafTestResult {
            blocked: hit.is_some(),
            status: hit.map_or(200, |h| h.status),
            rule: hit.map_or(String::new(), |h| h.rule.into()),
        })
    }
    .await;
    let data = access
        .audited(
            "website.waf.test",
            "waf-preview",
            json!({"method": input.method}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    static AUTH_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

    fn fake_systemctl(dir: &Path) -> PathBuf {
        let script = dir.join("systemctl");
        let body = format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{d}/systemctl.log'\n\
             rc=0\n\
             [ -f '{d}/systemctl.rc' ] && rc=\"$(cat '{d}/systemctl.rc')\"\n\
             [ -f '{d}/systemctl.out' ] && cat '{d}/systemctl.out'\n\
             exit \"$rc\"\n",
            d = dir.display()
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn fake_journalctl(dir: &Path) -> PathBuf {
        let script = dir.join("journalctl");
        let body = format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{d}/journalctl.log'\n\
             rc=0\n\
             [ -f '{d}/journalctl.rc' ] && rc=\"$(cat '{d}/journalctl.rc')\"\n\
             [ -f '{d}/journalctl.out' ] && cat '{d}/journalctl.out'\n\
             exit \"$rc\"\n",
            d = dir.display()
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    pub(super) fn fake_openssl(dir: &Path) -> PathBuf {
        let script = dir.join("openssl");
        let body = format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" > '{d}/openssl.argv'\n\
             if [ -f '{d}/openssl.rc' ] && [ \"$(cat '{d}/openssl.rc')\" != '0' ]; then\n\
                 echo 'simulated openssl failure' >&2; exit 1; fi\n\
             argv=''\n\
             for arg in \"$@\"; do argv=\"$argv $arg\"; done\n\
             case \"$argv\" in\n\
                 ' passwd -apr1 -salt '*) ;;\n\
                 *) echo 'bad argv' >&2; exit 1 ;;\n\
             esac\n\
             cat > '{d}/openssl.stdin'\n\
             salt=''\n\
             shift 3; salt=\"$1\"\n\
             if [ -f '{d}/openssl.bad_output' ]; then echo 'not-an-apr1-hash'; exit 0; fi\n\
             printf '$apr1$%s$7baUNtevkba5QtA8nxLi2/\\n' \"$salt\"\n\
             exit 0\n",
            d = dir.display()
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    pub(super) fn paths(dir: &Path, test_code: i32, reload_code: i32) -> WebsitePaths {
        WebsitePaths {
            conf_dir: dir.join("conf.d"),
            nginx_bin: fake_nginx(dir, test_code, reload_code),
            pid_file: dir.join("nginx.pid"),
            app_unit_dir: dir.join("units"),
            systemctl_bin: fake_systemctl(dir),
            journalctl_bin: fake_journalctl(dir),
            htpasswd_dir: dir.join("htpasswd"),
            openssl_bin: fake_openssl(dir),
        }
    }

    fn app_input(dir: &Path, name: &str, kind: &str, port: u16) -> WebsiteInput {
        WebsiteInput {
            seed_index: false,
            settings: Some(Settings {
                app: App {
                    runtime: "/usr/bin/node".into(),
                    command: "exec node server.js".into(),
                    port,
                    env: "NODE_ENV=prod".into(),
                    auto_restart: true,
                },
                ..Default::default()
            }),
            name: name.into(),
            domains: vec!["app.example".into()],
            kind: kind.into(),
            root_dir: dir.join("www").to_string_lossy().into_owned(),
            listen_port: 80,
            enabled: true,
            ..Default::default()
        }
    }

    fn sample_input() -> WebsiteInput {
        WebsiteInput {
            id: 0,
            seed_index: false,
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
    fn optimization_settings_render_and_validate() {
        let mut input = sample_input();
        input.settings = Some(Settings {
            gzip: true,
            cache_days: 30,
            client_max_body_mb: 128,
            autoindex: true,
            index_files: " home.html   index.html ".into(),
            ..Default::default()
        });
        let site = validate_input(&input).unwrap();
        assert_eq!(site.settings.index_files, "home.html index.html");
        let cfg = render_config(&site);
        assert!(cfg.contains("gzip on;"));
        assert!(cfg.contains("gzip_types text/plain text/css"));
        assert!(cfg.contains("location ~* \\.(?:css|js|mjs|png"));
        assert!(cfg.contains("expires 30d;"));
        assert!(cfg.contains("client_max_body_size 128m;"));
        assert!(cfg.contains("autoindex on;"));
        assert!(cfg.contains("index home.html index.html;"));
        assert!(!cfg.contains("index index.html index.htm;"));

        for bad in [
            Settings {
                cache_days: 366,
                ..Default::default()
            },
            Settings {
                client_max_body_mb: 4097,
                ..Default::default()
            },
            Settings {
                index_files: "../index.html".into(),
                ..Default::default()
            },
            Settings {
                index_files: "a b c d e f g h i".into(),
                ..Default::default()
            },
        ] {
            let mut input = sample_input();
            input.settings = Some(bad);
            assert!(validate_input(&input).is_err());
        }
    }

    #[test]
    fn tls_options_render_and_validate() {
        let mut input = sample_input();
        input.listen_port = 443;
        input.ssl_cert = "/etc/ssl/fullchain.pem".into();
        input.ssl_key = "/etc/ssl/privkey.pem".into();
        input.settings = Some(Settings {
            http2: true,
            force_https: true,
            hsts: true,
            ..Default::default()
        });
        let site = validate_input(&input).unwrap();
        let cfg = render_config(&site);
        assert!(cfg.contains("listen 80;\n    listen [::]:80;"));
        assert!(cfg.contains("return 301 https://$host$request_uri;"));
        assert!(cfg.contains("listen 443 ssl;"));
        assert!(cfg.contains("http2 on;"));
        assert!(cfg.contains("Strict-Transport-Security"));

        input.listen_port = 8443;
        let site = validate_input(&input).unwrap();
        let cfg = render_config(&site);
        assert!(cfg.contains("return 301 https://$host:8443$request_uri;"));

        input.listen_port = 80;
        assert!(
            validate_input(&input).is_err(),
            "force_https cannot use port 80"
        );

        input.ssl_cert.clear();
        input.ssl_key.clear();
        let plain = validate_input(&input).unwrap();
        assert!(!plain.settings.http2 && !plain.settings.force_https && !plain.settings.hsts);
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

    #[test]
    fn validation_covers_all_kinds_php_and_app_settings() {
        for kind in ["static", "php", "proxy", "node", "python", "go", "other"] {
            let mut input = sample_input();
            input.kind = kind.into();
            if kind == "proxy" {
                input.upstream = "127.0.0.1:9000".into();
            }
            if kind == "php" {
                input.settings = Some(Settings {
                    php_fpm: "127.0.0.1:9000".into(),
                    ..Default::default()
                });
            }
            if app::is_runtime_kind(kind) {
                input.settings = Some(Settings {
                    app: App {
                        command: "node server.js".into(),
                        port: 3000,
                        ..Default::default()
                    },
                    ..Default::default()
                });
            }
            let site = validate_input(&input).unwrap();
            assert_eq!(site.kind, kind);
            assert!(site.enabled);
            if kind == "proxy" {
                assert_eq!(site.root_dir, "");
                assert_eq!(site.upstream, "127.0.0.1:9000");
                assert_eq!(site.settings.app, App::default());
            } else {
                assert_eq!(site.upstream, "");
                assert!(site.root_dir.starts_with('/'));
            }
            if kind != "php" {
                assert_eq!(site.settings.php_fpm, "");
            }
            if !app::is_runtime_kind(kind) {
                assert_eq!(site.settings.app, App::default());
            }
        }

        let mut bad = sample_input();
        bad.kind = "ruby".into();
        assert_eq!(
            validate_input(&bad).unwrap_err().code(),
            "website_invalid_kind"
        );

        let mut bad = sample_input();
        bad.kind = "php".into();
        assert_eq!(
            validate_input(&bad).unwrap_err().code(),
            "website_php_fpm_required"
        );
        bad.settings = Some(Settings {
            php_fpm: "unix:/run/php/php8.3-fpm.sock".into(),
            ..Default::default()
        });
        assert_eq!(
            validate_input(&bad).unwrap().settings.php_fpm,
            "unix:/run/php/php8.3-fpm.sock"
        );
        bad.settings = Some(Settings {
            php_fpm: "unix:/run/php/../etc/passwd.sock".into(),
            ..Default::default()
        });
        assert_eq!(validate_input(&bad).unwrap_err().code(), "website_fpm");
        bad.settings = Some(Settings {
            php_fpm: "127.0.0.1:9000".into(),
            app: App {
                command: "echo hi".into(),
                port: 3000,
                ..Default::default()
            },
            ..Default::default()
        });
        let site = validate_input(&bad).unwrap();
        assert_eq!(site.settings.php_fpm, "127.0.0.1:9000");
        assert_eq!(site.settings.app, App::default());
    }

    #[test]
    fn validation_accepts_valid_app_and_rejects_bad_fields() {
        let dir = temp_dir("app-validation");
        let base = app_input(&dir, "app", "node", 3000);
        let ok = validate_input(&base).unwrap();
        assert_eq!(ok.settings.app.port, 3000);
        assert_eq!(ok.settings.app.env, "NODE_ENV=prod");
        assert_eq!(ok.settings.app.runtime, "/usr/bin/node");

        type Case = (&'static str, &'static str, fn(&mut Settings));
        let cases: [Case; 13] = [
            ("command", "website_app_command", |s| {
                s.app.command = String::new()
            }),
            ("command-comment", "website_app_command", |s| {
                s.app.command = "  # comment".into()
            }),
            ("command-newline", "website_app_command", |s| {
                s.app.command = "node a.js\nrm -rf /".into()
            }),
            ("command-long", "website_app_command", |s| {
                s.app.command = "x".repeat(1025)
            }),
            ("port-zero", "website_app_port", |s| s.app.port = 0),
            ("port-equals-listen", "website_app_port", |s| {
                s.app.port = 80
            }),
            ("env-no-equals", "website_app_env", |s| {
                s.app.env = "BADLINE".into()
            }),
            ("env-bad-key", "website_app_env", |s| {
                s.app.env = "1BAD=1".into()
            }),
            ("env-control", "website_app_env", |s| {
                s.app.env = "KEY=a\tb".into()
            }),
            ("env-too-many", "website_app_env", |s| {
                s.app.env = "A=1\n".repeat(65)
            }),
            ("env-too-long", "website_app_env", |s| {
                s.app.env = format!("A={}", "x".repeat(4096))
            }),
            ("runtime-bad", "website_app_runtime", |s| {
                s.app.runtime = "/usr/bin/node; rm -rf /".into()
            }),
            ("runtime-long", "website_app_runtime", |s| {
                s.app.runtime = "a".repeat(129)
            }),
        ];
        for (label, expected, mutate) in cases {
            let mut input = base.clone();
            let mut settings = input.settings.clone().unwrap();
            mutate(&mut settings);
            input.settings = Some(settings);
            let err = validate_input(&input).unwrap_err();
            assert_eq!(err.code(), expected, "{label}: {}", err.public_message());
        }

        let mut input = base.clone();
        let mut settings = input.settings.clone().unwrap();
        settings.app.env = "A=1\nB=a=b\n_EMPTY=\n\nC=3".into();
        settings.app.runtime = String::new();
        input.settings = Some(settings);
        assert!(validate_input(&input).is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn renders_php_runtime_spa_and_custom_root_proxy() {
        let mut php = sample_input();
        php.kind = "php".into();
        php.settings = Some(Settings {
            php_fpm: "unix:/run/php/php8.3-fpm.sock".into(),
            ..Default::default()
        });
        let cfg = render_config(&validate_input(&php).unwrap());
        assert!(cfg.contains("root /var/www/blog;"));
        assert!(cfg.contains("index index.php index.html index.htm;"));
        assert!(cfg.contains("fastcgi_pass unix:/run/php/php8.3-fpm.sock;"));
        assert!(!cfg.contains("location ~* \\.php(/|$) { return 404; }"));

        for kind in ["node", "python", "go", "other"] {
            let mut input = app_input(Path::new("/tmp/unused"), "app", kind, 4567);
            input.settings = Some(Settings {
                app: App {
                    command: "exec ./app".into(),
                    port: 4567,
                    ..Default::default()
                },
                ..Default::default()
            });
            let cfg = render_config(&validate_input(&input).unwrap());
            assert!(cfg.contains("proxy_pass http://127.0.0.1:4567;"), "{kind}");
            assert!(cfg.contains("proxy_http_version 1.1;"), "{kind}");
            assert!(cfg.contains("proxy_set_header Host $host;"), "{kind}");
            assert!(
                cfg.contains("proxy_set_header Upgrade $http_upgrade;"),
                "{kind}"
            );
            assert!(
                cfg.contains("proxy_set_header Connection \"upgrade\";"),
                "{kind}"
            );
            assert!(!cfg.contains("root "), "{kind}");
        }

        let mut custom = app_input(Path::new("/tmp/unused"), "app", "python", 4567);
        let mut settings = custom.settings.clone().unwrap();
        settings.proxies.push(Proxy {
            path: "/".into(),
            target: "http://127.0.0.1:9999".into(),
            host: "$host".into(),
            websocket: false,
        });
        settings.proxies.push(Proxy {
            path: "/api/".into(),
            target: "http://127.0.0.1:8888".into(),
            host: String::new(),
            websocket: false,
        });
        custom.settings = Some(settings);
        let cfg = render_config(&validate_input(&custom).unwrap());
        assert!(cfg.contains("proxy_pass http://127.0.0.1:9999;"));
        assert!(cfg.contains("location ^~ /api/"));
        assert!(!cfg.contains("127.0.0.1:4567"));

        let mut spa = sample_input();
        spa.settings = Some(Settings {
            template: "SPA".into(),
            ..Default::default()
        });
        let cfg = render_config(&validate_input(&spa).unwrap());
        assert!(cfg.contains("try_files $uri $uri/ /index.html;"));
        assert!(cfg.contains("location ~* \\.php(/|$) { return 404; }"));
        assert!(rules::TEMPLATES.len() == 6);
    }

    #[tokio::test]
    async fn runtime_site_lifecycle_calls_systemctl_and_rolls_back() {
        let dir = temp_dir("lifecycle");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let p = paths(&dir, 0, 0);
        let mut input = app_input(&dir, "api", "node", 3000);
        input.enabled = false;
        let saved = create_site(&db, &p, &validate_input(&input).unwrap())
            .await
            .unwrap();
        assert!(dir.join("www").is_dir());
        assert!(!p.conf_dir.join("zaook-api.conf").exists());
        assert!(!p.app_unit_dir.join("zaook-app-api.service").exists());
        assert!(!dir.join("systemctl.log").exists());

        // 启用：写入并启动 unit。
        let id = saved.id;
        let p2 = p.clone();
        db.with_conn(move |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let mut site = load_website(&tx, id)?.unwrap();
            site.enabled = true;
            upsert_website(&tx, &site)?;
            publish(&p2, &site.name, Some(&site), None, || {
                app::apply_unit(&p2, &site)?;
                Ok(tx.commit()?)
            })?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(p.app_unit_dir.join("zaook-app-api.service").exists());
        assert!(p.app_unit_dir.join("zaook-app-api.sh").exists());
        let log = fs::read_to_string(dir.join("systemctl.log")).unwrap();
        assert!(log.contains("daemon-reload"));
        assert!(log.contains("enable zaook-app-api.service"));
        assert!(log.contains("restart zaook-app-api.service"));

        // 重命名：移除旧 unit 并应用新 unit。
        let mut renamed = app_input(&dir, "api2", "node", 3000);
        renamed.enabled = true;
        let old = get_site(&db, id).await.unwrap().unwrap();
        let p1 = p.clone();
        db.with_conn(move |c| {
            save_site(c, &p1, id, |_| {
                let mut s = validate_input(&renamed).unwrap();
                s.id = old.id;
                s.created_at = old.created_at;
                Ok(s)
            })
        })
        .await
        .unwrap();
        let log = fs::read_to_string(dir.join("systemctl.log")).unwrap();
        assert!(log.contains("disable --now zaook-app-api.service"));
        assert!(log.contains("enable zaook-app-api2.service"));
        assert!(!p.app_unit_dir.join("zaook-app-api.service").exists());
        assert!(p.app_unit_dir.join("zaook-app-api2.service").exists());

        // 切换为非 runtime：清理 unit，不删除站点目录。
        let mut static_site = sample_input();
        static_site.name = "api2".into();
        static_site.root_dir = dir.join("www").to_string_lossy().into_owned();
        let p2 = p.clone();
        db.with_conn(move |c| {
            save_site(c, &p2, id, |old| {
                let mut s = validate_input(&static_site).unwrap();
                s.id = old.unwrap().id;
                s.created_at = old.unwrap().created_at;
                Ok(s)
            })
        })
        .await
        .unwrap();
        let log = fs::read_to_string(dir.join("systemctl.log")).unwrap();
        assert!(log.contains("disable --now zaook-app-api2.service"));
        assert!(!p.app_unit_dir.join("zaook-app-api2.service").exists());
        assert!(dir.join("www").is_dir());

        // systemctl 失败时数据库与 nginx 配置回滚。
        let mut runtime_again = app_input(&dir, "api2", "go", 4000);
        runtime_again.enabled = true;
        fs::write(dir.join("systemctl.rc"), "1\n").unwrap();
        fs::write(dir.join("systemctl.out"), "unit broken\n").unwrap();
        let before_config = fs::read_to_string(p.conf_dir.join("zaook-api2.conf")).unwrap();
        let before_row = get_site(&db, id).await.unwrap().unwrap();
        let p3 = p.clone();
        let err = db
            .with_conn(move |c| {
                save_site(c, &p3, id, |old| {
                    let mut s = validate_input(&runtime_again).unwrap();
                    s.id = old.unwrap().id;
                    s.created_at = old.unwrap().created_at;
                    Ok(s)
                })
            })
            .await
            .unwrap_err();
        assert_eq!(err.code(), "app_unit_failed");
        assert!(err.public_message().contains("unit broken"));
        assert_eq!(get_site(&db, id).await.unwrap().unwrap(), before_row);
        assert_eq!(
            fs::read_to_string(p.conf_dir.join("zaook-api2.conf")).unwrap(),
            before_config
        );
        assert!(!p.app_unit_dir.join("zaook-app-api2.service").exists());
        fs::remove_file(dir.join("systemctl.rc")).unwrap();
        fs::remove_file(dir.join("systemctl.out")).unwrap();

        // 创建启用的 runtime 站点再删除：清理 unit。
        let fresh = app_input(&dir, "fresh", "python", 3100);
        let fresh_id = create_site(&db, &p, &validate_input(&fresh).unwrap())
            .await
            .unwrap()
            .id;
        assert!(p.app_unit_dir.join("zaook-app-fresh.service").exists());
        let before = fs::read_to_string(dir.join("systemctl.log")).unwrap().len();
        let p4 = p.clone();
        db.with_conn(move |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM websites WHERE id = ?1", [fresh_id])?;
            publish(&p4, "fresh", None, None, || {
                app::remove_unit(&p4, "fresh")?;
                Ok(tx.commit()?)
            })?;
            Ok(())
        })
        .await
        .unwrap();
        let log = fs::read_to_string(dir.join("systemctl.log")).unwrap();
        assert!(log[before..].contains("disable --now zaook-app-fresh.service"));
        assert!(!p.app_unit_dir.join("zaook-app-fresh.service").exists());
        assert!(dir.join("www").is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn root_dir_preparation_rejects_non_directory() {
        let dir = temp_dir("root-prep");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let p = paths(&dir, 0, 0);
        let file = dir.join("not-a-dir");
        fs::write(&file, "x").unwrap();
        let mut input = app_input(&dir, "app", "node", 3000);
        input.root_dir = file.to_string_lossy().into_owned();
        let err = create_site(&db, &p, &validate_input(&input).unwrap())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "website_root_unavailable");
        assert!(list_sites(&db).await.unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn seed_index_after_create_site_uses_created_root() {
        let dir = temp_dir("seed-after-create");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let p = paths(&dir, 0, 0);
        let root = dir.join("www").join("seed");
        let mut input = sample_input();
        input.root_dir = root.to_string_lossy().into_owned();
        let created = create_site(&db, &p, &validate_input(&input).unwrap())
            .await
            .unwrap();
        assert!(seed_index_file(&created).is_ok());
        assert!(root.join("index.html").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seed_index_file_creates_default_page_without_overwriting() {
        let dir = temp_dir("seed-index");
        let mut input = sample_input();
        input.root_dir = dir.to_string_lossy().into_owned();
        let site = validate_input(&input).unwrap();
        assert!(seed_index_file(&site).is_ok());
        let path = dir.join("index.html");
        let first = fs::read_to_string(&path).unwrap();
        assert!(first.contains("zaook · blog"));
        fs::write(&path, "custom content").unwrap();
        assert!(seed_index_file(&site).is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap(), "custom content");

        let mut php = sample_input();
        php.kind = "php".into();
        php.root_dir = dir.to_string_lossy().into_owned();
        php.settings = Some(Settings {
            php_fpm: "127.0.0.1:9000".into(),
            ..Default::default()
        });
        let php_site = validate_input(&php).unwrap();
        assert!(seed_index_file(&php_site).is_ok());
        assert!(
            fs::read_to_string(dir.join("index.php"))
                .unwrap()
                .starts_with("<?php")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_detection_inventory_shape() {
        let dir = temp_dir("detect-env");
        let php = dir.join("php");
        let bins = dir.join("bin");
        fs::create_dir_all(php.join("php-fpm")).unwrap();
        fs::create_dir_all(&bins).unwrap();
        fs::write(php.join("php8.3-fpm.sock"), "").unwrap();
        fs::write(php.join("php-fpm/www.sock"), "").unwrap();
        for name in ["node", "python3.12", "go"] {
            let path = bins.join(name);
            fs::write(&path, "#!/bin/sh\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(bins.join("node-disabled"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(
            bins.join("node-disabled"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        unsafe {
            std::env::set_var("ZAOOK_PHP_FPM_DIR", &php);
            std::env::set_var("ZAOOK_BIN_DIRS", &bins);
        }
        let inventory = runtimes::detect();
        unsafe {
            std::env::remove_var("ZAOOK_PHP_FPM_DIR");
            std::env::remove_var("ZAOOK_BIN_DIRS");
        }
        let value = serde_json::to_value(&inventory).unwrap();
        assert_eq!(value["php_fpm"].as_array().unwrap().len(), 2);
        assert_eq!(
            value["node"][0]["label"],
            format!("node · {}/node", bins.display())
        );
        assert_eq!(
            value["python"][0]["value"],
            format!("{}/python3.12", bins.display())
        );
        assert_eq!(value["go"][0]["value"], format!("{}/go", bins.display()));
        assert!(
            value["node"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["value"] != format!("{}/node-disabled", bins.display()))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apr1_hash_passes_password_only_on_stdin() {
        let dir = temp_dir("apr1");
        let p = paths(&dir, 0, 0);
        let password = "s3cret-passphrase";
        let hash = apr1_hash(&p, password).unwrap();
        assert!(valid_apr1(&hash), "{hash}");
        let argv: Vec<String> = fs::read_to_string(dir.join("openssl.argv"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(argv.len(), 5);
        assert_eq!(argv[0], "passwd");
        assert_eq!(argv[1], "-apr1");
        assert_eq!(argv[2], "-salt");
        assert_eq!(argv[3].len(), 8);
        assert!(argv[3].bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(argv[4], "-stdin");
        assert!(!argv.join(" ").contains(password));
        assert_eq!(
            fs::read_to_string(dir.join("openssl.stdin")).unwrap(),
            password
        );
        assert_eq!(hash, format!("$apr1${}$7baUNtevkba5QtA8nxLi2/", argv[3]));

        fs::write(dir.join("openssl.bad_output"), "1").unwrap();
        assert_eq!(
            apr1_hash(&p, password).unwrap_err().code(),
            "website_auth_hash_failed"
        );
        fs::remove_file(dir.join("openssl.bad_output")).unwrap();
        fs::write(dir.join("openssl.rc"), "1").unwrap();
        assert_eq!(
            apr1_hash(&p, password).unwrap_err().code(),
            "website_auth_hash_failed"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_input_auth_validation_and_redaction() {
        let _env = AUTH_ENV.blocking_lock();
        let dir = temp_dir("auth-validate");
        let p = paths(&dir, 0, 0);
        unsafe {
            std::env::set_var("ZAOOK_OPENSSL_BIN", &p.openssl_bin);
        }
        let auth_input = |enabled, username: &str, password: &str, hash: &str| {
            let mut input = sample_input();
            input.settings = Some(Settings {
                auth: Auth {
                    enabled,
                    username: username.into(),
                    password: password.into(),
                    password_hash: hash.into(),
                },
                ..Default::default()
            });
            input
        };

        let site =
            validate_input(&auth_input(true, "admin_1.test", "long-enough-pass", "")).unwrap();
        assert!(site.settings.auth.enabled);
        assert_eq!(site.settings.auth.username, "admin_1.test");
        assert!(valid_apr1(&site.settings.auth.password_hash));
        assert!(site.settings.auth.password.is_empty());
        let json = serde_json::to_value(&site).unwrap();
        assert!(json["settings"]["auth"].get("password").is_none());
        assert!(!json.to_string().contains("long-enough-pass"));

        assert_eq!(
            validate_input(&auth_input(true, "admin", "", ""))
                .unwrap_err()
                .code(),
            "website_auth_password_required"
        );
        for bad_user in ["", "-admin", "admin-", "a b", "a/b", &"a".repeat(65)] {
            assert_eq!(
                validate_input(&auth_input(true, bad_user, "long-enough-pass", ""))
                    .unwrap_err()
                    .code(),
                "website_auth_username",
                "{bad_user}"
            );
        }
        for bad_pass in ["short", &"x".repeat(129), "has\ncontrol"] {
            assert_eq!(
                validate_input(&auth_input(true, "admin", bad_pass, ""))
                    .unwrap_err()
                    .code(),
                "website_auth_password"
            );
        }
        let disabled = validate_input(&auth_input(
            false,
            "admin",
            "long-enough-pass",
            "$apr1$abc$digest",
        ))
        .unwrap();
        assert!(disabled.settings.auth.username.is_empty());
        assert!(disabled.settings.auth.password_hash.is_empty());

        let hash = site.settings.auth.password_hash.clone();
        let kept = validate_input(&auth_input(true, "admin_1.test", "", &hash)).unwrap();
        assert_eq!(kept.settings.auth.password_hash, hash);
        assert_eq!(
            validate_input(&auth_input(true, "admin", "", "bad:hash"))
                .unwrap_err()
                .code(),
            "website_auth_hash_failed"
        );

        unsafe {
            std::env::remove_var("ZAOOK_OPENSSL_BIN");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn basic_auth_lifecycle_htpasswd_and_rollback() {
        let _env = AUTH_ENV.lock().await;
        let dir = temp_dir("auth-lifecycle");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let p = paths(&dir, 0, 0);
        unsafe {
            std::env::set_var("ZAOOK_WEBSITE_HTPASSWD_DIR", &p.htpasswd_dir);
            std::env::set_var("ZAOOK_OPENSSL_BIN", &p.openssl_bin);
        }
        let mut input = sample_input();
        input.settings = Some(Settings {
            auth: Auth {
                enabled: true,
                username: "webmaster".into(),
                password: "first-password".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let site = validate_input(&input).unwrap();
        let saved = create_site(&db, &p, &site).await.unwrap();
        let hp = p.htpasswd_dir.join("blog.htpasswd");
        let first = fs::read_to_string(&hp).unwrap();
        assert_eq!(
            first,
            format!("webmaster:{}\n", saved.settings.auth.password_hash)
        );
        assert_eq!(
            fs::metadata(&hp).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let conf = fs::read_to_string(p.conf_dir.join("zaook-blog.conf")).unwrap();
        assert!(conf.contains("auth_basic \"zaook protected\";"));
        assert!(conf.contains(&format!("auth_basic_user_file {};", hp.display())));
        assert!(render_config(&saved).contains(&format!("auth_basic_user_file {};", hp.display())));
        assert!(!conf.contains("first-password"));

        let mut change = sample_input();
        change.settings = Some(Settings {
            auth: Auth {
                enabled: true,
                username: "webmaster".into(),
                password: "second-password".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let id = saved.id;
        let bad_dir = temp_dir("auth-bad");
        let mut bad = paths(&bad_dir, 1, 0);
        bad.conf_dir = p.conf_dir.clone();
        bad.htpasswd_dir = p.htpasswd_dir.clone();
        let change_bad = change.clone();
        let err = db
            .with_conn(move |c| save_site(c, &bad, id, |old| edited(&change_bad, old.unwrap())))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "nginx_config_invalid");
        assert_eq!(fs::read_to_string(&hp).unwrap(), first);
        assert_eq!(get_site(&db, id).await.unwrap().unwrap(), saved);
        assert_eq!(
            fs::read_to_string(dir.join("openssl.stdin")).unwrap(),
            "second-password"
        );

        let p2 = p.clone();
        let change_ok = change.clone();
        let updated = db
            .with_conn(move |c| save_site(c, &p2, id, |old| edited(&change_ok, old.unwrap())))
            .await
            .unwrap();
        assert_ne!(
            updated.settings.auth.password_hash,
            saved.settings.auth.password_hash
        );
        assert_eq!(
            fs::read_to_string(&hp).unwrap(),
            format!("webmaster:{}\n", updated.settings.auth.password_hash)
        );

        let mut rename = sample_input();
        rename.name = "renamed".into();
        rename.settings = Some(Settings {
            auth: Auth {
                enabled: true,
                username: "webmaster".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let p3 = p.clone();
        let id2 = updated.id;
        db.with_conn(move |c| save_site(c, &p3, id2, |old| edited(&rename, old.unwrap())))
            .await
            .unwrap();
        assert!(!hp.exists());
        let new_hp = p.htpasswd_dir.join("renamed.htpasswd");
        assert_eq!(
            fs::read_to_string(&new_hp).unwrap(),
            format!("webmaster:{}\n", updated.settings.auth.password_hash)
        );
        assert!(
            fs::read_to_string(p.conf_dir.join("zaook-renamed.conf"))
                .unwrap()
                .contains(&format!("auth_basic_user_file {};", new_hp.display()))
        );

        let id3 = updated.id;
        let mut bad_delete = paths(&bad_dir, 1, 0);
        bad_delete.conf_dir = p.conf_dir.clone();
        bad_delete.htpasswd_dir = p.htpasswd_dir.clone();
        assert!(
            db.with_conn(move |c| {
                let tx = rusqlite::Transaction::new_unchecked(
                    c,
                    rusqlite::TransactionBehavior::Immediate,
                )?;
                tx.execute("DELETE FROM websites WHERE id = ?1", [id3])?;
                publish(&bad_delete, "renamed", None, None, || Ok(tx.commit()?))?;
                Ok(())
            })
            .await
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(&new_hp).unwrap(),
            format!("webmaster:{}\n", updated.settings.auth.password_hash)
        );

        let p4 = p.clone();
        db.with_conn(move |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM websites WHERE id = ?1", [id3])?;
            publish(&p4, "renamed", None, None, || Ok(tx.commit()?))?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(!new_hp.exists());

        let outside = dir.join("outside.htpasswd");
        fs::write(&outside, "evil:x\n").unwrap();
        let link = p.htpasswd_dir.join("blog.htpasswd");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert_eq!(
            apply_site(&p, &site).unwrap_err().code(),
            "website_auth_path"
        );
        assert_eq!(fs::read_to_string(&outside).unwrap(), "evil:x\n");

        unsafe {
            std::env::remove_var("ZAOOK_WEBSITE_HTPASSWD_DIR");
            std::env::remove_var("ZAOOK_OPENSSL_BIN");
        }
        let _ = fs::remove_dir_all(&bad_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn access_rules_normalize_and_deduplicate() {
        let mut input = sample_input();
        input.settings = Some(Settings {
            access: Access {
                allow: vec![
                    "2001:0db8::1".into(),
                    "192.168.1.7".into(),
                    "10.0.0.0/8".into(),
                    "192.168.1.7/32".into(),
                    "2001:db8::1/128".into(),
                ],
                deny: vec!["172.16.0.0/12".into(), "172.16.0.0/12".into()],
            },
            ..Default::default()
        });
        let site = validate_input(&input).unwrap();
        assert_eq!(
            site.settings.access.allow,
            vec!["10.0.0.0/8", "192.168.1.7/32", "2001:db8::1/128"]
        );
        assert_eq!(site.settings.access.deny, vec!["172.16.0.0/12"]);
    }

    #[test]
    fn access_rules_reject_invalid_entries() {
        let with_rules = |allow: Vec<String>, deny: Vec<String>| {
            let mut input = sample_input();
            input.settings = Some(Settings {
                access: Access { allow, deny },
                ..Default::default()
            });
            validate_input(&input)
        };
        for raw in [
            "192.168.1.0/33",
            "2001:db8::/129",
            "example.com",
            "all",
            "any",
            "*",
            "192.168.1.1;deny all;",
            "127.0.0.1 # comment",
            "10.0.0.1\nallow all;",
            "192.168.1.0/-1",
            "192.168.1.0/abc",
            "192.168.1.0/8/8",
            "",
        ] {
            let err = with_rules(vec![raw.into()], Vec::new()).unwrap_err();
            assert_eq!(err.code(), "website_access_rule", "{raw}");
            assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{raw}");
            assert!(err.to_string().contains("IPv4"));
            assert!(err.to_string().contains("IPv6"));
            assert!(err.to_string().contains("CIDR"));
        }
        for raw in ["::1/129", "bad host", "deny all;"] {
            assert_eq!(
                with_rules(Vec::new(), vec![raw.into()]).unwrap_err().code(),
                "website_access_rule",
                "{raw}"
            );
        }
        let too_many = (0..65).map(|i| format!("10.0.{i}.0/24")).collect();
        assert_eq!(
            with_rules(too_many, Vec::new()).unwrap_err().code(),
            "website_access_rule"
        );
        let too_many_deny = (0..65).map(|i| format!("10.1.{i}.0/24")).collect();
        assert_eq!(
            with_rules(Vec::new(), too_many_deny).unwrap_err().code(),
            "website_access_rule"
        );
    }

    #[test]
    fn access_rules_render_in_nginx_order_with_defaults() {
        let base = render_config(&validate_input(&sample_input()).unwrap());
        let with_access = |allow: Vec<String>, deny: Vec<String>| {
            let mut input = sample_input();
            input.settings = Some(Settings {
                access: Access { allow, deny },
                ..Default::default()
            });
            render_config(&validate_input(&input).unwrap())
        };
        let cfg = with_access(
            vec!["192.168.1.0/24".into(), "2001:db8::/32".into()],
            vec!["192.168.1.5".into(), "10.0.0.0/8".into()],
        );
        assert!(cfg.contains(
            "    deny 10.0.0.0/8;\n    deny 192.168.1.5/32;\n    allow 192.168.1.0/24;\n    allow 2001:db8::/32;\n    deny all;\n"
        ));
        assert!(!cfg.contains("allow all;"));
        let deny_pos = cfg.find("    deny 10.0.0.0/8;\n").unwrap();
        let allow_pos = cfg.find("    allow 192.168.1.0/24;\n").unwrap();
        let fallback_pos = cfg.find("    deny all;\n").unwrap();
        let location_pos = cfg.find("    location / {\n").unwrap();
        assert!(deny_pos < allow_pos && allow_pos < fallback_pos && fallback_pos < location_pos);

        let blacklist = with_access(Vec::new(), vec!["10.0.0.0/8".into()]);
        assert!(blacklist.contains("    deny 10.0.0.0/8;\n    allow all;\n"));
        assert!(!blacklist.contains("    deny all;\n"));

        assert_eq!(with_access(Vec::new(), Vec::new()), base);
    }

    #[test]
    fn access_rules_coexist_with_extra_directives() {
        let mut input = sample_input();
        input.settings = Some(Settings {
            extra: "add_header X-Test 1;".into(),
            access: Access {
                allow: vec!["192.168.1.0/24".into()],
                deny: Vec::new(),
            },
            ..Default::default()
        });
        let cfg = render_config(&validate_input(&input).unwrap());
        assert!(cfg.contains("    allow 192.168.1.0/24;\n    deny all;\n"));
        assert!(cfg.contains("    add_header X-Test 1;\n"));
    }

    #[test]
    fn waf_and_security_headers_default_render_is_unchanged() {
        let site = validate_input(&sample_input()).unwrap();
        let expected = r#"# Managed by zaook website module. Do not edit by hand.
# site: blog
server {
    listen 80;
    listen [::]:80;
    server_name example.com www.example.com;
    access_log /var/log/nginx/zaook-0-access.log combined;
    error_log /var/log/nginx/zaook-0-error.log warn;
    client_max_body_size 64m;
    root /var/www/blog;
    index index.html index.htm;
    location / {
        try_files $uri $uri/ =404;
    }
}
"#;
        let cfg = render_config(&site);
        assert_eq!(cfg, expected);
        assert!(!cfg.contains("server_tokens off;"));
        assert!(!cfg.contains("add_header X-"));
        assert!(!cfg.contains("large_client_header_buffers"));

        // Legacy settings payloads without waf/security_headers keep rendering
        // the exact same bytes.
        let mut legacy_input = sample_input();
        legacy_input.settings = Some(serde_json::from_value(json!({})).unwrap());
        let legacy = validate_input(&legacy_input).unwrap();
        assert_eq!(
            render_config(&legacy).as_bytes(),
            expected.as_bytes(),
            "legacy config must be byte-identical"
        );
    }

    #[test]
    fn waf_presets_and_security_headers_render() {
        let render = |settings: Settings| {
            let mut input = sample_input();
            input.settings = Some(settings);
            render_config(&validate_input(&input).unwrap())
        };
        let normal = render(Settings {
            waf: rules::Waf {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        assert!(normal.contains("    server_tokens off;\n"));
        assert!(normal.contains(
            "    if ($request_uri ~* \"(\\.\\./|\\.%2e|%2e%2e|/etc/passwd|/proc/self)\") { return 403; }\n"
        ));
        assert!(normal.contains(
            "    if ($query_string ~* \"(union[\\+]?select|sleep\\(|benchmark\\(|<script|javascript:|into[\\+]?outfile)\") { return 403; }\n"
        ));
        assert!(normal.contains(
            "    if ($request_uri ~* \"(\\$\\{jndi:|%24%7bjndi:|class\\.module\\.classloader|php://filter|php://input|169\\.254\\.169\\.254|/\\.git/config|/\\.env)\") { return 403; }\n"
        ));
        assert!(!normal.contains("$request_method"));
        assert!(!normal.contains("$http_user_agent"));
        assert!(!normal.contains("large_client_header_buffers"));
        assert!(!normal.contains("return 414"));

        let strict = render(Settings {
            waf: rules::Waf {
                enabled: true,
                level: "strict".into(),
                block_scanners: true,
                block_ai_bots: true,
                max_query_len: 2048,
                max_header_kb: 16,
            },
            ..Default::default()
        });
        assert!(strict.contains(
            "    if ($request_method !~ ^(GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)$) { return 405; }\n"
        ));
        assert!(strict.contains(
            "    if ($http_user_agent ~* \"(sqlmap|nikto|masscan|acunetix|nessus|nmap|wpscan|dirbuster|gobuster|hydra)\") { return 403; }\n"
        ));
        assert!(strict.contains("    if ($query_string ~ \".{2048}\") { return 414; }\n"));
        assert!(strict.contains("    large_client_header_buffers 4 16k;\n"));

        // Rules sit after auth_basic/allow-deny and before content locations.
        let positioned = render(Settings {
            auth: Auth {
                enabled: true,
                username: "webmaster".into(),
                password: String::new(),
                password_hash: "$apr1$abcdefgh$7baUNtevkba5QtA8nxLi2/".into(),
            },
            access: Access {
                allow: vec!["192.168.1.0/24".into()],
                deny: Vec::new(),
            },
            waf: rules::Waf {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let htpasswd = positioned.find("    auth_basic_user_file ").unwrap();
        let deny_all = positioned.find("    deny all;\n").unwrap();
        let tokens = positioned.find("    server_tokens off;\n").unwrap();
        let location = positioned.find("    location / {\n").unwrap();
        assert!(htpasswd < deny_all && deny_all < tokens && tokens < location);

        // Disabled WAF drops dirty values instead of rejecting or rendering.
        let cleared = validate_input(&{
            let mut input = sample_input();
            input.settings = Some(Settings {
                waf: rules::Waf {
                    enabled: false,
                    level: "bogus".into(),
                    block_scanners: true,
                    block_ai_bots: true,
                    max_query_len: 3,
                    max_header_kb: 100,
                },
                security_headers: rules::SecHeaders {
                    enabled: false,
                    nosniff: false,
                    frame: false,
                    referrer: false,
                    permissions: false,
                    csp: true,
                },
                ..Default::default()
            });
            input
        })
        .unwrap();
        assert_eq!(cleared.settings.waf, rules::Waf::default());
        assert_eq!(
            cleared.settings.security_headers,
            rules::SecHeaders::default()
        );
    }

    #[test]
    fn waf_settings_validation_rejects_bad_level_and_limits() {
        let mut input = sample_input();
        input.settings = Some(Settings {
            waf: rules::Waf {
                enabled: true,
                level: "loose".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(
            validate_input(&input).unwrap_err().code(),
            "website_waf_level"
        );
        for (waf, code) in [
            (
                rules::Waf {
                    enabled: true,
                    max_query_len: 63,
                    ..Default::default()
                },
                "website_waf_query_len",
            ),
            (
                rules::Waf {
                    enabled: true,
                    max_query_len: 8193,
                    ..Default::default()
                },
                "website_waf_query_len",
            ),
            (
                rules::Waf {
                    enabled: true,
                    max_header_kb: 3,
                    ..Default::default()
                },
                "website_waf_header_kb",
            ),
            (
                rules::Waf {
                    enabled: true,
                    max_header_kb: 65,
                    ..Default::default()
                },
                "website_waf_header_kb",
            ),
        ] {
            let mut input = sample_input();
            input.settings = Some(Settings {
                waf,
                ..Default::default()
            });
            assert_eq!(validate_input(&input).unwrap_err().code(), code);
        }
        for waf in [
            rules::Waf {
                enabled: true,
                level: " strict ".into(),
                ..Default::default()
            },
            rules::Waf {
                enabled: true,
                level: "strict".into(),
                max_query_len: 64,
                max_header_kb: 4,
                ..Default::default()
            },
            rules::Waf {
                enabled: true,
                max_query_len: 8192,
                max_header_kb: 64,
                ..Default::default()
            },
        ] {
            let mut input = sample_input();
            input.settings = Some(Settings {
                waf,
                ..Default::default()
            });
            let site = validate_input(&input).unwrap();
            assert_eq!(site.settings.waf.level, site.settings.waf.level.trim());
        }
    }

    #[test]
    fn security_headers_switches_render_always() {
        let render = |headers: rules::SecHeaders| {
            let mut input = sample_input();
            input.settings = Some(Settings {
                security_headers: headers,
                ..Default::default()
            });
            render_config(&validate_input(&input).unwrap())
        };
        let defaults = render(rules::SecHeaders {
            enabled: true,
            ..Default::default()
        });
        assert!(defaults.contains("    add_header X-Content-Type-Options \"nosniff\" always;\n"));
        assert!(defaults.contains("    add_header X-Frame-Options \"SAMEORIGIN\" always;\n"));
        assert!(defaults.contains(
            "    add_header Referrer-Policy \"strict-origin-when-cross-origin\" always;\n"
        ));
        assert!(defaults.contains(
            "    add_header Permissions-Policy \"camera=(), microphone=(), geolocation=()\" always;\n"
        ));
        assert!(!defaults.contains("Content-Security-Policy"));

        let with_csp = render(rules::SecHeaders {
            enabled: true,
            nosniff: false,
            frame: false,
            referrer: false,
            permissions: false,
            csp: true,
        });
        assert!(!with_csp.contains("X-Content-Type-Options"));
        assert!(!with_csp.contains("X-Frame-Options"));
        assert!(!with_csp.contains("Referrer-Policy"));
        assert!(!with_csp.contains("Permissions-Policy"));
        assert!(with_csp.contains(
            "    add_header Content-Security-Policy \"default-src 'self' 'unsafe-inline' 'unsafe-eval' data: https:;\" always;\n"
        ));

        let disabled = render(rules::SecHeaders {
            enabled: false,
            nosniff: true,
            frame: true,
            referrer: true,
            permissions: true,
            csp: true,
        });
        assert!(!disabled.contains("add_header X-Content-Type-Options"));
        assert!(!disabled.contains("Content-Security-Policy"));
    }

    async fn waf_test_state() -> AppState {
        use crate::{config::Config, metrics::MetricsHub};

        let db = Db::open(Path::new(":memory:")).unwrap();
        let now = crate::auth::now_unix();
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
        let dir = temp_dir("waf-test");
        let mut cfg = Config::default();
        cfg.storage.db_path = dir.join("state.db");
        AppState::new(cfg, dir.join("zaook.toml"), db, MetricsHub::new())
            .await
            .unwrap()
    }

    async fn waf_test_call(state: &AppState, body: Value) -> (StatusCode, Value) {
        use axum::{
            body::{Body, to_bytes},
            handler::Handler,
            http::{Request, header},
        };

        let req = Request::builder()
            .method("POST")
            .uri("/website/waf/test")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, "Bearer session")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = Handler::call(waf_test, req, state.clone()).await;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn active_waf_json() -> Value {
        json!({
            "enabled": true,
            "level": "strict",
            "block_scanners": true,
            "block_ai_bots": true,
            "max_query_len": 64,
            "max_header_kb": 0
        })
    }

    #[tokio::test]
    async fn waf_test_allows_benign_and_blocks_each_fixed_rule() {
        let state = waf_test_state().await;
        let waf = active_waf_json();

        let (status, resp) = waf_test_call(
            &state,
            json!({
                "waf": waf, "method": "GET", "uri": "/blog",
                "query": "q=hello", "user_agent": "Mozilla/5.0"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            resp["data"],
            json!({"blocked": false, "status": 200, "rule": ""})
        );

        for (method, uri, query, ua, expected_status, expected_rule) in [
            (
                "GET",
                "/etc/passwd",
                "",
                "Mozilla/5.0",
                403,
                "path_traversal",
            ),
            (
                "GET",
                "/",
                "q=UNION+SELECT+1",
                "Mozilla/5.0",
                403,
                "injection",
            ),
            (
                "PROPFIND",
                "/",
                "",
                "Mozilla/5.0",
                405,
                "method_not_allowed",
            ),
            ("GET", "/", "", "sqlmap/1.7", 403, "scanner"),
            (
                "GET",
                "/",
                &"a".repeat(65),
                "Mozilla/5.0",
                414,
                "query_too_long",
            ),
        ] {
            let (status, resp) = waf_test_call(
                &state,
                json!({
                    "waf": waf.clone(), "method": method, "uri": uri,
                    "query": query, "user_agent": ua
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                resp["data"],
                json!({"blocked": true, "status": expected_status, "rule": expected_rule})
            );
        }

        let (status, resp) = waf_test_call(
            &state,
            json!({
                "waf": {"enabled": false}, "method": "PROPFIND",
                "uri": "/../etc/passwd", "query": "union select", "user_agent": "sqlmap"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            resp["data"],
            json!({"blocked": false, "status": 200, "rule": ""})
        );
    }

    #[tokio::test]
    async fn waf_test_rejects_invalid_input_and_uses_manage_permission() {
        use axum::http::Method;
        assert_eq!(
            crate::auth::route_access("/website/waf/test", &Method::POST),
            crate::auth::RouteAccess::Permission("website.manage")
        );
        let state = waf_test_state().await;
        let waf = active_waf_json();

        for bad in [
            json!({"waf": waf.clone(), "method": "G3T"}),
            json!({"waf": waf.clone(), "method": "AB"}),
            json!({"waf": waf.clone(), "method": "ABCDEFGHIJKLMNOPQ"}),
            json!({"waf": waf.clone(), "method": "GET", "uri": "/\n"}),
            json!({"waf": waf.clone(), "method": "GET", "query": "x".repeat(4097)}),
            json!({"waf": waf, "method": "GET", "user_agent": "a\0b"}),
            json!({"waf": {"enabled": true, "level": "paranoid"}, "method": "GET"}),
        ] {
            let (status, resp) = waf_test_call(&state, bad).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(
                resp["error"]["code"] == "website_waf_test_invalid"
                    || resp["error"]["code"] == "website_waf_level",
                "unexpected error: {resp}"
            );
        }
    }

    #[test]
    fn rate_limit_zone_name_and_directives_render() {
        assert_eq!(rules::zone_name("my-blog-01"), "zaook_rl_my_blog_01");
        assert_eq!(rules::zone_name("a"), "zaook_rl_a");
        assert_eq!(
            RateLimit::default(),
            RateLimit {
                enabled: false,
                requests_per_sec: 10,
                burst: 20,
            }
        );

        let mut input = sample_input();
        input.settings = Some(Settings {
            rate_limit: RateLimit {
                enabled: true,
                requests_per_sec: 30,
                burst: 0,
            },
            ..Default::default()
        });
        let site = validate_input(&input).unwrap();
        let cfg = render_config(&site);
        assert!(
            cfg.contains(
                "    limit_req zone=zaook_rl_blog burst=0 nodelay;\n    limit_req_status 429;\n"
            ),
            "unexpected config: {cfg}"
        );
        let at = cfg
            .find("    server_name example.com www.example.com;\n")
            .unwrap();
        let location = cfg.find("    location / {\n").unwrap();
        assert!(
            at < cfg.find("    limit_req ").unwrap()
                && cfg.find("    limit_req_status 429;").unwrap() < location
        );

        // A disabled site (e.g. draft preview) never emits limit_req directives.
        let mut disabled_site = site.clone();
        disabled_site.enabled = false;
        assert!(!render_config(&disabled_site).contains("limit_req"));

        // Disabled rate limit normalizes dirty values and renders nothing.
        let mut off = input.clone();
        off.settings = Some(Settings {
            rate_limit: RateLimit {
                enabled: false,
                requests_per_sec: 0,
                burst: 9999,
            },
            ..Default::default()
        });
        let off = validate_input(&off).unwrap();
        assert_eq!(off.settings.rate_limit, RateLimit::default());
        assert!(!render_config(&off).contains("limit_req"));
    }

    #[test]
    fn rate_limit_validation_rejects_invalid_rps_and_burst() {
        for (rps, burst) in [(0, 20), (1001, 20), (10, 1001)] {
            let mut input = sample_input();
            input.settings = Some(Settings {
                rate_limit: RateLimit {
                    enabled: true,
                    requests_per_sec: rps,
                    burst,
                },
                ..Default::default()
            });
            assert_eq!(
                validate_input(&input).unwrap_err().code(),
                "website_rate_limit"
            );
        }
        for (rps, burst) in [(1, 0), (1000, 1000), (10, 20)] {
            let mut input = sample_input();
            input.settings = Some(Settings {
                rate_limit: RateLimit {
                    enabled: true,
                    requests_per_sec: rps,
                    burst,
                },
                ..Default::default()
            });
            let site = validate_input(&input).unwrap();
            assert_eq!(site.settings.rate_limit.requests_per_sec, rps);
            assert_eq!(site.settings.rate_limit.burst, burst);
        }
    }

    #[tokio::test]
    async fn global_rate_limit_zones_follow_site_lifecycle() {
        let dir = temp_dir("rate-limit-zones");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let p = paths(&dir, 0, 0);
        let zones = rate_limit_zones_path(&p);

        let mut alpha_in = sample_input();
        alpha_in.name = "alpha-site".into();
        alpha_in.domains = vec!["alpha.example".into()];
        alpha_in.settings = Some(Settings {
            rate_limit: RateLimit {
                enabled: true,
                requests_per_sec: 30,
                burst: 5,
            },
            ..Default::default()
        });
        let alpha = create_site(&db, &p, &validate_input(&alpha_in).unwrap())
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(&zones).unwrap(),
            format!(
                "{RATE_LIMIT_ZONE_HEADER}limit_req_zone $binary_remote_addr zone=zaook_rl_alpha_site:1m rate=30r/s;\n"
            )
        );
        assert!(
            fs::read_to_string(p.conf_dir.join("zaook-alpha-site.conf"))
                .unwrap()
                .contains("    limit_req zone=zaook_rl_alpha_site burst=5 nodelay;\n    limit_req_status 429;\n")
        );

        let mut beta_in = sample_input();
        beta_in.name = "beta".into();
        beta_in.domains = vec!["beta.example".into()];
        beta_in.settings = Some(Settings {
            rate_limit: RateLimit {
                enabled: true,
                requests_per_sec: 5,
                burst: 0,
            },
            ..Default::default()
        });
        let beta = create_site(&db, &p, &validate_input(&beta_in).unwrap())
            .await
            .unwrap();
        let zones_text = fs::read_to_string(&zones).unwrap();
        let lines: Vec<&str> = zones_text
            .lines()
            .filter(|l| l.starts_with("limit_req_zone"))
            .collect();
        assert_eq!(
            lines,
            [
                "limit_req_zone $binary_remote_addr zone=zaook_rl_alpha_site:1m rate=30r/s;",
                "limit_req_zone $binary_remote_addr zone=zaook_rl_beta:1m rate=5r/s;",
            ]
        );
        assert!(
            fs::read_to_string(p.conf_dir.join("zaook-beta.conf"))
                .unwrap()
                .contains("burst=0 nodelay;")
        );

        // Disabling alpha removes only its zone; comment header and beta remain.
        let mut disabled = alpha.clone();
        disabled.enabled = false;
        let p2 = p.clone();
        db.with_conn(move |c| save_site(c, &p2, alpha.id, |_| Ok(disabled.clone())))
            .await
            .unwrap();
        let expected = format!(
            "{RATE_LIMIT_ZONE_HEADER}limit_req_zone $binary_remote_addr zone=zaook_rl_beta:1m rate=5r/s;\n"
        );
        assert_eq!(fs::read_to_string(&zones).unwrap(), expected);
        assert!(!p.conf_dir.join("zaook-alpha-site.conf").exists());

        // Deleting the last enabled site leaves a comment-only file (include stays valid).
        let p3 = p.clone();
        db.with_conn(move |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM websites WHERE id = ?1", [beta.id])?;
            let sites = all_sites(&tx)?;
            publish(&p3, &beta.name, None, Some(&sites), || Ok(tx.commit()?))?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(zones.is_file());
        assert_eq!(fs::read_to_string(&zones).unwrap(), RATE_LIMIT_ZONE_HEADER);
    }

    #[test]
    fn nginx_test_failure_rolls_back_global_zones_and_site_conf() {
        let dir = temp_dir("rate-limit-rollback");
        let ok = paths(&dir, 0, 0);
        let mut input = sample_input();
        input.settings = Some(Settings {
            rate_limit: RateLimit {
                enabled: true,
                requests_per_sec: 10,
                burst: 20,
            },
            ..Default::default()
        });
        let site = validate_input(&input).unwrap();
        apply_site(&ok, &site).unwrap();
        let zones = rate_limit_zones_path(&ok);
        let site_conf = ok.conf_dir.join("zaook-blog.conf");
        let original_zones = fs::read_to_string(&zones).unwrap();
        let original_site = fs::read_to_string(&site_conf).unwrap();
        assert!(original_zones.contains("zone=zaook_rl_blog:1m rate=10r/s;"));
        assert!(original_site.contains("limit_req zone=zaook_rl_blog burst=20 nodelay;"));

        let bad_test_dir = temp_dir("rate-limit-bad-test");
        let mut bad_test = paths(&bad_test_dir, 1, 0);
        bad_test.conf_dir = ok.conf_dir.clone();
        let mut changed = site.clone();
        changed.settings.rate_limit.requests_per_sec = 60;
        changed.settings.rate_limit.burst = 40;
        assert_eq!(
            apply_site(&bad_test, &changed).unwrap_err().code(),
            "nginx_config_invalid"
        );
        assert_eq!(fs::read_to_string(&zones).unwrap(), original_zones);
        assert_eq!(fs::read_to_string(&site_conf).unwrap(), original_site);

        // Reload failure also restores both files when disabling rate limiting.
        let bad_reload_dir = temp_dir("rate-limit-bad-reload");
        let mut bad_reload = paths(&bad_reload_dir, 0, 1);
        bad_reload.conf_dir = ok.conf_dir.clone();
        let mut disabled = site.clone();
        disabled.settings.rate_limit.enabled = false;
        assert_eq!(
            apply_site(&bad_reload, &disabled).unwrap_err().code(),
            "nginx_reload_failed"
        );
        assert_eq!(fs::read_to_string(&zones).unwrap(), original_zones);
        assert_eq!(fs::read_to_string(&site_conf).unwrap(), original_site);

        // Successful disable removes the zone directive but keeps the include file.
        apply_site(&ok, &disabled).unwrap();
        assert_eq!(fs::read_to_string(&zones).unwrap(), RATE_LIMIT_ZONE_HEADER);
        assert!(
            !fs::read_to_string(&site_conf)
                .unwrap()
                .contains("limit_req")
        );

        // Symlinked global zone file is rejected without following it.
        fs::remove_file(&zones).unwrap();
        std::os::unix::fs::symlink("/tmp/zaook-should-not-be-written", &zones).unwrap();
        assert_eq!(
            apply_site(&ok, &site).unwrap_err().code(),
            "website_rate_limit_path"
        );
        assert_eq!(
            fs::read_link(&zones).unwrap(),
            PathBuf::from("/tmp/zaook-should-not-be-written")
        );
    }

    #[tokio::test]
    async fn rate_limit_update_failure_rolls_back_database_zones_and_conf() {
        let dir = temp_dir("rate-limit-db-rollback");
        let db = Db::open_async(dir.join("test.db")).await.unwrap();
        let ok = paths(&dir, 0, 0);
        let mut input = sample_input();
        input.settings = Some(Settings {
            rate_limit: RateLimit {
                enabled: true,
                requests_per_sec: 10,
                burst: 20,
            },
            ..Default::default()
        });
        let saved = create_site(&db, &ok, &validate_input(&input).unwrap())
            .await
            .unwrap();
        let zones = rate_limit_zones_path(&ok);
        let conf = ok.conf_dir.join("zaook-blog.conf");
        let original_zones = fs::read_to_string(&zones).unwrap();
        let original_conf = fs::read_to_string(&conf).unwrap();

        let bad_dir = temp_dir("rate-limit-bad-db");
        let mut bad = paths(&bad_dir, 1, 0);
        bad.conf_dir = ok.conf_dir.clone();
        let mut change = input.clone();
        change.settings = Some(Settings {
            rate_limit: RateLimit {
                enabled: true,
                requests_per_sec: 100,
                burst: 50,
            },
            ..Default::default()
        });
        db.with_conn(move |c| {
            save_site(c, &bad, saved.id, |_| Ok(validate_input(&change).unwrap()))
        })
        .await
        .unwrap_err();
        let reloaded = get_site(&db, saved.id).await.unwrap().unwrap();
        assert_eq!(reloaded.settings.rate_limit.requests_per_sec, 10);
        assert_eq!(reloaded.settings.rate_limit.burst, 20);
        assert_eq!(fs::read_to_string(&zones).unwrap(), original_zones);
        assert_eq!(fs::read_to_string(&conf).unwrap(), original_conf);
    }

    #[tokio::test]
    async fn clear_site_logs_handler_audits_sizes_and_uses_manage_permission() {
        use axum::http::Method;
        use std::os::unix::fs::symlink;

        assert_eq!(
            crate::auth::route_access("/website/1/logs", &Method::GET),
            crate::auth::RouteAccess::Permission("website.read")
        );
        assert_eq!(
            crate::auth::route_access("/website/1/logs", &Method::DELETE),
            crate::auth::RouteAccess::Permission("website.manage")
        );
        let state = waf_test_state().await;
        let dir = temp_dir("clear-logs-handler");
        let site = Website {
            id: 0,
            name: "clear-blog".into(),
            domains: vec!["clear.example".into()],
            kind: "static".into(),
            root_dir: "/var/www/clear-blog".into(),
            upstream: String::new(),
            listen_port: 80,
            ssl_cert: String::new(),
            ssl_key: String::new(),
            enabled: true,
            settings: Settings::default(),
            created_at: now_unix(),
            updated_at: now_unix(),
        };
        let id = state
            .db
            .with_conn(move |c| upsert_website(c, &site))
            .await
            .unwrap();
        let access_text = "127.0.0.1 - - [t] \"GET / HTTP/1.1\" 200 32 \"-\" \"curl\"\n";
        let error_text = "error\n";
        fs::write(dir.join(format!("zaook-{id}-access.log")), access_text).unwrap();
        fs::write(dir.join(format!("zaook-{id}-error.log")), error_text).unwrap();
        let access = FileAccess {
            state: state.clone(),
            user_id: 1,
            actor: "admin".into(),
            role: "admin".into(),
            ip: "127.0.0.1".into(),
        };
        let reply = clear_site_logs_at(access, id, &dir).await.unwrap();
        assert_eq!(
            reply.0.data,
            logs::Cleared {
                access_bytes: access_text.len() as u64,
                error_bytes: error_text.len() as u64,
            }
        );
        assert_eq!(
            fs::read(dir.join(format!("zaook-{id}-access.log"))).unwrap(),
            b""
        );
        let (rows, total) = state
            .db
            .list_audit(1, 10, Some("website.logs.clear".into()))
            .await
            .unwrap();
        assert_eq!(total, 1);
        let row = &rows[0];
        assert_eq!(row.action, "website.logs.clear");
        assert_eq!(row.result, "success");
        assert_eq!(row.target, format!("clear-blog/{id}"));
        let detail: Value = serde_json::from_str(&row.detail).unwrap();
        assert_eq!(detail["access_bytes"], access_text.len() as u64);
        assert_eq!(detail["error_bytes"], error_text.len() as u64);

        let error_path = dir.join(format!("zaook-{id}-error.log"));
        fs::remove_file(&error_path).unwrap();
        symlink("/tmp/zaook-clear-should-not-follow", &error_path).unwrap();
        let access = FileAccess {
            state: state.clone(),
            user_id: 1,
            actor: "admin".into(),
            role: "admin".into(),
            ip: "127.0.0.1".into(),
        };
        assert_eq!(
            clear_site_logs_at(access, id, &dir)
                .await
                .unwrap_err()
                .code(),
            "website_log_path"
        );
        let (rows, _) = state
            .db
            .list_audit(1, 10, Some("website.logs.clear".into()))
            .await
            .unwrap();
        assert_eq!(rows[0].result, "failure");
        assert!(rows[0].detail.contains("website_log_path"));
        fs::remove_dir_all(dir).unwrap();
    }
}
