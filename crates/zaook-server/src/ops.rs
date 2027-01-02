//! 阶段 4：进程 / 监听端口 / systemd 服务 / Crontab 运维执行层。
//!
//! 约束：
//! - 所有系统动作都是预定义操作 + 参数校验，不拼接 shell 命令字符串；
//! - 危险操作要求 `confirm: true`，由接口层写入审计日志；
//! - systemd / crontab 不可用时返回 `available: false` 与说明，不伪造数据。

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use crate::{api::AppState, error::AppError};

// ---------------------------------------------------------------------------
// 通用
// ---------------------------------------------------------------------------

pub struct CmdOut {
    pub missing: bool,
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

// Once the retained prefix is full, keep draining so the child can exit.
pub(crate) async fn capture_output(
    mut reader: impl AsyncRead + Unpin,
    bytes: &mut Vec<u8>,
    limit: u64,
) -> std::io::Result<()> {
    (&mut reader).take(limit).read_to_end(bytes).await?;
    if bytes.len() as u64 == limit {
        tokio::io::copy(&mut reader, &mut tokio::io::sink()).await?;
    }
    Ok(())
}

pub(crate) async fn capture_log_text(
    reader: impl AsyncRead + Unpin,
    max_chars: usize,
) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    // UTF-8 characters occupy up to four bytes. The extra byte lets callers detect truncation.
    capture_output(reader, &mut bytes, (4 * max_chars + 1) as u64).await?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()))
}

/// A child created with `process_group(0)`. Kill descendants if the operation is interrupted.
#[cfg(unix)]
pub(crate) struct ChildProcessGroup(Option<u32>);

#[cfg(unix)]
impl ChildProcessGroup {
    pub(crate) fn new(child: &tokio::process::Child) -> Self {
        Self(child.id())
    }

    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

#[cfg(unix)]
impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: process_group(0) reserved a group for this child.
            unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
        }
    }
}

async fn run_cmd_with_input(
    program: &str,
    args: &[&str],
    input: Option<Vec<u8>>,
    timeout_secs: u64,
    output_limit: u64,
) -> Result<CmdOut, AppError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CmdOut {
                missing: true,
                ok: false,
                stdout: String::new(),
                stderr: format!("{program}: command not found"),
            });
        }
        Err(e) => return Err(AppError::Internal(format!("spawn {program}: {e}"))),
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let wait = tokio::time::timeout(Duration::from_secs(timeout_secs), async {
        let wait = async {
            if let Some(bytes) = input
                && let Some(mut stdin) = child.stdin.take()
            {
                let _ = stdin.write_all(&bytes).await;
            }
            child.wait().await
        };
        tokio::try_join!(
            wait,
            capture_output(stdout, &mut out, output_limit),
            capture_output(stderr, &mut err, output_limit),
        )
    }).await;
    match wait {
        Ok(Ok((status, (), ()))) => {
            let [stdout, stderr] = [out, err].map(|bytes| {
                String::from_utf8(bytes)
                    .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
            });
            Ok(CmdOut { missing: false, ok: status.success(), stdout, stderr })
        }
        Ok(Err(e)) => Err(AppError::Internal(format!("wait {program}: {e}"))),
        Err(_) => Err(AppError::api(
            StatusCode::REQUEST_TIMEOUT,
            "command_timeout",
            rust_i18n::t!("ops.command_timeout", program = program).to_string(),
        )),
    }
}

async fn run_cmd(program: &str, args: &[&str], timeout_secs: u64) -> Result<CmdOut, AppError> {
    run_cmd_with_input(program, args, None, timeout_secs, u64::MAX).await
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn backups_dir(state: &AppState, sub: &str) -> PathBuf {
    state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("backups")
        .join(sub)
}

fn confirm_required() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "confirm_required",
        rust_i18n::t!("ops.confirm_required").to_string(),
    )
}

// ---------------------------------------------------------------------------
// 进程
// ---------------------------------------------------------------------------

static PROC_CPU: OnceLock<Mutex<HashMap<u32, (Instant, u64)>>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub user: String,
    pub state: String,
    pub cpu_pct: f64,
    pub rss_bytes: u64,
    pub mem_pct: f64,
    pub started_at: u64,
    /// `/proc/<pid>/stat` 第 22 字段（时钟滴答），终止进程前用它防 PID 复用误杀。
    pub start_ticks: u64,
    pub cmdline: String,
    pub exe: String,
    pub cwd: String,
    pub nice: i32,
    pub threads: u32,
    pub fds: u32,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct ProcessList {
    pub items: Vec<ProcessInfo>,
    pub total: usize,
    pub timestamp_ms: u64,
}

#[derive(Debug, Deserialize, Default)]
pub struct ProcessQuery {
    pub search: Option<String>,
    pub sort: Option<String>,
    pub order: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug)]
struct ProcStat {
    #[allow(dead_code)]
    pid: u32,
    ppid: u32,
    comm: String,
    state: char,
    nice: i32,
    utime: u64,
    stime: u64,
    starttime: u64,
    rss_pages: u64,
}

fn parse_proc_stat(text: &str) -> Option<ProcStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid: u32 = text[..open].trim().parse().ok()?;
    let comm = text[open + 1..close].to_string();
    let rest: Vec<&str> = text[close + 1..].split_whitespace().collect();
    if rest.len() < 22 {
        return None;
    }
    let num = |i: usize| rest.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let nice = rest
        .get(16)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0) as i32;
    Some(ProcStat {
        pid,
        ppid: num(1) as u32,
        comm,
        state: rest[0].chars().next().unwrap_or('?'),
        nice,
        utime: num(11),
        stime: num(12),
        starttime: num(19),
        rss_pages: num(21),
    })
}

fn clk_tck() -> f64 {
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if v > 0 { v as f64 } else { 100.0 }
}

fn page_size() -> u64 {
    let v = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if v > 0 { v as u64 } else { 4096 }
}

fn boot_time_unix() -> u64 {
    if let Ok(text) = fs::read_to_string("/proc/stat") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("btime ")
                && let Ok(v) = rest.trim().parse::<u64>()
            {
                return v;
            }
        }
    }
    0
}

fn mem_total_bytes() -> u64 {
    if let Ok(text) = fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:")
                && let Some(kb) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
            {
                return kb * 1024;
            }
        }
    }
    0
}

fn uid_names() -> HashMap<u32, String> {
    let mut out = HashMap::new();
    if let Ok(text) = fs::read_to_string("/etc/passwd") {
        for line in text.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 3
                && let Ok(uid) = parts[2].parse::<u32>()
            {
                out.insert(uid, parts[0].to_string());
            }
        }
    }
    out
}

fn status_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix(key).map(|rest| rest.trim().to_owned()))
}

fn status_uid(text: &str) -> Option<u32> {
    status_value(text, "Uid:").and_then(|rest| {
        rest.split_whitespace()
            .next()
            .and_then(|v| v.parse::<u32>().ok())
    })
}

fn read_link_lossy(path: String) -> String {
    fs::read_link(path)
        .map(|target| target.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn proc_fd_count(pid: u32) -> u32 {
    fs::read_dir(format!("/proc/{pid}/fd"))
        .map(|entries| entries.count() as u32)
        .unwrap_or(0)
}

fn proc_io_bytes(pid: u32) -> (u64, u64) {
    let mut read = 0;
    let mut written = 0;
    if let Ok(text) = fs::read_to_string(format!("/proc/{pid}/io")) {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("read_bytes:") {
                read = rest.trim().parse().unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("write_bytes:") {
                written = rest.trim().parse().unwrap_or(0);
            }
        }
    }
    (read, written)
}

fn proc_cmdline(pid: u32) -> String {
    match fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(bytes) if !bytes.is_empty() => {
            let parts: Vec<String> = bytes
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).to_string())
                .collect();
            let joined = parts.join(" ");
            if joined.chars().count() > 512 {
                joined.chars().take(512).collect()
            } else {
                joined
            }
        }
        _ => String::new(),
    }
}

fn state_label(s: char) -> &'static str {
    match s {
        'R' => "running",
        'S' => "sleeping",
        'D' => "disk-sleep",
        'Z' => "zombie",
        'T' | 't' => "stopped",
        'I' => "idle",
        'X' | 'x' => "dead",
        _ => "other",
    }
}

pub fn collect_processes() -> Vec<ProcessInfo> {
    let clk = clk_tck();
    let page = page_size();
    let boot = boot_time_unix();
    let mem_total = mem_total_bytes();
    let users = uid_names();
    let now_unix = now_unix();
    let now_instant = Instant::now();

    let mut cache = PROC_CPU
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut next_cache: HashMap<u32, (Instant, u64)> = HashMap::with_capacity(cache.len());
    let mut items = Vec::new();

    let Ok(entries) = fs::read_dir("/proc") else {
        return items;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(pid) = fname.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat_text) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(st) = parse_proc_stat(&stat_text) else {
            continue;
        };
        let ticks = st.utime + st.stime;
        let started_at = boot + (st.starttime as f64 / clk) as u64;
        let elapsed = now_unix.saturating_sub(started_at).max(1) as f64;
        let cpu_pct = match cache.get(&pid) {
            Some((prev_at, prev_ticks)) if *prev_ticks <= ticks => {
                let dt = now_instant.duration_since(*prev_at).as_secs_f64();
                if dt > 0.05 {
                    ((ticks - prev_ticks) as f64 / clk) / dt * 100.0
                } else {
                    0.0
                }
            }
            _ => (ticks as f64 / clk) / elapsed * 100.0,
        };
        next_cache.insert(pid, (now_instant, ticks));
        let rss_bytes = st.rss_pages.saturating_mul(page);
        let mem_pct = if mem_total > 0 {
            rss_bytes as f64 / mem_total as f64 * 100.0
        } else {
            0.0
        };
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let user = status_uid(&status)
            .map(|uid| users.get(&uid).cloned().unwrap_or_else(|| uid.to_string()))
            .unwrap_or_else(|| "-".to_string());
        let threads = status_value(&status, "Threads:")
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        let (io_read_bytes, io_write_bytes) = proc_io_bytes(pid);
        items.push(ProcessInfo {
            pid,
            ppid: st.ppid,
            name: st.comm,
            user,
            state: state_label(st.state).to_string(),
            cpu_pct: (cpu_pct * 10.0).round() / 10.0,
            rss_bytes,
            mem_pct: (mem_pct * 10.0).round() / 10.0,
            started_at,
            start_ticks: st.starttime,
            cmdline: proc_cmdline(pid),
            exe: read_link_lossy(format!("/proc/{pid}/exe")),
            cwd: read_link_lossy(format!("/proc/{pid}/cwd")),
            nice: st.nice,
            threads,
            fds: proc_fd_count(pid),
            io_read_bytes,
            io_write_bytes,
        });
    }
    *cache = next_cache;
    items
}

