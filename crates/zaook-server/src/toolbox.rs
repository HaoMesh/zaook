//! 工具箱：网络检测（端口 / DNS / 路由追踪）、系统清理、Supervisor 进程管理与系统配置（Hosts / Swap）。
//!
//! 所有外部命令均使用固定可执行文件 + 参数数组执行，不经过 shell；主机名、
//! 域名、程序名与清理项均在入口严格校验。清理只作用于固定白名单目录与受控
//! 软件包命令，不会删除用户数据目录。检测与写操作同时写入审计日志和
//! `toolbox_runs` 历史表。

use std::{
    collections::BTreeSet,
    env, fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU16, Ordering},
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    net::{TcpStream, UdpSocket},
    process::Command,
    time::timeout,
};

use crate::{
    api::{ApiResponse, FileAccess, json_body},
    apps::apt,
    audit::sanitize_detail,
    auth::now_unix,
    db::Db,
    error::AppError,
};

const DEFAULT_TIMEOUT_SECS: u32 = 3;
const MAX_TIMEOUT_SECS: u32 = 10;
const MAX_TRACE_HOPS: u32 = 30;
const MAX_TRACE_WAIT_SECS: u32 = 5;
const TMP_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const LOG_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const COMMAND_TIMEOUT_SECS: u64 = 5;
const CLEANUP_COMMAND_TIMEOUT_SECS: u64 = 120;
const MAX_TEXT_CHARS: usize = 320;
const MAX_HOSTS_BYTES: usize = 64 * 1024;
const MIN_SWAP_MB: i64 = 128;
const MAX_SWAP_MB: i64 = 16384;

const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_CNAME: u16 = 5;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_AAAA: u16 = 28;

static DNS_QUERY_ID: AtomicU16 = AtomicU16::new(1);

pub(crate) fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/toolbox/network/port", post(network_port))
        .route("/toolbox/network/dns", post(network_dns))
        .route("/toolbox/network/trace", post(network_trace))
        .route("/toolbox/cleanup/preview", get(cleanup_preview))
        .route("/toolbox/cleanup", post(cleanup_run))
        .route("/toolbox/supervisor/status", get(supervisor_status))
        .route("/toolbox/supervisor/programs", get(supervisor_programs))
        .route(
            "/toolbox/supervisor/programs/{name}/start",
            post(supervisor_start),
        )
        .route(
            "/toolbox/supervisor/programs/{name}/stop",
            post(supervisor_stop),
        )
        .route(
            "/toolbox/supervisor/programs/{name}/restart",
            post(supervisor_restart),
        )
        .route("/toolbox/hosts", get(hosts_get).put(hosts_update))
        .route(
            "/toolbox/swap",
            get(swap_status).post(swap_create).delete(swap_remove),
        )
}

type Reply<T> = Result<Json<ApiResponse<T>>, AppError>;

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid(
        "bad_request",
        rust_i18n::t!("errors.bad_request").to_string(),
    )
}

fn truncate_text(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        raw.to_string()
    } else {
        let mut out: String = raw.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

// ---------------------------------------------------------------------------
// 路径与可执行文件探测（支持环境变量覆盖，便于测试与定制安装）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ToolboxPaths {
    pub tmp_dir: PathBuf,
    pub var_log_dir: PathBuf,
    pub apt_cache_dir: PathBuf,
    pub journal_dir: PathBuf,
    pub resolv_conf: PathBuf,
    pub traceroute_bin: Option<PathBuf>,
    pub traceroute6_bin: Option<PathBuf>,
    pub journalctl_bin: Option<PathBuf>,
    pub apt_get_bin: Option<PathBuf>,
    pub dpkg_query_bin: Option<PathBuf>,
    pub supervisorctl_bin: Option<PathBuf>,
    pub systemctl_bin: Option<PathBuf>,
    pub supervisor_service: String,
    pub hosts_file: PathBuf,
    pub meminfo_file: PathBuf,
    pub swaps_file: PathBuf,
    pub swap_file: PathBuf,
    pub fallocate_bin: Option<PathBuf>,
    pub mkswap_bin: Option<PathBuf>,
    pub swapon_bin: Option<PathBuf>,
    pub swapoff_bin: Option<PathBuf>,
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn find_executable(names: &[&str]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect())
        .unwrap_or_default();
    for dir in ["/usr/bin", "/usr/sbin", "/usr/local/bin", "/bin", "/sbin"] {
        let dir = PathBuf::from(dir);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    for dir in dirs {
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn env_bin(key: &str, names: &[&str]) -> Option<PathBuf> {
    if let Some(raw) = env::var_os(key).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(raw);
        return is_executable_file(&path).then_some(path);
    }
    find_executable(names)
}

fn env_path(key: &str, default: &str) -> PathBuf {
    env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

impl ToolboxPaths {
    pub fn from_env() -> Self {
        Self {
            tmp_dir: env_path("ZAOOK_TOOLBOX_TMP_DIR", "/tmp"),
            var_log_dir: env_path("ZAOOK_TOOLBOX_VAR_LOG_DIR", "/var/log"),
            apt_cache_dir: env_path("ZAOOK_TOOLBOX_APT_CACHE_DIR", "/var/cache/apt/archives"),
            journal_dir: env_path("ZAOOK_TOOLBOX_JOURNAL_DIR", "/var/log/journal"),
            resolv_conf: env_path("ZAOOK_TOOLBOX_RESOLV_CONF", "/etc/resolv.conf"),
            traceroute_bin: env_bin("ZAOOK_TOOLBOX_TRACEROUTE_BIN", &["traceroute"]),
            traceroute6_bin: env_bin("ZAOOK_TOOLBOX_TRACEROUTE6_BIN", &["traceroute6"]),
            journalctl_bin: env_bin("ZAOOK_TOOLBOX_JOURNALCTL_BIN", &["journalctl"]),
            apt_get_bin: env_bin("ZAOOK_TOOLBOX_APT_GET_BIN", &["apt-get"]),
            dpkg_query_bin: env_bin("ZAOOK_TOOLBOX_DPKG_QUERY_BIN", &["dpkg-query"]),
            supervisorctl_bin: env_bin("ZAOOK_TOOLBOX_SUPERVISORCTL_BIN", &["supervisorctl"]),
            systemctl_bin: env_bin("ZAOOK_TOOLBOX_SYSTEMCTL_BIN", &["systemctl"]),
            supervisor_service: env::var("ZAOOK_TOOLBOX_SUPERVISOR_SERVICE")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "supervisor".to_string()),
            hosts_file: env_path("ZAOOK_TOOLBOX_HOSTS_FILE", "/etc/hosts"),
            meminfo_file: env_path("ZAOOK_TOOLBOX_MEMINFO_FILE", "/proc/meminfo"),
            swaps_file: env_path("ZAOOK_TOOLBOX_SWAPS_FILE", "/proc/swaps"),
            swap_file: env_path("ZAOOK_TOOLBOX_SWAP_FILE", "/swapfile"),
            fallocate_bin: env_bin("ZAOOK_TOOLBOX_FALLOCATE_BIN", &["fallocate"]),
            mkswap_bin: env_bin("ZAOOK_TOOLBOX_MKSWAP_BIN", &["mkswap"]),
            swapon_bin: env_bin("ZAOOK_TOOLBOX_SWAPON_BIN", &["swapon"]),
            swapoff_bin: env_bin("ZAOOK_TOOLBOX_SWAPOFF_BIN", &["swapoff"]),
        }
    }
}

// ---------------------------------------------------------------------------
// 输入校验：仅允许 IP / 域名 / 受控程序名，杜绝命令注入与选项注入
// ---------------------------------------------------------------------------

fn validate_host(raw: &str) -> Result<String, AppError> {
    let host = raw.trim();
    if host.is_empty() || host.len() > 253 || host.chars().any(char::is_control) {
        return Err(invalid(
            "toolbox_invalid_host",
            rust_i18n::t!("toolbox.invalid_host").to_string(),
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(invalid(
            "toolbox_invalid_host",
            rust_i18n::t!("toolbox.invalid_host").to_string(),
        ));
    }
    for label in trimmed.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty()
            || bytes.len() > 63
            || bytes[0] == b'-'
            || bytes[bytes.len() - 1] == b'-'
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err(invalid(
                "toolbox_invalid_host",
                rust_i18n::t!("toolbox.invalid_host").to_string(),
            ));
        }
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn validate_domain(raw: &str) -> Result<String, AppError> {
    let host = validate_host(raw)?;
    if host.parse::<IpAddr>().is_ok() {
        return Err(invalid(
            "toolbox_invalid_domain",
            rust_i18n::t!("toolbox.invalid_domain").to_string(),
        ));
    }
    Ok(host)
}

fn validate_port(port: u16) -> Result<u16, AppError> {
    if port == 0 {
        Err(invalid(
            "toolbox_invalid_port",
            rust_i18n::t!("toolbox.invalid_port").to_string(),
        ))
    } else {
        Ok(port)
    }
}

fn validate_timeout(raw: u32) -> Result<u32, AppError> {
    if (1..=MAX_TIMEOUT_SECS).contains(&raw) {
        Ok(raw)
    } else {
        Err(invalid(
            "toolbox_invalid_timeout",
            rust_i18n::t!("toolbox.invalid_timeout").to_string(),
        ))
    }
}

fn validate_hops(raw: u32) -> Result<u32, AppError> {
    if (1..=MAX_TRACE_HOPS).contains(&raw) {
        Ok(raw)
    } else {
        Err(invalid(
            "toolbox_invalid_hops",
            rust_i18n::t!("toolbox.invalid_hops").to_string(),
        ))
    }
}

fn validate_trace_timeout(raw: u32) -> Result<u32, AppError> {
    if (1..=MAX_TRACE_WAIT_SECS).contains(&raw) {
        Ok(raw)
    } else {
        Err(invalid(
            "toolbox_invalid_trace_timeout",
            rust_i18n::t!("toolbox.invalid_trace_timeout").to_string(),
        ))
    }
}

fn validate_program_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > 128
        || name.starts_with('-')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return Err(invalid(
            "toolbox_invalid_program",
            rust_i18n::t!("toolbox.invalid_program").to_string(),
        ));
    }
    Ok(name.to_string())
}

// ---------------------------------------------------------------------------
// 历史与审计
// ---------------------------------------------------------------------------

async fn record_run(
    db: &Db,
    kind: &str,
    action: &str,
    target: &str,
    result: &str,
    detail: &Value,
    actor: &str,
) {
    if let Err(error) = db
        .insert_toolbox_run(
            kind.to_string(),
            action.to_string(),
            target.to_string(),
            result.to_string(),
            sanitize_detail(detail),
            actor.to_string(),
        )
        .await
    {
        tracing::warn!(code = error.code(), action, "failed to record toolbox run");
    }
}

async fn audited_run<T>(
    access: &FileAccess,
    kind: &str,
    action: &str,
    target: &str,
    detail: Value,
    started: Instant,
    result: Result<T, AppError>,
) -> Result<T, AppError> {
    let (status, run_detail) = match &result {
        Ok(_) => ("success", detail.clone()),
        Err(error) => ("failure", json!({"code": error.code()})),
    };
    record_run(
        &access.state.db,
        kind,
        action,
        target,
        status,
        &run_detail,
        &access.actor,
    )
    .await;
    access
        .audited(action, target, detail, started, result)
        .await
}

// ---------------------------------------------------------------------------
// 通用命令执行（参数数组，不使用 shell）
// ---------------------------------------------------------------------------

struct CmdOutput {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
    missing: bool,
}

async fn run_command(
    program: &Path,
    args: &[&str],
    timeout_secs: u64,
) -> Result<CmdOutput, String> {
    // Concurrent test runs may fork while a fake script is being rewritten;
    // ETXTBSY (26) is transient and safe to retry before executing.
    let mut attempt = 0;
    let outcome = loop {
        let mut command = Command::new(program);
        command
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match timeout(Duration::from_secs(timeout_secs), command.output()).await {
            Ok(Ok(output)) => break Ok(output),
            Ok(Err(error)) if error.raw_os_error() == Some(26) && attempt < 10 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            Ok(Err(error)) => break Err(error),
            Err(_) => return Err(format!("命令执行超时（{timeout_secs} 秒）")),
        }
    };
    match outcome {
        Ok(output) => Ok(CmdOutput {
            ok: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            missing: false,
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(CmdOutput {
            ok: false,
            code: None,
            stdout: String::new(),
            stderr: format!("{}: command not found", program.display()),
            missing: true,
        }),
        Err(error) => Err(format!("执行 {} 失败：{error}", program.display())),
    }
}

fn first_line(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------------
// 网络检测：TCP 端口连通
// ---------------------------------------------------------------------------

fn default_timeout() -> u32 {
    DEFAULT_TIMEOUT_SECS
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortRequest {
    pub host: String,
    pub port: u16,
    #[serde(default = "default_timeout")]
    pub timeout: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PortCheckResult {
    pub host: String,
    pub port: u16,
    pub reachable: bool,
    pub resolved_address: String,
    pub latency_ms: f64,
    pub timeout: u32,
    pub message: String,
    pub checked_at: i64,
}

async fn port_check(host: &str, port: u16, timeout_secs: u32) -> PortCheckResult {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(timeout_secs as u64);
    let base = |reachable: bool,
                resolved_address: String,
                latency_ms: f64,
                message: String|
     -> PortCheckResult {
        PortCheckResult {
            host: host.to_string(),
            port,
            reachable,
            resolved_address,
            latency_ms,
            timeout: timeout_secs,
            message,
            checked_at: now_unix(),
        }
    };
    let lookup = timeout(
        Duration::from_secs(timeout_secs as u64),
        tokio::net::lookup_host((host, port)),
    )
    .await;
    let addrs: Vec<SocketAddr> = match lookup {
        Ok(Ok(iter)) => iter.collect(),
        Ok(Err(error)) => {
            return base(false, String::new(), 0.0, format!("域名解析失败：{error}"));
        }
        Err(_) => {
            return base(
                false,
                String::new(),
                0.0,
                format!("域名解析超时（{timeout_secs} 秒）"),
            );
        }
    };
    if addrs.is_empty() {
        return base(false, String::new(), 0.0, "未解析到可用地址".to_string());
    }
    let first_ip = addrs[0].ip().to_string();
    let mut last_error = String::new();
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            last_error = format!("连接超时（{timeout_secs} 秒）");
            break;
        }
        match timeout(remaining, TcpStream::connect(addr)).await {
            Ok(Ok(_stream)) => {
                let latency = round2(started.elapsed().as_secs_f64() * 1000.0);
                return base(
                    true,
                    addr.ip().to_string(),
                    latency,
                    "TCP 连接成功".to_string(),
                );
            }
            Ok(Err(error)) => last_error = error.to_string(),
            Err(_) => {
                last_error = format!("连接超时（{timeout_secs} 秒）");
                break;
            }
        }
    }
    let message = if last_error.is_empty() {
        "TCP 连接失败".to_string()
    } else {
        format!("TCP 连接失败：{last_error}")
    };
    base(false, first_ip, 0.0, message)
}

async fn network_port(
    access: FileAccess,
    payload: Result<Json<PortRequest>, JsonRejection>,
) -> Reply<PortCheckResult> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result: Result<PortCheckResult, AppError> = async {
        let Json(request) = payload.map_err(bad_request)?;
        let host = validate_host(&request.host)?;
        let port = validate_port(request.port)?;
        let timeout_secs = validate_timeout(request.timeout)?;
        target = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        detail = json!({"host": host, "port": port, "timeout": timeout_secs});
        let output = port_check(&host, port, timeout_secs).await;
        detail["reachable"] = json!(output.reachable);
        detail["resolved_address"] = json!(output.resolved_address);
        detail["latency_ms"] = json!(output.latency_ms);
        Ok(output)
    }
    .await;
    let output = audited_run(
        &access,
        "network",
        "toolbox.network.port",
        &target,
        detail,
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data: output }))
}

// ---------------------------------------------------------------------------
// 网络检测：DNS（自实现最小 UDP 查询，支持 A / AAAA / CNAME / TXT）
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsRequest {
    pub domain: String,
    #[serde(default = "default_timeout")]
    pub timeout: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DnsResult {
    pub domain: String,
    pub resolved: bool,
    pub a: Vec<String>,
    pub aaaa: Vec<String>,
    pub cname: Vec<String>,
    pub txt: Vec<String>,
    pub errors: Vec<String>,
    pub server: String,
    pub elapsed_ms: f64,
    pub checked_at: i64,
}

#[derive(Default)]
struct DnsAnswer {
    records: Vec<String>,
    cnames: Vec<String>,
}

fn build_dns_query(id: u16, domain: &str, qtype: u16) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(64 + domain.len());
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0x0100u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("域名标签无效".to_string());
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    Ok(out)
}

fn parse_dns_name(packet: &[u8], start: usize) -> Result<(String, usize), String> {
    let mut labels: Vec<String> = Vec::new();
    let mut pos = start;
    let mut next: Option<usize> = None;
    let mut jumps = 0usize;
    loop {
        if pos >= packet.len() {
            return Err("DNS 响应截断".to_string());
        }
        let len = packet[pos];
        if len == 0 {
            pos += 1;
            if next.is_none() {
                next = Some(pos);
            }
            break;
        }
        if len & 0xC0 == 0xC0 {
            if pos + 1 >= packet.len() {
                return Err("DNS 压缩指针截断".to_string());
            }
            let pointer = (((len & 0x3F) as usize) << 8) | packet[pos + 1] as usize;
            if next.is_none() {
                next = Some(pos + 2);
            }
            jumps += 1;
            if jumps > 32 || pointer >= packet.len() {
                return Err("DNS 压缩指针无效".to_string());
            }
            pos = pointer;
            continue;
        }
        if len & 0xC0 != 0 {
            return Err("DNS 标签类型不支持".to_string());
        }
        let len = len as usize;
        pos += 1;
        if pos + len > packet.len() {
            return Err("DNS 标签截断".to_string());
        }
        let label = std::str::from_utf8(&packet[pos..pos + len])
            .map_err(|_| "DNS 标签不是有效文本".to_string())?;
        labels.push(label.to_ascii_lowercase());
        pos += len;
    }
    Ok((labels.join("."), next.unwrap_or(pos)))
}

fn parse_dns_response(packet: &[u8], id: u16, qtype: u16) -> Result<DnsAnswer, String> {
    if packet.len() < 12 {
        return Err("DNS 响应过短".to_string());
    }
    let response_id = u16::from_be_bytes([packet[0], packet[1]]);
    if response_id != id {
        return Err("DNS 响应 ID 不匹配".to_string());
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if flags & 0x8000 == 0 {
        return Err("不是 DNS 响应".to_string());
    }
    let rcode = (flags & 0x000F) as u8;
    if rcode != 0 {
        return Err(match rcode {
            2 => "DNS 服务器错误（SERVFAIL）",
            3 => "域名不存在（NXDOMAIN）",
            5 => "DNS 查询被拒绝（REFUSED）",
            _ => "DNS 查询失败",
        }
        .to_string());
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let mut pos = 12usize;
    for _ in 0..qdcount {
        let (_, next) = parse_dns_name(packet, pos)?;
        pos = next;
        if pos + 4 > packet.len() {
            return Err("DNS 问题段截断".to_string());
        }
        pos += 4;
    }
    let mut out = DnsAnswer::default();
    for _ in 0..ancount {
        let (_, next) = parse_dns_name(packet, pos)?;
        pos = next;
        if pos + 10 > packet.len() {
            return Err("DNS 回答段截断".to_string());
        }
        let rtype = u16::from_be_bytes([packet[pos], packet[pos + 1]]);
        let class = u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]);
        let rdlen = u16::from_be_bytes([packet[pos + 8], packet[pos + 9]]) as usize;
        let rdata = pos + 10;
        if rdata + rdlen > packet.len() {
            return Err("DNS 记录数据截断".to_string());
        }
        if class == 1 && rtype == qtype {
            match rtype {
                DNS_TYPE_A if rdlen == 4 => {
                    let ip = Ipv4Addr::new(
                        packet[rdata],
                        packet[rdata + 1],
                        packet[rdata + 2],
                        packet[rdata + 3],
                    );
                    out.records.push(ip.to_string());
                }
                DNS_TYPE_AAAA if rdlen == 16 => {
                    let mut bytes = [0u8; 16];
                    bytes.copy_from_slice(&packet[rdata..rdata + 16]);
                    out.records.push(Ipv6Addr::from(bytes).to_string());
                }
                DNS_TYPE_CNAME => {
                    if let Ok((name, _)) = parse_dns_name(packet, rdata) {
                        out.cnames.push(name);
                    }
                }
                DNS_TYPE_TXT => {
                    let mut cursor = rdata;
                    let end = rdata + rdlen;
                    let mut text = String::new();
                    while cursor < end {
                        let len = packet[cursor] as usize;
                        cursor += 1;
                        if cursor + len > end {
                            break;
                        }
                        text.push_str(&String::from_utf8_lossy(&packet[cursor..cursor + len]));
                        cursor += len;
                    }
                    out.records.push(text);
                }
                _ => {}
            }
        }
        pos = rdata + rdlen;
    }
    Ok(out)
}

async fn dns_query(
    server: SocketAddr,
    domain: &str,
    qtype: u16,
    timeout_dur: Duration,
) -> Result<DnsAnswer, String> {
    let id = DNS_QUERY_ID.fetch_add(1, Ordering::Relaxed);
    let query = build_dns_query(id, domain, qtype)?;
    let bind_addr = if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind_addr)
        .await
        .map_err(|error| format!("创建 DNS 套接字失败：{error}"))?;
    socket
        .connect(server)
        .await
        .map_err(|error| format!("连接 DNS 服务器失败：{error}"))?;
    socket
        .send(&query)
        .await
        .map_err(|error| format!("发送 DNS 查询失败：{error}"))?;
    let deadline = Instant::now() + timeout_dur;
    let mut buffer = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("DNS 查询超时（{} 秒）", timeout_dur.as_secs()));
        }
        match timeout(remaining, socket.recv(&mut buffer)).await {
            Ok(Ok(size)) => {
                if size >= 2 && u16::from_be_bytes([buffer[0], buffer[1]]) == id {
                    return parse_dns_response(&buffer[..size], id, qtype);
                }
            }
            Ok(Err(error)) => return Err(format!("接收 DNS 响应失败：{error}")),
            Err(_) => {
                return Err(format!("DNS 查询超时（{} 秒）", timeout_dur.as_secs()));
            }
        }
    }
}

