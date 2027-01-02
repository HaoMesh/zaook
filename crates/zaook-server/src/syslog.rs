//! 只读系统日志。journald 的 time 是 Unix 秒，文件日志保留行首时间字符串
//! （无法识别时为空）。级别按名称精确匹配，不包含更严重的其它级别。

use std::{
    collections::{BTreeMap, VecDeque},
    env,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Query, rejection::QueryRejection},
    http::StatusCode,
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    error::AppError,
    files::Directory,
};

const LEVELS: [&str; 8] = [
    "emerg", "alert", "crit", "err", "warning", "notice", "info", "debug",
];
const TAIL_BYTES: u64 = 512 * 1024;
const MAX_JOURNAL_RECORD_BYTES: usize = 64 * 1024;
const MAX_LOG_FILES: usize = 100;

// Keep a bounded prefix and consume the entire record. The caller clears `line`
// after receiving it so a pending read can resume across `select!` calls.
pub(crate) async fn read_log_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    limit: usize,
) -> io::Result<bool> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(!line.is_empty());
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let length = newline.unwrap_or(available.len());
        let keep = length.min(limit.saturating_sub(line.len()));
        line.extend_from_slice(&available[..keep]);
        reader.consume(length + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(true);
        }
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/syslogs/sources", get(sources))
        .route("/syslogs/query", get(query))
}

type Reply<T> = Result<Json<ApiResponse<T>>, AppError>;

struct SyslogPaths {
    dir: PathBuf,
    journalctl: PathBuf,
}

impl SyslogPaths {
    fn from_env() -> Self {
        Self {
            dir: env::var_os("ZAOOK_SYSLOG_DIR")
                .unwrap_or_else(|| "/var/log".into())
                .into(),
            journalctl: env::var_os("ZAOOK_JOURNALCTL_BIN")
                .unwrap_or_else(|| "journalctl".into())
                .into(),
        }
    }
}

fn invalid_file() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "invalid_log_file",
        "请选择日志目录中的普通文件",
    )
}

fn read_error() -> AppError {
    AppError::api(
        StatusCode::BAD_GATEWAY,
        "log_read_failed",
        "无法读取日志文件，请检查读取权限",
    )
}

fn journal_error() -> AppError {
    AppError::api(
        StatusCode::BAD_GATEWAY,
        "journal_failed",
        "无法读取 journald，请检查 journalctl 与访问权限",
    )
}

// 健康检查是同步接口，探测无需收集 stdout/stderr。
fn journal_available(bin: &Path) -> bool {
    let mut attempt = 0;
    let mut child = loop {
        match Command::new(bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => break child,
            Err(e) if e.raw_os_error() == Some(26) && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => return false,
        }
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[derive(Serialize)]
struct JournalStatus {
    available: bool,
}

#[derive(Serialize)]
struct LogFile {
    name: String,
    size: u64,
    modified: i64,
}

#[derive(Serialize)]
struct Sources {
    journald: JournalStatus,
    files: Vec<LogFile>,
    dir: String,
}

// 固定目录句柄；检查和打开均只相对该目录解析一个文件名。
struct LogDir {
    root: PathBuf,
    dir: Directory,
}

impl LogDir {
    fn open(path: &Path) -> io::Result<Self> {
        let root = path.canonicalize()?;
        let dir = Directory::open(&root)?;
        Ok(Self { root, dir })
    }

    fn checked(&self, name: &str) -> Option<(PathBuf, Metadata)> {
        if name.is_empty() || name == "." || name.contains(['/', '\\', '\0']) || name.contains("..")
        {
            return None;
        }
        let path = self.dir.child(name.as_ref());
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || path.canonicalize().ok()?.parent() != Some(self.root.as_path()) {
            return None;
        }
        Some((path, meta))
    }

    fn files(&self) -> io::Result<impl Iterator<Item = (String, PathBuf, Metadata)>> {
        Ok(fs::read_dir(self.dir.path())?.filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let (path, meta) = self.checked(&name)?;
            Some((name, path, meta))
        }))
    }
}

// 即使在检查后被替换，也不能跟随软链、阻塞在 FIFO 或读取设备。
fn open_log(path: &Path) -> Result<(File, u64), AppError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| read_error())?;
    let meta = file.metadata().map_err(|_| read_error())?;
    if !meta.is_file() {
        return Err(invalid_file());
    }
    Ok((file, meta.len()))
}