pub fn process_list(query: &ProcessQuery) -> ProcessList {
    let mut items = collect_processes();
    let total = items.len();
    if let Some(search) = query
        .search
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        && !search.is_empty()
    {
        items.retain(|p| {
            p.name.to_ascii_lowercase().contains(&search)
                || p.cmdline.to_ascii_lowercase().contains(&search)
                || p.exe.to_ascii_lowercase().contains(&search)
                || p.user.to_ascii_lowercase().contains(&search)
                || p.pid.to_string() == search
        });
    }
    let sort = query.sort.as_deref().unwrap_or("cpu");
    let desc = query.order.as_deref().unwrap_or("desc") != "asc";
    items.sort_by(|a, b| {
        let ord = match sort {
            "pid" => a.pid.cmp(&b.pid),
            "mem" => a.rss_bytes.cmp(&b.rss_bytes),
            "name" => a
                .name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase()),
            "start" => a.started_at.cmp(&b.started_at),
            _ => a
                .cpu_pct
                .partial_cmp(&b.cpu_pct)
                .unwrap_or(std::cmp::Ordering::Equal),
        };
        if desc { ord.reverse() } else { ord }
    });
    let limit = query.limit.unwrap_or(200).clamp(1, 500) as usize;
    items.truncate(limit);
    ProcessList {
        items,
        total,
        timestamp_ms: now_unix() * 1000,
    }
}

fn parse_signal(signal: &str) -> Result<libc::c_int, AppError> {
    match signal {
        "TERM" => Ok(libc::SIGTERM),
        "KILL" => Ok(libc::SIGKILL),
        _ => Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_signal",
            rust_i18n::t!("ops.invalid_signal").to_string(),
        )),
    }
}

async fn stat_checked(
    pid: u32,
    start_ticks: u64,
    state: &AppState,
    actor: &str,
    ip: &str,
    action: &'static str,
    detail: serde_json::Value,
) -> Result<ProcStat, AppError> {
    let stat_text = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| {
        AppError::api(
            StatusCode::NOT_FOUND,
            "process_not_found",
            rust_i18n::t!("ops.process_gone").to_string(),
        )
    })?;
    let parsed = parse_proc_stat(&stat_text).ok_or_else(|| {
        AppError::api(
            StatusCode::INTERNAL_SERVER_ERROR,
            "process_stat_failed",
            rust_i18n::t!("ops.process_gone").to_string(),
        )
    })?;
    if parsed.starttime != start_ticks {
        let mut mismatch = detail;
        mismatch["reason"] = serde_json::json!("start_time_mismatch");
        let _ = crate::audit::write_audit(
            &state.db,
            actor,
            ip,
            action,
            &format!("pid {pid}"),
            "failure",
            &mismatch,
            0,
        )
        .await;
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "process_changed",
            rust_i18n::t!("ops.process_changed").to_string(),
        ));
    }
    Ok(parsed)
}

fn is_protected_pid(pid: u32) -> bool {
    pid <= 1 || pid == std::process::id()
}

async fn signal_pid(
    pid: u32,
    start_ticks: u64,
    signal: &str,
    signal_number: libc::c_int,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    let st = stat_checked(
        pid,
        start_ticks,
        state,
        actor,
        ip,
        "process.signal",
        serde_json::json!({"signal": signal}),
    )
    .await?;
    if is_protected_pid(pid) {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "process_protected",
            rust_i18n::t!("ops.process_protected").to_string(),
        ));
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, signal_number) };
    let ok = rc == 0;
    // Capture errno immediately after kill(), before any await can clobber it.
    let errno = (!ok).then(std::io::Error::last_os_error);
    let detail = if ok {
        serde_json::json!({"signal": signal, "name": st.comm})
    } else {
        serde_json::json!({
            "signal": signal,
            "name": st.comm,
            "errno": errno.as_ref().and_then(|e| e.raw_os_error())
        })
    };
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "process.signal",
        &format!("pid {pid}"),
        if ok { "success" } else { "failure" },
        &detail,
        0,
    )
    .await;
    if let Some(errno) = errno {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "signal_failed",
            rust_i18n::t!("ops.signal_failed", detail = errno.to_string()).to_string(),
        ));
    }
    Ok(serde_json::json!({ "ok": true, "pid": pid, "signal": signal }))
}

pub async fn signal_process(
    pid: u32,
    start_ticks: u64,
    signal: &str,
    confirm: bool,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    if !confirm {
        return Err(confirm_required());
    }
    let sig = parse_signal(signal)?;
    signal_pid(pid, start_ticks, signal, sig, actor, ip, state).await
}

#[derive(Debug, Clone, Deserialize)]
pub struct SignalTarget {
    pub pid: u32,
    pub start_ticks: u64,
}

pub async fn signal_batch(
    targets: &[SignalTarget],
    signal: &str,
    confirm: bool,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    if !confirm {
        return Err(confirm_required());
    }
    if targets.is_empty() || targets.len() > 64 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_targets",
            rust_i18n::t!("ops.invalid_targets").to_string(),
        ));
    }
    let sig = parse_signal(signal)?;
    let mut results = Vec::with_capacity(targets.len());
    let mut succeeded = 0usize;
    for target in targets {
        match signal_pid(
            target.pid,
            target.start_ticks,
            signal,
            sig,
            actor,
            ip,
            state,
        )
        .await
        {
            Ok(_) => {
                succeeded += 1;
                results.push(serde_json::json!({"pid": target.pid, "ok": true}));
            }
            Err(error) => results.push(serde_json::json!({
                "pid": target.pid,
                "ok": false,
                "code": error.code(),
                "message": error.public_message(),
            })),
        }
    }
    Ok(serde_json::json!({
        "total": results.len(),
        "succeeded": succeeded,
        "results": results,
    }))
}

pub async fn renice_process(
    pid: u32,
    start_ticks: u64,
    nice: i32,
    confirm: bool,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    if !confirm {
        return Err(confirm_required());
    }
    if !(-20..=19).contains(&nice) {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_nice",
            rust_i18n::t!("ops.invalid_nice").to_string(),
        ));
    }
    let st = stat_checked(
        pid,
        start_ticks,
        state,
        actor,
        ip,
        "process.nice",
        serde_json::json!({"nice": nice}),
    )
    .await?;
    if pid <= 1 {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "process_protected",
            rust_i18n::t!("ops.process_protected").to_string(),
        ));
    }
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice) };
    let ok = rc == 0;
    let errno = std::io::Error::last_os_error();
    let detail = if ok {
        serde_json::json!({"nice": nice, "name": st.comm})
    } else {
        serde_json::json!({"nice": nice, "name": st.comm, "errno": errno.raw_os_error()})
    };
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "process.nice",
        &format!("pid {pid}"),
        if ok { "success" } else { "failure" },
        &detail,
        0,
    )
    .await;
    if !ok {
        let (status, code, message) = match errno.raw_os_error().unwrap_or(0) {
            libc::ESRCH => (
                StatusCode::NOT_FOUND,
                "process_gone",
                rust_i18n::t!("ops.process_gone").to_string(),
            ),
            libc::EPERM | libc::EACCES => (
                StatusCode::FORBIDDEN,
                "nice_denied",
                rust_i18n::t!("ops.nice_denied", detail = errno.to_string()).to_string(),
            ),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "nice_failed",
                rust_i18n::t!("ops.nice_failed", detail = errno.to_string()).to_string(),
            ),
        };
        return Err(AppError::api(status, code, message));
    }
    Ok(serde_json::json!({"ok": true, "pid": pid, "nice": nice, "name": st.comm}))
}

fn available_cpu_count() -> usize {
    let text = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let count = text
        .lines()
        .filter(|line| line.trim_start().starts_with("processor"))
        .count();
    if count > 0 {
        count
    } else {
        let v = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) };
        if v > 0 { v as usize } else { 1 }
    }
}

