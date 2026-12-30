//! 告警通知：多通道推送、消息渲染、投递与事件历史。

use std::{collections::HashSet, io, time::Duration};

use axum::http::StatusCode;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{db::Db, error::AppError};

pub const CONFIG_KEY: &str = "alerts.notify";
pub const MAX_CHANNELS: usize = 16;
const MAX_TEXT_CHARS: usize = 512;
const MAX_URL_CHARS: usize = 2048;
const MAX_EVENTS_PER_BATCH: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: u64 = 64 * 1024;

pub fn invalid_config() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "invalid_notify_config",
        rust_i18n::t!("notify.invalid_config").to_string(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Webhook,
    Telegram,
    Dingtalk,
    Feishu,
    Wecom,
    Ntfy,
    Gotify,
    Bark,
    Serverchan,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Telegram => "telegram",
            Self::Dingtalk => "dingtalk",
            Self::Feishu => "feishu",
            Self::Wecom => "wecom",
            Self::Ntfy => "ntfy",
            Self::Gotify => "gotify",
            Self::Bark => "bark",
            Self::Serverchan => "serverchan",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_repeat() -> u32 {
    1800
}

fn default_duration() -> u32 {
    60
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub kind: ChannelKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub target: String,
}

impl Channel {
    fn normalize(&mut self) {
        for field in [
            &mut self.id,
            &mut self.name,
            &mut self.url,
            &mut self.token,
            &mut self.target,
        ] {
            field.truncate(field.trim_end().len());
            let prefix = field.len() - field.trim_start().len();
            if prefix != 0 {
                field.drain(..prefix);
            }
        }
    }

    pub fn parse_for_test(value: &Value) -> Result<Self, AppError> {
        let mut channel = Self::deserialize(value).map_err(|_| invalid_config())?;
        channel.normalize();
        if channel.id.is_empty() {
            channel.id = "test".to_owned();
        }
        if channel.name.is_empty() {
            channel.name = channel.kind.as_str().to_owned();
        }
        validate_channel(&channel)?;
        Ok(channel)
    }
}

const UTC8_OFFSET_SECS: i64 = 8 * 3600;
pub const MAX_DAILY_LIMIT: u32 = 10_000;

pub fn parse_hhmm(raw: &str) -> Option<u16> {
    let b = raw.as_bytes();
    if b.len() != 5
        || b[2] != b':'
        || !b[0].is_ascii_digit()
        || !b[1].is_ascii_digit()
        || !b[3].is_ascii_digit()
        || !b[4].is_ascii_digit()
    {
        return None;
    }
    let h = (b[0] - b'0') as u16 * 10 + (b[1] - b'0') as u16;
    let m = (b[3] - b'0') as u16 * 10 + (b[4] - b'0') as u16;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

pub fn utc8_day_start(ts: i64) -> i64 {
    (ts + UTC8_OFFSET_SECS).div_euclid(86_400) * 86_400 - UTC8_OFFSET_SECS
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    #[serde(default = "default_true")]
    pub recovery: bool,
    #[serde(default = "default_repeat")]
    pub repeat_secs: u32,
    #[serde(default = "default_duration")]
    pub duration_secs: u32,
    #[serde(default)]
    pub quiet_enabled: bool,
    #[serde(default)]
    pub quiet_start: String,
    #[serde(default)]
    pub quiet_end: String,
    #[serde(default)]
    pub daily_limit: u32,
    #[serde(default)]
    pub channels: Vec<Channel>,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            recovery: true,
            repeat_secs: default_repeat(),
            duration_secs: default_duration(),
            quiet_enabled: false,
            quiet_start: String::new(),
            quiet_end: String::new(),
            daily_limit: 0,
            channels: Vec::new(),
        }
    }
}