fn list_files(path: &Path) -> io::Result<(Vec<LogFile>, String)> {
    let dir = LogDir::open(path)?;
    let mut newest = BTreeMap::new();
    for (index, (name, _, meta)) in dir.files()?.enumerate() {
        let modified = meta.mtime();
        newest.insert(
            (modified, meta.mtime_nsec(), index),
            LogFile {
                name,
                size: meta.len(),
                modified,
            },
        );
        if newest.len() > MAX_LOG_FILES {
            newest.pop_first();
        }
    }
    Ok((
        newest.into_values().rev().collect(),
        path.display().to_string(),
    ))
}

fn discover(paths: &SyslogPaths) -> Sources {
    let (files, dir) = list_files(&paths.dir).unwrap_or_default();
    Sources {
        journald: JournalStatus {
            available: journal_available(&paths.journalctl),
        },
        files,
        dir,
    }
}

fn check_health(paths: &SyslogPaths) -> (&'static str, String) {
    if journal_available(&paths.journalctl) {
        return ("healthy", "journald 可用".into());
    }
    if let Ok(dir) = LogDir::open(&paths.dir)
        && let Ok(mut files) = dir.files()
        && files.any(|(_, path, _)| open_log(&path).is_ok())
    {
        return (
            "healthy",
            format!("journald 不可用 · {} 中有可读日志", paths.dir.display()),
        );
    }
    (
        "unavailable",
        "未找到可读日志，请检查 journalctl 和日志目录权限".into(),
    )
}

pub(crate) fn health() -> (&'static str, String) {
    check_health(&SyslogPaths::from_env())
}

async fn sources(_access: FileAccess) -> Reply<Sources> {
    let data = tokio::task::spawn_blocking(|| discover(&SyslogPaths::from_env()))
        .await
        .map_err(|_| read_error())?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Journald,
    File,
}

#[derive(Deserialize)]
struct Params {
    source: Source,
    #[serde(default)]
    name: String,
    level: Option<String>,
    #[serde(default)]
    keyword: String,
    lines: Option<i64>,
    since: Option<i64>,
    until: Option<i64>,
    unit: Option<String>,
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
struct LogLine {
    time: Value,
    level: &'static str,
    unit: String,
    message: String,
    #[serde(default)]
    cursor: String,
}

#[derive(Debug, Serialize)]
struct Logs {
    source: Source,
    available: bool,
    level: &'static str,
    keyword: String,
    lines: VecDeque<LogLine>,
    total: usize,
    truncated: bool,
    since: Option<i64>,
    until: Option<i64>,
    bounded: bool,
    #[serde(default)]
    next_cursor: Option<String>,
    #[serde(default)]
    has_more: bool,
}

struct Filter {
    level: &'static str,
    needle: String,
    limit: usize,
    unit: String,
    since: Option<i64>,
    until: Option<i64>,
    now_secs: i64,
}

impl Filter {
    fn matches(&self, level: &str, message: &str, unit: &str) -> bool {
        if self.level != "all" && self.level != level {
            return false;
        }
        let unit = if self.unit.is_empty() && self.needle.is_empty() {
            String::new()
        } else {
            unit.to_lowercase()
        };
        (self.unit.is_empty() || unit == self.unit)
            && (self.needle.is_empty()
                || unit.contains(&self.needle)
                || message.to_lowercase().contains(&self.needle))
    }