pub async fn set_process_affinity(
    pid: u32,
    start_ticks: u64,
    cpus: &[u32],
    confirm: bool,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    if !confirm {
        return Err(confirm_required());
    }
    let available = available_cpu_count();
    let mut unique: Vec<u32> = cpus.to_vec();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() || unique.len() > 64 || unique.iter().any(|&cpu| cpu as usize >= available)
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_cpus",
            rust_i18n::t!("ops.invalid_cpus", count = available).to_string(),
        ));
    }
    let st = stat_checked(
        pid,
        start_ticks,
        state,
        actor,
        ip,
        "process.affinity",
        serde_json::json!({"cpus": unique}),
    )
    .await?;
    if pid <= 1 {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "process_protected",
            rust_i18n::t!("ops.process_protected").to_string(),
        ));
    }
    let words = 1024 / usize::BITS as usize;
    let mut bits = vec![0usize; words];
    for &cpu in &unique {
        let index = cpu as usize;
        bits[index / usize::BITS as usize] |= 1usize << (index % usize::BITS as usize);
    }
    let rc = unsafe {
        libc::sched_setaffinity(
            pid as libc::pid_t,
            words * std::mem::size_of::<usize>(),
            bits.as_ptr() as *const libc::cpu_set_t,
        )
    };
    let ok = rc == 0;
    let errno = std::io::Error::last_os_error();
    let detail = if ok {
        serde_json::json!({"cpus": unique, "name": st.comm})
    } else {
        serde_json::json!({"cpus": unique, "name": st.comm, "errno": errno.raw_os_error()})
    };
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "process.affinity",
        &format!("pid {pid}"),
        if ok { "success" } else { "failure" },
        &detail,
        0,
    )
    .await;
    if !ok {
        let (status, code, message) = match errno.raw_os_error().unwrap_or(0) {
            libc::ESRCH => (
                StatusCode::NOT_FOUND,
                "process_gone",
                rust_i18n::t!("ops.process_gone").to_string(),
            ),
            libc::EPERM | libc::EACCES => (
                StatusCode::FORBIDDEN,
                "affinity_denied",
                rust_i18n::t!("ops.affinity_denied", detail = errno.to_string()).to_string(),
            ),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "affinity_failed",
                rust_i18n::t!("ops.affinity_failed", detail = errno.to_string()).to_string(),
            ),
        };
        return Err(AppError::api(status, code, message));
    }
    Ok(serde_json::json!({"ok": true, "pid": pid, "cpus": unique, "name": st.comm}))
}

// ---------------------------------------------------------------------------
// 进程详情（D-1）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FdEntry {
    pub fd: i32,
    pub target: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MapEntry {
    pub perms: String,
    pub size_kb: u64,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SmapsSummary {
    pub pss_kb: u64,
    pub rss_kb: u64,
    pub shared_clean_kb: u64,
    pub private_dirty_kb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ThreadEntry {
    pub tid: u32,
    pub name: String,
    pub state: String,
}

#[derive(Debug, Serialize)]
pub struct ProcessDetail {
    #[serde(flatten)]
    pub info: ProcessInfo,
    pub environ: Vec<String>,
    pub cpus_allowed: Vec<u32>,
    pub fd_list: Vec<FdEntry>,
    pub fds_total: usize,
    pub maps: Vec<MapEntry>,
    pub maps_total: usize,
    pub smaps: SmapsSummary,
    pub thread_list: Vec<ThreadEntry>,
    pub threads_total: usize,
}

fn classify_fd_target(target: &str) -> &'static str {
    if target.starts_with("socket:[") {
        "socket"
    } else if target.starts_with("pipe:[") {
        "pipe"
    } else if target.starts_with("anon_inode:") {
        "anon"
    } else if target.starts_with('/') {
        "file"
    } else if target.is_empty() {
        "unknown"
    } else {
        "other"
    }
}

fn parse_environ(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .take(128)
        .map(|part| {
            let text = String::from_utf8_lossy(part);
            if text.chars().count() > 300 {
                text.chars().take(300).collect::<String>() + "…"
            } else {
                text.to_string()
            }
        })
        .collect()
}

/// 解析 `Cpus_allowed_list`：`0-3,5` → [0,1,2,3,5]。
pub fn parse_cpu_list(text: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for part in text.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<u32>().ok(), b.parse::<u32>().ok()),
            None => (part.parse::<u32>().ok(), part.parse::<u32>().ok()),
        };
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        if start > end || end - start > 65_535 {
            continue;
        }
        out.extend(start..=end);
        if out.len() >= 1024 {
            out.truncate(1024);
            break;
        }
    }
    out
}

fn parse_proc_environ(pid: u32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/environ"))
        .map(|bytes| parse_environ(&bytes))
        .unwrap_or_default()
}

fn collect_fds(pid: u32) -> (Vec<FdEntry>, usize) {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
        return (out, 0);
    };
    for entry in entries.flatten() {
        let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
        else {
            continue;
        };
        let target = fs::read_link(entry.path())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        out.push(FdEntry {
            fd,
            kind: classify_fd_target(&target).to_string(),
            target,
        });
    }
    out.sort_by_key(|entry| entry.fd);
    let total = out.len();
    out.truncate(200);
    (out, total)
}

fn parse_proc_maps(text: &str) -> (Vec<MapEntry>, usize) {
    let mut sizes: HashMap<String, (String, u64)> = HashMap::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let Some((start, end)) = parts[0].split_once('-') else {
            continue;
        };
        let size = u64::from_str_radix(end, 16)
            .ok()
            .zip(u64::from_str_radix(start, 16).ok())
            .map(|(e, s)| e.saturating_sub(s))
            .unwrap_or(0);
        let perms = parts[1].to_string();
        let path = parts
            .get(5)
            .map(|value| value.to_string())
            .unwrap_or_else(|| "[anonymous]".to_string());
        let entry = sizes.entry(path.clone()).or_insert((perms, 0));
        entry.1 = entry.1.saturating_add(size);
    }
    let total = sizes.len();
    let mut out: Vec<MapEntry> = sizes
        .into_iter()
        .map(|(path, (perms, bytes))| MapEntry {
            perms,
            size_kb: bytes / 1024,
            path,
        })
        .collect();
    out.sort_by(|a, b| b.size_kb.cmp(&a.size_kb).then_with(|| a.path.cmp(&b.path)));
    out.truncate(40);
    (out, total)
}

fn parse_smaps_summary(text: &str) -> SmapsSummary {
    let mut out = SmapsSummary::default();
    for line in text.lines() {
        let Some((key, rest)) = line.trim().split_once(':') else {
            continue;
        };
        let Some(value) = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok())
        else {
            continue;
        };
        match key {
            "Pss" => out.pss_kb = out.pss_kb.saturating_add(value),
            "Rss" => out.rss_kb = out.rss_kb.saturating_add(value),
            "Shared_Clean" => out.shared_clean_kb = out.shared_clean_kb.saturating_add(value),
            "Private_Dirty" => out.private_dirty_kb = out.private_dirty_kb.saturating_add(value),
            _ => {}
        }
    }
    out
}

fn collect_threads(pid: u32) -> (Vec<ThreadEntry>, usize) {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return (out, 0);
    };
    for entry in entries.flatten() {
        let Some(tid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let name = fs::read_to_string(format!("/proc/{pid}/task/{tid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let state = fs::read_to_string(format!("/proc/{pid}/task/{tid}/stat"))
            .ok()
            .and_then(|text| parse_proc_stat(&text))
            .map(|stat| state_label(stat.state).to_string())
            .unwrap_or_else(|| "unknown".to_string());
        out.push(ThreadEntry { tid, name, state });
    }
    out.sort_by_key(|entry| entry.tid);
    let total = out.len();
    out.truncate(64);
    (out, total)
}

pub fn collect_process_detail(pid: u32) -> Result<ProcessDetail, AppError> {
    let info = collect_processes()
        .into_iter()
        .find(|item| item.pid == pid)
        .ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "process_not_found",
                rust_i18n::t!("ops.process_gone").to_string(),
            )
        })?;
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let cpus_allowed = status_value(&status, "Cpus_allowed_list:")
        .map(|value| parse_cpu_list(&value))
        .unwrap_or_default();
    let (fds, fds_total) = collect_fds(pid);
    let (maps, maps_total) = fs::read_to_string(format!("/proc/{pid}/maps"))
        .map(|text| parse_proc_maps(&text))
        .unwrap_or_default();
    let smaps = fs::read_to_string(format!("/proc/{pid}/smaps"))
        .map(|text| parse_smaps_summary(&text))
        .unwrap_or_default();
    let (threads, threads_total) = collect_threads(pid);
    Ok(ProcessDetail {
        info,
        environ: parse_proc_environ(pid),
        cpus_allowed,
        fd_list: fds,
        fds_total,
        maps,
        maps_total,
        smaps,
        thread_list: threads,
        threads_total,
    })
}

// ---------------------------------------------------------------------------
// 监听端口
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortInfo {
    pub proto: String,
    pub address: String,
    pub port: u16,
    pub state: String,
    pub inode: u64,
    pub pid: Option<u32>,
    pub process: Option<String>,
}

fn decode_addr(hexip: &str, v6: bool) -> String {
    if !v6 {
        if hexip.len() != 8 {
            return hexip.to_string();
        }
        let word = u32::from_str_radix(hexip, 16).unwrap_or(0);
        let b = word.to_le_bytes();
        std::net::Ipv4Addr::new(b[0], b[1], b[2], b[3]).to_string()
    } else {
        if hexip.len() != 32 {
            return hexip.to_string();
        }
        // /proc/net/tcp6 每 8 位十六进制是一个 32 位小端字，按字节反转后拼成 16 字节地址
        let mut octets = [0u8; 16];
        for i in 0..4 {
            let chunk = &hexip[i * 8..(i + 1) * 8];
            let word = u32::from_str_radix(chunk, 16).unwrap_or(0);
            let b = word.to_le_bytes();
            octets[i * 4..i * 4 + 4].copy_from_slice(&b);
        }
        std::net::Ipv6Addr::from(octets).to_string()
    }
}

fn parse_net_table(proto: &str, text: &str) -> Vec<PortInfo> {
    let v6 = proto.ends_with('6');
    let tcp = proto.starts_with("tcp");
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 10 {
            continue;
        }
        let st = parts[3].to_ascii_uppercase();
        // TCP: 0A = LISTEN；UDP: 07 = 已绑定未连接
        let wanted = if tcp { "0A" } else { "07" };
        if st != wanted {
            continue;
        }
        let Some((ip_hex, port_hex)) = parts[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        let Ok(inode) = parts[9].parse::<u64>() else {
            continue;
        };
        out.push(PortInfo {
            proto: proto.to_string(),
            address: decode_addr(ip_hex, v6),
            port,
            state: if tcp { "LISTEN" } else { "BOUND" }.to_string(),
            inode,
            pid: None,
            process: None,
        });
    }
    out
}