impl NotifyConfig {
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        Self::deserialize(value)
            .map_err(|_| invalid_config())?
            .validated()
    }

    pub fn in_quiet_hours(&self, ts: i64) -> bool {
        if !self.quiet_enabled {
            return false;
        }
        let (Some(start), Some(end)) = (parse_hhmm(&self.quiet_start), parse_hhmm(&self.quiet_end))
        else {
            return false;
        };
        if start == end {
            return false;
        }
        let minute = ((ts + UTC8_OFFSET_SECS).rem_euclid(86_400) / 60) as u16;
        if start < end {
            minute >= start && minute < end
        } else {
            minute >= start || minute < end
        }
    }

    fn validated(mut self) -> Result<Self, AppError> {
        self.quiet_start = self.quiet_start.trim().to_owned();
        self.quiet_end = self.quiet_end.trim().to_owned();
        if self.repeat_secs > 86_400
            || self.duration_secs > 3_600
            || self.daily_limit > MAX_DAILY_LIMIT
            || self.channels.len() > MAX_CHANNELS
        {
            return Err(invalid_config());
        }
        if self.quiet_enabled {
            let (Some(start), Some(end)) =
                (parse_hhmm(&self.quiet_start), parse_hhmm(&self.quiet_end))
            else {
                return Err(invalid_config());
            };
            if start == end {
                return Err(invalid_config());
            }
        } else {
            if !self.quiet_start.is_empty() && parse_hhmm(&self.quiet_start).is_none() {
                return Err(invalid_config());
            }
            if !self.quiet_end.is_empty() && parse_hhmm(&self.quiet_end).is_none() {
                return Err(invalid_config());
            }
        }
        let mut ids = HashSet::with_capacity(self.channels.len());
        for (index, channel) in self.channels.iter_mut().enumerate() {
            channel.normalize();
            if channel.id.is_empty() {
                channel.id = format!("ch{}", index + 1);
            }
            validate_channel(channel)?;
            if !ids.insert(channel.id.as_str()) {
                return Err(invalid_config());
            }
        }
        Ok(self)
    }

    pub async fn load(db: &Db) -> Self {
        match db.get_setting(CONFIG_KEY).await {
            Ok(Some(raw)) => {
                if let Ok(mut config) = serde_json::from_str::<Self>(&raw) {
                    if config.has_encrypted_secrets() {
                        match db.secret_store().and_then(|s| config.decrypt_secrets(&s)) {
                            Ok(()) => {}
                            Err(e) => {
                                tracing::warn!(error = %e, "failed to decrypt alerts.notify, using defaults");
                                return Self::default();
                            }
                        }
                    }
                    if let Ok(config) = config.validated() {
                        return config;
                    }
                }
                tracing::warn!("invalid alerts.notify, using defaults");
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "failed to read alerts.notify, using defaults"),
        }
        Self::default()
    }

    fn has_encrypted_secrets(&self) -> bool {
        self.channels
            .iter()
            .any(|c| c.token.starts_with("v1:") || c.url.starts_with("v1:"))
    }

    pub(crate) fn has_plaintext_secrets(&self) -> bool {
        self.channels.iter().any(|c| {
            (!c.token.is_empty() && !c.token.starts_with("v1:"))
                || (!c.url.is_empty() && !c.url.starts_with("v1:"))
        })
    }

    pub fn encrypt_secrets(
        &mut self,
        secrets: &crate::secret::SecretStore,
    ) -> Result<(), AppError> {
        for channel in &mut self.channels {
            for field in [&mut channel.token, &mut channel.url] {
                if !field.is_empty() && !field.starts_with("v1:") {
                    *field = secrets.encrypt(field)?;
                }
            }
        }
        Ok(())
    }

    pub fn decrypt_secrets(
        &mut self,
        secrets: &crate::secret::SecretStore,
    ) -> Result<(), AppError> {
        for channel in &mut self.channels {
            for field in [&mut channel.token, &mut channel.url] {
                if field.starts_with("v1:") {
                    *field = secrets.decrypt(field)?;
                }
            }
        }
        Ok(())
    }
}

/// 启动时将历史明文通知 token / URL 迁移为加密格式；幂等。
pub(crate) async fn encrypt_legacy_notify_config(
    db: &Db,
    secrets: &crate::secret::SecretStore,
) -> Result<(), AppError> {
    let Some(raw) = db.get_setting(CONFIG_KEY).await? else {
        return Ok(());
    };
    let Ok(mut config) = serde_json::from_str::<NotifyConfig>(&raw) else {
        return Ok(());
    };
    if !config.has_plaintext_secrets() {
        return Ok(());
    }
    config.encrypt_secrets(secrets)?;
    let encoded = serde_json::to_string(&config)
        .map_err(|e| AppError::Internal(format!("serialize alerts.notify: {e}")))?;
    db.set_setting(CONFIG_KEY, &encoded).await?;
    Ok(())
}