    fn matches_file_time(&self, line: &str) -> bool {
        if self.since.is_none() && self.until.is_none() {
            return true;
        }
        let Some(ts) = file_timestamp(line, self.now_secs) else {
            return false;
        };
        self.since.is_none_or(|since| ts >= since) && self.until.is_none_or(|until| ts <= until)
    }
}

fn days_from_civil(y: i64, m: u64, d: u64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let shifted = if m > 2 { m - 3 } else { m + 9 };
    let doy = ((153 * shifted + 2) / 5 + d) as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_year(secs: i64) -> i64 {
    let z = secs.div_euclid(86_400) + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    yoe + era * 400
        + if doe >= 365 * yoe + yoe / 4 - yoe / 100 {
            1
        } else {
            0
        }
}

fn hms_seconds(h: &str, m: &str, s: &str) -> Option<i64> {
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.parse().ok()?;
    let s: i64 = s.parse().ok()?;
    if h < 24 && m < 60 && s <= 60 {
        Some(h * 3600 + m * 60 + s)
    } else {
        None
    }
}

fn parse_iso_timestamp(text: &str) -> Option<i64> {
    let head = text.get(..19)?;
    let year: i64 = head.get(..4)?.parse().ok()?;
    let month: u64 = head.get(5..7)?.parse().ok()?;
    let day: u64 = head.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let secs = hms_seconds(&head[11..13], &head[14..16], &head[17..19])?;
    let mut epoch = days_from_civil(year, month, day) * 86_400 + secs;
    let zone = text[19..].trim_start_matches(['.', ',']);
    if zone.starts_with(|c: char| c.is_ascii_digit()) {
        let digits: String = zone.chars().take_while(|c| c.is_ascii_digit()).collect();
        let _ = digits.parse::<u64>();
    }
    if let Some(rest) = zone.strip_prefix('Z') {
        let _ = rest;
    } else if let Some(sign) = zone.strip_prefix('+').or_else(|| zone.strip_prefix('-')) {
        let mut chars = sign.chars();
        let hh: i64 = chars.by_ref().take(2).collect::<String>().parse().ok()?;
        if chars.next() != Some(':') {
            return None;
        }
        let mm: i64 = chars.take(2).collect::<String>().parse().ok()?;
        let offset = hh * 3600 + mm * 60;
        epoch -= if zone.starts_with('+') {
            offset
        } else {
            -offset
        };
    }
    Some(epoch)
}

fn file_timestamp(line: &str, now_secs: i64) -> Option<i64> {
    let text = file_time(line);
    if text.is_empty() {
        return None;
    }
    if text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return parse_iso_timestamp(text);
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.iter().position(|m| *m == &text[..3])? as u64 + 1;
    let day: u64 = text[4..6].trim_start().parse().ok()?;
    let secs = hms_seconds(&text[7..9], &text[10..12], &text[13..15])?;
    Some(days_from_civil(civil_year(now_secs), month, day) * 86_400 + secs)
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

// journalctl 将非 UTF-8 的 MESSAGE 编码为字节数组。
fn message_text(value: Value) -> String {
    match value {
        Value::String(s) => s,
        Value::Null => String::new(),
        Value::Array(values) => {
            let bytes: Option<Vec<_>> = values
                .iter()
                .map(|n| u8::try_from(n.as_u64()?).ok())
                .collect();
            match bytes {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => Value::Array(values).to_string(),
            }
        }
        _ => value.to_string(),
    }
}

#[derive(Deserialize)]
struct JournalEntry {
    #[serde(rename = "PRIORITY", default)]
    priority: Value,
    #[serde(rename = "__REALTIME_TIMESTAMP", default)]
    timestamp: Value,
    #[serde(rename = "_SYSTEMD_UNIT", default)]
    unit: Value,
    #[serde(rename = "MESSAGE", default)]
    message: Value,
    #[serde(rename = "__CURSOR", default)]
    cursor: Value,
}

fn parse_journal(raw: &[u8]) -> Option<LogLine> {
    let entry: JournalEntry = serde_json::from_slice(raw).ok()?;
    let level = number(&entry.priority)
        .and_then(|n| LEVELS.get(n as usize))
        .copied()
        .unwrap_or("info");
    let time = number(&entry.timestamp)
        .map(|us| Value::from(us / 1_000_000))
        .unwrap_or_else(|| Value::from(""));
    Some(LogLine {
        time,
        level,
        unit: message_text(entry.unit),
        message: message_text(entry.message),
        cursor: message_text(entry.cursor),
    })
}

#[derive(Default)]
struct Matches {
    lines: VecDeque<LogLine>,
    total: usize,
    next_cursor: Option<String>,
}

fn valid_cursor(cursor: &str) -> bool {
    !cursor.is_empty()
        && cursor.len() <= 512
        && cursor
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b';' | b'=' | b'-' | b'_' | b'#'))
}

async fn journal_logs(
    bin: &Path,
    filter: &Filter,
    cursor: Option<&str>,
) -> Result<Matches, AppError> {
    let fetch = (filter.limit * 5).min(2000);
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args([
        "-o",
        "json",
        "--no-pager",
        "--reverse",
        "-n",
        &fetch.to_string(),
    ]);
    if let Some(cursor) = cursor {
        cmd.args(["--cursor", cursor]);
    }
    if let Some(since) = filter.since {
        cmd.args(["--since", &format!("@{since}")]);
    }
    if let Some(until) = filter.until {
        cmd.args(["--until", &format!("@{until}")]);
    }
    if !filter.unit.is_empty() {
        cmd.args(["-u", &filter.unit]);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| journal_error())?;
    let mut reader = BufReader::new(child.stdout.take().ok_or_else(journal_error)?);
    let mut matches = Matches::default();
    let mut raw = Vec::new();
    let mut scanned = 0usize;
    let mut last_cursor = String::new();
    // 从最新向更早逐行扫描（受 -n 上限约束）；游标绑定真实日志条目，追加写入不会产生重复或跳行。
    while read_log_line(&mut reader, &mut raw, MAX_JOURNAL_RECORD_BYTES + 1)
        .await
        .map_err(|_| journal_error())?
    {
        scanned += 1;
        let line = (raw.len() <= MAX_JOURNAL_RECORD_BYTES)
            .then(|| parse_journal(&raw))
            .flatten();
        raw.clear();
        if let Some(line) = line {
            if cursor == Some(line.cursor.as_str()) {
                continue;
            }
            if valid_cursor(&line.cursor) {
                last_cursor.clone_from(&line.cursor);
            }
            if filter.matches(line.level, &line.message, &line.unit) {
                matches.total += 1;
                if matches.lines.len() < filter.limit {
                    matches.lines.push_back(line);
                }
            }
        }
    }
    if !child.wait().await.map_err(|_| journal_error())?.success() {
        return Err(journal_error());
    }
    // journalctl --reverse 输出新→旧；页面按旧→新展示。
    matches.lines.make_contiguous().reverse();
    matches.next_cursor = if matches.total > filter.limit {
        matches.lines.front().and_then(|line| {
            valid_cursor(&line.cursor).then(|| line.cursor.clone())
        })
    } else if scanned >= fetch {
        (!last_cursor.is_empty()).then_some(last_cursor)
    } else {
        None
    };
    Ok(matches)
}

fn file_level(lower: &str) -> &'static str {
    if ["err", "failed", "fatal", "panic", "emerg"]
        .iter()
        .any(|word| lower.contains(word))
    {
        "err"
    } else if lower.contains("warn") {
        "warning"
    } else {
        "info"
    }
}

