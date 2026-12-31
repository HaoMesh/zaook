//! 计划任务增强：shell 命令 / 备份 / SSL 续签三类结构化任务的持久化、受控执行、日志与调度。
//!
//! 与 [`crate::ops`] 中的系统 Crontab 原文编辑并存，共用 `/api/v1/cron` 路由前缀；
//! 结构化任务由面板内调度器按 cron 表达式触发，每次执行（手动或定时）都写入
//! `cron_run_logs`，记录 stdout / stderr / 退出码 / 耗时 / 触发者，并写审计日志。

use std::{
    fs,
    mem::MaybeUninit,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, State, rejection::JsonRejection},
    http::{HeaderMap, Method, StatusCode},
    routing::{get, post},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState},
    audit::write_audit,
    auth::{authenticate, client_ip, now_unix},
    backup_center, certificate,
    config::parent_dir,
    error::AppError,
    ops,
};

const KINDS: [&str; 3] = ["shell", "backup", "ssl_renew"];
const BACKUP_KINDS: [&str; 3] = ["system", "website", "database"];
const DEFAULT_TIMEOUT: u32 = 300;
const MAX_TIMEOUT: u32 = 1800;
const NAME_MAX: usize = 80;
const SCHEDULE_MAX: usize = 128;
const COMMAND_MAX: usize = 8192;
const MAX_STDOUT: usize = 128 * 1024;
const MAX_STDERR: usize = 32 * 1024;
const LOG_LIMIT: i64 = 50;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/cron/jobs",
            get(list_jobs_handler).post(create_job_handler),
        )
        .route(
            "/cron/jobs/{id}",
            axum::routing::put(update_job_handler).delete(delete_job_handler),
        )
        .route("/cron/jobs/{id}/toggle", post(toggle_job_handler))
        .route("/cron/jobs/{id}/run", post(run_job_handler))
        .route("/cron/jobs/{id}/logs", get(job_logs_handler))
        .route("/cron/logs/{run_id}", get(log_detail_handler))
}

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct JobParams {
    /// shell 命令内容。
    pub command: String,
    /// shell 工作目录（须位于允许目录内，留空则使用面板数据目录）。
    pub workdir: String,
    /// backup 类型：system / website / database。
    pub backup_kind: String,
    /// backup 目标 ID。
    pub backup_target_id: String,
    /// 仅清理本任务同一目标的旧备份。零表示保留全部。
    pub backup_keep: u32,
    /// ssl_renew 目标：面板自签证书名、certbot 证书名或 acme.sh 域名，留空续签全部。
    pub cert_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManagedJob {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub schedule: String,
    pub enabled: bool,
    pub params: JobParams,
    pub timeout_secs: u32,
    pub last_status: Option<String>,
    pub last_run_at: Option<i64>,
    pub last_run_id: Option<i64>,
    pub next_run_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CronRunLog {
    pub id: i64,
    pub job_id: i64,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub triggered_by: String,
    pub duration_ms: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct JobInput {
    pub name: String,
    pub kind: String,
    pub schedule: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub params: JobParams,
    #[serde(default)]
    pub timeout_secs: u32,
}

fn default_enabled() -> bool {
    true
}

#[derive(Deserialize)]
pub struct ToggleBody {
    pub enabled: bool,
}

#[derive(Serialize)]
pub struct JobList {
    pub items: Vec<ManagedJob>,
}

#[derive(Serialize)]
pub struct LogList {
    pub items: Vec<CronRunLog>,
}

struct JobRow {
    params_json: String,
    job: ManagedJob,
}

// ---------------------------------------------------------------------------
// 持久化
// ---------------------------------------------------------------------------

fn open_conn(state: &AppState) -> Result<Connection, AppError> {
    let conn = Connection::open_with_flags(
        &state.config.storage.db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    let name: String = row.get("name")?;
    let schedule: String = row.get("schedule")?;
    let params_json: String = row.get("params_json")?;
    let params = serde_json::from_str(&params_json).unwrap_or_default();
    let timeout_secs = row.get::<_, i64>("timeout_secs")? as u32;
    let created_at: i64 = row.get("created_at")?;
    let updated_at: i64 = row.get("updated_at")?;
    let last_run_at: Option<i64> = row.get("last_run_at")?;
    let anchor = last_run_at.unwrap_or(created_at);
    Ok(JobRow {
        params_json,
        job: ManagedJob {
            id: row.get("id")?,
            kind: row.get("kind")?,
            name,
            schedule: schedule.clone(),
            enabled: row.get::<_, i64>("enabled")? != 0,
            params,
            timeout_secs,
            last_status: row.get("last_status")?,
            last_run_at,
            last_run_id: row.get("last_run_id")?,
            next_run_at: next_run_after(&schedule, anchor),
            created_at,
            updated_at,
        },
    })
}

fn row_to_log(row: &rusqlite::Row<'_>) -> rusqlite::Result<CronRunLog> {
    Ok(CronRunLog {
        id: row.get("id")?,
        job_id: row.get("job_id")?,
        started_at: row.get("started_at")?,
        finished_at: row.get("finished_at")?,
        status: row.get("status")?,
        exit_code: row.get("exit_code")?,
        stdout: row.get("stdout")?,
        stderr: row.get("stderr")?,
        triggered_by: row.get("triggered_by")?,
        duration_ms: row.get("duration_ms")?,
    })
}

const JOB_SELECT: &str = "SELECT id, kind, name, schedule, enabled, params_json, timeout_secs, \
    last_status, last_run_at, last_run_id, created_at, updated_at FROM cron_jobs";

fn query_jobs(conn: &Connection) -> Result<Vec<ManagedJob>, AppError> {
    let mut stmt = conn.prepare(&format!("{JOB_SELECT} ORDER BY id ASC"))?;
    let rows = stmt.query_map([], row_to_job)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?.job);
    }
    Ok(out)
}

fn query_job(conn: &Connection, id: i64) -> Result<Option<ManagedJob>, AppError> {
    Ok(conn
        .query_row(
            &format!("{JOB_SELECT} WHERE id = ?1"),
            params![id],
            row_to_job,
        )
        .optional()?
        .map(|r| r.job))
}

fn query_log(conn: &Connection, id: i64) -> Result<Option<CronRunLog>, AppError> {
    Ok(conn
        .query_row(
            "SELECT id, job_id, started_at, finished_at, status, exit_code, stdout, stderr, \
             triggered_by, duration_ms FROM cron_run_logs WHERE id = ?1",
            params![id],
            row_to_log,
        )
        .optional()?)
}

fn query_job_logs(conn: &Connection, job_id: i64) -> Result<Vec<CronRunLog>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, job_id, started_at, finished_at, status, exit_code, stdout, stderr, \
         triggered_by, duration_ms FROM cron_run_logs WHERE job_id = ?1 ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![job_id, LOG_LIMIT], row_to_log)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn insert_log(conn: &Connection, job_id: i64, triggered_by: &str) -> Result<i64, AppError> {
    conn.execute(
        "INSERT INTO cron_run_logs (job_id, started_at, status, triggered_by) VALUES (?1, ?2, 'running', ?3)",
        params![job_id, now_unix(), triggered_by],
    )?;
    Ok(conn.last_insert_rowid())
}

fn finish_log(conn: &Connection, run_id: i64, outcome: &RunOutcome) -> Result<(), AppError> {
    let finished_at = now_unix();
    let started_at: i64 = conn.query_row(
        "SELECT started_at FROM cron_run_logs WHERE id = ?1",
        params![run_id],
        |row| row.get(0),
    )?;
    let duration_ms = finished_at
        .saturating_sub(started_at)
        .saturating_mul(1000)
        .max(outcome.duration_ms);
    conn.execute(
        "UPDATE cron_run_logs SET finished_at = ?2, status = ?3, exit_code = ?4, \
         stdout = ?5, stderr = ?6, duration_ms = ?7 WHERE id = ?1",
        params![
            run_id,
            finished_at,
            outcome.status,
            outcome.exit_code,
            cap_text(&outcome.stdout, MAX_STDOUT),
            cap_text(&outcome.stderr, MAX_STDERR),
            duration_ms,
        ],
    )?;
    Ok(())
}

fn cap_text(raw: &str, max_chars: usize) -> String {
    let capped: String = raw.chars().take(max_chars).collect();
    if raw.chars().count() > max_chars {
        format!("{capped}\n…（输出已截断）")
    } else {
        capped
    }
}

// ---------------------------------------------------------------------------
// 校验与安全限制
// ---------------------------------------------------------------------------

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn parse_id(raw: &str) -> Result<i64, AppError> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("cron_invalid_id", "任务 ID 不合法"))
}