fn extend_unique(target: &mut Vec<String>, values: Vec<String>) {
    for value in values {
        if !target.contains(&value) {
            target.push(value);
        }
    }
}

fn parse_resolv_conf(raw: &str) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let mut parts = line.split_whitespace();
        if parts.next() != Some("nameserver") {
            continue;
        }
        let Some(value) = parts.next() else { continue };
        let addr = value
            .parse::<IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, 53))
            .or_else(|| value.parse::<SocketAddr>().ok());
        if let Some(addr) = addr
            && !out.contains(&addr)
        {
            out.push(addr);
        }
    }
    out
}

fn dns_servers(paths: &ToolboxPaths) -> Vec<SocketAddr> {
    if let Ok(raw) = env::var("ZAOOK_TOOLBOX_DNS_SERVER")
        && !raw.trim().is_empty()
    {
        let raw = raw.trim();
        if let Ok(addr) = raw.parse::<SocketAddr>() {
            return vec![addr];
        }
        if let Ok(ip) = raw.parse::<IpAddr>() {
            return vec![SocketAddr::new(ip, 53)];
        }
    }
    fs::read_to_string(&paths.resolv_conf)
        .map(|raw| parse_resolv_conf(&raw))
        .unwrap_or_default()
}

async fn resolve_with_servers(
    domain: &str,
    timeout_secs: u32,
    servers: &[SocketAddr],
) -> DnsResult {
    let started = Instant::now();
    let timeout_dur = Duration::from_secs(timeout_secs as u64);
    let mut a: Vec<String> = Vec::new();
    let mut aaaa: Vec<String> = Vec::new();
    let mut cname: Vec<String> = Vec::new();
    let mut txt: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut server_used = String::new();
    if servers.is_empty() {
        let lookup = timeout(timeout_dur, tokio::net::lookup_host((domain, 0u16))).await;
        match lookup {
            Ok(Ok(iter)) => {
                for addr in iter {
                    match addr.ip() {
                        IpAddr::V4(ip) => extend_unique(&mut a, vec![ip.to_string()]),
                        IpAddr::V6(ip) => extend_unique(&mut aaaa, vec![ip.to_string()]),
                    }
                }
            }
            Ok(Err(error)) => errors.push(format!("系统解析失败：{error}")),
            Err(_) => errors.push(format!("系统解析超时（{timeout_secs} 秒）")),
        }
        errors.push("未配置 DNS 服务器，仅返回系统解析的 A/AAAA 记录".to_string());
        server_used = "system".to_string();
    } else {
        for (qtype, label) in [
            (DNS_TYPE_A, "A"),
            (DNS_TYPE_AAAA, "AAAA"),
            (DNS_TYPE_CNAME, "CNAME"),
            (DNS_TYPE_TXT, "TXT"),
        ] {
            let mut last_error = String::new();
            let mut success = false;
            for server in servers {
                match dns_query(*server, domain, qtype, timeout_dur).await {
                    Ok(answer) => {
                        if server_used.is_empty() {
                            server_used = server.to_string();
                        }
                        match qtype {
                            DNS_TYPE_A => {
                                extend_unique(&mut a, answer.records);
                                extend_unique(&mut cname, answer.cnames);
                            }
                            DNS_TYPE_AAAA => {
                                extend_unique(&mut aaaa, answer.records);
                                extend_unique(&mut cname, answer.cnames);
                            }
                            DNS_TYPE_CNAME => extend_unique(&mut cname, answer.cnames),
                            DNS_TYPE_TXT => extend_unique(&mut txt, answer.records),
                            _ => {}
                        }
                        success = true;
                        break;
                    }
                    Err(error) => {
                        let stop = error.contains("NXDOMAIN");
                        last_error = error;
                        if stop {
                            break;
                        }
                    }
                }
            }
            if !success {
                errors.push(format!(
                    "{label} 记录查询失败：{}",
                    if last_error.is_empty() {
                        "未知错误"
                    } else {
                        &last_error
                    }
                ));
            }
        }
    }
    let resolved = !a.is_empty() || !aaaa.is_empty() || !cname.is_empty() || !txt.is_empty();
    DnsResult {
        domain: domain.to_string(),
        resolved,
        a,
        aaaa,
        cname,
        txt,
        errors,
        server: server_used,
        elapsed_ms: round2(started.elapsed().as_secs_f64() * 1000.0),
        checked_at: now_unix(),
    }
}

