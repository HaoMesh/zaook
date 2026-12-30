//! 监控告警规则引擎、通知渠道（SMTP / Webhook / 站内仪表盘）、告警记录与 Top 进程快照。
//!
//! - 规则按采样周期评估，连续超过 `duration_sec` 才触发；恢复时写入 resolved。
//! - 通知失败只记录到事件 detail，不阻塞指标采集。
//! - SMTP 密码仅在服务端配置中使用，接口与审计均不回显。

use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpStream, ToSocketAddrs},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post},
};
use base64::Engine as _;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    auth::now_unix,
    db::Db,
    error::AppError,
    metrics::Sample,
};

pub const METRICS: [&str; 6] = ["cpu", "mem", "disk", "net", "load", "process"];
pub const OPERATORS: [&str; 2] = ["gt", "lt"];
pub const LEVELS: [&str; 3] = ["info", "warning", "critical"];
pub const CHANNEL_KINDS: [&str; 3] = ["smtp", "webhook", "dashboard"];

const MAX_NAME_CHARS: usize = 64;
const MAX_TEXT_CHARS: usize = 512;
const MAX_URL_CHARS: usize = 2048;
const MAX_RECIPIENTS: usize = 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const SMTP_TIMEOUT: Duration = Duration::from_secs(8);

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn not_found(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::NOT_FOUND, code, message)
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid("bad_request", "请求内容格式错误")
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn default_true() -> bool {
    true
}

fn default_duration() -> i64 {
    60
}

