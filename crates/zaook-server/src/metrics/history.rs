use std::{fmt::Write as _, time::Duration};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Sample;
use crate::{
    db::{Db, MAX_HISTORY_EXPORT_POINTS, MAX_HISTORY_SERIES_POINTS},
    error::AppError,
};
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
                tracing::warn!(code = e.code(), "failed to read metrics.history.config, using defaults")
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

#[derive(Debug, Default, PartialEq, Serialize, Clone)]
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
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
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

#[derive(Serialize, Debug)]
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

    /// 图表统一走 SQLite 有界聚合：小数据量原样返回，大数据量按步长保留峰/谷且缺测不补点。
    pub async fn query(self, db: &Db, to_ts: i64) -> Result<History, AppError> {
        let from_ts = to_ts - self.seconds();
        let points = db
            .metric_history_series(from_ts, to_ts, MAX_HISTORY_SERIES_POINTS)
            .await?;
        Ok(History {
            range: self,
            from_ts,
            to_ts,
            points,
        })
    }

    /// 导出保留原始采样点，但硬性限制最多 `MAX_HISTORY_EXPORT_POINTS` 行；
    /// 超出时返回中文 Validation 错误，不做静默截断或全量载入。
    pub async fn export(self, db: &Db, to_ts: i64) -> Result<HistoryExport, AppError> {
        let from_ts = to_ts - self.seconds();
        let points = db
            .metric_history_export(from_ts, to_ts, MAX_HISTORY_EXPORT_POINTS)
            .await?;
        if points.len() > MAX_HISTORY_EXPORT_POINTS {
            return Err(AppError::Validation(format!(
                "导出点数超过 {MAX_HISTORY_EXPORT_POINTS} 上限，请缩短查询时间范围后重试"
            )));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    async fn seed_metrics(db: &Db, points: &[MetricPoint]) {
        let points = points.to_vec();
        db.with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO metric_samples
                     (ts, cpu_percent, mem_used_bytes, mem_total_bytes, load1,
                      net_rx_bytes, net_tx_bytes, disk_used_bytes, disk_total_bytes, top_procs)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '[]')",
                )?;
                for p in &points {
                    stmt.execute(rusqlite::params![
                        p.ts,
                        p.cpu_percent,
                        p.mem_used_bytes,
                        p.mem_total_bytes,
                        p.load1,
                        p.net_rx_bytes,
                        p.net_tx_bytes,
                        p.disk_used_bytes,
                        p.disk_total_bytes,
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn history_aggregates_bounded_buckets_preserving_peaks_and_endpoints() {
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
        assert_eq!(history.points.len(), MAX_HISTORY_SERIES_POINTS);
        // 每 60 秒一桶，分别保留谷值与峰值两条真实记录。
        assert_eq!(
            history.points[0],
            MetricPoint {
                ts: start,
                cpu_percent: 2.0,
                load1: 0.2,
                mem_used_bytes: 2,
                mem_total_bytes: 4,
                net_rx_bytes: 6,
                net_tx_bytes: 8,
                disk_used_bytes: 10,
                disk_total_bytes: 12,
                top_procs: Vec::new(),
            }
        );
        assert_eq!(
            (history.points[1].ts, history.points[1].cpu_percent),
            (start + 30, 4.0)
        );
        let last = history.points.last().unwrap();
        assert_eq!(last.ts, end);
        assert_eq!(last.mem_used_bytes, 1442);
        assert_eq!(
            history
                .points
                .iter()
                .map(|p| p.cpu_percent)
                .fold(0.0_f64, f64::max),
            98.0
        );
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

    #[tokio::test]
    async fn small_history_preserves_samples_even_in_same_bucket() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let points: Vec<_> = (0..360)
            .map(|ts| MetricPoint {
                ts,
                cpu_percent: ts as f64,
                ..Default::default()
            })
            .collect();
        seed_metrics(&db, &points).await;
        db.record_metric(MetricPoint {
            ts: 0,
            cpu_percent: 99.0,
            ..Default::default()
        })
        .await
        .unwrap();
        let series = db
            .metric_history_series(0, 86_400, MAX_HISTORY_SERIES_POINTS)
            .await
            .unwrap();
        assert_eq!(series.len(), 361);
        assert_eq!(series[0].ts, 0);
        assert_eq!((series[1].ts, series[1].cpu_percent), (0, 99.0));
        assert_eq!(series[360].ts, 359);
    }

    #[tokio::test]
    async fn long_range_series_is_bounded_preserves_peak_and_gaps() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let end = 10_000_000;
        let start = end - 86_400;
        let spike_ts = start + 6_001 * 7;
        let gap = 4_000..4_500;
        let points: Vec<_> = (0..12_000)
            .filter(|i| !gap.contains(i))
            .map(|i| {
                let ts = start + i * 7;
                MetricPoint {
                    ts,
                    cpu_percent: if ts == spike_ts {
                        99.9
                    } else {
                        10.0 + (i % 50) as f64 / 10.0
                    },
                    ..Default::default()
                }
            })
            .collect();
        seed_metrics(&db, &points).await;

        let history = HistoryRange::Day.query(&db, end).await.unwrap();
        assert_eq!((history.from_ts, history.to_ts), (start, end));
        assert!(history.points.len() <= MAX_HISTORY_SERIES_POINTS);
        assert!(history.points.len() > 600);
        assert_eq!(
            history
                .points
                .iter()
                .filter(|p| p.cpu_percent == 99.9)
                .count(),
            1
        );
        let gap_start = start + 4_000 * 7;
        let gap_end = start + 4_500 * 7;
        assert!(
            history
                .points
                .iter()
                .all(|p| !(gap_start..gap_end).contains(&p.ts))
        );
        assert!(
            history
                .points
                .windows(2)
                .all(|pair| pair[0].ts < pair[1].ts)
        );
    }

    #[tokio::test]
    async fn export_rejects_over_limit_raw_points_with_chinese_validation_error() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let end = 10_000_000;
        let start = end - 86_400;
        let points: Vec<_> = (0..=MAX_HISTORY_EXPORT_POINTS)
            .map(|i| MetricPoint {
                ts: start + i as i64,
                cpu_percent: 10.0,
                ..Default::default()
            })
            .collect();
        seed_metrics(&db, &points).await;

        let err = HistoryRange::Day.export(&db, end).await.unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        assert!(err.public_message().contains("导出点数超过"));
        // 数据库侧只读 limit + 1 行，不物化全量。
        let bounded = db.metric_history_export(start, end, 100).await.unwrap();
        assert_eq!(bounded.len(), 101);
    }
}
