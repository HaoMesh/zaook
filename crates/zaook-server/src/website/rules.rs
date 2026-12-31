use std::{
    collections::HashSet,
    fmt::Write,
    path::{Path, PathBuf},
};

use super::{AppError, Website, WebsitePaths, invalid, valid_domain, valid_upstream};
use serde::{Deserialize, Serialize};

pub(super) const TEMPLATES: [(&str, &str); 6] = [
    ("WordPress", "try_files $uri $uri/ /index.php?$args;"),
    (
        "Halo",
        r"rewrite ^/archives/([^/]+)\.html$ /archives/$1 permanent;
rewrite ^/categories/([^/]+)\.html$ /categories/$1 permanent;",
    ),
    (
        "Typecho",
        "try_files $uri $uri/ /index.php$uri$is_args$args;",
    ),
    ("ThinkPHP", "try_files $uri $uri/ /index.php?s=$uri&$args;"),
    ("Laravel", "try_files $uri $uri/ /index.php?$query_string;"),
    ("SPA", "try_files $uri $uri/ /index.html;"),
];

/// Managed application runtime settings (stored in `settings.app`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct App {
    pub runtime: String,
    pub command: String,
    pub port: u16,
    pub env: String,
    pub auto_restart: bool,
}

impl Default for App {
    fn default() -> Self {
        Self {
            runtime: String::new(),
            command: String::new(),
            port: 0,
            env: String::new(),
            auto_restart: true,
        }
    }
}