fn validate_schedule(schedule: &str) -> Result<String, AppError> {
    let schedule = schedule.trim();
    if schedule.is_empty() || schedule.len() > SCHEDULE_MAX {
        return Err(invalid(
            "cron_invalid_schedule",
            "请填写 cron 表达式（5 个时间字段或 @daily 等宏）",
        ));
    }
    if schedule.chars().any(|c| c.is_control()) {
        return Err(invalid("cron_invalid_schedule", "cron 表达式包含非法字符"));
    }
    if let Err(reason) = ops::validate_cron_fields(schedule) {
        return Err(invalid("cron_invalid_schedule", reason));
    }
    Ok(schedule.to_string())
}

fn validate_timeout(timeout_secs: u32) -> Result<u32, AppError> {
    if timeout_secs == 0 {
        return Ok(DEFAULT_TIMEOUT);
    }
    if timeout_secs > MAX_TIMEOUT {
        return Err(invalid(
            "cron_invalid_timeout",
            format!("执行超时上限为 {MAX_TIMEOUT} 秒"),
        ));
    }
    Ok(timeout_secs)
}

/// 规范化命令用于危险特征检测：去掉引号并压缩空白，避免通过引号或额外空格绕过。
fn normalize_command(command: &str) -> String {
    command
        .chars()
        .map(|c| {
            if matches!(c, '"' | '\'' | '`') {
                ' '
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn protected_rm_target(token: &str) -> bool {
    let trimmed = token.trim_end_matches('/');
    const PROTECTED: [&str; 16] = [
        "/", ".", "..", "~", "$home", "${home}", "~root", "/etc", "/usr", "/var", "/boot", "/root",
        "/home", "/bin", "/sbin", "/lib",
    ];
    if PROTECTED.contains(&trimmed) || PROTECTED.contains(&token) || token == "/lib64" {
        return true;
    }
    if token.starts_with("/*") || token.starts_with("/.") {
        return true;
    }
    PROTECTED.iter().any(|root| {
        root.starts_with('/')
            && root.len() > 1
            && (trimmed == *root || trimmed.starts_with(&format!("{root}/")))
    })
}

/// 检查 shell 命令中的高危操作，返回拒绝原因。
pub fn dangerous_command_reason(command: &str) -> Option<&'static str> {
    let norm = normalize_command(command);
    if norm.contains(":|:") || norm.contains("kill -9 -1") || norm.contains("kill -9 -- -1") {
        return Some("禁止执行 fork 炸弹或全系统信号广播");
    }
    if norm.contains("of=/dev/") && !norm.contains("of=/dev/null") {
        return Some("禁止直接写入块设备（dd of=/dev/...）");
    }
    if norm.contains("> /dev/sd")
        || norm.contains(">/dev/sd")
        || norm.contains("> /dev/nvme")
        || norm.contains(">/dev/nvme")
        || norm.contains("/dev/mem")
        || norm.contains("/dev/kmem")
    {
        return Some("禁止直接写入磁盘或内存设备");
    }
    let tokens: Vec<&str> = norm.split(' ').collect();
    const FORBIDDEN: [&str; 9] = [
        "shutdown",
        "reboot",
        "poweroff",
        "halt",
        "mkswap",
        "fdisk",
        "parted",
        "killall",
        "systemctl",
    ];
    for (idx, token) in tokens.iter().enumerate() {
        if FORBIDDEN.contains(token) || token.starts_with("mkfs.") || *token == "mkfs" {
            if *token == "systemctl" {
                if tokens
                    .get(idx + 1)
                    .is_some_and(|next| matches!(*next, "poweroff" | "reboot" | "halt" | "kexec"))
                {
                    return Some("禁止通过 systemctl 关机或重启");
                }
            } else {
                return Some("禁止执行关机、重启或磁盘格式化命令");
            }
        }
        if matches!(*token, "init" | "telinit")
            && tokens
                .get(idx + 1)
                .is_some_and(|next| matches!(*next, "0" | "6"))
        {
            return Some("禁止切换运行级别关机或重启");
        }
        if matches!(*token, "rm" | "/bin/rm" | "/usr/bin/rm") {
            let mut flags = String::new();
            let mut pos = idx + 1;
            while let Some(next) = tokens.get(pos) {
                if next.starts_with('-') && !next.starts_with("--") {
                    flags.push_str(next.trim_start_matches('-'));
                    pos += 1;
                } else if *next == "--" {
                    pos += 1;
                    break;
                } else {
                    break;
                }
            }
            if !(flags.contains('r') || flags.contains('R')) {
                continue;
            }
            for target in tokens.iter().skip(pos) {
                if target.starts_with('-') {
                    continue;
                }
                if protected_rm_target(target) {
                    return Some("禁止递归删除根目录、系统目录或当前工作目录");
                }
            }
        }
    }
    None
}

fn allowed_workdir_roots(state: &AppState) -> Vec<PathBuf> {
    let mut roots = vec![parent_dir(&state.config.storage.db_path).to_path_buf()];
    if let Ok(extra) = std::env::var("ZAOOK_CRON_WORKDIRS") {
        for entry in extra.split(':') {
            let entry = entry.trim();
            if !entry.is_empty() && Path::new(entry).is_absolute() {
                roots.push(PathBuf::from(entry));
            }
        }
    }
    roots
}

fn resolve_workdir(state: &AppState, raw: &str) -> Result<PathBuf, AppError> {
    let raw = raw.trim();
    let target = if raw.is_empty() {
        parent_dir(&state.config.storage.db_path).to_path_buf()
    } else {
        if !Path::new(raw).is_absolute()
            || raw.contains('\0')
            || raw.chars().any(|c| c.is_control())
        {
            return Err(invalid(
                "cron_invalid_workdir",
                "工作目录须为绝对路径且不含控制字符",
            ));
        }
        PathBuf::from(raw)
    };
    let canonical = fs::canonicalize(&target).map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "cron_invalid_workdir",
            "工作目录不存在或不可访问",
        )
    })?;
    if !canonical.is_dir() {
        return Err(invalid("cron_invalid_workdir", "工作目录必须是目录"));
    }
    let allowed = allowed_workdir_roots(state).iter().any(|root| {
        fs::canonicalize(root)
            .map(|root| canonical.starts_with(&root))
            .unwrap_or(false)
    });
    if !allowed {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "cron_workdir_not_allowed",
            "工作目录超出允许范围（仅允许面板数据目录或 ZAOOK_CRON_WORKDIRS 列出的目录）",
        ));
    }
    Ok(canonical)
}

