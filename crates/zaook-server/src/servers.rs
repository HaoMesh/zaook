//! Multi-server SSH node registry, connectivity checks, and read-only inspection.
//! SSH private key authentication only; credentials are encrypted
//! at rest with `SecretStore` and never echoed in API responses or audit logs.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{self, DirBuilder, OpenOptions},
    io::Write,
    net::IpAddr,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use futures_util::stream::{self, StreamExt};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::{Semaphore, SemaphorePermit},
    task::JoinSet,
};

use crate::{
    api::{ApiResponse, AppState, OkData, json_body},
    auth::random_hex,
    error::AppError,
    events::{self, NewEvent},
    hub::Access,
    hub_common::{bad, clip, encode, not_found, now_unix, parse_id},
};

const SSH_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_PRIVATE_KEY_BYTES: usize = 16 * 1024;
const MAX_INSPECTIONS_PER_SERVER: i64 = 20;
const INSPECT_CONCURRENCY: usize = 4;
const DEFAULT_PORT: u16 = 22;

const TEST_REMOTE_CMD: &str = "hostname && true";
const INSPECT_REMOTE_CMD: &str = "sh -c 'printf \"===HOSTNAME===\\n\"; hostname 2>/dev/null || true; printf \"\\n===KERNEL===\\n\"; uname -sr 2>/dev/null || true; printf \"\\n===LOADAVG===\\n\"; cat /proc/loadavg 2>/dev/null || true; printf \"\\n===UPTIME===\\n\"; cat /proc/uptime 2>/dev/null || true; printf \"\\n===MEMINFO===\\n\"; cat /proc/meminfo 2>/dev/null || true; printf \"\\n===DISK===\\n\"; df -kP / 2>/dev/null || true; printf \"\\n===CPUS===\\n\"; nproc 2>/dev/null || true; printf \"\\n===SYSTEMD===\\n\"; systemctl is-system-running 2>/dev/null || true; printf \"\\n===END===\\n\"'";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/servers", get(list).post(create))
        .route("/servers/inspect-all", post(inspect_all))
        .route("/servers/summary", get(summary))
        .route("/servers/{id}/metrics", get(metrics))
        .route("/servers/{id}", put(update).delete(remove))
        .route("/servers/{id}/test", post(test_server))
        .route("/servers/{id}/inspect", post(inspect_one))
        .route("/servers/{id}/inspections", get(list_inspections))
}

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct InspectionData {
    pub hostname: Option<String>,
    pub kernel: Option<String>,
    pub uptime_secs: Option<u64>,
    pub load1: Option<f64>,
    pub load5: Option<f64>,
    pub load15: Option<f64>,
    pub mem_total_bytes: Option<u64>,
    pub mem_available_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    pub cpus: Option<u32>,
    pub systemd_state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InspectionView {
    pub id: i64,
    pub server_id: i64,
    pub status: String,
    pub data: Option<InspectionData>,
    pub data_json: String,
    pub error: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectionListData {
    pub items: Vec<InspectionView>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ServerSummary {
    pub(crate) total: i64,
    pub(crate) ok: i64,
    pub(crate) error: i64,
    pub(crate) unknown: i64,
    pub(crate) last_inspect_at: Option<i64>,
}

#[derive(Deserialize)]
struct MetricsQuery {
    range: Option<String>,
}

#[derive(Serialize)]
struct MetricPoint {
    created_at: i64,
    mem_used_pct: Option<f64>,
    disk_used_pct: Option<f64>,
    load1: Option<f64>,
    uptime_secs: Option<u64>,
}

#[derive(Serialize)]
struct MetricsData {
    items: Vec<MetricPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerView {
    pub id: i64,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: String,
    pub group_name: String,
    pub enabled: bool,
    pub has_key: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_check_at: Option<i64>,
    pub inspect_interval_secs: i64,
    pub last_inspect_at: Option<i64>,
    pub last_status: String,
    pub last_detail: String,
    pub latest_inspection: Option<InspectionView>,
}

#[derive(Debug, Serialize)]
pub struct ServerListData {
    pub items: Vec<ServerView>,
    pub can_manage: bool,
}

#[derive(Debug, Serialize)]
pub struct TestResult {
    pub id: i64,
    pub name: String,
    pub ok: bool,
    pub status: String,
    pub detail: String,
    pub checked_at: i64,
}

#[derive(Debug, Serialize)]
pub struct InspectAllItem {
    pub id: i64,
    pub name: String,
    pub status: String,
    pub detail: String,
    pub checked_at: i64,
    pub data: Option<InspectionData>,
}

#[derive(Debug, Serialize)]
pub struct InspectAllResult {
    pub total: usize,
    pub ok: usize,
    pub error: usize,
    pub items: Vec<InspectAllItem>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerInput {
    #[serde(default)]
    name: String,
    #[serde(default)]
    host: String,
    port: Option<i64>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    auth_kind: String,
    #[serde(default)]
    group_name: String,
    #[serde(default = "default_enabled")]
    enabled: bool,
    private_key: Option<String>,
    #[serde(default, deserialize_with = "optional_interval")]
    inspect_interval_secs: Option<i64>,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone)]
struct ServerRecord {
    id: i64,
    name: String,
    host: String,
    port: u16,
    username: String,
    private_key_enc: String,
}

struct ValidatedServerInput {
    name: String,
    host: String,
    port: u16,
    username: String,
    auth_kind: &'static str,
    group_name: String,
    enabled: bool,
    inspect_interval_secs: Option<i64>,
}

// ---------------------------------------------------------------------------
// Validation (pure functions)
// ---------------------------------------------------------------------------

pub(crate) fn validate_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    let len = name.chars().count();
    if !(1..=64).contains(&len) || name.chars().any(char::is_control) {
        return Err(bad("invalid_server_name", "节点名称须为 1–64 个可见字符"));
    }
    Ok(name.to_string())
}

pub(crate) fn validate_host(raw: &str) -> Result<String, AppError> {
    let host = raw.trim();
    if host.is_empty() || host.len() > 253 {
        return Err(bad(
            "invalid_server_host",
            "主机地址不能为空且不超过 253 字节",
        ));
    }
    if host.starts_with('-') || !host.is_ascii() {
        return Err(bad("invalid_server_host", "主机地址格式不合法"));
    }
    if host
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(bad("invalid_server_host", "主机地址不得包含空白或控制字符"));
    }
    if host.parse::<IpAddr>().is_ok() {
        return Ok(host.to_string());
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return Err(bad("invalid_server_host", "主机名格式不合法"));
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(bad(
            "invalid_server_host",
            "主机地址仅允许主机名、IPv4 或 IPv6 字面量字符",
        ));
    }
    let mut has_alnum = false;
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(bad("invalid_server_host", "主机名标签长度须为 1–63 字节"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(bad(
                "invalid_server_host",
                "主机名标签不得以连字符开头或结尾",
            ));
        }
        if label.bytes().any(|b| b.is_ascii_alphanumeric()) {
            has_alnum = true;
        }
    }
    if !has_alnum {
        return Err(bad("invalid_server_host", "主机名须包含字母或数字"));
    }
    Ok(host.to_string())
}

pub(crate) fn validate_port(raw: Option<i64>) -> Result<u16, AppError> {
    let port = raw.unwrap_or(i64::from(DEFAULT_PORT));
    if !(1..=65535).contains(&port) {
        return Err(bad("invalid_server_port", "SSH 端口须为 1–65535 的整数"));
    }
    Ok(port as u16)
}

pub(crate) fn validate_username(raw: &str) -> Result<String, AppError> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return Err(bad(
            "invalid_server_username",
            "SSH 用户名须匹配 ^[a-z_][a-z0-9_.-]{0,31}$",
        ));
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first == b'_') {
        return Err(bad(
            "invalid_server_username",
            "SSH 用户名须以小写字母或下划线开头",
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'_' | b'.' | b'-'))
    {
        return Err(bad("invalid_server_username", "SSH 用户名包含非法字符"));
    }
    Ok(raw.to_string())
}

pub(crate) fn validate_group_name(raw: &str) -> Result<String, AppError> {
    let group = raw.trim();
    if group.chars().count() > 64 || group.chars().any(char::is_control) {
        return Err(bad(
            "invalid_server_group",
            "分组名称不能超过 64 个可见字符",
        ));
    }
    Ok(group.to_string())
}

pub(crate) fn validate_auth_kind(raw: &str) -> Result<&'static str, AppError> {
    let kind = raw.trim();
    if kind.is_empty() || kind == "key" {
        Ok("key")
    } else {
        Err(bad("invalid_auth_kind", "仅支持 SSH 私钥认证（key）"))
    }
}

fn parse_begin_label(line: &str) -> Option<&str> {
    let inner = line.strip_prefix("-----BEGIN ")?.strip_suffix("-----")?;
    let label = inner.strip_suffix("PRIVATE KEY")?;
    if !label.is_empty() {
        let trimmed = label.strip_suffix(' ')?;
        if trimmed.is_empty()
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ' || b == b'-')
        {
            return None;
        }
    }
    Some(inner)
}

