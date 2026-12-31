//! 独立的防火墙模块。系统是唯一数据源，与网络页共用规则解析器和写锁。
//! UFW 的 id 是当前规则编号（每次删除后可能变化）。firewalld 的 id 是
//! port:80/tcp、service:http 或 rich:<完整规则>，作为单个 URL 路径段编码，
//! 删除时与当前默认区域逐字比对，不能将请求中的任意文本直接作为命令参数。

mod nft;

use std::{
    collections::HashSet,
    env,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    api::{ApiResponse, AppState, FileAccess, json_body},
    audit::sanitize_text,
    error::AppError,
    network::{
        FIREWALL_WRITE_LOCK, FirewallRule, parse_firewalld, parse_ufw, valid_ports, valid_source,
    },
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/firewalls", get(list))
        .route("/firewalls/rules", post(add))
        .route("/firewalls/rules/bulk", post(bulk))
        .route("/firewalls/rules/{id}", delete(remove))
        .route("/firewalls/toggle", post(toggle))
        .route("/firewalls/reload", post(reload))
}

type Reply = Result<Json<ApiResponse<Status>>, AppError>;

#[derive(Debug, Serialize)]
pub(crate) struct Rule {
    pub(crate) id: String,
    pub(crate) action: String,
    pub(crate) protocol: String,
    pub(crate) port: String,
    pub(crate) source: String,
    pub(crate) comment: String,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Backend {
    Ufw,
    Firewalld,
    Nftables,
    #[default]
    None,
}

impl Backend {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Backend::Ufw => "ufw",
            Backend::Firewalld => "firewalld",
            Backend::Nftables => "nftables",
            Backend::None => "none",
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct Status {
    pub(crate) backend: Backend,
    pub(crate) available: bool,
    pub(crate) active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_incoming: Option<String>,
    pub(crate) rules: Vec<Rule>,
}

pub(crate) async fn status_snapshot() -> Status {
    Bins::from_env().status().await
}

fn ufw_status(output: &str) -> Option<Status> {
    let (active, rules) = parse_ufw("", output)?;
    let default_incoming = output.lines().find_map(|line| {
        let policy = line.trim().strip_prefix("Default:")?.trim();
        policy
            .split_once(" (incoming)")
            .map(|(value, _)| value.to_owned())
    });
    let rules = rules
        .into_iter()
        .map(|rule| {
            let (body, comment) = rule.raw.split_once('#').unwrap_or((&rule.raw, ""));
            let mut source = rule.source.unwrap_or_default();
            if source == "Anywhere" && body.trim_end().ends_with("(v6)") {
                source.push_str(" (v6)");
            }
            Rule {
                id: rule.id,
                action: rule.action.to_ascii_lowercase(),
                protocol: rule.protocol.unwrap_or_default(),
                port: rule
                    .port
                    .filter(|p| valid_ports(p, ':'))
                    .unwrap_or_default(),
                source,
                comment: comment.trim().into(),
            }
        })
        .collect();
    Some(Status {
        backend: Backend::Ufw,
        available: true,
        active,
        default_incoming,
        rules,
    })
}

fn firewalld_rule(rule: FirewallRule) -> Option<Rule> {
    // sources 是区域绑定而不是放行规则；不能把解除区域绑定当作删除规则。
    if rule.id.starts_with("source:") {
        return None;
    }
    Some(Rule {
        port: rule
            .port
            .unwrap_or_else(|| rule.id.strip_prefix("service:").unwrap_or_default().into()),
        id: rule.id,
        action: rule.action,
        protocol: rule.protocol.unwrap_or_default(),
        source: rule.source.unwrap_or_default(),
        comment: String::new(),
    })
}

fn firewalld_status(output: &str) -> Option<Status> {
    if !output.lines().any(|line| {
        matches!(
            line.trim().split_once(':'),
            Some(("ports" | "services" | "rich rules", _))
        )
    }) {
        return None;
    }
    Some(Status {
        backend: Backend::Firewalld,
        available: true,
        active: true,
        rules: parse_firewalld(output)
            .into_iter()
            .filter_map(firewalld_rule)
            .collect(),
        ..Status::default()
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleInput {
    pub(crate) action: String,
    protocol: String,
    pub(crate) port: String,
    #[serde(default)]
    pub(crate) source: String,
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toggle {
    enabled: bool,
}

const MAX_BULK_LINES: usize = 200;
const MAX_BULK_LINE_BYTES: usize = 512;
const MAX_BULK_RAW_CHARS: usize = 160;
const SHELL_META: &[char] = &[
    '$', '`', ';', '|', '&', '\\', '<', '>', '(', ')', '{', '}', '"', '\'', '!',
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BulkInput {
    #[serde(default)]
    lines: Vec<String>,
    #[serde(default = "default_dry_run")]
    dry_run: bool,
}

fn default_dry_run() -> bool {
    true
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub(crate) struct BulkRule {
    pub(crate) line: usize,
    pub(crate) action: String,
    pub(crate) protocol: String,
    pub(crate) port: String,
    pub(crate) source: String,
    pub(crate) comment: String,
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub(crate) struct BulkReject {
    pub(crate) line: usize,
    pub(crate) raw: String,
    pub(crate) reason: String,
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub(crate) struct BulkFailure {
    pub(crate) line: usize,
    pub(crate) reason: String,
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub(crate) struct BulkResult {
    pub(crate) dry_run: bool,
    pub(crate) accepted: Vec<BulkRule>,
    pub(crate) rejected: Vec<BulkReject>,
    pub(crate) skipped_duplicates: usize,
    pub(crate) applied: usize,
    pub(crate) failed: Vec<BulkFailure>,
}

struct ParsedBulkRule {
    line: usize,
    input: RuleInput,
}

impl ParsedBulkRule {
    fn output(&self) -> BulkRule {
        BulkRule {
            line: self.line,
            action: self.input.action.clone(),
            protocol: self.input.protocol.clone(),
            port: self.input.port.clone(),
            source: self.input.source.clone(),
            comment: self.input.comment.clone(),
        }
    }
}

fn bulk_raw(raw: &str) -> String {
    sanitize_text(raw)
        .chars()
        .take(MAX_BULK_RAW_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn bulk_reason(err: &AppError) -> String {
    format!("{}: {}", err.code(), err.public_message())
}

fn normalize_bulk_port(port: &str) -> String {
    if !port.contains(':')
        && let Some((start, end)) = port.split_once('-')
        && !start.is_empty()
        && !end.is_empty()
        && start.bytes().all(|b| b.is_ascii_digit())
        && end.bytes().all(|b| b.is_ascii_digit())
    {
        return format!("{start}:{end}");
    }
    port.to_owned()
}

fn parse_bulk_line(line: usize, raw: &str) -> Option<Result<ParsedBulkRule, BulkReject>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let reject = |reason: String| {
        Some(Err(BulkReject {
            line,
            raw: bulk_raw(raw),
            reason,
        }))
    };
    if raw.len() > MAX_BULK_LINE_BYTES {
        return reject(format!(
            "line_too_long: 单行不能超过 {MAX_BULK_LINE_BYTES} 字节"
        ));
    }
    if raw.chars().any(char::is_control) || raw.chars().any(|c| SHELL_META.contains(&c)) {
        return reject("shell_meta: 禁止包含控制字符或 shell 元字符".into());
    }
    let (spec, comment) = trimmed.split_once('#').unwrap_or((trimmed, ""));
    let spec = spec.trim();
    let comment = comment.trim();
    let tokens: Vec<&str> = spec.split_whitespace().collect();
    if !(3..=4).contains(&tokens.len()) {
        return reject(
            "invalid_line: 每行格式应为 <action> <protocol> <port> [source] [# comment]".into(),
        );
    }
    let mut source = tokens.get(3).copied().unwrap_or_default();
    if source.eq_ignore_ascii_case("any") || source == "*" {
        source = "";
    }
    let candidate = RuleInput {
        action: tokens[0].to_owned(),
        protocol: tokens[1].to_owned(),
        port: normalize_bulk_port(tokens[2]),
        source: source.to_owned(),
        comment: comment.to_owned(),
    };
    let input = match candidate.validate() {
        Ok(input) => input,
        Err(err) => return reject(bulk_reason(&err)),
    };
    if let Err(err) = crate::security::guard_deny_rule(&input) {
        return reject(bulk_reason(&err));
    }
    Some(Ok(ParsedBulkRule { line, input }))
}

fn parse_bulk_lines(lines: &[String]) -> (Vec<ParsedBulkRule>, Vec<BulkReject>) {
    let mut parsed = Vec::new();
    let mut rejected = Vec::new();
    for (idx, raw) in lines.iter().enumerate() {
        match parse_bulk_line(idx + 1, raw) {
            Some(Ok(rule)) => parsed.push(rule),
            Some(Err(err)) => rejected.push(err),
            None => {}
        }
    }
    (parsed, rejected)
}

fn bulk_key(
    action: &str,
    protocol: &str,
    port: &str,
    source: &str,
) -> (String, String, String, String) {
    let action = match action.trim().to_ascii_lowercase().as_str() {
        "accept" => "allow".to_owned(),
        "drop" => "deny".to_owned(),
        other => other.to_owned(),
    };
    let protocol = protocol.trim().to_ascii_lowercase();
    let port = normalize_bulk_port(port.trim());
    let source = source.trim();
    let source = if source.is_empty()
        || source.eq_ignore_ascii_case("any")
        || source.eq_ignore_ascii_case("anywhere")
        || source.eq_ignore_ascii_case("anywhere (v6)")
        || source == "*"
    {
        String::new()
    } else {
        source
            .strip_suffix(" (v6)")
            .unwrap_or(source)
            .trim()
            .to_ascii_lowercase()
    };
    (action, protocol, port, source)
}

fn dedupe_bulk(parsed: Vec<ParsedBulkRule>, current: &[Rule]) -> (Vec<ParsedBulkRule>, usize) {
    let mut seen: HashSet<(String, String, String, String)> = current
        .iter()
        .map(|rule| bulk_key(&rule.action, &rule.protocol, &rule.port, &rule.source))
        .collect();
    let mut accepted = Vec::new();
    let mut skipped = 0;
    for rule in parsed {
        let key = bulk_key(
            &rule.input.action,
            &rule.input.protocol,
            &rule.input.port,
            &rule.input.source,
        );
        if seen.insert(key) {
            accepted.push(rule);
        } else {
            skipped += 1;
        }
    }
    (accepted, skipped)
}

fn invalid(code: &'static str, message: &'static str) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn validate_bulk_lines(lines: &[String]) -> Result<(), AppError> {
    if lines.len() > MAX_BULK_LINES {
        return Err(invalid("bulk_too_many_lines", "一次最多导入 200 行规则"));
    }
    Ok(())
}

impl RuleInput {
    fn validate(mut self) -> Result<Self, AppError> {
        if self.comment.contains(char::is_control) {
            return Err(invalid("invalid_comment", "备注不能包含控制字符"));
        }
        for value in [
            &mut self.action,
            &mut self.protocol,
            &mut self.port,
            &mut self.source,
            &mut self.comment,
        ] {
            value.truncate(value.trim_end().len());
            value.drain(..value.len() - value.trim_start().len());
        }
        if !matches!(self.action.as_str(), "allow" | "deny") {
            return Err(invalid("invalid_action", "动作只能是 allow 或 deny"));
        }
        if !matches!(self.protocol.as_str(), "tcp" | "udp") {
            return Err(invalid("invalid_protocol", "协议只能是 tcp 或 udp"));
        }
        if self.port.contains(',') || !valid_ports(&self.port, ':') {
            return Err(invalid(
                "invalid_port",
                "端口应为 1–65535 的整数或起止有序的范围，如 8000:9000",
            ));
        }
        if self.source == "*" {
            self.source.clear();
        }
        if !self.source.is_empty() && !valid_source(&self.source) {
            return Err(invalid("invalid_source", "来源必须是 IP 地址或 CIDR 网段"));
        }
        if self.comment.chars().count() > 64 {
            return Err(invalid("invalid_comment", "备注最多 64 个字符"));
        }
        Ok(self)
    }

    fn ufw_args(&self) -> Vec<&str> {
        // UFW 的完整版语法要求 proto 与 from ... to ... port 配套使用。
        let source = if self.source.is_empty() {
            "any"
        } else {
            &self.source
        };
        let mut args = vec![
            self.action.as_str(),
            "proto",
            &self.protocol,
            "from",
            source,
            "to",
            "any",
            "port",
            &self.port,
        ];
        if !self.comment.is_empty() {
            args.extend(["comment", self.comment.as_str()]);
        }
        args
    }

    fn firewalld_arg(&self) -> String {
        let port = self.port.replace(':', "-");
        let protocol = &self.protocol;
        if self.source.is_empty() && self.action == "allow" {
            return format!("--add-port={port}/{protocol}");
        }
        // 不限定来源的拒绝规则不设 family，同时覆盖 IPv4/IPv6。
        let mut rule = String::from("--add-rich-rule=rule");
        if !self.source.is_empty() {
            let family = if self.source.contains(':') {
                "ipv6"
            } else {
                "ipv4"
            };
            rule.push_str(&format!(
                " family=\"{family}\" source address=\"{}\"",
                self.source
            ));
        }
        let action = if self.action == "allow" {
            "accept"
        } else {
            "drop"
        };
        format!("{rule} port port=\"{port}\" protocol=\"{protocol}\" {action}")
    }
}

struct Bins {
    ufw: PathBuf,
    firewalld: PathBuf,
    systemctl: PathBuf,
    nft: PathBuf,
}

impl Bins {
    fn from_env() -> Self {
        let bin = |key, default: &str| {
            env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| default.into())
        };
        Self {
            ufw: bin("ZAOOK_UFW_BIN", "ufw"),
            firewalld: bin("ZAOOK_FIREWALLD_BIN", "firewall-cmd"),
            systemctl: bin("ZAOOK_SYSTEMCTL_BIN", "systemctl"),
            nft: bin("ZAOOK_NFT_BIN", "nft"),
        }
    }

    async fn status(&self) -> Status {
        // 优先读取真实编号。verbose 回退时保留空 id，绝不按展示顺序猜测。
        for mode in ["numbered", "verbose"] {
            match run(&self.ufw, &["status", mode]).await {
                Ok(output) => {
                    if let Some(status) = ufw_status(&output) {
                        return status;
                    }
                }
                Err(e) if e.code() == "firewall_command_failed" => continue,
                Err(_) => break,
            }
        }
        let result = run(&self.firewalld, &["--list-all"]).await;
        if let Ok(output) = &result
            && let Some(status) = firewalld_status(output)
        {
            return status;
        }
        // firewalld 停止时 --list-all 失败，--state 常以非零退出并写 stderr。
        if result.is_err_and(|e| e.code() == "firewall_command_failed")
            && let Ok(state) = command(&self.firewalld, &["--state"], TIMEOUT, None).await
            && [state.stdout.as_slice(), state.stderr.as_slice()]
                .iter()
                .any(|s| s.trim_ascii() == b"not running")
        {
            return Status {
                backend: Backend::Firewalld,
                available: true,
                ..Status::default()
            };
        }
        nft::status(&self.nft).await.unwrap_or_default()
    }

    async fn permanent(&self, arg: &str) -> Result<(), AppError> {
        run(&self.firewalld, &["--permanent", arg]).await?;
        self.reload_firewalld().await
    }

    async fn reload_firewalld(&self) -> Result<(), AppError> {
        run(&self.firewalld, &["--reload"]).await?;
        Ok(())
    }

    async fn apply(&self, change: &Change) -> Result<Status, AppError> {
        let _guard = FIREWALL_WRITE_LOCK.lock().await;
        let current = self.status().await;
        match self.apply_locked(&current, change).await? {
            Some(status) => Ok(status),
            None => Ok(self.status().await),
        }
    }

    async fn apply_locked(
        &self,
        current: &Status,
        change: &Change,
    ) -> Result<Option<Status>, AppError> {
        if let Change::Delete(id) = change {
            if id.trim().is_empty() || id.contains(char::is_control) {
                return Err(invalid("invalid_rule_id", "规则编号无效"));
            }
            if current.available && !current.rules.iter().any(|r| r.id == *id) {
                return Err(AppError::api(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "防火墙规则不存在，请刷新",
                ));
            }
        }
        if let Change::Add(input) = change {
            crate::security::guard_deny_rule(input)?;
        }
        match (&current.backend, change) {
            (Backend::None, _) => Err(AppError::api(
                StatusCode::SERVICE_UNAVAILABLE,
                "firewall_unavailable",
                "无法读取防火墙，请检查安装与权限",
            )),
            (Backend::Nftables, change) => {
                Ok(Some(nft::apply(&self.nft, current.active, change).await?))
            }
            (Backend::Ufw, change) => {
                let args = match change {
                    Change::Add(input) => input.ufw_args(),
                    Change::Delete(id) => vec!["--force", "delete", id],
                    Change::Toggle(true) => vec!["--force", "enable"],
                    Change::Toggle(false) => vec!["disable"],
                    Change::Reload => vec!["reload"],
                };
                run(&self.ufw, &args).await?;
                Ok(None)
            }
            (Backend::Firewalld, Change::Toggle(enabled)) => {
                let (boot, now) = if *enabled {
                    ("enable", "start")
                } else {
                    ("disable", "stop")
                };
                run(&self.systemctl, &[boot, "firewalld"]).await?;
                run(&self.systemctl, &[now, "firewalld"]).await?;
                if *enabled {
                    self.reload_firewalld().await?;
                }
                Ok(None)
            }
            (Backend::Firewalld, _) if !current.active => Err(AppError::api(
                StatusCode::CONFLICT,
                "firewalld_inactive",
                "请先启用 firewalld",
            )),
            (Backend::Firewalld, Change::Add(input)) => {
                self.permanent(&input.firewalld_arg()).await?;
                Ok(None)
            }
            (Backend::Firewalld, Change::Delete(id)) => {
                let arg = match id.split_once(':') {
                    Some((kind @ ("port" | "service"), value)) => {
                        format!("--remove-{kind}={value}")
                    }
                    Some(("rich", value)) => format!("--remove-rich-rule={value}"),
                    _ => return Err(invalid("invalid_rule_id", "规则标识无效")),
                };
                self.permanent(&arg).await?;
                Ok(None)
            }
            (Backend::Firewalld, Change::Reload) => {
                self.reload_firewalld().await?;
                Ok(None)
            }
        }
    }

    async fn bulk_import(&self, lines: &[String], dry_run: bool) -> Result<BulkResult, AppError> {
        let (parsed, rejected) = parse_bulk_lines(lines);
        if dry_run || parsed.is_empty() {
            let status = self.status().await;
            let (accepted, skipped_duplicates) = dedupe_bulk(parsed, &status.rules);
            return Ok(BulkResult {
                dry_run: true,
                accepted: accepted.iter().map(ParsedBulkRule::output).collect(),
                rejected,
                skipped_duplicates,
                applied: 0,
                failed: Vec::new(),
            });
        }
        let _guard = FIREWALL_WRITE_LOCK.lock().await;
        let mut current = self.status().await;
        let (accepted, skipped_duplicates) = dedupe_bulk(parsed, &current.rules);
        let mut applied = 0;
        let mut failed = Vec::new();
        for rule in &accepted {
            match self
                .apply_locked(&current, &Change::Add(rule.input.clone()))
                .await
            {
                Ok(Some(next)) => {
                    current = next;
                    applied += 1;
                }
                Ok(None) => applied += 1,
                Err(err) => {
                    failed.push(BulkFailure {
                        line: rule.line,
                        reason: bulk_reason(&err),
                    });
                    break;
                }
            }
        }
        Ok(BulkResult {
            dry_run: false,
            accepted: accepted.iter().map(ParsedBulkRule::output).collect(),
            rejected,
            skipped_duplicates,
            applied,
            failed,
        })
    }
}

const TIMEOUT: Duration = Duration::from_secs(10);

async fn command(
    bin: &Path,
    args: &[&str],
    limit: Duration,
    input: Option<&[u8]>,
) -> Result<Output, AppError> {
    use tokio::io::AsyncWriteExt;

    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut cmd = tokio::process::Command::from(cmd);
    cmd.kill_on_drop(true);
    tokio::time::timeout(limit, async {
        // 并发测试改写 fake 脚本时，fork 可能短暂继承写句柄使 spawn 返回 ETXTBSY(26)，重试即可。
        let mut attempt = 0;
        let mut child = loop {
            match cmd.spawn() {
                Ok(child) => break child,
                Err(error) if error.raw_os_error() == Some(26) && attempt < 40 => {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(error) => return Err(error),
            }
        };
        if let Some(input) = input {
            child.stdin.take().unwrap().write_all(input).await?;
        }
        child.wait_with_output().await
    })
    .await
    .map_err(|_| {
        AppError::api(
            StatusCode::GATEWAY_TIMEOUT,
            "firewall_timeout",
            "防火墙命令执行超时",
        )
    })?
    .map_err(|_| {
        AppError::api(
            StatusCode::SERVICE_UNAVAILABLE,
            "firewall_unavailable",
            "无法执行防火墙命令",
        )
    })
}

async fn run(bin: &Path, args: &[&str]) -> Result<String, AppError> {
    checked_output(command(bin, args, TIMEOUT, None).await?)
}

fn checked_output(output: Output) -> Result<String, AppError> {
    if !output.status.success() {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "firewall_command_failed",
            "防火墙命令执行失败，请检查服务状态与权限",
        ));
    }
    Ok(String::from_utf8(output.stdout)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

// 模块注册表是同步接口，调用方可能已经在 Tokio 工作线程中，不能嵌套 block_on。
pub(crate) fn health_summary() -> Option<String> {
    std::thread::Builder::new()
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            let status = runtime.block_on(Bins::from_env().status());
            let name = match status.backend {
                Backend::Ufw => "UFW",
                Backend::Firewalld => "firewalld",
                Backend::Nftables => "nftables · zaook_filter",
                Backend::None => return None,
            };
            let state = if status.active {
                "已启用"
            } else {
                "未启用"
            };
            Some(format!("{name} · {state}"))
        })
        .ok()?
        .join()
        .ok()?
}

enum Change {
    Add(RuleInput),
    Delete(String),
    Toggle(bool),
    Reload,
}

async fn list(_access: FileAccess) -> Reply {
    Ok(Json(ApiResponse {
        data: Bins::from_env().status().await,
    }))
}

async fn write(
    access: FileAccess,
    action: &'static str,
    change: Result<Change, AppError>,
) -> Reply {
    // 即使启停防火墙中断了请求连接，也要执行完命令并记录审计。
    tokio::spawn(async move {
        let started = Instant::now();
        let mut detail = json!({});
        let mut target = String::from("firewall");
        let result = match change {
            Err(e) => Err(e),
            Ok(change) => {
                match &change {
                    Change::Add(input) => {
                        let source = if input.source.is_empty() {
                            "*"
                        } else {
                            &input.source
                        };
                        target = format!(
                            "{} {}/{} from {source}",
                            input.action, input.port, input.protocol
                        );
                        detail["comment"] = json!(sanitize_text(&input.comment));
                    }
                    Change::Delete(id) => target = sanitize_text(id),
                    Change::Toggle(enabled) => detail["enabled"] = json!(enabled),
                    Change::Reload => {}
                }
                Bins::from_env().apply(&change).await
            }
        };
        let data = access
            .audited(action, &target, detail, started, result)
            .await?;
        Ok(Json(ApiResponse { data }))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

async fn add(access: FileAccess, payload: Result<Json<RuleInput>, JsonRejection>) -> Reply {
    let change = json_body(payload)
        .and_then(RuleInput::validate)
        .map(Change::Add);
    write(access, "firewall.rule.add", change).await
}

async fn remove(access: FileAccess, AxumPath(id): AxumPath<String>) -> Reply {
    write(access, "firewall.rule.delete", Ok(Change::Delete(id))).await
}

async fn toggle(access: FileAccess, payload: Result<Json<Toggle>, JsonRejection>) -> Reply {
    write(
        access,
        "firewall.toggle",
        json_body(payload).map(|t| Change::Toggle(t.enabled)),
    )
    .await
}

async fn reload(access: FileAccess) -> Reply {
    write(access, "firewall.reload", Ok(Change::Reload)).await
}

type BulkReply = Result<Json<ApiResponse<BulkResult>>, AppError>;

async fn bulk(access: FileAccess, payload: Result<Json<BulkInput>, JsonRejection>) -> BulkReply {
    tokio::spawn(async move {
        let started = Instant::now();
        let mut detail = json!({});
        let mut target = String::from("firewall");
        let result = async {
            let input = json_body::<BulkInput>(payload)?;
            detail = json!({"lines": input.lines.len(), "dry_run": input.dry_run});
            target = format!("firewall bulk ({} lines)", input.lines.len());
            validate_bulk_lines(&input.lines)?;
            let result = Bins::from_env()
                .bulk_import(&input.lines, input.dry_run)
                .await?;
            detail = json!({
                "lines": input.lines.len(),
                "dry_run": result.dry_run,
                "accepted": result.accepted.len(),
                "rejected": result.rejected.len(),
                "skipped_duplicates": result.skipped_duplicates,
                "applied": result.applied,
                "failed": result.failed.len(),
            });
            Ok::<_, AppError>(result)
        }
        .await;
        let target = sanitize_text(&target);
        let data = access
            .audited("firewall.rules.bulk", &target, detail, started, result)
            .await?;
        Ok(Json(ApiResponse { data }))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn input() -> RuleInput {
        RuleInput {
            action: " allow ".into(),
            protocol: " tcp ".into(),
            port: " 80 ".into(),
            source: " * ".into(),
            comment: " 生产 Web ".into(),
        }
    }

    #[test]
    fn trims_and_validates_single_ports_ranges_and_enums() {
        let rule = input().validate().unwrap();
        assert_eq!(
            rule.ufw_args(),
            [
                "allow",
                "proto",
                "tcp",
                "from",
                "any",
                "to",
                "any",
                "port",
                "80",
                "comment",
                "生产 Web"
            ]
        );
        for port in ["1", "65535", "1:65535", "8000:8000"] {
            RuleInput {
                port: port.into(),
                ..input()
            }
            .validate()
            .unwrap();
        }
        for port in [
            "", "0", "+1", "-1", "65536", "0:80", "80:79", "80:65536", ":90", "80:", "1:2:3",
            "22,80", "80/tcp", "80;id", "1: 2",
        ] {
            assert_eq!(
                RuleInput {
                    port: port.into(),
                    ..input()
                }
                .validate()
                .unwrap_err()
                .code(),
                "invalid_port"
            );
        }
        for (action, protocol) in [
            ("reject", "tcp"),
            ("ALLOW", "udp"),
            ("allow", "any"),
            ("deny", "UDP"),
            ("", "tcp"),
        ] {
            assert!(
                RuleInput {
                    action: action.into(),
                    protocol: protocol.into(),
                    ..input()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn validates_networks_and_unicode_comments() {
        for source in [
            "",
            "*",
            " 192.0.2.1 ",
            "0.0.0.0/0",
            "10.0.0.1/32",
            "::",
            "::/0",
            "2001:db8::1/128",
        ] {
            RuleInput {
                source: source.into(),
                comment: "界".repeat(64),
                ..input()
            }
            .validate()
            .unwrap();
        }
        for source in [
            "any",
            "localhost",
            "--help",
            "1.2.3.256",
            "1.2.3.4/33",
            "1.2.3.4/",
            "1.2.3.4/+1",
            "::/129",
            "fe80::1%eth0",
            "::/1/2",
        ] {
            assert_eq!(
                RuleInput {
                    source: source.into(),
                    ..input()
                }
                .validate()
                .unwrap_err()
                .code(),
                "invalid_source"
            );
        }
        for comment in [
            "界".repeat(65),
            "a\nb".into(),
            "a\t".into(),
            "\0".into(),
            "a\u{7f}".into(),
        ] {
            assert_eq!(
                RuleInput { comment, ..input() }
                    .validate()
                    .unwrap_err()
                    .code(),
                "invalid_comment"
            );
        }
    }

    #[test]
    fn reads_ufw_numbers_comments_and_ipv6_without_guessing_ids() {
        let data = ufw_status(
            "Status: active\nDefault: deny (incoming), allow (outgoing)\n\
            [ 2] 22/tcp ALLOW IN Anywhere # ssh # home\n\
            [12] 8000:9000/udp (v6) DENY IN Anywhere (v6) # test\n\
            [13] 443 ALLOW 2001:db8::/64\n",
        )
        .unwrap();
        assert_eq!(data.default_incoming.as_deref(), Some("deny"));
        assert_eq!(data.rules[0].comment, "ssh # home");
        assert_eq!(data.rules[0].source, "Anywhere");
        assert_eq!(
            serde_json::to_value(&data.rules[1]).unwrap(),
            json!({
                "id":"12","action":"deny","port":"8000:9000","protocol":"udp","source":"Anywhere (v6)","comment":"test"
            })
        );
        assert_eq!(data.rules[2].protocol, "");
        assert_eq!(data.rules[2].source, "2001:db8::/64");
        let data = ufw_status("Status: active\nOpenSSH ALLOW IN Anywhere").unwrap();
        assert_eq!(data.rules[0].id, "");
        assert_eq!(data.rules[0].port, "");
        assert!(!ufw_status("Status: inactive").unwrap().active);
        assert!(ufw_status("permission denied").is_none());
    }

    #[test]
    fn firewalld_services_and_rich_rules_keep_exact_keys() {
        let rich = r#"rule family="ipv6" source address="2001:db8::/64" port port="80-90" protocol="tcp" drop"#;
        let data = firewalld_status(&format!("public (active)\n  sources: 10.0.0.1\n  services: http ssh\n  ports: 80/tcp\n  rich rules:\n    {rich}\n")).unwrap();
        assert_eq!(data.rules.len(), 4);
        assert_eq!(data.rules[0].id, "service:http");
        assert_eq!(data.rules[0].port, "http");
        assert_eq!(data.rules[2].id, "port:80/tcp");
        assert_eq!(data.rules[3].id, format!("rich:{rich}"));
        assert_eq!(data.rules[3].action, "deny");
        assert_eq!(data.rules[3].source, "2001:db8::/64");
        assert_eq!(data.rules[3].port, "80-90");
        assert!(firewalld_status("unknown").is_none());
    }

    #[test]
    fn firewalld_never_widens_a_scoped_allow_or_opens_a_denied_port() {
        assert_eq!(
            input().validate().unwrap().firewalld_arg(),
            "--add-port=80/tcp"
        );
        let mut rule = RuleInput {
            action: "deny".into(),
            port: "8000:9000".into(),
            protocol: "udp".into(),
            ..input()
        }
        .validate()
        .unwrap();
        assert_eq!(
            rule.firewalld_arg(),
            r#"--add-rich-rule=rule port port="8000-9000" protocol="udp" drop"#
        );
        rule.source = "2001:db8::/32".into();
        assert_eq!(
            rule.firewalld_arg(),
            r#"--add-rich-rule=rule family="ipv6" source address="2001:db8::/32" port port="8000-9000" protocol="udp" drop"#
        );
        rule.action = "allow".into();
        rule.source = "192.0.2.1".into();
        assert_eq!(
            rule.firewalld_arg(),
            r#"--add-rich-rule=rule family="ipv4" source address="192.0.2.1" port port="8000-9000" protocol="udp" accept"#
        );
    }

    #[tokio::test]
    async fn command_timeout_and_failures_do_not_expose_output() {
        let dir = env::temp_dir().join(format!("zaook-fw-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let bin = dir.join("fake");
        fs::write(&bin, "#!/bin/sh\nif [ \"$1\" = slow ]; then exec sleep 2; fi\necho secret=value >&2; exit 1\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            command(&bin, &["slow"], Duration::from_millis(40), None)
                .await
                .unwrap_err()
                .code(),
            "firewall_timeout"
        );
        let err = run(&bin, &[]).await.unwrap_err();
        assert_eq!(err.code(), "firewall_command_failed");
        assert!(!err.to_string().contains("value"));
        let bins = Bins {
            ufw: bin,
            firewalld: dir.join("missing"),
            systemctl: dir.join("missing"),
            nft: dir.join("missing"),
        };
        let status = bins.status().await;
        assert!(!status.available && !status.active && status.rules.is_empty());
        assert_eq!(
            bins.apply(&Change::Reload).await.unwrap_err().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        fs::remove_dir_all(dir).unwrap();
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\n{body}\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn fake_bins(dir: &Path, ufw: PathBuf) -> Bins {
        Bins {
            ufw,
            firewalld: dir.join("missing-firewalld"),
            systemctl: dir.join("missing-systemctl"),
            nft: dir.join("missing-nft"),
        }
    }

    #[test]
    fn bulk_parses_lines_validates_and_rejects_injection() {
        let long_comment = format!("allow tcp 80 # {}", "a".repeat(65));
        let long_line = format!("allow tcp 80 0.0.0.0/0 # {}", "b".repeat(501));
        let lines: Vec<String> = vec![
            "".into(),
            "# 整行注释".into(),
            "allow tcp 80 0.0.0.0/0 # web".into(),
            "deny udp 9000-9100 198.51.100.0/24".into(),
            "allow tcp 443".into(),
            "reject tcp 80".into(),
            "allow any 80".into(),
            "allow tcp 70000".into(),
            "allow tcp 80 localhost".into(),
            "allow tcp 80 0.0.0.0/0 extra".into(),
            "allow tcp 80 0.0.0.0/0 # token=topsecret; id".into(),
            "allow tcp 80 0.0.0.0/0 # $(id)".into(),
            "allow tcp 80 from 10.0.0.1 | cat".into(),
            long_comment,
            long_line,
        ];
        let (parsed, rejected) = parse_bulk_lines(&lines);
        assert_eq!(parsed.len(), 3);
        let first = parsed[0].output();
        assert_eq!(first.line, 3);
        assert_eq!(
            (
                first.action.as_str(),
                first.protocol.as_str(),
                first.port.as_str(),
                first.source.as_str(),
                first.comment.as_str()
            ),
            ("allow", "tcp", "80", "0.0.0.0/0", "web")
        );
        let second = parsed[1].output();
        assert_eq!(
            (second.line, second.port.as_str(), second.source.as_str()),
            (4, "9000:9100", "198.51.100.0/24")
        );
        let third = parsed[2].output();
        assert_eq!(
            (third.line, third.port.as_str(), third.source.as_str()),
            (5, "443", "")
        );
        let reason = |line: usize| {
            rejected
                .iter()
                .find(|item| item.line == line)
                .map(|item| item.reason.as_str())
                .unwrap_or_else(|| panic!("line {line} not rejected"))
        };
        assert!(reason(6).starts_with("invalid_action"));
        assert!(reason(7).starts_with("invalid_protocol"));
        assert!(reason(8).starts_with("invalid_port"));
        assert!(reason(9).starts_with("invalid_source"));
        assert!(reason(10).starts_with("invalid_line"));
        assert!(reason(11).starts_with("shell_meta"));
        assert!(reason(12).starts_with("shell_meta"));
        assert!(reason(13).starts_with("shell_meta"));
        assert!(reason(14).starts_with("invalid_comment"));
        assert!(reason(15).starts_with("line_too_long"));
        assert_eq!(rejected.len(), 10);
        let secret_reject = rejected.iter().find(|item| item.line == 11).unwrap();
        assert!(secret_reject.raw.contains("token=***"));
        assert!(!secret_reject.raw.contains("topsecret"));
        let long_reject = rejected.iter().find(|item| item.line == 15).unwrap();
        assert_eq!(long_reject.raw.chars().count(), 160);
    }

    #[tokio::test]
    async fn bulk_dedupes_and_dry_run_never_writes() {
        let dir = env::temp_dir().join(format!("zaook-fw-bulk-dry-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let ufw = script(
            &dir,
            "ufw",
            r#"
case "$*" in
  "status numbered")
    echo 'Status: active'
    echo 'Default: deny (incoming), allow (outgoing)'
    echo '[ 2] 80/tcp ALLOW IN Anywhere # existing web';;
  *)
    echo "$*" >> writes.log
    exit 1;;
esac"#,
        );
        let bins = fake_bins(&dir, ufw);
        let lines: Vec<String> = vec![
            "allow tcp 80 # matches current".into(),
            "allow tcp 8000-9000 10.0.0.0/8 # range".into(),
            "allow tcp 8000:9000 10.0.0.0/8 # duplicate range".into(),
            "allow tcp 443 any".into(),
            "allow tcp 443".into(),
        ];
        let result = bins.bulk_import(&lines, true).await.unwrap();
        assert!(result.dry_run);
        assert_eq!(result.applied, 0);
        assert!(result.failed.is_empty() && result.rejected.is_empty());
        assert_eq!(result.accepted.len(), 2);
        assert_eq!(result.skipped_duplicates, 3);
        assert_eq!(result.accepted[0].line, 2);
        assert_eq!(result.accepted[0].port, "8000:9000");
        assert_eq!(result.accepted[1].line, 4);
        assert!(!dir.join("writes.log").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn bulk_applies_in_order_and_reports_mid_batch_failure() {
        let body = r#"
case "$*" in
  "status numbered")
    echo 'Status: active'
    echo 'Default: deny (incoming), allow (outgoing)';;
  "allow proto tcp from any to any port 80 comment web")
    echo "$*" >> calls.log
    touch applied80;;
  "deny proto udp from 198.51.100.0/24 to any port 53")
    echo "$*" >> calls.log
    exit 1;;
  "allow proto tcp from 10.0.0.0/8 to any port 443 comment secure")
    echo "$*" >> calls.log
    touch applied443;;
  *)
    echo "$*" >> calls.log
    exit 1;;
esac"#;

        let dir = env::temp_dir().join(format!("zaook-fw-bulk-ok-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let ufw = script(&dir, "ufw", body);
        let bins = fake_bins(&dir, ufw);
        let lines = vec![
            "allow tcp 80 # web".to_string(),
            "allow tcp 443 10.0.0.0/8 # secure".to_string(),
        ];
        let result = bins.bulk_import(&lines, false).await.unwrap();
        assert!(!result.dry_run);
        assert_eq!(result.accepted.len(), 2);
        assert_eq!(result.applied, 2);
        assert!(result.failed.is_empty());
        assert!(dir.join("applied80").exists() && dir.join("applied443").exists());
        let calls = fs::read_to_string(dir.join("calls.log")).unwrap();
        assert_eq!(calls.lines().count(), 2);
        fs::remove_dir_all(dir).unwrap();

        let dir =
            env::temp_dir().join(format!("zaook-fw-bulk-fail-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let ufw = script(&dir, "ufw", body);
        let bins = fake_bins(&dir, ufw);
        let lines = vec![
            "allow tcp 80 # web".to_string(),
            "deny udp 53 198.51.100.0/24".to_string(),
            "allow tcp 443 10.0.0.0/8 # secure".to_string(),
        ];
        let result = bins.bulk_import(&lines, false).await.unwrap();
        assert!(!result.dry_run);
        assert_eq!(result.accepted.len(), 3);
        assert_eq!(result.applied, 1);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].line, 2);
        assert!(result.failed[0].reason.contains("firewall_command_failed"));
        assert!(dir.join("applied80").exists());
        assert!(!dir.join("applied443").exists());
        let calls = fs::read_to_string(dir.join("calls.log")).unwrap();
        assert_eq!(calls.lines().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn bulk_rejects_shell_metacharacters_without_writing() {
        let dir =
            env::temp_dir().join(format!("zaook-fw-bulk-meta-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let ufw = script(
            &dir,
            "ufw",
            r#"
case "$*" in
  "status numbered")
    echo 'Status: active'
    echo 'Default: deny (incoming), allow (outgoing)';;
  *)
    echo "$*" >> writes.log
    exit 1;;
esac"#,
        );
        let bins = fake_bins(&dir, ufw);
        let lines: Vec<String> = vec![
            "allow tcp 80 0.0.0.0/0 # web;touch x".into(),
            "allow tcp 443 0.0.0.0/0 # $(id)".into(),
            "allow tcp 81 0.0.0.0/0 # `id`".into(),
            "allow tcp 82 0.0.0.0/0 # a|b".into(),
            "allow tcp 83 0.0.0.0/0 # a&b".into(),
            "allow tcp 84 0.0.0.0/0 # a\\b".into(),
        ];
        let result = bins.bulk_import(&lines, false).await.unwrap();
        assert!(result.dry_run);
        assert!(result.accepted.is_empty());
        assert_eq!(result.rejected.len(), lines.len());
        assert_eq!(result.applied, 0);
        assert!(result.failed.is_empty());
        assert!(!dir.join("writes.log").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn bulk_empty_lines_and_line_limit_are_safe() {
        assert!(validate_bulk_lines(&vec![String::new(); MAX_BULK_LINES]).is_ok());
        assert_eq!(
            validate_bulk_lines(&vec![String::new(); MAX_BULK_LINES + 1])
                .unwrap_err()
                .code(),
            "bulk_too_many_lines"
        );
        let dir = env::temp_dir().join(format!(
            "zaook-fw-bulk-empty-{}",
            crate::auth::random_hex(8)
        ));
        fs::create_dir(&dir).unwrap();
        let ufw = script(
            &dir,
            "ufw",
            r#"
case "$*" in
  "status numbered")
    echo 'Status: active'
    echo 'Default: deny (incoming), allow (outgoing)';;
  *)
    echo "$*" >> writes.log
    exit 1;;
esac"#,
        );
        let bins = fake_bins(&dir, ufw);
        let empty = bins.bulk_import(&[], false).await.unwrap();
        assert!(empty.dry_run);
        assert_eq!(empty.applied, 0);
        let comments = vec!["# 注释".to_string(), String::new()];
        let result = bins.bulk_import(&comments, false).await.unwrap();
        assert!(result.dry_run);
        assert!(result.accepted.is_empty() && result.rejected.is_empty());
        assert_eq!(result.applied, 0);
        assert!(!dir.join("writes.log").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