async fn network_dns(
    access: FileAccess,
    payload: Result<Json<DnsRequest>, JsonRejection>,
) -> Reply<DnsResult> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result: Result<DnsResult, AppError> = async {
        let Json(request) = payload.map_err(bad_request)?;
        let domain = validate_domain(&request.domain)?;
        let timeout_secs = validate_timeout(request.timeout)?;
        target = domain.clone();
        detail = json!({"domain": domain, "timeout": timeout_secs});
        let paths = ToolboxPaths::from_env();
        let servers = dns_servers(&paths);
        let output = resolve_with_servers(&domain, timeout_secs, &servers).await;
        detail["resolved"] = json!(output.resolved);
        detail["a"] = json!(output.a.len());
        detail["aaaa"] = json!(output.aaaa.len());
        detail["cname"] = json!(output.cname.len());
        detail["txt"] = json!(output.txt.len());
        Ok(output)
    }
    .await;
    let output = audited_run(
        &access,
        "network",
        "toolbox.network.dns",
        &target,
        detail,
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data: output }))
}

// ---------------------------------------------------------------------------
// 网络检测：Traceroute（受控参数数组，最多 30 跳）
// ---------------------------------------------------------------------------

fn default_max_hops() -> u32 {
    MAX_TRACE_HOPS
}

fn default_trace_timeout() -> u32 {
    2
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceRequest {
    pub target: String,
    #[serde(default = "default_max_hops")]
    pub max_hops: u32,
    #[serde(default = "default_trace_timeout")]
    pub timeout: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TraceHop {
    pub hop: u32,
    pub hosts: Vec<String>,
    pub rtt_ms: Vec<f64>,
    pub raw: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TraceResult {
    pub target: String,
    pub available: bool,
    pub timed_out: bool,
    pub max_hops: u32,
    pub hops: Vec<TraceHop>,
    pub message: String,
    pub checked_at: i64,
}

fn parse_trace_output(raw: &str, max_hops: u32) -> Vec<TraceHop> {
    let mut hops = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        let mut parts = trimmed.split_whitespace();
        let Some(first) = parts.next() else { continue };
        let Ok(hop) = first.parse::<u32>() else {
            continue;
        };
        if hop == 0 || hop > max_hops {
            continue;
        }
        let rest: Vec<&str> = parts.collect();
        let mut hosts: Vec<String> = Vec::new();
        let mut rtt_ms: Vec<f64> = Vec::new();
        let mut index = 0usize;
        while index < rest.len() {
            let token = rest[index];
            let clean = token.trim_matches(|c| c == '(' || c == ')');
            if clean == "*" {
                index += 1;
                continue;
            }
            if clean.parse::<IpAddr>().is_ok() {
                if !hosts.iter().any(|host| host == clean) {
                    hosts.push(clean.to_string());
                }
            } else if index + 1 < rest.len()
                && rest[index + 1].starts_with("ms")
                && let Ok(value) = clean.parse::<f64>()
            {
                rtt_ms.push(round2(value));
            } else if clean.contains('.')
                && clean
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
                && !clean.chars().next().is_some_and(|c| c.is_ascii_digit())
                && !hosts.iter().any(|host| host == clean)
            {
                hosts.push(clean.to_string());
            }
            index += 1;
        }
        hops.push(TraceHop {
            hop,
            hosts,
            rtt_ms,
            raw: truncate_text(trimmed, 256),
        });
        if hops.len() >= max_hops as usize {
            break;
        }
    }
    hops
}

async fn run_trace(
    paths: &ToolboxPaths,
    target: &str,
    max_hops: u32,
    wait_secs: u32,
) -> TraceResult {
    let is_v6 = target.parse::<Ipv6Addr>().is_ok();
    let bin = if is_v6 {
        paths
            .traceroute6_bin
            .clone()
            .or_else(|| paths.traceroute_bin.clone())
    } else {
        paths.traceroute_bin.clone()
    };
    let Some(bin) = bin else {
        return TraceResult {
            target: target.to_string(),
            available: false,
            timed_out: false,
            max_hops,
            hops: Vec::new(),
            message: rust_i18n::t!("toolbox.traceroute_missing").to_string(),
            checked_at: now_unix(),
        };
    };
    let hops_arg = max_hops.to_string();
    let wait_arg = wait_secs.to_string();
    let mut command = Command::new(&bin);
    command
        .arg("-n")
        .arg("-m")
        .arg(&hops_arg)
        .arg("-w")
        .arg(&wait_arg)
        .arg("-q")
        .arg("1")
        .arg(target)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let overall_secs = (max_hops as u64 * wait_secs as u64 + 5).clamp(10, 90);
    match timeout(Duration::from_secs(overall_secs), command.output()).await {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let hops = parse_trace_output(&stdout, max_hops);
            let message = if output.status.success() || !hops.is_empty() {
                String::new()
            } else if !stderr.trim().is_empty() {
                truncate_text(stderr.trim(), MAX_TEXT_CHARS)
            } else {
                "traceroute 未返回结果".to_string()
            };
            TraceResult {
                target: target.to_string(),
                available: true,
                timed_out: false,
                max_hops,
                hops,
                message,
                checked_at: now_unix(),
            }
        }
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => TraceResult {
            target: target.to_string(),
            available: false,
            timed_out: false,
            max_hops,
            hops: Vec::new(),
            message: rust_i18n::t!("toolbox.traceroute_missing").to_string(),
            checked_at: now_unix(),
        },
        Ok(Err(error)) => TraceResult {
            target: target.to_string(),
            available: false,
            timed_out: false,
            max_hops,
            hops: Vec::new(),
            message: format!("执行 traceroute 失败：{error}"),
            checked_at: now_unix(),
        },
        Err(_) => TraceResult {
            target: target.to_string(),
            available: true,
            timed_out: true,
            max_hops,
            hops: Vec::new(),
            message: format!("路由追踪超时（{overall_secs} 秒）"),
            checked_at: now_unix(),
        },
    }
}

async fn network_trace(
    access: FileAccess,
    payload: Result<Json<TraceRequest>, JsonRejection>,
) -> Reply<TraceResult> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result: Result<TraceResult, AppError> = async {
        let Json(request) = payload.map_err(bad_request)?;
        let host = validate_host(&request.target)?;
        let max_hops = validate_hops(request.max_hops)?;
        let wait_secs = validate_trace_timeout(request.timeout)?;
        target = host.clone();
        detail = json!({"target": host, "max_hops": max_hops, "timeout": wait_secs});
        let paths = ToolboxPaths::from_env();
        let output = run_trace(&paths, &host, max_hops, wait_secs).await;
        detail["available"] = json!(output.available);
        detail["timed_out"] = json!(output.timed_out);
        detail["hops"] = json!(output.hops.len());
        Ok(output)
    }
    .await;
    let output = audited_run(
        &access,
        "network",
        "toolbox.network.trace",
        &target,
        detail,
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data: output }))
}

// ---------------------------------------------------------------------------
// 系统清理：预览与选择性执行
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupKind {
    AptCache,
    Tmp,
    VarLog,
    Journal,
    OrphanPackages,
}

impl CleanupKind {
    pub const ALL: [Self; 5] = [
        Self::AptCache,
        Self::Tmp,
        Self::VarLog,
        Self::Journal,
        Self::OrphanPackages,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::AptCache => "apt_cache",
            Self::Tmp => "tmp",
            Self::VarLog => "var_log",
            Self::Journal => "journal",
            Self::OrphanPackages => "orphan_packages",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CleanupEntry {
    pub id: String,
    pub bytes: u64,
    pub files: u64,
    pub available: bool,
    pub requires_root: bool,
    pub detail: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CleanupPreview {
    pub items: Vec<CleanupEntry>,
    pub total_bytes: u64,
    pub is_root: bool,
    pub generated_at: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupRequest {
    pub items: Vec<String>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CleanupItemResult {
    pub id: String,
    pub ok: bool,
    pub freed_bytes: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CleanupRunResult {
    pub ok: bool,
    pub results: Vec<CleanupItemResult>,
    pub total_freed_bytes: u64,
    pub finished_at: i64,
}

fn tree_size(path: &Path) -> (u64, u64) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (0, 0);
    };
    if meta.file_type().is_symlink() {
        return (0, 0);
    }
    if meta.is_file() {
        return (meta.len(), 1);
    }
    if meta.is_dir() {
        let mut bytes = 0u64;
        let mut files = 0u64;
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let (child_bytes, child_files) = tree_size(&entry.path());
                bytes = bytes.saturating_add(child_bytes);
                files = files.saturating_add(child_files);
            }
        }
        return (bytes, files);
    }
    (0, 0)
}

fn is_older_than(meta: &fs::Metadata, max_age: Duration) -> bool {
    meta.modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age > max_age)
}

fn protected_tmp_name(name: &str) -> bool {
    name.starts_with("systemd-private-")
        || name.starts_with("ssh-")
        || name.starts_with(".X")
        || name.starts_with(".ICE-unix")
        || name.starts_with(".font-unix")
        || name.starts_with(".XIM-unix")
        || name.starts_with(".Test-unix")
}

fn tmp_candidates(paths: &ToolboxPaths) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(&paths.tmp_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if protected_tmp_name(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !is_older_than(&meta, TMP_MAX_AGE) {
            continue;
        }
        out.push(path);
    }
    out.sort();
    out
}

fn rotated_log_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".gz")
        || lower.ends_with(".xz")
        || lower.ends_with(".bz2")
        || lower.ends_with(".zst")
        || lower.ends_with(".zip")
        || lower.ends_with(".old")
        || lower.contains(".log.")
        || lower.rsplit_once('.').is_some_and(|(_, ext)| {
            !ext.is_empty() && ext.len() <= 2 && ext.chars().all(|c| c.is_ascii_digit())
        })
}

fn excluded_log_name(name: &str) -> bool {
    matches!(name, "wtmp" | "btmp" | "lastlog" | "faillog" | "README") || name.ends_with(".pid")
}

fn collect_log_candidates(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if meta.is_dir() {
            if matches!(name.as_str(), "journal" | "private") {
                continue;
            }
            collect_log_candidates(&path, depth + 1, out);
        } else if meta.is_file()
            && !excluded_log_name(&name)
            && (rotated_log_name(&name) || is_older_than(&meta, LOG_MAX_AGE))
        {
            out.push(path);
        }
    }
}

fn log_candidates(paths: &ToolboxPaths) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_log_candidates(&paths.var_log_dir, 0, &mut out);
    out.sort();
    out
}

fn parse_size_bytes(raw: &str) -> Option<u64> {
    let token = raw
        .split_whitespace()
        .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let numeric: String = token
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let value: f64 = numeric.parse().ok()?;
    let suffix: String = token[numeric.len()..].to_ascii_lowercase();
    let multiplier: f64 = match suffix.trim_end_matches("ib").trim_end_matches('b') {
        "k" => 1024.0,
        "m" => 1024.0 * 1024.0,
        "g" => 1024.0 * 1024.0 * 1024.0,
        "t" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    };
    Some((value * multiplier).round() as u64)
}

fn parse_autoremove_packages(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        let Some(rest) = line
            .strip_prefix("Remv ")
            .or_else(|| line.strip_prefix("Purg "))
        else {
            continue;
        };
        let Some(name) = rest.split_whitespace().next() else {
            continue;
        };
        if !name.is_empty() && !out.contains(&name.to_string()) {
            out.push(name.to_string());
        }
    }
    out
}

fn parse_installed_sizes(raw: &str) -> std::collections::HashMap<String, u64> {
    let mut map = std::collections::HashMap::new();
    for line in raw.lines() {
        let mut parts = line.split('\t');
        let (Some(name), Some(size)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let Ok(kib) = size.trim().parse::<u64>() {
            map.insert(name.trim().to_string(), kib.saturating_mul(1024));
        }
    }
    map
}

fn run_sync_command(program: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("执行 {} 失败：{error}", program.display()))
}

struct OrphanInfo {
    packages: Vec<String>,
    bytes: u64,
    available: bool,
    error: String,
}

fn orphan_packages_info(paths: &ToolboxPaths) -> OrphanInfo {
    let Some(apt_get) = paths.apt_get_bin.as_ref() else {
        return OrphanInfo {
            packages: Vec::new(),
            bytes: 0,
            available: false,
            error: "未安装 apt-get，无法检测孤儿软件包".to_string(),
        };
    };
    let output = match run_sync_command(apt_get, &["-s", "autoremove"]) {
        Ok(output) => output,
        Err(error) => {
            return OrphanInfo {
                packages: Vec::new(),
                bytes: 0,
                available: false,
                error,
            };
        }
    };
    if !output.status.success() {
        return OrphanInfo {
            packages: Vec::new(),
            bytes: 0,
            available: false,
            error: truncate_text(
                String::from_utf8_lossy(&output.stderr).trim(),
                MAX_TEXT_CHARS,
            ),
        };
    }
    let packages = parse_autoremove_packages(&String::from_utf8_lossy(&output.stdout));
    let mut bytes = 0u64;
    if let Some(dpkg_query) = paths.dpkg_query_bin.as_ref()
        && !packages.is_empty()
    {
        let mut args = vec!["-W", "-f=${Package}\\t${Installed-Size}\\n"];
        args.extend(packages.iter().map(String::as_str));
        if let Ok(output) = run_sync_command(dpkg_query, &args) {
            let sizes = parse_installed_sizes(&String::from_utf8_lossy(&output.stdout));
            for package in &packages {
                bytes = bytes.saturating_add(sizes.get(package).copied().unwrap_or(0));
            }
        }
    }
    OrphanInfo {
        packages,
        bytes,
        available: true,
        error: String::new(),
    }
}