pub(crate) fn validate_private_key(raw: &str) -> Result<String, AppError> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(bad("invalid_private_key", "SSH 私钥不能为空"));
    }
    if trimmed.len() + 1 > MAX_PRIVATE_KEY_BYTES {
        return Err(bad("invalid_private_key", "SSH 私钥不能超过 16 KiB"));
    }
    if trimmed.as_bytes().contains(&0) {
        return Err(bad("invalid_private_key", "SSH 私钥包含非法空字节"));
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let Some(begin_idx) = lines
        .iter()
        .position(|l| parse_begin_label(l.trim()).is_some())
    else {
        return Err(bad(
            "invalid_private_key",
            "SSH 私钥缺少有效的 -----BEGIN ... PRIVATE KEY----- 标记",
        ));
    };
    let label = parse_begin_label(lines[begin_idx].trim()).unwrap_or_default();
    let end_marker = format!("-----END {label}-----");
    let Some(end_rel) = lines[begin_idx + 1..]
        .iter()
        .position(|l| l.trim() == end_marker)
    else {
        return Err(bad(
            "invalid_private_key",
            "SSH 私钥缺少匹配的 -----END ... PRIVATE KEY----- 标记",
        ));
    };
    let body = &lines[begin_idx + 1..begin_idx + 1 + end_rel];
    if !body.iter().any(|l| !l.trim().is_empty()) {
        return Err(bad("invalid_private_key", "SSH 私钥内容为空"));
    }
    Ok(format!("{trimmed}\n"))
}

fn optional_interval<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i64>, D::Error> {
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(s) if s.trim().is_empty() => Ok(None),
        value => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("巡检间隔必须为整数秒")),
    }
}

fn validate_interval(seconds: i64) -> Result<i64, AppError> {
    match seconds {
        0 | 60..=86400 => Ok(seconds),
        _ => Err(bad(
            "invalid_inspect_interval",
            "巡检间隔应为 0 或 60 至 86400 秒",
        )),
    }
}

fn validate_common(input: &ServerInput) -> Result<ValidatedServerInput, AppError> {
    Ok(ValidatedServerInput {
        name: validate_name(&input.name)?,
        host: validate_host(&input.host)?,
        port: validate_port(input.port)?,
        username: validate_username(&input.username)?,
        auth_kind: validate_auth_kind(&input.auth_kind)?,
        group_name: validate_group_name(&input.group_name)?,
        enabled: input.enabled,
        inspect_interval_secs: input
            .inspect_interval_secs
            .map(validate_interval)
            .transpose()?,
    })
}

// ---------------------------------------------------------------------------
// Inspection output parser (pure function)
// ---------------------------------------------------------------------------

pub(crate) fn parse_inspection_output(raw: &str) -> InspectionData {
    let mut data = InspectionData::default();
    let mut section = "";
    let mut hostname = Vec::new();
    let mut kernel = Vec::new();
    let mut loadavg = Vec::new();
    let mut uptime = Vec::new();
    let mut meminfo = Vec::new();
    let mut disk = Vec::new();
    let mut cpus = Vec::new();
    let mut systemd = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        match trimmed {
            "===HOSTNAME===" => {
                section = "hostname";
                continue;
            }
            "===KERNEL===" => {
                section = "kernel";
                continue;
            }
            "===LOADAVG===" => {
                section = "loadavg";
                continue;
            }
            "===UPTIME===" => {
                section = "uptime";
                continue;
            }
            "===MEMINFO===" => {
                section = "meminfo";
                continue;
            }
            "===DISK===" => {
                section = "disk";
                continue;
            }
            "===CPUS===" => {
                section = "cpus";
                continue;
            }
            "===SYSTEMD===" => {
                section = "systemd";
                continue;
            }
            "===END===" => {
                section = "";
                continue;
            }
            _ => {}
        }
        if trimmed.is_empty() {
            continue;
        }
        match section {
            "hostname" => hostname.push(trimmed),
            "kernel" => kernel.push(trimmed),
            "loadavg" => loadavg.push(trimmed),
            "uptime" => uptime.push(trimmed),
            "meminfo" => meminfo.push(trimmed),
            "disk" => disk.push(trimmed),
            "cpus" => cpus.push(trimmed),
            "systemd" => systemd.push(trimmed),
            _ => {}
        }
    }

    if let Some(first) = hostname.first() {
        data.hostname = Some(clip(first, 253));
    }
    if let Some(first) = kernel.first() {
        data.kernel = Some(clip(first, 128));
    }
    if let Some(first) = loadavg.first() {
        let mut parts = first.split_whitespace();
        let parse_load = |token: Option<&str>| {
            token
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        data.load1 = parse_load(parts.next());
        data.load5 = parse_load(parts.next());
        data.load15 = parse_load(parts.next());
    }
    if let Some(first) = uptime.first() {
        data.uptime_secs = first
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| v.floor() as u64);
    }
    for line in meminfo {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            data.mem_total_bytes = parse_kb_bytes(rest);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            data.mem_available_bytes = parse_kb_bytes(rest);
        }
    }
    if let Some(last) = disk.iter().skip(1).rev().find(|l| {
        let cols: Vec<&str> = l.split_whitespace().collect();
        cols.len() >= 4
    }) {
        let cols: Vec<&str> = last.split_whitespace().collect();
        data.disk_total_bytes = cols
            .get(1)
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|k| k.checked_mul(1024));
        data.disk_free_bytes = cols
            .get(3)
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|k| k.checked_mul(1024));
    }
    if let Some(first) = cpus.first() {
        data.cpus = first.parse::<u32>().ok().filter(|n| *n > 0);
    }
    if let Some(first) = systemd.first() {
        data.systemd_state = Some(clip(first, 64));
    }

    data
}

fn parse_kb_bytes(rest: &str) -> Option<u64> {
    rest.split_whitespace()
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(|kb| kb.checked_mul(1024))
}

// ---------------------------------------------------------------------------
// SSH Execution (fixed argv, RAII temp key file, bounded output, timeout)
// ---------------------------------------------------------------------------

struct TempKeyFile {
    path: PathBuf,
}

impl TempKeyFile {
    fn create(data_dir: &Path, key_content: &str) -> Result<Self, AppError> {
        let tmp_dir = data_dir.join("tmp");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&tmp_dir)
            .map_err(|e| AppError::Internal(format!("无法创建临时密钥目录：{e}")))?;
        let _ = fs::set_permissions(&tmp_dir, fs::Permissions::from_mode(0o700));
        for _ in 0..8 {
            let path = tmp_dir.join(format!("server-key-{}", random_hex(16)));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(mut file) => {
                    let guard = Self { path };
                    file.write_all(key_content.as_bytes())
                        .and_then(|_| file.flush())
                        .map_err(|e| AppError::Internal(format!("写入临时私钥失败：{e}")))?;
                    return Ok(guard);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(AppError::Internal(format!("创建临时私钥失败：{e}"))),
            }
        }
        Err(AppError::Internal("无法分配唯一的临时私钥文件".into()))
    }
}

impl Drop for TempKeyFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn ssh_binary() -> OsString {
    std::env::var_os("ZAOOK_SSH_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| OsString::from("ssh"))
}

fn sanitize_ssh_error(raw: &str, key_path: &Path) -> String {
    let key_str = key_path.to_string_lossy();
    let cleaned = raw
        .replace(key_str.as_ref(), "<key>")
        .replace("-----BEGIN", "[redacted]")
        .replace("PRIVATE KEY", "[redacted]");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "SSH 连接失败".into()
    } else {
        clip(trimmed, 300)
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if kept.len() < limit {
            let take = (limit - kept.len()).min(n);
            kept.extend_from_slice(&buf[..take]);
        }
    }
    Ok(kept)
}

async fn run_ssh_with_timeout(
    data_dir: &Path,
    host: &str,
    port: u16,
    username: &str,
    private_key: &str,
    remote_cmd: &str,
    timeout: Duration,
) -> Result<String, AppError> {
    fs::create_dir_all(data_dir)
        .map_err(|e| AppError::Internal(format!("无法创建数据目录：{e}")))?;
    let known_hosts = data_dir.join("servers_known_hosts");
    let temp_key = TempKeyFile::create(data_dir, private_key)?;
    let bin = ssh_binary();
    let known_hosts_opt = format!("UserKnownHostsFile={}", known_hosts.display());
    let port_str = port.to_string();

    let mut cmd = Command::new(&bin);
    cmd.args(["-F", "/dev/null"])
        .args(["-o", "BatchMode=yes"])
        .args(["-o", "ConnectTimeout=8"])
        .args(["-o", "NumberOfPasswordPrompts=0"])
        .args(["-o", "StrictHostKeyChecking=accept-new"])
        .args(["-o", &known_hosts_opt])
        .arg("-i")
        .arg(&temp_key.path)
        .args(["-p", &port_str])
        .args(["-l", username])
        .arg("--")
        .arg(host)
        .arg(remote_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    // Put ssh in its own process group so timeout kills the entire subtree.
    // SAFETY: `setpgid(0, 0)` is async-signal-safe and affects only the forked child.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::Internal(format!("无法启动 SSH 客户端：{e}")))?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::Internal("无法读取 SSH 标准输出".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::Internal("无法读取 SSH 标准错误".into()))?;

    let work = async {
        let (out_res, err_res, status_res) = tokio::join!(
            read_capped(stdout, MAX_OUTPUT_BYTES),
            read_capped(stderr, MAX_OUTPUT_BYTES),
            child.wait()
        );
        Ok::<_, std::io::Error>((out_res?, err_res?, status_res?))
    };

    let (stdout_bytes, stderr_bytes, status) = match tokio::time::timeout(timeout, work).await {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => {
            return Err(AppError::Internal(format!(
                "SSH 执行异常：{}",
                sanitize_ssh_error(&e.to_string(), &temp_key.path)
            )));
        }
        Err(_) => {
            if let Some(pid) = pid {
                // SAFETY: `pid` belongs to the child process group created by `setpgid(0, 0)`.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(AppError::api(
                StatusCode::GATEWAY_TIMEOUT,
                "ssh_timeout",
                format!("SSH 执行超时（{} 秒）", timeout.as_secs()),
            ));
        }
    };

    if !status.success() {
        let err_text = String::from_utf8_lossy(&stderr_bytes);
        let code = status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".into());
        let detail = sanitize_ssh_error(&err_text, &temp_key.path);
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "ssh_failed",
            format!("SSH 退出码 {code}：{detail}"),
        ));
    }

    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