impl App {
    /// Validate and normalize application settings for runtime site kinds.
    pub(super) fn validate(&mut self, listen_port: u16) -> Result<(), AppError> {
        self.runtime = self.runtime.trim().to_string();
        if !self.runtime.is_empty()
            && (self.runtime.len() > 128
                || !self
                    .runtime
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_./+-".contains(&b)))
        {
            return Err(invalid(
                "website_app_runtime",
                "运行时标识最多 128 字节，仅允许字母、数字及 _./+- 字符",
            ));
        }
        self.command = self.command.trim().to_string();
        if self.command.is_empty()
            || self.command.len() > 1024
            || self.command.chars().any(char::is_control)
            || self.command.starts_with('#')
        {
            return Err(invalid(
                "website_app_command",
                "应用启动命令不能为空、不能超过 1024 字节，且不得包含换行、控制字符或以 # 开头",
            ));
        }
        if self.port == 0 || self.port == listen_port {
            return Err(invalid(
                "website_app_port",
                "应用内部端口需在 1-65535 之间且不能与站点监听端口相同",
            ));
        }
        if self.env.len() > 4096 {
            return Err(invalid("website_app_env", "环境变量最多 4096 字节"));
        }
        let mut count = 0usize;
        for raw in self.env.split('\n') {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if line.trim().is_empty() {
                continue;
            }
            count += 1;
            if count > 64 {
                return Err(invalid("website_app_env", "环境变量最多 64 行"));
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(invalid(
                    "website_app_env",
                    "环境变量每行须为 KEY=VALUE 形式",
                ));
            };
            let bytes = key.as_bytes();
            let key_ok = bytes
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                && bytes[1..]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'_');
            if !key_ok || value.chars().any(char::is_control) {
                return Err(invalid(
                    "website_app_env",
                    "环境变量名需匹配 [A-Za-z_][A-Za-z0-9_]*，值不得包含控制字符",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Proxy {
    pub path: String,
    pub target: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub websocket: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Redirect {
    pub path: String,
    pub target: String,
    pub code: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Hotlink {
    pub enabled: bool,
    pub suffixes: Vec<String>,
    pub referers: Vec<String>,
    pub allow_empty: bool,
    pub code: u16,
}

impl Default for Hotlink {
    fn default() -> Self {
        Self {
            enabled: false,
            suffixes: ["jpg", "jpeg", "png", "gif", "webp"]
                .map(String::from)
                .into(),
            referers: Vec::new(),
            allow_empty: true,
            code: 403,
        }
    }
}

/// Whole-site HTTP Basic Auth settings; only `password_hash` is ever persisted.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Auth {
    pub enabled: bool,
    pub username: String,
    pub password_hash: String,
    /// Write-only form field: consumed by `validate_input`, never serialized.
    #[serde(default, skip_serializing)]
    pub password: String,
}

/// Whole-site IP allow/deny rules (`settings.access`), rendered as Nginx
/// server-level `allow`/`deny` directives.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Access {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

/// Structured per-site request rate limiting (Nginx `limit_req_zone` + `limit_req`).
/// The global zone definition is maintained by the website module.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RateLimit {
    pub enabled: bool,
    pub requests_per_sec: u16,
    pub burst: u16,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            enabled: false,
            requests_per_sec: 10,
            burst: 20,
        }
    }
}

impl RateLimit {
    pub(super) fn validate(&mut self) -> Result<(), AppError> {
        if !self.enabled {
            *self = Self::default();
            return Ok(());
        }
        if !(1..=1000).contains(&self.requests_per_sec) {
            return Err(invalid(
                "website_rate_limit",
                "请求速率限制需在 1-1000 r/s 之间",
            ));
        }
        if self.burst > 1000 {
            return Err(invalid(
                "website_rate_limit",
                "突发容量（burst）需在 0-1000 之间",
            ));
        }
        Ok(())
    }
}

/// Nginx `limit_req_zone` name for a validated site name (`[a-z0-9-]`).
pub(super) fn zone_name(site_name: &str) -> String {
    format!("zaook_rl_{}", site_name.replace('-', "_"))
}

/// Render the server-level `limit_req` directives when both site and rate limit are enabled.
pub(super) fn render_rate_limit(out: &mut String, site: &Website) {
    if !site.enabled || !site.settings.rate_limit.enabled {
        return;
    }
    let limit = &site.settings.rate_limit;
    writeln!(
        out,
        "    limit_req zone={} burst={} nodelay;",
        zone_name(&site.name),
        limit.burst
    )
    .unwrap();
    out.push_str("    limit_req_status 429;\n");
}

/// Built-in lightweight WAF baseline; rendered as fixed Nginx rules without
/// any user-supplied pattern injection.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Waf {
    pub enabled: bool,
    /// `normal` or `strict`.
    pub level: String,
    pub block_scanners: bool,
    /// Block common AI scraper / training crawler User-Agents with 403.
    pub block_ai_bots: bool,
    /// Maximum query string length; 0 disables the check.
    pub max_query_len: u16,
    /// `large_client_header_buffers 4 <N>k`; 0 keeps the Nginx default.
    pub max_header_kb: u16,
}

impl Default for Waf {
    fn default() -> Self {
        Self {
            enabled: false,
            level: "normal".into(),
            block_scanners: false,
            block_ai_bots: false,
            max_query_len: 0,
            max_header_kb: 0,
        }
    }
}

impl Waf {
    pub(super) fn validate(&mut self) -> Result<(), AppError> {
        self.level = self.level.trim().to_string();
        if !matches!(self.level.as_str(), "normal" | "strict") {
            return Err(invalid(
                "website_waf_level",
                "WAF 级别仅支持 normal 或 strict",
            ));
        }
        if self.max_query_len != 0 && !(64..=8192).contains(&self.max_query_len) {
            return Err(invalid(
                "website_waf_query_len",
                "查询串长度上限需为 0（不限制）或 64-8192",
            ));
        }
        if self.max_header_kb != 0 && !(4..=64).contains(&self.max_header_kb) {
            return Err(invalid(
                "website_waf_header_kb",
                "请求头缓冲区需为 0（不额外设置）或 4-64 KiB",
            ));
        }
        Ok(())
    }
}

/// First fixed WAF rule hit for a local preview request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WafHit {
    pub status: u16,
    pub rule: &'static str,
}

/// Evaluate the exact fixed rules rendered by `render_protection`, in Nginx
/// `if` order, returning the first hit. Matching is ASCII case-insensitive;
/// no real HTTP request is made and no user-supplied pattern is compiled.
pub fn evaluate_waf(
    waf: &Waf,
    method: &str,
    uri: &str,
    query: &str,
    user_agent: &str,
) -> Option<WafHit> {
    if !waf.enabled {
        return None;
    }
    // Nginx matches `$request_uri`, which contains both path and query string.
    let uri_lower = uri.to_ascii_lowercase();
    let query_lower = query.to_ascii_lowercase();
    const TRAVERSAL: [&str; 5] = ["..", ".%2e", "%2e%2e", "/etc/passwd", "/proc/self"];
    if TRAVERSAL
        .iter()
        .any(|pattern| uri_lower.contains(pattern) || query_lower.contains(pattern))
    {
        return Some(WafHit {
            status: 403,
            rule: "path_traversal",
        });
    }
    const INJECTION: [&str; 10] = [
        "union select",
        "union+select",
        "unionselect",
        "sleep(",
        "benchmark(",
        "<script",
        "javascript:",
        "into outfile",
        "into+outfile",
        "intooutfile",
    ];
    if INJECTION
        .iter()
        .any(|pattern| query_lower.contains(pattern))
    {
        return Some(WafHit {
            status: 403,
            rule: "injection",
        });
    }
    // Virtual patches for high-signal exploit patterns (Log4Shell,
    // Spring4Shell, PHP filter chains, cloud metadata SSRF, secrets probing).
    const VIRTUAL_PATCH: [&str; 8] = [
        "${jndi:",
        "%24%7bjndi:",
        "class.module.classloader",
        "php://filter",
        "php://input",
        "169.254.169.254",
        "/.git/config",
        "/.env",
    ];
    if VIRTUAL_PATCH
        .iter()
        .any(|pattern| uri_lower.contains(pattern) || query_lower.contains(pattern))
    {
        return Some(WafHit {
            status: 403,
            rule: "virtual_patch",
        });
    }
    if waf.level == "strict"
        && !["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"]
            .iter()
            .any(|allowed| method.eq_ignore_ascii_case(allowed))
    {
        return Some(WafHit {
            status: 405,
            rule: "method_not_allowed",
        });
    }
    if waf.block_scanners {
        let agent = user_agent.to_ascii_lowercase();
        const SCANNERS: [&str; 10] = [
            "sqlmap",
            "nikto",
            "masscan",
            "acunetix",
            "nessus",
            "nmap",
            "wpscan",
            "dirbuster",
            "gobuster",
            "hydra",
        ];
        if SCANNERS.iter().any(|name| agent.contains(name)) {
            return Some(WafHit {
                status: 403,
                rule: "scanner",
            });
        }
    }
    if waf.block_ai_bots {
        let agent = user_agent.to_ascii_lowercase();
        const AI_BOTS: [&str; 12] = [
            "gptbot",
            "claudebot",
            "anthropic-ai",
            "bytespider",
            "ccbot",
            "amazonbot",
            "meta-externalagent",
            "google-extended",
            "perplexitybot",
            "diffbot",
            "oai-searchbot",
            "applebot-extended",
        ];
        if AI_BOTS.iter().any(|name| agent.contains(name)) {
            return Some(WafHit {
                status: 403,
                rule: "ai_bot",
            });
        }
    }
    if waf.max_query_len > 0 && query.len() > usize::from(waf.max_query_len) {
        return Some(WafHit {
            status: 414,
            rule: "query_too_long",
        });
    }
    None
}

/// Standard security response headers; switches only apply while enabled.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SecHeaders {
    pub enabled: bool,
    pub nosniff: bool,
    pub frame: bool,
    pub referrer: bool,
    pub permissions: bool,
    pub csp: bool,
}

impl Default for SecHeaders {
    fn default() -> Self {
        Self {
            enabled: false,
            nosniff: true,
            frame: true,
            referrer: true,
            permissions: true,
            csp: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub template: String,
    pub rewrite: String,
    pub php_fpm: String,
    pub proxies: Vec<Proxy>,
    pub redirects: Vec<Redirect>,
    pub hotlink: Hotlink,
    pub access_log: bool,
    pub error_log: bool,
    pub extra: String,
    /// `gzip on` preset for this site's text/json/js assets.
    #[serde(default)]
    pub gzip: bool,
    /// Cache static assets for N days (0 disables the expires location).
    #[serde(default)]
    pub cache_days: u16,
    /// `client_max_body_size` in MiB (0 keeps the 64m default).
    #[serde(default)]
    pub client_max_body_mb: u32,
    /// Directory listing for local static/PHP sites.
    #[serde(default)]
    pub autoindex: bool,
    /// Space-separated default documents; empty uses the kind default.
    #[serde(default)]
    pub index_files: String,
    /// Enable HTTP/2 (`http2 on;`) when TLS is configured.
    #[serde(default)]
    pub http2: bool,
    /// Redirect HTTP port 80 requests to HTTPS with 301 when TLS is configured.
    #[serde(default)]
    pub force_https: bool,
    /// Send Strict-Transport-Security header when TLS is configured.
    #[serde(default)]
    pub hsts: bool,
    #[serde(default)]
    pub app: App,
    #[serde(default)]
    pub auth: Auth,
    /// Structured IP allow/deny access rules; empty means no directives.
    #[serde(default)]
    pub access: Access,
    /// Built-in WAF baseline.
    #[serde(default)]
    pub waf: Waf,
    /// Security response headers.
    #[serde(default)]
    pub security_headers: SecHeaders,
    /// Structured per-site request rate limiting.
    #[serde(default)]
    pub rate_limit: RateLimit,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            template: String::new(),
            rewrite: String::new(),
            php_fpm: String::new(),
            proxies: Vec::new(),
            redirects: Vec::new(),
            hotlink: Hotlink::default(),
            access_log: true,
            error_log: true,
            extra: String::new(),
            gzip: false,
            cache_days: 0,
            client_max_body_mb: 0,
            autoindex: false,
            index_files: String::new(),
            http2: false,
            force_https: false,
            hsts: false,
            app: App::default(),
            auth: Auth::default(),
            access: Access::default(),
            waf: Waf::default(),
            security_headers: SecHeaders::default(),
            rate_limit: RateLimit::default(),
        }
    }
}

/// PHP-FPM upstream: `host:port` or `unix:/absolute/path.sock`.
pub fn valid_php_fpm(value: &str) -> bool {
    if valid_upstream(value) {
        return true;
    }
    let Some(path) = value.strip_prefix("unix:") else {
        return false;
    };
    path.starts_with('/')
        && path.ends_with(".sock")
        && path.len() <= 200
        && !path.contains("..")
        && !path.contains("//")
        && !path.chars().any(|c| c.is_control() || c.is_whitespace())
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-~".contains(&b))
}

fn safe_path(s: &str) -> bool {
    s.starts_with('/')
        && s.len() <= 1024
        && !s.contains("//")
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-~".contains(&b))
}

fn authority(s: &str) -> bool {
    !s.contains('*')
        && (valid_domain(s)
            || valid_upstream(s)
            || s.strip_prefix('[')
                .and_then(|v| v.strip_suffix(']'))
                .is_some_and(|v| v.parse::<std::net::Ipv6Addr>().is_ok()))
}

fn valid_url(url: &str, redirect: bool) -> bool {
    let path = if let Some(tail) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    {
        let end = tail.find(['/', '?', '$']).unwrap_or(tail.len());
        if !authority(&tail[..end]) {
            return false;
        }
        &tail[end..]
    } else if redirect && url.starts_with('/') {
        url
    } else {
        return false;
    };
    if !redirect {
        return path.is_empty() || safe_path(path);
    }
    let path = path
        .strip_suffix("$request_uri")
        .or_else(|| path.strip_suffix("$is_args$args"))
        .unwrap_or(path);
    let (base, query) = path.split_once('?').unwrap_or((path, ""));
    (base.is_empty() || safe_path(base))
        && query.len() <= 1024
        && query
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-~=&+".contains(&b))
}

// Only one complete directive per line. In particular, never allow include, log
// paths, a nested context, or an escaped delimiter to escape this site's block.
fn directives(raw: &str, rewrite: bool) -> Result<(), AppError> {
    if raw.len() > 16 * 1024 {
        return Err(invalid("website_directive_size", "配置片段最多 16 KiB"));
    }
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(body) = line.strip_suffix(';') else {
            return Err(invalid("website_directive", "每行一条指令，末尾需加分号"));
        };
        let name = body.split_ascii_whitespace().next().unwrap_or("");
        let allowed = if rewrite {
            matches!(name, "try_files" | "rewrite" | "return")
        } else {
            matches!(
                name,
                "add_header"
                    | "client_max_body_size"
                    | "index"
                    | "charset"
                    | "expires"
                    | "limit_rate"
                    | "limit_rate_after"
                    | "server_tokens"
                    | "gzip"
                    | "keepalive_timeout"
                    | "proxy_read_timeout"
                    | "proxy_connect_timeout"
            )
        };
        if !allowed
            || body.contains([';', '{', '}', '#'])
            || body.contains("..")
            || body.to_ascii_lowercase().contains("%2e")
            || body.replace(r"\.", "").contains('\\')
            || body.chars().any(char::is_control)
        {
            return Err(invalid(
                "website_directive",
                "配置包含不支持的指令、路径或分隔符",
            ));
        }
    }
    Ok(())
}

