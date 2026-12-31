use std::{collections::HashSet, fs::File, io::Read};

use tokio::process::Command;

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

// The interactive process and port pages gather command lines, open files and
// socket owners. None of that work or data is needed for a health snapshot.
pub(super) async fn processes() -> Finding {
    let text = super::runtime::output(
        Command::new("ps").args(["-e", "-o", "pcpu=,pmem="]),
        1024 * 1024,
    )
    .await;
    text.as_deref()
        .and_then(process_peaks)
        .unwrap_or_else(|| unknown("无法读取完整进程资源样本，请检查本机进程可见性。"))
}

fn process_peaks(text: &str) -> Option<Finding> {
    let mut count = 0;
    let mut cpu = 0.0_f64;
    let mut mem = 0.0_f64;
    for line in text.lines() {
        let mut values = line.split_ascii_whitespace();
        let c = values.next()?.parse::<f64>().ok()?;
        let m = values.next()?.parse::<f64>().ok()?;
        if values.next().is_some() || !c.is_finite() || c < 0.0 || !(0.0..=100.).contains(&m) {
            return None;
        }
        count += 1;
        cpu = cpu.max(c);
        mem = mem.max(m);
    }
    if count == 0 {
        return None;
    }
    let status = if cpu >= 90. || mem >= 50. {
        "warning"
    } else {
        "ok"
    };
    Some((
        status,
        format!(
            "可见 {count} 个进程，单进程生命周期平均 CPU 最高 {cpu:.1}%（单核为 100%），当前常驻内存占比最高 {mem:.1}%。分别达到 90% 或 50% 时提醒。"
        ),
    ))
}

pub(super) fn ports() -> Finding {
    let mut tcp = HashSet::new();
    let mut udp = HashSet::new();
    let mut text = String::new();
    for proto in ["tcp", "tcp6", "udp", "udp6"] {
        text.clear();
        let file = match File::open(format!("/proc/net/{proto}")) {
            Ok(f) => f,
            Err(e) if proto.ends_with('6') && e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return unknown("无法读取内核端口统计，请检查本机网络权限。"),
        };
        let limit = 4 * 1024 * 1024;
        if !file
            .take(limit + 1)
            .read_to_string(&mut text)
            .is_ok_and(|n| n as u64 <= limit)
        {
            return unknown("端口表过大或读取失败，无法提供完整统计。");
        }
        let (state, ports) = if proto.starts_with("tcp") {
            ("0A", &mut tcp)
        } else {
            ("07", &mut udp)
        };
        if port_table(&text, state, ports).is_none() {
            return unknown("内核端口统计格式异常，请检查本机网络环境。");
        }
    }
    (
        "ok",
        format!(
            "当前网络命名空间：TCP 监听 {} 个端口，UDP 未连接绑定 {} 个端口。按协议和端口号去重，不代表公网可访问。",
            tcp.len(),
            udp.len()
        ),
    )
}

fn port_table(text: &str, state: &str, ports: &mut HashSet<u16>) -> Option<()> {
    let mut lines = text.lines();
    if !lines.next()?.contains("local_address") {
        return None;
    }
    for line in lines {
        let mut fields = line.split_ascii_whitespace();
        let local = fields.nth(1)?;
        if fields.nth(1)? == state {
            let (_, raw) = local.rsplit_once(':')?;
            ports.insert(u16::from_str_radix(raw, 16).ok()?);
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{CpuSample, LoadSample, MemorySample};

    #[test]
    fn resource_peaks_are_independent_and_invalid_samples_are_unknown() {
        let finding = process_peaks(" 0.1 50.0\n 180.0 0.0").unwrap();
        assert_eq!(finding.0, "warning");
        assert!(finding.1.contains("180.0%") && finding.1.contains("50.0%"));
        assert!(process_peaks("").is_none());
        assert!(process_peaks("1.0 NaN").is_none());
        assert!(process_peaks("10.0 30.0 private").is_none());
    }

    #[test]
    fn port_counts_deduplicate_bind_addresses_and_ignore_connected_sockets() {
        let table = "sl local_address rem_address st\n0: 00000000:0050 0:0 0A\n1: 0100007F:0050 0:0 0A\n2: 00000000:0016 0:0 01\n3: 00000000:0035 0:0 07";
        let mut ports = HashSet::new();
        port_table(table, "0A", &mut ports).unwrap();
        assert_eq!(ports, HashSet::from([80]));
        ports.clear();
        port_table(table, "07", &mut ports).unwrap();
        assert_eq!(ports, HashSet::from([53]));
        assert!(port_table("", "07", &mut ports).is_none());
    }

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
