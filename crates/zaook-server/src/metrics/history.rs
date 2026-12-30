use std::{fmt::Write as _, time::Duration};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Sample, round1};
use crate::{db::Db, error::AppError};

const MAX_POINTS: usize = 360;
const CSV_HEADER: &str = "ts,cpu_percent,mem_used_bytes,mem_total_bytes,load1,net_rx_bytes,net_tx_bytes,disk_used_bytes,disk_total_bytes\n";

pub const CONFIG_KEY: &str = "metrics.history.config";
pub const DEFAULT_PERSIST_INTERVAL_SECS: u32 = 5;
pub const MIN_PERSIST_INTERVAL_SECS: u32 = 5;
pub const MAX_PERSIST_INTERVAL_SECS: u32 = 300;
pub const DEFAULT_RETENTION_DAYS: u32 = 1;
pub const MIN_RETENTION_DAYS: u32 = 1;
pub const MAX_RETENTION_DAYS: u32 = 30;

fn default_persist_interval_secs() -> u32 {
    DEFAULT_PERSIST_INTERVAL_SECS
}

fn default_retention_days() -> u32 {
    DEFAULT_RETENTION_DAYS
}

pub fn invalid_config() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "invalid_metrics_config",
        rust_i18n::t!("metrics.invalid_config").to_string(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryConfig {
    #[serde(default = "default_persist_interval_secs")]
    pub persist_interval_secs: u32,
    #[serde(default = "default_retention_days")]
    pub retention_days: u32,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            persist_interval_secs: DEFAULT_PERSIST_INTERVAL_SECS,
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }
}

impl HistoryConfig {
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        let config = Self::deserialize(value).map_err(|_| invalid_config())?;
        if !(MIN_PERSIST_INTERVAL_SECS..=MAX_PERSIST_INTERVAL_SECS)
            .contains(&config.persist_interval_secs)
            || !(MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&config.retention_days)
        {
            return Err(invalid_config());
        }
        Ok(config)
    }

    pub async fn load(db: &Db) -> Self {
        match db.get_setting(CONFIG_KEY).await {
            Ok(None) => return Self::default(),
            Ok(Some(raw)) => {
                if let Ok(value) = serde_json::from_str(&raw)
                    && let Ok(config) = Self::parse(&value)
                {
                    return config;
                }
                tracing::warn!("invalid metrics.history.config, using defaults");
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to read metrics.history.config, using defaults")
            }
        }
        Self::default()
    }

    pub fn persist_interval(self) -> Duration {
        Duration::from_secs(u64::from(self.persist_interval_secs))
    }

    pub fn retention_secs(self) -> i64 {
        i64::from(self.retention_days) * 86_400
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TopProc {
    pub pid: u32,
    pub name: String,
    pub cpu_pct: f64,
    pub mem_pct: f64,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct MetricPoint {
    pub ts: i64,
    pub cpu_percent: f64,
    pub mem_used_bytes: i64,
    pub mem_total_bytes: i64,
    pub load1: f64,
    pub net_rx_bytes: i64,
    pub net_tx_bytes: i64,
    pub disk_used_bytes: i64,
    pub disk_total_bytes: i64,
    pub top_procs: Vec<TopProc>,
}

impl MetricPoint {
    pub(super) fn from_sample(s: &Sample) -> Option<Self> {
        // SQLite INTEGER 有符号；先用宽整数汇总，避免回绕为负值。
        fn total(values: impl Iterator<Item = u64>) -> Option<i64> {
            i64::try_from(values.map(u128::from).sum::<u128>()).ok()
        }
        Some(Self {
            ts: s.timestamp_secs(),
            cpu_percent: s.cpu.usage_pct?,
            mem_used_bytes: s.memory.used_bytes.try_into().ok()?,
            mem_total_bytes: s.memory.total_bytes.try_into().ok()?,
            load1: s.load.one,
            net_rx_bytes: total(s.networks.iter().map(|n| n.total_rx_bytes))?,
            net_tx_bytes: total(s.networks.iter().map(|n| n.total_tx_bytes))?,
            disk_used_bytes: total(s.filesystems.iter().map(|fs| fs.used_bytes))?,
            disk_total_bytes: total(s.filesystems.iter().map(|fs| fs.total_bytes))?,
            top_procs: Vec::new(),
        })
    }

    fn average(bucket: &[Self]) -> Self {
        let bytes = |field: fn(&Self) -> i64| {
            let sum: i128 = bucket.iter().map(|p| i128::from(field(p))).sum();
            (sum / bucket.len() as i128) as i64
        };
        let mean = |field: fn(&Self) -> f64| {
            round1(bucket.iter().map(field).sum::<f64>() / bucket.len() as f64)
        };
        Self {
            ts: bucket[0].ts,
            cpu_percent: mean(|p| p.cpu_percent),
            mem_used_bytes: bytes(|p| p.mem_used_bytes),
            mem_total_bytes: bytes(|p| p.mem_total_bytes),
            load1: mean(|p| p.load1),
            net_rx_bytes: bytes(|p| p.net_rx_bytes),
            net_tx_bytes: bytes(|p| p.net_tx_bytes),
            disk_used_bytes: bytes(|p| p.disk_used_bytes),
            disk_total_bytes: bytes(|p| p.disk_total_bytes),
            top_procs: bucket
                .last()
                .map(|p| p.top_procs.clone())
                .unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub enum HistoryRange {
    #[default]
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "6h")]
    SixHours,
    #[serde(rename = "24h")]
    Day,
    #[serde(rename = "7d")]
    SevenDays,
    #[serde(rename = "30d")]
    ThirtyDays,
}

#[derive(Serialize)]
pub struct History {
    range: HistoryRange,
    from_ts: i64,
    to_ts: i64,
    points: Vec<MetricPoint>,
}

#[derive(Serialize)]
pub struct HistoryExport {
    range: HistoryRange,
    from_ts: i64,
    to_ts: i64,
    points: Vec<MetricPoint>,
}

#[derive(Clone, Copy, Default, Deserialize)]
pub enum HistoryExportFormat {
    #[default]
    #[serde(rename = "csv")]
    Csv,
    #[serde(rename = "json")]
    Json,
}

impl HistoryExportFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Csv => "text/csv; charset=utf-8",
            Self::Json => "application/json; charset=utf-8",
        }
    }
}

