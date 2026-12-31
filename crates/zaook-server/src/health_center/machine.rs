use crate::{api::AppState, metrics::Sample};

use super::{Finding, unknown};

pub(super) async fn system(state: &AppState) -> Finding {
    let seconds = state.started_at.elapsed().as_secs();
    let uptime = state.metrics.latest_sample().map(|s| s.uptime_seconds);
    if state.db.ping().await.is_err() {
        return (
            "critical",
            "面板数据库查询失败，请检查磁盘空间和数据库权限。".into(),
        );
    }
    let mut detail = format!(
        "面板进程已运行 {} 小时 {} 分钟，数据库查询正常。",
        seconds / 3600,
        seconds / 60 % 60
    );
    if let Some(uptime) = uptime {
        detail.push_str(&format!(
            "主机已运行 {} 小时 {} 分钟。",
            uptime / 3600,
            uptime / 60 % 60
        ));
    }
    ("ok", detail)
}

pub(super) fn sampled(id: &str, sample: Option<&Sample>, now: i64) -> Finding {
    let Some(sample) = sample else {
        return unknown("尚未取得实时样本，请稍后刷新。");
    };
    let age = now.saturating_sub((sample.timestamp_ms / 1000) as i64);
    if !(0..=15).contains(&age) {
        return unknown("实时样本已过期或时间异常，请检查监控采集与系统时间。");
    }
    if id == "metrics.read" {
        resources(sample)
    } else {
        disk(sample)
    }
}

fn pressure(pct: f64) -> &'static str {
    if pct >= 95.0 {
        "critical"
    } else if pct >= 85.0 {
        "warning"
    } else {
        "ok"
    }
}

fn resources(sample: &Sample) -> Finding {
    let memory = &sample.memory;
    if memory.total_bytes == 0 || memory.used_bytes > memory.total_bytes {
        return unknown("内存容量数据不完整，请检查监控采集。");
    }
    let mem = memory.used_bytes as f64 * 100.0 / memory.total_bytes as f64;
    let Some(cpu) = sample.cpu.usage_pct.filter(|v| (0.0..=100.0).contains(v)) else {
        return (
            "unknown",
            format!("内存已用 {mem:.1}%，CPU 采样基线不足，请稍后刷新。"),
        );
    };
    let status = pressure(cpu.max(mem));
    let mut detail = format!("CPU 使用率 {cpu:.1}%，内存已用 {mem:.1}%。");
    if sample.load.total > 0 && sample.load.one.is_finite() {
        detail.push_str(&format!("近 1 分钟负载 {:.2}。", sample.load.one));
    }
    if status != "ok" {
        detail.push_str("请在监控中确认高占用是否持续。");
    }
    (status, detail)
}

fn disk(sample: &Sample) -> Finding {
    let filesystems = &sample.filesystems;
    let Some(peak) = filesystems
        .iter()
        .filter(|fs| fs.total_bytes > 0 && (0.0..=100.0).contains(&fs.usage_pct))
        .max_by(|a, b| a.usage_pct.total_cmp(&b.usage_pct))
    else {
        return unknown("暂无可用的文件系统样本，请检查挂载状态和采集权限。");
    };
    let status = pressure(peak.usage_pct);
    let mut detail = format!(
        "采样 {} 个文件系统，最高使用率 {:.1}%，该分区可用 {} MiB。",
        filesystems.len(),
        peak.usage_pct,
        peak.avail_bytes / (1024 * 1024),
    );
    if status != "ok" {
        detail.push_str("请定位大文件或扩容。");
    }
    (status, detail)
}

pub(super) fn inodes() -> Finding {
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is a fixed NUL-terminated literal and statvfs initializes
    // the entire result on success. Never read the buffer on failure.
    let info = unsafe {
        if libc::statvfs(c"/".as_ptr(), info.as_mut_ptr()) != 0 {
            return unknown("无法读取根分区 inode，请检查挂载状态。");
        }
        info.assume_init()
    };
    inode_usage(info.f_files, info.f_favail)
}

fn inode_usage(total: u64, available: u64) -> Finding {
    if total == 0 || available > total {
        return unknown("根分区未提供有效的 inode 容量数据。");
    }
    let pct = (total - available) as f64 * 100.0 / total as f64;
    let status = pressure(pct);
    let mut detail = format!("根分区 inode 使用率 {pct:.1}%，可用 {available} 个。");
    if status != "ok" {
        detail.push_str("请排查大量小文件、缓存或日志碎片。");
    }
    (status, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{CpuSample, LoadSample, MemorySample};

    #[test]
    fn no_inode_accounting_differs_from_exhaustion() {
        assert_eq!(inode_usage(0, 0).0, "unknown");
        assert_eq!(inode_usage(10, u64::MAX).0, "unknown");
        assert_eq!(inode_usage(100, 15).0, "warning");
        assert_eq!(inode_usage(100, 0).0, "critical");
    }

    #[test]
    fn stale_samples_and_missing_cpu_baselines_do_not_report_healthy() {
        let mut sample = Sample {
            timestamp_ms: 10_000,
            uptime_seconds: 1,
            cpu: CpuSample {
                usage_pct: None,
                per_core_pct: vec![],
                logical_cores: 1,
                freq_mhz: vec![],
            },
            memory: MemorySample {
                total_bytes: 100,
                used_bytes: 50,
                available_bytes: 50,
                free_bytes: 50,
                buffers_bytes: 0,
                cached_bytes: 0,
                swap_total_bytes: 0,
                swap_used_bytes: 0,
                swap_free_bytes: 0,
            },
            load: LoadSample {
                one: 0.0,
                five: 0.0,
                fifteen: 0.0,
                running: 0,
                total: 0,
            },
            disks: vec![],
            networks: vec![],
            filesystems: vec![],
            degraded: vec!["private path".into()],
        };
        let inspect = |s: &Sample, now| sampled("metrics.read", Some(s), now);
        assert_eq!(inspect(&sample, 10).0, "unknown");
        sample.cpu.usage_pct = Some(50.0);
        assert_eq!(inspect(&sample, 10).0, "ok");
        assert_eq!(inspect(&sample, 26).0, "unknown");
        assert_eq!(inspect(&sample, 9).0, "unknown");
        assert!(!inspect(&sample, 10).1.contains("private"));
        assert_eq!(sampled("disk.usage.read", Some(&sample), 10).0, "unknown");
    }
}