fn default_level() -> String {
    "warning".to_string()
}

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertRule {
    pub id: i64,
    pub name: String,
    pub metric: String,
    pub operator: String,
    pub threshold: f64,
    pub duration_sec: i64,
    pub level: String,
    pub enabled: bool,
    #[serde(default)]
    pub channels: Vec<i64>,
    #[serde(default)]
    pub last_triggered_at: Option<i64>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleInput {
    pub name: String,
    pub metric: String,
    pub operator: String,
    pub threshold: f64,
    #[serde(default = "default_duration")]
    pub duration_sec: i64,
    #[serde(default = "default_level")]
    pub level: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub channels: Vec<i64>,
}

impl RuleInput {
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        let mut input: Self = serde_json::from_value(value.clone())
            .map_err(|_| invalid("alerts_invalid_rule", "告警规则格式错误"))?;
        input.name = input.name.trim().to_string();
        input.metric = input.metric.trim().to_ascii_lowercase();
        input.operator = input.operator.trim().to_ascii_lowercase();
        input.level = input.level.trim().to_ascii_lowercase();
        input.channels.sort_unstable();
        input.channels.dedup();
        input.validate()?;
        Ok(input)
    }

    fn validate(&self) -> Result<(), AppError> {
        if self.name.is_empty()
            || self.name.chars().count() > MAX_NAME_CHARS
            || self.name.chars().any(char::is_control)
        {
            return Err(invalid(
                "alerts_invalid_rule",
                "规则名称需为 1-64 个字符且不能包含控制字符",
            ));
        }
        if !METRICS.contains(&self.metric.as_str()) {
            return Err(invalid(
                "alerts_invalid_rule",
                "指标仅支持 cpu / mem / disk / net / load / process",
            ));
        }
        if !OPERATORS.contains(&self.operator.as_str()) {
            return Err(invalid(
                "alerts_invalid_rule",
                "比较方式仅支持 gt（高于）或 lt（低于）",
            ));
        }
        if !self.threshold.is_finite() {
            return Err(invalid("alerts_invalid_rule", "阈值必须是有限数字"));
        }
        if matches!(self.metric.as_str(), "cpu" | "mem" | "disk" | "process")
            && !(0.0..=100.0).contains(&self.threshold)
        {
            return Err(invalid(
                "alerts_invalid_rule",
                "百分比类指标阈值需在 0 到 100 之间",
            ));
        }
        if matches!(self.metric.as_str(), "net" | "load") && self.threshold < 0.0 {
            return Err(invalid("alerts_invalid_rule", "阈值不能为负数"));
        }
        if !(0..=86_400).contains(&self.duration_sec) {
            return Err(invalid(
                "alerts_invalid_rule",
                "持续时间需为 0 到 86400 秒的整数",
            ));
        }
        if !LEVELS.contains(&self.level.as_str()) {
            return Err(invalid(
                "alerts_invalid_rule",
                "级别仅支持 info / warning / critical",
            ));
        }
        if self.channels.len() > 32 || self.channels.iter().any(|id| *id <= 0) {
            return Err(invalid(
                "alerts_invalid_rule",
                "通知渠道列表无效（最多 32 个正整数 ID）",
            ));
        }
        Ok(())
    }

    pub fn audit_detail(&self) -> Value {
        json!({
            "name": self.name,
            "metric": self.metric,
            "operator": self.operator,
            "threshold": self.threshold,
            "duration_sec": self.duration_sec,
            "level": self.level,
            "enabled": self.enabled,
            "channels": self.channels,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ChannelConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(alias = "password")]
    pub pass: String,
    pub from: String,
    pub to: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NotifyChannel {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    #[serde(default)]
    pub config: ChannelConfig,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ChannelView {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub config: Value,
    pub has_password: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

fn encrypt_channel_pass(db: &Db, config: &ChannelConfig) -> Result<ChannelConfig, AppError> {
    let mut stored = config.clone();
    let needs_pass = !stored.pass.is_empty() && !stored.pass.starts_with("v1:");
    let needs_url = !stored.url.is_empty() && !stored.url.starts_with("v1:");
    if !needs_pass && !needs_url {
        return Ok(stored);
    }
    let secrets = db.secret_store()?;
    if needs_pass {
        stored.pass = secrets.encrypt(&stored.pass)?;
    }
    if needs_url {
        stored.url = secrets.encrypt(&stored.url)?;
    }
    Ok(stored)
}

fn decrypt_channel_pass(db: &Db, channel: &mut NotifyChannel) -> Result<(), AppError> {
    let needs_pass = channel.config.pass.starts_with("v1:");
    let needs_url = channel.config.url.starts_with("v1:");
    if !needs_pass && !needs_url {
        return Ok(());
    }
    let secrets = db.secret_store()?;
    if needs_pass {
        channel.config.pass = secrets.decrypt(&channel.config.pass)?;
    }
    if needs_url {
        channel.config.url = secrets.decrypt(&channel.config.url)?;
    }
    Ok(())
}

async fn load_channels_decrypted(db: &Db) -> Result<Vec<NotifyChannel>, AppError> {
    let mut channels = db.list_notify_channels().await?;
    for channel in &mut channels {
        decrypt_channel_pass(db, channel)?;
    }
    Ok(channels)
}

/// 启动时将历史明文 SMTP 密码原地迁移为加密格式；幂等。
pub(crate) async fn encrypt_legacy_channel_passwords(
    db: &Db,
    secrets: &crate::secret::SecretStore,
) -> Result<(), AppError> {
    let rows: Vec<(i64, String)> = db
        .with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT id, config_json FROM notify_channels")?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await?;
    let mut updates = Vec::new();
    for (id, raw) in rows {
        let Ok(mut config) = serde_json::from_str::<ChannelConfig>(&raw) else {
            continue;
        };
        let needs_pass = !config.pass.is_empty() && !config.pass.starts_with("v1:");
        let needs_url = !config.url.is_empty() && !config.url.starts_with("v1:");
        if !needs_pass && !needs_url {
            continue;
        }
        if needs_pass {
            config.pass = secrets.encrypt(&config.pass)?;
        }
        if needs_url {
            config.url = secrets.encrypt(&config.url)?;
        }
        let encoded = serde_json::to_string(&config)
            .map_err(|e| AppError::Internal(format!("serialize channel config: {e}")))?;
        updates.push((id, encoded));
    }
    if updates.is_empty() {
        return Ok(());
    }
    db.with_conn(move |conn| {
        for (id, encoded) in updates {
            conn.execute(
                "UPDATE notify_channels SET config_json = ?2 WHERE id = ?1",
                rusqlite::params![id, encoded],
            )?;
        }
        Ok(())
    })
    .await
}

fn masked_config(kind: &str, config: &ChannelConfig) -> Value {
    match kind {
        "smtp" => json!({
            "host": config.host,
            "port": config.port,
            "user": config.user,
            "from": config.from,
            "to": config.to,
        }),
        "webhook" => json!({ "url": config.url }),
        _ => json!({}),
    }
}

impl From<&NotifyChannel> for ChannelView {
    fn from(channel: &NotifyChannel) -> Self {
        Self {
            id: channel.id,
            name: channel.name.clone(),
            kind: channel.kind.clone(),
            enabled: channel.enabled,
            config: masked_config(&channel.kind, &channel.config),
            has_password: !channel.config.pass.is_empty(),
            created_at: channel.created_at,
            updated_at: channel.updated_at,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelInput {
    pub name: String,
    pub kind: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub config: ChannelConfig,
}

impl ChannelInput {
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        let mut input: Self = serde_json::from_value(value.clone())
            .map_err(|_| invalid("alerts_invalid_channel", "通知渠道格式错误"))?;
        input.name = input.name.trim().to_string();
        input.kind = input.kind.trim().to_ascii_lowercase();
        input.config.host = input.config.host.trim().to_string();
        input.config.user = input.config.user.trim().to_string();
        input.config.from = input.config.from.trim().to_string();
        input.config.to = input.config.to.trim().to_string();
        input.config.url = input.config.url.trim().to_string();
        input.config.pass = input.config.pass.trim().to_string();
        input.validate()?;
        Ok(input)
    }

    fn validate(&self) -> Result<(), AppError> {
        if self.name.is_empty()
            || self.name.chars().count() > MAX_NAME_CHARS
            || self.name.chars().any(char::is_control)
        {
            return Err(invalid(
                "alerts_invalid_channel",
                "渠道名称需为 1-64 个字符且不能包含控制字符",
            ));
        }
        if !CHANNEL_KINDS.contains(&self.kind.as_str()) {
            return Err(invalid(
                "alerts_invalid_channel",
                "渠道类型仅支持 smtp / webhook / dashboard",
            ));
        }
        let cfg = &self.config;
        match self.kind.as_str() {
            "smtp" => {
                if cfg.host.is_empty()
                    || cfg.host.chars().count() > 253
                    || cfg
                        .host
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(invalid("alerts_invalid_channel", "SMTP 服务器地址无效"));
                }
                if cfg.port == 0 {
                    return Err(invalid(
                        "alerts_invalid_channel",
                        "SMTP 端口需在 1 到 65535 之间",
                    ));
                }
                for field in [&cfg.user, &cfg.pass] {
                    if field.chars().count() > MAX_TEXT_CHARS || field.chars().any(char::is_control)
                    {
                        return Err(invalid("alerts_invalid_channel", "SMTP 用户名或密码无效"));
                    }
                }
                if !valid_address(&cfg.from) {
                    return Err(invalid("alerts_invalid_channel", "发件人邮箱格式不正确"));
                }
                let recipients: Vec<&str> = cfg
                    .to
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if recipients.is_empty() || recipients.len() > MAX_RECIPIENTS {
                    return Err(invalid(
                        "alerts_invalid_channel",
                        "收件人邮箱需为 1-20 个逗号分隔的地址",
                    ));
                }
                if !recipients.iter().all(|addr| valid_address(addr)) {
                    return Err(invalid("alerts_invalid_channel", "收件人邮箱格式不正确"));
                }
            }
            "webhook" if !http_url(&cfg.url) => {
                return Err(invalid(
                    "alerts_invalid_channel",
                    "Webhook 地址需为 http(s) URL",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    pub fn normalized_config(&self) -> ChannelConfig {
        let mut cfg = self.config.clone();
        if self.kind == "smtp" && cfg.port == 0 {
            cfg.port = 25;
        }
        if self.kind != "smtp" {
            cfg.host.clear();
            cfg.port = 0;
            cfg.user.clear();
            cfg.pass.clear();
            cfg.from.clear();
            cfg.to.clear();
        }
        if self.kind != "webhook" {
            cfg.url.clear();
        }
        cfg
    }

    pub fn audit_detail(&self, config: &ChannelConfig) -> Value {
        json!({
            "name": self.name,
            "kind": self.kind,
            "enabled": self.enabled,
            "config": masked_config(&self.kind, config),
        })
    }
}

fn valid_address(address: &str) -> bool {
    let address = address.trim();
    if address.is_empty()
        || address.chars().count() > 254
        || address.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some((local, domain)) = address.rsplit_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.is_empty() && domain.contains('.') && !domain.starts_with('.')
}

fn http_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() > 8
        && url.chars().count() <= MAX_URL_CHARS
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertEventRecord {
    pub id: i64,
    pub rule_id: Option<i64>,
    pub rule_name: String,
    pub ts: i64,
    pub kind: String,
    pub event: String,
    pub metric: String,
    pub value: f64,
    pub threshold: f64,
    pub level: String,
    pub message: String,
    pub status: String,
    pub triggered_at: Option<i64>,
    pub resolved_at: Option<i64>,
    pub sent: i64,
    pub failed: i64,
    pub detail: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProcessSnapshotRow {
    pub ts: i64,
    pub pid: i64,
    pub name: String,
    pub cpu: f64,
    pub mem: f64,
    pub cmd: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SnapshotGroup {
    pub ts: i64,
    pub procs: Vec<ProcessSnapshotRow>,
}

// ---------------------------------------------------------------------------
// 规则评估引擎
// ---------------------------------------------------------------------------

fn percent(used: u64, total: u64) -> Option<f64> {
    if total == 0 {
        None
    } else {
        Some(used as f64 * 100.0 / total as f64)
    }
}

/// 计算规则指标当前值；无有效样本时返回 `None`（不视为越限）。
pub fn metric_value(metric: &str, sample: &Sample, process_cpu: Option<f64>) -> Option<f64> {
    match metric {
        "cpu" => sample.cpu.usage_pct,
        "mem" => percent(sample.memory.used_bytes, sample.memory.total_bytes),
        "disk" => sample
            .filesystems
            .iter()
            .filter_map(|fs| percent(fs.used_bytes, fs.total_bytes))
            .reduce(f64::max),
        "net" => {
            let mut total = 0.0;
            let mut any = false;
            for net in &sample.networks {
                if let Some(rx) = net.rx_bytes_per_sec {
                    total += rx;
                    any = true;
                }
                if let Some(tx) = net.tx_bytes_per_sec {
                    total += tx;
                    any = true;
                }
            }
            any.then_some(total / 1024.0)
        }
        "load" => Some(sample.load.one),
        "process" => process_cpu,
        _ => None,
    }
}

pub fn is_breach(operator: &str, value: f64, threshold: f64) -> bool {
    if operator == "lt" {
        value < threshold
    } else {
        value > threshold
    }
}

#[derive(Clone, Debug)]
pub struct RuleEvent {
    pub rule: AlertRule,
    pub event: &'static str,
    pub value: f64,
    pub ts: i64,
}

struct RuleRuntime {
    rule: AlertRule,
    breaching: bool,
    breach_since: Option<i64>,
    fired: bool,
    last_sent: Option<i64>,
    last_value: f64,
}

impl RuleRuntime {
    fn observe(&mut self, ts: i64, value: Option<f64>) {
        let Some(value) = value else {
            self.breaching = false;
            self.breach_since = None;
            return;
        };
        self.last_value = value;
        let breach = is_breach(&self.rule.operator, value, self.rule.threshold);
        if breach {
            self.breach_since.get_or_insert(ts);
        } else {
            self.breach_since = None;
        }
        self.breaching = breach;
    }
}

#[derive(Default)]
pub struct RuleEngine {
    rules: Vec<RuleRuntime>,
    process_cpu: Option<f64>,
}

impl RuleEngine {
    /// 用最新规则替换引擎配置；未变化规则保留连续越限与静默状态。
    pub fn set_rules(&mut self, rules: Vec<AlertRule>) {
        let old = std::mem::take(&mut self.rules);
        self.rules = rules
            .into_iter()
            .map(|rule| {
                let same = old.iter().find(|runtime| {
                    runtime.rule.id == rule.id
                        && runtime.rule.metric == rule.metric
                        && runtime.rule.operator == rule.operator
                        && runtime.rule.threshold == rule.threshold
                });
                match same {
                    Some(prev) if rule.enabled => RuleRuntime {
                        rule: rule.clone(),
                        breaching: prev.breaching,
                        breach_since: prev.breach_since,
                        fired: prev.fired,
                        last_sent: prev.last_sent,
                        last_value: prev.last_value,
                    },
                    _ => RuleRuntime {
                        last_sent: rule.enabled.then_some(rule.last_triggered_at).flatten(),
                        rule,
                        breaching: false,
                        breach_since: None,
                        fired: false,
                        last_value: 0.0,
                    },
                }
            })
            .collect();
    }

    /// 每 5 秒的 Top 进程快照同时刷新 process 指标。
    pub fn set_process_cpu(&mut self, ts: i64, cpu: Option<f64>) {
        self.process_cpu = cpu;
        for runtime in &mut self.rules {
            if runtime.rule.enabled && runtime.rule.metric == "process" {
                runtime.observe(ts, cpu);
            }
        }
    }

    pub fn observe(&mut self, sample: &Sample) {
        let ts = (sample.timestamp_ms / 1000) as i64;
        for runtime in &mut self.rules {
            if !runtime.rule.enabled || runtime.rule.metric == "process" {
                continue;
            }
            let value = metric_value(&runtime.rule.metric, sample, None);
            runtime.observe(ts, value);
        }
    }

    pub fn take_events(&mut self, now: i64, silence_secs: i64) -> Vec<RuleEvent> {
        let mut events = Vec::new();
        for runtime in &mut self.rules {
            if !runtime.rule.enabled {
                runtime.fired = false;
                runtime.breaching = false;
                runtime.breach_since = None;
                continue;
            }
            if runtime.breaching {
                let since = *runtime.breach_since.get_or_insert(now);
                let sustained = now.saturating_sub(since) >= runtime.rule.duration_sec;
                let repeat_due = match runtime.last_sent {
                    None => true,
                    Some(last) => silence_secs > 0 && now.saturating_sub(last) >= silence_secs,
                };
                if sustained && (!runtime.fired || repeat_due) {
                    runtime.fired = true;
                    runtime.last_sent = Some(now);
                    events.push(RuleEvent {
                        rule: runtime.rule.clone(),
                        event: "firing",
                        value: round1(runtime.last_value),
                        ts: now,
                    });
                }
            } else if runtime.fired {
                runtime.fired = false;
                runtime.breach_since = None;
                runtime.last_sent = None;
                events.push(RuleEvent {
                    rule: runtime.rule.clone(),
                    event: "resolved",
                    value: round1(runtime.last_value),
                    ts: now,
                });
            }
        }
        events
    }

    #[allow(dead_code)]
    pub fn process_cpu(&self) -> Option<f64> {
        self.process_cpu
    }
}

// ---------------------------------------------------------------------------
// 消息渲染与投递
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub title: String,
    pub body: String,
}

fn metric_label(metric: &str) -> String {
    match metric {
        "cpu" => "CPU 使用率".to_string(),
        "mem" => "内存使用率".to_string(),
        "disk" => "磁盘使用率".to_string(),
        "net" => "网络速率".to_string(),
        "load" => "系统负载（1 分钟）".to_string(),
        "process" => "最忙进程 CPU".to_string(),
        other => other.to_string(),
    }
}

fn metric_unit(metric: &str) -> &'static str {
    match metric {
        "cpu" | "mem" | "disk" | "process" => "%",
        "net" => " KB/s",
        _ => "",
    }
}

fn level_label(level: &str) -> &'static str {
    match level {
        "info" => "提示",
        "critical" => "严重",
        _ => "警告",
    }
}

pub fn render_rule_message(rule: &AlertRule, event: &str, value: f64) -> Message {
    let metric = metric_label(&rule.metric);
    let unit = metric_unit(&rule.metric);
    let value = format!("{:.1}", value);
    let threshold = format!("{:.1}", rule.threshold);
    let operator = if rule.operator == "lt" {
        "低于"
    } else {
        "高于"
    };
    if event == "resolved" {
        Message {
            title: format!("【恢复】{}", rule.name),
            body: format!(
                "告警规则「{}」已恢复：{metric} 当前 {value}{unit}，阈值{operator} {threshold}{unit}。",
                rule.name
            ),
        }
    } else {
        Message {
            title: format!("【{}】{}", level_label(&rule.level), rule.name),
            body: format!(
                "告警规则「{}」触发：{metric} 当前 {value}{unit}，{operator}阈值 {threshold}{unit}，持续 {} 秒。",
                rule.name, rule.duration_sec
            ),
        }
    }
}

pub fn test_message() -> Message {
    Message {
        title: "zaook 告警通知测试".to_string(),
        body: "这是一条来自 zaook 的测试通知。收到说明该通知渠道可用。".to_string(),
    }
}

fn base64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn encode_header(text: &str) -> String {
    if text.is_ascii() && !text.chars().any(char::is_control) {
        text.to_string()
    } else {
        format!("=?UTF-8?B?{}?=", base64_encode(text.as_bytes()))
    }
}

fn sanitize_error(text: &str, secret: &str) -> String {
    let mut out = text.replace(['\r', '\n'], " ");
    if !secret.is_empty() {
        out = out.replace(secret, "***");
    }
    out.chars().take(160).collect()
}

fn read_smtp_reply(reader: &mut BufReader<TcpStream>) -> Result<(u16, String), String> {
    let mut text = String::new();
    let code = loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| format!("SMTP 读取失败: {e}"))?;
        if read == 0 {
            return Err("SMTP 连接已关闭".to_string());
        }
        if line.len() > 4096 {
            return Err("SMTP 响应过长".to_string());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() < 3 {
            return Err("SMTP 响应格式错误".to_string());
        }
        let code = trimmed[..3]
            .parse::<u16>()
            .map_err(|_| "SMTP 响应格式错误".to_string())?;
        if text.len() < 2048 {
            text.push_str(trimmed);
            text.push('\n');
        }
        if trimmed.as_bytes().get(3) != Some(&b'-') {
            break code;
        }
    };
    Ok((code, text))
}

fn smtp_expect(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    command: &str,
    expected: &[u16],
    secret: &str,
) -> Result<(u16, String), String> {
    if !command.is_empty() {
        stream
            .write_all(command.as_bytes())
            .and_then(|_| stream.write_all(b"\r\n"))
            .and_then(|_| stream.flush())
            .map_err(|e| format!("SMTP 写入失败: {e}"))?;
    }
    let (code, text) = read_smtp_reply(reader)?;
    if !expected.contains(&code) {
        return Err(format!(
            "SMTP 命令被拒绝（{code}）：{}",
            sanitize_error(text.trim(), secret)
        ));
    }
    Ok((code, text))
}

/// 最小 SMTP 客户端：明文连接，支持 AUTH LOGIN / AUTH PLAIN 与多收件人。
fn send_smtp(config: &ChannelConfig, subject: &str, body: &str) -> Result<(), String> {
    let host = config.host.trim();
    let port = if config.port == 0 { 25 } else { config.port };
    let address = format!("{host}:{port}");
    let socket = address
        .to_socket_addrs()
        .map_err(|e| format!("SMTP 地址解析失败: {e}"))?
        .next()
        .ok_or_else(|| "SMTP 地址解析为空".to_string())?;
    let stream = TcpStream::connect_timeout(&socket, SMTP_TIMEOUT)
        .map_err(|e| format!("SMTP 连接失败: {e}"))?;
    stream
        .set_read_timeout(Some(SMTP_TIMEOUT))
        .map_err(|e| format!("SMTP 超时设置失败: {e}"))?;
    stream
        .set_write_timeout(Some(SMTP_TIMEOUT))
        .map_err(|e| format!("SMTP 超时设置失败: {e}"))?;
    let mut stream = stream;
    let read_stream = stream
        .try_clone()
        .map_err(|e| format!("SMTP 连接复制失败: {e}"))?;
    let mut reader = BufReader::new(read_stream);
    let secret = config.pass.as_str();

    let (_, _) = smtp_expect(&mut stream, &mut reader, "", &[220], secret)?;
    let (_, capabilities) =
        smtp_expect(&mut stream, &mut reader, "EHLO zaook.local", &[250], secret)?;

    if !config.user.is_empty() {
        let caps = capabilities.to_ascii_uppercase();
        if caps.contains("PLAIN") && !caps.contains("LOGIN") {
            let token = base64_encode(format!("\0{}\0{}", config.user, config.pass).as_bytes());
            smtp_expect(
                &mut stream,
                &mut reader,
                &format!("AUTH PLAIN {token}"),
                &[235],
                secret,
            )?;
        } else {
            smtp_expect(&mut stream, &mut reader, "AUTH LOGIN", &[334], secret)?;
            smtp_expect(
                &mut stream,
                &mut reader,
                &base64_encode(config.user.as_bytes()),
                &[334],
                secret,
            )?;
            smtp_expect(
                &mut stream,
                &mut reader,
                &base64_encode(config.pass.as_bytes()),
                &[235],
                secret,
            )?;
        }
    }

    smtp_expect(
        &mut stream,
        &mut reader,
        &format!("MAIL FROM:<{}>", config.from),
        &[250],
        secret,
    )?;
    let mut accepted = 0usize;
    for recipient in config
        .to
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if smtp_expect(
            &mut stream,
            &mut reader,
            &format!("RCPT TO:<{recipient}>"),
            &[250, 251],
            secret,
        )
        .is_ok()
        {
            accepted += 1;
        }
    }
    if accepted == 0 {
        return Err("SMTP 所有收件人均被拒绝".to_string());
    }
    smtp_expect(&mut stream, &mut reader, "DATA", &[354], secret)?;

    let body_b64 = base64_encode(body.as_bytes());
    let mut data = String::new();
    data.push_str(&format!("From: <{}>\r\n", config.from));
    data.push_str(&format!("To: <{}>\r\n", config.to.replace(',', ">, <")));
    data.push_str(&format!("Subject: {}\r\n", encode_header(subject)));
    data.push_str("MIME-Version: 1.0\r\n");
    data.push_str("Content-Type: text/plain; charset=UTF-8\r\n");
    data.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    for chunk in body_b64.as_bytes().chunks(76) {
        data.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        data.push_str("\r\n");
    }
    data.push_str(".\r\n");
    stream
        .write_all(data.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("SMTP 发送正文失败: {e}"))?;
    let (code, text) = read_smtp_reply(&mut reader)?;
    if code != 250 {
        return Err(format!(
            "SMTP 正文被拒绝（{code}）：{}",
            sanitize_error(text.trim(), secret)
        ));
    }
    let _ = stream.write_all(b"QUIT\r\n");
    let _ = stream.flush();
    Ok(())
}

fn send_webhook(
    config: &ChannelConfig,
    event: &str,
    message: &Message,
    extra: Option<&Value>,
) -> Result<(), String> {
    let url = config.url.trim();
    let mut payload = json!({
        "source": "zaook",
        "event": event,
        "title": message.title,
        "message": message.body,
    });
    if let Some(extra) = extra
        && let (Some(target), Some(extra)) = (payload.as_object_mut(), extra.as_object())
    {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build(),
    );
    let mut response = match agent
        .post(url)
        .header("Content-Type", "application/json; charset=utf-8")
        .send(payload.to_string().as_str())
    {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(code)) => return Err(format!("HTTP {code}")),
        Err(error) => {
            return Err(sanitize_error(
                &error.to_string().replace(url, "<url>"),
                &config.pass,
            ));
        }
    };
    let status = response.status().as_u16();
    let _ = response.body_mut().read_to_string();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    Ok(())
}

pub fn deliver_channel(
    channel: &NotifyChannel,
    event: &str,
    message: &Message,
    extra: Option<&Value>,
) -> Result<(), String> {
    match channel.kind.as_str() {
        "smtp" => send_smtp(&channel.config, &message.title, &message.body),
        "webhook" => send_webhook(&channel.config, event, message, extra),
        "dashboard" => Ok(()),
        other => Err(format!("不支持的渠道类型：{other}")),
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TestResult {
    pub ok: bool,
    pub error: Option<String>,
}

pub fn test_channel(channel: &NotifyChannel) -> TestResult {
    match deliver_channel(channel, "test", &test_message(), None) {
        Ok(()) => TestResult {
            ok: true,
            error: None,
        },
        Err(error) => TestResult {
            ok: false,
            error: Some(error),
        },
    }
}

// ---------------------------------------------------------------------------
// 事件投递与落库
// ---------------------------------------------------------------------------

pub fn spawn_rule_dispatch(db: Db, events: Vec<RuleEvent>) {
    if events.is_empty() {
        return;
    }
    tokio::spawn(async move {
        dispatch_rule_events(&db, events).await;
    });
}

pub async fn dispatch_rule_events(db: &Db, events: Vec<RuleEvent>) {
    let notify_config = crate::notify::NotifyConfig::load(db).await;
    for event in events {
        if let Err(error) = dispatch_rule_event(db, &notify_config, event).await {
            tracing::warn!(error = %error, "failed to dispatch alert rule event");
        }
    }
}

fn merge_resolution_detail(base: &str, delivery: &Value) -> String {
    let mut root = serde_json::from_str::<Value>(base)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if let Some(map) = root.as_object_mut() {
        map.insert("resolution".to_string(), delivery.clone());
    }
    root.to_string()
}

async fn dispatch_rule_event(
    db: &Db,
    notify_config: &crate::notify::NotifyConfig,
    event: RuleEvent,
) -> Result<(), AppError> {
    let rule = event.rule;
    let event_kind = event.event;
    let message = render_rule_message(&rule, event_kind, event.value);
    let text = format!("{} {}", message.title, message.body);
    let extra = json!({
        "rule": rule.name,
        "rule_id": rule.id,
        "metric": rule.metric,
        "value": event.value,
        "threshold": rule.threshold,
        "level": rule.level,
        "ts": event.ts,
    });

    let open_event = db.latest_open_rule_event(rule.id).await?;
    let (event_id, base_detail, inserted_resolved) = if event_kind == "firing" {
        let id = match &open_event {
            Some(row) => row.id,
            None => {
                db.insert_rule_alert_event(&rule, "firing", event.value, event.ts, "open", &text)
                    .await?
            }
        };
        db.set_alert_rule_triggered(rule.id, event.ts).await?;
        (id, String::new(), false)
    } else {
        match &open_event {
            Some(row) => {
                db.mark_rule_event_resolved(row.id, event.ts).await?;
                (row.id, row.detail.clone(), false)
            }
            None => {
                let id = db
                    .insert_rule_alert_event(
                        &rule,
                        "resolved",
                        event.value,
                        event.ts,
                        "resolved",
                        &text,
                    )
                    .await?;
                (id, String::new(), true)
            }
        }
    };

    let suppressed = crate::notify::suppression_reason(db, notify_config, event.ts).await;
    let mut sent = 0i64;
    let mut errors = Vec::new();
    if suppressed.is_none() {
        let channels = load_channels_decrypted(db).await?;
        let targets: Vec<NotifyChannel> = rule
            .channels
            .iter()
            .filter_map(|id| {
                channels
                    .iter()
                    .find(|channel| channel.id == *id && channel.enabled)
                    .cloned()
            })
            .collect();

        let jobs = targets.into_iter().map(|channel| {
            let message = message.clone();
            let extra = extra.clone();
            async move {
                let name = channel.name.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    deliver_channel(&channel, event_kind, &message, Some(&extra))
                })
                .await;
                let error = match outcome {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error),
                    Err(error) => Some(format!("worker: {error}")),
                };
                (name, error)
            }
        });

        for (name, error) in join_all(jobs).await {
            match error {
                None => sent += 1,
                Some(error) => errors.push(json!({ "channel": name, "error": error })),
            }
        }
    }
    let failed = errors.len() as i64;
    if failed > 0 {
        tracing::warn!(
            rule = %rule.name,
            event = event_kind,
            failed,
            "alert rule notification failed"
        );
    }
    let mut delivery = json!({ "sent": sent, "failed": failed, "errors": errors });
    if let Some(reason) = suppressed
        && let Some(map) = delivery.as_object_mut()
    {
        map.insert("suppressed".to_string(), json!(reason));
    }
    if event_kind == "firing" {
        db.update_rule_event_delivery(
            event_id,
            event.value,
            event.ts,
            &text,
            sent,
            failed,
            &delivery.to_string(),
        )
        .await?;
    } else {
        let detail = if inserted_resolved {
            delivery.to_string()
        } else {
            merge_resolution_detail(&base_detail, &delivery)
        };
        db.update_rule_event_resolution(event_id, event.ts, event.value, sent, failed, &detail)
            .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 校验辅助
// ---------------------------------------------------------------------------

async fn validate_channel_ids(db: &Db, ids: &[i64]) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    let channels = db.list_notify_channels().await?;
    for id in ids {
        if !channels.iter().any(|channel| channel.id == *id) {
            return Err(invalid(
                "alerts_invalid_rule",
                format!("通知渠道 #{id} 不存在"),
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/alerts/rules", get(list_rules).post(create_rule))
        .route(
            "/alerts/rules/{id}",
            get(get_rule).put(update_rule).delete(delete_rule),
        )
        .route("/alerts/channels", get(list_channels).post(create_channel))
        .route(
            "/alerts/channels/{id}",
            get(get_channel).put(update_channel).delete(delete_channel),
        )
        .route("/alerts/channels/{id}/test", post(test_channel_handler))
        .route("/alerts/events", get(list_events))
        .route("/alerts/events/{id}/ack", post(ack_event))
        .route("/alerts/events/{id}", axum::routing::delete(delete_event))
        .route(
            "/alerts/snapshots",
            get(list_snapshots).delete(delete_snapshots),
        )
}

type Reply<T> = Result<Json<ApiResponse<T>>, AppError>;

#[derive(Serialize)]
pub struct RuleList {
    pub items: Vec<AlertRule>,
}

#[derive(Serialize)]
pub struct ChannelList {
    pub items: Vec<ChannelView>,
}

#[derive(Serialize)]
pub struct EventList {
    pub items: Vec<AlertEventRecord>,
}

#[derive(Serialize)]
pub struct SnapshotList {
    pub items: Vec<SnapshotGroup>,
}

async fn list_rules(access: FileAccess) -> Reply<RuleList> {
    let items = access.state.db.list_alert_rules().await?;
    Ok(Json(ApiResponse {
        data: RuleList { items },
    }))
}

async fn get_rule(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<AlertRule> {
    let rule = access
        .state
        .db
        .get_alert_rule(id)
        .await?
        .ok_or_else(|| not_found("alert_rule_not_found", "告警规则不存在"))?;
    Ok(Json(ApiResponse { data: rule }))
}

async fn create_rule(
    access: FileAccess,
    payload: Result<Json<Value>, JsonRejection>,
) -> Reply<AlertRule> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result = async {
        let Json(value) = payload.map_err(bad_request)?;
        let input = RuleInput::parse(&value)?;
        target = input.name.clone();
        detail = input.audit_detail();
        let db = &access.state.db;
        validate_channel_ids(db, &input.channels).await?;
        let rule = db.insert_alert_rule(&input).await?;
        let rules = db.list_alert_rules().await?;
        access.state.metrics.set_alert_rules(rules);
        Ok(rule)
    }
    .await;
    let rule = access
        .audited("alerts.rules.create", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data: rule }))
}

async fn update_rule(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Reply<AlertRule> {
    let started = Instant::now();
    let mut target = format!("alert-rule#{id}");
    let mut detail = json!({ "id": id });
    let result = async {
        let Json(value) = payload.map_err(bad_request)?;
        let input = RuleInput::parse(&value)?;
        target = input.name.clone();
        detail = input.audit_detail();
        let db = &access.state.db;
        validate_channel_ids(db, &input.channels).await?;
        let rule = db
            .update_alert_rule(id, &input)
            .await?
            .ok_or_else(|| not_found("alert_rule_not_found", "告警规则不存在"))?;
        let rules = db.list_alert_rules().await?;
        access.state.metrics.set_alert_rules(rules);
        Ok(rule)
    }
    .await;
    let rule = access
        .audited("alerts.rules.update", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data: rule }))
}

async fn delete_rule(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let mut target = format!("alert-rule#{id}");
    let mut detail = json!({ "id": id });
    let result = async {
        let db = &access.state.db;
        let existing = db
            .get_alert_rule(id)
            .await?
            .ok_or_else(|| not_found("alert_rule_not_found", "告警规则不存在"))?;
        target = existing.name.clone();
        detail["name"] = json!(existing.name);
        if !db.delete_alert_rule(id).await? {
            return Err(not_found("alert_rule_not_found", "告警规则不存在"));
        }
        let rules = db.list_alert_rules().await?;
        access.state.metrics.set_alert_rules(rules);
        Ok(json!({ "ok": true }))
    }
    .await;
    let data = access
        .audited("alerts.rules.delete", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn list_channels(access: FileAccess) -> Reply<ChannelList> {
    let mut channels = access.state.db.list_notify_channels().await?;
    let mut items = Vec::with_capacity(channels.len());
    for channel in &mut channels {
        decrypt_channel_pass(&access.state.db, channel)?;
        items.push(ChannelView::from(&*channel));
    }
    Ok(Json(ApiResponse {
        data: ChannelList { items },
    }))
}

async fn get_channel(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<ChannelView> {
    let mut channel = access
        .state
        .db
        .get_notify_channel(id)
        .await?
        .ok_or_else(|| not_found("notify_channel_not_found", "通知渠道不存在"))?;
    decrypt_channel_pass(&access.state.db, &mut channel)?;
    Ok(Json(ApiResponse {
        data: ChannelView::from(&channel),
    }))
}

async fn create_channel(
    access: FileAccess,
    payload: Result<Json<Value>, JsonRejection>,
) -> Reply<ChannelView> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result = async {
        let Json(value) = payload.map_err(bad_request)?;
        let input = ChannelInput::parse(&value)?;
        let config = encrypt_channel_pass(&access.state.db, &input.normalized_config())?;
        target = input.name.clone();
        detail = input.audit_detail(&config);
        let mut channel = access
            .state
            .db
            .insert_notify_channel(&input.name, &input.kind, input.enabled, &config)
            .await?;
        decrypt_channel_pass(&access.state.db, &mut channel)?;
        Ok(ChannelView::from(&channel))
    }
    .await;
    let view = access
        .audited("alerts.channels.create", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data: view }))
}

async fn update_channel(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Reply<ChannelView> {
    let started = Instant::now();
    let mut target = format!("notify-channel#{id}");
    let mut detail = json!({ "id": id });
    let result = async {
        let Json(value) = payload.map_err(bad_request)?;
        let input = ChannelInput::parse(&value)?;
        let db = &access.state.db;
        let existing = db
            .get_notify_channel(id)
            .await?
            .ok_or_else(|| not_found("notify_channel_not_found", "通知渠道不存在"))?;
        let preserve = input.kind == existing.kind
            && (input.config.pass.is_empty() || input.config.pass == "***");
        let mut config = input.normalized_config();
        if preserve {
            config.pass = existing.config.pass.clone();
        } else {
            config = encrypt_channel_pass(db, &config)?;
        }
        target = input.name.clone();
        detail = input.audit_detail(&config);
        let mut channel = db
            .update_notify_channel(id, &input.name, &input.kind, input.enabled, &config)
            .await?
            .ok_or_else(|| not_found("notify_channel_not_found", "通知渠道不存在"))?;
        decrypt_channel_pass(db, &mut channel)?;
        Ok(ChannelView::from(&channel))
    }
    .await;
    let view = access
        .audited("alerts.channels.update", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data: view }))
}

async fn delete_channel(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let mut target = format!("notify-channel#{id}");
    let mut detail = json!({ "id": id });
    let result = async {
        let db = &access.state.db;
        let existing = db
            .get_notify_channel(id)
            .await?
            .ok_or_else(|| not_found("notify_channel_not_found", "通知渠道不存在"))?;
        target = existing.name.clone();
        detail["name"] = json!(existing.name);
        detail["kind"] = json!(existing.kind);
        if !db.delete_notify_channel(id).await? {
            return Err(not_found("notify_channel_not_found", "通知渠道不存在"));
        }
        Ok(json!({ "ok": true }))
    }
    .await;
    let data = access
        .audited("alerts.channels.delete", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn test_channel_handler(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Reply<TestResult> {
    let started = Instant::now();
    let mut target = format!("notify-channel#{id}");
    let mut detail = json!({ "id": id });
    let result = async {
        let mut channel = access
            .state
            .db
            .get_notify_channel(id)
            .await?
            .ok_or_else(|| not_found("notify_channel_not_found", "通知渠道不存在"))?;
        decrypt_channel_pass(&access.state.db, &mut channel)?;
        target = channel.name.clone();
        detail["name"] = json!(channel.name);
        detail["kind"] = json!(channel.kind);
        let outcome = tokio::task::spawn_blocking(move || test_channel(&channel))
            .await
            .unwrap_or_else(|e| TestResult {
                ok: false,
                error: Some(format!("worker: {e}")),
            });
        detail["ok"] = json!(outcome.ok);
        if let Some(error) = &outcome.error {
            detail["error"] = json!(error);
        }
        Ok(outcome)
    }
    .await;
    let outcome = access
        .audited("alerts.channels.test", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data: outcome }))
}

#[derive(Deserialize)]
pub struct EventsQuery {
    status: Option<String>,
    level: Option<String>,
    metric: Option<String>,
    rule_id: Option<i64>,
    limit: Option<usize>,
}

fn normalized_filter(
    value: Option<String>,
    allowed: &[&str],
    name: &str,
) -> Result<Option<String>, AppError> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let v = raw.trim().to_ascii_lowercase();
            if v.is_empty() || v == "all" {
                return Ok(None);
            }
            if !allowed.contains(&v.as_str()) {
                return Err(invalid(
                    "alerts_invalid_filter",
                    format!("不支持的{name}筛选值：{v}"),
                ));
            }
            Ok(Some(v))
        }
    }
}

async fn list_events(access: FileAccess, Query(query): Query<EventsQuery>) -> Reply<EventList> {
    let status = normalized_filter(query.status, &["open", "resolved"], "状态")?;
    let level = normalized_filter(query.level, &LEVELS, "级别")?;
    let metric = normalized_filter(query.metric, &METRICS, "指标")?;
    let items = access
        .state
        .db
        .list_alert_events_filtered(
            status.as_deref(),
            level.as_deref(),
            metric.as_deref(),
            query.rule_id,
            query.limit.unwrap_or(100),
        )
        .await?;
    Ok(Json(ApiResponse {
        data: EventList { items },
    }))
}

async fn ack_event(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let target = format!("alert-event#{id}");
    let mut detail = json!({ "id": id });
    let result = async {
        let db = &access.state.db;
        let event = db
            .get_alert_event(id)
            .await?
            .ok_or_else(|| not_found("alert_event_not_found", "告警记录不存在"))?;
        detail["rule_id"] = json!(event.rule_id);
        detail["metric"] = json!(event.metric);
        detail["level"] = json!(event.level);
        let updated = db.ack_alert_event(id, now_unix()).await?;
        Ok(json!({ "ok": true, "updated": updated }))
    }
    .await;
    let data = access
        .audited("alerts.events.ack", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn delete_event(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<Value> {
    let started = Instant::now();
    let target = format!("alert-event#{id}");
    let mut detail = json!({ "id": id });
    let result = async {
        let db = &access.state.db;
        let event = db
            .get_alert_event(id)
            .await?
            .ok_or_else(|| not_found("alert_event_not_found", "告警记录不存在"))?;
        detail["rule_id"] = json!(event.rule_id);
        detail["metric"] = json!(event.metric);
        if !db.delete_alert_event(id).await? {
            return Err(not_found("alert_event_not_found", "告警记录不存在"));
        }
        Ok(json!({ "ok": true }))
    }
    .await;
    let data = access
        .audited("alerts.events.delete", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Deserialize)]
pub struct SnapshotsQuery {
    limit: Option<usize>,
    from_ts: Option<i64>,
    to_ts: Option<i64>,
}

async fn list_snapshots(
    access: FileAccess,
    Query(query): Query<SnapshotsQuery>,
) -> Reply<SnapshotList> {
    let to_ts = query.to_ts.unwrap_or_else(now_unix);
    let from_ts = query.from_ts.unwrap_or(to_ts - 86_400);
    let frames = query.limit.unwrap_or(12).clamp(1, 100);
    let rows = access
        .state
        .db
        .list_process_snapshots(from_ts, to_ts, frames)
        .await?;
    let mut items: Vec<SnapshotGroup> = Vec::new();
    for row in rows {
        match items.last_mut() {
            Some(group) if group.ts == row.ts => group.procs.push(row),
            _ => items.push(SnapshotGroup {
                ts: row.ts,
                procs: vec![row],
            }),
        }
    }
    Ok(Json(ApiResponse {
        data: SnapshotList { items },
    }))
}

#[derive(Deserialize)]
pub struct SnapshotsDeleteQuery {
    before_ts: Option<i64>,
}

async fn delete_snapshots(
    access: FileAccess,
    Query(query): Query<SnapshotsDeleteQuery>,
) -> Reply<Value> {
    let started = Instant::now();
    let detail = json!({ "before_ts": query.before_ts });
    let result = async {
        let deleted = access
            .state
            .db
            .delete_process_snapshots(query.before_ts)
            .await?;
        Ok(json!({ "ok": true, "deleted": deleted }))
    }
    .await;
    let data = access
        .audited(
            "alerts.snapshots.delete",
            "process-snapshots",
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{CpuSample, FsUsageSample, LoadSample, MemorySample, NetIoSample};

    fn sample(ts: i64) -> Sample {
        Sample {
            timestamp_ms: (ts * 1000) as u64,
            uptime_seconds: 100,
            cpu: CpuSample {
                usage_pct: Some(10.0),
                per_core_pct: vec![],
                logical_cores: 2,
                freq_mhz: vec![],
            },
            memory: MemorySample {
                total_bytes: 1000,
                used_bytes: 100,
                available_bytes: 900,
                free_bytes: 800,
                buffers_bytes: 0,
                cached_bytes: 0,
                swap_total_bytes: 0,
                swap_used_bytes: 0,
                swap_free_bytes: 0,
            },
            load: LoadSample {
                one: 0.5,
                five: 0.4,
                fifteen: 0.3,
                running: 1,
                total: 100,
            },
            disks: vec![],
            networks: vec![],
            filesystems: vec![],
            degraded: vec![],
        }
    }

    fn rule(id: i64, metric: &str, operator: &str, threshold: f64, duration: i64) -> AlertRule {
        AlertRule {
            id,
            name: format!("rule-{id}"),
            metric: metric.to_string(),
            operator: operator.to_string(),
            threshold,
            duration_sec: duration,
            level: "warning".to_string(),
            enabled: true,
            channels: vec![],
            last_triggered_at: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn parses_and_validates_rules_and_channels() {
        let input = RuleInput::parse(&json!({
            "name": " cpu high ",
            "metric": "CPU",
            "operator": "GT",
            "threshold": 90,
            "duration_sec": 30,
            "level": "critical",
            "enabled": true,
            "channels": [2, 1, 2]
        }))
        .unwrap();
        assert_eq!(input.name, "cpu high");
        assert_eq!(input.metric, "cpu");
        assert_eq!(input.operator, "gt");
        assert_eq!(input.channels, vec![1, 2]);

        for bad in [
            json!({"name": "", "metric": "cpu", "operator": "gt", "threshold": 90}),
            json!({"name": "x", "metric": "gpu", "operator": "gt", "threshold": 90}),
            json!({"name": "x", "metric": "cpu", "operator": "ge", "threshold": 90}),
            json!({"name": "x", "metric": "cpu", "operator": "gt", "threshold": 101}),
            json!({"name": "x", "metric": "net", "operator": "gt", "threshold": -1}),
            json!({"name": "x", "metric": "cpu", "operator": "gt", "threshold": 90, "duration_sec": 86401}),
            json!({"name": "x", "metric": "cpu", "operator": "gt", "threshold": 90, "level": "fatal"}),
        ] {
            assert!(RuleInput::parse(&bad).is_err(), "should reject {bad}");
        }

        let smtp = ChannelInput::parse(&json!({
            "name": " mail ",
            "kind": "smtp",
            "config": {
                "host": "smtp.example.com",
                "port": 25,
                "user": "ops",
                "pass": "secret",
                "from": "ops@example.com",
                "to": "a@example.com, b@example.com"
            }
        }))
        .unwrap();
        assert_eq!(smtp.name, "mail");
        assert!(smtp.validate().is_ok());
        let view = ChannelView::from(&NotifyChannel {
            id: 1,
            name: smtp.name.clone(),
            kind: smtp.kind.clone(),
            enabled: true,
            config: smtp.normalized_config(),
            created_at: 0,
            updated_at: 0,
        });
        assert!(view.has_password);
        assert!(!view.config.to_string().contains("secret"));
        assert!(view.config.get("pass").is_none());

        assert!(
            ChannelInput::parse(&json!({
                "name": "hook",
                "kind": "webhook",
                "config": {"url": "ftp://example.com"}
            }))
            .is_err()
        );
        assert!(
            ChannelInput::parse(&json!({
                "name": "mail",
                "kind": "smtp",
                "config": {"host": "smtp.example.com", "port": 25, "from": "bad", "to": "a@example.com"}
            }))
            .is_err()
        );
    }

    #[test]
    fn metric_values_cover_all_metrics() {
        let mut s = sample(10);
        s.cpu.usage_pct = Some(42.0);
        s.memory.used_bytes = 900;
        s.memory.total_bytes = 1000;
        s.filesystems = vec![
            FsUsageSample {
                device: "a".into(),
                mount_point: "/".into(),
                fs_type: "ext4".into(),
                total_bytes: 100,
                used_bytes: 50,
                avail_bytes: 50,
                usage_pct: 50.0,
            },
            FsUsageSample {
                device: "b".into(),
                mount_point: "/data".into(),
                fs_type: "ext4".into(),
                total_bytes: 100,
                used_bytes: 80,
                avail_bytes: 20,
                usage_pct: 80.0,
            },
        ];
        s.networks = vec![NetIoSample {
            interface: "eth0".into(),
            operstate: "up".into(),
            rx_bytes_per_sec: Some(2048.0),
            tx_bytes_per_sec: Some(1024.0),
            total_rx_bytes: 0,
            total_tx_bytes: 0,
        }];
        assert_eq!(metric_value("cpu", &s, None), Some(42.0));
        assert_eq!(metric_value("mem", &s, None), Some(90.0));
        assert_eq!(metric_value("disk", &s, None), Some(80.0));
        assert_eq!(metric_value("net", &s, None), Some(3.0));
        assert_eq!(metric_value("load", &s, None), Some(0.5));
        assert_eq!(metric_value("process", &s, Some(77.0)), Some(77.0));
        assert_eq!(metric_value("process", &s, None), None);
        assert!(is_breach("gt", 90.1, 90.0));
        assert!(!is_breach("gt", 90.0, 90.0));
        assert!(is_breach("lt", 9.9, 10.0));
        assert!(!is_breach("lt", 10.0, 10.0));
    }

    #[test]
    fn engine_requires_duration_respects_silence_and_emits_resolved() {
        let mut engine = RuleEngine::default();
        engine.set_rules(vec![rule(1, "cpu", "gt", 90.0, 60)]);
        let mut s = sample(100);
        s.cpu.usage_pct = Some(95.0);
        engine.observe(&s);
        assert!(engine.take_events(100, 300).is_empty());
        s.timestamp_ms = 159_000;
        engine.observe(&s);
        assert!(engine.take_events(159, 300).is_empty());
        s.timestamp_ms = 160_000;
        engine.observe(&s);
        let events = engine.take_events(160, 300);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, "firing");
        assert_eq!(events[0].value, 95.0);

        // 静默期内不重复，超过静默期后再次提醒。
        s.timestamp_ms = 200_000;
        engine.observe(&s);
        assert!(engine.take_events(200, 300).is_empty());
        s.timestamp_ms = 460_000;
        engine.observe(&s);
        let events = engine.take_events(460, 300);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, "firing");

        // 恢复后输出 resolved，且只输出一次。
        s.timestamp_ms = 470_000;
        s.cpu.usage_pct = Some(10.0);
        engine.observe(&s);
        let events = engine.take_events(470, 300);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, "resolved");
        assert!(engine.take_events(480, 300).is_empty());
    }

    #[test]
    fn engine_supports_lt_and_process_metric() {
        let mut engine = RuleEngine::default();
        engine.set_rules(vec![
            rule(1, "load", "lt", 1.0, 0),
            rule(2, "process", "gt", 80.0, 0),
        ]);
        let s = sample(10);
        engine.observe(&s);
        let events = engine.take_events(10, 0);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].rule.id, 1);
        assert_eq!(events[0].event, "firing");

        engine.set_process_cpu(10, Some(95.0));
        let events = engine.take_events(10, 0);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].rule.id, 2);
    }

    #[test]
    fn renders_rule_messages() {
        let mut r = rule(1, "cpu", "gt", 90.0, 30);
        r.level = "critical".into();
        let firing = render_rule_message(&r, "firing", 95.2);
        assert!(firing.title.contains("严重"));
        assert!(firing.body.contains("95.2%"));
        assert!(firing.body.contains("高于阈值 90.0%"));
        let resolved = render_rule_message(&r, "resolved", 12.0);
        assert!(resolved.title.contains("恢复"));
        assert!(resolved.body.contains("12.0%"));
    }

    #[tokio::test]
    async fn smtp_client_sends_auth_and_message_to_mock_server() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            write.write_all(b"220 mock smtp\r\n").await.unwrap();
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                lines.push(trimmed.to_string());
                if trimmed.starts_with("EHLO") {
                    write
                        .write_all(b"250-mock\r\n250-AUTH LOGIN PLAIN\r\n250 OK\r\n")
                        .await
                        .unwrap();
                } else if trimmed == "AUTH LOGIN" {
                    write.write_all(b"334 VXNlcm5hbWU6\r\n").await.unwrap();
                } else if lines.last().map(|l| l.as_str()) == Some("b3Bz") {
                    write.write_all(b"334 UGFzc3dvcmQ6\r\n").await.unwrap();
                } else if lines.last().map(|l| l.as_str()) == Some("c2VjcmV0") {
                    write.write_all(b"235 ok\r\n").await.unwrap();
                } else if trimmed.starts_with("MAIL FROM") || trimmed.starts_with("RCPT TO") {
                    write.write_all(b"250 ok\r\n").await.unwrap();
                } else if trimmed == "DATA" {
                    write.write_all(b"354 go\r\n").await.unwrap();
                } else if trimmed == "." {
                    write.write_all(b"250 queued\r\n").await.unwrap();
                } else if trimmed == "QUIT" {
                    break;
                }
            }
            lines.join("\n")
        });

        let config = ChannelConfig {
            host: "127.0.0.1".into(),
            port: addr.port(),
            user: "ops".into(),
            pass: "secret".into(),
            from: "ops@example.com".into(),
            to: "a@example.com,b@example.com".into(),
            url: String::new(),
        };
        let outcome =
            tokio::task::spawn_blocking(move || send_smtp(&config, "测试主题", "正文内容"))
                .await
                .unwrap();
        assert_eq!(outcome, Ok(()));
        let transcript = server.await.unwrap();
        assert!(transcript.contains("AUTH LOGIN"));
        assert!(transcript.contains("MAIL FROM:<ops@example.com>"));
        assert!(transcript.contains("RCPT TO:<a@example.com>"));
        assert!(transcript.contains("RCPT TO:<b@example.com>"));
        assert!(transcript.contains("Subject: =?UTF-8?B?"));
    }

    #[tokio::test]
    async fn webhook_delivery_posts_json_and_reports_http_errors() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let mut buf = [0u8; 2048];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&data[..pos]);
                    let len = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if data.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
            String::from_utf8_lossy(&data).to_string()
        });
        let channel = NotifyChannel {
            id: 1,
            name: "hook".into(),
            kind: "webhook".into(),
            enabled: true,
            config: ChannelConfig {
                url: format!("http://{addr}/hook"),
                ..Default::default()
            },
            created_at: 0,
            updated_at: 0,
        };
        let message = test_message();
        let outcome =
            tokio::task::spawn_blocking(move || deliver_channel(&channel, "test", &message, None))
                .await
                .unwrap();
        assert_eq!(outcome, Ok(()));
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /hook HTTP/1.1"));
        assert!(request.contains("\"source\":\"zaook\""));
        assert!(request.contains("\"event\":\"test\""));
    }

    #[tokio::test]
    async fn db_rule_channel_event_and_snapshot_roundtrip() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let input = RuleInput::parse(&json!({
            "name": "cpu high",
            "metric": "cpu",
            "operator": "gt",
            "threshold": 90,
            "duration_sec": 30,
            "level": "warning",
            "enabled": true,
            "channels": []
        }))
        .unwrap();
        let rule = db.insert_alert_rule(&input).await.unwrap();
        assert_eq!(rule.name, "cpu high");
        let updated = db
            .update_alert_rule(
                rule.id,
                &RuleInput::parse(&json!({
                    "name": "cpu high 2",
                    "metric": "cpu",
                    "operator": "gt",
                    "threshold": 85,
                    "duration_sec": 10,
                    "level": "critical",
                    "enabled": false,
                    "channels": []
                }))
                .unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.threshold, 85.0);
        assert!(!updated.enabled);
        assert_eq!(db.list_alert_rules().await.unwrap().len(), 1);

        let cfg = ChannelConfig {
            host: "smtp.example.com".into(),
            port: 25,
            user: "ops".into(),
            pass: "secret".into(),
            from: "ops@example.com".into(),
            to: "a@example.com".into(),
            url: String::new(),
        };
        let channel = db
            .insert_notify_channel("mail", "smtp", true, &cfg)
            .await
            .unwrap();
        assert_eq!(channel.config.pass, "secret");
        assert_eq!(db.list_notify_channels().await.unwrap().len(), 1);
        assert!(db.delete_notify_channel(channel.id).await.unwrap());

        let event_id = db
            .insert_rule_alert_event(&updated, "firing", 95.0, 1000, "open", "title body")
            .await
            .unwrap();
        assert!(db.latest_open_rule_event(rule.id).await.unwrap().is_some());
        db.update_rule_event_delivery(event_id, 96.0, 1010, "title body 2", 1, 0, "{}")
            .await
            .unwrap();
        db.mark_rule_event_resolved(event_id, 1020).await.unwrap();
        let events = db
            .list_alert_events_filtered(
                Some("resolved"),
                Some("critical"),
                Some("cpu"),
                Some(rule.id),
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, "resolved");
        assert_eq!(events[0].resolved_at, Some(1020));
        assert_eq!(events[0].rule_name, "cpu high 2");

        db.insert_process_snapshots(
            2000,
            &[ProcessSnapshotRow {
                ts: 2000,
                pid: 42,
                name: "nginx".into(),
                cpu: 12.5,
                mem: 3.2,
                cmd: "nginx -g daemon off".into(),
            }],
        )
        .await
        .unwrap();
        let rows = db.list_process_snapshots(0, 3000, 5).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cmd, "nginx -g daemon off");
        assert_eq!(db.delete_process_snapshots(Some(3000)).await.unwrap(), 1);
        assert!(db.delete_alert_rule(rule.id).await.unwrap());
        assert!(db.delete_alert_event(event_id).await.unwrap());
    }

    #[tokio::test]
    async fn legacy_plaintext_channel_passwords_are_encrypted_in_place() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let config = ChannelConfig {
            host: "smtp.example.com".into(),
            port: 25,
            user: "ops".into(),
            pass: "legacy-smtp-pass".into(),
            from: "ops@example.com".into(),
            to: "a@example.com".into(),
            url: String::new(),
        };
        let channel = db
            .insert_notify_channel("legacy", "smtp", true, &config)
            .await
            .unwrap();
        let secrets = crate::secret::SecretStore::from_hex(&"11".repeat(32)).unwrap();
        encrypt_legacy_channel_passwords(&db, &secrets)
            .await
            .unwrap();
        let stored = db.get_notify_channel(channel.id).await.unwrap().unwrap();
        assert!(stored.config.pass.starts_with("v1:"));
        assert!(!stored.config.pass.contains("legacy-smtp-pass"));
        assert_eq!(
            secrets.decrypt(&stored.config.pass).unwrap(),
            "legacy-smtp-pass"
        );
        // 再次迁移应保持幂等。
        encrypt_legacy_channel_passwords(&db, &secrets)
            .await
            .unwrap();
        let again = db.get_notify_channel(channel.id).await.unwrap().unwrap();
        assert_eq!(again.config.pass, stored.config.pass);
    }

    #[tokio::test]
    async fn alerts_api_crud_masks_secrets_and_writes_audit() {
        use crate::{
            api::AppState, api_router, auth::sha256_hex, config::Config, metrics::MetricsHub,
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        async fn send(
            addr: std::net::SocketAddr,
            method: &str,
            path: &str,
            body: &str,
        ) -> (u16, Value, String) {
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let headers = if method == "GET" {
                "Cookie: zaook_session=session\r\n"
            } else {
                "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n"
            };
            let req = format!(
                "{method} /api/v1{path} HTTP/1.1\r\nHost: localhost\r\n{headers}\
                 Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            let (head, data) = response.split_once("\r\n\r\n").unwrap();
            let status = head
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            let value = serde_json::from_str(data).unwrap_or(Value::Null);
            (status, value, data.to_string())
        }

        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let now = now_unix();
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
        let root =
            std::env::temp_dir().join(format!("zaook-alert-api-{}", crate::auth::random_hex(8)));
        let mut cfg = Config::default();
        cfg.storage.db_path = root.join("zaook.db");
        let state = AppState::new(cfg, "zaook.toml".into(), db.clone(), MetricsHub::new())
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = api_router(state.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        // 渠道：密码不回显，审计也不落明文。
        let (status, created, raw) = send(
            addr,
            "POST",
            "/alerts/channels",
            &json!({
                "name": "mail",
                "kind": "smtp",
                "enabled": true,
                "config": {
                    "host": "smtp.example.com",
                    "port": 25,
                    "user": "ops",
                    "pass": "smtp-secret",
                    "from": "ops@example.com",
                    "to": "a@example.com"
                }
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(created["data"]["has_password"], true);
        assert!(!raw.contains("smtp-secret"));
        let smtp_id = created["data"]["id"].as_i64().unwrap();
        let (status, listed, raw) = send(addr, "GET", "/alerts/channels", "").await;
        assert_eq!(status, 200);
        assert_eq!(listed["data"]["items"].as_array().unwrap().len(), 1);
        assert!(!raw.contains("smtp-secret"));

        // SMTP 密码落库必须为密文，且接口更新时省略密码不会丢失原值。
        let raw_config: String = db
            .with_conn(move |c| {
                Ok(c.query_row(
                    "SELECT config_json FROM notify_channels WHERE id = ?1",
                    [smtp_id],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(raw_config.contains("\"pass\":\"v1:"));
        assert!(!raw_config.contains("smtp-secret"));
        let stored: ChannelConfig = serde_json::from_str(&raw_config).unwrap();
        assert_eq!(
            db.secret_store().unwrap().decrypt(&stored.pass).unwrap(),
            "smtp-secret"
        );
        let (status, updated, raw) = send(
            addr,
            "PUT",
            &format!("/alerts/channels/{smtp_id}"),
            &json!({
                "name": "mail",
                "kind": "smtp",
                "enabled": true,
                "config": {
                    "host": "smtp.example.com",
                    "port": 25,
                    "user": "ops",
                    "pass": "***",
                    "from": "ops@example.com",
                    "to": "a@example.com"
                }
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(updated["data"]["has_password"], true);
        assert!(!raw.contains("smtp-secret"));
        let raw_config: String = db
            .with_conn(move |c| {
                Ok(c.query_row(
                    "SELECT config_json FROM notify_channels WHERE id = ?1",
                    [smtp_id],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(!raw_config.contains("smtp-secret"));
        let stored: ChannelConfig = serde_json::from_str(&raw_config).unwrap();
        assert_eq!(
            db.secret_store().unwrap().decrypt(&stored.pass).unwrap(),
            "smtp-secret"
        );

        // Webhook URL 同样加密落库，但接口返回明文供管理员编辑。
        let hook_url = "http://127.0.0.1:9/hook-secret-token";
        let (status, hook, raw) = send(
            addr,
            "POST",
            "/alerts/channels",
            &json!({
                "name": "hook",
                "kind": "webhook",
                "enabled": true,
                "config": { "url": hook_url }
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(hook["data"]["config"]["url"], hook_url);
        let hook_id = hook["data"]["id"].as_i64().unwrap();
        let hook_raw: String = db
            .with_conn(move |c| {
                Ok(c.query_row(
                    "SELECT config_json FROM notify_channels WHERE id = ?1",
                    [hook_id],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(hook_raw.contains("\"url\":\"v1:"));
        assert!(!hook_raw.contains("hook-secret-token"));
        let (status, listed, raw) = send(addr, "GET", "/alerts/channels", "").await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(listed["data"]["items"].as_array().unwrap().len(), 2);
        assert!(raw.contains(hook_url));
        let (status, _, raw) =
            send(addr, "DELETE", &format!("/alerts/channels/{hook_id}"), "").await;
        assert_eq!(status, 200, "{raw}");

        // 站内仪表盘渠道可直接测试成功。
        let (status, dash, raw) = send(
            addr,
            "POST",
            "/alerts/channels",
            &json!({
                "name": "dash",
                "kind": "dashboard",
                "enabled": true,
                "config": {}
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        let dash_id = dash["data"]["id"].as_i64().unwrap();
        let (status, tested, raw) = send(
            addr,
            "POST",
            &format!("/alerts/channels/{dash_id}/test"),
            "{}",
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(tested["data"]["ok"], true);

        // 规则 CRUD。
        let (status, rule, raw) = send(
            addr,
            "POST",
            "/alerts/rules",
            &json!({
                "name": "cpu high",
                "metric": "cpu",
                "operator": "gt",
                "threshold": 90,
                "duration_sec": 30,
                "level": "critical",
                "enabled": true,
                "channels": [dash_id, smtp_id]
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        let rule_id = rule["data"]["id"].as_i64().unwrap();
        assert_eq!(rule["data"]["channels"], json!([smtp_id, dash_id]));
        let (status, listed, raw) = send(addr, "GET", "/alerts/rules", "").await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(listed["data"]["items"].as_array().unwrap().len(), 1);
        let (status, updated, raw) = send(
            addr,
            "PUT",
            &format!("/alerts/rules/{rule_id}"),
            &json!({
                "name": "cpu high",
                "metric": "cpu",
                "operator": "gt",
                "threshold": 85,
                "duration_sec": 10,
                "level": "warning",
                "enabled": true,
                "channels": []
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(updated["data"]["threshold"], 85.0);

        // 告警记录：触发、筛选、确认、删除。
        let stored_rule = db.get_alert_rule(rule_id).await.unwrap().unwrap();
        let event_id = db
            .insert_rule_alert_event(&stored_rule, "firing", 95.0, now, "open", "title body")
            .await
            .unwrap();
        let (status, events, raw) = send(
            addr,
            "GET",
            "/alerts/events?status=open&level=warning&metric=cpu",
            "",
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(events["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(events["data"]["items"][0]["status"], "open");
        let (status, acked, raw) = send(
            addr,
            "POST",
            &format!("/alerts/events/{event_id}/ack"),
            "{}",
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(acked["data"]["updated"], true);
        let (status, events, raw) = send(addr, "GET", "/alerts/events?status=resolved", "").await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(events["data"]["items"].as_array().unwrap().len(), 1);
        let (status, _, raw) =
            send(addr, "DELETE", &format!("/alerts/events/{event_id}"), "").await;
        assert_eq!(status, 200, "{raw}");

        // 进程快照：写入后可按时间窗口读取与清理。
        db.insert_process_snapshots(
            now,
            &[ProcessSnapshotRow {
                ts: now,
                pid: 42,
                name: "nginx".into(),
                cpu: 12.5,
                mem: 3.2,
                cmd: "nginx -g daemon off".into(),
            }],
        )
        .await
        .unwrap();
        let (status, snaps, raw) = send(addr, "GET", "/alerts/snapshots?limit=5", "").await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(snaps["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(
            snaps["data"]["items"][0]["procs"][0]["cmd"],
            "nginx -g daemon off"
        );
        let (status, deleted, raw) = send(
            addr,
            "DELETE",
            &format!("/alerts/snapshots?before_ts={}", now + 1),
            "",
        )
        .await;
        assert_eq!(status, 200, "{raw}");
        assert_eq!(deleted["data"]["deleted"], 1);

        let (status, _, raw) = send(addr, "DELETE", &format!("/alerts/rules/{rule_id}"), "").await;
        assert_eq!(status, 200, "{raw}");
        let (status, _, raw) =
            send(addr, "DELETE", &format!("/alerts/channels/{dash_id}"), "").await;
        assert_eq!(status, 200, "{raw}");

        // 所有写操作均写入审计，且不泄露 SMTP 密码。
        let (logs, total) = db.list_audit(1, 100, Some("alerts.".into())).await.unwrap();
        assert!(total >= 8, "expected alert audits, got {total}");
        let actions: Vec<&str> = logs.iter().map(|log| log.action.as_str()).collect();
        for expected in [
            "alerts.channels.create",
            "alerts.channels.test",
            "alerts.rules.create",
            "alerts.rules.update",
            "alerts.events.ack",
            "alerts.events.delete",
            "alerts.snapshots.delete",
            "alerts.rules.delete",
            "alerts.channels.delete",
        ] {
            assert!(actions.contains(&expected), "missing audit {expected}");
        }
        assert!(logs.iter().all(|log| !log.detail.contains("smtp-secret")));
        let _ = std::fs::remove_dir_all(root);
    }
}