impl HistoryRange {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "1h",
            Self::SixHours => "6h",
            Self::Day => "24h",
            Self::SevenDays => "7d",
            Self::ThirtyDays => "30d",
        }
    }

    fn seconds(self) -> i64 {
        match self {
            Self::Hour => 3600,
            Self::SixHours => 21_600,
            Self::Day => 86_400,
            Self::SevenDays => 7 * 86_400,
            Self::ThirtyDays => 30 * 86_400,
        }
    }

    pub async fn query(self, db: &Db, to_ts: i64) -> Result<History, AppError> {
        let seconds = self.seconds();
        let from_ts = to_ts - seconds;
        let points = db.metric_samples(from_ts, to_ts).await?;
        Ok(History {
            range: self,
            from_ts,
            to_ts,
            points: downsample(points, from_ts, seconds),
        })
    }

    /// 导出使用原始采样点，不做前端图表用的降采样。
    pub async fn export(self, db: &Db, to_ts: i64) -> Result<HistoryExport, AppError> {
        let from_ts = to_ts - self.seconds();
        let points = db.metric_samples(from_ts, to_ts).await?;
        Ok(HistoryExport {
            range: self,
            from_ts,
            to_ts,
            points,
        })
    }
}

impl HistoryExport {
    pub fn to_csv(&self) -> String {
        let mut out = String::with_capacity(CSV_HEADER.len() + self.points.len() * 96);
        out.push_str(CSV_HEADER);
        for p in &self.points {
            let _ = writeln!(
                out,
                "{},{},{},{},{},{},{},{},{}",
                p.ts,
                p.cpu_percent,
                p.mem_used_bytes,
                p.mem_total_bytes,
                p.load1,
                p.net_rx_bytes,
                p.net_tx_bytes,
                p.disk_used_bytes,
                p.disk_total_bytes,
            );
        }
        out
    }

    pub fn to_json(&self) -> Result<Vec<u8>, AppError> {
        serde_json::to_vec(self)
            .map_err(|e| AppError::Internal(format!("serialize metrics export: {e}")))
    }
}