fn validate_job(state: &AppState, input: &JobInput) -> Result<(JobParams, u32), AppError> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(|c| c.is_control()) {
        return Err(invalid(
            "cron_invalid_name",
            format!("任务名称需为 1-{NAME_MAX} 个字符，且不含控制字符"),
        ));
    }
    if !KINDS.contains(&input.kind.as_str()) {
        return Err(invalid(
            "cron_invalid_kind",
            "任务类型仅支持 shell、backup、ssl_renew",
        ));
    }
    validate_schedule(&input.schedule)?;
    let timeout_secs = validate_timeout(input.timeout_secs)?;
    let mut params = input.params.clone();
    params.command = params.command.trim().to_string();
    params.workdir = params.workdir.trim().to_string();
    params.backup_kind = params.backup_kind.trim().to_string();
    params.backup_target_id = params.backup_target_id.trim().to_string();
    params.cert_name = params.cert_name.trim().to_string();
    if input.kind != "backup" {
        params.backup_keep = 0;
    }
    match input.kind.as_str() {
        "shell" => {
            if params.command.is_empty()
                || params.command.len() > COMMAND_MAX
                || params.command.contains('\0')
            {
                return Err(invalid(
                    "cron_invalid_command",
                    format!("请填写 shell 命令（上限 {COMMAND_MAX} 字节）"),
                ));
            }
            if let Some(reason) = dangerous_command_reason(&params.command) {
                return Err(AppError::api(
                    StatusCode::FORBIDDEN,
                    "cron_dangerous_command",
                    format!("命令被安全策略拦截：{reason}"),
                ));
            }
            resolve_workdir(state, &params.workdir)?;
        }
        "backup" => {
            if !BACKUP_KINDS.contains(&params.backup_kind.as_str()) {
                return Err(invalid(
                    "cron_invalid_backup_kind",
                    "备份类型仅支持 system、website、database",
                ));
            }
            if params.backup_keep > 1000 {
                return Err(invalid(
                    "cron_invalid_backup_keep",
                    "备份保留份数须为 0–1000，0 表示不清理",
                ));
            }
            backup_center::validate_target_for_cron(
                state,
                &params.backup_kind,
                &params.backup_target_id,
            )?;
            params.command.clear();
            params.workdir.clear();
            params.cert_name.clear();
        }
        "ssl_renew" => {
            if params.cert_name.len() > 253
                || params.cert_name.contains('/')
                || params.cert_name.contains('\\')
            {
                return Err(invalid("cron_invalid_cert_target", "SSL 续签目标不合法"));
            }
            params.command.clear();
            params.workdir.clear();
            params.backup_kind.clear();
            params.backup_target_id.clear();
        }
        _ => unreachable!(),
    }
    Ok((params, timeout_secs))
}

// ---------------------------------------------------------------------------
// Cron 表达式：下一执行时间
// ---------------------------------------------------------------------------

fn expand_macro(schedule: &str) -> Option<&'static str> {
    match schedule {
        "@hourly" => Some("0 * * * *"),
        "@daily" => Some("0 0 * * *"),
        "@weekly" => Some("0 0 * * 0"),
        "@monthly" => Some("0 0 1 * *"),
        "@yearly" | "@annually" => Some("0 0 1 1 *"),
        _ => None,
    }
}

fn parse_field_value(token: &str, names: &[&str], min: u32) -> Option<u32> {
    if let Ok(value) = token.parse::<u32>() {
        return Some(value);
    }
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(token))
        .map(|idx| idx as u32 + min)
}