fn inode_owners(targets: &HashSet<u64>) -> HashMap<u64, (u32, String)> {
    let mut out = HashMap::new();
    let Ok(procs) = fs::read_dir("/proc") else {
        return out;
    };
    for entry in procs.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        let comm = fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        for fd in fds.flatten() {
            if let Ok(link) = fs::read_link(fd.path())
                && let Some(s) = link.to_str()
                && let Some(rest) = s.strip_prefix("socket:[")
                && let Some(num) = rest.strip_suffix(']').and_then(|v| v.parse::<u64>().ok())
                && targets.contains(&num)
            {
                out.insert(num, (pid, comm.clone()));
            }
        }
    }
    out
}

pub fn collect_ports() -> Vec<PortInfo> {
    let mut ports = Vec::new();
    for (proto, path) in [
        ("tcp", "/proc/net/tcp"),
        ("tcp6", "/proc/net/tcp6"),
        ("udp", "/proc/net/udp"),
        ("udp6", "/proc/net/udp6"),
    ] {
        if let Ok(text) = fs::read_to_string(path) {
            ports.extend(parse_net_table(proto, &text));
        }
    }
    let targets: HashSet<u64> = ports.iter().map(|p| p.inode).collect();
    let owners = inode_owners(&targets);
    for p in ports.iter_mut() {
        if let Some((pid, name)) = owners.get(&p.inode) {
            p.pid = Some(*pid);
            p.process = Some(name.clone());
        }
    }
    ports.sort_by(|a, b| a.port.cmp(&b.port).then(a.proto.cmp(&b.proto)));
    ports
}

// ---------------------------------------------------------------------------
// 端口连接与断开、文件占用（D-3）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnInfo {
    pub proto: String,
    pub local_addr: String,
    pub local_port: u16,
    pub remote_addr: String,
    pub remote_port: u16,
    pub state: String,
    pub inode: u64,
    pub pid: Option<u32>,
    pub process: Option<String>,
}

fn tcp_state_label(code: &str) -> &'static str {
    match code {
        "01" => "ESTABLISHED",
        "02" => "SYN_SENT",
        "03" => "SYN_RECV",
        "04" => "FIN_WAIT1",
        "05" => "FIN_WAIT2",
        "06" => "TIME_WAIT",
        "07" => "CLOSE",
        "08" => "CLOSE_WAIT",
        "09" => "LAST_ACK",
        "0A" => "LISTEN",
        "0B" => "CLOSING",
        "0C" => "NEW_SYN_RECV",
        _ => "UNKNOWN",
    }
}

fn udp_state_label(code: &str) -> &'static str {
    match code {
        "01" => "ESTABLISHED",
        "07" => "BOUND",
        _ => "UNKNOWN",
    }
}

/// 解析 /proc/net/{tcp,tcp6,udp,udp6} 的所有连接（不限 LISTEN/BOUND）。
pub fn parse_net_connections(proto: &str, text: &str) -> Vec<ConnInfo> {
    let v6 = proto.ends_with('6');
    let tcp = proto.starts_with("tcp");
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 10 {
            continue;
        }
        let Some((local_ip, local_port)) = parts[1].split_once(':') else {
            continue;
        };
        let Some((remote_ip, remote_port)) = parts[2].split_once(':') else {
            continue;
        };
        let (Ok(local_port), Ok(remote_port)) = (
            u16::from_str_radix(local_port, 16),
            u16::from_str_radix(remote_port, 16),
        ) else {
            continue;
        };
        let Ok(inode) = parts[9].parse::<u64>() else {
            continue;
        };
        let state = if tcp {
            tcp_state_label(parts[3])
        } else {
            udp_state_label(parts[3])
        };
        out.push(ConnInfo {
            proto: proto.to_string(),
            local_addr: decode_addr(local_ip, v6),
            local_port,
            remote_addr: decode_addr(remote_ip, v6),
            remote_port,
            state: state.to_string(),
            inode,
            pid: None,
            process: None,
        });
    }
    out
}

pub fn port_connections(port: u16) -> Vec<ConnInfo> {
    let mut items = Vec::new();
    for (proto, path) in [
        ("tcp", "/proc/net/tcp"),
        ("tcp6", "/proc/net/tcp6"),
        ("udp", "/proc/net/udp"),
        ("udp6", "/proc/net/udp6"),
    ] {
        if let Ok(text) = fs::read_to_string(path) {
            items.extend(
                parse_net_connections(proto, &text)
                    .into_iter()
                    .filter(|conn| conn.local_port == port || conn.remote_port == port),
            );
        }
    }
    let targets: HashSet<u64> = items.iter().map(|conn| conn.inode).collect();
    let owners = inode_owners(&targets);
    for conn in items.iter_mut() {
        if let Some((pid, name)) = owners.get(&conn.inode) {
            conn.pid = Some(*pid);
            conn.process = Some(name.clone());
        }
    }
    items.sort_by(|a, b| {
        a.proto
            .cmp(&b.proto)
            .then_with(|| a.state.cmp(&b.state))
            .then_with(|| a.remote_addr.cmp(&b.remote_addr))
            .then_with(|| a.remote_port.cmp(&b.remote_port))
    });
    items.truncate(200);
    items
}

pub async fn disconnect_port(
    port: u16,
    confirm: bool,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    if !confirm {
        return Err(confirm_required());
    }
    if port == 0 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_port",
            rust_i18n::t!("ops.invalid_port").to_string(),
        ));
    }
    let spec = format!(":{port}");
    let mut detail_lines = Vec::new();
    let mut ok_any = true;
    for args in [
        ["-K", "sport", "=", spec.as_str()],
        ["-K", "dport", "=", spec.as_str()],
    ] {
        let out = run_cmd("ss", &args, 10).await?;
        if out.missing {
            return Err(AppError::api(
                StatusCode::NOT_IMPLEMENTED,
                "ss_unavailable",
                rust_i18n::t!("ops.ss_unavailable").to_string(),
            ));
        }
        if !out.ok {
            ok_any = false;
        }
        let combined = format!("{} {}", out.stdout.trim(), out.stderr.trim());
        let combined = combined.trim();
        if !combined.is_empty() {
            detail_lines.push(combined.chars().take(300).collect::<String>());
        }
    }
    let detail = detail_lines.join(" | ");
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "ports.disconnect",
        &format!("port {port}"),
        if ok_any { "success" } else { "failure" },
        &serde_json::json!({"port": port, "detail": detail}),
        0,
    )
    .await;
    if !ok_any {
        let lower = detail.to_ascii_lowercase();
        let (status, code, message) =
            if lower.contains("not permitted") || lower.contains("permission denied") {
                (
                    StatusCode::FORBIDDEN,
                    "disconnect_denied",
                    rust_i18n::t!("ops.disconnect_denied", detail = detail.clone()).to_string(),
                )
            } else {
                (
                    StatusCode::BAD_GATEWAY,
                    "disconnect_failed",
                    rust_i18n::t!("ops.disconnect_failed", detail = detail.clone()).to_string(),
                )
            };
        return Err(AppError::api(status, code, message));
    }
    Ok(serde_json::json!({
        "ok": true,
        "port": port,
        "detail": if detail.is_empty() {
            rust_i18n::t!("ops.disconnect_empty").to_string()
        } else {
            detail
        },
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Occupant {
    pub pid: u32,
    pub name: String,
    pub user: String,
    pub kind: String,
    pub detail: String,
}

pub fn validate_occupancy_path(path: &str) -> Result<(), AppError> {
    if path.is_empty()
        || path.len() > 4096
        || !path.starts_with('/')
        || path.contains(' ')
        || path.chars().any(|c| c.is_control())
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            rust_i18n::t!("ops.invalid_path").to_string(),
        ));
    }
    Ok(())
}