fn clock(s: &str) -> bool {
    // 调用方已确认长度及 ASCII 边界。
    &s[2..3] == ":"
        && &s[5..6] == ":"
        && s[..2].parse::<u8>().is_ok_and(|n| n < 24)
        && s[3..5].parse::<u8>().is_ok_and(|n| n < 60)
        && s[6..].parse::<u8>().is_ok_and(|n| n <= 60)
}

fn file_time(line: &str) -> &str {
    if let Some(prefix) = line.get(..15)
        && prefix.is_ascii()
        && matches!(
            &prefix[..3],
            "Jan"
                | "Feb"
                | "Mar"
                | "Apr"
                | "May"
                | "Jun"
                | "Jul"
                | "Aug"
                | "Sep"
                | "Oct"
                | "Nov"
                | "Dec"
        )
        && &prefix[3..4] == " "
        && &prefix[6..7] == " "
        && prefix[4..6]
            .trim_start()
            .parse::<u8>()
            .is_ok_and(|d| (1..=31).contains(&d))
        && clock(&prefix[7..])
    {
        return prefix;
    }
    if let Some(prefix) = line.get(..19)
        && prefix.is_ascii()
        && &prefix[4..5] == "-"
        && &prefix[7..8] == "-"
        && prefix[..4].bytes().all(|b| b.is_ascii_digit())
        && prefix[5..7]
            .parse::<u8>()
            .is_ok_and(|m| (1..=12).contains(&m))
        && prefix[8..10]
            .parse::<u8>()
            .is_ok_and(|d| (1..=31).contains(&d))
        && matches!(&prefix[10..11], "T" | " ")
        && clock(&prefix[11..])
    {
        let extra = line[19..]
            .bytes()
            .take_while(|&b| {
                b.is_ascii_digit() || matches!(b, b'.' | b',' | b'Z' | b'+' | b'-' | b':')
            })
            .count();
        return &line[..19 + extra];
    }
    ""
}