fn journal_usage(paths: &ToolboxPaths) -> u64 {
    if let Some(journalctl) = paths.journalctl_bin.as_ref()
        && let Ok(output) = run_sync_command(journalctl, &["--disk-usage"])
        && output.status.success()
        && let Some(bytes) = parse_size_bytes(&String::from_utf8_lossy(&output.stdout))
    {
        return bytes;
    }
    tree_size(&paths.journal_dir).0
}

fn build_cleanup_preview(paths: &ToolboxPaths) -> CleanupPreview {
    let mut items = Vec::new();

    let apt_exists = paths.apt_cache_dir.is_dir();
    let (apt_bytes, apt_files) = if apt_exists {
        tree_size(&paths.apt_cache_dir)
    } else {
        (0, 0)
    };
    items.push(CleanupEntry {
        id: CleanupKind::AptCache.id().to_string(),
        bytes: apt_bytes,
        files: apt_files,
        available: apt_exists && paths.apt_get_bin.is_some(),
        requires_root: true,
        detail: paths.apt_cache_dir.display().to_string(),
        error: if apt_exists && paths.apt_get_bin.is_some() {
            String::new()
        } else if !apt_exists {
            "APT 缓存目录不存在".to_string()
        } else {
            "未安装 apt-get".to_string()
        },
    });

    let tmp_exists = paths.tmp_dir.is_dir();
    let tmp_list = tmp_candidates(paths);
    let mut tmp_bytes = 0u64;
    let mut tmp_files = 0u64;
    for path in &tmp_list {
        let (bytes, files) = tree_size(path);
        tmp_bytes = tmp_bytes.saturating_add(bytes);
        tmp_files = tmp_files.saturating_add(files);
    }
    items.push(CleanupEntry {
        id: CleanupKind::Tmp.id().to_string(),
        bytes: tmp_bytes,
        files: tmp_files,
        available: tmp_exists,
        requires_root: true,
        detail: format!(
            "{}（{} 项超过 24 小时）",
            paths.tmp_dir.display(),
            tmp_list.len()
        ),
        error: if tmp_exists {
            String::new()
        } else {
            "临时目录不存在".to_string()
        },
    });

    let log_exists = paths.var_log_dir.is_dir();
    let log_list = log_candidates(paths);
    let mut log_bytes = 0u64;
    for path in &log_list {
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.is_file()
        {
            log_bytes = log_bytes.saturating_add(meta.len());
        }
    }
    items.push(CleanupEntry {
        id: CleanupKind::VarLog.id().to_string(),
        bytes: log_bytes,
        files: log_list.len() as u64,
        available: log_exists,
        requires_root: true,
        detail: format!(
            "{}（{} 个过期日志文件）",
            paths.var_log_dir.display(),
            log_list.len()
        ),
        error: if log_exists {
            String::new()
        } else {
            "日志目录不存在".to_string()
        },
    });

    let journal_available = paths.journalctl_bin.is_some();
    let journal_bytes = journal_usage(paths);
    items.push(CleanupEntry {
        id: CleanupKind::Journal.id().to_string(),
        bytes: journal_bytes,
        files: 0,
        available: journal_available,
        requires_root: true,
        detail: "保留最近 7 天日志（journalctl --vacuum-time=7d）".to_string(),
        error: if journal_available {
            String::new()
        } else {
            "未安装 journalctl".to_string()
        },
    });

    let orphans = orphan_packages_info(paths);
    let orphan_detail = if orphans.packages.is_empty() {
        "未发现可自动移除的孤儿软件包".to_string()
    } else {
        truncate_text(&orphans.packages.join(", "), MAX_TEXT_CHARS)
    };
    items.push(CleanupEntry {
        id: CleanupKind::OrphanPackages.id().to_string(),
        bytes: orphans.bytes,
        files: orphans.packages.len() as u64,
        available: orphans.available,
        requires_root: true,
        detail: orphan_detail,
        error: orphans.error,
    });

    let total_bytes = items.iter().map(|item| item.bytes).sum();
    CleanupPreview {
        items,
        total_bytes,
        is_root: apt::is_root(),
        generated_at: now_unix(),
    }
}

async fn cleanup_preview(_access: FileAccess) -> Reply<CleanupPreview> {
    let paths = ToolboxPaths::from_env();
    let data = tokio::task::spawn_blocking(move || build_cleanup_preview(&paths))
        .await
        .map_err(|error| AppError::Internal(format!("toolbox.cleanup.preview: {error}")))?;
    Ok(Json(ApiResponse { data }))
}

enum CleanupCommand {
    AptClean,
    JournalVacuum,
    AptAutoremove,
}

async fn run_cleanup_command(paths: &ToolboxPaths, kind: CleanupCommand) -> Result<String, String> {
    let (program, args): (Option<&PathBuf>, &[&str]) = match kind {
        CleanupCommand::AptClean => (paths.apt_get_bin.as_ref(), &["clean"]),
        CleanupCommand::JournalVacuum => (paths.journalctl_bin.as_ref(), &["--vacuum-time=7d"]),
        CleanupCommand::AptAutoremove => (
            paths.apt_get_bin.as_ref(),
            &[
                "autoremove",
                "-y",
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
            ],
        ),
    };
    let Some(program) = program else {
        return Err("未安装所需系统命令".to_string());
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match timeout(
        Duration::from_secs(CLEANUP_COMMAND_TIMEOUT_SECS),
        command.output(),
    )
    .await
    {
        Ok(Ok(output)) if output.status.success() => Ok(truncate_text(
            String::from_utf8_lossy(&output.stdout).trim(),
            MAX_TEXT_CHARS,
        )),
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if !stderr.trim().is_empty() {
                stderr.trim()
            } else {
                stdout.trim()
            };
            Err(truncate_text(detail, MAX_TEXT_CHARS))
        }
        Ok(Err(error)) => Err(format!("执行命令失败：{error}")),
        Err(_) => Err("清理命令执行超时".to_string()),
    }
}

fn remove_candidates(kind: CleanupKind, candidates: Vec<PathBuf>) -> CleanupItemResult {
    let mut freed = 0u64;
    let mut removed = 0u64;
    let mut failures: Vec<String> = Vec::new();
    for path in candidates {
        let (bytes, _) = tree_size(&path);
        let is_dir = fs::symlink_metadata(&path)
            .map(|meta| meta.is_dir() && !meta.file_type().is_symlink())
            .unwrap_or(false);
        let result = if is_dir {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Ok(()) => {
                freed = freed.saturating_add(bytes);
                removed += 1;
            }
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    if failures.is_empty() {
        CleanupItemResult {
            id: kind.id().to_string(),
            ok: true,
            freed_bytes: freed,
            message: if removed == 0 {
                "没有可清理的文件".to_string()
            } else {
                format!("已删除 {removed} 项")
            },
        }
    } else {
        CleanupItemResult {
            id: kind.id().to_string(),
            ok: false,
            freed_bytes: freed,
            message: truncate_text(&failures.join("；"), MAX_TEXT_CHARS),
        }
    }
}

async fn execute_cleanup_item(paths: &ToolboxPaths, kind: CleanupKind) -> CleanupItemResult {
    match kind {
        CleanupKind::AptCache => {
            let before = tree_size(&paths.apt_cache_dir).0;
            let outcome = run_cleanup_command(paths, CleanupCommand::AptClean).await;
            let after = tree_size(&paths.apt_cache_dir).0;
            match outcome {
                Ok(message) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: true,
                    freed_bytes: before.saturating_sub(after),
                    message: if message.is_empty() {
                        "APT 缓存已清理".to_string()
                    } else {
                        message
                    },
                },
                Err(error) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: false,
                    freed_bytes: 0,
                    message: if error.is_empty() {
                        "APT 缓存清理失败".to_string()
                    } else {
                        error
                    },
                },
            }
        }
        CleanupKind::Tmp => {
            let paths = paths.clone();
            let result = tokio::task::spawn_blocking(move || {
                let candidates = tmp_candidates(&paths);
                remove_candidates(CleanupKind::Tmp, candidates)
            })
            .await;
            match result {
                Ok(item) => item,
                Err(error) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: false,
                    freed_bytes: 0,
                    message: format!("清理任务失败：{error}"),
                },
            }
        }
        CleanupKind::VarLog => {
            let paths = paths.clone();
            let result = tokio::task::spawn_blocking(move || {
                let candidates = log_candidates(&paths);
                remove_candidates(CleanupKind::VarLog, candidates)
            })
            .await;
            match result {
                Ok(item) => item,
                Err(error) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: false,
                    freed_bytes: 0,
                    message: format!("清理任务失败：{error}"),
                },
            }
        }
        CleanupKind::Journal => {
            let before = journal_usage(paths);
            let outcome = run_cleanup_command(paths, CleanupCommand::JournalVacuum).await;
            let after = journal_usage(paths);
            match outcome {
                Ok(message) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: true,
                    freed_bytes: before.saturating_sub(after),
                    message: if message.is_empty() {
                        "systemd 日志已清理".to_string()
                    } else {
                        message
                    },
                },
                Err(error) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: false,
                    freed_bytes: 0,
                    message: if error.is_empty() {
                        "systemd 日志清理失败".to_string()
                    } else {
                        error
                    },
                },
            }
        }
        CleanupKind::OrphanPackages => {
            let before = orphan_packages_info(paths).bytes;
            let outcome = run_cleanup_command(paths, CleanupCommand::AptAutoremove).await;
            let after = orphan_packages_info(paths).bytes;
            match outcome {
                Ok(message) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: true,
                    freed_bytes: before.saturating_sub(after),
                    message: if message.is_empty() {
                        "孤儿软件包已清理".to_string()
                    } else {
                        message
                    },
                },
                Err(error) => CleanupItemResult {
                    id: kind.id().to_string(),
                    ok: false,
                    freed_bytes: 0,
                    message: if error.is_empty() {
                        "孤儿软件包清理失败".to_string()
                    } else {
                        error
                    },
                },
            }
        }
    }
}

async fn cleanup_run(
    access: FileAccess,
    payload: Result<Json<CleanupRequest>, JsonRejection>,
) -> Reply<CleanupRunResult> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result: Result<CleanupRunResult, AppError> = async {
        let request = json_body(payload)?;
        if !request.confirm {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "confirm_required",
                rust_i18n::t!("ops.confirm_required").to_string(),
            ));
        }
        let mut seen: BTreeSet<&'static str> = BTreeSet::new();
        let mut kinds: Vec<CleanupKind> = Vec::new();
        for raw in &request.items {
            let Some(kind) = CleanupKind::from_id(raw.trim()) else {
                return Err(invalid(
                    "toolbox_cleanup_invalid_item",
                    rust_i18n::t!("toolbox.invalid_cleanup_item").to_string(),
                ));
            };
            if seen.insert(kind.id()) {
                kinds.push(kind);
            }
        }
        if kinds.is_empty() {
            return Err(invalid(
                "toolbox_cleanup_invalid_item",
                rust_i18n::t!("toolbox.invalid_cleanup_item").to_string(),
            ));
        }
        target = kinds
            .iter()
            .map(|kind| kind.id())
            .collect::<Vec<_>>()
            .join(",");
        detail = json!({"items": kinds.iter().map(|kind| kind.id()).collect::<Vec<_>>()});
        if !apt::is_root() {
            return Err(AppError::api(
                StatusCode::FORBIDDEN,
                "toolbox_requires_root",
                rust_i18n::t!("toolbox.requires_root").to_string(),
            ));
        }
        let paths = ToolboxPaths::from_env();
        let mut results = Vec::new();
        for kind in kinds {
            results.push(execute_cleanup_item(&paths, kind).await);
        }
        let ok = results.iter().all(|item| item.ok);
        let total_freed_bytes = results.iter().map(|item| item.freed_bytes).sum();
        let output = CleanupRunResult {
            ok,
            results,
            total_freed_bytes,
            finished_at: now_unix(),
        };
        detail["ok"] = json!(output.ok);
        detail["freed_bytes"] = json!(output.total_freed_bytes);
        detail["results"] = serde_json::to_value(&output.results).unwrap_or_else(|_| json!([]));
        Ok(output)
    }
    .await;
    let output = audited_run(
        &access,
        "cleanup",
        "toolbox.cleanup.run",
        &target,
        detail,
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data: output }))
}

// ---------------------------------------------------------------------------
// Supervisor 管理
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstallPlan {
    pub app_id: String,
    pub action: String,
    pub available: bool,
    pub steps: Vec<String>,
    pub hint: String,
}