pub fn path_occupants(path: &str) -> Result<Vec<Occupant>, AppError> {
    validate_occupancy_path(path)?;
    let canonical = fs::canonicalize(path).map_err(|_| {
        AppError::api(
            StatusCode::NOT_FOUND,
            "path_not_found",
            rust_i18n::t!("ops.path_not_found").to_string(),
        )
    })?;
    let canonical_text = canonical.to_string_lossy().to_string();
    let is_dir = canonical.is_dir();
    let prefix = format!("{canonical_text}/");
    let users = uid_names();
    let mut out: Vec<Occupant> = Vec::new();
    let Ok(procs) = fs::read_dir("/proc") else {
        return Ok(out);
    };
    for entry in procs.flatten() {
        if out.len() >= 64 {
            break;
        }
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let name = fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let user = status_uid(&status)
            .map(|uid| users.get(&uid).cloned().unwrap_or_else(|| uid.to_string()))
            .unwrap_or_else(|| "-".to_string());
        let matches =
            |target: &str| target == canonical_text || (is_dir && target.starts_with(&prefix));
        let exe = read_link_lossy(format!("/proc/{pid}/exe"));
        if matches(&exe) {
            out.push(Occupant {
                pid,
                name: name.clone(),
                user: user.clone(),
                kind: "exe".to_string(),
                detail: exe.clone(),
            });
        }
        let cwd = read_link_lossy(format!("/proc/{pid}/cwd"));
        if matches(&cwd) && cwd != exe {
            out.push(Occupant {
                pid,
                name: name.clone(),
                user: user.clone(),
                kind: "cwd".to_string(),
                detail: cwd.clone(),
            });
        }
        let mut fds: Vec<i32> = Vec::new();
        if let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) {
            for fd in entries.flatten() {
                if let Ok(target) = fs::read_link(fd.path()) {
                    let target = target.to_string_lossy();
                    if matches(&target)
                        && let Ok(number) = fd.file_name().to_str().unwrap_or("").parse::<i32>()
                    {
                        fds.push(number);
                    }
                }
            }
        }
        if !fds.is_empty() {
            fds.sort_unstable();
            let listed = fds
                .iter()
                .take(8)
                .map(|fd| fd.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if fds.len() > 8 { " …" } else { "" };
            out.push(Occupant {
                pid,
                name: name.clone(),
                user: user.clone(),
                kind: "fd".to_string(),
                detail: format!("fd [{listed}{suffix}] ({})", fds.len()),
            });
        }
        let maps = fs::read_to_string(format!("/proc/{pid}/maps")).unwrap_or_default();
        if maps
            .lines()
            .any(|line| line.split_whitespace().nth(5).is_some_and(matches))
            && !out.iter().any(|item| item.pid == pid && item.kind == "fd")
        {
            let mut seen = 0usize;
            let mut first = String::new();
            for line in maps.lines() {
                if line.split_whitespace().nth(5).is_some_and(matches) {
                    if seen == 0 {
                        first = line
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_string();
                    }
                    seen += 1;
                }
            }
            out.push(Occupant {
                pid,
                name: name.clone(),
                user: user.clone(),
                kind: "map".to_string(),
                detail: format!("{seen} 段映射（起始 {first}）"),
            });
        }
        if out.len() >= 64 {
            break;
        }
    }
    let rank = |kind: &str| match kind {
        "fd" => 0,
        "map" => 1,
        "cwd" => 2,
        "exe" => 3,
        _ => 4,
    };
    out.sort_by(|a, b| {
        rank(&a.kind)
            .cmp(&rank(&b.kind))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    Ok(out)
}

// ---------------------------------------------------------------------------
// systemd 服务
// ---------------------------------------------------------------------------

fn systemd_available() -> bool {
    Path::new("/run/systemd/system").is_dir()
}

fn ensure_systemd() -> Result<(), AppError> {
    if systemd_available() {
        Ok(())
    } else {
        Err(AppError::api(
            StatusCode::PRECONDITION_FAILED,
            "systemd_unavailable",
            rust_i18n::t!("ops.systemd_unavailable").to_string(),
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceInfo {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

#[derive(Debug, Serialize)]
pub struct ServiceList {
    pub available: bool,
    pub reason: Option<String>,
    pub items: Vec<ServiceInfo>,
}

pub async fn list_services() -> Result<ServiceList, AppError> {
    if !systemd_available() {
        return Ok(ServiceList {
            available: false,
            reason: Some(rust_i18n::t!("ops.systemd_unavailable").to_string()),
            items: Vec::new(),
        });
    }
    let out = run_cmd(
        "systemctl",
        &[
            "list-units",
            "--type=service",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
        ],
        10,
    )
    .await?;
    if !out.ok {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "systemctl_failed",
            out.stderr.trim().to_string(),
        ));
    }
    let mut items = Vec::new();
    for line in out.stdout.lines() {
        let line = line.trim_start_matches('●').trim();
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let desc = if parts.len() > 4 {
            parts[4..].join(" ")
        } else {
            String::new()
        };
        items.push(ServiceInfo {
            unit: parts[0].to_string(),
            load: parts[1].to_string(),
            active: parts[2].to_string(),
            sub: parts[3].to_string(),
            description: desc,
        });
    }
    Ok(ServiceList {
        available: true,
        reason: None,
        items,
    })
}

pub fn valid_unit_name(unit: &str) -> bool {
    !unit.is_empty()
        && unit.len() <= 128
        && !unit.starts_with('-')
        && unit
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | '\\'))
        && (unit.ends_with(".service") || unit.ends_with(".socket") || unit.ends_with(".timer"))
}

pub async fn service_action(
    unit: &str,
    action: &str,
    confirm: bool,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    ensure_systemd()?;
    if !valid_unit_name(unit) {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_unit",
            rust_i18n::t!("ops.invalid_unit").to_string(),
        ));
    }
    let dangerous = matches!(action, "stop" | "restart" | "disable");
    let allowed = ["start", "stop", "restart", "reload", "enable", "disable"];
    if !allowed.contains(&action) {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_action",
            rust_i18n::t!("ops.invalid_action").to_string(),
        ));
    }
    if dangerous && !confirm {
        return Err(confirm_required());
    }
    let started = Instant::now();
    let out = run_cmd("systemctl", &[action, unit], 30).await?;
    let elapsed = started.elapsed().as_millis() as i64;
    let message = format!(
        "{}{}",
        out.stdout.trim(),
        if out.stderr.trim().is_empty() {
            String::new()
        } else {
            format!(" {}", out.stderr.trim())
        }
    );
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "service.action",
        unit,
        if out.ok { "success" } else { "failure" },
        &serde_json::json!({"action": action, "detail": message}),
        elapsed,
    )
    .await;
    if !out.ok {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "service_action_failed",
            rust_i18n::t!(
                "ops.service_action_failed",
                action = action,
                detail = message
            )
            .to_string(),
        ));
    }
    Ok(serde_json::json!({ "ok": true, "unit": unit, "action": action, "detail": message }))
}

pub async fn service_journal(unit: &str, lines: u32) -> Result<serde_json::Value, AppError> {
    ensure_systemd()?;
    if !valid_unit_name(unit) {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_unit",
            rust_i18n::t!("ops.invalid_unit").to_string(),
        ));
    }
    let n = lines.clamp(20, 500);
    let n_str = n.to_string();
    let out = run_cmd_with_input(
        "journalctl",
        &["-u", unit, "-n", &n_str, "--no-pager", "-o", "short-iso"],
        None,
        10,
        4 * 1024 * 1024,
    )
    .await?;
    if out.missing {
        return Err(AppError::api(
            StatusCode::PRECONDITION_FAILED,
            "journal_unavailable",
            rust_i18n::t!("ops.journal_unavailable").to_string(),
        ));
    }
    let lines: Vec<&str> = out.stdout.lines().collect();
    Ok(serde_json::json!({
        "unit": unit,
        "lines": lines,
        "ok": out.ok,
        "error": if out.ok { None } else { Some(out.stderr.trim().to_string()) },
    }))
}

pub fn journal_follow_command(unit: &str, lines: Option<&str>) -> Option<Command> {
    if !valid_unit_name(unit) {
        return None;
    }
    let lines = lines
        .and_then(|n| n.trim().parse::<i64>().ok())
        .unwrap_or(200)
        .clamp(1, 1000)
        .to_string();
    let mut cmd = Command::new("journalctl");
    cmd.args([
        "-u",
        unit,
        "-f",
        "-n",
        &lines,
        "--no-pager",
        "-o",
        "short-iso",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    Some(cmd)
}

async fn resolve_unit_path(unit: &str) -> Result<PathBuf, AppError> {
    ensure_systemd()?;
    if !valid_unit_name(unit) {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_unit",
            rust_i18n::t!("ops.invalid_unit").to_string(),
        ));
    }
    let out = run_cmd(
        "systemctl",
        &["show", "-p", "FragmentPath", "--value", unit],
        10,
    )
    .await?;
    if out.ok {
        let p = out.stdout.trim();
        if !p.is_empty() && Path::new(p).is_file() {
            return Ok(PathBuf::from(p));
        }
    }
    for dir in [
        "/etc/systemd/system",
        "/usr/lib/systemd/system",
        "/lib/systemd/system",
    ] {
        let p = Path::new(dir).join(unit);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(AppError::api(
        StatusCode::NOT_FOUND,
        "unit_not_found",
        rust_i18n::t!("ops.unit_not_found").to_string(),
    ))
}

fn sha256_hex_str(s: &str) -> String {
    crate::auth::sha256_hex(s)
}

fn list_unit_backups(state: &AppState, unit: &str) -> Vec<String> {
    let dir = backups_dir(state, "units");
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(&format!("{unit}.")) {
                out.push(e.path().to_string_lossy().to_string());
            }
        }
    }
    out.sort();
    out.reverse();
    out.truncate(5);
    out
}

pub async fn get_unit(unit: &str, state: &AppState) -> Result<serde_json::Value, AppError> {
    let path = resolve_unit_path(unit).await?;
    let display = path.to_string_lossy().to_string();
    let content =
        fs::read_to_string(&path).map_err(|e| AppError::Internal(format!("read unit: {e}")))?;
    let editable = display.starts_with("/etc/systemd/system/") && !display.contains("/.zaook-tmp");
    Ok(serde_json::json!({
        "unit": unit,
        "path": display,
        "content": content,
        "sha256": sha256_hex_str(&content),
        "editable": editable,
        "backups": list_unit_backups(state, unit),
    }))
}

#[derive(Debug, Deserialize)]
pub struct UnitSaveBody {
    pub content: String,
    pub base_sha256: String,
    #[serde(default)]
    pub confirm: bool,
}

pub async fn save_unit(
    unit: &str,
    body: &UnitSaveBody,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    let started = Instant::now();
    if !body.confirm {
        return Err(confirm_required());
    }
    let path = resolve_unit_path(unit).await?;
    let display = path.to_string_lossy().to_string();
    if !(display.starts_with("/etc/systemd/system/") && !display.contains("/.zaook-tmp")) {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "unit_not_editable",
            rust_i18n::t!("ops.unit_not_editable").to_string(),
        ));
    }
    if body.content.len() > 128 * 1024 {
        return Err(AppError::api(
            StatusCode::PAYLOAD_TOO_LARGE,
            "unit_too_large",
            rust_i18n::t!("ops.unit_too_large").to_string(),
        ));
    }
    let current =
        fs::read_to_string(&path).map_err(|e| AppError::Internal(format!("read unit: {e}")))?;
    if sha256_hex_str(&current) != body.base_sha256 {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "unit_changed",
            rust_i18n::t!("ops.unit_changed").to_string(),
        ));
    }
    // 1) 写临时文件并用 systemd-analyze 校验
    let tmp = path.with_file_name(format!(".zaook-tmp-{unit}-{}", std::process::id()));
    fs::write(&tmp, body.content.as_bytes())
        .map_err(|e| AppError::Internal(format!("write tmp: {e}")))?;
    let verify = run_cmd("systemd-analyze", &["verify", &tmp.to_string_lossy()], 15).await?;
    let verified = !verify.missing;
    if !verify.missing && !verify.ok {
        let _ = fs::remove_file(&tmp);
        let detail = format!("{}{}", verify.stdout.trim(), verify.stderr.trim());
        let _ = crate::audit::write_audit(
            &state.db,
            actor,
            ip,
            "service.unit_save",
            unit,
            "failure",
            &serde_json::json!({"reason": "verify_failed", "detail": detail}),
            started.elapsed().as_millis() as i64,
        )
        .await;
        return Err(AppError::api(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unit_verify_failed",
            rust_i18n::t!("ops.unit_verify_failed", detail = detail).to_string(),
        ));
    }
    // 2) 备份旧文件
    let dir = backups_dir(state, "units");
    let _ = fs::create_dir_all(&dir);
    let backup = dir.join(format!("{unit}.{}.bak", now_unix()));
    fs::write(&backup, current.as_bytes())
        .map_err(|e| AppError::Internal(format!("backup: {e}")))?;
    // 3) 原子替换并 daemon-reload
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Internal(format!("replace unit: {e}")));
    }
    let reload = run_cmd("systemctl", &["daemon-reload"], 15).await?;
    if !reload.ok {
        let _ = fs::copy(&backup, &path);
        let _ = run_cmd("systemctl", &["daemon-reload"], 15).await;
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "daemon_reload_failed",
            rust_i18n::t!("ops.daemon_reload_failed", detail = reload.stderr.trim()).to_string(),
        ));
    }
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "service.unit_save",
        unit,
        "success",
        &serde_json::json!({"backup": backup.to_string_lossy(), "verified": verified}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(serde_json::json!({
        "ok": true,
        "content": body.content,
        "sha256": sha256_hex_str(&body.content),
        "backup_path": backup.to_string_lossy(),
        "verified": verified,
        "backups": list_unit_backups(state, unit),
    }))
}