fn parse_field(field: &str, min: u32, max: u32, names: &[&str]) -> Vec<u32> {
    const MONTHS: &[&str] = &[
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    const WEEKDAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let names = if names.is_empty() {
        if min == 0 && max == 59 {
            &[]
        } else if min == 1 && max == 12 {
            MONTHS
        } else {
            WEEKDAYS
        }
    } else {
        names
    };
    let mut out = Vec::new();
    for item in field.split(',') {
        let (base, step) = item.split_once('/').unwrap_or((item, "1"));
        let step = step.parse::<u32>().unwrap_or(1).max(1);
        let mut start = min;
        let mut end = max;
        if base == "*" {
            // 保持全范围
        } else if let Some((a, b)) = base.split_once('-') {
            start = parse_field_value(a, names, min).unwrap_or(min);
            end = parse_field_value(b, names, min).unwrap_or(max);
        } else {
            start = parse_field_value(base, names, min).unwrap_or(min);
            end = if item.contains('/') { max } else { start };
        }
        let mut value = start;
        while value <= end {
            if !out.contains(&value) {
                out.push(value);
            }
            value = value.saturating_add(step);
        }
    }
    out.sort_unstable();
    out
}

fn unix_to_local(ts: i64) -> (i64, i64, i64, i64, i64, i64) {
    let mut tm: MaybeUninit<libc::tm> = MaybeUninit::zeroed();
    let time = ts as libc::time_t;
    // SAFETY: localtime_r 写入我们提供的 tm 结构体，参数为有效时间戳。
    let ptr = unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) };
    if ptr.is_null() {
        return (1970, 1, 1, 0, 0, 0);
    }
    // SAFETY: 非空指针指向已初始化的 tm。
    let tm = unsafe { tm.assume_init() };
    (
        i64::from(tm.tm_year) + 1900,
        i64::from(tm.tm_mon) + 1,
        i64::from(tm.tm_mday),
        i64::from(tm.tm_hour),
        i64::from(tm.tm_min),
        i64::from(tm.tm_wday),
    )
}

fn local_to_unix(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> Option<i64> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (year - 1900) as i32;
    tm.tm_mon = (month - 1) as i32;
    tm.tm_mday = day as i32;
    tm.tm_hour = hour as i32;
    tm.tm_min = minute as i32;
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    // SAFETY: tm 各字段已正确初始化，mktime 按本地时区规范化。
    let ts = unsafe { libc::mktime(&mut tm) };
    if ts == -1 { None } else { Some(ts as i64) }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 计算 cron 表达式在 `after` 之后的下一执行时间（按服务器本地时区）。
pub fn next_run_after(schedule: &str, after: i64) -> Option<i64> {
    if schedule.starts_with('@') && expand_macro(schedule).is_none() {
        return None;
    }
    let expr = expand_macro(schedule).unwrap_or(schedule);
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 || ops::validate_cron_fields(expr).is_err() {
        return None;
    }
    let minutes = parse_field(fields[0], 0, 59, &[]);
    let hours = parse_field(fields[1], 0, 23, &[]);
    let days = parse_field(fields[2], 1, 31, &[]);
    let months = parse_field(fields[3], 1, 12, &[]);
    let weekdays = parse_field(fields[4], 0, 7, &[])
        .into_iter()
        .map(|d| if d == 7 { 0 } else { d })
        .collect::<Vec<_>>();
    let (y, m, d, _, _, _) = unix_to_local(after);
    let start_day = days_from_civil(y, m, d);
    for offset in 0..=800 {
        let (cy, cm, cd) = civil_from_days(start_day + offset);
        if !months.contains(&(cm as u32)) || !days.contains(&(cd as u32)) {
            continue;
        }
        let day_base = local_to_unix(cy, cm, cd, 0, 0)?;
        let (_, _, _, _, _, wday) = unix_to_local(day_base + 3600);
        if !weekdays.contains(&(wday as u32)) {
            continue;
        }
        for &hour in &hours {
            for &minute in &minutes {
                if let Some(ts) = local_to_unix(cy, cm, cd, hour as i64, minute as i64)
                    && ts > after
                {
                    return Some(ts);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 执行引擎
// ---------------------------------------------------------------------------

struct RunOutcome {
    status: &'static str,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    duration_ms: i64,
}

impl RunOutcome {
    fn failed(stderr: impl Into<String>, started: Instant) -> Self {
        Self {
            status: "failed",
            exit_code: None,
            stdout: String::new(),
            stderr: stderr.into(),
            duration_ms: started.elapsed().as_millis() as i64,
        }
    }
}

async fn execute_shell(state: &AppState, job: &ManagedJob) -> RunOutcome {
    let started = Instant::now();
    if let Some(reason) = dangerous_command_reason(&job.params.command) {
        return RunOutcome::failed(format!("命令被安全策略拦截：{reason}"), started);
    }
    let workdir = match resolve_workdir(state, &job.params.workdir) {
        Ok(dir) => dir,
        Err(e) => return RunOutcome::failed(e.public_message(), started),
    };
    let mut cmd = tokio::process::Command::new("sh");
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd.as_std_mut(), 0);
    cmd.arg("-c")
        .arg(&job.params.command)
        .current_dir(&workdir)
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("HOME", &workdir)
        .env("LC_ALL", "C")
        .env("ZAOOK_CRON_JOB_ID", job.id.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return RunOutcome::failed(format!("启动 shell 失败：{e}"), started),
    };
    let pid = child.id();
    let wait = tokio::time::timeout(
        Duration::from_secs(job.timeout_secs as u64),
        child.wait_with_output(),
    )
    .await;
    match wait {
        Ok(Ok(out)) => {
            let status = if out.status.success() {
                "success"
            } else {
                "failed"
            };
            RunOutcome {
                status,
                exit_code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                duration_ms: started.elapsed().as_millis() as i64,
            }
        }
        Ok(Err(e)) => RunOutcome::failed(format!("等待 shell 结束失败：{e}"), started),
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = pid {
                // SAFETY: 子进程已通过 process_group(0) 放入独立进程组。
                unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
            }
            RunOutcome {
                status: "timeout",
                exit_code: None,
                stdout: String::new(),
                stderr: format!("执行超时（上限 {} 秒），已终止进程组", job.timeout_secs),
                duration_ms: started.elapsed().as_millis() as i64,
            }
        }
    }
}

async fn execute_backup(state: &AppState, job: &ManagedJob) -> RunOutcome {
    let started = Instant::now();
    let s = state.clone();
    let kind = job.params.backup_kind.clone();
    let target_id = job.params.backup_target_id.clone();
    let name = format!("cron-{}-{}", job.id, now_unix());
    let id = job.id;
    let keep = job.params.backup_keep;
    let result = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let view = backup_center::create_for_cron(&s, &kind, &target_id, &name)?;
        let pruned = backup_center::retention::record_and_prune(&s, id, &view.job, keep);
        Ok((view, pruned))
    })
    .await;
    match result {
        Ok(Ok((view, pruned))) => {
            let mut stdout = format!(
                "备份已创建：{}（类型：{}，目标：{}，文件：{}，{} 字节）",
                view.job.name,
                view.job.kind,
                view.target_name,
                view.job.filename,
                view.job.size_bytes
            );
            let stderr = match pruned {
                Ok(count) => {
                    if keep > 0 {
                        stdout.push_str(&format!("；保留最近 {keep} 份，已清理 {count} 份"));
                    }
                    String::new()
                }
                Err(e) => format!("备份已保存，但保留策略执行失败：{}", e.public_message()),
            };
            let success = stderr.is_empty();
            RunOutcome {
                status: if success { "success" } else { "failed" },
                exit_code: Some(if success { 0 } else { 1 }),
                stdout,
                stderr,
                duration_ms: started.elapsed().as_millis() as i64,
            }
        }
        Ok(Err(e)) => RunOutcome {
            status: "failed",
            exit_code: Some(1),
            stdout: String::new(),
            stderr: e.public_message(),
            duration_ms: started.elapsed().as_millis() as i64,
        },
        Err(e) => RunOutcome::failed(format!("备份任务执行异常：{e}"), started),
    }
}

async fn execute_ssl_renew(state: &AppState, job: &ManagedJob) -> RunOutcome {
    let started = Instant::now();
    let paths = certificate::CertPaths::from_env();
    let target = job.params.cert_name.clone();
    match certificate::renew_certificate(&state.db, &paths, &target).await {
        Ok(out) => RunOutcome {
            status: if out.ok { "success" } else { "failed" },
            exit_code: Some(out.exit_code),
            stdout: out.stdout,
            stderr: out.stderr,
            duration_ms: started.elapsed().as_millis() as i64,
        },
        Err(e) => RunOutcome {
            status: "failed",
            exit_code: Some(1),
            stdout: String::new(),
            stderr: e.public_message(),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    }
}

/// 执行一次结构化任务并持久化执行日志，返回完整日志记录。
pub async fn run_job(
    state: &AppState,
    job_id: i64,
    triggered_by: &str,
) -> Result<CronRunLog, AppError> {
    let job = {
        let conn = open_conn(state)?;
        query_job(&conn, job_id)?.ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "cron_job_not_found",
                "计划任务不存在",
            )
        })?
    };
    let started = Instant::now();
    let conn = open_conn(state)?;
    let run_id = insert_log(&conn, job.id, triggered_by)?;
    drop(conn);

    let outcome = match job.kind.as_str() {
        "shell" => execute_shell(state, &job).await,
        "backup" => execute_backup(state, &job).await,
        "ssl_renew" => execute_ssl_renew(state, &job).await,
        _ => RunOutcome::failed("不支持的任务类型", started),
    };

    let conn = open_conn(state)?;
    finish_log(&conn, run_id, &outcome)?;
    conn.execute(
        "UPDATE cron_jobs SET last_status = ?2, last_run_at = ?3, last_run_id = ?4 WHERE id = ?1",
        params![job.id, outcome.status, now_unix(), run_id],
    )?;
    let log = query_log(&conn, run_id)?
        .ok_or_else(|| AppError::Internal("cron run log disappeared after insert".into()))?;
    drop(conn);

    let _ = write_audit(
        &state.db,
        triggered_by,
        "",
        "cron.run",
        &format!("{}#{}", job.name, job.id),
        outcome.status,
        &json!({
            "job_id": job.id,
            "kind": job.kind,
            "run_id": run_id,
            "status": outcome.status,
            "exit_code": outcome.exit_code,
            "duration_ms": outcome.duration_ms,
            "triggered_by": triggered_by,
        }),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(log)
}

// ---------------------------------------------------------------------------
// 查询与调度
// ---------------------------------------------------------------------------

pub async fn list_jobs(state: &AppState) -> Result<Vec<ManagedJob>, AppError> {
    let s = state.clone();
    tokio::task::spawn_blocking(move || query_jobs(&open_conn(&s)?))
        .await
        .map_err(|e| AppError::Internal(format!("list cron jobs: {e}")))?
}

async fn due_jobs(state: &AppState) -> Result<Vec<ManagedJob>, AppError> {
    let now = now_unix();
    Ok(list_jobs(state)
        .await?
        .into_iter()
        .filter(|job| {
            job.enabled
                && job
                    .next_run_at
                    .is_some_and(|next| next <= now && next >= job.last_run_at.unwrap_or(0))
        })
        .collect())
}

/// 面板内调度器：每 15 秒检查到期任务，逐条执行并记入执行日志。
pub fn start_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(15),
            Duration::from_secs(15),
        );
        loop {
            ticker.tick().await;
            match due_jobs(&state).await {
                Ok(jobs) => {
                    for job in jobs {
                        let _ = run_job(&state, job.id, "schedule").await;
                    }
                }
                Err(e) => tracing::warn!(error = %e, "cron scheduler failed to load jobs"),
            }
        }
    });
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