pub(crate) fn supervisor_install_plan() -> Option<InstallPlan> {
    let recipe = apt::find_recipe("supervisor")?;
    let available = apt::apt_available();
    let steps = apt::install_commands(recipe)
        .into_iter()
        .map(|command| {
            let mut parts = vec![command.program.to_string()];
            parts.extend(command.args);
            parts.join(" ")
        })
        .collect();
    let hint = if available {
        "未检测到 supervisorctl，请通过应用中心「Supervisor」系统软件配方创建并执行受控安装计划"
    } else {
        "未检测到 supervisorctl 且当前未检测到 APT 环境，请先准备 apt-get / dpkg / dpkg-query 后再安装"
    };
    Some(InstallPlan {
        app_id: apt::app_id(recipe),
        action: "install".to_string(),
        available,
        steps,
        hint: hint.to_string(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SupervisorStatus {
    pub installed: bool,
    pub version: String,
    pub service_active: bool,
    pub service_state: String,
    pub supervisorctl: String,
    pub message: String,
    pub install_plan: Option<InstallPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SupervisorProgram {
    pub name: String,
    pub state: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SupervisorPrograms {
    pub installed: bool,
    pub items: Vec<SupervisorProgram>,
    pub message: String,
    pub install_plan: Option<InstallPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SupervisorActionData {
    pub name: String,
    pub action: String,
    pub ok: bool,
    pub message: String,
}

async fn supervisor_status_for(paths: &ToolboxPaths) -> SupervisorStatus {
    let Some(bin) = paths
        .supervisorctl_bin
        .as_ref()
        .filter(|path| is_executable_file(path))
    else {
        return SupervisorStatus {
            installed: false,
            version: String::new(),
            service_active: false,
            service_state: "unknown".to_string(),
            supervisorctl: String::new(),
            message: "未检测到 supervisorctl，请先安装 Supervisor".to_string(),
            install_plan: supervisor_install_plan(),
        };
    };
    let mut version = match run_command(bin, &["version"], 3).await {
        Ok(output) if !output.stdout.trim().is_empty() => first_line(&output.stdout),
        _ => String::new(),
    };
    if version.is_empty()
        && let Ok(output) = run_command(bin, &["--version"], 3).await
        && !output.stdout.trim().is_empty()
    {
        version = first_line(&output.stdout);
    }
    let (service_active, service_state) = if apt::systemd_available() {
        if let Some(systemctl) = paths.systemctl_bin.as_ref() {
            match run_command(systemctl, &["is-active", &paths.supervisor_service], 3).await {
                Ok(output) => {
                    let state = first_line(&output.stdout);
                    let active = matches!(state.as_str(), "active" | "activating" | "reloading");
                    (
                        active,
                        if state.is_empty() {
                            "unknown".to_string()
                        } else {
                            state
                        },
                    )
                }
                Err(_) => (false, "unknown".to_string()),
            }
        } else {
            (false, "unknown".to_string())
        }
    } else {
        (false, "unknown".to_string())
    };
    let message = if service_active {
        format!("Supervisor 已安装（{}）并运行中", bin.display())
    } else {
        format!(
            "Supervisor 已安装（{}），服务 {} 当前状态：{}",
            bin.display(),
            paths.supervisor_service,
            service_state
        )
    };
    SupervisorStatus {
        installed: true,
        version,
        service_active,
        service_state,
        supervisorctl: bin.display().to_string(),
        message,
        install_plan: None,
    }
}

fn parse_supervisor_status(raw: &str) -> Vec<SupervisorProgram> {
    const STATES: &[&str] = &[
        "RUNNING", "STOPPED", "STARTING", "STOPPING", "EXITED", "FATAL", "BACKOFF", "UNKNOWN",
    ];
    let mut items = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(name), Some(state)) = (parts.next(), parts.next()) else {
            continue;
        };
        let state = state.to_ascii_uppercase();
        // supervisorctl error lines (e.g. "error: ...", "unix:///... failed")
        // are not program status rows and must not become fake programs.
        if !STATES.contains(&state.as_str())
            || name.contains("://")
            || name.contains('/')
            || name.ends_with(':')
        {
            continue;
        }
        let detail = parts.collect::<Vec<_>>().join(" ");
        items.push(SupervisorProgram {
            name: name.to_string(),
            state,
            detail,
        });
    }
    items.sort_by(|left, right| left.name.cmp(&right.name));
    items
}

async fn supervisor_programs_for(paths: &ToolboxPaths) -> SupervisorPrograms {
    let Some(bin) = paths
        .supervisorctl_bin
        .as_ref()
        .filter(|path| is_executable_file(path))
    else {
        return SupervisorPrograms {
            installed: false,
            items: Vec::new(),
            message: "未检测到 supervisorctl，请先安装 Supervisor".to_string(),
            install_plan: supervisor_install_plan(),
        };
    };
    match run_command(bin, &["status"], COMMAND_TIMEOUT_SECS).await {
        Ok(output) => {
            let items = parse_supervisor_status(&output.stdout);
            let message = if output.ok || output.code == Some(3) {
                String::new()
            } else if !output.stderr.trim().is_empty() {
                truncate_text(output.stderr.trim(), MAX_TEXT_CHARS)
            } else if items.is_empty() {
                "无法读取 Supervisor 程序列表".to_string()
            } else {
                String::new()
            };
            SupervisorPrograms {
                installed: true,
                items,
                message,
                install_plan: None,
            }
        }
        Err(error) => SupervisorPrograms {
            installed: true,
            items: Vec::new(),
            message: error,
            install_plan: None,
        },
    }
}

async fn supervisor_action_for(
    paths: &ToolboxPaths,
    name: &str,
    action: &str,
) -> Result<SupervisorActionData, AppError> {
    let Some(bin) = paths
        .supervisorctl_bin
        .as_ref()
        .filter(|path| is_executable_file(path))
    else {
        let mut error = AppError::api(
            StatusCode::BAD_REQUEST,
            "supervisor_not_installed",
            rust_i18n::t!("toolbox.supervisor_not_installed").to_string(),
        );
        if let Some(plan) = supervisor_install_plan() {
            error = error.with_detail(json!({"install_plan": plan}));
        }
        return Err(error);
    };
    let output = run_command(bin, &[action, name], 10)
        .await
        .map_err(|error| {
            AppError::api(
                StatusCode::BAD_GATEWAY,
                "supervisor_action_failed",
                rust_i18n::t!(
                    "toolbox.supervisor_action_failed",
                    action = action,
                    detail = error
                )
                .to_string(),
            )
        })?;
    let text = if !output.stdout.trim().is_empty() {
        output.stdout.trim().to_string()
    } else {
        output.stderr.trim().to_string()
    };
    if output.ok {
        Ok(SupervisorActionData {
            name: name.to_string(),
            action: action.to_string(),
            ok: true,
            message: if text.is_empty() {
                format!("已执行 {action} {name}")
            } else {
                truncate_text(&text, MAX_TEXT_CHARS)
            },
        })
    } else {
        let detail = if text.is_empty() {
            "未知错误".to_string()
        } else {
            truncate_text(&text, MAX_TEXT_CHARS)
        };
        Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "supervisor_action_failed",
            rust_i18n::t!(
                "toolbox.supervisor_action_failed",
                action = action,
                detail = detail
            )
            .to_string(),
        ))
    }
}

async fn supervisor_status(_access: FileAccess) -> Reply<SupervisorStatus> {
    let paths = ToolboxPaths::from_env();
    let data = supervisor_status_for(&paths).await;
    Ok(Json(ApiResponse { data }))
}

async fn supervisor_programs(_access: FileAccess) -> Reply<SupervisorPrograms> {
    let paths = ToolboxPaths::from_env();
    let data = supervisor_programs_for(&paths).await;
    Ok(Json(ApiResponse { data }))
}

async fn supervisor_action(
    access: FileAccess,
    raw_name: String,
    action: &'static str,
) -> Reply<SupervisorActionData> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result: Result<SupervisorActionData, AppError> = async {
        let name = validate_program_name(&raw_name)?;
        target = name.clone();
        detail = json!({"action": action});
        let paths = ToolboxPaths::from_env();
        let output = supervisor_action_for(&paths, &name, action).await?;
        detail["ok"] = json!(output.ok);
        Ok(output)
    }
    .await;
    let data = audited_run(
        &access,
        "supervisor",
        match action {
            "start" => "toolbox.supervisor.start",
            "stop" => "toolbox.supervisor.stop",
            _ => "toolbox.supervisor.restart",
        },
        &target,
        detail,
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

async fn supervisor_start(
    access: FileAccess,
    AxumPath(name): AxumPath<String>,
) -> Reply<SupervisorActionData> {
    supervisor_action(access, name, "start").await
}

async fn supervisor_stop(
    access: FileAccess,
    AxumPath(name): AxumPath<String>,
) -> Reply<SupervisorActionData> {
    supervisor_action(access, name, "stop").await
}

async fn supervisor_restart(
    access: FileAccess,
    AxumPath(name): AxumPath<String>,
) -> Reply<SupervisorActionData> {
    supervisor_action(access, name, "restart").await
}

// ---------------------------------------------------------------------------
// 系统配置：hosts 校验式编辑与受管 Swap 文件管理
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostsEntry {
    pub ip: String,
    pub hosts: Vec<String>,
    pub comment: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostsData {
    pub path: String,
    pub content: String,
    pub entries: Vec<HostsEntry>,
    pub size_bytes: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostsUpdateRequest {
    pub content: String,
}

fn valid_hosts_name(raw: &str) -> bool {
    (1..=253).contains(&raw.len())
        && !raw.starts_with('-')
        && !raw.ends_with('-')
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
}

fn parse_hosts_line(raw: &str) -> Result<Option<HostsEntry>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(None);
    }
    let (body, comment) = match raw.split_once('#') {
        Some((body, comment)) => (body, comment.trim()),
        None => (raw, ""),
    };
    let mut parts = body.split_whitespace();
    let Some(ip_raw) = parts.next() else {
        return Ok(None);
    };
    let Ok(ip) = ip_raw.parse::<IpAddr>() else {
        return Err("toolbox_hosts_invalid_ip");
    };
    let hosts: Vec<String> = parts.map(str::to_string).collect();
    if hosts.is_empty() {
        return Err("toolbox_hosts_invalid_line");
    }
    if !hosts.iter().all(|host| valid_hosts_name(host)) {
        return Err("toolbox_hosts_invalid_name");
    }
    Ok(Some(HostsEntry {
        ip: ip.to_string(),
        hosts,
        comment: comment.to_string(),
    }))
}

fn normalize_hosts_content(content: &str) -> String {
    content.replace("\r\n", "\n").replace('\r', "\n")
}

fn validate_hosts_content(content: &str) -> Result<Vec<HostsEntry>, AppError> {
    if content.len() > MAX_HOSTS_BYTES {
        return Err(invalid(
            "toolbox_hosts_too_large",
            format!("Hosts 内容超过 {MAX_HOSTS_BYTES} 字节上限"),
        ));
    }
    if content
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(invalid(
            "toolbox_hosts_invalid_char",
            "Hosts 内容包含非法控制字符",
        ));
    }
    let mut entries = Vec::new();
    for line in content.lines() {
        match parse_hosts_line(line) {
            Ok(Some(entry)) => entries.push(entry),
            Ok(None) => {}
            Err(code) => return Err(invalid(code, "Hosts 内容格式无效")),
        }
    }
    Ok(entries)
}

fn write_hosts_file(path: &Path, content: &str) -> Result<(), AppError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(invalid("toolbox_hosts_symlink", "拒绝写入符号链接"));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(invalid(
                "toolbox_hosts_invalid_path",
                "Hosts 路径不是普通文件",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(AppError::Io(error)),
    }
    let parent = path
        .parent()
        .ok_or_else(|| invalid("toolbox_hosts_invalid_path", "Hosts 路径无效"))?;
    let tmp = parent.join(format!(".hosts.tmp.{}", crate::auth::random_hex(8)));
    if let Err(error) = fs::write(&tmp, content) {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Io(error));
    }
    if let Err(error) = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)) {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Io(error));
    }
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        let _ = fs::remove_file(&tmp);
        return Err(invalid("toolbox_hosts_symlink", "拒绝写入符号链接"));
    }
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Io(error));
    }
    Ok(())
}

fn read_hosts_data(paths: &ToolboxPaths) -> Result<HostsData, AppError> {
    let content = match fs::read_to_string(&paths.hosts_file) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(AppError::Io(error)),
    };
    let entries = content
        .lines()
        .filter_map(|line| parse_hosts_line(line).ok().flatten())
        .collect();
    Ok(HostsData {
        path: paths.hosts_file.display().to_string(),
        size_bytes: content.len(),
        content,
        entries,
    })
}

fn update_hosts_for(paths: &ToolboxPaths, raw: &str) -> Result<HostsData, AppError> {
    let content = normalize_hosts_content(raw);
    let entries = validate_hosts_content(&content)?;
    write_hosts_file(&paths.hosts_file, &content)?;
    Ok(HostsData {
        path: paths.hosts_file.display().to_string(),
        size_bytes: content.len(),
        content,
        entries,
    })
}

async fn hosts_get(_access: FileAccess) -> Reply<HostsData> {
    let paths = ToolboxPaths::from_env();
    let data = read_hosts_data(&paths)?;
    Ok(Json(ApiResponse { data }))
}

