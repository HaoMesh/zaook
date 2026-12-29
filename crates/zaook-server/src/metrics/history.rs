use serde::{Deserialize, Serialize};

use super::{Sample, round1};
use crate::{db::Db, error::AppError};

const MAX_POINTS: usize = 360;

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

#[derive(Default, Deserialize, Serialize)]
pub enum HistoryRange {
    #[default]
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "6h")]
    SixHours,
    #[serde(rename = "24h")]
    Day,
}

#[derive(Serialize)]
pub struct History {
    range: HistoryRange,
    from_ts: i64,
    to_ts: i64,
    points: Vec<MetricPoint>,
}

impl HistoryRange {
    pub async fn query(self, db: &Db, to_ts: i64) -> Result<History, AppError> {
        let seconds = match self {
            Self::Hour => 3600,
            Self::SixHours => 21_600,
            Self::Day => 86_400,
        };
        let from_ts = to_ts - seconds;
        let points = db.metric_samples(from_ts, to_ts).await?;
        Ok(History {
            range: self,
            from_ts,
            to_ts,
            points: downsample(points, from_ts, seconds),
        })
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