fn http_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() > 8
        && url.chars().count() <= MAX_URL_CHARS
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn validate_channel(channel: &Channel) -> Result<(), AppError> {
    let bad = invalid_config;
    if channel.id.is_empty()
        || channel.id.len() > 32
        || !channel
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(bad());
    }
    let name_len = channel.name.chars().count();
    if name_len == 0 || name_len > 48 {
        return Err(bad());
    }
    for field in [&channel.url, &channel.token, &channel.target] {
        if field.chars().count() > MAX_TEXT_CHARS || field.chars().any(|c| c.is_control()) {
            return Err(bad());
        }
    }
    let needs_url = matches!(
        channel.kind,
        ChannelKind::Webhook
            | ChannelKind::Dingtalk
            | ChannelKind::Feishu
            | ChannelKind::Wecom
            | ChannelKind::Gotify
    );
    if (needs_url || !channel.url.is_empty()) && !http_url(&channel.url) {
        return Err(bad());
    }
    let required = |text: &str| {
        if text.trim().is_empty() {
            Err(bad())
        } else {
            Ok(())
        }
    };
    match channel.kind {
        ChannelKind::Telegram => {
            required(&channel.token)?;
            required(&channel.target)?;
        }
        ChannelKind::Ntfy => required(&channel.target)?,
        ChannelKind::Gotify => required(&channel.token)?,
        ChannelKind::Bark => required(&channel.token)?,
        ChannelKind::Serverchan => required(&channel.token)?,
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertEvent {
    pub kind: String,
    pub event: String,
    pub value: f64,
    pub threshold: f64,
    pub ts: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlertEventRow {
    pub id: i64,
    pub ts: i64,
    pub kind: String,
    pub event: String,
    pub value: f64,
    pub threshold: f64,
    pub sent: i64,
    pub failed: i64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub title: String,
    pub body: String,
}

pub fn kind_label(kind: &str) -> String {
    match kind {
        "cpu" => rust_i18n::t!("notify.kind_cpu").to_string(),
        "memory" => rust_i18n::t!("notify.kind_memory").to_string(),
        "disk" => rust_i18n::t!("notify.kind_disk").to_string(),
        other => other.to_owned(),
    }
}

pub fn render(event: &AlertEvent) -> Message {
    let kind = kind_label(&event.kind);
    let value = format!("{:.1}", event.value);
    let threshold = format!("{:.1}", event.threshold);
    if event.event == "resolved" {
        Message {
            title: rust_i18n::t!("notify.resolved_title", kind = kind).to_string(),
            body: rust_i18n::t!(
                "notify.resolved_body",
                kind = kind,
                value = value,
                threshold = threshold
            )
            .to_string(),
        }
    } else {
        Message {
            title: rust_i18n::t!("notify.fired_title", kind = kind).to_string(),
            body: rust_i18n::t!(
                "notify.fired_body",
                kind = kind,
                value = value,
                threshold = threshold
            )
            .to_string(),
        }
    }
}

pub fn test_message() -> Message {
    Message {
        title: rust_i18n::t!("notify.test_title").to_string(),
        body: rust_i18n::t!("notify.test_body").to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub url: String,
    pub content_type: &'static str,
    pub title_header: Option<String>,
    pub body: String,
}

#[derive(Serialize)]
struct WebhookPayload<'a> {
    source: &'static str,
    event: &'a str,
    title: &'a str,
    message: &'a str,
    kind: Option<&'a str>,
    value: Option<f64>,
    threshold: Option<f64>,
    ts: Option<i64>,
}

pub fn compose(
    channel: &Channel,
    event: &str,
    message: &Message,
    alert: Option<&AlertEvent>,
) -> Outgoing {
    let base = channel.url.trim_end_matches('/');
    let json_type = "application/json; charset=utf-8";
    match channel.kind {
        ChannelKind::Webhook => Outgoing {
            url: channel.url.clone(),
            content_type: json_type,
            title_header: None,
            body: serde_json::to_string(&WebhookPayload {
                source: "zaook",
                event,
                title: &message.title,
                message: &message.body,
                kind: alert.map(|a| a.kind.as_str()),
                value: alert.map(|a| a.value),
                threshold: alert.map(|a| a.threshold),
                ts: alert.map(|a| a.ts),
            })
            .expect("serializable webhook payload"),
        },
        ChannelKind::Telegram => {
            let base = if channel.url.is_empty() {
                "https://api.telegram.org"
            } else {
                base
            };
            Outgoing {
                url: format!("{base}/bot{}/sendMessage", channel.token),
                content_type: json_type,
                title_header: None,
                body: json!({
                    "chat_id": channel.target,
                    "text": format!("{}\n{}", message.title, message.body),
                })
                .to_string(),
            }
        }
        ChannelKind::Dingtalk => Outgoing {
            url: channel.url.clone(),
            content_type: json_type,
            title_header: None,
            body: json!({
                "msgtype": "markdown",
                "markdown": {
                    "title": message.title,
                    "text": format!("### {}\n\n{}", message.title, message.body),
                },
            })
            .to_string(),
        },
        ChannelKind::Feishu => Outgoing {
            url: channel.url.clone(),
            content_type: json_type,
            title_header: None,
            body: json!({
                "msg_type": "text",
                "content": { "text": format!("{}\n{}", message.title, message.body) },
            })
            .to_string(),
        },
        ChannelKind::Wecom => Outgoing {
            url: channel.url.clone(),
            content_type: json_type,
            title_header: None,
            body: json!({
                "msgtype": "markdown",
                "markdown": { "content": format!("**{}**\n{}", message.title, message.body) },
            })
            .to_string(),
        },
        ChannelKind::Ntfy => {
            let base = if channel.url.is_empty() {
                "https://ntfy.sh"
            } else {
                base
            };
            Outgoing {
                url: format!("{base}/{}", channel.target),
                content_type: "text/plain; charset=utf-8",
                title_header: message.title.is_ascii().then(|| message.title.clone()),
                body: format!("{}\n{}", message.title, message.body),
            }
        }
        ChannelKind::Gotify => Outgoing {
            url: format!("{base}/message?token={}", channel.token),
            content_type: json_type,
            title_header: None,
            body: json!({
                "title": message.title,
                "message": message.body,
                "priority": 5,
            })
            .to_string(),
        },
        ChannelKind::Bark => {
            let base = if channel.url.is_empty() {
                "https://api.day.app"
            } else {
                base
            };
            Outgoing {
                url: format!("{base}/push"),
                content_type: json_type,
                title_header: None,
                body: json!({
                    "device_key": channel.token,
                    "title": message.title,
                    "body": message.body,
                })
                .to_string(),
            }
        }
        ChannelKind::Serverchan => Outgoing {
            url: format!("https://sctapi.ftqq.com/{}.send", channel.token),
            content_type: json_type,
            title_header: None,
            body: json!({ "title": message.title, "desp": message.body }).to_string(),
        },
    }
}

fn request_error(error: ureq::Error) -> String {
    // Transport errors may contain request URLs, including credentials.
    match error {
        ureq::Error::StatusCode(code) => return format!("HTTP {code}"),
        ureq::Error::Timeout(_) => "notification request timed out",
        ureq::Error::Io(error) if error.kind() == io::ErrorKind::TimedOut => {
            "notification request timed out"
        }
        ureq::Error::BodyExceedsLimit(_) => "notification response is too large",
        ureq::Error::BadUri(_) | ureq::Error::Http(_) => "invalid notification request",
        ureq::Error::HostNotFound => "notification host could not be resolved",
        ureq::Error::Io(_) => "notification connection or response failed",
        ureq::Error::Protocol(_) => "invalid notification HTTP response",
        _ => "notification request failed",
    }
    .into()
}

fn check_business(kind: ChannelKind, text: &str) -> Result<(), String> {
    #[derive(Deserialize)]
    struct TelegramStatus {
        ok: Option<bool>,
    }

    #[derive(Deserialize)]
    struct ErrorCode {
        errcode: Option<i64>,
    }

    #[derive(Deserialize)]
    struct Code {
        code: Option<i64>,
    }

    // Only return structured statuses; provider strings can echo arbitrary secrets.
    let error = match kind {
        ChannelKind::Telegram => serde_json::from_str::<TelegramStatus>(text)
            .ok()
            .and_then(|status| (status.ok == Some(false)).then(|| "telegram: rejected".into())),
        ChannelKind::Dingtalk | ChannelKind::Wecom => serde_json::from_str::<ErrorCode>(text)
            .ok()
            .and_then(|status| status.errcode.filter(|code| *code != 0))
            .map(|code| format!("errcode {code}")),
        ChannelKind::Feishu | ChannelKind::Serverchan => serde_json::from_str::<Code>(text)
            .ok()
            .and_then(|status| status.code.filter(|code| *code != 0))
            .map(|code| format!("code {code}")),
        ChannelKind::Bark => serde_json::from_str::<Code>(text)
            .ok()
            .and_then(|status| status.code.filter(|code| *code != 200))
            .map(|code| format!("bark code {code}")),
        ChannelKind::Webhook | ChannelKind::Ntfy | ChannelKind::Gotify => None,
    };
    error.map_or(Ok(()), Err)
}

fn notification_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            // A redirect can change the POST to a GET. Never retry a delivery
            // whose outcome is unknown or send it to a different URL.
            .max_redirects(0)
            .build(),
    )
}