fn state_data_dir(state: &AppState) -> PathBuf {
    state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

// ---------------------------------------------------------------------------
// Database helpers
// ---------------------------------------------------------------------------

fn server_not_found() -> AppError {
    not_found("server_not_found", "服务器节点不存在")
}

fn map_db_err(err: rusqlite::Error) -> AppError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && inner.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return AppError::api(
            StatusCode::CONFLICT,
            "server_name_exists",
            "同一用户下已存在同名服务器节点",
        );
    }
    AppError::from(err)
}

fn map_inspection_row(row: &Row<'_>) -> rusqlite::Result<InspectionView> {
    let data_json: String = row.get(3)?;
    let data = if data_json.trim().is_empty() || data_json.trim() == "{}" {
        None
    } else {
        serde_json::from_str::<InspectionData>(&data_json).ok()
    };
    Ok(InspectionView {
        id: row.get(0)?,
        server_id: row.get(1)?,
        status: row.get(2)?,
        data,
        data_json,
        error: row.get(4)?,
        created_at: row.get(5)?,
    })
}

pub(crate) fn load_summary(conn: &Connection, user_id: i64) -> Result<ServerSummary, AppError> {
    Ok(conn.query_row(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE last_status = 'ok'),
                COUNT(*) FILTER (WHERE last_status = 'error'),
                COUNT(*) FILTER (WHERE last_status = 'unknown'), MAX(last_inspect_at)
         FROM servers WHERE user_id = ?1",
        [user_id],
        |row| {
            Ok(ServerSummary {
                total: row.get(0)?,
                ok: row.get(1)?,
                error: row.get(2)?,
                unknown: row.get(3)?,
                last_inspect_at: row.get(4)?,
            })
        },
    )?)
}

fn ensure_server(conn: &Connection, id: i64, uid: i64) -> Result<(), AppError> {
    conn.query_row(
        "SELECT 1 FROM servers WHERE id = ?1 AND user_id = ?2",
        params![id, uid],
        |_| Ok(()),
    )
    .optional()?
    .ok_or_else(server_not_found)
}

fn used_pct(total: Option<u64>, available: Option<u64>) -> Option<f64> {
    let total = total.filter(|&n| n > 0)?;
    Some(total.checked_sub(available?)? as f64 * 100.0 / total as f64)
}

fn load_metrics(
    conn: &Connection,
    id: i64,
    uid: i64,
    now: i64,
    range: &str,
) -> Result<MetricsData, AppError> {
    let hours = match range {
        "1h" => 1,
        "6h" => 6,
        "24h" => 24,
        _ => return Err(bad("invalid_metrics_range", "指标范围应为 1h、6h 或 24h")),
    };
    ensure_server(conn, id, uid)?;
    let mut stmt = conn.prepare(
        "SELECT created_at, data_json FROM server_inspections
         WHERE server_id = ?1 AND user_id = ?2 AND created_at BETWEEN ?3 AND ?4
         ORDER BY created_at DESC, id DESC LIMIT ?5",
    )?;
    let mut items = stmt
        .query_map(
            params![id, uid, now - hours * 3600, now, MAX_INSPECTIONS_PER_SERVER],
            |row| {
                // Keep gaps in the timeline when SSH failed or a measurement was absent.
                let raw: String = row.get(1)?;
                let data = serde_json::from_str::<InspectionData>(&raw).unwrap_or_default();
                Ok(MetricPoint {
                    created_at: row.get(0)?,
                    mem_used_pct: used_pct(data.mem_total_bytes, data.mem_available_bytes),
                    disk_used_pct: used_pct(data.disk_total_bytes, data.disk_free_bytes),
                    load1: data.load1,
                    uptime_secs: data.uptime_secs,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    items.reverse();
    Ok(MetricsData { items })
}

fn load_latest_inspection(
    conn: &Connection,
    server_id: i64,
    user_id: i64,
) -> Result<Option<InspectionView>, AppError> {
    Ok(conn
        .query_row(
            "SELECT id, server_id, status, data_json, error, created_at
             FROM server_inspections
             WHERE server_id = ?1 AND user_id = ?2
             ORDER BY id DESC LIMIT 1",
            params![server_id, user_id],
            map_inspection_row,
        )
        .optional()?)
}

fn load_server_view(
    conn: &Connection,
    id: i64,
    user_id: i64,
) -> Result<Option<ServerView>, AppError> {
    let row = conn
        .query_row(
            "SELECT id, name, host, port, username, auth_kind, group_name, enabled,
                    CASE WHEN private_key_enc <> '' THEN 1 ELSE 0 END,
                    created_at, updated_at, last_check_at, last_status, last_detail,
                    inspect_interval_secs, last_inspect_at
             FROM servers WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
            |r| {
                Ok(ServerView {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    host: r.get(2)?,
                    port: r.get::<_, i64>(3)? as u16,
                    username: r.get(4)?,
                    auth_kind: r.get(5)?,
                    group_name: r.get(6)?,
                    enabled: r.get::<_, i64>(7)? != 0,
                    has_key: r.get::<_, i64>(8)? != 0,
                    created_at: r.get(9)?,
                    updated_at: r.get(10)?,
                    last_check_at: r.get(11)?,
                    last_status: r.get(12)?,
                    last_detail: r.get(13)?,
                    inspect_interval_secs: r.get(14)?,
                    last_inspect_at: r.get(15)?,
                    latest_inspection: None,
                })
            },
        )
        .optional()?;
    let Some(mut view) = row else {
        return Ok(None);
    };
    view.latest_inspection = load_latest_inspection(conn, id, user_id)?;
    Ok(Some(view))
}

fn map_server_record(r: &Row<'_>) -> rusqlite::Result<ServerRecord> {
    Ok(ServerRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        host: r.get(2)?,
        port: r.get::<_, i64>(3)? as u16,
        username: r.get(4)?,
        private_key_enc: r.get(5)?,
    })
}

async fn load_server_record(
    state: &AppState,
    id: i64,
    user_id: i64,
) -> Result<ServerRecord, AppError> {
    state
        .db
        .with_conn(move |conn| {
            conn.query_row(
                "SELECT id, name, host, port, username, private_key_enc
             FROM servers WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
                map_server_record,
            )
            .optional()?
            .ok_or_else(server_not_found)
        })
        .await
}

// Read the previous status under the same DB lock as the update. Connectivity
// checks also change status, but must never postpone a scheduled inspection.
fn update_status(
    conn: &Connection,
    uid: i64,
    id: i64,
    status: &str,
    detail: &str,
    now: i64,
    inspected: bool,
) -> Result<Option<NewEvent>, AppError> {
    let (previous, name): (String, String) = conn
        .query_row(
            "SELECT last_status, name FROM servers WHERE id = ?1 AND user_id = ?2",
            params![id, uid],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(server_not_found)?;
    conn.execute(
        "UPDATE servers SET last_check_at = ?1, last_status = ?2, last_detail = ?3,
             last_inspect_at = CASE WHEN ?4 THEN ?1 ELSE last_inspect_at END
         WHERE id = ?5 AND user_id = ?6",
        params![now, status, detail, inspected, id, uid],
    )?;
    let (text, level) = match (previous.as_str(), status) {
        ("ok", "error") => ("状态异常", "error"),
        ("error", "ok") => ("已恢复在线", "info"),
        _ => return Ok(None),
    };
    let mut event = NewEvent::new(
        uid,
        "server.status",
        format!("服务器「{name}」{text}"),
        level,
    );
    event.dedupe_key = format!("server:{id}:{status}");
    Ok(Some(event))
}

async fn notify_status(state: &AppState, event: Option<NewEvent>) {
    if let Some(event) = event
        && events::push(&state.db, event).await.is_err()
    {
        tracing::warn!("failed to persist server status notification");
    }
}

pub(crate) struct InspectionSlots {
    active: Mutex<BTreeSet<i64>>,
    permits: Semaphore,
}

impl Default for InspectionSlots {
    fn default() -> Self {
        Self {
            active: Mutex::default(),
            permits: Semaphore::new(INSPECT_CONCURRENCY),
        }
    }
}

struct Reservation<'a> {
    slots: &'a InspectionSlots,
    id: i64,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.slots.active.lock().unwrap().remove(&self.id);
    }
}

impl InspectionSlots {
    // Reserve before waiting for a permit. Cancellation releases both resources.
    async fn enter(&self, id: i64) -> Option<(Reservation<'_>, SemaphorePermit<'_>)> {
        if !self.active.lock().unwrap().insert(id) {
            return None;
        }
        let reservation = Reservation { slots: self, id };
        let permit = self
            .permits
            .acquire()
            .await
            .expect("inspection semaphore remains open");
        Some((reservation, permit))
    }
}

fn due_servers(conn: &Connection, now: i64) -> Result<Vec<(i64, i64)>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT user_id, id FROM servers
         WHERE enabled = 1 AND inspect_interval_secs > 0
           AND (last_inspect_at IS NULL OR ?1 - last_inspect_at >= inspect_interval_secs)
         ORDER BY last_inspect_at, id",
    )?;
    Ok(stmt
        .query_map([now], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

async fn inspect_due(state: &AppState, uid: i64, id: i64) -> Result<(), AppError> {
    let Some(_slot) = state.inspections.enter(id).await else {
        return Ok(());
    };
    // The node may have been disabled, edited or inspected while queued.
    let record = state
        .db
        .with_conn(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT id, name, host, port, username, private_key_enc FROM servers
             WHERE id = ?1 AND user_id = ?2 AND enabled = 1 AND inspect_interval_secs > 0
               AND (last_inspect_at IS NULL OR ?3 - last_inspect_at >= inspect_interval_secs)",
                    params![id, uid, now_unix()],
                    map_server_record,
                )
                .optional()?)
        })
        .await?;
    if let Some(record) = record {
        run_inspection(state, uid, record).await?;
    }
    Ok(())
}