fn file_logs(
    dir: &Path,
    name: &str,
    filter: &Filter,
    cursor: Option<u64>,
) -> Result<Matches, AppError> {
    let dir = LogDir::open(dir).map_err(|_| invalid_file())?;
    let (path, _) = dir.checked(name).ok_or_else(invalid_file)?;
    let (mut file, len) = open_log(&path)?;
    let end = cursor.unwrap_or(len).min(len);
    let start = end.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start.saturating_sub(1)))
        .map_err(|_| read_error())?;
    let partial_start = if start > 0 {
        let mut previous = [0];
        file.read_exact(&mut previous).map_err(|_| read_error())?;
        previous[0] != b'\n'
    } else {
        false
    };
    let mut bytes = vec![0; (end - start) as usize];
    file.read_exact(&mut bytes).map_err(|_| read_error())?;

    let mut matches = Matches::default();
    let mut offset = end;
    let mut oldest_line = None;
    let mut oldest_match = None;
    // 游标始终按原始字节计算，无效 UTF-8 只影响展示文本。
    for piece in bytes.split_inclusive(|&byte| byte == b'\n').rev() {
        offset -= piece.len() as u64;
        if offset == start && partial_start {
            break;
        }
        oldest_line = Some(offset);
        let text = String::from_utf8_lossy(piece);
        let line = text.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let lower = line.to_lowercase();
        let level = file_level(&lower);
        if (filter.level != "all" && filter.level != level)
            || !lower.contains(&filter.needle)
            || !filter.matches_file_time(line)
        {
            continue;
        }
        matches.total += 1;
        if matches.lines.len() < filter.limit {
            oldest_match = Some(offset);
            matches.lines.push_front(LogLine {
                time: Value::from(file_time(line)),
                level,
                unit: String::new(),
                message: line.to_owned(),
                cursor: offset.to_string(),
            });
        }
    }
    let next_offset = if matches.total > filter.limit {
        oldest_match
    } else if start > 0 {
        oldest_line
    } else {
        None
    };
    matches.next_cursor = next_offset
        .filter(|&offset| offset > 0 && offset < end)
        .map(|offset| offset.to_string());
    Ok(matches)
}

async fn run_query(paths: SyslogPaths, params: Params) -> Result<Logs, AppError> {
    let level = match params.level.as_deref() {
        None | Some("all") => "all",
        Some(level) => LEVELS
            .into_iter()
            .find(|&name| name == level)
            .ok_or_else(|| {
                AppError::api(
                    StatusCode::BAD_REQUEST,
                    "invalid_log_level",
                    "无效的日志级别",
                )
            })?,
    };
    let limit = params.lines.unwrap_or(200).clamp(1, 500) as usize;
    let keyword: String = params
        .keyword
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    let (since, until) = match (params.since, params.until) {
        (Some(s), Some(u)) if s > u => {
            return Err(AppError::Validation(
                "日志时间范围无效：开始时间不能晚于结束时间".into(),
            ));
        }
        (s, u) => (s, u),
    };
    let unit: String = params
        .unit
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | ':' | '-' | '_'))
        .take(128)
        .collect();
    let now_secs = crate::auth::now_unix();
    let filter = Filter {
        level,
        needle: keyword.to_lowercase(),
        limit,
        unit: unit.to_lowercase(),
        since,
        until,
        now_secs,
    };
    let bounded = since.is_some() || until.is_some();
    let cursor = params
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    if let Some(cursor) = cursor
        && !valid_cursor(cursor)
    {
        return Err(AppError::Validation("日志分页游标无效".into()));
    }
    let file_cursor = match params.source {
        Source::Journald => None,
        Source::File => match cursor {
            None => None,
            Some(raw) => Some(
                raw.parse::<u64>()
                    .map_err(|_| AppError::Validation("日志分页游标无效".into()))?,
            ),
        },
    };
    let matches = match params.source {
        Source::Journald => tokio::time::timeout(
            Duration::from_secs(10),
            journal_logs(&paths.journalctl, &filter, cursor),
        )
        .await
        .map_err(|_| journal_error())??,
        Source::File => tokio::task::spawn_blocking(move || {
            file_logs(&paths.dir, &params.name, &filter, file_cursor)
        })
        .await
        .map_err(|_| read_error())??,
    };
    let has_more = matches.next_cursor.is_some();
    Ok(Logs {
        source: params.source,
        available: true,
        level,
        keyword,
        lines: matches.lines,
        total: matches.total,
        truncated: matches.total > limit,
        since,
        until,
        bounded,
        next_cursor: matches.next_cursor,
        has_more,
    })
}