const ACCESS_RULE_ERROR: &str =
    "IP 访问规则仅支持 IPv4、IPv6 或 CIDR（IPv4 前缀 ≤32，IPv6 ≤128），每类最多 64 条";

/// Parse each entry into a canonical `<ip>/<prefix>` string, dedup and sort.
fn normalize_access(list: &mut Vec<String>) -> Result<(), AppError> {
    let err = || invalid("website_access_rule", ACCESS_RULE_ERROR);
    if list.len() > 64 {
        return Err(err());
    }
    let mut normalized = Vec::with_capacity(list.len());
    for raw in list.iter() {
        if raw.is_empty()
            || raw.len() > 64
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:/".contains(&b))
        {
            return Err(err());
        }
        let mut parts = raw.split('/');
        let ip = parts
            .next()
            .unwrap()
            .parse::<std::net::IpAddr>()
            .map_err(|_| err())?;
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let prefix = match parts.next() {
            None => max,
            Some(text)
                if parts.next().is_none()
                    && !text.is_empty()
                    && text.bytes().all(|b| b.is_ascii_digit()) =>
            {
                let value = text.parse::<u8>().map_err(|_| err())?;
                if value > max {
                    return Err(err());
                }
                value
            }
            _ => return Err(err()),
        };
        normalized.push(format!("{ip}/{prefix}"));
    }
    normalized.sort();
    normalized.dedup();
    *list = normalized;
    Ok(())
}