#[derive(Debug, Deserialize)]
pub struct UnitRollbackBody {
    pub backup_path: String,
    #[serde(default)]
    pub confirm: bool,
}

pub async fn rollback_unit(
    unit: &str,
    body: &UnitRollbackBody,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    if !body.confirm {
        return Err(confirm_required());
    }
    let target = resolve_unit_path(unit).await?;
    let dir = backups_dir(state, "units");
    let backup = PathBuf::from(body.backup_path.trim());
    if backup.parent() != Some(dir.as_path())
        || !backup
            .file_name()
            .map(|n| n.to_string_lossy().starts_with(&format!("{unit}.")))
            .unwrap_or(false)
        || !backup.is_file()
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_backup",
            rust_i18n::t!("ops.invalid_backup").to_string(),
        ));
    }
    let content =
        fs::read_to_string(&backup).map_err(|e| AppError::Internal(format!("read backup: {e}")))?;
    let started = Instant::now();
    fs::write(&target, content.as_bytes())
        .map_err(|e| AppError::Internal(format!("restore: {e}")))?;
    let reload = run_cmd("systemctl", &["daemon-reload"], 15).await?;
    let ok = reload.ok;
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "service.unit_rollback",
        unit,
        if ok { "success" } else { "failure" },
        &serde_json::json!({"backup": backup.to_string_lossy()}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    if !ok {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "daemon_reload_failed",
            rust_i18n::t!("ops.daemon_reload_failed", detail = reload.stderr.trim()).to_string(),
        ));
    }
    Ok(serde_json::json!({
        "ok": true,
        "content": content,
        "sha256": sha256_hex_str(&content),
        "backups": list_unit_backups(state, unit),
    }))
}

// ---------------------------------------------------------------------------
// Crontab
// ---------------------------------------------------------------------------

pub const CRON_OFF_PREFIX: &str = "#zaook-off# ";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CronJob {
    pub line_no: usize,
    pub enabled: bool,
    pub schedule: String,
    pub command: String,
    pub raw: String,
}

pub fn parse_cron(raw: &str) -> Vec<CronJob> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (enabled, body) = if let Some(rest) = trimmed.strip_prefix(CRON_OFF_PREFIX) {
            (false, rest.trim())
        } else if trimmed.starts_with('#') {
            continue;
        } else {
            (true, trimmed)
        };
        if body.is_empty() || is_env_line(body) {
            continue;
        }
        if let Some(rest) = body.strip_prefix('@') {
            let mut it = rest.splitn(2, char::is_whitespace);
            let macro_name = it.next().unwrap_or("").trim();
            let command = it.next().unwrap_or("").trim();
            if command.is_empty() {
                continue;
            }
            out.push(CronJob {
                line_no: idx,
                enabled,
                schedule: format!("@{macro_name}"),
                command: command.to_string(),
                raw: line.to_string(),
            });
            continue;
        }
        let Some((schedule, command)) = split_schedule_command(body) else {
            continue;
        };
        out.push(CronJob {
            line_no: idx,
            enabled,
            schedule,
            command,
            raw: line.to_string(),
        });
    }
    out
}

/// 拆分 `分 时 日 月 周 命令…`，命令原样保留内部空格。
fn split_schedule_command(body: &str) -> Option<(String, String)> {
    let mut rest = body;
    let mut fields: Vec<&str> = Vec::with_capacity(5);
    for _ in 0..5 {
        rest = rest.trim_start();
        let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        fields.push(&rest[..end]);
        rest = &rest[end..];
    }
    let command = rest.trim();
    if command.is_empty() {
        return None;
    }
    Some((fields.join(" "), command.to_string()))
}

fn is_env_line(body: &str) -> bool {
    let Some((name, _)) = body.split_once('=') else {
        return false;
    };
    let name = name.trim_end();
    let name = name
        .strip_prefix("export")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map(str::trim_start)
        .unwrap_or(name);
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn validate_cron_field(
    field: &str,
    label: &str,
    min: u32,
    max: u32,
    names: &[&str],
) -> Result<(), String> {
    let number = |s: &str| s.parse::<u32>().ok().filter(|_| !s.starts_with('+'));
    let value = |s: &str| {
        if let Some(n) = number(s) {
            if (min..=max).contains(&n) {
                return Ok(n);
            }
            return Err(format!("{label}字段非法：{s} 超出范围 {min}-{max}"));
        }
        names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(s))
            .map(|i| min + i as u32)
            .ok_or_else(|| format!("{label}字段非法：无法识别的值「{s}」"))
    };

    for item in field.split(',') {
        if item.is_empty() {
            return Err(format!("{label}字段非法：列表中有空项"));
        }
        let base = if let Some((base, step)) = item.split_once('/') {
            if (base != "*" && !base.contains('-'))
                || !number(step).is_some_and(|n| (1..=max - min + 1).contains(&n))
            {
                return Err(format!("{label}字段步长非法"));
            }
            base
        } else {
            item
        };
        if base == "*" {
            continue;
        }
        if let Some((start, end)) = base.split_once('-') {
            if value(start)? > value(end)? {
                return Err(format!("{label}字段非法：范围起点不能大于终点（{base}）"));
            }
        } else {
            value(base)?;
        }
    }
    Ok(())
}

