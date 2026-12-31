//! Linux 系统指标采集：直接解析 `/proc` 与 `statvfs`，不加第三方采集依赖。
//!
//! 采集原则（诚实指标）：
//! - 第一次采样没有基线，比率类字段返回 `None`（界面显示 `--`），不伪装成 0%。
//! - 某一类指标读取失败时在 `degraded` 中列出原因，不静默归零。

pub mod alerts;
pub mod history;

use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

use crate::alert::{AlertRule, ProcessSnapshotRow, RuleEngine, RuleEvent};
use crate::db::Db;
use crate::notify::{AlertEvent, NotifyConfig};
use alerts::{ActiveAlert, AlertState, Cooldowns};
use history::{HistoryConfig, MetricPoint, TopProc};

pub const SAMPLE_INTERVAL_MS: u64 = 1000;
pub const HISTORY_CAPACITY: usize = 300;

/// 静态系统信息，随快照一起下发，前端不需要再单独拼接。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemStatic {
    pub hostname: String,
    pub os_name: String,
    pub kernel_version: String,
    pub arch: String,
    pub cpu_model: String,
    pub logical_cores: usize,
}

impl SystemStatic {
    pub fn detect() -> Self {
        Self {
            hostname: read_hostname(),
            os_name: read_os_pretty_name(),
            kernel_version: read_trimmed("/proc/sys/kernel/osrelease").unwrap_or_default(),
            arch: std::env::consts::ARCH.to_string(),
            cpu_model: read_cpu_model(),
            logical_cores: 0, // filled after the first /proc/stat parse
        }
    }
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_hostname() -> String {
    if let Some(name) = read_trimmed("/etc/hostname").filter(|s| !s.is_empty()) {
        return name;
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".to_string())
}

fn read_os_pretty_name() -> String {
    if let Ok(text) = fs::read_to_string("/etc/os-release") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                return rest.trim().trim_matches('"').to_string();
            }
        }
    }
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

fn read_cpu_model() -> String {
    if let Ok(text) = fs::read_to_string("/proc/cpuinfo") {
        for line in text.lines() {
            let lower = line.to_ascii_lowercase();
            for key in ["model name", "hardware", "processor\t:"] {
                if (lower.starts_with(key) || lower.starts_with(&format!("{key} :")))
                    && let Some((_, v)) = line.split_once(':')
                {
                    let v = v.trim();
                    if !v.is_empty() && !v.chars().all(|c| c.is_ascii_digit()) {
                        return v.to_string();
                    }
                }
            }
        }
    }
    "unknown".to_string()
}

// ---------------------------------------------------------------------------
// 数据结构
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub timestamp_ms: u64,
    pub uptime_seconds: u64,
    pub cpu: CpuSample,
    pub memory: MemorySample,
    pub load: LoadSample,
    pub disks: Vec<DiskIoSample>,
    pub networks: Vec<NetIoSample>,
    pub filesystems: Vec<FsUsageSample>,
    /// 本次采样中失败或被跳过的数据源说明（空数组表示全部正常）。
    pub degraded: Vec<String>,
}

