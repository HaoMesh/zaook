use std::collections::HashMap;

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{HubState, MetricsHub, Sample, round1};
use crate::{
    audit::write_audit,
    db::Db,
    error::AppError,
    notify::{AlertEvent, NotifyConfig},
};

pub const CONFIG_KEY: &str = "alerts.config";
const COOLDOWN_SECS: i64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AlertsConfig {
    enabled: bool,
    cpu_percent: f64,
    memory_percent: f64,
    disk_percent: f64,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cpu_percent: 90.0,
            memory_percent: 90.0,
            disk_percent: 90.0,
        }
    }
}

pub fn invalid_config() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "invalid_alerts_config",
        rust_i18n::t!("metrics.invalid_alerts_config").to_string(),
    )
}

impl AlertsConfig {
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        let threshold = |key: &str| {
            value[key]
                .as_f64()
                .filter(|n| (1.0..=100.0).contains(n))
                .ok_or_else(invalid_config)
        };
        Ok(Self {
            enabled: value["enabled"].as_bool().ok_or_else(invalid_config)?,
            cpu_percent: threshold("cpu_percent")?,
            memory_percent: threshold("memory_percent")?,
            disk_percent: threshold("disk_percent")?,
        })
    }

    async fn load(db: &Db) -> Self {
        match db.get_setting(CONFIG_KEY).await {
            Ok(None) => return Self::default(),
            Ok(Some(raw)) => {
                if let Ok(value) = serde_json::from_str(&raw)
                    && let Ok(config) = Self::parse(&value)
                {
                    return config;
                }
                tracing::warn!("invalid alerts.config, using defaults");
            }
            Err(e) => tracing::warn!(code = e.code(), "failed to read alerts.config, using defaults"),
        }
        Self::default()
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct AlertDetail<K> {
    kind: K,
    value: f64,
    threshold: f64,
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct ActiveAlert {
    #[serde(flatten)]
    detail: AlertDetail<&'static str>,
    since_ts: i64,
}

#[derive(Serialize)]
struct RecentAlert {
    #[serde(flatten)]
    detail: AlertDetail<String>,
    ts: i64,
}

#[derive(Serialize)]
pub struct Alerts {
    config: AlertsConfig,
    active: Vec<ActiveAlert>,
    recent: Vec<RecentAlert>,
}

fn percent(used: u64, total: u64) -> Option<f64> {
    if total == 0 {
        None
    } else {
        Some(used as f64 * 100.0 / total as f64)
    }
}

fn disk_percent(sample: &Sample) -> Option<f64> {
    // 快照的 usage_pct 按 used + avail 计算；告警用各挂载点的实际总容量。
    sample
        .filesystems
        .iter()
        .filter_map(|fs| percent(fs.used_bytes, fs.total_bytes))
        .reduce(f64::max)
}

fn breach(
    kind: &'static str,
    value: Option<f64>,
    threshold: f64,
) -> Option<AlertDetail<&'static str>> {
    value.filter(|&v| v >= threshold).map(|v| AlertDetail {
        kind,
        value: round1(v),
        threshold,
    })
}

const KINDS: [&str; 3] = ["cpu", "memory", "disk"];

#[derive(Default)]
pub(super) struct AlertState {
    config: AlertsConfig,
    pub(super) active: [Option<ActiveAlert>; 3],
    notify: NotifyConfig,
    breach_since: [Option<i64>; 3],
    fired: [bool; 3],
    last_sent: [Option<i64>; 3],
    last_detail: [(f64, f64); 3],
}

impl AlertState {
    fn reset_tracking(&mut self) {
        self.breach_since = [None; 3];
        self.fired = [false; 3];
        self.last_sent = [None; 3];
    }

    pub(super) fn set_notify(&mut self, config: NotifyConfig) {
        self.notify = config;
        // 渠道或规则变化后重新计算通知节奏，不改动已激活的告警本身。
        self.last_sent = [None; 3];
    }

    pub(super) fn notify_config(&self) -> &NotifyConfig {
        &self.notify
    }

    // 每次实时采样都跟踪连续越限，避免两次落库之间的恢复被漏掉。
    pub(super) fn observe(&mut self, sample: &Sample) {
        let c = self.config;
        if !c.enabled {
            self.active = [None; 3];
            self.reset_tracking();
            return;
        }
        let ts = sample.timestamp_secs();
        let mem = &sample.memory;
        let checks = [
            // cpu_usage_pct 已经返回 0..=100 的百分比。
            breach("cpu", sample.cpu.usage_pct, c.cpu_percent),
            breach(
                "memory",
                percent(mem.used_bytes, mem.total_bytes),
                c.memory_percent,
            ),
            breach("disk", disk_percent(sample), c.disk_percent),
        ];
        for (index, (slot, check)) in self.active.iter_mut().zip(checks).enumerate() {
            if check.is_some() && self.breach_since[index].is_none() {
                self.breach_since[index] = Some(ts);
            } else if check.is_none() {
                self.breach_since[index] = None;
            }
            *slot = check.map(|detail| ActiveAlert {
                detail,
                since_ts: slot.map_or(ts, |prev| prev.since_ts),
            });
        }
    }

    // 输出达到持续时长或重复间隔的 firing 事件，以及恢复后的 resolved 事件。
    pub(super) fn take_events(&mut self, now: i64) -> Vec<AlertEvent> {
        let mut events = Vec::new();
        let notify = self.notify.clone();
        for (index, kind) in KINDS.iter().enumerate() {
            if let Some(active) = self.active[index] {
                let since = *self.breach_since[index].get_or_insert(now);
                let sustained = now.saturating_sub(since) >= i64::from(notify.duration_secs);
                let repeat_due = match self.last_sent[index] {
                    None => true,
                    Some(last) => {
                        notify.repeat_secs > 0
                            && now.saturating_sub(last) >= i64::from(notify.repeat_secs)
                    }
                };
                if sustained && (!self.fired[index] || repeat_due) {
                    self.fired[index] = true;
                    self.last_sent[index] = Some(now);
                    self.last_detail[index] = (active.detail.value, active.detail.threshold);
                    events.push(AlertEvent {
                        kind: (*kind).to_owned(),
                        event: "firing".to_owned(),
                        value: active.detail.value,
                        threshold: active.detail.threshold,
                        ts: now,
                    });
                }
            } else if self.fired[index] {
                self.fired[index] = false;
                self.last_sent[index] = None;
                if notify.recovery {
                    let (value, threshold) = self.last_detail[index];
                    events.push(AlertEvent {
                        kind: (*kind).to_owned(),
                        event: "resolved".to_owned(),
                        value,
                        threshold,
                        ts: now,
                    });
                }
            }
        }
        events
    }
}

impl MetricsHub {
    fn apply_config(&self, config: AlertsConfig) {
        let HubState {
            alerts, samples, ..
        } = &mut *self.lock();
        alerts.config = config;
        alerts.reset_tracking();
        if !config.enabled {
            alerts.active = [None; 3];
        } else if let Some(latest) = samples.back() {
            alerts.observe(latest);
        }
    }

    pub async fn load_alerts(&self, db: &Db) {
        let config = AlertsConfig::load(db).await;
        let notify = NotifyConfig::load(db).await;
        let history = super::history::HistoryConfig::load(db).await;
        self.apply_config(config);
        {
            let mut st = self.lock();
            st.alerts.set_notify(notify);
            st.history_config = history;
        }
        match db.list_alert_rules().await {
            Ok(rules) => self.set_alert_rules(rules),
            Err(error) => tracing::warn!(code = error.code(), "failed to load alert rules"),
        }
    }

    pub fn save_notify(&self, db: &Db, config: NotifyConfig) -> Result<(), AppError> {
        let _writer = self.config_write.lock().unwrap_or_else(|e| e.into_inner());
        let mut stored = config.clone();
        if stored.has_plaintext_secrets() {
            stored.encrypt_secrets(&db.secret_store()?)?;
        }
        let encoded = serde_json::to_string(&stored)
            .map_err(|e| AppError::Internal(format!("serialize alerts.notify: {e}")))?;
        db.set_setting_blocking(crate::notify::CONFIG_KEY, &encoded)?;
        self.lock().alerts.set_notify(config);
        Ok(())
    }

    pub fn notify_config(&self) -> NotifyConfig {
        self.lock().alerts.notify_config().clone()
    }

    // 由 FileAccess::run 在阻塞线程执行。串行提交并发布，写库期间不锁采集缓冲。
    pub fn save_alerts(&self, db: &Db, config: AlertsConfig) -> Result<(), AppError> {
        let _writer = self.config_write.lock().unwrap_or_else(|e| e.into_inner());
        let encoded = serde_json::to_string(&config)
            .map_err(|e| AppError::Internal(format!("serialize alerts.config: {e}")))?;
        db.set_setting_blocking(CONFIG_KEY, &encoded)?;
        self.apply_config(config);
        Ok(())
    }

    pub async fn alerts(&self, db: &Db) -> Result<Alerts, AppError> {
        let recent = db
            .recent_alerts()
            .await?
            .into_iter()
            .filter_map(|(ts, raw)| {
                let detail = serde_json::from_str(&raw).ok()?;
                Some(RecentAlert { ts, detail })
            })
            .collect();
        let st = self.lock();
        Ok(Alerts {
            config: st.alerts.config,
            active: st.alerts.active.into_iter().flatten().collect(),
            recent,
        })
    }
}

fn cooldown_elapsed(last: Option<i64>, ts: i64) -> bool {
    last.is_none_or(|previous| ts - previous >= COOLDOWN_SECS)
}

// 仅持久化任务写入；不跨 await 持有 Hub 的锁，也不为查询重置冷却。
#[derive(Default)]
pub(super) struct Cooldowns(HashMap<&'static str, i64>);

impl Cooldowns {
    pub(super) async fn notify(&mut self, db: &Db, ts: i64, active: [Option<ActiveAlert>; 3]) {
        for alert in active.into_iter().flatten() {
            let kind = alert.detail.kind;
            if !cooldown_elapsed(self.0.get(kind).copied(), ts) {
                continue;
            }
            match write_audit(
                db,
                "system",
                "127.0.0.1",
                "system.alert",
                kind,
                "warning",
                &json!(alert.detail),
                0,
            )
            .await
            {
                Ok(_) => {
                    self.0.insert(kind, ts);
                }
                Err(e) => tracing::warn!(code = e.code(), kind, "failed to audit system alert"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[tokio::test]
    async fn invalid_settings_fall_back_to_disabled() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        for raw in [
            "{",
            r#"{"enabled":true,"cpu_percent":0,"memory_percent":80,"disk_percent":90}"#,
        ] {
            db.set_setting(CONFIG_KEY, raw).await.unwrap();
            assert_eq!(AlertsConfig::load(&db).await, AlertsConfig::default());
        }
    }

    #[tokio::test]
    async fn recent_skips_invalid_details_within_latest_twenty_by_id() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        for i in 0..22 {
            let detail = match i {
                21 => "{".to_string(),
                20 => r#"{"kind":"cpu","value":94}"#.to_string(),
                _ => json!({"kind":"cpu","value":94,"threshold":90}).to_string(),
            };
            db.insert_audit(
                "system".into(),
                "127.0.0.1".into(),
                "system.alert".into(),
                "cpu".into(),
                "warning".into(),
                detail,
                0,
                100 - i,
            )
            .await
            .unwrap();
        }
        let recent = MetricsHub::new().alerts(&db).await.unwrap().recent;
        assert_eq!(recent.len(), 18);
        assert_eq!(recent[0].ts, 81);
        assert_eq!(recent[17].ts, 98);
    }

    #[test]
    fn compare_before_rounding_and_ignore_missing_totals() {
        assert!(breach("memory", percent(8999, 10_000), 90.0).is_none());
        assert!(breach("memory", percent(9000, 10_000), 90.0).is_some());
        assert!(percent(0, 0).is_none());
    }
}