/// 校验 5 个时间字段（或 `@` 宏），不含命令部分。
pub(crate) fn validate_cron_fields(body: &str) -> Result<(), String> {
    const MONTHS: &[&str] = &[
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    const WEEKDAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

    let mut tokens = body.split_whitespace();
    if body.starts_with('@') {
        return match tokens.next() {
            Some(
                "@reboot" | "@daily" | "@hourly" | "@weekly" | "@monthly" | "@yearly" | "@annually",
            ) if tokens.next().is_none() => Ok(()),
            _ => Err("不支持的 @ 指令".into()),
        };
    }
    let [minute, hour, day, month, weekday] =
        std::array::from_fn(|_| tokens.next().unwrap_or_default());
    if tokens.next().is_some() {
        return Err("时间表达式必须恰好包含 5 个字段".into());
    }
    validate_cron_field(minute, "分钟", 0, 59, &[])?;
    validate_cron_field(hour, "小时", 0, 23, &[])?;
    validate_cron_field(day, "日期", 1, 31, &[])?;
    validate_cron_field(month, "月份", 1, 12, MONTHS)?;
    validate_cron_field(weekday, "星期", 0, 7, WEEKDAYS)
}

pub(crate) fn validate_cron_line(body: &str) -> Result<(), String> {
    if body.is_empty() || body.starts_with('#') || is_env_line(body) {
        return Ok(());
    }
    let mut tokens = body.split_whitespace();
    if body.starts_with('@') {
        return match tokens.next() {
            Some(
                "@reboot" | "@daily" | "@hourly" | "@weekly" | "@monthly" | "@yearly" | "@annually",
            ) => Ok(()),
            _ => Err("不支持的 @ 指令".into()),
        };
    }
    let schedule = body
        .split_whitespace()
        .take(5)
        .collect::<Vec<_>>()
        .join(" ");
    if body.split_whitespace().count() <= 5 {
        return Err("缺少命令或字段不足（需要 5 个时间字段加命令）".into());
    }
    validate_cron_fields(&schedule)
}

#[derive(Debug, Serialize)]
pub struct CronError {
    line: u32,
    message: String,
}

fn cron_errors(raw: &str) -> impl Iterator<Item = CronError> {
    raw.lines().enumerate().filter_map(|(idx, line)| {
        validate_cron_line(line.trim())
            .err()
            .map(|message| CronError {
                line: idx as u32 + 1,
                message,
            })
    })
}

#[derive(Debug, Serialize)]
pub struct CronValidation {
    valid: bool,
    errors: Vec<CronError>,
}

pub fn validate_cron(raw: &str) -> CronValidation {
    let errors: Vec<_> = cron_errors(raw).collect();
    CronValidation {
        valid: errors.is_empty(),
        errors,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CronData {
    pub available: bool,
    pub raw: String,
    pub jobs: Vec<CronJob>,
    pub note: Option<String>,
    /// 结构化计划任务（shell / backup / ssl_renew），由面板调度器执行并记录日志。
    pub managed_jobs: Vec<crate::cron::ManagedJob>,
}

async fn read_crontab_raw() -> Result<(bool, String, Option<String>), AppError> {
    match run_cmd("crontab", &["-l"], 8).await? {
        out if out.missing => Ok((
            false,
            String::new(),
            Some(rust_i18n::t!("ops.crontab_missing").to_string()),
        )),
        out if out.ok => Ok((true, out.stdout, None)),
        out => {
            let msg = format!("{}{}", out.stdout.trim(), out.stderr.trim());
            if msg.to_ascii_lowercase().contains("no crontab") {
                Ok((true, String::new(), None))
            } else {
                Ok((true, String::new(), Some(msg)))
            }
        }
    }
}

pub async fn get_cron(state: &AppState) -> Result<CronData, AppError> {
    let (available, raw, note) = read_crontab_raw().await?;
    let jobs = parse_cron(&raw);
    let managed_jobs = crate::cron::list_jobs(state).await?;
    Ok(CronData {
        available,
        raw,
        jobs,
        note,
        managed_jobs,
    })
}

async fn write_crontab_raw(raw: &str) -> Result<(), AppError> {
    let mut input = raw.as_bytes().to_vec();
    if !input.ends_with(b"\n") && !input.is_empty() {
        input.push(b'\n');
    }
    let out = run_cmd_with_input("crontab", &["-"], Some(input), 10, u64::MAX).await?;
    if out.missing {
        return Err(AppError::api(
            StatusCode::PRECONDITION_FAILED,
            "crontab_unavailable",
            rust_i18n::t!("ops.crontab_missing").to_string(),
        ));
    }
    if !out.ok {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "crontab_write_failed",
            format!("{}{}", out.stdout.trim(), out.stderr.trim()),
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct CronSaveBody {
    pub content: String,
    #[serde(default)]
    pub confirm: bool,
}

pub async fn save_cron(
    body: &CronSaveBody,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    if !body.confirm {
        return Err(confirm_required());
    }
    if body.content.len() > 256 * 1024 {
        return Err(AppError::api(
            StatusCode::PAYLOAD_TOO_LARGE,
            "cron_too_large",
            rust_i18n::t!("ops.cron_too_large").to_string(),
        ));
    }
    let started = Instant::now();
    if let Some(CronError {
        line,
        message: reason,
    }) = cron_errors(&body.content).next()
    {
        let _ = crate::audit::write_audit(
            &state.db,
            actor,
            ip,
            "cron.save",
            "crontab",
            "failure",
            &serde_json::json!({"line": line, "reason": reason}),
            started.elapsed().as_millis() as i64,
        )
        .await;
        return Err(AppError::api(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_cron",
            rust_i18n::t!("ops.invalid_cron", line = line, reason = reason).to_string(),
        ));
    }
    let (_, old_raw, _) = read_crontab_raw().await?;
    let dir = backups_dir(state, "cron");
    let _ = fs::create_dir_all(&dir);
    let backup = dir.join(format!("crontab.{}.bak", now_unix()));
    fs::write(&backup, old_raw.as_bytes())
        .map_err(|e| AppError::Internal(format!("backup cron: {e}")))?;
    write_crontab_raw(&body.content).await?;
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "cron.save",
        "crontab",
        "success",
        &serde_json::json!({"backup": backup.to_string_lossy()}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(serde_json::json!({
        "ok": true,
        "backup_path": backup.to_string_lossy(),
    }))
}

#[derive(Debug, Deserialize)]
pub struct CronToggleBody {
    pub line_no: usize,
}

pub async fn toggle_cron(
    body: &CronToggleBody,
    actor: &str,
    ip: &str,
    state: &AppState,
) -> Result<serde_json::Value, AppError> {
    let started = Instant::now();
    let (available, raw, _) = read_crontab_raw().await?;
    if !available {
        return Err(AppError::api(
            StatusCode::PRECONDITION_FAILED,
            "crontab_unavailable",
            rust_i18n::t!("ops.crontab_missing").to_string(),
        ));
    }
    let mut lines: Vec<String> = raw.lines().map(|l| l.to_string()).collect();
    let Some(line) = lines.get_mut(body.line_no) else {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "cron_line_not_found",
            rust_i18n::t!("ops.cron_line_not_found").to_string(),
        ));
    };
    let trimmed = line.trim_start().to_string();
    let indent_len = line.len() - trimmed.len();
    let indent = line[..indent_len].to_string();
    let (new_line, now_enabled) = if let Some(rest) = trimmed.strip_prefix(CRON_OFF_PREFIX) {
        (format!("{indent}{rest}"), true)
    } else if trimmed.starts_with('#') {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "cron_line_invalid",
            rust_i18n::t!("ops.cron_line_invalid").to_string(),
        ));
    } else {
        (format!("{indent}{CRON_OFF_PREFIX}{trimmed}"), false)
    };
    *line = new_line;
    let mut content = lines.join("\n");
    content.push('\n');
    let dir = backups_dir(state, "cron");
    let _ = fs::create_dir_all(&dir);
    let backup = dir.join(format!("crontab.{}.bak", now_unix()));
    let _ = fs::write(&backup, raw.as_bytes());
    write_crontab_raw(&content).await?;
    let _ = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "cron.toggle",
        &format!("line {}", body.line_no + 1),
        "success",
        &serde_json::json!({"enabled": now_enabled}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(serde_json::json!({ "ok": true, "enabled": now_enabled }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_with_spaces_in_comm() {
        let sample = "1234 (my (weird) proc) S 1 1234 1234 0 -1 4194304 100 0 0 0 5 7 0 0 20 0 3 0 987654 123456 789 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0";
        let st = parse_proc_stat(sample).unwrap();
        assert_eq!(st.pid, 1234);
        assert_eq!(st.comm, "my (weird) proc");
        assert_eq!(st.ppid, 1);
        assert_eq!(st.utime, 5);
        assert_eq!(st.stime, 7);
        assert_eq!(st.starttime, 987654);
        assert_eq!(st.rss_pages, 789);
    }

    #[test]
    fn decodes_ipv4_and_ipv6_addresses() {
        assert_eq!(decode_addr("0100007F", false), "127.0.0.1");
        assert_eq!(decode_addr("00000000", false), "0.0.0.0");
        // :: 与 ::1
        assert_eq!(decode_addr("00000000000000000000000000000000", true), "::");
        assert_eq!(decode_addr("00000000000000000000000001000000", true), "::1");
    }

    #[test]
    fn parses_tcp_and_udp_listen_entries() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345 1 0000000000000000 100 0 0 10 0\n   1: 0100007F:1F91 0100007F:5000 01 00000000:00000000 00:00000000 00000000  1000        0 12346 1 0000000000000000 20 4 30 10 -1\n";
        let items = parse_net_table("tcp", tcp);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].port, 0x1F90);
        assert_eq!(items[0].address, "127.0.0.1");
        assert_eq!(items[0].inode, 12345);
        assert_eq!(items[0].state, "LISTEN");
        let udp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 00000000:0035 00000000:0000 07 00000000:00000000 00:00000000 00000000   0        0 555 2\n";
        let items = parse_net_table("udp", udp);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].port, 53);
        assert_eq!(items[0].state, "BOUND");
    }

    #[test]
    fn validates_unit_names() {
        assert!(valid_unit_name("nginx.service"));
        assert!(valid_unit_name("docker@1.service"));
        assert!(valid_unit_name("my_app-1.timer"));
        assert!(!valid_unit_name("-evil.service"));
        assert!(!valid_unit_name("nginx; rm -rf /"));
        assert!(!valid_unit_name("nginx"));
        assert!(!valid_unit_name("nginx.service\n"));
    }

    #[test]
    fn journal_follow_validates_unit_and_clamps_lines_without_a_shell() {
        for unit in ["", "-bad.service", "nginx", "a;echo.service"] {
            assert!(journal_follow_command(unit, None).is_none());
        }
        for (input, expected) in [
            (None, "200"),
            (Some("bad"), "200"),
            (Some("-3"), "1"),
            (Some("0"), "1"),
            (Some("42"), "42"),
            (Some("1000"), "1000"),
            (Some("1001"), "1000"),
        ] {
            let cmd = journal_follow_command("app@1.service", input).unwrap();
            let cmd = cmd.as_std();
            assert_eq!(cmd.get_program(), "journalctl");
            assert_eq!(
                cmd.get_args().collect::<Vec<_>>(),
                [
                    "-u",
                    "app@1.service",
                    "-f",
                    "-n",
                    expected,
                    "--no-pager",
                    "-o",
                    "short-iso"
                ]
            );
        }
    }

    #[test]
    fn parses_cron_jobs_with_disabled_marker() {
        let raw = "# comment\nSHELL=/bin/bash\n*/5 * * * * /usr/bin/backup --fast\n#zaook-off# 0 3 * * * /usr/bin/cleanup\n@reboot /usr/local/bin/start.sh\n";
        let jobs = parse_cron(raw);
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs[0].line_no, 2);
        assert!(jobs[0].enabled);
        assert_eq!(jobs[0].schedule, "*/5 * * * *");
        assert_eq!(jobs[0].command, "/usr/bin/backup --fast");
        assert!(!jobs[1].enabled);
        assert_eq!(jobs[1].schedule, "0 3 * * *");
        assert_eq!(jobs[1].command, "/usr/bin/cleanup");
        assert_eq!(jobs[2].schedule, "@reboot");
        assert_eq!(jobs[2].command, "/usr/local/bin/start.sh");
    }

    #[test]
    fn validates_cron_syntax() {
        for raw in [
            "",
            " \r\n  # comment\r\n\t",
            "FOO=bar\n_X2 = a b\nexport PATH=/bin",
            "*/5 * * * * /usr/bin/echo hi",
            "0 3 * * mon /bin/backup",
            "59 23 31 12 7 x",
            "0 0 1 1 0 x",
            "0,10-40/5,*/3 1-23/2 * Jan,mAR-DEC SuN,Mon-FRI/2 x",
            "*/60 */24 */31 */12 */8 x",
            "0\t0\t*\t*\t*\techo a=b",
            "@reboot /cmd",
            "@reboot\n@daily\n@hourly\n@weekly\n@monthly\n@yearly\n@annually",
        ] {
            let result = validate_cron(raw);
            assert!(
                result.valid && result.errors.is_empty(),
                "{raw}: {result:?}"
            );
        }
    }

    #[test]
    fn cron_reports_first_problem_per_line_in_source_order() {
        for (raw, reason) in [
            ("bad line here", "缺少命令或字段不足"),
            ("* * * * *  ", "缺少命令或字段不足"),
            ("60 24 * * * x", "分钟字段非法：60 超出范围 0-59"),
            ("* 24 * * * x", "小时字段非法"),
            ("* * 0 * * x", "日期字段非法"),
            ("* * 32 * * x", "日期字段非法"),
            ("* * * 13 * x", "月份字段非法"),
            ("* * * * 8 x", "星期字段非法"),
            ("*/0 * * * * x", "分钟字段步长非法"),
            ("* */25 * * * x", "小时字段步长非法"),
            ("*/5/2 * * * * x", "分钟字段步长非法"),
            ("1/3 * * * * x", "分钟字段步长非法"),
            ("1-3/ * * * * x", "分钟字段步长非法"),
            ("*something * * * * x", "分钟字段非法"),
            ("+2 * * * * x", "分钟字段非法"),
            ("* * ? * * x", "日期字段非法"),
            ("1,,3 * * * * x", "列表中有空项"),
            ("* 23-4 * * * x", "范围起点不能大于终点"),
            ("* * * dec-jan * x", "范围起点不能大于终点"),
            ("* * * foo * x", "月份字段非法"),
            ("* * * * monday x", "星期字段非法"),
            ("@foo x", "不支持的 @ 指令"),
            ("9BAD=x", "缺少命令或字段不足"),
        ] {
            let result = validate_cron(&format!("# comment\r\n{raw}\r\n\n@unknown"));
            assert!(!result.valid, "{raw}");
            assert_eq!(result.errors.len(), 2, "{raw}");
            assert_eq!(result.errors[0].line, 2);
            assert!(
                result.errors[0].message.contains(reason),
                "{raw}: {result:?}"
            );
            assert_eq!(result.errors[1].line, 4);
        }
    }
    #[test]
    fn proc_stat_parses_nice_and_fields() {
        let line = "1234 (demo) S 100 1 1 0 -1 4194304 25 0 0 0 50 25 0 0 20 -5 1 0 900 123 10 0";
        let st = parse_proc_stat(line).unwrap();
        assert_eq!(st.pid, 1234);
        assert_eq!(st.ppid, 100);
        assert_eq!(st.comm, "demo");
        assert_eq!(st.state, 'S');
        assert_eq!(st.nice, -5);
        assert_eq!(st.utime, 50);
        assert_eq!(st.stime, 25);
        assert_eq!(st.starttime, 900);
        assert_eq!(st.rss_pages, 10);
    }

    #[test]
    fn cpu_list_parses_ranges_and_lists() {
        assert_eq!(parse_cpu_list("0-3,5,7-8"), vec![0, 1, 2, 3, 5, 7, 8]);
        assert_eq!(parse_cpu_list(" 2 "), vec![2]);
        assert!(parse_cpu_list("").is_empty());
        assert!(parse_cpu_list("a-b,3-1,,x").is_empty());
        assert_eq!(parse_cpu_list("0-2000").len(), 1024);
    }

    #[test]
    fn status_fields_and_environ_are_bounded() {
        let status =
            "Name:\tdemo\nUid:\t1000\t1000\t1000\t1000\nThreads:\t7\nCpus_allowed_list:\t0-2,4\n";
        assert_eq!(status_uid(status), Some(1000));
        assert_eq!(status_value(status, "Threads:").as_deref(), Some("7"));
        assert_eq!(
            parse_cpu_list(&status_value(status, "Cpus_allowed_list:").unwrap()),
            vec![0, 1, 2, 4]
        );
        let bytes = b"PATH=/bin\0EMPTY=\0X=a\0";
        assert_eq!(parse_environ(bytes), vec!["PATH=/bin", "EMPTY=", "X=a"]);
        let long = format!("K={}", "v".repeat(400));
        let parsed = parse_environ(long.as_bytes());
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].chars().count(), 301);
    }

    #[test]
    fn fd_kind_and_maps_smaps_summaries() {
        assert_eq!(classify_fd_target("socket:[123]"), "socket");
        assert_eq!(classify_fd_target("pipe:[9]"), "pipe");
        assert_eq!(classify_fd_target("anon_inode:[eventpoll]"), "anon");
        assert_eq!(classify_fd_target("/var/log/a.log"), "file");
        assert_eq!(classify_fd_target("weird"), "other");
        assert_eq!(classify_fd_target(""), "unknown");

        let maps = "7f0000000000-7f0000002000 r-xp 00000000 08:01 123 /usr/lib/a.so\n\
                    7f0000002000-7f0000003000 r--p 00002000 08:01 123 /usr/lib/a.so\n\
                    7f0000003000-7f0000004000 rw-p 00000000 00:00 0 [heap]\n\
                    7f0000004000-7f0000008000 rw-p 00000000 00:00 0 \n";
        let (entries, total) = parse_proc_maps(maps);
        assert_eq!(total, 3);
        assert_eq!(entries[0].path, "[anonymous]");
        assert_eq!(entries[0].size_kb, 16);
        assert!(
            entries
                .iter()
                .any(|e| e.path == "/usr/lib/a.so" && e.size_kb == 12 && e.perms == "r-xp")
        );
        let smaps = "Rss: 10 kB\nPss: 4 kB\nShared_Clean: 3 kB\nPrivate_Dirty: 2 kB\nRss: 5 kB\nPss: 1 kB\n";
        let summary = parse_smaps_summary(smaps);
        assert_eq!(summary.rss_kb, 15);
        assert_eq!(summary.pss_kb, 5);
        assert_eq!(summary.shared_clean_kb, 3);
        assert_eq!(summary.private_dirty_kb, 2);
    }

    #[test]
    fn net_connections_parse_all_tcp_states_and_udp() {
        let header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        let tcp = format!(
            "{header}   0: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 111 1 0 100 0 0 10 0\n   1: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000     0        0 222 1 0 20 0 0 10 0\n   2: 0100007F:1F90 0100007F:C351 06 00000000:00000000 00:00000000 00000000     0        0 333 1 0 20 0 0 10 0\n"
        );
        let items = parse_net_connections("tcp", &tcp);
        assert_eq!(items.len(), 3);
        assert_eq!(
            (
                items[0].local_addr.as_str(),
                items[0].local_port,
                items[0].state.as_str()
            ),
            ("0.0.0.0", 80, "LISTEN")
        );
        assert_eq!(
            (
                items[1].remote_addr.as_str(),
                items[1].local_port,
                items[1].remote_port
            ),
            ("127.0.0.1", 8080, 50000)
        );
        assert_eq!(items[1].state, "ESTABLISHED");
        assert_eq!(items[2].state, "TIME_WAIT");
        assert_eq!(items[2].inode, 333);
        let udp = format!(
            "{header}   0: 00000000:0035 00000000:0000 07 00000000:00000000 00:00000000 00000000 0 0 444 2 0\n"
        );
        let udp_items = parse_net_connections("udp", &udp);
        assert_eq!(udp_items.len(), 1);
        assert_eq!(udp_items[0].state, "BOUND");
        assert_eq!(udp_items[0].local_port, 53);
    }

    #[test]
    fn occupancy_path_validates_and_finds_current_process() {
        assert!(validate_occupancy_path("/var/log/syslog").is_ok());
        for bad in [
            "",
            "relative/path",
            "/tmp/a\0b",
            "/tmp/a\nb",
            &"/x".repeat(3000),
        ] {
            let err = validate_occupancy_path(bad).unwrap_err();
            assert_eq!(err.code(), "invalid_path");
        }
        let missing = path_occupants("/definitely/not/exists/zaook-test").unwrap_err();
        assert_eq!(missing.code(), "path_not_found");

        let dir = std::env::temp_dir().join(format!("zaook-occ-{}", crate::auth::random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("data.log");
        std::fs::write(&file, b"hello").unwrap();
        let _handle = std::fs::File::open(&file).unwrap();
        let occupants = path_occupants(&file.to_string_lossy()).unwrap();
        let me = std::process::id();
        assert!(
            occupants
                .iter()
                .any(|item| item.pid == me && item.kind == "fd"),
            "{occupants:?}"
        );
        let cwd = std::env::current_dir().unwrap();
        let cwd_occupants = path_occupants(&cwd.to_string_lossy()).unwrap();
        assert!(
            cwd_occupants
                .iter()
                .any(|item| item.pid == me && item.kind == "cwd")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn signal_names_are_validated_and_cpu_count_is_positive() {
        assert_eq!(parse_signal("TERM").unwrap(), libc::SIGTERM);
        assert_eq!(parse_signal("KILL").unwrap(), libc::SIGKILL);
        assert_eq!(parse_signal("HUP").unwrap_err().code(), "invalid_signal");
        assert!(available_cpu_count() >= 1);
    }

    #[test]
    fn protects_init_and_panel_process_from_signals() {
        assert!(is_protected_pid(0));
        assert!(is_protected_pid(1));
        assert!(is_protected_pid(std::process::id()));
        assert!(!is_protected_pid(std::process::id().saturating_add(1)));
    }

    #[test]
    fn process_list_includes_extended_fields_for_live_process() {
        let list = process_list(&ProcessQuery {
            search: Some(std::process::id().to_string()),
            sort: Some("pid".into()),
            order: Some("asc".into()),
            limit: Some(10),
        });
        let me = list
            .items
            .iter()
            .find(|item| item.pid == std::process::id())
            .expect("current process listed");
        assert!(me.threads >= 1);
        assert!(me.fds >= 1);
        assert!(me.exe.contains("zaook"));
    }
}
