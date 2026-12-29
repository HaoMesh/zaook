//! 告警通知：多通道推送、消息渲染、投递与事件历史。

use std::{collections::HashSet, time::Duration};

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
        self.id = self.id.trim().to_owned();
        self.name = self.name.trim().to_owned();
        self.url = self.url.trim().to_owned();
        self.token = self.token.trim().to_owned();
        self.target = self.target.trim().to_owned();
    }

    pub fn parse_for_test(value: &Value) -> Result<Self, AppError> {
        let mut channel: Self =
            serde_json::from_value(value.clone()).map_err(|_| invalid_config())?;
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
    pub channels: Vec<Channel>,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            recovery: true,
            repeat_secs: default_repeat(),
            duration_secs: default_duration(),
            channels: Vec::new(),
        }
    }
}

impl NotifyConfig {
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        let mut config: Self =
            serde_json::from_value(value.clone()).map_err(|_| invalid_config())?;
        if config.repeat_secs > 86_400 || config.duration_secs > 3_600 {
            return Err(invalid_config());
        }
        if config.channels.len() > MAX_CHANNELS {
            return Err(invalid_config());
        }
        let mut ids = HashSet::new();
        for (index, channel) in config.channels.iter_mut().enumerate() {
            channel.normalize();
            if channel.id.is_empty() {
                channel.id = format!("ch{}", index + 1);
            }
            validate_channel(channel)?;
            if !ids.insert(channel.id.clone()) {
                return Err(invalid_config());
            }
        }
        Ok(config)
    }

    pub async fn load(db: &Db) -> Self {
        match db.get_setting(CONFIG_KEY).await {
            Ok(Some(raw)) => {
                if let Ok(value) = serde_json::from_str::<Value>(&raw)
                    && let Ok(config) = Self::parse(&value)
                {
                    return config;
                }
                tracing::warn!("invalid alerts.notify, using defaults");
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "failed to read alerts.notify, using defaults"),
        }
        Self::default()
    }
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
            body: json!({
                "source": "zaook",
                "event": event,
                "title": message.title,
                "message": message.body,
                "kind": alert.map(|a| a.kind.clone()),
                "value": alert.map(|a| a.value),
                "threshold": alert.map(|a| a.threshold),
                "ts": alert.map(|a| a.ts),
            })
            .to_string(),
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

fn sanitize(url: &str, token: &str, message: &str) -> String {
    let mut text = message.replace(url, "<url>");
    if !token.is_empty() {
        text = text.replace(token, "***");
    }
    text.chars().take(160).collect()
}

fn check_business(kind: ChannelKind, text: &str) -> Result<(), String> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Ok(());
    };
    match kind {
        ChannelKind::Telegram => {
            if value["ok"].as_bool() == Some(false) {
                let detail = value["description"].as_str().unwrap_or("rejected");
                return Err(format!("telegram: {detail}"));
            }
        }
        ChannelKind::Dingtalk | ChannelKind::Wecom => {
            if let Some(code) = value["errcode"].as_i64()
                && code != 0
            {
                let detail = value["errmsg"].as_str().unwrap_or("");
                return Err(format!("errcode {code}: {detail}"));
            }
        }
        ChannelKind::Feishu | ChannelKind::Serverchan => {
            if let Some(code) = value["code"].as_i64()
                && code != 0
            {
                let detail = value["msg"]
                    .as_str()
                    .or(value["message"].as_str())
                    .unwrap_or("");
                return Err(format!("code {code}: {detail}"));
            }
        }
        ChannelKind::Bark => {
            if let Some(code) = value["code"].as_i64()
                && code != 200
            {
                let detail = value["message"].as_str().unwrap_or("");
                return Err(format!("bark code {code}: {detail}"));
            }
        }
        ChannelKind::Webhook | ChannelKind::Ntfy | ChannelKind::Gotify => {}
    }
    Ok(())
}

pub fn deliver(
    channel: &Channel,
    event: &str,
    message: &Message,
    alert: Option<&AlertEvent>,
) -> Result<(), String> {
    let out = compose(channel, event, message, alert);
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build(),
    );
    let mut request = agent
        .post(&out.url)
        .header("Content-Type", out.content_type);
    if let Some(title) = out.title_header.as_deref() {
        request = request.header("Title", title);
    }
    let mut response = match request.send(out.body.as_str()) {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(code)) => return Err(format!("HTTP {code}")),
        Err(error) => return Err(sanitize(&out.url, &channel.token, &error.to_string())),
    };
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    check_business(channel.kind, &text)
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

pub async fn dispatch(db: Db, config: NotifyConfig, events: Vec<AlertEvent>) {
    for event in events.into_iter().take(MAX_EVENTS_PER_BATCH) {
        dispatch_event(&db, &config, event).await;
    }
}

async fn dispatch_event(db: &Db, config: &NotifyConfig, event: AlertEvent) {
    let message = render(&event);
    let channels: Vec<Channel> = config
        .channels
        .iter()
        .filter(|channel| channel.enabled)
        .cloned()
        .collect();
    let jobs = channels.into_iter().map(|channel| {
        let message = message.clone();
        let event = event.clone();
        async move {
            let name = channel.name.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                deliver(&channel, &event.event, &message, Some(&event))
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
    let mut sent = 0i64;
    let mut errors = Vec::new();
    for (name, error) in join_all(jobs).await {
        match error {
            None => sent += 1,
            Some(error) => errors.push(json!({ "channel": name, "error": error })),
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
    let detail = json!({ "sent": sent, "failed": failed, "errors": errors }).to_string();
    if let Err(e) = db.insert_alert_event(&event, sent, failed, &detail).await {
        tracing::warn!(error = %e, "failed to record alert event");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn business_error_detection_and_sanitizing() {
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
        let text = sanitize(
            "https://api.telegram.org/bottok/sendMessage",
            "tok",
            "failed https://api.telegram.org/bottok/sendMessage tok",
        );
        assert!(!text.contains("tok"));
        assert!(text.contains("<url>"));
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
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            // HTTP 头与正文可能分多次到达：读到完整头与 Content-Length 正文。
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
                    let content_length = head
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if data.len() >= pos + 4 + content_length {
                        break;
                    }
                }
            }
            let request = String::from_utf8_lossy(&data).to_string();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
            request
        });
        let channel = Channel {
            id: "hook".into(),
            name: "hook".into(),
            kind: ChannelKind::Webhook,
            enabled: true,
            url: format!("http://{addr}/hook"),
            token: String::new(),
            target: String::new(),
        };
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
        let outcome = tokio::task::spawn_blocking(move || {
            deliver(&channel, "firing", &message, Some(&event))
        })
        .await
        .unwrap();
        assert_eq!(outcome, Ok(()));
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /hook HTTP/1.1"), "{request}");
        assert!(request.contains("application/json"));
        assert!(request.contains("\"event\":\"firing\""));
        assert!(request.contains("\"kind\":\"cpu\""));

        // 500 响应必须被识别为失败，且错误信息里不得包含 URL 或令牌。
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = socket
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        });
        let failing = Channel {
            id: "hook".into(),
            name: "hook".into(),
            kind: ChannelKind::Webhook,
            enabled: true,
            url: format!("http://{addr}/secret-hook"),
            token: "super-secret-token".into(),
            target: String::new(),
        };
        let result = tokio::task::spawn_blocking(move || {
            deliver(
                &failing,
                "test",
                &Message {
                    title: "T".into(),
                    body: "B".into(),
                },
                None,
            )
        })
        .await
        .unwrap();
        let error = result.unwrap_err();
        assert_eq!(error, "HTTP 500");
        assert!(!error.contains("secret"));
    }
}