impl Settings {
    pub(super) fn validate(&mut self) -> Result<(), AppError> {
        match self.template.as_str() {
            "" if self.rewrite.trim().is_empty() => self.rewrite.clear(),
            "" | "custom" => {
                self.template = "custom".into();
                directives(&self.rewrite, true)?;
            }
            template => {
                let (_, code) = TEMPLATES
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(template))
                    .ok_or_else(|| invalid("website_template", "未知伪静态模板"))?;
                self.rewrite = (*code).into();
            }
        }
        directives(&self.extra, false)?;
        if self.cache_days > 365 {
            return Err(invalid("website_cache_days", "静态缓存天数需在 0-365 之间"));
        }
        if self.client_max_body_mb > 4096 {
            return Err(invalid(
                "website_body_limit",
                "上传大小限制需在 0-4096 MB 之间",
            ));
        }
        self.index_files = self.index_files.trim().to_string();
        if !self.index_files.is_empty() {
            let entries: Vec<&str> = self.index_files.split_ascii_whitespace().collect();
            if entries.len() > 8
                || entries.iter().any(|name| {
                    name.is_empty()
                        || name.len() > 64
                        || *name == ".."
                        || !name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
            {
                return Err(invalid(
                    "website_index_files",
                    "默认文档最多 8 个，每个仅允许字母、数字及 . _ - 字符",
                ));
            }
            self.index_files = entries.join(" ");
        }
        if !self.php_fpm.is_empty() && !valid_php_fpm(&self.php_fpm) {
            return Err(invalid(
                "website_fpm",
                "PHP-FPM 地址需为 host:port 或 unix:/绝对路径.sock",
            ));
        }
        if self.proxies.len() > 64 || self.redirects.len() > 64 {
            return Err(invalid("website_rule_count", "代理、重定向各最多 64 条"));
        }
        let mut paths = HashSet::new();
        for p in &self.proxies {
            if !safe_path(&p.path)
                || !paths.insert(&p.path)
                || !valid_url(&p.target, false)
                || !(matches!(p.host.as_str(), "" | "$host" | "$proxy_host" | "$http_host")
                    || authority(&p.host))
            {
                return Err(invalid(
                    "website_proxy",
                    "代理路径须唯一且以 / 开头，目标须为 HTTP(S) 地址，Host 须为有效主机名",
                ));
            }
        }
        paths.clear();
        for r in &self.redirects {
            if !safe_path(&r.path)
                || !paths.insert(&r.path)
                || !valid_url(&r.target, true)
                || !matches!(r.code, 301 | 302)
            {
                return Err(invalid(
                    "website_redirect",
                    "重定向路径须唯一，目标须为站内路径或 HTTP(S) 地址，状态码限 301/302",
                ));
            }
        }
        let h = &self.hotlink;
        if !matches!(h.code, 403 | 404)
            || (h.enabled && h.suffixes.is_empty())
            || h.suffixes.len() > 64
            || h.referers.len() > 64
            || h.suffixes.iter().any(|s| {
                s.is_empty() || s.len() > 16 || !s.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            || h.referers.iter().any(|s| {
                !valid_domain(s) || matches!(s.as_str(), "none" | "blocked" | "server_names")
            })
        {
            return Err(invalid(
                "website_hotlink",
                "请检查资源后缀、Referer 域名和拦截码（403/404）",
            ));
        }
        normalize_access(&mut self.access.allow)?;
        normalize_access(&mut self.access.deny)?;
        if self.waf.enabled {
            self.waf.validate()?;
        } else {
            self.waf = Waf::default();
        }
        if !self.security_headers.enabled {
            self.security_headers = SecHeaders::default();
        }
        self.rate_limit.validate()?;
        Ok(())
    }
}

fn proxy(out: &mut String, target: &str, host: &str, websocket: bool) {
    let host = if host.is_empty() { "$host" } else { host };
    writeln!(out, "        proxy_pass {target};\n        proxy_http_version 1.1;\n        proxy_set_header Host {host};").unwrap();
    out.push_str("        proxy_set_header X-Real-IP $remote_addr;\n        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n        proxy_set_header X-Forwarded-Proto $scheme;\n");
    if target.starts_with("https://") {
        out.push_str("        proxy_ssl_server_name on;\n");
    }
    if websocket {
        out.push_str("        proxy_set_header Upgrade $http_upgrade;\n        proxy_set_header Connection \"upgrade\";\n");
    }
    out.push_str("        proxy_read_timeout 60s;\n");
}

fn snippet(out: &mut String, code: &str, indent: &str) {
    for line in code.lines().map(str::trim).filter(|s| !s.is_empty()) {
        writeln!(out, "{indent}{line}").unwrap();
    }
}

/// Built-in WAF baseline and security response headers. All rules are fixed
/// strings; no user input is interpolated except validated numeric limits.
fn render_protection(out: &mut String, waf: &Waf, headers: &SecHeaders) {
    if waf.enabled {
        out.push_str("    server_tokens off;\n");
        out.push_str("    if ($request_uri ~* \"(\\.\\./|\\.%2e|%2e%2e|/etc/passwd|/proc/self)\") { return 403; }\n");
        out.push_str("    if ($query_string ~* \"(union[\\+]?select|sleep\\(|benchmark\\(|<script|javascript:|into[\\+]?outfile)\") { return 403; }\n");
        out.push_str("    if ($request_uri ~* \"(\\$\\{jndi:|%24%7bjndi:|class\\.module\\.classloader|php://filter|php://input|169\\.254\\.169\\.254|/\\.git/config|/\\.env)\") { return 403; }\n");
        if waf.level == "strict" {
            out.push_str("    if ($request_method !~ ^(GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)$) { return 405; }\n");
        }
        if waf.block_scanners {
            out.push_str("    if ($http_user_agent ~* \"(sqlmap|nikto|masscan|acunetix|nessus|nmap|wpscan|dirbuster|gobuster|hydra)\") { return 403; }\n");
        }
        if waf.block_ai_bots {
            out.push_str("    if ($http_user_agent ~* \"(gptbot|claudebot|anthropic-ai|bytespider|ccbot|amazonbot|meta-externalagent|google-extended|perplexitybot|diffbot|oai-searchbot|applebot-extended)\") { return 403; }\n");
        }
        if waf.max_query_len > 0 {
            writeln!(
                out,
                "    if ($query_string ~ \".{{{}}}\") {{ return 414; }}",
                waf.max_query_len
            )
            .unwrap();
        }
        if waf.max_header_kb > 0 {
            writeln!(
                out,
                "    large_client_header_buffers 4 {}k;",
                waf.max_header_kb
            )
            .unwrap();
        }
    }
    if headers.enabled {
        if headers.nosniff {
            out.push_str("    add_header X-Content-Type-Options \"nosniff\" always;\n");
        }
        if headers.frame {
            out.push_str("    add_header X-Frame-Options \"SAMEORIGIN\" always;\n");
        }
        if headers.referrer {
            out.push_str(
                "    add_header Referrer-Policy \"strict-origin-when-cross-origin\" always;\n",
            );
        }
        if headers.permissions {
            out.push_str(
                "    add_header Permissions-Policy \"camera=(), microphone=(), geolocation=()\" always;\n",
            );
        }
        if headers.csp {
            out.push_str("    add_header Content-Security-Policy \"default-src 'self' 'unsafe-inline' 'unsafe-eval' data: https:;\" always;\n");
        }
    }
}

/// htpasswd directory used when rendering via the public `render_config` API.
pub(super) fn htpasswd_dir() -> PathBuf {
    WebsitePaths::from_env().htpasswd_dir
}

pub(super) fn render(out: &mut String, site: &Website, htpasswd_dir: &Path) {
    let s = &site.settings;
    if s.auth.enabled {
        let file = htpasswd_dir.join(format!("{}.htpasswd", site.name));
        out.push_str("    auth_basic \"zaook protected\";\n");
        writeln!(out, "    auth_basic_user_file {};", file.display()).unwrap();
    }
    if !s.access.deny.is_empty() || !s.access.allow.is_empty() {
        for cidr in &s.access.deny {
            writeln!(out, "    deny {cidr};").unwrap();
        }
        for cidr in &s.access.allow {
            writeln!(out, "    allow {cidr};").unwrap();
        }
        if !s.access.allow.is_empty() {
            out.push_str("    deny all;\n");
        } else {
            out.push_str("    allow all;\n");
        }
    }
    render_protection(out, &s.waf, &s.security_headers);
    render_rate_limit(out, site);
    if s.access_log {
        writeln!(
            out,
            "    access_log /var/log/nginx/zaook-{}-access.log combined;",
            site.id
        )
        .unwrap();
    } else {
        out.push_str("    access_log off;\n");
    }
    if s.error_log {
        writeln!(
            out,
            "    error_log /var/log/nginx/zaook-{}-error.log warn;",
            site.id
        )
        .unwrap();
    } else {
        out.push_str("    error_log /dev/null emerg;\n");
    }
    let has = |name| {
        s.extra
            .lines()
            .any(|l| l.split_ascii_whitespace().next() == Some(name))
    };
    if s.client_max_body_mb > 0 {
        writeln!(out, "    client_max_body_size {}m;", s.client_max_body_mb).unwrap();
    } else if !has("client_max_body_size") {
        out.push_str("    client_max_body_size 64m;\n");
    }
    if s.gzip {
        out.push_str(
            "    gzip on;\n    gzip_vary on;\n    gzip_comp_level 5;\n    gzip_min_length 1024;\n    gzip_types text/plain text/css text/xml application/json application/javascript application/xml image/svg+xml;\n",
        );
    }
    snippet(out, &s.extra, "    ");

    let h = &s.hotlink;
    if h.enabled {
        out.push_str("    valid_referers server_names");
        if h.allow_empty {
            out.push_str(" none");
        }
        for host in &h.referers {
            write!(out, " {host}").unwrap();
        }
        // Server-level guard also runs for proxy locations; a regex location
        // would steal requests from the normal content handler.
        out.push_str(";\n    set $zaook_block $invalid_referer;\n");
        writeln!(out,"    if ($uri !~* \\.({})$) {{ set $zaook_block 0; }}\n    if ($zaook_block) {{ return {}; }}", h.suffixes.join("|"),h.code).unwrap();
    }
    for r in &s.redirects {
        writeln!(
            out,
            "    location = {} {{ return {} {}; }}",
            r.path, r.code, r.target
        )
        .unwrap();
    }
    for p in &s.proxies {
        if p.path != "/" {
            writeln!(out, "    location ^~ {} {{", p.path).unwrap();
            proxy(out, &p.target, &p.host, p.websocket);
            out.push_str("    }\n");
        }
    }
    let root_proxy = s.proxies.iter().find(|p| p.path == "/");
    let is_php = site.kind == "php";
    let local = (site.kind == "static" || is_php) && root_proxy.is_none();
    if local {
        writeln!(out, "    root {};", site.root_dir).unwrap();
        if s.autoindex {
            out.push_str("    autoindex on;\n");
        }
        if !has("index") {
            if s.index_files.is_empty() {
                out.push_str(if is_php {
                    "    index index.php index.html index.htm;\n"
                } else {
                    "    index index.html index.htm;\n"
                });
            } else {
                writeln!(out, "    index {};", s.index_files).unwrap();
            }
        }
        if s.cache_days > 0 {
            writeln!(
                out,
                "    location ~* \\.(?:css|js|mjs|png|jpg|jpeg|gif|ico|svg|webp|avif|woff2?|ttf|eot)$ {{\n        try_files $uri =404;\n        expires {}d;\n        access_log off;\n    }}",
                s.cache_days
            )
            .unwrap();
        }
        if is_php && !s.php_fpm.is_empty() {
            writeln!(out,"    location ~ \\.php(/|$) {{\n        fastcgi_split_path_info ^(.+?\\.php)(/.*)$;\n        set $zaook_info $fastcgi_path_info;\n        try_files $fastcgi_script_name =404;\n        include fastcgi_params;\n        fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;\n        fastcgi_param PATH_INFO $zaook_info;\n        fastcgi_pass {};\n    }}",s.php_fpm).unwrap();
        } else if !is_php && !s.rewrite.is_empty() {
            out.push_str("    location ~* \\.php(/|$) { return 404; }\n");
        }
    }
    out.push_str("    location / {\n");
    snippet(out, &s.rewrite, "        ");
    if let Some(p) = root_proxy {
        proxy(out, &p.target, &p.host, p.websocket);
    } else if super::app::is_runtime_kind(&site.kind) {
        proxy(out, &format!("http://127.0.0.1:{}", s.app.port), "", true);
    } else if !local {
        proxy(out, &format!("http://{}", site.upstream), "", false);
    } else if s.rewrite.is_empty() {
        out.push_str("        try_files $uri $uri/ =404;\n");
    }
    out.push_str("    }\n");
}
#[cfg(test)]
mod tests {
    use super::*;

    fn active_waf() -> Waf {
        Waf {
            enabled: true,
            level: "strict".into(),
            block_scanners: true,
            block_ai_bots: true,
            max_query_len: 64,
            max_header_kb: 0,
        }
    }

    fn hit(status: u16, rule: &'static str) -> Option<WafHit> {
        Some(WafHit { status, rule })
    }

    #[test]
    fn disabled_waf_always_allows_every_probe() {
        let waf = Waf::default();
        for (method, uri, query, ua) in [
            (
                "PROPFIND",
                "/../etc/passwd",
                "union+select sleep(1)",
                "sqlmap/1.7",
            ),
            (
                "GET",
                "/proc/self/environ",
                "<script>alert(1)</script>",
                "Nikto",
            ),
            ("GET", "/", &"a".repeat(4096), "Hydra"),
        ] {
            assert_eq!(evaluate_waf(&waf, method, uri, query, ua), None);
        }
    }

    #[test]
    fn path_traversal_and_injection_patterns_match_case_insensitively() {
        let waf = Waf {
            enabled: true,
            ..Default::default()
        };
        for uri in [
            "/../etc/shadow",
            "/a/.%2e/b",
            "/%2e%2e/config",
            "/ETC/PASSWD",
            "/proc/self/fd",
        ] {
            assert_eq!(
                evaluate_waf(&waf, "GET", uri, "", ""),
                hit(403, "path_traversal")
            );
        }
        for query in [
            "q=union select 1,2",
            "q=UNION+SELECT+1",
            "q=unionselect1",
            "q=sleep(5)",
            "q=BENCHMARK(1000000,MD5(1))",
            "q=<script>alert(1)</script>",
            "q=javascript:alert(1)",
            "q=into outfile '/tmp/x'",
            "q=INTO+OUTFILE+'/tmp/x'",
        ] {
            assert_eq!(
                evaluate_waf(&waf, "GET", "/", query, ""),
                hit(403, "injection")
            );
        }
        for probe in [
            "/?x=${jndi:ldap://evil/a}",
            "/?x=%24%7Bjndi:ldap://evil/a}",
            "/?class.module.classLoader=foo",
            "/?q=php://filter/convert.base64-encode/resource=index",
            "/.env",
            "/.git/config",
            "/?url=http://169.254.169.254/latest/meta-data/",
        ] {
            let (uri, query) = probe.split_once('?').unwrap_or((probe, ""));
            assert_eq!(
                evaluate_waf(&waf, "GET", uri, query, ""),
                hit(403, "virtual_patch"),
                "probe {probe}"
            );
        }
        assert_eq!(
            evaluate_waf(&waf, "GET", "/blog/post?a=1", "q=hello", "Mozilla/5.0"),
            None
        );
    }

    #[test]
    fn strict_method_scanner_and_query_length_rules_match() {
        let mut waf = active_waf();
        for method in ["GET", "head", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
            assert_eq!(evaluate_waf(&waf, method, "/", "", ""), None);
        }
        assert_eq!(
            evaluate_waf(&waf, "PROPFIND", "/", "", ""),
            hit(405, "method_not_allowed")
        );
        waf.level = "normal".into();
        assert_eq!(evaluate_waf(&waf, "PROPFIND", "/", "", ""), None);
        waf.level = "strict".into();

        for agent in [
            "sqlmap/1.7#stable",
            "NIKTO/2.1.6",
            "masscan",
            "Acunetix",
            "Nessus",
            "Nmap Scripting Engine",
            "WPScan v3",
            "dirbuster",
            "gobuster",
            "hydra",
        ] {
            assert_eq!(
                evaluate_waf(&waf, "GET", "/", "", agent),
                hit(403, "scanner")
            );
        }
        assert_eq!(evaluate_waf(&waf, "GET", "/", "", "curl/8.0"), None);
        waf.block_scanners = false;
        assert_eq!(evaluate_waf(&waf, "GET", "/", "", "sqlmap"), None);
        waf.block_scanners = true;

        for bot in [
            "GPTBot/1.2",
            "ClaudeBot/1.0",
            "Bytespider",
            "PerplexityBot/1.0",
            "CCBot/2.0",
        ] {
            assert_eq!(evaluate_waf(&waf, "GET", "/", "", bot), hit(403, "ai_bot"));
        }
        assert_eq!(evaluate_waf(&waf, "GET", "/", "", "Mozilla/5.0"), None);
        waf.block_ai_bots = false;
        assert_eq!(evaluate_waf(&waf, "GET", "/", "", "GPTBot/1.2"), None);
        waf.block_ai_bots = true;

        assert_eq!(evaluate_waf(&waf, "GET", "/", &"a".repeat(64), ""), None);
        assert_eq!(
            evaluate_waf(&waf, "GET", "/", &"a".repeat(65), ""),
            hit(414, "query_too_long")
        );
        waf.max_query_len = 0;
        assert_eq!(evaluate_waf(&waf, "GET", "/", &"a".repeat(4096), ""), None);
    }

    #[test]
    fn first_hit_follows_rendered_directive_order() {
        let waf = active_waf();
        assert_eq!(
            evaluate_waf(&waf, "PROPFIND", "/etc/passwd", "union select", "sqlmap"),
            hit(403, "path_traversal")
        );
        assert_eq!(
            evaluate_waf(&waf, "PROPFIND", "/", "sleep(1)", "sqlmap"),
            hit(403, "injection")
        );
        assert_eq!(
            evaluate_waf(&waf, "PROPFIND", "/", "", "sqlmap"),
            hit(405, "method_not_allowed")
        );
        assert_eq!(
            evaluate_waf(&waf, "GET", "/", &"a".repeat(65), "sqlmap"),
            hit(403, "scanner")
        );
    }

    #[test]
    fn evaluated_statuses_match_render_protection_directives() {
        let waf = active_waf();
        let mut out = String::new();
        render_protection(&mut out, &waf, &SecHeaders::default());
        let returns: Vec<&str> = out
            .lines()
            .filter_map(|line| line.split("return ").nth(1))
            .map(|rest| rest.split_whitespace().next().unwrap_or(""))
            .collect();
        assert_eq!(
            returns,
            ["403;", "403;", "403;", "405;", "403;", "403;", "414;"]
        );
        assert_eq!(
            evaluate_waf(&waf, "GET", "/../x", "", "").unwrap().status,
            403
        );
        assert_eq!(
            evaluate_waf(&waf, "GET", "/", "union select", "")
                .unwrap()
                .status,
            403
        );
        assert_eq!(
            evaluate_waf(&waf, "TRACE", "/", "", "").unwrap().status,
            405
        );
        assert_eq!(
            evaluate_waf(&waf, "GET", "/", "", "gobuster")
                .unwrap()
                .status,
            403
        );
        assert_eq!(
            evaluate_waf(&waf, "GET", "/", &"x".repeat(65), "")
                .unwrap()
                .status,
            414
        );
    }

    #[test]
    fn waf_validate_rejects_invalid_values() {
        let mut waf = Waf {
            level: " paranoid ".into(),
            ..Default::default()
        };
        assert_eq!(waf.validate().unwrap_err().code(), "website_waf_level");
        waf.level = "strict".into();
        waf.max_query_len = 32;
        assert_eq!(waf.validate().unwrap_err().code(), "website_waf_query_len");
        waf.max_query_len = 0;
        waf.max_header_kb = 128;
        assert_eq!(waf.validate().unwrap_err().code(), "website_waf_header_kb");
        waf.max_header_kb = 8;
        assert!(waf.validate().is_ok());
        assert_eq!(waf.level, "strict");
    }
}