async fn hosts_update(
    access: FileAccess,
    payload: Result<Json<HostsUpdateRequest>, JsonRejection>,
) -> Reply<HostsData> {
    let started = Instant::now();
    let paths = ToolboxPaths::from_env();
    let target = paths.hosts_file.display().to_string();
    let mut detail = json!({"path": target});
    let result: Result<HostsData, AppError> = async {
        let Json(request) = payload.map_err(bad_request)?;
        let data = update_hosts_for(&paths, &request.content)?;
        detail["entries"] = json!(data.entries.len());
        detail["size_bytes"] = json!(data.size_bytes);
        Ok(data)
    }
    .await;
    let data = audited_run(
        &access,
        "system",
        "toolbox.hosts.update",
        &target,
        detail,
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapDevice {
    pub path: String,
    pub kind: String,
    pub size_bytes: u64,
    pub used_bytes: u64,
    pub priority: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapStatus {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub managed_path: String,
    pub managed_active: bool,
    pub tools_available: bool,
    pub devices: Vec<SwapDevice>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwapCreateRequest {
    pub size_mb: i64,
}

fn parse_kib_value(raw: &str) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .map(|value| value.saturating_mul(1024))
}

fn parse_meminfo_swap(raw: &str) -> (u64, u64) {
    let mut total = 0u64;
    let mut free = 0u64;
    for line in raw.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let number = value.split_whitespace().next().unwrap_or("");
        match key.trim() {
            "SwapTotal" => total = parse_kib_value(number).unwrap_or(0),
            "SwapFree" => free = parse_kib_value(number).unwrap_or(0),
            _ => {}
        }
    }
    (total, free.min(total))
}

fn parse_swaps(raw: &str) -> Vec<SwapDevice> {
    let mut devices = Vec::new();
    for line in raw.lines().skip(1) {
        let mut parts = line.split_whitespace();
        let (Some(path), Some(kind), Some(size), Some(used), Some(priority)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let (Some(size_bytes), Some(used_bytes), Ok(priority)) = (
            parse_kib_value(size),
            parse_kib_value(used),
            priority.parse::<i32>(),
        ) else {
            continue;
        };
        devices.push(SwapDevice {
            path: path.to_string(),
            kind: kind.to_string(),
            size_bytes,
            used_bytes,
            priority,
        });
    }
    devices
}

fn swap_tools_available(paths: &ToolboxPaths) -> bool {
    [&paths.fallocate_bin, &paths.mkswap_bin, &paths.swapon_bin]
        .iter()
        .all(|bin| bin.as_ref().is_some_and(|path| is_executable_file(path)))
}

async fn swap_status_for(paths: &ToolboxPaths) -> SwapStatus {
    let meminfo = fs::read_to_string(&paths.meminfo_file).unwrap_or_default();
    let swaps = fs::read_to_string(&paths.swaps_file).unwrap_or_default();
    let (total_bytes, free_bytes) = parse_meminfo_swap(&meminfo);
    let used_bytes = total_bytes.saturating_sub(free_bytes);
    let devices = parse_swaps(&swaps);
    let managed_path = paths.swap_file.display().to_string();
    let managed_active = devices.iter().any(|device| device.path == managed_path);
    SwapStatus {
        total_bytes,
        used_bytes,
        free_bytes,
        managed_path,
        managed_active,
        tools_available: swap_tools_available(paths),
        devices,
    }
}

async fn run_swap_step(program: &Path, args: &[&str], step: &str) -> Result<(), AppError> {
    match run_command(program, args, CLEANUP_COMMAND_TIMEOUT_SECS).await {
        Ok(output) if output.ok => Ok(()),
        Ok(output) => Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "toolbox_swap_create_failed",
            format!(
                "{step} 失败（退出码 {}），已清理残留文件",
                output.code.unwrap_or(-1)
            ),
        )),
        Err(error) => Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "toolbox_swap_create_failed",
            format!("{step} 执行失败：{}", truncate_text(&error, 120)),
        )),
    }
}

fn cleanup_managed_swap_file(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
            let _ = fs::remove_file(path);
        }
        _ => {}
    }
}

async fn create_swap_for(paths: &ToolboxPaths, size_mb: i64) -> Result<SwapStatus, AppError> {
    if !(MIN_SWAP_MB..=MAX_SWAP_MB).contains(&size_mb) {
        return Err(invalid(
            "toolbox_swap_invalid_size",
            format!("Swap 容量必须为 {MIN_SWAP_MB}-{MAX_SWAP_MB} MB"),
        ));
    }
    let (Some(fallocate), Some(mkswap), Some(swapon)) = (
        paths.fallocate_bin.as_ref(),
        paths.mkswap_bin.as_ref(),
        paths.swapon_bin.as_ref(),
    ) else {
        return Err(invalid(
            "toolbox_swap_tools_missing",
            "缺少 fallocate / mkswap / swapon 工具",
        ));
    };
    let status = swap_status_for(paths).await;
    if status.managed_active {
        return Err(invalid("toolbox_swap_active", "受管 Swap 已处于激活状态"));
    }
    if fs::symlink_metadata(&paths.swap_file).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(invalid("toolbox_swap_symlink", "拒绝操作符号链接路径"));
    }
    if fs::symlink_metadata(&paths.swap_file).is_ok() {
        return Err(invalid("swap_exists", "受管 Swap 文件已存在"));
    }
    let path = paths.swap_file.display().to_string();
    let size = format!("{size_mb}M");
    let result: Result<(), AppError> = async {
        run_swap_step(fallocate, &["-l", &size, &path], "fallocate").await?;
        if let Err(error) = fs::set_permissions(&paths.swap_file, fs::Permissions::from_mode(0o600))
        {
            return Err(AppError::api(
                StatusCode::BAD_GATEWAY,
                "toolbox_swap_create_failed",
                format!("设置 Swap 文件权限失败：{error}"),
            ));
        }
        run_swap_step(mkswap, &[&path], "mkswap").await?;
        run_swap_step(swapon, &[&path], "swapon").await?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        cleanup_managed_swap_file(&paths.swap_file);
        return Err(error);
    }
    Ok(swap_status_for(paths).await)
}

async fn remove_swap_for(paths: &ToolboxPaths) -> Result<SwapStatus, AppError> {
    if fs::symlink_metadata(&paths.swap_file).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(invalid("toolbox_swap_symlink", "拒绝操作符号链接路径"));
    }
    let status = swap_status_for(paths).await;
    let exists = fs::symlink_metadata(&paths.swap_file).is_ok();
    if !status.managed_active && !exists {
        return Err(invalid("swap_not_found", "未找到受管 Swap"));
    }
    let path = paths.swap_file.display().to_string();
    if status.managed_active {
        let Some(swapoff) = paths
            .swapoff_bin
            .as_ref()
            .filter(|bin| is_executable_file(bin))
        else {
            return Err(invalid("toolbox_swap_tools_missing", "缺少 swapoff 工具"));
        };
        match run_command(swapoff, &[&path], CLEANUP_COMMAND_TIMEOUT_SECS).await {
            Ok(output) if output.ok => {}
            Ok(output) => {
                return Err(AppError::api(
                    StatusCode::BAD_GATEWAY,
                    "toolbox_swap_remove_failed",
                    format!("swapoff 失败（退出码 {}）", output.code.unwrap_or(-1)),
                ));
            }
            Err(error) => {
                return Err(AppError::api(
                    StatusCode::BAD_GATEWAY,
                    "toolbox_swap_remove_failed",
                    format!("swapoff 执行失败：{}", truncate_text(&error, 120)),
                ));
            }
        }
    }
    match fs::symlink_metadata(&paths.swap_file) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(invalid("toolbox_swap_symlink", "拒绝操作符号链接路径"));
        }
        Ok(meta) if meta.is_file() => {
            fs::remove_file(&paths.swap_file).map_err(AppError::Io)?;
        }
        Ok(_) => {
            return Err(invalid(
                "toolbox_swap_invalid_path",
                "受管 Swap 路径不是普通文件",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(AppError::Io(error)),
    }
    Ok(swap_status_for(paths).await)
}

async fn swap_status(_access: FileAccess) -> Reply<SwapStatus> {
    let paths = ToolboxPaths::from_env();
    let data = swap_status_for(&paths).await;
    Ok(Json(ApiResponse { data }))
}

async fn swap_create(
    access: FileAccess,
    payload: Result<Json<SwapCreateRequest>, JsonRejection>,
) -> Reply<SwapStatus> {
    let started = Instant::now();
    let paths = ToolboxPaths::from_env();
    let target = paths.swap_file.display().to_string();
    let mut detail = json!({"path": target});
    let result: Result<SwapStatus, AppError> = async {
        let Json(request) = payload.map_err(bad_request)?;
        detail["size_mb"] = json!(request.size_mb);
        let data = create_swap_for(&paths, request.size_mb).await?;
        detail["total_bytes"] = json!(data.total_bytes);
        Ok(data)
    }
    .await;
    let data = audited_run(
        &access,
        "system",
        "toolbox.swap.create",
        &target,
        detail,
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

async fn swap_remove(access: FileAccess) -> Reply<SwapStatus> {
    let started = Instant::now();
    let paths = ToolboxPaths::from_env();
    let target = paths.swap_file.display().to_string();
    let result = remove_swap_for(&paths).await;
    let data = audited_run(
        &access,
        "system",
        "toolbox.swap.remove",
        &target,
        json!({"path": target}),
        started,
        result,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    use tokio::net::TcpListener;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "zaook-toolbox-{tag}-{}",
            crate::auth::random_hex(6)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn blank_paths(root: &Path) -> ToolboxPaths {
        ToolboxPaths {
            tmp_dir: root.join("tmp"),
            var_log_dir: root.join("var/log"),
            apt_cache_dir: root.join("var/cache/apt/archives"),
            journal_dir: root.join("var/log/journal"),
            resolv_conf: root.join("resolv.conf"),
            traceroute_bin: None,
            traceroute6_bin: None,
            journalctl_bin: None,
            apt_get_bin: None,
            dpkg_query_bin: None,
            supervisorctl_bin: None,
            systemctl_bin: None,
            supervisor_service: "supervisor".to_string(),
            hosts_file: root.join("hosts"),
            meminfo_file: root.join("meminfo"),
            swaps_file: root.join("swaps"),
            swap_file: root.join("swapfile"),
            fallocate_bin: None,
            mkswap_bin: None,
            swapon_bin: None,
            swapoff_bin: None,
        }
    }

    #[test]
    fn validates_hosts_domains_and_program_names() {
        assert_eq!(validate_host("example.com").unwrap(), "example.com");
        assert_eq!(
            validate_host("Sub-Domain.Example.COM.").unwrap(),
            "sub-domain.example.com"
        );
        assert_eq!(validate_host("127.0.0.1").unwrap(), "127.0.0.1");
        assert_eq!(validate_host("::1").unwrap(), "::1");
        for bad in [
            "",
            " ",
            "example.com;rm -rf /",
            "$(id)",
            "`id`",
            "example.com && id",
            "http://example.com",
            "example.com/path",
            "user@example.com",
            "-bad.example.com",
            "bad-.example.com",
            "example..com",
            "exa mple.com",
            "a\nb",
            "example.com\0",
        ] {
            assert!(validate_host(bad).is_err(), "should reject {bad:?}");
        }
        let long_label = "a".repeat(64);
        assert!(validate_host(&format!("{long_label}.com")).is_err());
        let long_host = format!("{}.com", vec!["abcdefghij"; 30].join("."));
        assert!(validate_host(&long_host).is_err());

        assert_eq!(validate_domain("example.com").unwrap(), "example.com");
        assert!(validate_domain("127.0.0.1").is_err());
        assert!(validate_domain("::1").is_err());

        assert!(validate_program_name("web").is_ok());
        assert!(validate_program_name("group:worker_1").is_ok());
        for bad in ["", "-x", "web worker", "web/worker", "web;id", "web$(id)"] {
            assert!(validate_program_name(bad).is_err(), "should reject {bad:?}");
        }
        assert!(validate_hops(0).is_err());
        assert!(validate_hops(31).is_err());
        assert!(validate_hops(30).is_ok());
        assert!(validate_trace_timeout(0).is_err());
        assert!(validate_trace_timeout(6).is_err());
        assert!(validate_timeout(0).is_err());
        assert!(validate_timeout(11).is_err());
    }

    #[tokio::test]
    async fn port_check_reports_reachable_and_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = tokio::spawn(async move {
            let _ = listener.accept().await;
        });
        let result = port_check("127.0.0.1", port, 2).await;
        assert!(result.reachable);
        assert_eq!(result.resolved_address, "127.0.0.1");
        assert!(result.latency_ms >= 0.0);
        assert_eq!(result.port, port);
        accept.await.unwrap();

        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);
        let result = port_check("127.0.0.1", closed_port, 1).await;
        assert!(!result.reachable);
        assert!(result.message.contains("失败") || result.message.contains("超时"));
    }

    fn encode_test_name(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.split('.') {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn build_test_response(id: u16, qtype: u16, rtype: u16, rdata: &[u8]) -> Vec<u8> {
        let query = build_dns_query(0, "example.com", qtype).unwrap();
        let mut out = Vec::new();
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&0x8180u16.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&query[12..]);
        out.extend_from_slice(&[0xC0, 0x0C]);
        out.extend_from_slice(&rtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&60u32.to_be_bytes());
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(rdata);
        out
    }

    #[tokio::test]
    async fn resolves_dns_records_from_local_udp_server() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut buffer = [0u8; 1024];
            for _ in 0..4 {
                let (size, peer) = server.recv_from(&mut buffer).await.unwrap();
                let id = u16::from_be_bytes([buffer[0], buffer[1]]);
                let qtype = u16::from_be_bytes([buffer[size - 4], buffer[size - 3]]);
                let (rtype, rdata): (u16, Vec<u8>) = match qtype {
                    DNS_TYPE_A => (DNS_TYPE_A, vec![93, 184, 216, 34]),
                    DNS_TYPE_AAAA => (
                        DNS_TYPE_AAAA,
                        Ipv6Addr::new(0x2606, 0x2800, 0x0220, 1, 0x0248, 0x1893, 0x25c8, 0x1946)
                            .octets()
                            .to_vec(),
                    ),
                    DNS_TYPE_CNAME => (DNS_TYPE_CNAME, encode_test_name("alias.example.com")),
                    DNS_TYPE_TXT => {
                        let text = b"v=spf1 -all";
                        let mut rdata = vec![text.len() as u8];
                        rdata.extend_from_slice(text);
                        (DNS_TYPE_TXT, rdata)
                    }
                    _ => (DNS_TYPE_A, vec![0, 0, 0, 0]),
                };
                let response = build_test_response(id, qtype, rtype, &rdata);
                server.send_to(&response, peer).await.unwrap();
            }
        });
        let result = resolve_with_servers("example.com", 2, &[addr]).await;
        task.await.unwrap();
        assert!(result.resolved);
        assert_eq!(result.a, vec!["93.184.216.34"]);
        assert_eq!(result.aaaa, vec!["2606:2800:220:1:248:1893:25c8:1946"]);
        assert_eq!(result.cname, vec!["alias.example.com"]);
        assert_eq!(result.txt, vec!["v=spf1 -all"]);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.server, addr.to_string());
    }

    #[test]
    fn parses_resolv_conf_and_sizes() {
        let servers = parse_resolv_conf(
            "# comment\nnameserver 1.1.1.1\nsearch example.com\nnameserver 2606:4700:4700::1111\nnameserver 1.1.1.1\n",
        );
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0], "1.1.1.1:53".parse::<SocketAddr>().unwrap());
        assert_eq!(
            servers[1],
            "[2606:4700:4700::1111]:53".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            parse_size_bytes("Archived and active journals take up 1.5M in the file system."),
            Some(1_572_864)
        );
        assert_eq!(parse_size_bytes("12.3G"), Some(13_207_024_435));
        assert_eq!(parse_size_bytes("512B"), Some(512));
        assert_eq!(parse_size_bytes("no number here"), None);
    }

    #[tokio::test]
    async fn parses_and_runs_traceroute_with_fixed_args() {
        let raw = "traceroute to example.com (93.184.216.34), 30 hops max, 60 byte packets\n 1  _gateway (192.168.1.1)  0.512 ms  0.480 ms  0.470 ms\n 2  * * *\n 3  93.184.216.34  12.3 ms\n";
        let hops = parse_trace_output(raw, 30);
        assert_eq!(hops.len(), 3);
        assert_eq!(hops[0].hop, 1);
        assert!(hops[0].hosts.contains(&"192.168.1.1".to_string()));
        assert_eq!(hops[0].rtt_ms, vec![0.51, 0.48, 0.47]);
        assert!(hops[1].hosts.is_empty());
        assert_eq!(hops[2].hosts, vec!["93.184.216.34"]);
        assert_eq!(hops[2].rtt_ms, vec![12.3]);

        let root = temp_root("trace");
        let script = write_script(
            &root,
            "traceroute",
            "printf 'traceroute to example.com\\n 1  192.0.2.1  1.25 ms\\n 2  192.0.2.2  2.5 ms\\n'",
        );
        let mut paths = blank_paths(&root);
        paths.traceroute_bin = Some(script);
        let result = run_trace(&paths, "example.com", 30, 1).await;
        assert!(result.available);
        assert!(!result.timed_out);
        assert_eq!(result.hops.len(), 2);
        assert_eq!(result.hops[0].hosts, vec!["192.0.2.1"]);
        assert_eq!(result.hops[0].rtt_ms, vec![1.25]);

        let mut missing = blank_paths(&root);
        missing.traceroute_bin = None;
        let result = run_trace(&missing, "example.com", 30, 1).await;
        assert!(!result.available);
        assert!(result.message.contains("traceroute"));
        fs::remove_dir_all(root).unwrap();
    }

    fn set_old_mtime(path: &Path, age: Duration) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    #[tokio::test]
    async fn cleanup_preview_and_execution_stay_within_allowlist() {
        let root = temp_root("cleanup");
        let paths = blank_paths(&root);
        fs::create_dir_all(&paths.apt_cache_dir).unwrap();
        fs::write(paths.apt_cache_dir.join("demo.deb"), vec![7u8; 2048]).unwrap();
        fs::create_dir_all(&paths.tmp_dir).unwrap();
        let stale = paths.tmp_dir.join("stale.tmp");
        fs::write(&stale, vec![1u8; 1024]).unwrap();
        set_old_mtime(&stale, Duration::from_secs(48 * 3600));
        let protected = paths.tmp_dir.join("systemd-private-keep");
        fs::write(&protected, vec![1u8; 512]).unwrap();
        set_old_mtime(&protected, Duration::from_secs(48 * 3600));
        let fresh = paths.tmp_dir.join("fresh.tmp");
        fs::write(&fresh, vec![1u8; 256]).unwrap();
        fs::create_dir_all(&paths.var_log_dir).unwrap();
        let rotated = paths.var_log_dir.join("syslog.1");
        fs::write(&rotated, vec![2u8; 600]).unwrap();
        let active = paths.var_log_dir.join("app.log");
        fs::write(&active, vec![3u8; 400]).unwrap();
        let wtmp = paths.var_log_dir.join("wtmp");
        fs::write(&wtmp, vec![4u8; 300]).unwrap();
        set_old_mtime(&wtmp, Duration::from_secs(48 * 3600));

        let preview = build_cleanup_preview(&paths);
        assert_eq!(preview.items.len(), 5);
        let apt = preview
            .items
            .iter()
            .find(|item| item.id == "apt_cache")
            .unwrap();
        assert_eq!(apt.bytes, 2048);
        assert_eq!(apt.files, 1);
        let tmp = preview.items.iter().find(|item| item.id == "tmp").unwrap();
        assert_eq!(tmp.bytes, 1024);
        let logs = preview
            .items
            .iter()
            .find(|item| item.id == "var_log")
            .unwrap();
        assert_eq!(logs.bytes, 600);
        let journal = preview
            .items
            .iter()
            .find(|item| item.id == "journal")
            .unwrap();
        assert!(!journal.available);
        let orphans = preview
            .items
            .iter()
            .find(|item| item.id == "orphan_packages")
            .unwrap();
        assert!(!orphans.available);

        let tmp_result = execute_cleanup_item(&paths, CleanupKind::Tmp).await;
        assert!(tmp_result.ok);
        assert_eq!(tmp_result.freed_bytes, 1024);
        assert!(!stale.exists());
        assert!(protected.exists());
        assert!(fresh.exists());

        let log_result = execute_cleanup_item(&paths, CleanupKind::VarLog).await;
        assert!(log_result.ok);
        assert_eq!(log_result.freed_bytes, 600);
        assert!(!rotated.exists());
        assert!(active.exists());
        assert!(wtmp.exists());

        let script = write_script(
            &root,
            "apt-get-fake",
            &format!(
                "if [ \"${{1:-}}\" = clean ]; then rm -f '{}'; fi",
                paths.apt_cache_dir.join("demo.deb").display()
            ),
        );
        let mut paths_with_apt = paths.clone();
        paths_with_apt.apt_get_bin = Some(script);
        let apt_result = execute_cleanup_item(&paths_with_apt, CleanupKind::AptCache).await;
        assert!(apt_result.ok, "{}", apt_result.message);
        assert_eq!(apt_result.freed_bytes, 2048);

        let journal_result = execute_cleanup_item(&paths, CleanupKind::Journal).await;
        assert!(!journal_result.ok);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn supervisor_detects_install_plan_and_manages_programs_with_fake_cli() {
        let root = temp_root("supervisor");
        let missing = blank_paths(&root);
        let status = supervisor_status_for(&missing).await;
        assert!(!status.installed);
        let plan = status.install_plan.unwrap();
        assert_eq!(plan.app_id, "sys.supervisor");
        assert_eq!(plan.action, "install");
        assert!(plan.steps.iter().any(|step| step.contains("supervisor")));
        let programs = supervisor_programs_for(&missing).await;
        assert!(!programs.installed);
        assert!(programs.install_plan.is_some());
        let error = supervisor_action_for(&missing, "web", "start")
            .await
            .unwrap_err();
        assert_eq!(error.code(), "supervisor_not_installed");

        let script = write_script(
            &root,
            "supervisorctl",
            r#"
case "$1" in
  version) echo "4.2.5" ;;
  status)
    echo "web    RUNNING   pid 100, uptime 0:10:00"
    echo "worker STOPPED   Not started"
    exit 3 ;;
  start|stop|restart) echo "$2: $1" ;;
  *) echo "unknown command" >&2; exit 1 ;;