fn bad_request(payload: Result<Json<JobInput>, JsonRejection>) -> Result<Json<JobInput>, AppError> {
    payload.map_err(|_| invalid("bad_request", "请求内容格式错误"))
}

pub(crate) async fn list_jobs_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<JobList>>, AppError> {
    let _ = authenticate(&state, &headers, &Method::GET).await?;
    Ok(Json(ApiResponse {
        data: JobList {
            items: list_jobs(&state).await?,
        },
    }))
}

pub(crate) async fn create_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<JobInput>, JsonRejection>,
) -> Result<Json<ApiResponse<ManagedJob>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let Json(input) = bad_request(payload)?;
    let (params, timeout_secs) = validate_job(&state, &input)?;
    let name = input.name.trim().to_string();
    let kind = input.kind.clone();
    let schedule = input.schedule.trim().to_string();
    let enabled = input.enabled;
    let started = Instant::now();
    let s = state.clone();
    let (kind_db, schedule_db) = (kind.clone(), schedule.clone());
    let (params_json, job) = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let conn = open_conn(&s)?;
        let params_json = serde_json::to_string(&params)
            .map_err(|e| AppError::Internal(format!("serialize cron params: {e}")))?;
        let now = now_unix();
        conn.execute(
            "INSERT INTO cron_jobs (kind, name, schedule, enabled, params_json, timeout_secs, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                kind_db,
                name,
                schedule_db,
                i64::from(enabled),
                params_json,
                i64::from(timeout_secs),
                now
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok((params_json, query_job(&conn, id)?.ok_or_else(|| {
            AppError::Internal("created cron job not found".into())
        })?))
    })
    .await
    .map_err(|e| AppError::Internal(format!("create cron job: {e}")))??;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "cron.create",
        &format!("{}#{}", job.name, job.id),
        "success",
        &json!({"kind": kind, "schedule": schedule, "enabled": enabled, "params": params_json}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(Json(ApiResponse { data: job }))
}