pub(crate) fn spawn_inspection_scheduler(state: AppState) {
    tokio::spawn(async move {
        let period = Duration::from_secs(30);
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut jobs = JoinSet::new();
        let mut pending = Vec::new().into_iter();
        loop {
            tokio::select! {
                _ = ticks.tick() => {
                    match state.db.with_conn(|conn| due_servers(conn, now_unix())).await {
                        Ok(due) => pending = due.into_iter(),
                        Err(_) => tracing::warn!("failed to load scheduled server inspections"),
                    }
                }
                Some(result) = jobs.join_next(), if !jobs.is_empty() => {
                    if result.is_err() {
                        tracing::warn!("scheduled server inspection task aborted");
                    }
                }
            }
            while jobs.len() < INSPECT_CONCURRENCY {
                let Some((uid, id)) = pending.next() else {
                    break;
                };
                let state = state.clone();
                jobs.spawn(async move {
                    if inspect_due(&state, uid, id).await.is_err() {
                        tracing::warn!(server_id = id, "failed to run scheduled server inspection");
                    }
                });
            }
        }
    });
}

async fn execute_inspection(
    state: &AppState,
    user_id: i64,
    record: ServerRecord,
) -> Result<InspectionView, AppError> {
    let _slot = state.inspections.enter(record.id).await.ok_or_else(|| {
        AppError::api(
            StatusCode::CONFLICT,
            "inspection_in_progress",
            "该节点正在巡检",
        )
    })?;
    run_inspection(state, user_id, record).await
}

async fn run_inspection(
    state: &AppState,
    user_id: i64,
    record: ServerRecord,
) -> Result<InspectionView, AppError> {
    let data_dir = state_data_dir(state);
    let decrypt_res = state
        .db
        .secret_store()
        .and_then(|s| s.decrypt(&record.private_key_enc));
    let ssh_res = match decrypt_res {
        Ok(key) if !key.is_empty() => {
            run_ssh_with_timeout(
                &data_dir,
                &record.host,
                record.port,
                &record.username,
                &key,
                INSPECT_REMOTE_CMD,
                SSH_TIMEOUT,
            )
            .await
        }
        Ok(_) => Err(bad("missing_private_key", "节点未配置有效私钥")),
        Err(e) => Err(e),
    };

    let (status, parsed, data_json, detail, error) = match ssh_res {
        Ok(output) => {
            let parsed = parse_inspection_output(&output);
            let encoded = encode(&parsed)?;
            let summary = match (&parsed.hostname, &parsed.cpus) {
                (Some(h), Some(c)) => format!("{h} · {c} 核"),
                (Some(h), None) => h.clone(),
                _ => "巡检成功".into(),
            };
            ("ok", Some(parsed), encoded, summary, String::new())
        }
        Err(e) => {
            let msg = clip(&e.to_string(), 300);
            ("error", None, "{}".into(), msg.clone(), msg)
        }
    };

    let sid = record.id;
    let (view, event) = state.db.with_conn(move |conn| {
        let now = now_unix();
        let tx = conn.unchecked_transaction()?;
        let event = update_status(&tx, user_id, sid, status, &detail, now, true)?;
        tx.execute(
            "INSERT INTO server_inspections (server_id, user_id, status, data_json, error, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![sid, user_id, status, data_json, error, now],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM server_inspections WHERE server_id = ?1 AND id <= (
                SELECT id FROM server_inspections WHERE server_id = ?1
                ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            params![sid, MAX_INSPECTIONS_PER_SERVER],
        )?;
        tx.commit()?;
        Ok((InspectionView { id, server_id: sid, status: status.into(), data: parsed,
            data_json, error, created_at: now }, event))
    }).await?;
    notify_status(state, event).await;
    Ok(view)
}

// ---------------------------------------------------------------------------
// Route handlers
// ---------------------------------------------------------------------------