esac
"#,
        );
        let mut paths = blank_paths(&root);
        paths.supervisorctl_bin = Some(script);
        let status = supervisor_status_for(&paths).await;
        assert!(status.installed);
        assert_eq!(status.version, "4.2.5");
        assert!(status.install_plan.is_none());
        let programs = supervisor_programs_for(&paths).await;
        assert!(programs.installed);
        assert_eq!(programs.items.len(), 2);
        assert_eq!(programs.items[0].name, "web");
        assert_eq!(programs.items[0].state, "RUNNING");
        assert_eq!(programs.items[1].name, "worker");
        assert_eq!(programs.items[1].state, "STOPPED");
        assert!(programs.message.is_empty());
        let action = supervisor_action_for(&paths, "web", "restart")
            .await
            .unwrap();
        assert!(action.ok);
        assert_eq!(action.action, "restart");
        assert!(action.message.contains("web: restart"));
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn cleanup_parser_extracts_autoremove_packages_and_sizes() {
        let raw = "Reading package lists...\nBuilding dependency tree...\nThe following packages will be REMOVED:\n  libfoo1 libbar2\nRemv libfoo1 [1.0]\nRemv libbar2 [2.0]\n";
        let packages = parse_autoremove_packages(raw);
        assert_eq!(packages, vec!["libfoo1", "libbar2"]);
        let sizes = parse_installed_sizes("libfoo1\t100\nlibbar2\t250\n");
        assert_eq!(sizes.get("libfoo1"), Some(&102_400));
        assert_eq!(sizes.get("libbar2"), Some(&256_000));
    }

    // 使用真实路由、会话与中间件验证鉴权、模块门控、审计与 toolbox_runs。
    struct TestApp {
        state: crate::api::AppState,
        addr: SocketAddr,
    }

    const ADMIN: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";
    const VIEWER: &str = "Cookie: zaook_session=viewsess\r\nX-CSRF-Token: csrf\r\n";

    impl TestApp {
        async fn new() -> Self {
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
            let viewer = db
                .create_user_with_role("viewer".into(), "!".into(), "viewer", now)
                .await
                .unwrap();
            db.create_session(
                viewer,
                crate::auth::sha256_hex("viewsess"),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
            let mut cfg = crate::config::Config::default();
            cfg.storage.db_path = env::temp_dir()
                .join(format!("zaook-toolbox-http-{}", crate::auth::random_hex(6)))
                .join("zaook.db");
            let state = crate::api::AppState::new(
                cfg,
                "zaook.toml".into(),
                db,
                crate::metrics::MetricsHub::new(),
            )
            .await
            .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = crate::api_router(state.clone());
            tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            Self { state, addr }
        }

        async fn request(
            &self,
            method: &str,
            path: &str,
            headers: &str,
            body: &str,
            expected: u16,
        ) -> Value {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let request = format!(
                "{method} /api/v1{path} HTTP/1.1\r\nHost: localhost\r\n{headers}\
                 Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            let (head, data) = response.split_once("\r\n\r\n").unwrap();
            assert!(
                head.starts_with(&format!("HTTP/1.1 {expected} ")),
                "{method} {path}: {response}"
            );
            serde_json::from_str(data).unwrap()
        }
    }

    #[tokio::test]
    async fn http_routes_enforce_validation_permissions_module_guard_and_audit() {
        let app = TestApp::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = tokio::spawn(async move {
            let _ = listener.accept().await;
        });
        let ok = app
            .request(
                "POST",
                "/toolbox/network/port",
                ADMIN,
                &json!({"host": "127.0.0.1", "port": port, "timeout": 2}).to_string(),
                200,
            )
            .await;
        assert_eq!(ok["data"]["reachable"], true);
        assert_eq!(ok["data"]["resolved_address"], "127.0.0.1");
        accept.await.unwrap();

        let injected = app
            .request(
                "POST",
                "/toolbox/network/port",
                ADMIN,
                &json!({"host": "127.0.0.1; touch /tmp/zaook-pwn", "port": 80, "timeout": 1})
                    .to_string(),
                400,
            )
            .await;
        assert_eq!(injected["error"]["code"], "toolbox_invalid_host");

        let dns_ip = app
            .request(
                "POST",
                "/toolbox/network/dns",
                ADMIN,
                &json!({"domain": "127.0.0.1"}).to_string(),
                400,
            )
            .await;
        assert_eq!(dns_ip["error"]["code"], "toolbox_invalid_domain");

        let trace_inject = app
            .request(
                "POST",
                "/toolbox/network/trace",
                ADMIN,
                &json!({"target": "example.com;id", "max_hops": 30, "timeout": 1}).to_string(),
                400,
            )
            .await;
        assert_eq!(trace_inject["error"]["code"], "toolbox_invalid_host");

        let status = app
            .request("GET", "/toolbox/supervisor/status", ADMIN, "", 200)
            .await;
        assert!(status["data"]["installed"].is_boolean());
        if status["data"]["installed"] == false {
            assert_eq!(status["data"]["install_plan"]["app_id"], "sys.supervisor");
            assert_eq!(status["data"]["install_plan"]["action"], "install");
        }
        let programs = app
            .request("GET", "/toolbox/supervisor/programs", ADMIN, "", 200)
            .await;
        assert!(programs["data"]["items"].is_array());

        let bad_program = app
            .request(
                "POST",
                "/toolbox/supervisor/programs/bad%20name/start",
                ADMIN,
                "",
                400,
            )
            .await;
        assert_eq!(bad_program["error"]["code"], "toolbox_invalid_program");

        let no_confirm = app
            .request(
                "POST",
                "/toolbox/cleanup",
                ADMIN,
                &json!({"items": ["tmp"], "confirm": false}).to_string(),
                400,
            )
            .await;
        assert_eq!(no_confirm["error"]["code"], "confirm_required");
        let bad_item = app
            .request(
                "POST",
                "/toolbox/cleanup",
                ADMIN,
                &json!({"items": ["/etc"], "confirm": true}).to_string(),
                400,
            )
            .await;
        assert_eq!(bad_item["error"]["code"], "toolbox_cleanup_invalid_item");

        // viewer 仅可读，写操作被拒绝。
        let viewer_status = app
            .request("GET", "/toolbox/supervisor/status", VIEWER, "", 200)
            .await;
        assert!(viewer_status["data"]["installed"].is_boolean());
        let viewer_preview = app
            .request("GET", "/toolbox/cleanup/preview", VIEWER, "", 200)
            .await;
        assert_eq!(viewer_preview["data"]["items"].as_array().unwrap().len(), 5);
        let viewer_post = app
            .request(
                "POST",
                "/toolbox/network/port",
                VIEWER,
                &json!({"host": "127.0.0.1", "port": port, "timeout": 1}).to_string(),
                403,
            )
            .await;
        assert_eq!(viewer_post["error"]["code"], "forbidden");

        // 模块停用后路由立即被拦截。
        app.state
            .modules
            .change(&app.state, "toolbox", crate::modules::Change::Disable)
            .await
            .unwrap();
        let disabled = app
            .request("GET", "/toolbox/supervisor/status", ADMIN, "", 403)
            .await;
        assert_eq!(disabled["error"]["code"], "module_disabled");
        assert_eq!(disabled["error"]["detail"]["module"], "toolbox");

        let (rows, _) = app
            .state
            .db
            .list_audit(1, 50, Some("toolbox.".into()))
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|row| { row.action == "toolbox.network.port" && row.result == "success" })
        );
        assert!(
            rows.iter()
                .any(|row| { row.action == "toolbox.network.port" && row.result == "failure" })
        );
        assert!(
            rows.iter()
                .all(|row| !row.detail.contains("zaook-pwn") && !row.target.contains("zaook-pwn"))
        );
        let runs = app.state.db.list_toolbox_runs(50).await.unwrap();
        assert!(runs.iter().any(|run| {
            run.kind == "network" && run.action == "toolbox.network.port" && run.result == "success"
        }));
    }

    #[test]
    fn supervisor_status_ignores_error_lines() {
        let raw = "\
error: could not connect to server
unix:///run/supervisor.sock no such file
alpha RUNNING pid 123, uptime 1:00:00
beta FATAL Exited too quickly
";
        let items = super::parse_supervisor_status(raw);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "alpha");
        assert_eq!(items[0].state, "RUNNING");
        assert_eq!(items[1].name, "beta");
        assert_eq!(items[1].state, "FATAL");
    }

    #[test]
    fn dns_response_filters_records_by_requested_qtype() {
        let mut packet = vec![0u8; 12];
        packet[0] = 0x12;
        packet[1] = 0x34;
        packet[2] = 0x81;
        packet[3] = 0x80; // response, no error
        packet[5] = 1; // qdcount
        packet[7] = 2; // ancount
        // Question: "a.test" QTYPE=A
        packet.extend_from_slice(&[1, b'a', 4, b't', b'e', b's', b't', 0, 0, 1, 0, 1]);
        // Answer 1: A 1.2.3.4
        packet.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 1, 2, 3, 4]);
        // Answer 2: TXT "noise"
        let mut txt = vec![5, b'n', b'o', b'i', b's', b'e'];
        packet.extend_from_slice(&[0xC0, 0x0C, 0, 16, 0, 1, 0, 0, 0, 60]);
        packet.extend_from_slice(&(txt.len() as u16).to_be_bytes());
        packet.append(&mut txt);

        let answer = super::parse_dns_response(&packet, 0x1234, 1).unwrap();
        assert_eq!(answer.records, vec!["1.2.3.4"]);
        let txt_answer = super::parse_dns_response(&packet, 0x1234, 16).unwrap();
        assert_eq!(txt_answer.records, vec!["noise"]);
        assert!(
            super::parse_dns_response(&packet, 0x1234, 28)
                .unwrap()
                .records
                .is_empty()
        );
    }

    #[test]
    fn hosts_parsing_and_atomic_update_reject_invalid_content() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::fs::symlink;

        let root = temp_root("hosts");
        let mut paths = blank_paths(&root);
        paths.hosts_file = root.join("etc").join("hosts");
        fs::create_dir_all(paths.hosts_file.parent().unwrap()).unwrap();

        let missing = read_hosts_data(&paths).unwrap();
        assert_eq!(missing.content, "");
        assert!(missing.entries.is_empty());
        assert_eq!(missing.size_bytes, 0);
        assert_eq!(missing.path, paths.hosts_file.display().to_string());

        let raw = "# static mappings\r\n\
                   127.0.0.1 localhost localhost.localdomain # loopback\r\n\
                   ::1 ip6-localhost\t# ipv6\n\
                   \n\
                   192.168.1.10 app.internal # app\n";
        let updated = update_hosts_for(&paths, raw).unwrap();
        assert_eq!(updated.entries.len(), 3);
        assert_eq!(updated.entries[0].ip, "127.0.0.1");
        assert_eq!(
            updated.entries[0].hosts,
            vec!["localhost", "localhost.localdomain"]
        );
        assert_eq!(updated.entries[0].comment, "loopback");
        assert_eq!(updated.entries[1].ip, "::1");
        assert_eq!(updated.entries[1].hosts, vec!["ip6-localhost"]);
        assert_eq!(updated.entries[1].comment, "ipv6");
        assert_eq!(updated.entries[2].ip, "192.168.1.10");
        assert_eq!(updated.entries[2].hosts, vec!["app.internal"]);
        assert!(!updated.content.contains('\r'));
        assert_eq!(updated.size_bytes, updated.content.len());
        assert_eq!(
            fs::read_to_string(&paths.hosts_file).unwrap(),
            updated.content
        );
        assert_eq!(
            fs::metadata(&paths.hosts_file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        assert_eq!(
            fs::read_dir(paths.hosts_file.parent().unwrap())
                .unwrap()
                .count(),
            1,
            "temporary file must be cleaned up"
        );
        assert_eq!(read_hosts_data(&paths).unwrap(), updated);

        let cases = [
            ("999.1.1.1 bad\n", "toolbox_hosts_invalid_ip"),
            ("1.2.3.4.5 bad\n", "toolbox_hosts_invalid_ip"),
            ("127.0.0.1\n", "toolbox_hosts_invalid_line"),
            ("127.0.0.1 -bad\n", "toolbox_hosts_invalid_name"),
            ("127.0.0.1 bad-\n", "toolbox_hosts_invalid_name"),
            ("127.0.0.1 bad_name\n", "toolbox_hosts_invalid_name"),
            ("127.0.0.1 localhost\0\n", "toolbox_hosts_invalid_char"),
            (
                "127.0.0.1 localhost\u{0007}\n",
                "toolbox_hosts_invalid_char",
            ),
            (
                "127.0.0.1 localhost\u{007f}\n",
                "toolbox_hosts_invalid_char",
            ),
            (
                &format!("127.0.0.1 {}\n", "a".repeat(MAX_HOSTS_BYTES)),
                "toolbox_hosts_too_large",
            ),
        ];
        for (bad, expected) in cases {
            let error = update_hosts_for(&paths, bad).unwrap_err();
            assert_eq!(error.code(), expected, "input {bad:?}");
        }
        assert_eq!(
            fs::read_to_string(&paths.hosts_file).unwrap(),
            updated.content
        );

        let link = root.join("hosts-link");
        symlink(&paths.hosts_file, &link).unwrap();
        let mut linked = paths.clone();
        linked.hosts_file = link;
        let error = update_hosts_for(&linked, "10.0.0.1 evil.test\n").unwrap_err();
        assert_eq!(error.code(), "toolbox_hosts_symlink");
        assert_eq!(
            fs::read_to_string(&paths.hosts_file).unwrap(),
            updated.content
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_meminfo_and_swaps_as_bytes() {
        let (total, free) = parse_meminfo_swap(
            "MemTotal:       8000000 kB\nSwapTotal:       2097152 kB\nSwapFree:        1994248 kB\n",
        );
        assert_eq!(total, 2097152 * 1024);
        assert_eq!(free, 1994248 * 1024);
        assert_eq!(total - free, 102904 * 1024);

        let devices = parse_swaps(
            "Filename\t\t\t\tType\t\tSize\tUsed\tPriority\n\
             /dev/sdc                               partition\t2097148\t102536\t-2\n\
             /swapfile                              file\t\t524284\t0\t-3\n",
        );
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].path, "/dev/sdc");
        assert_eq!(devices[0].kind, "partition");
        assert_eq!(devices[0].size_bytes, 2097148 * 1024);
        assert_eq!(devices[0].used_bytes, 102536 * 1024);
        assert_eq!(devices[0].priority, -2);
        assert_eq!(devices[1].kind, "file");
        assert_eq!(devices[1].size_bytes, 524284 * 1024);
    }

    fn swap_test_paths(root: &Path) -> ToolboxPaths {
        let paths = blank_paths(root);
        fs::write(
            &paths.meminfo_file,
            "SwapTotal:       2097152 kB\nSwapFree:        1994248 kB\n",
        )
        .unwrap();
        fs::write(
            &paths.swaps_file,
            "Filename\t\t\t\tType\t\tSize\tUsed\tPriority\n\
             /dev/sdc                               partition\t2097148\t102536\t-2\n",
        )
        .unwrap();
        paths
    }

    fn install_fake_swap_tools(root: &Path, paths: &mut ToolboxPaths) {
        let swaps = paths.swaps_file.display();
        paths.fallocate_bin = Some(write_script(
            root,
            "fallocate",
            "[ \"$1\" = -l ] || exit 2\ncase \"$2\" in *M) ;; *) exit 2 ;; esac\n: > \"$3\"",
        ));
        paths.mkswap_bin = Some(write_script(
            root,
            "mkswap",
            "[ -f \"$1\" ] || exit 3\necho SWAPSPACE2 >> \"$1\"",
        ));
        paths.swapon_bin = Some(write_script(
            root,
            "swapon",
            &format!(
                "[ -f \"$1\" ] || exit 4\nprintf '%s file 524284 0 -3\\n' \"$1\" >> '{swaps}'"
            ),
        ));
        paths.swapoff_bin = Some(write_script(
            root,
            "swapoff",
            &format!(
                "grep -v -F \"$1\" '{swaps}' > '{swaps}.new' || true\nmv '{swaps}.new' '{swaps}'"
            ),
        ));
    }

    #[tokio::test]
    async fn creates_and_removes_managed_swap_with_fake_tools() {
        let root = temp_root("swap");
        let paths = swap_test_paths(&root);
        let status = swap_status_for(&paths).await;
        assert_eq!(status.total_bytes, 2097152 * 1024);
        assert_eq!(status.used_bytes, 102904 * 1024);
        assert_eq!(status.free_bytes, 1994248 * 1024);
        assert!(!status.tools_available);
        assert!(!status.managed_active);
        assert_eq!(status.devices.len(), 1);
        assert_eq!(status.managed_path, paths.swap_file.display().to_string());

        assert_eq!(
            create_swap_for(&paths, 64).await.unwrap_err().code(),
            "toolbox_swap_invalid_size"
        );
        assert_eq!(
            create_swap_for(&paths, 20000).await.unwrap_err().code(),
            "toolbox_swap_invalid_size"
        );
        assert_eq!(
            create_swap_for(&paths, 512).await.unwrap_err().code(),
            "toolbox_swap_tools_missing"
        );
        assert_eq!(
            remove_swap_for(&paths).await.unwrap_err().code(),
            "swap_not_found"
        );

        let mut paths = paths;
        install_fake_swap_tools(&root, &mut paths);
        fs::write(&paths.swap_file, b"existing").unwrap();
        assert_eq!(
            create_swap_for(&paths, 512).await.unwrap_err().code(),
            "swap_exists"
        );
        fs::remove_file(&paths.swap_file).unwrap();

        let created = create_swap_for(&paths, 512).await.unwrap();
        assert!(created.tools_available);
        assert!(created.managed_active);
        assert_eq!(created.devices.len(), 2);
        assert_eq!(
            created.devices[1].path,
            paths.swap_file.display().to_string()
        );
        assert_eq!(created.devices[1].kind, "file");
        assert_eq!(
            fs::metadata(&paths.swap_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            create_swap_for(&paths, 512).await.unwrap_err().code(),
            "toolbox_swap_active"
        );

        let removed = remove_swap_for(&paths).await.unwrap();
        assert!(!removed.managed_active);
        assert_eq!(removed.devices.len(), 1);
        assert!(!paths.swap_file.exists());
        assert_eq!(
            remove_swap_for(&paths).await.unwrap_err().code(),
            "swap_not_found"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn mkswap_failure_cleans_up_residual_swap_file() {
        let root = temp_root("swap-fail");
        let mut paths = swap_test_paths(&root);
        let swaps = paths.swaps_file.display();
        paths.fallocate_bin = Some(write_script(
            &root,
            "fallocate",
            "[ \"$1\" = -l ] || exit 2\n: > \"$3\"",
        ));
        paths.mkswap_bin = Some(write_script(
            &root,
            "mkswap",
            "echo mkswap failed >&2\nexit 7",
        ));
        paths.swapon_bin = Some(write_script(
            &root,
            "swapon",
            &format!("printf '%s file 524284 0 -3\\n' \"$1\" >> '{swaps}'"),
        ));

        let error = create_swap_for(&paths, 512).await.unwrap_err();
        assert_eq!(error.code(), "toolbox_swap_create_failed");
        assert!(!error.public_message().contains("mkswap failed"));
        assert!(!paths.swap_file.exists());
        let status = swap_status_for(&paths).await;
        assert!(!status.managed_active);
        assert_eq!(status.devices.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