pub fn deliver(
    channel: &Channel,
    event: &str,
    message: &Message,
    alert: Option<&AlertEvent>,
) -> Result<(), String> {
    let out = compose(channel, event, message, alert);
    send(&notification_agent(REQUEST_TIMEOUT), channel.kind, &out)
}

fn send(agent: &ureq::Agent, kind: ChannelKind, out: &Outgoing) -> Result<(), String> {
    let mut request = agent
        .post(&out.url)
        .header("Content-Type", out.content_type);
    if let Some(title) = out.title_header.as_deref() {
        request = request.header("Title", title);
    }
    let mut response = request.send(out.body.as_str()).map_err(request_error)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let body = response.body_mut().with_config().limit(MAX_RESPONSE_BYTES);
    if matches!(
        kind,
        ChannelKind::Webhook | ChannelKind::Ntfy | ChannelKind::Gotify
    ) {
        // Drain the bounded acknowledgement without allocating a response string.
        io::copy(&mut body.reader(), &mut io::sink())
            .map_err(|error| request_error(error.into()))?;
        Ok(())
    } else {
        let text = body
            .lossy_utf8(true)
            .read_to_string()
            .map_err(request_error)?;
        check_business(kind, &text)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub error: Option<String>,
}

pub fn test_channel(channel: &Channel) -> TestResult {
    match deliver(channel, "test", &test_message(), None) {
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

pub fn spawn_dispatch(db: Db, config: NotifyConfig, events: Vec<AlertEvent>) {
    if events.is_empty() {
        return;
    }
    tokio::spawn(async move {
        dispatch(db, config, events).await;
    });
}

pub async fn dispatch(db: Db, mut config: NotifyConfig, events: Vec<AlertEvent>) {
    if events.is_empty() {
        return;
    }
    config.channels.retain(|channel| channel.enabled);
    let agent = (!config.channels.is_empty()).then(|| notification_agent(REQUEST_TIMEOUT));
    for event in events.into_iter().take(MAX_EVENTS_PER_BATCH) {
        let suppressed = suppression_reason(&db, &config, event.ts).await;
        dispatch_event(&db, &config.channels, agent.as_ref(), event, suppressed).await;
    }
}

pub async fn suppression_reason(db: &Db, config: &NotifyConfig, ts: i64) -> Option<&'static str> {
    if config.in_quiet_hours(ts) {
        return Some("quiet_hours");
    }
    if config.daily_limit > 0 {
        match db.count_alert_notifications_since(utc8_day_start(ts)).await {
            Ok(sent_today) if sent_today >= config.daily_limit => return Some("daily_limit"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "failed to count daily alert notifications"),
        }
    }
    None
}

#[derive(Serialize)]
struct DeliveryFailure<'a> {
    channel: &'a str,
    error: String,
}

#[derive(Serialize)]
struct DeliverySummary<'a> {
    sent: i64,
    failed: i64,
    errors: Vec<DeliveryFailure<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suppressed: Option<&'static str>,
}