async fn summary(access: Access) -> Result<Json<ApiResponse<ServerSummary>>, AppError> {
    let uid = access.user_id;
    let data = access
        .state
        .db
        .with_conn(move |conn| load_summary(conn, uid))
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn metrics(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    Query(query): Query<MetricsQuery>,
) -> Result<Json<ApiResponse<MetricsData>>, AppError> {
    let id = parse_id(&raw_id)?;
    let uid = access.user_id;
    let data = access
        .state
        .db
        .with_conn(move |conn| {
            load_metrics(
                conn,
                id,
                uid,
                now_unix(),
                query.range.as_deref().unwrap_or("24h"),
            )
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn list(access: Access) -> Result<Json<ApiResponse<ServerListData>>, AppError> {
    let uid = access.user_id;
    let can_manage = access.allows("servers.manage");
    let items = access
        .state
        .db
        .with_conn(move |conn| {
            let ids: Vec<i64> = {
                let mut stmt =
                    conn.prepare("SELECT id FROM servers WHERE user_id = ?1 ORDER BY id DESC")?;
                stmt.query_map([uid], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(view) = load_server_view(conn, id, uid)? {
                    out.push(view);
                }
            }
            Ok(out)
        })
        .await?;
    Ok(Json(ApiResponse {
        data: ServerListData { items, can_manage },
    }))
}

async fn create(
    access: Access,
    payload: Result<Json<ServerInput>, JsonRejection>,
) -> Result<Json<ApiResponse<ServerView>>, AppError> {
    let input = json_body(payload)?;
    let valid = validate_common(&input)?;
    let raw_key = input
        .private_key
        .as_deref()
        .ok_or_else(|| bad("invalid_private_key", "新建节点必须填写 SSH 私钥"))?;
    let normalized_key = validate_private_key(raw_key)?;
    let key_enc = access.state.db.secret_store()?.encrypt(&normalized_key)?;
    let uid = access.user_id;
    let now = now_unix();
    let name_for_audit = valid.name.clone();
    let host_for_audit = valid.host.clone();
    let port_for_audit = valid.port;
    let group_for_audit = valid.group_name.clone();

    let view = access
        .state
        .db
        .with_conn(move |conn| {
            conn.execute(
                "INSERT INTO servers
                 (user_id, name, host, port, username, auth_kind, private_key_enc, group_name, enabled, created_at, updated_at, inspect_interval_secs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11)",
                params![
                    uid,
                    valid.name,
                    valid.host,
                    i64::from(valid.port),
                    valid.username,
                    valid.auth_kind,
                    key_enc,
                    valid.group_name,
                    i64::from(valid.enabled),
                    now,
                    valid.inspect_interval_secs.unwrap_or_default(),
                ],
            )
            .map_err(map_db_err)?;
            let id = conn.last_insert_rowid();
            load_server_view(conn, id, uid)?.ok_or_else(server_not_found)
        })
        .await?;

    access
        .audit(
            "server.create",
            &name_for_audit,
            "success",
            json!({
                "id": view.id,
                "host": host_for_audit,
                "port": port_for_audit,
                "group_name": group_for_audit,
            }),
        )
        .await;
    Ok(Json(ApiResponse { data: view }))
}

async fn update(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<ServerInput>, JsonRejection>,
) -> Result<Json<ApiResponse<ServerView>>, AppError> {
    let id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let valid = validate_common(&input)?;
    let new_key_enc = match input.private_key.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let normalized = validate_private_key(raw)?;
            Some(access.state.db.secret_store()?.encrypt(&normalized)?)
        }
        _ => None,
    };
    let uid = access.user_id;
    let now = now_unix();
    let key_rotated = new_key_enc.is_some();
    let name_for_audit = valid.name.clone();
    let host_for_audit = valid.host.clone();
    let port_for_audit = valid.port;
    let group_for_audit = valid.group_name.clone();

    let view = access
        .state
        .db
        .with_conn(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE servers
                 SET name = ?1, host = ?2, port = ?3, username = ?4, auth_kind = ?5,
                     private_key_enc = COALESCE(?6, private_key_enc), group_name = ?7,
                     enabled = ?8, updated_at = ?9,
                     inspect_interval_secs = COALESCE(?10, inspect_interval_secs)
                 WHERE id = ?11 AND user_id = ?12",
                    params![
                        valid.name,
                        valid.host,
                        i64::from(valid.port),
                        valid.username,
                        valid.auth_kind,
                        new_key_enc,
                        valid.group_name,
                        i64::from(valid.enabled),
                        now,
                        valid.inspect_interval_secs,
                        id,
                        uid
                    ],
                )
                .map_err(map_db_err)?;
            if changed == 0 {
                return Err(server_not_found());
            }
            load_server_view(conn, id, uid)?.ok_or_else(server_not_found)
        })
        .await?;

    access
        .audit(
            "server.update",
            &name_for_audit,
            "success",
            json!({
                "id": id,
                "host": host_for_audit,
                "port": port_for_audit,
                "group_name": group_for_audit,
                "key_updated": key_rotated,
            }),
        )
        .await;
    Ok(Json(ApiResponse { data: view }))
}

async fn remove(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let id = parse_id(&raw_id)?;
    let uid = access.user_id;
    let name = access
        .state
        .db
        .with_conn(move |conn| {
            let name: Option<String> = conn
                .query_row(
                    "SELECT name FROM servers WHERE id = ?1 AND user_id = ?2",
                    params![id, uid],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(name) = name else {
                return Err(server_not_found());
            };
            conn.execute(
                "DELETE FROM servers WHERE id = ?1 AND user_id = ?2",
                params![id, uid],
            )?;
            Ok(name)
        })
        .await?;

    access
        .audit("server.delete", &name, "success", json!({ "id": id }))
        .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

async fn test_server(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<TestResult>>, AppError> {
    let id = parse_id(&raw_id)?;
    let uid = access.user_id;
    let record = load_server_record(&access.state, id, uid).await?;
    let data_dir = state_data_dir(&access.state);

    let res = match access
        .state
        .db
        .secret_store()
        .and_then(|s| s.decrypt(&record.private_key_enc))
    {
        Ok(key) if !key.is_empty() => {
            run_ssh_with_timeout(
                &data_dir,
                &record.host,
                record.port,
                &record.username,
                &key,
                TEST_REMOTE_CMD,
                SSH_TIMEOUT,
            )
            .await
        }
        Ok(_) => Err(bad("missing_private_key", "节点未配置有效私钥")),
        Err(e) => Err(e),
    };

    let (ok, status, detail) = match res {
        Ok(out) => {
            let host = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            let msg = if host.is_empty() {
                "连通性正常".into()
            } else {
                format!("已连通：{}", clip(host, 128))
            };
            (true, "ok", msg)
        }
        Err(e) => (false, "error", clip(&e.to_string(), 300)),
    };

    let (now, detail, event) = access
        .state
        .db
        .with_conn(move |conn| {
            let now = now_unix();
            let event = update_status(conn, uid, id, status, &detail, now, false)?;
            Ok((now, detail, event))
        })
        .await?;
    notify_status(&access.state, event).await;

    access
        .audit(
            "server.test",
            &record.name,
            if ok { "success" } else { "failed" },
            json!({ "id": id, "status": status }),
        )
        .await;

    Ok(Json(ApiResponse {
        data: TestResult {
            id,
            name: record.name,
            ok,
            status: status.to_string(),
            detail,
            checked_at: now,
        },
    }))
}

async fn inspect_one(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<InspectionView>>, AppError> {
    let id = parse_id(&raw_id)?;
    let uid = access.user_id;
    let record = load_server_record(&access.state, id, uid).await?;
    let name = record.name.clone();
    let result = execute_inspection(&access.state, uid, record).await?;
    access
        .audit(
            "server.inspect",
            &name,
            if result.status == "ok" {
                "success"
            } else {
                "failed"
            },
            json!({ "id": id, "inspection_id": result.id, "status": result.status }),
        )
        .await;
    Ok(Json(ApiResponse { data: result }))
}

async fn list_inspections(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<InspectionListData>>, AppError> {
    let id = parse_id(&raw_id)?;
    let uid = access.user_id;
    let items = access
        .state
        .db
        .with_conn(move |conn| {
            ensure_server(conn, id, uid)?;
            let mut stmt = conn.prepare(
                "SELECT id, server_id, status, data_json, error, created_at
                 FROM server_inspections
                 WHERE server_id = ?1 AND user_id = ?2
                 ORDER BY id DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(
                params![id, uid, MAX_INSPECTIONS_PER_SERVER],
                map_inspection_row,
            )?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(ApiResponse {
        data: InspectionListData { items },
    }))
}

async fn inspect_all(access: Access) -> Result<Json<ApiResponse<InspectAllResult>>, AppError> {
    let uid = access.user_id;
    let records = access
        .state
        .db
        .with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, host, port, username, private_key_enc
                 FROM servers WHERE user_id = ?1 AND enabled = 1 ORDER BY id DESC",
            )?;
            let rows = stmt.query_map([uid], map_server_record)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;

    let state = access.state.clone();
    let items: Vec<InspectAllItem> = stream::iter(records)
        .map(|rec| {
            let state = state.clone();
            async move {
                let id = rec.id;
                let name = rec.name.clone();
                match execute_inspection(&state, uid, rec).await {
                    Ok(view) => {
                        let detail = if view.status == "ok" {
                            view.data
                                .as_ref()
                                .and_then(|d| d.hostname.clone())
                                .unwrap_or_else(|| "巡检成功".into())
                        } else {
                            view.error.clone()
                        };
                        InspectAllItem {
                            id,
                            name,
                            status: view.status,
                            detail,
                            checked_at: view.created_at,
                            data: view.data,
                        }
                    }
                    Err(e) => InspectAllItem {
                        id,
                        name,
                        status: "error".into(),
                        detail: clip(&e.to_string(), 300),
                        checked_at: now_unix(),
                        data: None,
                    },
                }
            }
        })
        .buffer_unordered(INSPECT_CONCURRENCY)
        .collect()
        .await;

    let total = items.len();
    let ok = items.iter().filter(|i| i.status == "ok").count();
    let error = total - ok;

    access
        .audit(
            "server.inspect_all",
            "servers",
            if error == 0 { "success" } else { "partial" },
            json!({ "total": total, "ok": ok, "error": error }),
        )
        .await;

    Ok(Json(ApiResponse {
        data: InspectAllResult {
            total,
            ok,
            error,
            items,
        },
    }))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::Db,
        hub_common::{request_json, sha256_hex, spawn_test_app},
    };
    use std::net::SocketAddr;
    use tokio::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::const_new(());

    const SAMPLE_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n-----END OPENSSH PRIVATE KEY-----\n";
    const SAMPLE_KEY_2: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\n-----END PRIVATE KEY-----\n";

    struct EnvGuard {
        key: &'static str,
        prev: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, val: &Path) -> Self {
            let prev = std::env::var_os(key);
            // SAFETY: callers hold `ENV_LOCK` for the full lifetime of `EnvGuard`.
            unsafe {
                std::env::set_var(key, val);
            }
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: callers hold `ENV_LOCK` for the full lifetime of `EnvGuard`.
            unsafe {
                match &self.prev {
                    Some(v) => std::env::set_var(self.key, v),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    fn write_fake_ssh(dir: &Path, log_path: &Path) -> PathBuf {
        let script = dir.join("fake-ssh.sh");
        let content = format!(
            "#!/usr/bin/env bash\n\
set -eu\n\
LOG={log}\n\
KEY=\"\"\n\
HOST=\"\"\n\
EXPECT_KEY=0\n\
AFTER_DD=0\n\
: > \"$LOG\"\n\
for arg in \"$@\"; do\n\
  printf '%s\\n' \"$arg\" >> \"$LOG\"\n\
  if [ \"$EXPECT_KEY\" = \"1\" ]; then\n\
    KEY=\"$arg\"\n\
    EXPECT_KEY=0\n\
    continue\n\
  fi\n\
  if [ \"$arg\" = \"-i\" ] && [ \"$AFTER_DD\" = \"0\" ]; then\n\
    EXPECT_KEY=1\n\
    continue\n\
  fi\n\
  if [ \"$arg\" = \"--\" ] && [ \"$AFTER_DD\" = \"0\" ]; then\n\
    AFTER_DD=1\n\
    continue\n\
  fi\n\
  if [ \"$AFTER_DD\" = \"1\" ] && [ -z \"$HOST\" ]; then\n\
    HOST=\"$arg\"\n\
  fi\n\
done\n\
if [ -n \"$KEY\" ] && [ -f \"$KEY\" ]; then\n\
  stat -c 'MODE:%a' \"$KEY\" >> \"$LOG\"\n\
fi\n\
case \"$HOST\" in\n\
  fail.example)\n\
    echo \"Permission denied using $KEY\" >&2\n\
    exit 255\n\
    ;;\n\
  slow.example)\n\
    sleep 10\n\
    exit 0\n\
    ;;\n\
  *)\n\
    case \"$*\" in\n\
      *\"===HOSTNAME===\"*)\n\
        cat <<'EOF'\n\
===HOSTNAME===\n\
web-01\n\
===KERNEL===\n\
Linux 6.6.0-amd64\n\
===LOADAVG===\n\
0.15 0.30 0.45 1/120 999\n\
===UPTIME===\n\
3661.75 12345.00\n\
===MEMINFO===\n\
MemTotal:       2048000 kB\n\
MemAvailable:   1024000 kB\n\
===DISK===\n\
Filesystem 1024-blocks Used Available Capacity Mounted on\n\
/dev/vda1 41943040 10485760 31457280 25% /\n\
===CPUS===\n\
4\n\
===SYSTEMD===\n\
running\n\
===END===\n\
EOF\n\
        ;;\n\
      *)\n\
        echo \"web-01\"\n\
        ;;\n\
    esac\n\
    ;;\n\
esac\n",
            log = shell_quote(&log_path.to_string_lossy()),
        );
        fs::write(&script, content).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn shell_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    async fn setup_app() -> (AppState, SocketAddr, PathBuf, String, String, String) {
        let dir = std::env::temp_dir().join(format!("zaook-servers-{}", random_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("zaook.db");
        let db = Db::open(&db_path).unwrap();
        let now = now_unix();
        let op_id = db
            .create_user_with_role("op1".into(), "!".into(), "operator", now)
            .await
            .unwrap();
        let other_id = db
            .create_user_with_role("op2".into(), "!".into(), "operator", now)
            .await
            .unwrap();
        let viewer_id = db
            .create_user_with_role("viewer1".into(), "!".into(), "viewer", now)
            .await
            .unwrap();
        for (uid, tok) in [
            (op_id, "tok-op1"),
            (other_id, "tok-op2"),
            (viewer_id, "tok-v1"),
        ] {
            db.create_session(
                uid,
                sha256_hex(tok),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
        }
        let (state, addr) = spawn_test_app(db, "panel.toml", db_path).await;
        (
            state,
            addr,
            dir,
            "Cookie: zaook_session=tok-op1\r\nX-CSRF-Token: csrf\r\n".into(),
            "Cookie: zaook_session=tok-op2\r\nX-CSRF-Token: csrf\r\n".into(),
            "Cookie: zaook_session=tok-v1\r\nX-CSRF-Token: csrf\r\n".into(),
        )
    }

    fn monitoring_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE users(id INTEGER PRIMARY KEY); INSERT INTO users VALUES (1),(2);",
        )
        .unwrap();
        conn.execute_batch(include_str!("servers.sql")).unwrap();
        conn.execute_batch(
            "INSERT INTO servers(user_id, name, host, username, enabled, inspect_interval_secs, last_inspect_at, created_at, updated_at)
             VALUES (1, 'new', 'a', 'root', 1, 60, NULL, 0, 0),
                    (1, 'disabled', 'b', 'root', 0, 60, NULL, 0, 0),
                    (1, 'manual', 'c', 'root', 1, 0, NULL, 0, 0),
                    (2, 'due', 'd', 'root', 1, 300, 700, 0, 0),
                    (2, 'early', 'e', 'root', 1, 300, 701, 0, 0);"
        ).unwrap();
        conn
    }

    #[test]
    fn intervals_and_due_boundaries_match_schema() {
        let conn = monitoring_db();
        assert_eq!(due_servers(&conn, 1000).unwrap(), [(1, 1), (2, 4)]);
        assert_eq!(due_servers(&conn, 1001).unwrap(), [(1, 1), (2, 4), (2, 5)]);
        for seconds in [-1, 1, 59, 86401, i64::MAX] {
            assert!(validate_interval(seconds).is_err());
            assert!(
                conn.execute(
                    "UPDATE servers SET inspect_interval_secs = ?1 WHERE id = 1",
                    [seconds]
                )
                .is_err()
            );
        }
        for seconds in [0, 60, 300, 900, 3600, 21600, 86400] {
            assert_eq!(validate_interval(seconds).unwrap(), seconds);
            assert_eq!(
                conn.execute(
                    "UPDATE servers SET inspect_interval_secs = ?1 WHERE id = 1",
                    [seconds]
                )
                .unwrap(),
                1
            );
        }
    }

    #[tokio::test]
    async fn shared_slots_limit_concurrency_and_release_cancelled_reservations() {
        let slots = InspectionSlots::default();
        let mut active = Vec::new();
        for id in 1..=4 {
            active.push(slots.enter(id).await.unwrap());
        }
        assert!(slots.enter(1).await.is_none());
        {
            let waiting = slots.enter(5);
            tokio::pin!(waiting);
            assert!(futures_util::poll!(&mut waiting).is_pending());
            assert!(slots.enter(5).await.is_none());
        }
        drop(active.pop());
        let fifth = slots.enter(5).await.unwrap();
        assert!(slots.enter(5).await.is_none());
        drop(fifth);
        assert!(slots.enter(4).await.is_some());
    }

    #[test]
    fn metrics_respect_windows_gaps_order_and_owner() {
        let conn = monitoring_db();
        let now = 100000;
        let points = |range| load_metrics(&conn, 1, 1, now, range).unwrap().items;
        assert!(points("24h").is_empty());
        assert!(load_metrics(&conn, 1, 2, now, "1h").is_err());
        let sample = json!({"mem_total_bytes": 800, "mem_available_bytes": 100,
            "disk_total_bytes": 1000, "disk_free_bytes": 625, "load1": 2.5, "uptime_secs": 55})
        .to_string();
        let insert = |age: i64, uid: i64, raw: &str| {
            conn.execute(
                "INSERT INTO server_inspections(server_id,user_id,status,data_json,created_at)
                          VALUES(1,?1,'ok',?2,?3)",
                params![uid, raw, now - age],
            )
            .unwrap();
        };
        for age in [0, 86401, 21600, 86400, 3600, -1] {
            insert(age, 1, &sample);
        }
        insert(10, 2, &sample);
        insert(30, 1, "{}");
        let hour = points("1h");
        assert_eq!(
            hour.iter().map(|p| p.created_at).collect::<Vec<_>>(),
            [96400, 99970, 100000]
        );
        assert_eq!(hour[0].mem_used_pct, Some(87.5));
        assert_eq!(hour[0].disk_used_pct, Some(37.5));
        assert_eq!(hour[0].load1, Some(2.5));
        assert_eq!(hour[0].uptime_secs, Some(55));
        assert!(hour[1].load1.is_none() && hour[1].mem_used_pct.is_none());
        assert_eq!(points("6h").len(), 4);
        assert_eq!(points("24h").len(), 5);
        assert_eq!(used_pct(Some(0), Some(0)), None);
        assert_eq!(used_pct(Some(1), Some(2)), None);
        for age in 1..=21 {
            insert(age, 1, &sample);
        }
        let latest = points("24h");
        assert_eq!(latest.len(), 20);
        assert_eq!(
            (latest[0].created_at, latest[19].created_at),
            (now - 19, now)
        );
    }

    #[tokio::test]
    async fn scheduled_checks_and_status_events_are_isolated_and_deduplicated() {
        let _lock = ENV_LOCK.lock().await;
        let (state, addr, dir, op1, op2, _) = setup_app().await;
        let fake_ssh = write_fake_ssh(&dir, &dir.join("argv.log"));
        let _guard = EnvGuard::set("ZAOOK_SSH_BIN", &fake_ssh);
        for blank in [json!(null), json!(""), json!(" ")] {
            let input: ServerInput =
                serde_json::from_value(json!({"inspect_interval_secs":blank})).unwrap();
            assert_eq!(input.inspect_interval_secs, None);
        }
        let mut body = json!({"name":"edge", "host":"ok.example", "username":"deploy",
            "private_key":SAMPLE_KEY, "inspect_interval_secs":59});
        request_json(addr, "POST", "/servers", &op1, &body.to_string(), 400).await;
        body["inspect_interval_secs"] = json!(300);
        let created = request_json(addr, "POST", "/servers", &op1, &body.to_string(), 200).await;
        let id = created["data"]["id"].as_i64().unwrap();
        let path = format!("/servers/{id}");
        body.as_object_mut().unwrap().remove("private_key");
        body.as_object_mut()
            .unwrap()
            .remove("inspect_interval_secs");
        request_json(addr, "POST", &format!("{path}/test"), &op1, "{}", 200).await;
        let before = request_json(addr, "GET", "/servers/summary", &op1, "", 200).await;
        assert_eq!(
            before["data"],
            json!({"total":1,"ok":1,"error":0,"unknown":0,"last_inspect_at":null})
        );
        let inbox = request_json(addr, "GET", "/events", &op1, "", 200).await;
        assert!(inbox["data"]["items"].as_array().unwrap().is_empty());
        for (host, expected) in [
            ("fail.example", "error"),
            ("ok.example", "ok"),
            ("fail.example", "error"),
        ] {
            body["host"] = json!(host);
            let updated = request_json(addr, "PUT", &path, &op1, &body.to_string(), 200).await;
            assert_eq!(updated["data"]["inspect_interval_secs"], 300);
            state
                .db
                .with_conn(move |c| {
                    c.execute("UPDATE servers SET last_inspect_at = 0 WHERE id = ?1", [id])?;
                    Ok(())
                })
                .await
                .unwrap();
            inspect_due(&state, 1, id).await.unwrap();
            inspect_due(&state, 1, id).await.unwrap();
            let list = request_json(addr, "GET", "/servers", &op1, "", 200).await;
            let node = &list["data"]["items"][0];
            assert_eq!(node["last_status"], expected);
            assert_eq!(
                node["last_inspect_at"],
                node["latest_inspection"]["created_at"]
            );
            assert_eq!(node["last_check_at"], node["last_inspect_at"]);
        }
        let metrics = request_json(
            addr,
            "GET",
            &format!("{path}/metrics?range=1h"),
            &op1,
            "",
            200,
        )
        .await;
        let items = metrics["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert!(items[0]["mem_used_pct"].is_null() && items[2]["load1"].is_null());
        assert_eq!(items[1]["mem_used_pct"], 50.0);
        assert_eq!(items[1]["disk_used_pct"], 25.0);
        request_json(
            addr,
            "GET",
            &format!("{path}/metrics?range=7d"),
            &op1,
            "",
            400,
        )
        .await;
        request_json(
            addr,
            "GET",
            &format!("{path}/metrics?range=6h"),
            &op2,
            "",
            404,
        )
        .await;
        let summary = request_json(addr, "GET", "/servers/summary", &op1, "", 200).await;
        assert_eq!(summary["data"]["last_inspect_at"], items[2]["created_at"]);
        assert_eq!(summary["data"]["error"], 1);
        let other = request_json(addr, "GET", "/servers/summary", &op2, "", 200).await;
        assert_eq!(other["data"]["total"], 0);
        let inbox = request_json(addr, "GET", "/events", &op1, "", 200).await;
        let events = inbox["data"]["items"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["level"], "info");
        assert_eq!(events[1]["level"], "error");
        for event in events {
            assert_eq!(event["kind"], "server.status");
            assert!(event["title"].as_str().unwrap().contains("edge"));
            for private in ["Permission denied", "example", "PRIVATE KEY", "deploy"] {
                assert!(!event.to_string().contains(private));
            }
        }
        let other = request_json(addr, "GET", "/events", &op2, "", 200).await;
        assert!(other["data"]["items"].as_array().unwrap().is_empty());
        body["inspect_interval_secs"] = json!(86401);
        request_json(addr, "PUT", &path, &op1, &body.to_string(), 400).await;
        body["inspect_interval_secs"] = json!("");
        let kept = request_json(addr, "PUT", &path, &op1, &body.to_string(), 200).await;
        assert_eq!(kept["data"]["inspect_interval_secs"], 300);
        body["inspect_interval_secs"] = json!(0);
        let manual = request_json(addr, "PUT", &path, &op1, &body.to_string(), 200).await;
        assert_eq!(manual["data"]["inspect_interval_secs"], 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn validates_server_fields_strictly() {
        assert_eq!(validate_name(" web-01 ").unwrap(), "web-01");
        assert!(validate_name("   ").is_err());
        assert!(validate_name(&"a".repeat(65)).is_err());

        assert_eq!(validate_host("192.0.2.10").unwrap(), "192.0.2.10");
        assert_eq!(validate_host("2001:db8::1").unwrap(), "2001:db8::1");
        assert_eq!(
            validate_host("web-01.example.com").unwrap(),
            "web-01.example.com"
        );
        for bad_host in [
            "",
            "-oProxyCommand=id",
            "-p",
            "host;id",
            "host$(id)",
            "host name",
            ".example.com",
            "example.com.",
            "a..b",
            "-bad.example.com",
            "bad-.example.com",
        ] {
            assert!(validate_host(bad_host).is_err(), "should reject {bad_host}");
        }
        assert!(validate_host(&"a".repeat(254)).is_err());

        assert_eq!(validate_port(None).unwrap(), 22);
        assert_eq!(validate_port(Some(2222)).unwrap(), 2222);
        assert!(validate_port(Some(0)).is_err());
        assert!(validate_port(Some(65536)).is_err());

        assert_eq!(validate_username("root").unwrap(), "root");
        assert_eq!(validate_username("_deploy.1-a").unwrap(), "_deploy.1-a");
        for bad_user in ["", "Root", "1user", "user name", "a;id", &"a".repeat(33)] {
            assert!(
                validate_username(bad_user).is_err(),
                "should reject {bad_user}"
            );
        }

        assert!(validate_group_name("").is_ok());
        assert!(validate_group_name("prod").is_ok());
        assert!(validate_group_name(&"g".repeat(65)).is_err());

        assert_eq!(validate_auth_kind("").unwrap(), "key");
        assert_eq!(validate_auth_kind("key").unwrap(), "key");
        assert!(validate_auth_kind("password").is_err());

        assert!(validate_private_key(SAMPLE_KEY).is_ok());
        assert!(validate_private_key(SAMPLE_KEY_2).is_ok());
        assert!(validate_private_key("").is_err());
        assert!(validate_private_key("not a key").is_err());
        assert!(validate_private_key("-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n").is_err());
        assert!(
            validate_private_key(
                "-----BEGIN OPENSSH PRIVATE KEY-----\n\n-----END OPENSSH PRIVATE KEY-----"
            )
            .is_err()
        );
        let huge = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----",
            "A".repeat(MAX_PRIVATE_KEY_BYTES + 10)
        );
        assert!(validate_private_key(&huge).is_err());
    }

    #[test]
    fn parses_inspection_output_and_tolerates_garbage() {
        let full = "\
===HOSTNAME===
prod-web-1
===KERNEL===
Linux 6.8.0-generic
===LOADAVG===
1.25 0.90 0.70 2/300 1234
===UPTIME===
86405.9 100000.0
===MEMINFO===
MemTotal:       4096000 kB
MemFree:        1000000 kB
MemAvailable:   2500000 kB
===DISK===
Filesystem 1024-blocks Used Available Capacity Mounted on
/dev/sda1 20971520 5242880 15728640 25% /
===CPUS===
8
===SYSTEMD===
degraded
===END===
";
        let d = parse_inspection_output(full);
        assert_eq!(d.hostname.as_deref(), Some("prod-web-1"));
        assert_eq!(d.kernel.as_deref(), Some("Linux 6.8.0-generic"));
        assert_eq!(d.uptime_secs, Some(86405));
        assert_eq!(d.load1, Some(1.25));
        assert_eq!(d.load5, Some(0.9));
        assert_eq!(d.load15, Some(0.7));
        assert_eq!(d.mem_total_bytes, Some(4_096_000 * 1024));
        assert_eq!(d.mem_available_bytes, Some(2_500_000 * 1024));
        assert_eq!(d.disk_total_bytes, Some(20_971_520 * 1024));
        assert_eq!(d.disk_free_bytes, Some(15_728_640 * 1024));
        assert_eq!(d.cpus, Some(8));
        assert_eq!(d.systemd_state.as_deref(), Some("degraded"));

        let partial = "===HOSTNAME===\nbare\n===SYSTEMD===\n===END===\n";
        let p = parse_inspection_output(partial);
        assert_eq!(p.hostname.as_deref(), Some("bare"));
        assert!(p.systemd_state.is_none());
        assert!(p.mem_total_bytes.is_none());
        assert!(p.cpus.is_none());

        let garbage = parse_inspection_output("random junk\n===LOADAVG===\nNaN -1 inf\n");
        assert!(garbage.hostname.is_none());
        assert!(garbage.load1.is_none());
        assert!(garbage.load5.is_none());
        assert!(garbage.load15.is_none());
    }

    #[test]
    fn existing_epoch_db_auto_creates_server_tables() {
        let dir = std::env::temp_dir().join(format!("zaook-srv-schema-{}", random_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("zaook.db");
        drop(Db::open(&path).unwrap());
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("DROP TABLE server_inspections; DROP TABLE servers;")
                .unwrap();
        }
        let reopened = Db::open(&path).unwrap();
        let count: i64 = reopened.conn_count_tables(&["servers", "server_inspections"]);
        assert_eq!(count, 2);
        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    // Small helper used only by the schema auto-create test above.
    trait TableCheck {
        fn conn_count_tables(&self, names: &[&str]) -> i64;
    }
    impl TableCheck for Db {
        fn conn_count_tables(&self, names: &[&str]) -> i64 {
            let names: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(self.with_conn(move |conn| {
                let mut total = 0i64;
                for name in names {
                    total += conn.query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [name],
                        |r| r.get::<_, i64>(0),
                    )?;
                }
                Ok(total)
            }))
            .unwrap()
        }
    }

    #[tokio::test]
    async fn fake_ssh_verifies_argv_permissions_cleanup_and_timeout() {
        let _lock = ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("zaook-srv-ssh-{}", random_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("argv.log");
        let fake_ssh = write_fake_ssh(&dir, &log_path);
        let _guard = EnvGuard::set("ZAOOK_SSH_BIN", &fake_ssh);

        let out = run_ssh_with_timeout(
            &dir,
            "ok.example",
            2222,
            "deploy",
            SAMPLE_KEY,
            INSPECT_REMOTE_CMD,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let parsed = parse_inspection_output(&out);
        assert_eq!(parsed.hostname.as_deref(), Some("web-01"));
        assert_eq!(parsed.cpus, Some(4));

        let argv: Vec<String> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        let pair_pos = |a: &str, b: &str| argv.windows(2).any(|w| w[0] == a && w[1] == b);
        assert!(pair_pos("-F", "/dev/null"), "{argv:?}");
        assert!(pair_pos("-o", "BatchMode=yes"), "{argv:?}");
        assert!(pair_pos("-o", "ConnectTimeout=8"), "{argv:?}");
        assert!(pair_pos("-o", "NumberOfPasswordPrompts=0"), "{argv:?}");
        assert!(
            pair_pos("-o", "StrictHostKeyChecking=accept-new"),
            "{argv:?}"
        );
        let kh = format!(
            "UserKnownHostsFile={}",
            dir.join("servers_known_hosts").display()
        );
        assert!(pair_pos("-o", &kh), "{argv:?}");
        assert!(pair_pos("-p", "2222"), "{argv:?}");
        assert!(pair_pos("-l", "deploy"), "{argv:?}");
        assert!(pair_pos("--", "ok.example"), "{argv:?}");
        assert!(argv.iter().any(|l| l == "MODE:600"), "{argv:?}");
        assert!(fs::read_dir(dir.join("tmp")).unwrap().count() == 0);

        let err = run_ssh_with_timeout(
            &dir,
            "fail.example",
            22,
            "root",
            SAMPLE_KEY,
            TEST_REMOTE_CMD,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("255"));
        assert!(!err.to_string().contains("BEGIN OPENSSH"));
        assert!(fs::read_dir(dir.join("tmp")).unwrap().count() == 0);

        let timeout_err = run_ssh_with_timeout(
            &dir,
            "slow.example",
            22,
            "root",
            SAMPLE_KEY,
            TEST_REMOTE_CMD,
            Duration::from_millis(250),
        )
        .await
        .unwrap_err();
        assert_eq!(timeout_err.code(), "ssh_timeout");
        assert!(fs::read_dir(dir.join("tmp")).unwrap().count() == 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn api_crud_isolation_rbac_retention_and_inventory() {
        let _lock = ENV_LOCK.lock().await;
        let (state, addr, dir, op1, op2, viewer) = setup_app().await;
        let log_path = dir.join("argv.log");
        let fake_ssh = write_fake_ssh(&dir, &log_path);
        let _guard = EnvGuard::set("ZAOOK_SSH_BIN", &fake_ssh);

        // Create ok, failing, and disabled servers.
        let created = request_json(
            addr,
            "POST",
            "/servers",
            &op1,
            &json!({
                "name": "web-01",
                "host": "ok.example",
                "port": 2222,
                "username": "deploy",
                "group_name": "prod",
                "enabled": true,
                "private_key": SAMPLE_KEY
            })
            .to_string(),
            200,
        )
        .await;
        let id_ok = created["data"]["id"].as_i64().unwrap();
        assert_eq!(created["data"]["has_key"], true);
        assert!(!created.to_string().contains("BEGIN OPENSSH"));
        assert!(!created.to_string().contains("v1:"));

        // Duplicate name for same user -> 409.
        request_json(
            addr,
            "POST",
            "/servers",
            &op1,
            &json!({
                "name": "web-01",
                "host": "ok.example",
                "port": 22,
                "username": "deploy",
                "private_key": SAMPLE_KEY
            })
            .to_string(),
            409,
        )
        .await;

        let fail_srv = request_json(
            addr,
            "POST",
            "/servers",
            &op1,
            &json!({
                "name": "bad-01",
                "host": "fail.example",
                "port": 22,
                "username": "root",
                "group_name": "staging",
                "enabled": true,
                "private_key": SAMPLE_KEY
            })
            .to_string(),
            200,
        )
        .await;
        let id_fail = fail_srv["data"]["id"].as_i64().unwrap();

        let dis_srv = request_json(
            addr,
            "POST",
            "/servers",
            &op1,
            &json!({
                "name": "off-01",
                "host": "ok.example",
                "port": 22,
                "username": "root",
                "group_name": "staging",
                "enabled": false,
                "private_key": SAMPLE_KEY
            })
            .to_string(),
            200,
        )
        .await;
        let id_off = dis_srv["data"]["id"].as_i64().unwrap();

        // Update with empty private_key keeps existing encrypted key.
        let enc_before: String = state
            .db
            .with_conn(move |c| {
                Ok(c.query_row(
                    "SELECT private_key_enc FROM servers WHERE id = ?1",
                    [id_ok],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        let updated = request_json(
            addr,
            "PUT",
            &format!("/servers/{id_ok}"),
            &op1,
            &json!({
                "name": "web-01",
                "host": "ok.example",
                "port": 2222,
                "username": "deploy",
                "group_name": "production",
                "enabled": true,
                "private_key": ""
            })
            .to_string(),
            200,
        )
        .await;
        assert_eq!(updated["data"]["group_name"], "production");
        let enc_after: String = state
            .db
            .with_conn(move |c| {
                Ok(c.query_row(
                    "SELECT private_key_enc FROM servers WHERE id = ?1",
                    [id_ok],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(enc_before, enc_after);

        // Rotate key on PUT.
        request_json(
            addr,
            "PUT",
            &format!("/servers/{id_ok}"),
            &op1,
            &json!({
                "name": "web-01",
                "host": "ok.example",
                "port": 2222,
                "username": "deploy",
                "group_name": "production",
                "enabled": true,
                "private_key": SAMPLE_KEY_2
            })
            .to_string(),
            200,
        )
        .await;
        let enc_rotated: String = state
            .db
            .with_conn(move |c| {
                Ok(c.query_row(
                    "SELECT private_key_enc FROM servers WHERE id = ?1",
                    [id_ok],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_ne!(enc_before, enc_rotated);

        // Connectivity test.
        let tested = request_json(
            addr,
            "POST",
            &format!("/servers/{id_ok}/test"),
            &op1,
            "{}",
            200,
        )
        .await;
        assert_eq!(tested["data"]["ok"], true);
        assert_eq!(tested["data"]["status"], "ok");

        // Inspect 22 times and confirm retention keeps latest 20.
        for _ in 0..22 {
            let ins = request_json(
                addr,
                "POST",
                &format!("/servers/{id_ok}/inspect"),
                &op1,
                "{}",
                200,
            )
            .await;
            assert_eq!(ins["data"]["status"], "ok");
            assert_eq!(ins["data"]["data"]["cpus"], 4);
        }
        let history = request_json(
            addr,
            "GET",
            &format!("/servers/{id_ok}/inspections"),
            &op1,
            "",
            200,
        )
        .await;
        assert_eq!(history["data"]["items"].as_array().unwrap().len(), 20);

        // inspect-all skips disabled server and isolates failing server.
        let batch = request_json(addr, "POST", "/servers/inspect-all", &op1, "{}", 200).await;
        assert_eq!(batch["data"]["total"], 2);
        assert_eq!(batch["data"]["ok"], 1);
        assert_eq!(batch["data"]["error"], 1);
        assert!(
            !batch["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == id_off)
        );

        // Cross-user isolation: op2 sees empty list and gets 404 on op1's server.
        let op2_list = request_json(addr, "GET", "/servers", &op2, "", 200).await;
        assert!(op2_list["data"]["items"].as_array().unwrap().is_empty());
        request_json(
            addr,
            "GET",
            &format!("/servers/{id_ok}/inspections"),
            &op2,
            "",
            404,
        )
        .await;
        request_json(
            addr,
            "PUT",
            &format!("/servers/{id_ok}"),
            &op2,
            &json!({"name":"x","host":"ok.example","port":22,"username":"root"}).to_string(),
            404,
        )
        .await;
        request_json(addr, "DELETE", &format!("/servers/{id_ok}"), &op2, "", 404).await;
        request_json(
            addr,
            "POST",
            &format!("/servers/{id_ok}/test"),
            &op2,
            "{}",
            404,
        )
        .await;
        request_json(
            addr,
            "POST",
            &format!("/servers/{id_ok}/inspect"),
            &op2,
            "{}",
            404,
        )
        .await;

        // Viewer RBAC: GET allowed, writes forbidden.
        request_json(addr, "GET", "/servers", &viewer, "", 200).await;
        request_json(addr, "POST", "/servers", &viewer, "{}", 403).await;
        request_json(
            addr,
            "PUT",
            &format!("/servers/{id_ok}"),
            &viewer,
            "{}",
            403,
        )
        .await;
        request_json(
            addr,
            "DELETE",
            &format!("/servers/{id_ok}"),
            &viewer,
            "",
            403,
        )
        .await;
        request_json(
            addr,
            "POST",
            &format!("/servers/{id_ok}/test"),
            &viewer,
            "{}",
            403,
        )
        .await;
        request_json(
            addr,
            "POST",
            &format!("/servers/{id_ok}/inspect"),
            &viewer,
            "{}",
            403,
        )
        .await;
        request_json(addr, "POST", "/servers/inspect-all", &viewer, "{}", 403).await;

        // Resource inventory integration & secret non-leakage.
        let inv = request_json(addr, "GET", "/health-center/resources", &op1, "", 200).await;
        let inv_str = inv.to_string();
        assert!(inv_str.contains("web-01") && inv_str.contains("bad-01"));
        assert!(!inv_str.contains("BEGIN") && !inv_str.contains("v1:"));

        // Resource scope filtering for `server`.
        state
            .db
            .with_conn(|c| {
                c.execute(
                    "INSERT INTO user_resource_scopes (user_id, resource_type, resource_id, actions_json, created_at, updated_at)
                     VALUES (1, 'server', 'web-01', '[\"read\"]', 0, 0)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let scoped = request_json(addr, "GET", "/health-center/resources", &op1, "", 200).await;
        let server_names: Vec<&str> = scoped["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "server" && i["id"] != "local")
            .filter_map(|i| i["name"].as_str())
            .collect();
        assert_eq!(server_names, vec!["web-01"]);

        // Secret never appears in GET /servers or audit logs.
        let list_json = request_json(addr, "GET", "/servers", &op1, "", 200)
            .await
            .to_string();
        let audit_json = request_json(addr, "GET", "/audit/logs", &op1, "", 200)
            .await
            .to_string();
        for blob in [list_json, audit_json] {
            assert!(!blob.contains("BEGIN OPENSSH"));
            assert!(!blob.contains("MIIEvQIB"));
            assert!(!blob.contains("v1:"));
        }

        // Delete cascades inspections.
        request_json(
            addr,
            "DELETE",
            &format!("/servers/{id_fail}"),
            &op1,
            "",
            200,
        )
        .await;
        request_json(addr, "DELETE", &format!("/servers/{id_ok}"), &op1, "", 200).await;
        let left: i64 = state
            .db
            .with_conn(move |c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM server_inspections WHERE server_id = ?1",
                    [id_ok],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(left, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}