pub(crate) async fn update_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<JobInput>, JsonRejection>,
) -> Result<Json<ApiResponse<ManagedJob>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::PUT).await?;
    let id = parse_id(&id)?;
    let Json(input) = bad_request(payload)?;
    let (params, timeout_secs) = validate_job(&state, &input)?;
    let name = input.name.trim().to_string();
    let kind = input.kind.clone();
    let schedule = input.schedule.trim().to_string();
    let enabled = input.enabled;
    let started = Instant::now();
    let s = state.clone();
    let (kind_db, schedule_db) = (kind.clone(), schedule.clone());
    let job = tokio::task::spawn_blocking(move || -> Result<ManagedJob, AppError> {
        let conn = open_conn(&s)?;
        if query_job(&conn, id)?.is_none() {
            return Err(AppError::api(
                StatusCode::NOT_FOUND,
                "cron_job_not_found",
                "计划任务不存在",
            ));
        }
        let params_json = serde_json::to_string(&params)
            .map_err(|e| AppError::Internal(format!("serialize cron params: {e}")))?;
        conn.execute(
            "UPDATE cron_jobs SET kind = ?2, name = ?3, schedule = ?4, enabled = ?5, \
             params_json = ?6, timeout_secs = ?7, updated_at = ?8 WHERE id = ?1",
            params![
                id,
                kind_db,
                name,
                schedule_db,
                i64::from(enabled),
                params_json,
                i64::from(timeout_secs),
                now_unix()
            ],
        )?;
        query_job(&conn, id)?.ok_or_else(|| AppError::Internal("updated cron job missing".into()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("update cron job: {e}")))??;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "cron.update",
        &format!("{}#{}", job.name, job.id),
        "success",
        &json!({"kind": kind, "schedule": schedule, "enabled": enabled}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(Json(ApiResponse { data: job }))
}

pub(crate) async fn delete_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::DELETE).await?;
    let id = parse_id(&id)?;
    let started = Instant::now();
    let s = state.clone();
    let job = tokio::task::spawn_blocking(move || -> Result<ManagedJob, AppError> {
        let conn = open_conn(&s)?;
        let job = query_job(&conn, id)?.ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "cron_job_not_found",
                "计划任务不存在",
            )
        })?;
        conn.execute("DELETE FROM cron_run_logs WHERE job_id = ?1", params![id])?;
        conn.execute("DELETE FROM cron_jobs WHERE id = ?1", params![id])?;
        Ok(job)
    })
    .await
    .map_err(|e| AppError::Internal(format!("delete cron job: {e}")))??;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "cron.delete",
        &format!("{}#{}", job.name, job.id),
        "success",
        &json!({"kind": job.kind}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(Json(ApiResponse {
        data: json!({"ok": true, "id": id}),
    }))
}