async fn dispatch_event(
    db: &Db,
    channels: &[Channel],
    agent: Option<&ureq::Agent>,
    event: AlertEvent,
    suppressed: Option<&'static str>,
) {
    let mut sent = 0i64;
    let mut errors = Vec::new();
    if suppressed.is_none()
        && let Some(agent) = agent
    {
        let message = render(&event);
        let jobs = channels.iter().map(|channel| {
            let out = compose(channel, &event.event, &message, Some(&event));
            let kind = channel.kind;
            let agent = agent.clone();
            tokio::task::spawn_blocking(move || send(&agent, kind, &out))
        });
        for (channel, outcome) in channels.iter().zip(join_all(jobs).await) {
            let error = match outcome {
                Ok(Ok(())) => {
                    sent += 1;
                    continue;
                }
                Ok(Err(error)) => error,
                Err(_) => "notification worker failed".into(),
            };
            errors.push(DeliveryFailure {
                channel: &channel.name,
                error,
            });
        }
    }
    let failed = errors.len() as i64;
    if failed > 0 {
        tracing::warn!(
            kind = %event.kind,
            event = %event.event,
            failed,
            "alert notification failed"
        );
    }
    let detail = serde_json::to_string(&DeliverySummary {
        sent,
        failed,
        errors,
        suppressed,
    })
    .expect("serializable delivery summary");
    if let Err(e) = db.insert_alert_event(&event, sent, failed, &detail).await {
        tracing::warn!(error = %e, "failed to record alert event");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        time::timeout,
    };

    async fn read_request(socket: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            let n = socket.read(&mut buf).await.unwrap();
            assert_ne!(n, 0, "connection closed before complete request");
            bytes.extend_from_slice(&buf[..n]);
            if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = std::str::from_utf8(&bytes[..end]).unwrap();
                let length: usize = head
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().unwrap())
                    })
                    .unwrap();
                if bytes.len() >= end + 4 + length {
                    return String::from_utf8(bytes).unwrap();
                }
            }
        }
    }

    async fn serve_response(
        status: &'static str,
        body: String,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(body.as_bytes()).await.unwrap();
            request
        });
        (addr, server)
    }

    fn channel(kind: ChannelKind) -> Channel {
        Channel {
            id: "c1".into(),
            name: "ops".into(),
            kind,
            enabled: true,
            url: String::new(),
            token: String::new(),
            target: String::new(),
        }
    }

    #[test]
    fn parse_defaults_and_normalizes_channels() {
        let config = NotifyConfig::parse(&json!({ "channels": [] })).unwrap();
        assert_eq!(config, NotifyConfig::default());
        let config = NotifyConfig::parse(&json!({
            "recovery": false,
            "repeat_secs": 0,
            "duration_secs": 120,
            "channels": [
                { "name": " hook ", "kind": "webhook", "url": " https://example.com/a " },
                { "id": "ch2", "name": "dup", "kind": "ntfy", "target": "topic" },
            ],
        }))
        .unwrap();
        assert!(!config.recovery);
        assert_eq!(config.repeat_secs, 0);
        assert_eq!(config.duration_secs, 120);
        assert_eq!(config.channels[0].id, "ch1");
        assert_eq!(config.channels[0].name, "hook");
        assert_eq!(config.channels[0].url, "https://example.com/a");
        assert!(config.channels[0].enabled);
        assert!(
            NotifyConfig::parse(&json!({
                "channels": [
                    { "id": "same", "name": "a", "kind": "ntfy", "target": "t" },
                    { "id": "same", "name": "b", "kind": "ntfy", "target": "t" },
                ]
            }))
            .is_err()
        );
        let too_many: Vec<Value> = (0..17)
            .map(|i| json!({ "id": format!("c{i}"), "name": "n", "kind": "ntfy", "target": "t" }))
            .collect();
        assert!(NotifyConfig::parse(&json!({ "channels": too_many })).is_err());
        assert!(NotifyConfig::parse(&json!({ "duration_secs": 3601 })).is_err());
        assert!(NotifyConfig::parse(&json!({ "repeat_secs": 86401 })).is_err());
        assert!(NotifyConfig::parse(&json!({ "daily_limit": MAX_DAILY_LIMIT + 1 })).is_err());
        assert!(NotifyConfig::parse(&json!({ "quiet_enabled": true })).is_err());
        assert!(
            NotifyConfig::parse(&json!({
                "quiet_enabled": true,
                "quiet_start": "23:00",
                "quiet_end": "23:00"
            }))
            .is_err()
        );
        assert!(NotifyConfig::parse(&json!({ "quiet_start": "24:00" })).is_err());
        let quiet = NotifyConfig::parse(&json!({
            "quiet_enabled": true,
            "quiet_start": " 23:00 ",
            "quiet_end": " 07:00 ",
            "daily_limit": 20
        }))
        .unwrap();
        assert!(quiet.quiet_enabled);
        assert_eq!(quiet.quiet_start, "23:00");
        assert_eq!(quiet.quiet_end, "07:00");
        assert_eq!(quiet.daily_limit, 20);
        // UTC+8 23:30 (UTC 15:30) and UTC+8 06:59 (UTC 22:59) are in [23:00, 07:00)
        assert!(quiet.in_quiet_hours(15 * 3600 + 30 * 60));
        assert!(quiet.in_quiet_hours(22 * 3600 + 59 * 60));
        // UTC+8 07:00 (UTC 23:00) and UTC+8 22:59 (UTC 14:59) are outside
        assert!(!quiet.in_quiet_hours(23 * 3600));
        assert!(!quiet.in_quiet_hours(14 * 3600 + 59 * 60));
    }

    #[test]
    fn rejects_invalid_channel_fields() {
        let bad = [
            json!({ "id": "a b", "name": "x", "kind": "ntfy", "target": "t" }),
            json!({ "id": "ok", "name": "", "kind": "ntfy", "target": "t" }),
            json!({ "id": "ok", "name": "x", "kind": "unknown", "target": "t" }),
            json!({ "id": "ok", "name": "x", "kind": "webhook", "url": "ftp://example.com" }),
            json!({ "id": "ok", "name": "x", "kind": "webhook", "url": "https://" }),
            json!({ "id": "ok", "name": "x", "kind": "telegram", "token": "t" }),
            json!({ "id": "ok", "name": "x", "kind": "ntfy" }),
            json!({ "id": "ok", "name": "x", "kind": "gotify", "url": "https://g.example" }),
            json!({ "id": "ok", "name": "x", "kind": "gotify", "token": "t" }),
            json!({ "id": "ok", "name": "x", "kind": "bark" }),
            json!({ "id": "ok", "name": "x", "kind": "serverchan" }),
            json!({ "id": "ok", "name": "x", "kind": "ntfy", "target": "t", "url": "notaurl" }),
        ];
        for value in bad {
            assert!(
                NotifyConfig::parse(&json!({ "channels": [value.clone()] })).is_err(),
                "should reject {value}"
            );
        }
    }

    #[test]
    fn composes_provider_specific_requests() {
        let message = Message {
            title: "告警".into(),
            body: "内容".into(),
        };
        let event = AlertEvent {
            kind: "cpu".into(),
            event: "firing".into(),
            value: 95.0,
            threshold: 90.0,
            ts: 100,
        };
        let mut tg = channel(ChannelKind::Telegram);
        tg.token = "tok".into();
        tg.target = "123".into();
        let out = compose(&tg, "firing", &message, Some(&event));
        assert_eq!(out.url, "https://api.telegram.org/bottok/sendMessage");
        let body: Value = serde_json::from_str(&out.body).unwrap();
        assert_eq!(body["chat_id"], "123");
        assert!(body["text"].as_str().unwrap().contains("告警"));

        let mut hook = channel(ChannelKind::Webhook);
        hook.url = "https://hooks.example/zaook".into();
        let out = compose(&hook, "firing", &message, Some(&event));
        let body: Value = serde_json::from_str(&out.body).unwrap();
        assert_eq!(body["event"], "firing");
        assert_eq!(body["kind"], "cpu");
        assert_eq!(body["value"], 95.0);

        let mut ntfy = channel(ChannelKind::Ntfy);
        ntfy.target = "zaook-ops".into();
        let out = compose(&ntfy, "firing", &message, Some(&event));
        assert_eq!(out.url, "https://ntfy.sh/zaook-ops");
        assert_eq!(out.title_header, None);

        let mut gotify = channel(ChannelKind::Gotify);
        gotify.url = "https://gotify.example/".into();
        gotify.token = "apptoken".into();
        let out = compose(&gotify, "firing", &message, Some(&event));
        assert_eq!(out.url, "https://gotify.example/message?token=apptoken");

        let mut bark = channel(ChannelKind::Bark);
        bark.token = "devkey".into();
        let out = compose(&bark, "firing", &message, Some(&event));
        assert_eq!(out.url, "https://api.day.app/push");
        let body: Value = serde_json::from_str(&out.body).unwrap();
        assert_eq!(body["device_key"], "devkey");

        let mut sc = channel(ChannelKind::Serverchan);
        sc.token = "SCT123".into();
        let out = compose(&sc, "test", &message, None);
        assert_eq!(out.url, "https://sctapi.ftqq.com/SCT123.send");
    }

    #[test]
    fn business_error_detection() {
        assert!(check_business(ChannelKind::Dingtalk, r#"{"errcode":0}"#).is_ok());
        assert!(
            check_business(
                ChannelKind::Dingtalk,
                r#"{"errcode":310000,"errmsg":"sign"}"#
            )
            .is_err()
        );
        assert!(check_business(ChannelKind::Wecom, r#"{"errcode":93000}"#).is_err());
        assert!(check_business(ChannelKind::Feishu, r#"{"code":19021,"msg":"bad"}"#).is_err());
        assert!(check_business(ChannelKind::Feishu, r#"{"code":0}"#).is_ok());
        assert!(
            check_business(
                ChannelKind::Telegram,
                r#"{"ok":false,"description":"chat not found"}"#
            )
            .is_err()
        );
        assert!(check_business(ChannelKind::Telegram, r#"{"ok":true}"#).is_ok());
        assert!(check_business(ChannelKind::Bark, r#"{"code":400,"message":"bad key"}"#).is_err());
        assert!(check_business(ChannelKind::Bark, r#"{"code":200}"#).is_ok());
        assert!(check_business(ChannelKind::Serverchan, r#"{"code":40001}"#).is_err());
        assert!(check_business(ChannelKind::Webhook, r#"{"errcode":5}"#).is_ok());
        assert!(check_business(ChannelKind::Webhook, "ok").is_ok());
        assert_eq!(
            request_error(ureq::Error::BadUri(
                "https://example.org/private-hook".into()
            )),
            "invalid notification request"
        );
    }

    #[test]
    fn renders_firing_and_resolved_messages() {
        let firing = render(&AlertEvent {
            kind: "memory".into(),
            event: "firing".into(),
            value: 91.25,
            threshold: 90.0,
            ts: 1,
        });
        assert!(firing.title.contains("内存"));
        assert!(firing.body.contains("91.2") || firing.body.contains("91.3"));
        assert!(firing.body.contains("90.0"));
        let resolved = render(&AlertEvent {
            kind: "disk".into(),
            event: "resolved".into(),
            value: 10.0,
            threshold: 90.0,
            ts: 2,
        });
        assert!(resolved.title.contains("恢复"));
        assert_ne!(firing.title, resolved.title);
    }

    #[tokio::test]
    async fn delivers_webhook_payload_over_http_and_reports_http_errors() {
        let (addr, server) = serve_response("200 OK", "{}".into()).await;
        let mut hook = channel(ChannelKind::Webhook);
        hook.url = format!("http://{addr}/hook");
        let message = Message {
            title: "T".into(),
            body: "B".into(),
        };
        let event = AlertEvent {
            kind: "cpu".into(),
            event: "firing".into(),
            value: 99.0,
            threshold: 90.0,
            ts: 7,
        };
        let outcome =
            tokio::task::spawn_blocking(move || deliver(&hook, "firing", &message, Some(&event)))
                .await
                .unwrap();
        assert_eq!(outcome, Ok(()));
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /hook HTTP/1.1"), "{request}");
        assert!(request.contains("application/json"));
        assert!(request.contains("\"event\":\"firing\""));
        assert!(request.contains("\"kind\":\"cpu\""));

        let (addr, server) = serve_response("500 Internal Server Error", String::new()).await;
        let mut failing = channel(ChannelKind::Webhook);
        failing.url = format!("http://{addr}/secret-hook");
        failing.token = "super-secret-token".into();
        let result = tokio::task::spawn_blocking(move || test_channel(&failing))
            .await
            .unwrap();
        assert!(!result.ok);
        assert_eq!(result.error.as_deref(), Some("HTTP 500"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_notify_token_and_url_are_encrypted_at_rest() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let dir = std::env::temp_dir().join(format!("zaook-notify-{}", crate::auth::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        db.set_data_dir(&dir);
        let secrets = crate::secret::SecretStore::open(&dir).unwrap();
        let mut config = NotifyConfig::default();
        config.channels.push(Channel {
            id: "tg".into(),
            name: "telegram".into(),
            kind: ChannelKind::Telegram,
            enabled: true,
            url: "http://127.0.0.1:9/hook".into(),
            token: "bot-token-secret".into(),
            target: "chat-1".into(),
        });
        let raw = serde_json::to_string(&config).unwrap();
        db.set_setting(CONFIG_KEY, &raw).await.unwrap();
        encrypt_legacy_notify_config(&db, &secrets).await.unwrap();
        let stored = db.get_setting(CONFIG_KEY).await.unwrap().unwrap();
        assert!(!stored.contains("bot-token-secret"));
        assert!(!stored.contains("127.0.0.1:9/hook"));
        assert!(stored.contains("\"token\":\"v1:"));
        assert!(stored.contains("\"url\":\"v1:"));
        let loaded = NotifyConfig::load(&db).await;
        assert_eq!(loaded.channels[0].token, "bot-token-secret");
        assert_eq!(loaded.channels[0].url, "http://127.0.0.1:9/hook");
        encrypt_legacy_notify_config(&db, &secrets).await.unwrap();
        assert_eq!(db.get_setting(CONFIG_KEY).await.unwrap().unwrap(), stored);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn provider_errors_do_not_expose_payload_text_or_secrets() {
        let response = json!({
            "ok": false,
            "description": "rejected https://private.example/endpoint%2Ftoken private-token device-key"
        });
        let (addr, server) = serve_response("200 OK", response.to_string()).await;
        let mut telegram = channel(ChannelKind::Telegram);
        telegram.url = format!("http://{addr}/endpoint");
        telegram.token = "private-token".into();
        telegram.target = "device-key".into();
        let result = tokio::task::spawn_blocking(move || test_channel(&telegram))
            .await
            .unwrap();
        assert!(!result.ok);
        assert_eq!(result.error.as_deref(), Some("telegram: rejected"));
        assert!(
            server
                .await
                .unwrap()
                .starts_with("POST /endpoint/botprivate-token/sendMessage ")
        );
    }

    #[tokio::test]
    async fn header_and_body_timeouts_fail_without_reposting() {
        for partial_body in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert!(read_request(&mut socket).await.starts_with("POST /hook "));
                if partial_body {
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n{")
                        .await
                        .unwrap();
                }
                let mut buf = [0u8; 1];
                assert_eq!(
                    timeout(Duration::from_secs(2), socket.read(&mut buf))
                        .await
                        .unwrap()
                        .unwrap(),
                    0
                );
                listener.into_std().unwrap()
            });
            let mut hook = channel(ChannelKind::Webhook);
            hook.url = format!("http://{addr}/hook");
            let error = tokio::task::spawn_blocking(move || {
                let out = compose(&hook, "test", &test_message(), None);
                send(
                    &notification_agent(Duration::from_millis(300)),
                    hook.kind,
                    &out,
                )
                .unwrap_err()
            })
            .await
            .unwrap();
            assert_eq!(error, "notification request timed out");
            let listener = server.await.unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
    }

    #[tokio::test]
    async fn notification_posts_do_not_follow_redirects() {
        let redirect_target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        redirect_target.set_nonblocking(true).unwrap();
        let target = redirect_target.local_addr().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(read_request(&mut socket).await.starts_with("POST /hook "));
            socket.write_all(format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{target}/secret\r\nContent-Length: 0\r\n\r\n"
            ).as_bytes()).await.unwrap();
        });
        let mut hook = channel(ChannelKind::Webhook);
        hook.url = format!("http://{addr}/hook");
        let result = tokio::task::spawn_blocking(move || {
            send(
                &notification_agent(Duration::from_millis(300)),
                hook.kind,
                &compose(&hook, "test", &test_message(), None),
            )
        })
        .await
        .unwrap();
        assert_eq!(result, Err("HTTP 302".into()));
        assert_eq!(
            redirect_target.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn response_limit_is_enforced_for_both_acknowledgements_and_business_replies() {
        for kind in [ChannelKind::Webhook, ChannelKind::Dingtalk] {
            for excess in [0, 1] {
                let prefix = r#"{"errcode":0}"#;
                let body = format!(
                    "{prefix}{}",
                    " ".repeat(MAX_RESPONSE_BYTES as usize + excess - prefix.len())
                );
                let (addr, server) = serve_response("200 OK", body).await;
                let mut channel = channel(kind);
                channel.url = format!("http://{addr}/hook");
                let result = tokio::task::spawn_blocking(move || test_channel(&channel))
                    .await
                    .unwrap();
                assert_eq!(result.ok, excess == 0);
                assert_eq!(
                    result.error.as_deref(),
                    (excess == 1).then_some("notification response is too large")
                );
                server.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn dispatch_reuses_one_connection_for_the_bounded_batch_and_closes_it() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            for ts in 0..MAX_EVENTS_PER_BATCH {
                let request = read_request(&mut socket).await;
                assert!(request.starts_with("POST /hook "));
                let body: Value =
                    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(body["ts"], ts);
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                    .await
                    .unwrap();
            }
            let mut buf = [0u8; 1];
            assert_eq!(
                socket.read(&mut buf).await.unwrap(),
                0,
                "batch connection should close"
            );
        });
        let mut hook = channel(ChannelKind::Webhook);
        hook.url = format!("http://{addr}/hook");
        let mut disabled = channel(ChannelKind::Webhook);
        disabled.enabled = false;
        let events = (0..=MAX_EVENTS_PER_BATCH)
            .map(|ts| AlertEvent {
                kind: "cpu".into(),
                event: "firing".into(),
                value: 99.0,
                threshold: 90.0,
                ts: ts as i64,
            })
            .collect();
        let config = NotifyConfig {
            channels: vec![hook, disabled],
            ..NotifyConfig::default()
        };

        timeout(Duration::from_secs(3), dispatch(db.clone(), config, events))
            .await
            .unwrap();
        timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
        let events = db
            .list_alert_events(MAX_EVENTS_PER_BATCH + 1)
            .await
            .unwrap();
        assert_eq!(events.len(), MAX_EVENTS_PER_BATCH);
        for event in events {
            assert_eq!((event.sent, event.failed), (1, 0));
            assert_eq!(
                serde_json::from_str::<Value>(&event.detail).unwrap()["errors"],
                json!([])
            );
        }
    }

    #[tokio::test]
    async fn dispatch_suppresses_during_quiet_hours_and_after_daily_limit() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let (addr, server) = serve_response("200 OK", "{}".into()).await;
        let mut hook = channel(ChannelKind::Webhook);
        hook.url = format!("http://{addr}/hook");

        // UTC+8 23:30 (UTC 15:30) falls in [23:00, 07:00) -> suppressed by quiet_hours
        let quiet_cfg = NotifyConfig {
            quiet_enabled: true,
            quiet_start: "23:00".into(),
            quiet_end: "07:00".into(),
            channels: vec![hook.clone()],
            ..NotifyConfig::default()
        };
        let quiet_event = AlertEvent {
            kind: "cpu".into(),
            event: "firing".into(),
            value: 95.0,
            threshold: 90.0,
            ts: 15 * 3600 + 30 * 60,
        };
        dispatch(db.clone(), quiet_cfg, vec![quiet_event]).await;
        let rows = db.list_alert_events(10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].sent, rows[0].failed), (0, 0));
        assert_eq!(
            serde_json::from_str::<Value>(&rows[0].detail).unwrap()["suppressed"],
            json!("quiet_hours")
        );

        // UTC+8 10:00 (UTC 02:00) outside quiet hours, daily_limit = 1: first delivers, second suppresses
        let limit_cfg = NotifyConfig {
            daily_limit: 1,
            channels: vec![hook],
            ..NotifyConfig::default()
        };
        let day_events = vec![
            AlertEvent {
                kind: "cpu".into(),
                event: "firing".into(),
                value: 96.0,
                threshold: 90.0,
                ts: 2 * 3600,
            },
            AlertEvent {
                kind: "memory".into(),
                event: "firing".into(),
                value: 97.0,
                threshold: 90.0,
                ts: 2 * 3600 + 60,
            },
        ];
        timeout(
            Duration::from_secs(3),
            dispatch(db.clone(), limit_cfg, day_events),
        )
        .await
        .unwrap();
        timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();

        let rows = db.list_alert_events(10).await.unwrap();
        assert_eq!(rows.len(), 3);
        // Latest row (memory) suppressed by daily_limit
        assert_eq!(rows[0].kind, "memory");
        assert_eq!((rows[0].sent, rows[0].failed), (0, 0));
        assert_eq!(
            serde_json::from_str::<Value>(&rows[0].detail).unwrap()["suppressed"],
            json!("daily_limit")
        );
        // Previous row (cpu) delivered once
        assert_eq!(rows[1].kind, "cpu");
        assert_eq!((rows[1].sent, rows[1].failed), (1, 0));
    }
}