impl Sample {
    fn timestamp_secs(&self) -> i64 {
        (self.timestamp_ms / 1000) as i64
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuSample {
    /// 整机 CPU 使用率；`None` 表示首次采样尚未形成基线（预热中）。
    pub usage_pct: Option<f64>,
    /// 每个逻辑核的使用率；预热期元素为 `None`。
    pub per_core_pct: Vec<Option<f64>>,
    pub logical_cores: usize,
    /// 每个逻辑核的当前频率（MHz），来自 `/proc/cpuinfo`，读取不到时为空。
    #[serde(default)]
    pub freq_mhz: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySample {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub free_bytes: u64,
    pub buffers_bytes: u64,
    pub cached_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_free_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadSample {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
    pub running: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskIoSample {
    pub device: String,
    /// 每秒读取字节数；`None` 表示预热中。
    pub read_bytes_per_sec: Option<f64>,
    pub write_bytes_per_sec: Option<f64>,
    pub read_iops: Option<f64>,
    pub write_iops: Option<f64>,
    pub total_read_bytes: u64,
    pub total_write_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetIoSample {
    pub interface: String,
    pub operstate: String,
    pub rx_bytes_per_sec: Option<f64>,
    pub tx_bytes_per_sec: Option<f64>,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsUsageSample {
    pub device: String,
    pub mount_point: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
    pub usage_pct: f64,
}

/// 下发给前端的完整快照：系统静态信息 + 有界历史样本。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricsSnapshot {
    pub system: SystemStatic,
    pub interval_ms: u64,
    pub capacity: u64,
    pub samples: Vec<Sample>,
    pub last_error: Option<String>,
}

// ---------------------------------------------------------------------------
// 解析（纯函数，便于单测）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuTimes {
    total: u64,
    idle: u64,
}

/// 解析 `/proc/stat`：返回（整机, 各逻辑核）累计值。
fn parse_cpu_stat(text: &str) -> Option<(CpuTimes, Vec<CpuTimes>)> {
    let mut total: Option<CpuTimes> = None;
    let mut cores: Vec<CpuTimes> = Vec::new();

    for line in text.lines() {
        if !line.starts_with("cpu") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let label = parts.next()?;
        let nums: Vec<u64> = parts.filter_map(|p| p.parse::<u64>().ok()).collect();
        if nums.len() < 4 {
            continue;
        }
        // user nice system idle iowait irq softirq steal
        let sum: u64 = nums.iter().take(8).sum();
        let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
        let times = CpuTimes { total: sum, idle };
        if label == "cpu" {
            total = Some(times);
        } else if label[3..].chars().all(|c| c.is_ascii_digit()) {
            cores.push(times);
        }
    }
    total.map(|t| (t, cores))
}

/// 由前后两次累计值求使用率百分比（保留 1 位小数）。
fn cpu_usage_pct(prev: CpuTimes, cur: CpuTimes) -> Option<f64> {
    let dt = cur.total.saturating_sub(prev.total);
    if dt == 0 {
        return None;
    }
    let didle = cur.idle.saturating_sub(prev.idle).min(dt);
    let pct = (dt - didle) as f64 / dt as f64 * 100.0;
    Some(round1(pct.clamp(0.0, 100.0)))
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// 解析 `/proc/meminfo` 中需要的字段（单位 kB 转字节）。
fn parse_meminfo(text: &str) -> Option<MemorySample> {
    let mut map: BTreeMap<&str, u64> = BTreeMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':')
            && let Some(num) = v
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
        {
            map.insert(k.trim(), num);
        }
    }
    let kb = |key: &str| map.get(key).copied().unwrap_or(0).saturating_mul(1024);
    let total = kb("MemTotal");
    if total == 0 {
        return None;
    }
    let free = kb("MemFree");
    let buffers = kb("Buffers");
    let cached_raw = kb("Cached") + kb("SReclaimable");
    let cached = cached_raw.saturating_sub(kb("Shmem"));
    let available = if map.contains_key("MemAvailable") {
        kb("MemAvailable")
    } else {
        free.saturating_add(buffers).saturating_add(cached)
    };
    let used = total.saturating_sub(available);
    let swap_total = kb("SwapTotal");
    let swap_free = kb("SwapFree").min(swap_total);
    Some(MemorySample {
        total_bytes: total,
        used_bytes: used,
        available_bytes: available,
        free_bytes: free,
        buffers_bytes: buffers,
        cached_bytes: cached,
        swap_total_bytes: swap_total,
        swap_used_bytes: swap_total - swap_free,
        swap_free_bytes: swap_free,
    })
}

fn parse_loadavg(text: &str) -> Option<LoadSample> {
    let mut parts = text.split_whitespace();
    let one = parts.next()?.parse::<f64>().ok()?;
    let five = parts.next()?.parse::<f64>().ok()?;
    let fifteen = parts.next()?.parse::<f64>().ok()?;
    let procs = parts.next().unwrap_or("0/0");
    let (running, total) = procs.split_once('/').unwrap_or(("0", "0"));
    Some(LoadSample {
        one,
        five,
        fifteen,
        running: running.parse().unwrap_or(0),
        total: total.parse().unwrap_or(0),
    })
}

fn parse_uptime_seconds(text: &str) -> Option<u64> {
    text.split_whitespace()
        .next()
        .and_then(|v| v.parse::<f64>().ok())
        .map(|v| v.max(0.0) as u64)
}

fn is_virtual_block_name(name: &str) -> bool {
    const PREFIXES: [&str; 10] = [
        "loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd", "rbd", "zd",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
}

#[derive(Debug, Clone, Copy, Default)]
struct DiskRaw {
    reads: u64,
    sectors_read: u64,
    writes: u64,
    sectors_written: u64,
}

/// 解析 `/proc/diskstats`，仅保留 `/sys/block/<name>` 存在的整盘设备
/// （分区不是 `/sys/block` 的成员，虚拟设备按前缀过滤），避免重复计数。
fn parse_diskstats(text: &str) -> BTreeMap<String, DiskRaw> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 14 {
            continue;
        }
        let name = parts[2];
        if is_virtual_block_name(name) {
            continue;
        }
        if !std::path::Path::new("/sys/block").join(name).exists() {
            continue;
        }
        let num = |i: usize| {
            parts
                .get(i)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0)
        };
        out.insert(
            name.to_string(),
            DiskRaw {
                reads: num(3),
                sectors_read: num(5),
                writes: num(7),
                sectors_written: num(9),
            },
        );
    }
    out
}

/// 解析 `/proc/net/dev`，跳过回环接口。
fn parse_netdev(text: &str) -> BTreeMap<String, (u64, u64)> {
    let mut out = BTreeMap::new();
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || name == "lo" {
            continue;
        }
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 9 {
            continue;
        }
        let rx = fields[0].parse::<u64>().unwrap_or(0);
        let tx = fields[8].parse::<u64>().unwrap_or(0);
        out.insert(name.to_string(), (rx, tx));
    }
    out
}

fn unescape_mount(path: &str) -> String {
    path.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
}

/// 解析 `/proc/mounts`，只保留真实文件系统（`/dev/*` 设备或根 overlay）。
fn parse_mounts(text: &str) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let dev = parts[0];
        let mount = unescape_mount(parts[1]);
        let fstype = parts[2];
        let opts = parts.get(3).copied().unwrap_or("");
        // 只读挂载（如镜像/只读数据盘）不展示使用率，避免误报 100% 告警
        if opts.split(',').any(|o| o == "ro") {
            continue;
        }
        let real = (dev.starts_with("/dev/") && !dev.starts_with("/dev/loop"))
            || (fstype == "overlay" && mount == "/");
        if !real {
            continue;
        }
        // 同一设备只保留首个挂载点（如 WSL 的 bind 挂载），避免重复展示
        if out
            .iter()
            .any(|(d, m, _)| d.as_str() == dev || m.as_str() == mount)
        {
            continue;
        }
        out.push((dev.to_string(), mount, fstype.to_string()));
    }
    out
}