fn downsample(points: Vec<MetricPoint>, from_ts: i64, seconds: i64) -> Vec<MetricPoint> {
    if points.len() <= MAX_POINTS {
        return points;
    }
    // 三个范围分别对应 10、60、240 秒；闭区间的右端点归入最后一桶。
    let width = seconds / MAX_POINTS as i64;
    let bucket = |ts: i64| ((ts - from_ts) / width).min(MAX_POINTS as i64 - 1);
    points
        .chunk_by(|a, b| bucket(a.ts) == bucket(b.ts))
        .map(MetricPoint::average)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_filters_then_averages_time_buckets_including_both_endpoints() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let start = 10_000;
        let end = start + 21_600;
        for i in -1..=721 {
            let n = (i + 1) * 2;
            db.record_metric(MetricPoint {
                ts: start + i * 30,
                cpu_percent: (n % 100) as f64,
                load1: n as f64 / 10.0,
                mem_used_bytes: n,
                mem_total_bytes: n * 2,
                net_rx_bytes: n * 3,
                net_tx_bytes: n * 4,
                disk_used_bytes: n * 5,
                disk_total_bytes: n * 6,
                top_procs: Vec::new(),
            })
            .await
            .unwrap();
        }
        let history = HistoryRange::SixHours.query(&db, end).await.unwrap();
        assert_eq!((history.from_ts, history.to_ts), (start, end));
        assert_eq!(history.points.len(), 360);
        assert_eq!(
            history.points[0],
            MetricPoint {
                ts: start,
                cpu_percent: 3.0,
                load1: 0.3,
                mem_used_bytes: 3,
                mem_total_bytes: 6,
                net_rx_bytes: 9,
                net_tx_bytes: 12,
                disk_used_bytes: 15,
                disk_total_bytes: 18,
                top_procs: Vec::new(),
            }
        );
        let last = history.points.last().unwrap();
        assert_eq!(last.ts, end - 60);
        assert_eq!(last.mem_used_bytes, 1440);
        assert!(
            history
                .points
                .windows(2)
                .all(|pair| pair[0].ts < pair[1].ts)
        );
    }

    #[tokio::test]
    async fn export_keeps_raw_samples_and_encodes_csv_and_json() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let end = 100_000;
        let start = end - 3600;
        for i in 0..=360 {
            db.record_metric(MetricPoint {
                ts: start + i * 10,
                cpu_percent: i as f64,
                mem_used_bytes: 1,
                mem_total_bytes: 2,
                load1: 0.5,
                net_rx_bytes: 3,
                net_tx_bytes: 4,
                disk_used_bytes: 5,
                disk_total_bytes: 6,
                top_procs: Vec::new(),
            })
            .await
            .unwrap();
        }
        let export = HistoryRange::Hour.export(&db, end).await.unwrap();
        assert_eq!((export.from_ts, export.to_ts), (start, end));
        assert_eq!(export.points.len(), 361);

        let csv = export.to_csv();
        let mut lines = csv.lines();
        assert_eq!(lines.next(), Some(CSV_HEADER.trim_end()));
        let first = lines.next().unwrap();
        assert!(first.starts_with(&format!("{start},0,1,2,0.5,3,4,5,6")));
        assert_eq!(lines.count(), 360);

        let json = export.to_json().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(value["range"], "1h");
        assert_eq!(value["from_ts"], start);
        assert_eq!(value["points"].as_array().unwrap().len(), 361);
        assert_eq!(value["points"][360]["cpu_percent"], 360.0);
    }

    #[test]
    fn history_config_validates_bounds_and_defaults() {
        let defaults = HistoryConfig::parse(&serde_json::json!({})).unwrap();
        assert_eq!(defaults, HistoryConfig::default());
        assert_eq!(defaults.persist_interval(), Duration::from_secs(5));
        assert_eq!(defaults.retention_secs(), 86_400);

        let custom = HistoryConfig::parse(&serde_json::json!({
            "persist_interval_secs": 30,
            "retention_days": 7
        }))
        .unwrap();
        assert_eq!(custom.persist_interval(), Duration::from_secs(30));
        assert_eq!(custom.retention_secs(), 7 * 86_400);

        for bad in [
            serde_json::json!({ "persist_interval_secs": 4 }),
            serde_json::json!({ "persist_interval_secs": 301 }),
            serde_json::json!({ "retention_days": 0 }),
            serde_json::json!({ "retention_days": 31 }),
            serde_json::json!({ "unknown": 1 }),
        ] {
            assert!(HistoryConfig::parse(&bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn small_history_preserves_samples_even_in_same_bucket() {
        let points: Vec<_> = (0..360)
            .map(|ts| MetricPoint {
                ts,
                ..Default::default()
            })
            .collect();
        let points = downsample(points, 0, 86_400);
        assert_eq!(points.len(), 360);
        assert_eq!(points[359].ts, 359);
    }
}