pub(crate) async fn toggle_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<ToggleBody>, JsonRejection>,
) -> Result<Json<ApiResponse<ManagedJob>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let id = parse_id(&id)?;
    let Json(body) = payload.map_err(|_| invalid("bad_request", "请求内容格式错误"))?;
    let started = Instant::now();
    let s = state.clone();
    let enabled = body.enabled;
    let job = tokio::task::spawn_blocking(move || -> Result<ManagedJob, AppError> {
        let conn = open_conn(&s)?;
        if query_job(&conn, id)?.is_none() {
            return Err(AppError::api(
                StatusCode::NOT_FOUND,
                "cron_job_not_found",
                "计划任务不存在",
            ));
        }
        conn.execute(
            "UPDATE cron_jobs SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, i64::from(enabled), now_unix()],
        )?;
        query_job(&conn, id)?.ok_or_else(|| AppError::Internal("toggled cron job missing".into()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("toggle cron job: {e}")))??;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "cron.toggle",
        &format!("{}#{}", job.name, job.id),
        "success",
        &json!({"enabled": enabled}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(Json(ApiResponse { data: job }))
}

pub(crate) async fn run_job_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<CronRunLog>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let id = parse_id(&id)?;
    let actor = format!("manual:{}", auth.username);
    let log = run_job(&state, id, &actor).await?;
    Ok(Json(ApiResponse { data: log }))
}

pub(crate) async fn job_logs_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<LogList>>, AppError> {
    let _ = authenticate(&state, &headers, &Method::GET).await?;
    let id = parse_id(&id)?;
    let s = state.clone();
    let items = tokio::task::spawn_blocking(move || -> Result<Vec<CronRunLog>, AppError> {
        let conn = open_conn(&s)?;
        if query_job(&conn, id)?.is_none() {
            return Err(AppError::api(
                StatusCode::NOT_FOUND,
                "cron_job_not_found",
                "计划任务不存在",
            ));
        }
        query_job_logs(&conn, id)
    })
    .await
    .map_err(|e| AppError::Internal(format!("list cron logs: {e}")))??;
    Ok(Json(ApiResponse {
        data: LogList { items },
    }))
}

pub(crate) async fn log_detail_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(run_id): AxumPath<String>,
) -> Result<Json<ApiResponse<CronRunLog>>, AppError> {
    let _ = authenticate(&state, &headers, &Method::GET).await?;
    let run_id = parse_id(&run_id)?;
    let s = state.clone();
    let log = tokio::task::spawn_blocking(move || -> Result<CronRunLog, AppError> {
        query_log(&open_conn(&s)?, run_id)?.ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "cron_log_not_found",
                "执行记录不存在",
            )
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("get cron log: {e}")))??;
    Ok(Json(ApiResponse { data: log }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso_from_unix(ts: i64) -> String {
        let (y, m, d, h, mi, _) = unix_to_local(ts);
        format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}")
    }

    #[test]
    fn blocks_dangerous_shell_commands() {
        let blocked = [
            "rm -rf /",
            "rm -fr /etc",
            "rm -r -f /*",
            "sudo rm -rf /var",
            "rm -rf \"$HOME\"",
            "rm -rf .",
            "shutdown -h now",
            "reboot",
            "systemctl reboot",
            "init 6",
            "mkfs.ext4 /dev/sda1",
            "dd if=/dev/zero of=/dev/sda",
            ":(){ :|:& };:",
            "kill -9 -1",
        ];
        for cmd in blocked {
            assert!(
                dangerous_command_reason(cmd).is_some(),
                "should block: {cmd}"
            );
        }
        let allowed = [
            "echo hello",
            "rm -rf /tmp/zaook-test-cache",
            "find /root/zaook -name '*.log' -delete",
            "systemctl restart nginx",
            "echo mkfs-ext4-note",
        ];
        for cmd in allowed {
            assert!(
                dangerous_command_reason(cmd).is_none(),
                "should allow: {cmd}"
            );
        }
    }

    #[test]
    fn next_run_matches_cron_expression() {
        let base = local_to_unix(2026, 1, 1, 0, 0).unwrap();
        let next = next_run_after("*/15 * * * *", base).unwrap();
        assert_eq!(iso_from_unix(next), "2026-01-01 00:15");
        let daily = next_run_after("@daily", base).unwrap();
        assert_eq!(iso_from_unix(daily), "2026-01-02 00:00");
        let weekly = next_run_after("0 3 * * 1", base).unwrap();
        assert_eq!(iso_from_unix(weekly), "2026-01-05 03:00");
        // @weekly must expand to a valid 5-field Sunday midnight expression.
        let macro_weekly = next_run_after("@weekly", base).unwrap();
        assert_eq!(iso_from_unix(macro_weekly), "2026-01-04 00:00");
        assert_eq!(
            iso_from_unix(next_run_after("@monthly", base).unwrap()),
            "2026-02-01 00:00"
        );
        assert_eq!(
            iso_from_unix(next_run_after("@yearly", base).unwrap()),
            "2027-01-01 00:00"
        );
        assert_eq!(next_run_after("@reboot", base), None);
        assert_eq!(next_run_after("0 0 31 2 *", base), None);
    }

    #[test]
    fn month_names_map_to_calendar_months() {
        let base = local_to_unix(2026, 1, 1, 0, 0).unwrap();
        assert_eq!(
            iso_from_unix(next_run_after("0 0 1 jan *", base).unwrap()),
            "2027-01-01 00:00"
        );
        assert_eq!(
            iso_from_unix(next_run_after("0 0 1 feb *", base).unwrap()),
            "2026-02-01 00:00"
        );
        assert_eq!(
            iso_from_unix(next_run_after("0 0 1 dec *", base).unwrap()),
            "2026-12-01 00:00"
        );
        assert_eq!(
            iso_from_unix(next_run_after("0 0 1 jun-aug *", base).unwrap()),
            "2026-06-01 00:00"
        );
    }

    #[test]
    fn validates_schedule_and_timeout() {
        assert!(validate_schedule("*/5 * * * *").is_ok());
        assert!(validate_schedule("@hourly").is_ok());
        assert!(validate_schedule("99 * * * *").is_err());
        assert!(validate_schedule("").is_err());
        assert_eq!(validate_timeout(0).unwrap(), DEFAULT_TIMEOUT);
        assert!(validate_timeout(MAX_TIMEOUT + 1).is_err());
    }

    #[test]
    fn caps_long_output() {
        let raw = "x".repeat(MAX_STDOUT + 50);
        let out = cap_text(&raw, MAX_STDOUT);
        assert!(out.contains("输出已截断"));
        assert_eq!(cap_text("short", MAX_STDOUT), "short");
    }

    #[test]
    fn run_outcome_failure_uses_failed_status() {
        let out = RunOutcome::failed("boom", Instant::now());
        assert_eq!(out.status, "failed");
        assert_eq!(out.exit_code, None);
        assert_eq!(out.stderr, "boom");
    }

    #[test]
    fn cron_run_requires_dedicated_permission() {
        use crate::auth::{
            ROLE_ADMIN, ROLE_OPERATOR, ROLE_VIEWER, RouteAccess, has_permission, route_access,
        };
        assert_eq!(
            route_access("/cron/jobs/1/run", &Method::POST),
            RouteAccess::Permission("cron.run")
        );
        assert_eq!(
            route_access("/cron/jobs/1/toggle", &Method::POST),
            RouteAccess::Permission("cron.manage")
        );
        assert!(has_permission(ROLE_ADMIN, "cron.run"));
        assert!(has_permission(ROLE_OPERATOR, "cron.run"));
        assert!(!has_permission(ROLE_VIEWER, "cron.run"));
    }

    use crate::{
        auth::{random_hex, sha256_hex},
        config::Config,
        db::Db,
        metrics::MetricsHub,
    };
    use std::net::SocketAddr;
    use tokio::net::{TcpListener, TcpStream};

    const SESSION: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";

    struct TestApp {
        root: PathBuf,
        addr: SocketAddr,
    }

    impl Drop for TestApp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl TestApp {
        async fn new() -> Self {
            let root = std::env::temp_dir().join(format!("zaook-cron-{}", random_hex(12)));
            let resolved =
                Config::load_or_init(Some(&root.join("panel.toml")), Some(&root.join("data")))
                    .unwrap();
            let db = Db::open(&resolved.config.storage.db_path).unwrap();
            let now = crate::auth::now_unix();
            let uid = db
                .create_user("admin".into(), "!".into(), now)
                .await
                .unwrap();
            db.create_session(
                uid,
                sha256_hex("session"),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
            let state = AppState::new(resolved.config, resolved.config_path, db, MetricsHub::new())
                .await
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = crate::api_router(state);
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self { root, addr }
        }

        async fn request(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let headers = if method == "GET" {
                "Cookie: zaook_session=session\r\n"
            } else {
                SESSION
            };
            let content_type = if body.is_empty() {
                String::new()
            } else {
                "Content-Type: application/json\r\n".to_string()
            };
            let request = format!(
                "{method} /api/v1{path} HTTP/1.0\r\nHost: localhost\r\n{headers}{content_type}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.unwrap();
            let end = response.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
            let payload = response.split_off(end + 4);
            let head = String::from_utf8(response).unwrap();
            let status = head
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            let value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
            (status, value)
        }
    }

    #[tokio::test]
    async fn cron_shell_job_lifecycle_and_logs() {
        let app = TestApp::new().await;
        let body = json!({
            "name": "hello", "kind": "shell", "schedule": "*/5 * * * *", "enabled": true,
            "timeout_secs": 30, "params": {"command": "echo hello-cron"}
        })
        .to_string();
        let (status, created) = app.request("POST", "/cron/jobs", &body).await;
        assert_eq!(status, 200, "{created}");
        let id = created["data"]["id"].as_i64().unwrap();
        assert!(created["data"]["next_run_at"].as_i64().is_some());

        let (status, cron) = app.request("GET", "/cron", "").await;
        assert_eq!(status, 200);
        assert_eq!(cron["data"]["managed_jobs"].as_array().unwrap().len(), 1);

        let (status, run) = app
            .request("POST", &format!("/cron/jobs/{id}/run"), "")
            .await;
        assert_eq!(status, 200, "{run}");
        assert_eq!(run["data"]["status"], "success");
        assert_eq!(run["data"]["exit_code"], 0);
        assert!(
            run["data"]["stdout"]
                .as_str()
                .unwrap()
                .contains("hello-cron")
        );
        assert_eq!(run["data"]["triggered_by"], "manual:admin");
        let run_id = run["data"]["id"].as_i64().unwrap();

        let (status, logs) = app
            .request("GET", &format!("/cron/jobs/{id}/logs"), "")
            .await;
        assert_eq!(status, 200);
        assert_eq!(logs["data"]["items"][0]["id"], run_id);
        let (status, detail) = app
            .request("GET", &format!("/cron/logs/{run_id}"), "")
            .await;
        assert_eq!(status, 200);
        assert_eq!(detail["data"]["stdout"], run["data"]["stdout"]);

        let (status, _) = app
            .request(
                "POST",
                &format!("/cron/jobs/{id}/toggle"),
                &json!({"enabled": false}).to_string(),
            )
            .await;
        assert_eq!(status, 200);
        let (status, cron) = app.request("GET", "/cron", "").await;
        assert_eq!(cron["data"]["managed_jobs"][0]["enabled"], false);
        assert_eq!(status, 200);

        let (status, updated) = app
            .request(
                "PUT",
                &format!("/cron/jobs/{id}"),
                &json!({
                    "name": "hello-2", "kind": "shell", "schedule": "@daily", "enabled": true,
                    "params": {"command": "echo updated"}
                })
                .to_string(),
            )
            .await;
        assert_eq!(status, 200, "{updated}");
        assert_eq!(updated["data"]["name"], "hello-2");
        assert!(updated["data"]["next_run_at"].as_i64().is_some());

        let (status, _) = app.request("DELETE", &format!("/cron/jobs/{id}"), "").await;
        assert_eq!(status, 200);
        let (status, _) = app
            .request("GET", &format!("/cron/logs/{run_id}"), "")
            .await;
        assert_eq!(status, 404, "关联执行日志应随任务删除");
    }

    #[tokio::test]
    async fn cron_rejects_dangerous_command_and_out_of_scope_workdir() {
        let app = TestApp::new().await;
        let body = json!({
            "name": "bad", "kind": "shell", "schedule": "*/5 * * * *",
            "params": {"command": "rm -rf /"}
        })
        .to_string();
        let (status, res) = app.request("POST", "/cron/jobs", &body).await;
        assert_eq!(status, 403);
        assert_eq!(res["error"]["code"], "cron_dangerous_command");

        let body = json!({
            "name": "bad-dir", "kind": "shell", "schedule": "*/5 * * * *",
            "params": {"command": "echo ok", "workdir": "/etc"}
        })
        .to_string();
        let (status, res) = app.request("POST", "/cron/jobs", &body).await;
        assert_eq!(status, 403);
        assert_eq!(res["error"]["code"], "cron_workdir_not_allowed");
    }

    #[tokio::test]
    async fn retention_only_removes_old_archives_owned_by_the_same_schedule() {
        let app = TestApp::new().await;
        let create = |keep| {
            json!({
                "name": "nightly", "kind": "backup", "schedule": "@daily",
                "params": {"backup_kind": "system", "backup_keep": keep}
            })
            .to_string()
        };
        let (status, body) = app.request("POST", "/cron/jobs", &create(1001)).await;
        assert_eq!(status, 400);
        assert_eq!(body["error"]["code"], "cron_invalid_backup_keep");
        let (_, first) = app.request("POST", "/cron/jobs", &create(1)).await;
        let (_, other) = app.request("POST", "/cron/jobs", &create(0)).await;
        let id = first["data"]["id"].as_i64().unwrap();
        let other_id = other["data"]["id"].as_i64().unwrap();
        assert_ne!(id, other_id);
        // A user can reuse a cron-looking name and note; neither proves ownership.
        let manual = json!({"kind":"system","name":format!("cron-{id}-123"),"note":"计划任务"});
        let (status, saved) = app.request("POST", "/backups", &manual.to_string()).await;
        assert_eq!(status, 200, "{saved}");
        let mut archives = Vec::new();
        for job_id in [id, other_id, other_id, id] {
            let (status, run) = app
                .request("POST", &format!("/cron/jobs/{job_id}/run"), "")
                .await;
            assert_eq!(status, 200, "{run}");
            assert_eq!(run["data"]["status"], "success", "{run}");
            let (_, list) = app.request("GET", "/backups", "").await;
            archives.push(list["data"]["items"][0].clone());
        }
        let (_, list) = app.request("GET", "/backups", "").await;
        let rows = list["data"]["items"].as_array().unwrap();
        // The second schedule has cleanup disabled: both its archives and the manual one survive.
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().any(|row| row["id"] == saved["data"]["id"]));
        for (index, item) in archives.iter().enumerate() {
            let path = app
                .root
                .join("data/backups/center")
                .join(item["filename"].as_str().unwrap());
            assert_eq!(path.exists(), index != 0);
            assert_eq!(rows.iter().any(|row| row["id"] == item["id"]), index != 0);
        }
        assert_eq!(
            app.request("DELETE", &format!("/cron/jobs/{id}"), "")
                .await
                .0,
            200
        );
        let (_, list) = app.request("GET", "/backups", "").await;
        assert_eq!(list["data"]["items"].as_array().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn cron_backup_and_ssl_renew_types() {
        let app = TestApp::new().await;
        let body = json!({
            "name": "daily-backup", "kind": "backup", "schedule": "@daily",
            "params": {"backup_kind": "system"}
        })
        .to_string();
        let (status, created) = app.request("POST", "/cron/jobs", &body).await;
        assert_eq!(status, 200, "{created}");
        let id = created["data"]["id"].as_i64().unwrap();
        let (status, run) = app
            .request("POST", &format!("/cron/jobs/{id}/run"), "")
            .await;
        assert_eq!(status, 200, "{run}");
        assert_eq!(run["data"]["status"], "success");
        assert!(
            run["data"]["stdout"]
                .as_str()
                .unwrap()
                .contains("备份已创建")
        );

        let body = json!({
            "name": "renew-ssl", "kind": "ssl_renew", "schedule": "@weekly",
            "params": {"cert_name": ""}
        })
        .to_string();
        let (status, created) = app.request("POST", "/cron/jobs", &body).await;
        assert_eq!(status, 200, "{created}");
        let id = created["data"]["id"].as_i64().unwrap();
        let (status, run) = app
            .request("POST", &format!("/cron/jobs/{id}/run"), "")
            .await;
        assert_eq!(status, 200, "{run}");
        assert!(
            !run["data"]["stderr"].as_str().unwrap().is_empty()
                || !run["data"]["stdout"].as_str().unwrap().is_empty()
        );
    }
}