fn read_statvfs(path: &str) -> Option<(u64, u64, u64, u64)> {
    use std::ffi::CString;
    let c = CString::new(path).ok()?;
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        Some((st.f_blocks, st.f_bfree, st.f_bavail, st.f_frsize as u64))
    }
}

fn collect_filesystems(degraded: &mut Vec<String>) -> Vec<FsUsageSample> {
    let text = match fs::read_to_string("/proc/mounts") {
        Ok(t) => t,
        Err(e) => {
            degraded.push(format!("/proc/mounts 读取失败: {e}"));
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for (dev, mount, fstype) in parse_mounts(&text) {
        let Some((blocks, bfree, bavail, frsize)) = read_statvfs(&mount) else {
            continue;
        };
        let total = blocks.saturating_mul(frsize);
        if total == 0 {
            continue;
        }
        let free = bfree.saturating_mul(frsize);
        let avail = bavail.saturating_mul(frsize);
        let used = total.saturating_sub(free);
        let denom = used.saturating_add(avail);
        let usage_pct = if denom > 0 {
            round1(used as f64 / denom as f64 * 100.0)
        } else {
            round1(used as f64 / total as f64 * 100.0)
        };
        out.push(FsUsageSample {
            device: dev,
            mount_point: mount,
            fs_type: fstype,
            total_bytes: total,
            used_bytes: used,
            avail_bytes: avail,
            usage_pct,
        });
    }
    out
}

fn parse_cpu_freq_mhz(text: &str) -> Vec<f64> {
    text.lines()
        .filter_map(|line| {
            let (key, rest) = line.split_once(':')?;
            (key.trim() == "cpu MHz").then(|| rest.trim().parse::<f64>().ok())?
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 采集器
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Collector {
    prev_cpu: Option<CpuTimes>,
    prev_cores: Vec<CpuTimes>,
    prev_disk: BTreeMap<String, DiskRaw>,
    prev_net: BTreeMap<String, (u64, u64)>,
    prev_instant: Option<Instant>,
    cores_count: usize,
}

impl Collector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn collect(&mut self, wall_ms: u64) -> Result<Sample, String> {
        let stat = fs::read_to_string("/proc/stat").map_err(|e| format!("/proc/stat: {e}"))?;
        let (cpu_total, cpu_cores) =
            parse_cpu_stat(&stat).ok_or_else(|| "无法解析 /proc/stat 的 cpu 行".to_string())?;
        self.cores_count = cpu_cores.len();

        let mut degraded: Vec<String> = Vec::new();
        let now = Instant::now();
        let dt = self
            .prev_instant
            .map(|p| now.duration_since(p).as_secs_f64())
            .unwrap_or(0.0);

        let usage_pct = self.prev_cpu.and_then(|p| cpu_usage_pct(p, cpu_total));
        let per_core_pct: Vec<Option<f64>> = cpu_cores
            .iter()
            .enumerate()
            .map(|(i, cur)| self.prev_cores.get(i).and_then(|p| cpu_usage_pct(*p, *cur)))
            .collect();

        let memory = match fs::read_to_string("/proc/meminfo") {
            Ok(text) => parse_meminfo(&text).ok_or_else(|| "无法解析 /proc/meminfo".to_string())?,
            Err(e) => return Err(format!("/proc/meminfo: {e}")),
        };

        let load = match fs::read_to_string("/proc/loadavg") {
            Ok(text) => parse_loadavg(&text).unwrap_or_else(|| {
                degraded.push("/proc/loadavg 解析失败".to_string());
                LoadSample {
                    one: 0.0,
                    five: 0.0,
                    fifteen: 0.0,
                    running: 0,
                    total: 0,
                }
            }),
            Err(e) => {
                degraded.push(format!("/proc/loadavg 读取失败: {e}"));
                LoadSample {
                    one: 0.0,
                    five: 0.0,
                    fifteen: 0.0,
                    running: 0,
                    total: 0,
                }
            }
        };

        let uptime_seconds = fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|t| parse_uptime_seconds(&t))
            .unwrap_or(0);
        let freq_mhz = fs::read_to_string("/proc/cpuinfo")
            .map(|text| parse_cpu_freq_mhz(&text))
            .unwrap_or_default();

        let disks = self.collect_disks(dt, &mut degraded);
        let networks = self.collect_networks(dt, &mut degraded);
        let filesystems = collect_filesystems(&mut degraded);

        // 更新基线
        self.prev_cpu = Some(cpu_total);
        self.prev_cores = cpu_cores;
        self.prev_instant = Some(now);

        Ok(Sample {
            timestamp_ms: wall_ms,
            uptime_seconds,
            cpu: CpuSample {
                usage_pct,
                per_core_pct,
                logical_cores: self.cores_count,
                freq_mhz,
            },
            memory,
            load,
            disks,
            networks,
            filesystems,
            degraded,
        })
    }

    fn collect_disks(&mut self, dt: f64, degraded: &mut Vec<String>) -> Vec<DiskIoSample> {
        let text = match fs::read_to_string("/proc/diskstats") {
            Ok(t) => t,
            Err(e) => {
                degraded.push(format!("/proc/diskstats 读取失败: {e}"));
                return Vec::new();
            }
        };
        let raw = parse_diskstats(&text);
        let has_prev = self.prev_instant.is_some() && dt > 0.0;
        let mut out = Vec::new();
        for (name, cur) in &raw {
            let prev = self.prev_disk.get(name).copied();
            let (read_bps, write_bps, read_iops, write_iops) = match prev {
                Some(p) if has_prev => (
                    Some(round1(
                        cur.sectors_read.saturating_sub(p.sectors_read) as f64 * 512.0 / dt,
                    )),
                    Some(round1(
                        cur.sectors_written.saturating_sub(p.sectors_written) as f64 * 512.0 / dt,
                    )),
                    Some(round1(cur.reads.saturating_sub(p.reads) as f64 / dt)),
                    Some(round1(cur.writes.saturating_sub(p.writes) as f64 / dt)),
                ),
                _ => (None, None, None, None),
            };
            out.push(DiskIoSample {
                device: name.clone(),
                read_bytes_per_sec: read_bps,
                write_bytes_per_sec: write_bps,
                read_iops,
                write_iops,
                total_read_bytes: cur.sectors_read.saturating_mul(512),
                total_write_bytes: cur.sectors_written.saturating_mul(512),
            });
        }
        self.prev_disk = raw;
        out
    }

    fn collect_networks(&mut self, dt: f64, degraded: &mut Vec<String>) -> Vec<NetIoSample> {
        let text = match fs::read_to_string("/proc/net/dev") {
            Ok(t) => t,
            Err(e) => {
                degraded.push(format!("/proc/net/dev 读取失败: {e}"));
                return Vec::new();
            }
        };
        let raw = parse_netdev(&text);
        let has_prev = self.prev_instant.is_some() && dt > 0.0;
        let mut out = Vec::new();
        for (name, (rx, tx)) in &raw {
            let operstate = read_trimmed(&format!("/sys/class/net/{name}/operstate"))
                .unwrap_or_else(|| "unknown".to_string());
            let (prev_rx, prev_tx) = self.prev_net.get(name).copied().unwrap_or((0, 0));
            let (rx_rate, tx_rate) = if has_prev && self.prev_net.contains_key(name) {
                (
                    Some(round1(rx.saturating_sub(prev_rx) as f64 / dt)),
                    Some(round1(tx.saturating_sub(prev_tx) as f64 / dt)),
                )
            } else {
                (None, None)
            };
            out.push(NetIoSample {
                interface: name.clone(),
                operstate,
                rx_bytes_per_sec: rx_rate,
                tx_bytes_per_sec: tx_rate,
                total_rx_bytes: *rx,
                total_tx_bytes: *tx,
            });
        }
        self.prev_net = raw;
        out
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Hub：环形缓冲 + 广播
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum MetricsEvent {
    Sample(Sample),
    Error(String),
}

struct HubState {
    samples: VecDeque<Sample>,
    alerts: AlertState,
    rules: RuleEngine,
    history_config: HistoryConfig,
    system: SystemStatic,
    last_error: Option<String>,
}

#[derive(Clone)]
pub struct MetricsHub {
    state: Arc<Mutex<HubState>>,
    config_write: Arc<Mutex<()>>,
    tx: broadcast::Sender<MetricsEvent>,
    // 实时采集始终运行；monitor 模块仅控制历史持久化与告警触发。
    monitor_enabled: Arc<AtomicBool>,
}

impl MetricsHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(16);
        Self {
            state: Arc::new(Mutex::new(HubState {
                samples: VecDeque::with_capacity(HISTORY_CAPACITY),
                alerts: AlertState::default(),
                rules: RuleEngine::default(),
                history_config: HistoryConfig::default(),
                system: SystemStatic::detect(),
                last_error: None,
            })),
            config_write: Arc::new(Mutex::new(())),
            tx,
            monitor_enabled: Arc::new(AtomicBool::new(true)),
        }
    }

    /// 切换历史持久化与告警触发开关；实时样本缓冲与广播不受影响。
    pub fn set_monitor_enabled(&self, enabled: bool) {
        self.monitor_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn monitor_enabled(&self) -> bool {
        self.monitor_enabled.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push_sample(&self, sample: Sample) {
        let monitor = self.monitor_enabled();
        {
            let mut st = self.lock();
            if st.system.logical_cores == 0 {
                st.system.logical_cores = sample.cpu.logical_cores;
            }
            st.last_error = None;
            if monitor {
                st.alerts.observe(&sample);
                st.rules.observe(&sample);
            }
            st.samples.push_back(sample.clone());
            while st.samples.len() > HISTORY_CAPACITY {
                st.samples.pop_front();
            }
        }
        let _ = self.tx.send(MetricsEvent::Sample(sample));
    }

    pub fn push_error(&self, message: String) {
        {
            let mut st = self.lock();
            st.last_error = Some(message.clone());
        }
        let _ = self.tx.send(MetricsEvent::Error(message));
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        let st = self.lock();
        MetricsSnapshot {
            system: st.system.clone(),
            interval_ms: SAMPLE_INTERVAL_MS,
            capacity: HISTORY_CAPACITY as u64,
            samples: st.samples.iter().cloned().collect(),
            last_error: st.last_error.clone(),
        }
    }

    fn pending_record(&self) -> Option<PendingRecord> {
        if !self.monitor_enabled() {
            return None;
        }
        let mut st = self.lock();
        let (ts, point) = {
            let latest = st.samples.back()?;
            (latest.timestamp_secs(), MetricPoint::from_sample(latest))
        };
        let silence = i64::from(st.alerts.notify_config().repeat_secs);
        let events = st.alerts.take_events(ts);
        let rule_events = st.rules.take_events(ts, silence);
        let notify = st.alerts.notify_config().clone();
        let retention_secs = st.history_config.retention_secs();
        Some(PendingRecord {
            ts,
            point,
            active: st.alerts.active,
            events,
            notify,
            top_procs: Vec::new(),
            snapshots: Vec::new(),
            rule_events,
            retention_secs,
        })
    }

    pub fn history_config(&self) -> HistoryConfig {
        self.lock().history_config
    }

    pub fn save_history_config(
        &self,
        db: &Db,
        config: HistoryConfig,
    ) -> Result<(), crate::error::AppError> {
        let _writer = self.config_write.lock().unwrap_or_else(|e| e.into_inner());
        let encoded = serde_json::to_string(&config).map_err(|e| {
            crate::error::AppError::Internal(format!("serialize metrics.history.config: {e}"))
        })?;
        db.set_setting_blocking(history::CONFIG_KEY, &encoded)?;
        self.lock().history_config = config;
        Ok(())
    }

    pub fn set_alert_rules(&self, rules: Vec<AlertRule>) {
        let mut st = self.lock();
        st.rules.set_rules(rules);
        let latest = st.samples.back().cloned();
        if let Some(sample) = latest {
            st.rules.observe(&sample);
        }
    }

    pub fn set_process_cpu(&self, ts: i64, cpu: Option<f64>) {
        self.lock().rules.set_process_cpu(ts, cpu);
    }

    pub(crate) fn latest_sample(&self) -> Option<Sample> {
        self.lock().samples.back().cloned()
    }

    pub fn latest_ts(&self) -> Option<i64> {
        self.lock().samples.back().map(Sample::timestamp_secs)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MetricsEvent> {
        self.tx.subscribe()
    }
}

impl Default for MetricsHub {
    fn default() -> Self {
        Self::new()
    }
}

struct PendingRecord {
    ts: i64,
    point: Option<MetricPoint>,
    active: [Option<ActiveAlert>; 3],
    events: Vec<AlertEvent>,
    notify: NotifyConfig,
    top_procs: Vec<TopProc>,
    snapshots: Vec<ProcessSnapshotRow>,
    rule_events: Vec<RuleEvent>,
    retention_secs: i64,
}

fn top_process_snapshots(ts: i64) -> Vec<ProcessSnapshotRow> {
    let mut items = crate::ops::collect_processes();
    items.sort_by(|a, b| {
        b.cpu_pct
            .partial_cmp(&a.cpu_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.pid.cmp(&b.pid))
    });
    items.truncate(5);
    items
        .into_iter()
        .map(|proc_info| ProcessSnapshotRow {
            ts,
            pid: i64::from(proc_info.pid),
            name: proc_info.name,
            cpu: round1(proc_info.cpu_pct),
            mem: round1(proc_info.mem_pct),
            cmd: proc_info.cmdline,
        })
        .collect()
}

impl PendingRecord {
    async fn persist(self, db: &Db, cooldowns: &mut Cooldowns) {
        if let Some(mut point) = self.point {
            if point.top_procs.is_empty() {
                point.top_procs = self.top_procs;
            }
            if let Err(e) = db
                .record_metric_with_retention(point, self.retention_secs)
                .await
            {
                tracing::warn!(error = %e, "failed to persist metric sample");
            }
        } else {
            tracing::warn!(
                ts = self.ts,
                "skipping metric without CPU baseline or with oversized counters"
            );
        }
        if !self.snapshots.is_empty()
            && let Err(e) = db
                .insert_process_snapshots_with_retention(
                    self.ts,
                    &self.snapshots,
                    self.retention_secs,
                )
                .await
        {
            tracing::warn!(error = %e, "failed to persist process snapshots");
        }
        cooldowns.notify(db, self.ts, self.active).await;
        crate::notify::spawn_dispatch(db.clone(), self.notify, self.events);
        if !self.rule_events.is_empty() {
            crate::alert::spawn_rule_dispatch(db.clone(), self.rule_events);
        }
    }
}

/// 启动受监督的后台采样任务；收到 `stop_rx` 信号后安全退出并释放持久化协程。
pub fn spawn_collector_managed(
    hub: MetricsHub,
    db: Db,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    // 单写者保证告警按采样顺序处理；SQLite 忙时不阻塞广播，也不无限积压。
    let (tx, mut rx) = mpsc::channel::<PendingRecord>(1);
    let writer_hub = hub.clone();
    tokio::spawn(async move {
        let mut cooldowns = Cooldowns::default();
        while let Some(record) = rx.recv().await {
            if !writer_hub.monitor_enabled() {
                continue;
            }
            record.persist(&db, &mut cooldowns).await;
        }
    });
    tokio::spawn(async move {
        let mut collector = Collector::new();
        let mut last_write = tokio::time::Instant::now();
        let mut ticker = tokio::time::interval(Duration::from_millis(SAMPLE_INTERVAL_MS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
                tick = ticker.tick() => {
                    match collector.collect(now_ms()) {
                        Ok(s) => {
                            hub.push_sample(s);
                            if !hub.monitor_enabled() {
                                continue;
                            }
                            let interval = hub.history_config().persist_interval();
                            if tick.saturating_duration_since(last_write) >= interval {
                                last_write = tick;
                                let ts = hub.latest_ts().unwrap_or_else(|| (now_ms() / 1000) as i64);
                                let snapshots = top_process_snapshots(ts);
                                let max_cpu = snapshots
                                    .iter()
                                    .map(|p| p.cpu)
                                    .fold(None, |acc: Option<f64>, v| Some(acc.map_or(v, |a| a.max(v))));
                                hub.set_process_cpu(ts, max_cpu);
                                if let Some(mut record) = hub.pending_record() {
                                    record.top_procs = snapshots
                                        .iter()
                                        .filter(|p| p.cpu > 0.0)
                                        .take(3)
                                        .map(|p| TopProc {
                                            pid: p.pid as u32,
                                            name: p.name.clone(),
                                            cpu_pct: p.cpu,
                                            mem_pct: p.mem,
                                        })
                                        .collect();
                                    record.snapshots = snapshots;
                                    if let Err(e) = tx.try_send(record) {
                                        tracing::warn!(error = %e, "skipping metric persistence");
                                    }
                                }
                            }
                        }
                        Err(e) => hub.push_error(e),
                    }
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn parses_cpu_stat_and_computes_usage() {
        let a = "cpu  100 0 50 850 0 0 0 0 0 0\ncpu0 50 0 25 425 0 0 0 0 0 0\ncpu1 50 0 25 425 0 0 0 0 0 0\n";
        let b = "cpu  200 0 100 1700 0 0 0 0 0 0\ncpu0 100 0 50 850 0 0 0 0 0 0\ncpu1 100 0 50 850 0 0 0 0 0 0\n";
        let (ta, ca) = parse_cpu_stat(a).unwrap();
        let (tb, cb) = parse_cpu_stat(b).unwrap();
        assert_eq!(ca.len(), 2);
        assert_eq!(
            ta,
            CpuTimes {
                total: 1000,
                idle: 850
            }
        );
        // 第二个窗口：新增 1000 total，其中 850 idle → 150 busy → 15%
        assert_eq!(cpu_usage_pct(ta, tb), Some(15.0));
        assert_eq!(cpu_usage_pct(ca[0], cb[0]), Some(15.0));
        assert_eq!(cpu_usage_pct(ta, ca[0]), None); // 相同窗口 → None
        assert_eq!(cpu_usage_pct(ca[1], cb[1]), Some(15.0));
    }

    #[test]
    fn parses_meminfo_bytes() {
        let text = "MemTotal:        7990236 kB\nMemFree:         1000000 kB\nMemAvailable:    7283260 kB\nBuffers:            3288 kB\nCached:            99432 kB\nShmem:              4256 kB\nSReclaimable:      37644 kB\nSwapTotal:       2097152 kB\nSwapFree:        2097152 kB\n";
        let m = parse_meminfo(text).unwrap();
        assert_eq!(m.total_bytes, 7990236 * 1024);
        assert_eq!(m.used_bytes, (7990236 - 7283260) * 1024);
        assert_eq!(m.swap_used_bytes, 0);
        assert_eq!(m.cached_bytes, (99432 + 37644 - 4256) * 1024);
    }

    #[test]
    fn parses_netdev_skipping_loopback() {
        let text = "Inter-|   Receive  | Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n    lo: 100 1 0 0 0 0 0 0 100 1 0 0 0 0 0 0\n  eth0: 1481246 5401 0 0 0 0 0 542 1157792 4959 0 0 0 0 0 0\n";
        let m = parse_netdev(text);
        assert!(!m.contains_key("lo"));
        assert_eq!(m.get("eth0"), Some(&(1481246, 1157792)));
    }

    #[test]
    fn filters_virtual_block_devices() {
        assert!(is_virtual_block_name("loop0"));
        assert!(is_virtual_block_name("ram1"));
        assert!(is_virtual_block_name("dm-0"));
        assert!(!is_virtual_block_name("sda"));
        assert!(!is_virtual_block_name("nvme0n1"));
        assert!(!is_virtual_block_name("vda"));
    }

    #[test]
    fn parses_mounts_keeping_real_filesystems() {
        let text = "proc /proc proc rw 0 0\nsysfs /sys sysfs rw 0 0\ntmpfs /run tmpfs rw 0 0\n/dev/sda1 / ext4 rw 0 0\n/dev/loop0 /snap/x squashfs ro 0 0\noverlay /var/lib/docker/overlay2/x overlay rw 0 0\n/dev/sdb /data ext4 rw 0 0\n/dev/sdb /mnt/bind ext4 rw 0 0\n/dev/sdc /usr/src ext4 ro 0 0\n";
        let m = parse_mounts(text);
        let mounts: Vec<&str> = m.iter().map(|(_, mt, _)| mt.as_str()).collect();
        assert_eq!(mounts, vec!["/", "/data"]);
    }

    #[test]
    fn parses_loadavg() {
        let l = parse_loadavg("0.05 0.36 0.62 1/409 912").unwrap();
        assert_eq!(l.running, 1);
        assert_eq!(l.total, 409);
        assert!((l.fifteen - 0.62).abs() < 1e-9);
    }

    fn sample(ts: u64, cpu: Option<f64>) -> Sample {
        Sample {
            timestamp_ms: ts * 1000 + 123,
            uptime_seconds: 1,
            cpu: CpuSample {
                usage_pct: cpu,
                per_core_pct: vec![],
                logical_cores: 1,
                freq_mhz: vec![],
            },
            memory: MemorySample {
                total_bytes: 1,
                used_bytes: 0,
                available_bytes: 1,
                free_bytes: 1,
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
            degraded: vec![],
        }
    }

    #[test]
    fn hub_keeps_history_bounded() {
        let hub = MetricsHub::new();
        let base = sample(0, None);
        for i in 0..(HISTORY_CAPACITY + 10) {
            let mut s = base.clone();
            s.timestamp_ms = i as u64;
            hub.push_sample(s);
        }
        let snap = hub.snapshot();
        assert_eq!(snap.samples.len(), HISTORY_CAPACITY);
        assert_eq!(snap.samples.first().unwrap().timestamp_ms, 10);
        assert_eq!(snap.capacity, HISTORY_CAPACITY as u64);
    }

    #[tokio::test]
    async fn active_tracks_recovery_and_audit_cooldown_is_per_kind() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let hub = MetricsHub::new();
        let mut cooldowns = Cooldowns::default();
        hub.push_sample(sample(100, Some(90.0)));
        assert_eq!(json!(hub.alerts(&db).await.unwrap())["active"], json!([]));
        db.set_setting(
            alerts::CONFIG_KEY,
            r#"{"enabled":true,"cpu_percent":90,"memory_percent":90,"disk_percent":90}"#,
        )
        .await
        .unwrap();
        hub.load_alerts(&db).await;
        hub.pending_record()
            .unwrap()
            .persist(&db, &mut cooldowns)
            .await;
        let (logs, count) = db
            .list_audit(1, 20, Some("system.alert".into()))
            .await
            .unwrap();
        assert_eq!(count, 1);
        let log = &logs[0];
        assert_eq!(log.actor, "system");
        assert_eq!(log.ip, "127.0.0.1");
        assert_eq!(log.target, "cpu");
        assert_eq!(log.result, "warning");
        assert_eq!(log.duration_ms, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&log.detail).unwrap(),
            json!({"kind":"cpu","value":90.0,"threshold":90.0})
        );

        let mut s = sample(115, Some(95.0));
        s.memory.total_bytes = 10_000;
        s.memory.used_bytes = 9128;
        s.memory.available_bytes = 872;
        let fs = |used, total| FsUsageSample {
            device: String::new(),
            mount_point: String::new(),
            fs_type: String::new(),
            used_bytes: used,
            total_bytes: total,
            avail_bytes: 0,
            usage_pct: 100.0,
        };
        s.filesystems = vec![fs(10, 100), fs(45, 50), fs(0, 0)];
        let net = |rx, tx| NetIoSample {
            interface: String::new(),
            operstate: String::new(),
            rx_bytes_per_sec: None,
            tx_bytes_per_sec: None,
            total_rx_bytes: rx,
            total_tx_bytes: tx,
        };
        s.networks = vec![net(10, 30), net(20, 40)];
        hub.push_sample(s);
        hub.pending_record()
            .unwrap()
            .persist(&db, &mut cooldowns)
            .await;
        let data = json!(hub.alerts(&db).await.unwrap());
        assert_eq!(
            data["active"],
            json!([
                {"kind":"cpu","value":95.0,"threshold":90.0,"since_ts":100},
                {"kind":"memory","value":91.3,"threshold":90.0,"since_ts":115},
                {"kind":"disk","value":90.0,"threshold":90.0,"since_ts":115}
            ])
        );
        assert_eq!(data["recent"].as_array().unwrap().len(), 3);
        assert_eq!(data["recent"][0]["kind"], "disk");
        assert_eq!(data["recent"][1]["value"], 91.3);
        assert_eq!(
            data["recent"][2],
            json!({
                "kind":"cpu","value":90.0,"threshold":90.0,"ts":log.created_at
            })
        );
        let points = db.metric_samples(115, 115).await.unwrap();
        assert_eq!(
            points[0],
            MetricPoint {
                ts: 115,
                cpu_percent: 95.0,
                mem_used_bytes: 9128,
                mem_total_bytes: 10_000,
                load1: 0.0,
                net_rx_bytes: 30,
                net_tx_bytes: 70,
                disk_used_bytes: 55,
                disk_total_bytes: 150,
                top_procs: Vec::new(),
            }
        );

        // 恢复和再次越限都发生在持久化间隔之间，重置 since，但不绕过冷却。
        hub.push_sample(sample(116, Some(89.9)));
        hub.push_sample(sample(117, Some(90.1)));
        for (ts, count) in [(699, 3), (700, 4)] {
            hub.push_sample(sample(ts, Some(93.2)));
            hub.pending_record()
                .unwrap()
                .persist(&db, &mut cooldowns)
                .await;
            let data = json!(hub.alerts(&db).await.unwrap());
            assert_eq!(
                data["active"],
                json!([
                    {"kind":"cpu","value":93.2,"threshold":90.0,"since_ts":117}
                ])
            );
            assert_eq!(data["recent"].as_array().unwrap().len(), count);
        }
        hub.push_sample(sample(701, None));
        assert!(hub.pending_record().unwrap().point.is_none());
        assert_eq!(json!(hub.alerts(&db).await.unwrap())["active"], json!([]));
    }

    #[tokio::test]
    async fn alert_events_respect_duration_repeat_and_recovery() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        db.set_setting(
            alerts::CONFIG_KEY,
            r#"{"enabled":true,"cpu_percent":90,"memory_percent":90,"disk_percent":90}"#,
        )
        .await
        .unwrap();
        db.set_setting(
            crate::notify::CONFIG_KEY,
            r#"{"recovery":true,"repeat_secs":30,"duration_secs":60,"channels":[]}"#,
        )
        .await
        .unwrap();
        let hub = MetricsHub::new();
        hub.load_alerts(&db).await;

        hub.push_sample(sample(100, Some(95.0)));
        assert!(hub.pending_record().unwrap().events.is_empty());
        hub.push_sample(sample(159, Some(95.0)));
        assert!(hub.pending_record().unwrap().events.is_empty());

        hub.push_sample(sample(160, Some(95.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.events.len(), 1);
        let first = record.events[0].clone();
        assert_eq!(first.kind, "cpu");
        assert_eq!(first.event, "firing");
        assert_eq!(first.value, 95.0);
        assert_eq!(first.threshold, 90.0);
        assert_eq!(first.ts, 160);
        crate::notify::dispatch(db.clone(), record.notify.clone(), record.events.clone()).await;

        hub.push_sample(sample(170, Some(95.0)));
        assert!(hub.pending_record().unwrap().events.is_empty());
        hub.push_sample(sample(190, Some(95.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.events.len(), 1);
        assert_eq!(record.events[0].event, "firing");
        assert_eq!(record.events[0].ts, 190);

        hub.push_sample(sample(200, Some(10.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.events.len(), 1);
        assert_eq!(record.events[0].event, "resolved");
        assert_eq!(record.events[0].value, 95.0);
        assert_eq!(record.events[0].threshold, 90.0);
        crate::notify::dispatch(db.clone(), record.notify.clone(), record.events.clone()).await;

        hub.push_sample(sample(260, Some(10.0)));
        assert!(hub.pending_record().unwrap().events.is_empty());
        hub.push_sample(sample(300, Some(95.0)));
        assert!(hub.pending_record().unwrap().events.is_empty());
        hub.push_sample(sample(360, Some(95.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.events.len(), 1);
        assert_eq!(record.events[0].event, "firing");

        let rows = db.list_alert_events(10).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].event, "resolved");
        assert_eq!(rows[1].event, "firing");
        assert_eq!(rows[0].sent, 0);
        assert_eq!(rows[0].failed, 0);
        assert_eq!(rows[0].kind, "cpu");
        assert!(rows[0].detail.contains("\"sent\":0"));
    }

    #[tokio::test]
    async fn alert_events_can_disable_repeat_and_recovery() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        db.set_setting(
            alerts::CONFIG_KEY,
            r#"{"enabled":true,"cpu_percent":90,"memory_percent":90,"disk_percent":90}"#,
        )
        .await
        .unwrap();
        db.set_setting(
            crate::notify::CONFIG_KEY,
            r#"{"recovery":false,"repeat_secs":0,"duration_secs":0,"channels":[]}"#,
        )
        .await
        .unwrap();
        let hub = MetricsHub::new();
        hub.load_alerts(&db).await;
        hub.push_sample(sample(10, Some(95.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.events.len(), 1);
        assert_eq!(record.events[0].event, "firing");
        for ts in [40, 70, 100] {
            hub.push_sample(sample(ts, Some(95.0)));
            assert!(hub.pending_record().unwrap().events.is_empty());
        }
        hub.push_sample(sample(130, Some(10.0)));
        assert!(hub.pending_record().unwrap().events.is_empty());
        hub.push_sample(sample(160, Some(95.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.events.len(), 1);
        assert_eq!(record.events[0].event, "firing");
    }

    #[tokio::test]
    async fn rule_engine_events_persist_and_resolve_via_monitor_loop() {
        use crate::alert::RuleInput;

        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let input = RuleInput::parse(&json!({
            "name": "cpu high",
            "metric": "cpu",
            "operator": "gt",
            "threshold": 90,
            "duration_sec": 0,
            "level": "warning",
            "enabled": true,
            "channels": []
        }))
        .unwrap();
        let rule = db.insert_alert_rule(&input).await.unwrap();
        let hub = MetricsHub::new();
        hub.load_alerts(&db).await;

        hub.push_sample(sample(100, Some(95.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.rule_events.len(), 1);
        assert_eq!(record.rule_events[0].event, "firing");
        crate::alert::dispatch_rule_events(&db, record.rule_events.clone()).await;
        let open = db
            .list_alert_events_filtered(
                Some("open"),
                Some("warning"),
                Some("cpu"),
                Some(rule.id),
                10,
            )
            .await
            .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].value, 95.0);
        assert_eq!(open[0].rule_name, "cpu high");
        assert_eq!(open[0].status, "open");

        hub.push_sample(sample(110, Some(10.0)));
        let record = hub.pending_record().unwrap();
        assert_eq!(record.rule_events.len(), 1);
        assert_eq!(record.rule_events[0].event, "resolved");
        crate::alert::dispatch_rule_events(&db, record.rule_events.clone()).await;
        let resolved = db
            .list_alert_events_filtered(
                Some("resolved"),
                Some("warning"),
                Some("cpu"),
                Some(rule.id),
                10,
            )
            .await
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].resolved_at, Some(110));
        assert!(db.latest_open_rule_event(rule.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn monitor_disabled_keeps_realtime_samples_but_skips_alerts_and_persistence() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        db.set_setting(
            alerts::CONFIG_KEY,
            r#"{"enabled":true,"cpu_percent":90,"memory_percent":90,"disk_percent":90}"#,
        )
        .await
        .unwrap();
        let hub = MetricsHub::new();
        hub.load_alerts(&db).await;

        hub.set_monitor_enabled(false);
        hub.push_sample(sample(100, Some(95.0)));
        assert_eq!(hub.snapshot().samples.len(), 1);
        assert!(hub.pending_record().is_none());
        assert_eq!(json!(hub.alerts(&db).await.unwrap())["active"], json!([]));
        assert!(db.list_alert_events(10).await.unwrap().is_empty());

        // 重新启用 monitor 后恢复告警与持久化。
        hub.set_monitor_enabled(true);
        hub.push_sample(sample(110, Some(95.0)));
        assert!(hub.pending_record().is_some());
        assert_eq!(
            json!(hub.alerts(&db).await.unwrap())["active"][0]["kind"],
            "cpu"
        );
    }

    #[tokio::test]
    async fn alert_event_history_keeps_latest_two_hundred() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        for i in 0..205 {
            let event = crate::notify::AlertEvent {
                kind: "memory".into(),
                event: "firing".into(),
                value: i as f64,
                threshold: 90.0,
                ts: 1000 + i,
            };
            db.insert_alert_event(&event, 1, 0, "{}").await.unwrap();
        }
        let rows = db.list_alert_events(500).await.unwrap();
        assert_eq!(rows.len(), 200);
        assert_eq!(rows[0].ts, 1204);
        assert_eq!(rows[199].ts, 1005);
    }
}