async fn query(_access: FileAccess, params: Result<Query<Params>, QueryRejection>) -> Reply<Logs> {
    let Query(params) = params.map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_log_query",
            "日志来源或查询参数无效",
        )
    })?;
    let data = run_query(SyslogPaths::from_env(), params).await?;
    Ok(Json(ApiResponse { data }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{PermissionsExt, symlink},
        time::UNIX_EPOCH,
    };

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let root = env::temp_dir().join(format!("zaook-syslog-{}", crate::auth::random_hex(8)));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("logs")).unwrap();
            Self(root)
        }

        fn paths(&self) -> SyslogPaths {
            SyslogPaths {
                dir: self.0.join("logs"),
                journalctl: self.0.join("journalctl"),
            }
        }

        fn script(&self, body: &str) {
            let bin = self.paths().journalctl;
            fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(bin, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn params(query: &str) -> Params {
        Query::try_from_uri(&format!("/syslogs/query?{query}").parse().unwrap())
            .unwrap()
            .0
    }

    #[test]
    fn syslog_time_bounds_parse_iso_and_syslog_prefixes() {
        let iso = 1_767_268_800;
        assert_eq!(parse_iso_timestamp("2026-01-01T12:00:00Z"), Some(iso));
        assert_eq!(parse_iso_timestamp("2026-01-01T12:00:00"), Some(iso));
        assert_eq!(parse_iso_timestamp("bad"), None);
        let line = "Jan 01 12:00:00 host app: started";
        assert_eq!(file_timestamp(line, iso), Some(iso));
        let filter = Filter {
            level: "all",
            needle: String::new(),
            limit: 10,
            unit: String::new(),
            since: Some(iso - 10),
            until: Some(iso + 10),
            now_secs: iso,
        };
        assert!(filter.matches_file_time(line));
        assert!(!filter.matches_file_time("no timestamp here"));
    }

    #[tokio::test]
    async fn file_cursor_paging_keeps_order_without_duplicates_when_logs_append() {
        use std::io::Write;
        let tmp = Temp::new();
        let log = tmp.paths().dir.join("app.log");
        let mut content = String::new();
        for i in 1..=8 {
            content.push_str(&format!("2026-01-01T00:00:0{i}Z app line-{i}\n"));
        }
        fs::write(&log, &content).unwrap();
        let first = run_query(
            tmp.paths(),
            Params {
                source: Source::File,
                name: "app.log".into(),
                level: None,
                keyword: String::new(),
                lines: Some(3),
                since: None,
                until: None,
                unit: None,
                cursor: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(first.lines.len(), 3);
        assert_eq!(first.lines[0].message, "2026-01-01T00:00:06Z app line-6");
        assert_eq!(first.lines[2].message, "2026-01-01T00:00:08Z app line-8");
        let cursor = first.next_cursor.clone().expect("older lines exist");
        fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"2026-01-01T00:00:09Z app line-9\n")
            .unwrap();
        let older = run_query(
            tmp.paths(),
            Params {
                source: Source::File,
                name: "app.log".into(),
                level: None,
                keyword: String::new(),
                lines: Some(3),
                since: None,
                until: None,
                unit: None,
                cursor: Some(cursor),
            },
        )
        .await
        .unwrap();
        assert_eq!(older.lines.len(), 3);
        assert_eq!(older.lines[0].message, "2026-01-01T00:00:03Z app line-3");
        assert_eq!(older.lines[2].message, "2026-01-01T00:00:05Z app line-5");
        assert!(older.next_cursor.is_some());
    }

    #[tokio::test]
    async fn file_cursor_counts_invalid_utf8_as_original_bytes() {
        let tmp = Temp::new();
        fs::write(tmp.paths().dir.join("sample"), b"first\xff\nsecond\n").unwrap();
        let first = run_query(tmp.paths(), params("source=file&name=sample&lines=1"))
            .await
            .unwrap();
        assert_eq!(first.next_cursor.as_deref(), Some("7"));
        let mut p = params("source=file&name=sample&lines=1");
        p.cursor = first.next_cursor;
        let older = run_query(tmp.paths(), p).await.unwrap();
        assert_eq!(older.lines.len(), 1);
        assert_eq!(older.lines[0].message, "first�");
    }

    #[tokio::test]
    async fn bounded_line_read_consumes_oversized_records() {
        let mut reader = BufReader::with_capacity(2, &b"abcdef\n\nxyz"[..]);
        let mut line = Vec::new();
        assert!(read_log_line(&mut reader, &mut line, 3).await.unwrap());
        assert_eq!(line.as_slice(), b"abc");
        line.clear();
        assert!(read_log_line(&mut reader, &mut line, 3).await.unwrap());
        assert!(line.is_empty());
        assert!(read_log_line(&mut reader, &mut line, 3).await.unwrap());
        assert_eq!(line.as_slice(), b"xyz");
        line.clear();
        assert!(!read_log_line(&mut reader, &mut line, 3).await.unwrap());
    }

    #[test]
    fn sources_only_list_newest_regular_files_and_handle_missing_directory() {
        let tmp = Temp::new();
        let paths = tmp.paths();
        let dir = &paths.dir;
        for n in 0..102 {
            let path = dir.join(format!("test-{n}"));
            fs::write(&path, "日志").unwrap();
            File::open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(n))
                .unwrap();
        }
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/child"), "hidden").unwrap();
        symlink("test-101", dir.join("link")).unwrap();
        let sources = discover(&paths);
        assert!(!sources.journald.available);
        assert_eq!(sources.dir, dir.to_str().unwrap());
        assert_eq!(sources.files.len(), 100);
        for (i, file) in sources.files.iter().enumerate() {
            assert_eq!(file.name, format!("test-{}", 101 - i));
            assert_eq!(file.size, 6);
            assert_eq!(file.modified, 101 - i as i64);
        }
        assert_eq!(check_health(&paths).0, "healthy");
        fs::rename(dir, tmp.0.join("moved")).unwrap();
        let missing = discover(&paths);
        assert!(missing.dir.is_empty() && missing.files.is_empty());
        assert_eq!(check_health(&paths).0, "unavailable");
    }

    #[tokio::test]
    async fn rejects_traversal_symlinks_subdirectories_and_missing_names() {
        let tmp = Temp::new();
        let dir = tmp.paths().dir;
        fs::write(tmp.0.join("private"), "secret").unwrap();
        fs::write(dir.join("system"), "safe").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        symlink("../private", dir.join("outside")).unwrap();
        symlink("system", dir.join("inside")).unwrap();
        for name in [
            "",
            ".",
            "..",
            "../private",
            "/etc/passwd",
            "sub",
            "sub/x",
            "a\\b",
            "a..b",
            "outside",
            "inside",
            "missing",
            "bad\0name",
        ] {
            let mut p = params("source=file");
            p.name = name.into();
            let err = run_query(tmp.paths(), p).await.unwrap_err();
            assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{name}");
            assert!(!err.to_string().contains("private"));
        }
        let files = discover(&tmp.paths()).files;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "system");
        // 校验后被替换为软链时，打开仍不能跟随链接。
        let pinned = LogDir::open(&dir).unwrap();
        let (path, _) = pinned.checked("system").unwrap();
        fs::remove_file(dir.join("system")).unwrap();
        symlink("../private", dir.join("system")).unwrap();
        assert_eq!(
            open_log(&path).unwrap_err().status(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(check_health(&tmp.paths()).0, "unavailable");
    }

    #[tokio::test]
    async fn validates_source_level_and_bounds_keyword_and_lines() {
        let tmp = Temp::new();
        for query in ["source=other", "level=info", "source=file&lines=bad"] {
            assert!(Query::<Params>::try_from_uri(&format!("/?{query}").parse().unwrap()).is_err());
        }
        let err = run_query(tmp.paths(), params("source=journald&level=warn"))
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        let keyword = "中".repeat(128);
        fs::write(
            tmp.paths().dir.join("sample"),
            format!("{keyword}\n").repeat(503),
        )
        .unwrap();
        for (limit, expected) in [
            ("", 200),
            ("&lines=0", 1),
            ("&lines=-7", 1),
            ("&lines=900", 500),
        ] {
            let mut p = params(&format!("source=file&name=sample{limit}"));
            p.keyword = format!("\r\n{keyword}\u{7f}尾");
            let data = run_query(tmp.paths(), p).await.unwrap();
            assert_eq!(data.keyword, keyword);
            assert_eq!(data.total, 503);
            assert!(data.truncated);
            assert_eq!(data.lines.len(), expected);
        }
    }

    #[test]
    fn journal_parses_priorities_microseconds_units_and_lossy_messages() {
        for (priority, expected) in [
            "emerg", "alert", "crit", "err", "warning", "notice", "info", "debug",
        ]
        .iter()
        .enumerate()
        {
            let raw = format!(
                r#"{{"PRIORITY":"{priority}","__REALTIME_TIMESTAMP":"1700000000123456","_SYSTEMD_UNIT":"a.service","MESSAGE":"ok"}}"#
            );
            let line = parse_journal(raw.as_bytes()).unwrap();
            assert_eq!(line.level, *expected);
            assert_eq!(line.time, 1_700_000_000);
            assert_eq!(line.unit, "a.service");
            assert_eq!(line.message, "ok");
        }
        let binary = parse_journal(br#"{"PRIORITY":3,"MESSAGE":[65,255,66]}"#).unwrap();
        assert_eq!(binary.level, "err");
        assert_eq!(binary.unit, "");
        assert_eq!(binary.message, "A�B");
        assert_eq!(parse_journal(br#"{"MESSAGE":42}"#).unwrap().message, "42");
        assert!(parse_journal(b"not json").is_none());
    }

    #[tokio::test]
    async fn fake_journal_uses_fixed_arguments_and_filters_before_taking_tail() {
        let tmp = Temp::new();
        tmp.script(
            r#"
if [ "$*" = "--version" ]; then echo systemd; exit 0; fi
[ "$#" = 6 ] && [ "$*" = "-o json --no-pager --reverse -n 10" ] || exit 42
cat <<'END'
{"PRIORITY":3,"MESSAGE":"last match"}
{"PRIORITY":3,"_SYSTEMD_UNIT":"Match.service","MESSAGE":"first"}
{"PRIORITY":3,"MESSAGE":"ignored"}
{"PRIORITY":2,"MESSAGE":"match critical"}
garbage
{"PRIORITY":3,"MESSAGE":"MATCH old"}
END"#,
        );
        assert!(discover(&tmp.paths()).journald.available);
        assert_eq!(check_health(&tmp.paths()).0, "healthy");
        let data = run_query(
            tmp.paths(),
            params("source=journald&level=err&keyword=mAtCh&lines=2"),
        )
        .await
        .unwrap();
        assert_eq!(data.total, 3);
        assert!(data.truncated);
        assert_eq!(data.lines[0].message, "first");
        assert_eq!(data.lines[1].message, "last match");
    }

    #[tokio::test]
    async fn empty_journal_is_available_and_fetch_is_capped() {
        let tmp = Temp::new();
        tmp.script(r#"[ "$*" = "-o json --no-pager --reverse -n 2000" ]"#);
        let data = run_query(tmp.paths(), params("source=journald&lines=500"))
            .await
            .unwrap();
        assert!(data.available && data.lines.is_empty() && !data.truncated);
        assert_eq!(data.total, 0);
    }

    #[tokio::test]
    async fn journal_failure_does_not_leak_stderr_or_partial_results() {
        let tmp = Temp::new();
        let missing = run_query(tmp.paths(), params("source=journald"))
            .await
            .unwrap_err();
        assert_eq!(missing.status(), StatusCode::BAD_GATEWAY);
        tmp.script(r#"echo '{"MESSAGE":"partial"}'; echo 'private-value' >&2; exit 1"#);
        assert!(!discover(&tmp.paths()).journald.available);
        let err = run_query(tmp.paths(), params("source=journald"))
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_GATEWAY);
        for secret in ["partial", "private-value", tmp.0.to_str().unwrap()] {
            assert!(!err.to_string().contains(secret));
        }
    }

    #[test]
    fn file_timestamps_and_severity_are_best_effort() {
        for ts in [
            "Dec 29 07:55:01",
            "Jan  1 00:00:00",
            "2026-12-29T07:55:01.123+08:00",
            "2026-12-29 07:55:01",
            "2026-12-29T07:55:01Z",
        ] {
            assert_eq!(file_time(&format!("{ts} host example")), ts);
        }
        for raw in [
            "",
            "无时间戳的系统日志行",
            "May 32 12:12:12",
            "2026-99-11T07:00:00",
            "Jan  1 25:01:01",
        ] {
            assert_eq!(file_time(raw), "");
        }
        for word in ["error", "err", "failed", "fatal", "panic", "emerg"] {
            assert_eq!(file_level(word), "err");
        }
        assert_eq!(file_level("warning"), "warning");
        assert_eq!(file_level("normal"), "info");
    }

    #[tokio::test]
    async fn file_tail_discards_partial_prefix_and_matches_whole_lines() {
        let tmp = Temp::new();
        let mut content = "x".repeat(TAIL_BYTES as usize);
        content.push_str(" ERR host\nDec 29 07:55:01 HOST Error old\r\nhost WARN\nhost FaILeD\nother fatal\nhost Panic");
        fs::write(tmp.paths().dir.join("app log"), content).unwrap();
        let data = run_query(
            tmp.paths(),
            params("source=file&name=app+log&level=err&keyword=Host&lines=2"),
        )
        .await
        .unwrap();
        assert_eq!(data.total, 3);
        assert!(data.truncated);
        assert_eq!(data.lines[0].message, "host FaILeD");
        assert_eq!(data.lines[1].message, "host Panic");
        let data = run_query(tmp.paths(), params("source=file&name=app+log&keyword=DEC"))
            .await
            .unwrap();
        assert_eq!(data.total, 1);
        assert!(!data.truncated);
        assert_eq!(data.lines[0].time, "Dec 29 07:55:01");
        assert_eq!(data.lines[0].message, "Dec 29 07:55:01 HOST Error old");
        let data = run_query(
            tmp.paths(),
            params("source=file&name=app+log&level=warning"),
        )
        .await
        .unwrap();
        assert_eq!(data.total, 1);
        assert_eq!(data.lines[0].message, "host WARN");
    }
}
