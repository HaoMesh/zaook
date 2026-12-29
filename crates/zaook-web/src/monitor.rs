//! 阶段 3：系统概览与实时监控页面（纯 Rust NSH）。
//!
//! 数据来源：
//! - 连接建立时服务端主动下发 `snapshot`（含系统静态信息 + 最近采样历史），用于首屏与断线重同步；
//! - 之后每秒推送 `sample`；
//! - 断线后 3 秒自动重连。

use std::{cell::Cell, ops::Deref, rc::Rc};

use nsh_base::{button, dialog, theme};
use nsh_core::prelude::*;
use serde::Deserialize;

use crate::ui::{
    Tone, button_danger_outline, button_primary_state, button_secondary_state, card, field_group,
    filter_chip, inline_alert, status_badge, text_field, tone_fg,
};
use serde_json::json;

const HISTORY_POINTS: usize = 60;
const MAX_ROWS: usize = 8;

// ---------------------------------------------------------------------------
// 与后端 `metrics.rs` 对齐的数据结构
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Default, PartialEq)]
pub struct SystemStatic {
    pub hostname: String,
    pub os_name: String,
    pub kernel_version: String,
    pub arch: String,
    pub cpu_model: String,
    pub logical_cores: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Sample {
    pub timestamp_ms: u64,
    pub uptime_seconds: u64,
    pub cpu: CpuSample,
    pub memory: MemorySample,
    pub load: LoadSample,
    pub disks: Vec<DiskIoSample>,
    pub networks: Vec<NetIoSample>,
    pub filesystems: Vec<FsUsageSample>,
    #[serde(default)]
    pub degraded: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CpuSample {
    pub usage_pct: Option<f64>,
    #[serde(default)]
    pub per_core_pct: Vec<Option<f64>>,
    pub logical_cores: usize,
    #[serde(default)]
    pub freq_mhz: Vec<f64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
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

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LoadSample {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
    pub running: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct DiskIoSample {
    pub device: String,
    pub read_bytes_per_sec: Option<f64>,
    pub write_bytes_per_sec: Option<f64>,
    pub read_iops: Option<f64>,
    pub write_iops: Option<f64>,
    pub total_read_bytes: u64,
    pub total_write_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct NetIoSample {
    pub interface: String,
    pub operstate: String,
    pub rx_bytes_per_sec: Option<f64>,
    pub tx_bytes_per_sec: Option<f64>,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct FsUsageSample {
    pub device: String,
    pub mount_point: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
    pub usage_pct: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct MetricsSnapshot {
    pub system: SystemStatic,
    pub interval_ms: u64,
    pub capacity: u64,
    pub samples: Vec<Sample>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct TopProc {
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cpu_pct: f64,
    #[serde(default)]
    pub mem_pct: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[allow(dead_code)]
pub struct HistoryPoint {
    #[serde(default)]
    pub ts: i64,
    #[serde(default)]
    pub cpu_percent: f64,
    #[serde(default)]
    pub mem_used_bytes: u64,
    #[serde(default)]
    pub mem_total_bytes: u64,
    #[serde(default)]
    pub load1: f64,
    #[serde(default)]
    pub net_rx_bytes: u64,
    #[serde(default)]
    pub net_tx_bytes: u64,
    #[serde(default)]
    pub disk_used_bytes: u64,
    #[serde(default)]
    pub disk_total_bytes: u64,
    #[serde(default)]
    pub top_procs: Vec<TopProc>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct HistoryData {
    #[serde(default)]
    pub range: String,
    #[serde(default)]
    pub points: Vec<HistoryPoint>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct AlertConfig {
    pub enabled: bool,
    pub cpu_percent: f64,
    pub memory_percent: f64,
    pub disk_percent: f64,
}

impl Default for AlertConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cpu_percent: 90.0,
            memory_percent: 90.0,
            disk_percent: 90.0,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[allow(dead_code)]
pub struct ActiveAlert {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub threshold: f64,
    #[serde(default)]
    pub since_ts: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[allow(dead_code)]
pub struct RecentAlert {
    #[serde(default)]
    pub ts: i64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub threshold: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AlertsData {
    #[serde(default)]
    pub config: AlertConfig,
    #[serde(default)]
    pub active: Vec<ActiveAlert>,
    #[serde(default)]
    pub recent: Vec<RecentAlert>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NotifyChannel {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub url: String,
    pub token: String,
    pub target: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct NotifyConfigData {
    pub recovery: bool,
    pub repeat_secs: u32,
    pub duration_secs: u32,
    pub channels: Vec<NotifyChannel>,
}

impl Default for NotifyConfigData {
    fn default() -> Self {
        Self {
            recovery: true,
            repeat_secs: 1800,
            duration_secs: 60,
            channels: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct NotifyEvent {
    #[serde(default)]
    pub ts: i64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub threshold: f64,
    #[serde(default)]
    pub sent: i64,
    #[serde(default)]
    pub failed: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct NotifyData {
    #[serde(default)]
    pub config: NotifyConfigData,
    #[serde(default)]
    pub events: Vec<NotifyEvent>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct NotifyTestResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum WsInbound {
    #[serde(rename = "snapshot")]
    Snapshot { data: MetricsSnapshot },
    #[serde(rename = "sample")]
    Sample { data: Sample },
    #[serde(rename = "error")]
    Error { message: String },
    #[serde(rename = "pong")]
    Pong {},
}

// ---------------------------------------------------------------------------
// 格式化
// ---------------------------------------------------------------------------

fn dash() -> String {
    "--".to_string()
}

pub fn fmt_bytes(v: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = v as f64;
    let mut idx = 0;
    while value >= 1024.0 && idx < UNITS.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{v} B")
    } else {
        format!("{value:.1} {}", UNITS[idx])
    }
}

fn fmt_rate(v: Option<f64>) -> String {
    match v {
        Some(bps) if bps >= 0.0 => format!("{}/s", fmt_bytes(bps.round() as u64)),
        _ => dash(),
    }
}

fn fmt_pct(v: Option<f64>) -> String {
    match v {
        Some(p) => format!("{p:.1}%"),
        None => dash(),
    }
}

fn fmt_f1(v: f64) -> String {
    format!("{v:.1}")
}

fn fmt_clock(ms: u64) -> String {
    crate::pages::format_datetime_utc8(ms)
}

fn mem_pct(s: &Sample) -> f64 {
    if s.memory.total_bytes == 0 {
        0.0
    } else {
        (s.memory.used_bytes as f64 / s.memory.total_bytes as f64 * 100.0).clamp(0.0, 100.0)
    }
}

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

pub struct Inner {
    pub system: Signal<Option<SystemStatic>>,
    pub latest: Signal<Option<Sample>>,
    pub cpu_hist: Signal<Vec<f64>>,
    pub mem_hist: Signal<Vec<f64>>,
    pub status: Signal<SharedString>,
    pub connected: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    connecting: Cell<bool>,
    owner: Owner,
    started: Cell<bool>,
    pub history_range: Signal<SharedString>,
    pub history: Signal<Vec<HistoryPoint>>,
    pub history_loading: Signal<bool>,
    pub history_error: Signal<Option<SharedString>>,
    pub history_pick: Signal<Option<usize>>,
    pub alerts: Signal<Option<AlertsData>>,
    pub alert_open: Signal<bool>,
    pub alert_saving: Signal<bool>,
    pub alert_error: Signal<Option<SharedString>>,
    pub alert_notice: Signal<Option<SharedString>>,
    pub alert_enabled: Signal<bool>,
    pub alert_cpu: Signal<String>,
    pub alert_mem: Signal<String>,
    pub alert_disk: Signal<String>,
    pub notify_open: Signal<bool>,
    pub notify_saving: Signal<bool>,
    pub notify_testing: Signal<bool>,
    pub notify_error: Signal<Option<SharedString>>,
    pub notify_test_result: Signal<Option<SharedString>>,
    pub notify_test_ok: Signal<bool>,
    pub notify_channels: Signal<Vec<NotifyChannel>>,
    pub notify_events: Signal<Vec<NotifyEvent>>,
    pub notify_recovery: Signal<bool>,
    pub notify_duration: Signal<String>,
    pub notify_repeat: Signal<String>,
    pub notify_editing: Signal<i32>,
    pub notify_form_name: Signal<String>,
    pub notify_form_kind: Signal<String>,
    pub notify_form_url: Signal<String>,
    pub notify_form_token: Signal<String>,
    pub notify_form_target: Signal<String>,
}

#[derive(Clone)]
pub struct MonitorState {
    inner: Rc<Inner>,
}

impl Deref for MonitorState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.inner
    }
}

impl MonitorState {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(Inner {
                system: signal::<Option<SystemStatic>>(None),
                latest: signal::<Option<Sample>>(None),
                cpu_hist: signal::<Vec<f64>>(Vec::new()),
                mem_hist: signal::<Vec<f64>>(Vec::new()),
                status: signal::<SharedString>(SharedString::from(nsh_core::t!("monitor.ws_idle"))),
                connected: signal::<bool>(false),
                error: signal::<Option<SharedString>>(None),
                connecting: Cell::new(false),
                owner: Owner::current(),
                started: Cell::new(false),
                history_range: signal::<SharedString>(SharedString::from("1h")),
                history: signal::<Vec<HistoryPoint>>(Vec::new()),
                history_loading: signal::<bool>(false),
                history_error: signal::<Option<SharedString>>(None),
                history_pick: signal::<Option<usize>>(None),
                alerts: signal::<Option<AlertsData>>(None),
                alert_open: signal::<bool>(false),
                alert_saving: signal::<bool>(false),
                alert_error: signal::<Option<SharedString>>(None),
                alert_notice: signal::<Option<SharedString>>(None),
                alert_enabled: signal::<bool>(false),
                alert_cpu: signal::<String>("90".to_string()),
                alert_mem: signal::<String>("90".to_string()),
                alert_disk: signal::<String>("90".to_string()),
                notify_open: signal::<bool>(false),
                notify_saving: signal::<bool>(false),
                notify_testing: signal::<bool>(false),
                notify_error: signal::<Option<SharedString>>(None),
                notify_test_result: signal::<Option<SharedString>>(None),
                notify_test_ok: signal::<bool>(false),
                notify_channels: signal::<Vec<NotifyChannel>>(Vec::new()),
                notify_events: signal::<Vec<NotifyEvent>>(Vec::new()),
                notify_recovery: signal::<bool>(true),
                notify_duration: signal::<String>("60".to_string()),
                notify_repeat: signal::<String>("1800".to_string()),
                notify_editing: signal::<i32>(-1),
                notify_form_name: signal::<String>(String::new()),
                notify_form_kind: signal::<String>("webhook".to_string()),
                notify_form_url: signal::<String>(String::new()),
                notify_form_token: signal::<String>(String::new()),
                notify_form_target: signal::<String>(String::new()),
            }),
        }
    }

    fn apply_snapshot(&self, snap: MetricsSnapshot) {
        self.system.set(Some(snap.system));
        let cpu_hist: Vec<f64> = snap
            .samples
            .iter()
            .filter_map(|s| s.cpu.usage_pct)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .take(HISTORY_POINTS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let mem_hist: Vec<f64> = snap
            .samples
            .iter()
            .map(mem_pct)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .take(HISTORY_POINTS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        self.cpu_hist.set(cpu_hist);
        self.mem_hist.set(mem_hist);
        if let Some(last) = snap.samples.last() {
            self.latest.set(Some(last.clone()));
        }
        self.error.set(snap.last_error.map(SharedString::from));
    }

    fn apply_sample(&self, sample: Sample) {
        if let Some(cpu) = sample.cpu.usage_pct {
            push_history(&self.cpu_hist, cpu);
        }
        push_history(&self.mem_hist, mem_pct(&sample));
        self.latest.set(Some(sample));
        self.error.set(None);
    }
}

impl Default for MonitorState {
    fn default() -> Self {
        Self::new()
    }
}

fn push_history(sig: &Signal<Vec<f64>>, value: f64) {
    sig.update(|list| {
        list.push(value);
        if list.len() > HISTORY_POINTS {
            let overflow = list.len() - HISTORY_POINTS;
            list.drain(0..overflow);
        }
    });
}

// ---------------------------------------------------------------------------
// WebSocket 连接（wasm32）
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
thread_local! {
    static METRICS_SOCKET: std::cell::RefCell<Option<web_sys::WebSocket>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_arch = "wasm32")]
fn ws_metrics_url() -> String {
    let base = crate::api_base();
    let mut url = if base.is_empty() {
        if let Some(win) = web_sys::window() {
            let loc = win.location();
            let scheme = if loc.protocol().map(|p| p == "https:").unwrap_or(false) {
                "wss"
            } else {
                "ws"
            };
            format!(
                "{scheme}://{}/api/v1/ws/metrics",
                loc.host().unwrap_or_else(|_| "127.0.0.1".into())
            )
        } else {
            "ws://127.0.0.1/api/v1/ws/metrics".to_string()
        }
    } else {
        format!(
            "{}/api/v1/ws/metrics",
            base.replacen("http://", "ws://", 1)
                .replacen("https://", "wss://", 1)
        )
    };
    if let Some(token) = crate::session_token() {
        url.push_str("?token=");
        url.push_str(&token);
    }
    url
}

impl MonitorState {
    /// 进入监控页时确保 WebSocket 已建立（幂等）。
    pub fn ensure_connected(&self) {
        #[cfg(target_arch = "wasm32")]
        {
            if self.connecting.get() {
                return;
            }
            self.connecting.set(true);
            self.open_socket();
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn open_socket(&self) {
        use futures_channel::mpsc;
        use wasm_bindgen::{JsCast, closure::Closure};
        use web_sys::{MessageEvent, WebSocket};

        enum WsMsg {
            Open,
            Snapshot(MetricsSnapshot),
            Sample(Sample),
            ServerError(String),
            Closed,
        }

        let url = ws_metrics_url();
        self.status
            .set(SharedString::from(nsh_core::t!("monitor.ws_connecting")));
        let ws = match WebSocket::new(&url) {
            Ok(w) => w,
            Err(_) => {
                self.status
                    .set(SharedString::from(nsh_core::t!("monitor.ws_failed")));
                self.schedule_retry();
                return;
            }
        };
        let (tx, mut rx) = mpsc::unbounded::<WsMsg>();

        let tx_open = tx.clone();
        let on_open = Closure::<dyn FnMut()>::new(move || {
            let _ = tx_open.unbounded_send(WsMsg::Open);
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        on_open.forget();

        let tx_msg = tx.clone();
        let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let Some(raw) = e.data().as_string() else {
                return;
            };
            let Ok(msg) = serde_json::from_str::<WsInbound>(&raw) else {
                return;
            };
            let _ = match msg {
                WsInbound::Snapshot { data } => tx_msg.unbounded_send(WsMsg::Snapshot(data)),
                WsInbound::Sample { data } => tx_msg.unbounded_send(WsMsg::Sample(data)),
                WsInbound::Error { message } => tx_msg.unbounded_send(WsMsg::ServerError(message)),
                WsInbound::Pong {} => Ok(()),
            };
        });
        ws.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));
        on_msg.forget();

        let tx_close = tx.clone();
        let on_close = Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |_| {
            let _ = tx_close.unbounded_send(WsMsg::Closed);
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        on_close.forget();

        let on_error = Closure::<dyn FnMut()>::new(|| {});
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_error.forget();

        METRICS_SOCKET.with(move |slot| {
            *slot.borrow_mut() = Some(ws);
        });

        let state = self.clone();
        spawn(async move {
            while let Ok(msg) = rx.recv().await {
                match msg {
                    WsMsg::Open => {
                        state.connected.set(true);
                        state
                            .status
                            .set(SharedString::from(nsh_core::t!("monitor.ws_connected")));
                        state.error.set(None);
                    }
                    WsMsg::Snapshot(snap) => {
                        state.apply_snapshot(snap);
                    }
                    WsMsg::Sample(sample) => {
                        state.apply_sample(sample);
                    }
                    WsMsg::ServerError(message) => {
                        state.error.set(Some(SharedString::from(message)));
                    }
                    WsMsg::Closed => {
                        state.connected.set(false);
                        state
                            .status
                            .set(SharedString::from(nsh_core::t!("monitor.ws_disconnected")));
                        state.schedule_retry();
                        break;
                    }
                }
            }
        });
    }

    #[cfg(target_arch = "wasm32")]
    fn schedule_retry(&self) {
        // 回调经 NSH `set_timeout` 在所属 Owner 的响应式上下文中执行；
        // 不能在原生 JS 定时器回调里直接写 Signal（会触发 no reactive runtime）。
        let st = self.clone();
        let owner = self.owner;
        owner.clone().run(move || {
            set_timeout(std::time::Duration::from_secs(3), move || {
                st.open_socket();
            });
        });
    }

    fn refresh_history(&self) {
        let st = self.clone();
        let range = st.history_range.get_untracked().to_string();
        st.history_loading.set(true);
        crate::spawn_root(self.owner, async move {
            let path = format!("/api/v1/system/metrics/history?range={range}");
            match crate::api_get_authed::<HistoryData>(&path).await {
                Ok(data) => {
                    st.history.set(data.points);
                    st.history_error.set(None);
                }
                Err(e) => st.history_error.set(Some(SharedString::from(e))),
            }
            st.history_loading.set(false);
        });
    }

    fn refresh_alerts(&self) {
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            if let Ok(data) =
                crate::api_get_authed::<AlertsData>("/api/v1/system/metrics/alerts").await
            {
                st.alerts.set(Some(data));
            }
        });
    }

    fn refresh_history_data(&self) {
        self.refresh_history();
        self.refresh_alerts();
    }

    pub fn ensure_history_started(&self) {
        if self.started.get() {
            return;
        }
        self.started.set(true);
        self.refresh_history_data();
        #[cfg(target_arch = "wasm32")]
        self.schedule_history_poll();
    }

    #[cfg(target_arch = "wasm32")]
    fn schedule_history_poll(&self) {
        let st = self.clone();
        let owner = self.owner;
        owner.run(move || {
            set_timeout(std::time::Duration::from_secs(15), move || {
                st.refresh_history_data();
                st.schedule_history_poll();
            });
        });
    }

    pub fn set_history_range(&self, range: &'static str) {
        if self.history_range.get_untracked().as_ref() == range {
            return;
        }
        self.history_range.set(SharedString::from(range));
        self.history_pick.set(None);
        self.refresh_history();
    }

    pub fn open_alert_modal(&self) {
        let cfg = self
            .alerts
            .get_untracked()
            .map(|a| a.config)
            .unwrap_or_default();
        self.alert_enabled.set(cfg.enabled);
        self.alert_cpu.set(trim_number(cfg.cpu_percent));
        self.alert_mem.set(trim_number(cfg.memory_percent));
        self.alert_disk.set(trim_number(cfg.disk_percent));
        self.alert_error.set(None);
        self.alert_notice.set(None);
        self.alert_open.set(true);
        self.refresh_alerts();
    }

    pub fn close_alert_modal(&self) {
        if self.alert_saving.get_untracked() {
            return;
        }
        self.alert_open.set(false);
    }

    pub fn save_alerts(&self) {
        if self.alert_saving.get_untracked() {
            return;
        }
        let parsed = (
            parse_threshold(&self.alert_cpu.get_untracked()),
            parse_threshold(&self.alert_mem.get_untracked()),
            parse_threshold(&self.alert_disk.get_untracked()),
        );
        let (Some(cpu), Some(mem), Some(disk)) = parsed else {
            self.alert_error
                .set(Some(SharedString::from(t!("monitor.alerts_invalid"))));
            return;
        };
        let enabled = self.alert_enabled.get_untracked();
        self.alert_saving.set(true);
        self.alert_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({
                "enabled": enabled,
                "cpu_percent": cpu,
                "memory_percent": mem,
                "disk_percent": disk,
            });
            match crate::api_put_authed::<AlertsData>("/api/v1/system/metrics/alerts", &body).await
            {
                Ok(data) => {
                    st.alerts.set(Some(data));
                    st.alert_open.set(false);
                    st.alert_notice
                        .set(Some(SharedString::from(t!("monitor.alerts_saved"))));
                }
                Err(e) => st.alert_error.set(Some(SharedString::from(e))),
            }
            st.alert_saving.set(false);
        });
    }

    // -----------------------------------------------------------------------
    // 告警通知渠道与规则
    // -----------------------------------------------------------------------

    pub fn open_notify_modal(&self) {
        self.notify_channels.set(Vec::new());
        self.notify_events.set(Vec::new());
        self.notify_recovery.set(true);
        self.notify_duration.set("60".to_string());
        self.notify_repeat.set("1800".to_string());
        self.notify_error.set(None);
        self.notify_test_result.set(None);
        self.notify_reset_form();
        self.notify_open.set(true);
        self.refresh_notify(true);
    }

    pub fn close_notify_modal(&self) {
        if self.notify_saving.get_untracked() {
            return;
        }
        self.notify_open.set(false);
    }

    pub fn notify_reset_form(&self) {
        self.notify_editing.set(-1);
        self.notify_form_name.set(String::new());
        self.notify_form_kind.set("webhook".to_string());
        self.notify_form_url.set(String::new());
        self.notify_form_token.set(String::new());
        self.notify_form_target.set(String::new());
    }

    fn refresh_notify(&self, apply_draft: bool) {
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            if let Ok(data) =
                crate::api_get_authed::<NotifyData>("/api/v1/system/metrics/alerts/notify").await
            {
                st.notify_events.set(data.events);
                if apply_draft && !st.notify_saving.get_untracked() {
                    st.notify_channels.set(data.config.channels);
                    st.notify_recovery.set(data.config.recovery);
                    st.notify_duration
                        .set(data.config.duration_secs.to_string());
                    st.notify_repeat.set(data.config.repeat_secs.to_string());
                }
            }
        });
    }

    fn notify_draft_channel(&self) -> NotifyChannel {
        let editing = self.notify_editing.get_untracked();
        let existing = self.notify_channels.get_untracked();
        let (id, enabled) = usize::try_from(editing)
            .ok()
            .and_then(|index| existing.get(index))
            .map(|channel| (channel.id.clone(), channel.enabled))
            .unwrap_or_else(|| (next_channel_id(&existing), true));
        NotifyChannel {
            id,
            name: self.notify_form_name.get_untracked().trim().to_string(),
            kind: self.notify_form_kind.get_untracked().trim().to_string(),
            enabled,
            url: self.notify_form_url.get_untracked().trim().to_string(),
            token: self.notify_form_token.get_untracked().trim().to_string(),
            target: self.notify_form_target.get_untracked().trim().to_string(),
        }
    }

    pub fn notify_save_channel(&self) {
        let channel = self.notify_draft_channel();
        if notify_channel_issue(&channel) {
            self.notify_error.set(Some(SharedString::from(
                t!("monitor.notify_invalid_channel").to_string(),
            )));
            return;
        }
        let editing = self.notify_editing.get_untracked();
        self.notify_channels.update(|list| {
            if let Ok(index) = usize::try_from(editing)
                && let Some(slot) = list.get_mut(index)
            {
                *slot = channel.clone();
                return;
            }
            list.push(channel.clone());
        });
        self.notify_error.set(None);
        self.notify_reset_form();
    }

    pub fn notify_toggle_channel(&self, index: usize) {
        self.notify_channels.update(|list| {
            if let Some(channel) = list.get_mut(index) {
                channel.enabled = !channel.enabled;
            }
        });
    }

    pub fn notify_edit_channel(&self, index: usize) {
        let Some(channel) = self.notify_channels.get_untracked().get(index).cloned() else {
            return;
        };
        self.notify_editing.set(index as i32);
        self.notify_form_name.set(channel.name);
        self.notify_form_kind.set(channel.kind);
        self.notify_form_url.set(channel.url);
        self.notify_form_token.set(channel.token);
        self.notify_form_target.set(channel.target);
        self.notify_error.set(None);
    }

    pub fn notify_remove_channel(&self, index: usize) {
        self.notify_channels.update(|list| {
            if index < list.len() {
                list.remove(index);
            }
        });
        if self.notify_editing.get_untracked() >= index as i32 {
            self.notify_reset_form();
        }
    }

    pub fn notify_save(&self) {
        if self.notify_saving.get_untracked() {
            return;
        }
        let duration = parse_secs(&self.notify_duration.get_untracked(), 3600);
        let repeat = parse_secs(&self.notify_repeat.get_untracked(), 86_400);
        let (Some(duration_secs), Some(repeat_secs)) = (duration, repeat) else {
            self.notify_error.set(Some(SharedString::from(
                t!("monitor.notify_invalid_rule").to_string(),
            )));
            return;
        };
        let config = NotifyConfigData {
            recovery: self.notify_recovery.get_untracked(),
            repeat_secs,
            duration_secs,
            channels: self.notify_channels.get_untracked(),
        };
        self.notify_saving.set(true);
        self.notify_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({
                "recovery": config.recovery,
                "repeat_secs": config.repeat_secs,
                "duration_secs": config.duration_secs,
                "channels": config.channels.iter().map(notify_channel_json).collect::<Vec<_>>(),
            });
            match crate::api_put_authed::<NotifyData>("/api/v1/system/metrics/alerts/notify", &body)
                .await
            {
                Ok(data) => {
                    st.notify_channels.set(data.config.channels);
                    st.notify_recovery.set(data.config.recovery);
                    st.notify_duration
                        .set(data.config.duration_secs.to_string());
                    st.notify_repeat.set(data.config.repeat_secs.to_string());
                    st.notify_events.set(data.events);
                    st.notify_open.set(false);
                    st.alert_notice.set(Some(SharedString::from(
                        t!("monitor.notify_saved").to_string(),
                    )));
                }
                Err(e) => st.notify_error.set(Some(SharedString::from(e))),
            }
            st.notify_saving.set(false);
        });
    }

    pub fn notify_test_channel(&self, index: usize) {
        let Some(channel) = self.notify_channels.get_untracked().get(index).cloned() else {
            return;
        };
        self.notify_run_test(channel);
    }

    pub fn notify_test_draft(&self) {
        if self.notify_testing.get_untracked() {
            return;
        }
        let mut channel = self.notify_draft_channel();
        if channel.name.is_empty() {
            channel.name = notify_kind_label(&channel.kind);
        }
        channel.id = "draft".to_string();
        if notify_channel_issue(&channel) {
            self.notify_error.set(Some(SharedString::from(
                t!("monitor.notify_invalid_channel").to_string(),
            )));
            return;
        }
        self.notify_error.set(None);
        self.notify_run_test(channel);
    }

    fn notify_run_test(&self, channel: NotifyChannel) {
        if self.notify_testing.get_untracked() || self.notify_saving.get_untracked() {
            return;
        }
        self.notify_testing.set(true);
        self.notify_test_result.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = notify_channel_json(&channel);
            match crate::api_post_authed::<NotifyTestResult>(
                "/api/v1/system/metrics/alerts/notify/test",
                &body,
            )
            .await
            {
                Ok(result) => {
                    st.notify_test_ok.set(result.ok);
                    if result.ok {
                        st.notify_test_result.set(Some(SharedString::from(
                            t!("monitor.notify_test_ok", name = channel.name.clone()).to_string(),
                        )));
                    } else {
                        let detail = result.error.unwrap_or_default();
                        st.notify_test_result.set(Some(SharedString::from(format!(
                            "{}: {}",
                            channel.name, detail
                        ))));
                    }
                }
                Err(e) => {
                    st.notify_test_ok.set(false);
                    st.notify_test_result.set(Some(SharedString::from(e)));
                }
            }
            st.notify_testing.set(false);
        });
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

fn usage_tone(pct: f64) -> Tone {
    if pct >= 90.0 {
        Tone::Danger
    } else if pct >= 75.0 {
        Tone::Warning
    } else {
        Tone::Success
    }
}

fn thin_bar(
    pct: impl Fn() -> f64 + Copy + 'static,
    tone: impl Fn(f64) -> Tone + Copy + 'static,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .h(px(8.0))
        .rounded(px(999.0))
        .overflow_hidden()
        .bg(move || theme().muted)
        .child(
            view()
                .h(px(8.0))
                .rounded(px(999.0))
                .w(move || relative((pct().clamp(0.0, 100.0) / 100.0) as f32))
                .bg(move || tone_fg(tone(pct()))),
        )
}

fn sparkline(hist: Signal<Vec<f64>>, tone: impl Fn(f64) -> Tone + Copy + 'static) -> View {
    let mut bars: Vec<View> = Vec::with_capacity(HISTORY_POINTS);
    for i in 0..HISTORY_POINTS {
        bars.push(
            view()
                .flex_1()
                .min_w(px(2.0))
                .rounded(px(2.0))
                .bg(move || {
                    let v = hist.get();
                    let start = HISTORY_POINTS.saturating_sub(v.len());
                    if i < start {
                        return tone_fg(Tone::Muted);
                    }
                    tone_fg(tone(v.get(i - start).copied().unwrap_or(0.0)))
                })
                .h(move || {
                    let v = hist.get();
                    let start = HISTORY_POINTS.saturating_sub(v.len());
                    if i < start {
                        return px(2.0);
                    }
                    let val = v.get(i - start).copied().unwrap_or(0.0).clamp(0.0, 100.0);
                    px(((val / 100.0) as f32 * 64.0).max(2.0))
                }),
        );
    }
    view()
        .w_full()
        .min_w(px(0.0))
        .h(px(68.0))
        .flex_row()
        .items_end()
        .gap(px(2.0))
        .overflow_hidden()
        .children(bars)
}

fn header_row(
    system: Signal<Option<SystemStatic>>,
    latest: Signal<Option<Sample>>,
    status: Signal<SharedString>,
    connected: Signal<bool>,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            text(move || match system.get() {
                Some(s) => format!(
                    "{} · {} {} · {} ({} 核)",
                    s.hostname, s.os_name, s.kernel_version, s.cpu_model, s.logical_cores
                ),
                None => nsh_core::t!("monitor.connecting_first"),
            })
            .flex_1()
            .min_w(px(200.0))
            .max_w_full()
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(status_badge(
                    move || status.get().to_string(),
                    move || {
                        if connected.get() {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                ))
                .child(
                    text(move || match latest.get() {
                        Some(s) => {
                            nsh_core::t!("monitor.updated_at", time = fmt_clock(s.timestamp_ms))
                        }
                        None => nsh_core::t!("monitor.updated_pending"),
                    })
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
                ),
        )
}

fn cpu_card(latest: Signal<Option<Sample>>) -> View {
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(
            text(nsh_core::t!("monitor.cpu_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(move || {
                latest
                    .get()
                    .map(|s| fmt_pct(s.cpu.usage_pct))
                    .unwrap_or_else(dash)
            })
            .text_size(px(30.0))
            .font_weight(FontWeight::BOLD)
            .text_color(move || theme().foreground),
        )
        .child(thin_bar(
            move || latest.get().and_then(|s| s.cpu.usage_pct).unwrap_or(0.0),
            usage_tone,
        ))
        .child(
            text(move || {
                let Some(s) = latest.get() else {
                    return dash();
                };
                let cores: Vec<String> = s
                    .cpu
                    .per_core_pct
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let freq = s
                            .cpu
                            .freq_mhz
                            .get(i)
                            .map(|mhz| format!(" @{:.2}GHz", mhz / 1000.0))
                            .unwrap_or_default();
                        format!("C{i} {}{freq}", fmt_pct(*v))
                    })
                    .collect();
                if cores.is_empty() {
                    nsh_core::t!("monitor.cpu_warmup")
                } else {
                    cores.join("  ")
                }
            })
            .text_size(px(11.0))
            .line_height(px(18.0))
            .text_color(move || theme().muted_foreground),
        )
}

fn memory_card(latest: Signal<Option<Sample>>) -> View {
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(
            text(nsh_core::t!("monitor.mem_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(move || {
                latest
                    .get()
                    .map(|s| format!("{:.1}%", mem_pct(&s)))
                    .unwrap_or_else(dash)
            })
            .text_size(px(30.0))
            .font_weight(FontWeight::BOLD)
            .text_color(move || theme().foreground),
        )
        .child(thin_bar(
            move || latest.get().map(|s| mem_pct(&s)).unwrap_or(0.0),
            usage_tone,
        ))
        .child(
            text(move || match latest.get() {
                Some(s) => nsh_core::t!(
                    "monitor.mem_detail",
                    used = fmt_bytes(s.memory.used_bytes),
                    total = fmt_bytes(s.memory.total_bytes),
                    available = fmt_bytes(s.memory.available_bytes),
                    cached = fmt_bytes(s.memory.cached_bytes),
                    buffers = fmt_bytes(s.memory.buffers_bytes)
                ),
                None => dash(),
            })
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            text(move || match latest.get() {
                Some(s) if s.memory.swap_total_bytes == 0 => nsh_core::t!("monitor.swap_none"),
                Some(s) => nsh_core::t!(
                    "monitor.swap_detail",
                    used = fmt_bytes(s.memory.swap_used_bytes),
                    total = fmt_bytes(s.memory.swap_total_bytes)
                ),
                None => dash(),
            })
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            text(move || match latest.get() {
                Some(s) => nsh_core::t!(
                    "monitor.load_detail",
                    one = fmt_f1(s.load.one),
                    five = fmt_f1(s.load.five),
                    fifteen = fmt_f1(s.load.fifteen),
                    running = s.load.running,
                    total = s.load.total
                ),
                None => dash(),
            })
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        )
}

fn trend_card(
    latest: Signal<Option<Sample>>,
    hist: Signal<Vec<f64>>,
    title_key: &'static str,
    which_cpu: bool,
) -> View {
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(
            text(nsh_core::t!(title_key))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(move || {
                latest
                    .get()
                    .map(|s| {
                        if which_cpu {
                            fmt_pct(s.cpu.usage_pct)
                        } else {
                            format!("{:.1}%", mem_pct(&s))
                        }
                    })
                    .unwrap_or_else(dash)
            })
            .text_size(px(18.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || theme().foreground),
        )
        .child(sparkline(hist, usage_tone))
        .child(
            text(move || {
                let v = hist.get();
                if v.is_empty() {
                    return dash();
                }
                let max = v.iter().cloned().fold(f64::MIN, f64::max);
                let min = v.iter().cloned().fold(f64::MAX, f64::min);
                nsh_core::t!(
                    "monitor.range_detail",
                    min = format!("{min:.1}%"),
                    max = format!("{max:.1}%"),
                    count = v.len()
                )
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
}

fn section_title(key: &'static str) -> impl IntoElement {
    text(nsh_core::t!(key))
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground)
}

fn th(label: String, width: f32) -> impl IntoElement {
    text(label)
        .w(px(width))
        .overflow_hidden()
        .truncate()
        .text_size(px(11.0))
        .text_color(move || theme().muted_foreground)
}

fn td_cell(
    value: impl Fn() -> String + Copy + 'static,
    width: f32,
    bold: bool,
) -> impl IntoElement {
    text(value)
        .w(px(width))
        .overflow_hidden()
        .truncate()
        .text_size(if bold { px(12.0) } else { px(11.0) })
        .font_weight(if bold {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(move || {
            if bold {
                theme().foreground
            } else {
                theme().muted_foreground
            }
        })
}

fn empty_hint(text_fn: impl Fn() -> bool + Copy + 'static, key: &'static str) -> impl IntoElement {
    text(move || {
        if text_fn() {
            nsh_core::t!(key)
        } else {
            String::new()
        }
    })
    .text_size(px(12.0))
    .text_color(move || theme().muted_foreground)
}

fn disks_card(latest: Signal<Option<Sample>>) -> View {
    let mut rows: Vec<View> = Vec::with_capacity(MAX_ROWS);
    for i in 0..MAX_ROWS {
        rows.push(view().w_full().flex_col().child(when(
            move || latest.get().map(|s| s.disks.len() > i).unwrap_or(false),
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .child(td_cell(
                        move || {
                            latest
                                .get()
                                .and_then(|s| s.disks.get(i).map(|d| d.device.clone()))
                                .unwrap_or_else(dash)
                        },
                        110.0,
                        true,
                    ))
                    .child(td_cell(
                        move || {
                            latest
                                .get()
                                .and_then(|s| {
                                    s.disks.get(i).map(|d| fmt_rate(d.read_bytes_per_sec))
                                })
                                .unwrap_or_else(dash)
                        },
                        120.0,
                        false,
                    ))
                    .child(td_cell(
                        move || {
                            latest
                                .get()
                                .and_then(|s| {
                                    s.disks.get(i).map(|d| fmt_rate(d.write_bytes_per_sec))
                                })
                                .unwrap_or_else(dash)
                        },
                        120.0,
                        false,
                    ))
            },
        )));
    }
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(section_title("monitor.disks_title"))
        .child(
            scroll().horizontal().w_full().min_w(px(0.0)).child(
                view()
                    .min_w(px(390.0))
                    .w_full()
                    .flex_col()
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .gap(px(12.0))
                            .child(th(nsh_core::t!("monitor.th_device"), 110.0))
                            .child(th(nsh_core::t!("monitor.th_read"), 120.0))
                            .child(th(nsh_core::t!("monitor.th_write"), 120.0)),
                    )
                    .children(rows),
            ),
        )
        .child(empty_hint(
            move || latest.get().map(|s| s.disks.is_empty()).unwrap_or(true),
            "monitor.disks_empty",
        ))
}

fn filesystems_card(latest: Signal<Option<Sample>>) -> View {
    let mut rows: Vec<View> = Vec::with_capacity(MAX_ROWS);
    for i in 0..MAX_ROWS {
        rows.push(view().w_full().flex_col().child(when(
            move || {
                latest
                    .get()
                    .map(|s| s.filesystems.len() > i)
                    .unwrap_or(false)
            },
            move || {
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(4.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                text(move || {
                                    latest
                                        .get()
                                        .and_then(|s| {
                                            s.filesystems.get(i).map(|f| {
                                                format!("{}  ({})", f.mount_point, f.device)
                                            })
                                        })
                                        .unwrap_or_else(dash)
                                })
                                .min_w(px(0.0))
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().foreground),
                            )
                            .child(
                                text(move || {
                                    latest
                                        .get()
                                        .and_then(|s| {
                                            s.filesystems.get(i).map(|f| {
                                                nsh_core::t!(
                                                    "monitor.fs_usage",
                                                    used = fmt_bytes(f.used_bytes),
                                                    total = fmt_bytes(f.total_bytes),
                                                    pct = format!("{:.1}", f.usage_pct)
                                                )
                                            })
                                        })
                                        .unwrap_or_else(dash)
                                })
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                            ),
                    )
                    .child(thin_bar(
                        move || {
                            latest
                                .get()
                                .and_then(|s| s.filesystems.get(i).map(|f| f.usage_pct))
                                .unwrap_or(0.0)
                        },
                        usage_tone,
                    ))
            },
        )));
    }
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(section_title("monitor.fs_title"))
        .children(rows)
        .child(empty_hint(
            move || {
                latest
                    .get()
                    .map(|s| s.filesystems.is_empty())
                    .unwrap_or(true)
            },
            "monitor.fs_empty",
        ))
}

fn networks_card(latest: Signal<Option<Sample>>) -> View {
    let mut rows: Vec<View> = Vec::with_capacity(MAX_ROWS);
    for i in 0..MAX_ROWS {
        rows.push(view().w_full().flex_col().child(when(
            move || latest.get().map(|s| s.networks.len() > i).unwrap_or(false),
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .child(td_cell(
                        move || {
                            latest
                                .get()
                                .and_then(|s| {
                                    s.networks
                                        .get(i)
                                        .map(|n| format!("{} ({})", n.interface, n.operstate))
                                })
                                .unwrap_or_else(dash)
                        },
                        150.0,
                        true,
                    ))
                    .child(td_cell(
                        move || {
                            latest
                                .get()
                                .and_then(|s| {
                                    s.networks.get(i).map(|n| fmt_rate(n.rx_bytes_per_sec))
                                })
                                .unwrap_or_else(dash)
                        },
                        120.0,
                        false,
                    ))
                    .child(td_cell(
                        move || {
                            latest
                                .get()
                                .and_then(|s| {
                                    s.networks.get(i).map(|n| fmt_rate(n.tx_bytes_per_sec))
                                })
                                .unwrap_or_else(dash)
                        },
                        120.0,
                        false,
                    ))
                    .child(td_cell(
                        move || {
                            latest
                                .get()
                                .and_then(|s| {
                                    s.networks.get(i).map(|n| fmt_bytes(n.total_rx_bytes))
                                })
                                .unwrap_or_else(dash)
                        },
                        120.0,
                        false,
                    ))
            },
        )));
    }
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(section_title("monitor.nets_title"))
        .child(
            scroll()
                .horizontal()
                .w_full()
                .min_w(px(0.0))
                .child(view().min_w(px(550.0)).w_full().flex_col().children(rows)),
        )
        .child(empty_hint(
            move || latest.get().map(|s| s.networks.is_empty()).unwrap_or(true),
            "monitor.nets_empty",
        ))
}

const HISTORY_BARS: usize = 120;

fn trim_number(v: f64) -> String {
    if (v.fract()).abs() < f64::EPSILON {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

fn parse_threshold(raw: &str) -> Option<f64> {
    let v: f64 = raw.trim().parse().ok()?;
    if v.is_finite() && (1.0..=100.0).contains(&v) {
        Some(v)
    } else {
        None
    }
}

fn alert_kind_label(kind: &str) -> String {
    match kind {
        "cpu" => t!("monitor.alert_kind_cpu").to_string(),
        "memory" => t!("monitor.alert_kind_memory").to_string(),
        "disk" => t!("monitor.alert_kind_disk").to_string(),
        other => other.to_string(),
    }
}

fn history_value(p: &HistoryPoint, cpu: bool) -> Option<f64> {
    if cpu {
        Some(p.cpu_percent.clamp(0.0, 100.0))
    } else if p.mem_total_bytes > 0 {
        Some((p.mem_used_bytes as f64 / p.mem_total_bytes as f64 * 100.0).clamp(0.0, 100.0))
    } else {
        None
    }
}

fn history_bucket(hist: Signal<Vec<HistoryPoint>>, i: usize, cpu: bool) -> Option<f64> {
    let v = hist.get();
    let n = v.len();
    if n == 0 {
        return None;
    }
    let start = i * n / HISTORY_BARS;
    let end = ((i + 1) * n / HISTORY_BARS).max(start + 1).min(n);
    if start >= n {
        return None;
    }
    let mut sum = 0.0f64;
    let mut cnt = 0usize;
    for p in &v[start..end] {
        if let Some(val) = history_value(p, cpu) {
            sum += val;
            cnt += 1;
        }
    }
    if cnt == 0 {
        None
    } else {
        Some(sum / cnt as f64)
    }
}

fn history_bars(
    hist: Signal<Vec<HistoryPoint>>,
    cpu: bool,
    tone: impl Fn(f64) -> Tone + Copy + 'static,
) -> impl IntoElement {
    let mut bars: Vec<View> = Vec::with_capacity(HISTORY_BARS);
    for i in 0..HISTORY_BARS {
        bars.push(
            view()
                .flex_1()
                .min_w(px(1.0))
                .rounded(px(1.0))
                .bg(move || match history_bucket(hist, i, cpu) {
                    Some(v) => tone_fg(tone(v)),
                    None => tone_fg(Tone::Muted),
                })
                .h(move || match history_bucket(hist, i, cpu) {
                    Some(v) => px(((v / 100.0) as f32 * 96.0).max(2.0)),
                    None => px(2.0),
                }),
        );
    }
    view()
        .w_full()
        .min_w(px(0.0))
        .h(px(100.0))
        .flex_row()
        .items_end()
        .gap(px(1.0))
        .overflow_hidden()
        .children(bars)
}

fn history_stats(hist: Signal<Vec<HistoryPoint>>, cpu: bool) -> String {
    let v = hist.get();
    let mut values: Vec<f64> = v
        .iter()
        .filter_map(|p| history_value(p, cpu))
        .collect::<Vec<_>>();
    if values.is_empty() {
        return dash();
    }
    let min = values.iter().cloned().fold(f64::MAX, f64::min);
    let max = values.iter().cloned().fold(f64::MIN, f64::max);
    let avg = values.iter().sum::<f64>() / values.len() as f64;
    values.clear();
    t!(
        "monitor.history_stats",
        min = format!("{min:.1}"),
        max = format!("{max:.1}"),
        avg = format!("{avg:.1}"),
        count = v.len()
    )
    .to_string()
}

fn history_card(title_key: &'static str, hist: Signal<Vec<HistoryPoint>>, cpu: bool) -> View {
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(
            text(t!(title_key))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(history_bars(hist, cpu, usage_tone))
        .child(
            text(move || history_stats(hist, cpu))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
}

fn history_frames(hist: Signal<Vec<HistoryPoint>>, pick: Signal<Option<usize>>) -> View {
    let cards = each(
        move || {
            hist.get()
                .into_iter()
                .enumerate()
                .rev()
                .take(8)
                .collect::<Vec<(usize, HistoryPoint)>>()
        },
        |item: &(usize, HistoryPoint)| item.0,
        move |item, _| {
            let (index, point) = item.get_untracked();
            let label = format!(
                "{} · {:.1}%",
                crate::pages::format_datetime_utc8(point.ts.max(0) as u64 * 1000),
                point.cpu_percent
            );
            button()
                .h(px(26.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(move || {
                    if pick.get() == Some(index) {
                        theme().primary
                    } else {
                        theme().border
                    }
                })
                .bg(move || theme().background)
                .on_press(move || pick.set(Some(index)))
                .child(
                    text(label)
                        .text_size(px(11.0))
                        .text_color(move || theme().foreground),
                )
        },
    );
    card()
        .w_full()
        .child(
            text(nsh_core::t!("monitor.history_frames_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(cards),
        )
        .child(
            text(move || {
                let Some(index) = pick.get() else {
                    return nsh_core::t!("monitor.history_pick_hint").to_string();
                };
                let Some(point) = hist.get().get(index).cloned() else {
                    return nsh_core::t!("monitor.history_pick_hint").to_string();
                };
                let time = crate::pages::format_datetime_utc8(point.ts.max(0) as u64 * 1000);
                if point.top_procs.is_empty() {
                    return nsh_core::t!("monitor.history_frame_empty", time = time).to_string();
                }
                let procs = point
                    .top_procs
                    .iter()
                    .map(|proc_info| {
                        format!(
                            "{}（{}）{:.1}%",
                            proc_info.name, proc_info.pid, proc_info.cpu_pct
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" / ");
                nsh_core::t!("monitor.history_frame_top", time = time, procs = procs).to_string()
            })
            .text_size(px(12.0))
            .line_height(px(18.0))
            .text_color(move || theme().muted_foreground),
        )
}

fn history_section(state: MonitorState) -> View {
    let hist = state.history;
    let pick = state.history_pick;
    let range = state.history_range;
    let loading = state.history_loading;
    let herror = state.history_error;
    let st1 = state.clone();
    let st2 = state.clone();
    let st3 = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(section_title("monitor.history_title"))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(filter_chip(
                            t!("monitor.history_range_1h").to_string(),
                            move || range.get().as_ref() == "1h",
                            move || st1.set_history_range("1h"),
                        ))
                        .child(filter_chip(
                            t!("monitor.history_range_6h").to_string(),
                            move || range.get().as_ref() == "6h",
                            move || st2.set_history_range("6h"),
                        ))
                        .child(filter_chip(
                            t!("monitor.history_range_24h").to_string(),
                            move || range.get().as_ref() == "24h",
                            move || st3.set_history_range("24h"),
                        )),
                ),
        )
        .child(when(
            move || herror.get().is_some(),
            move || {
                inline_alert(
                    move || herror.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ))
        .child(when(
            move || loading.get() && hist.get().is_empty() && herror.get().is_none(),
            move || {
                text(t!("monitor.history_loading"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
            },
        ))
        .child(when(
            move || !loading.get() && hist.get().is_empty(),
            move || {
                card().child(
                    text(t!("monitor.history_empty"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
            },
        ))
        .child(when(
            move || !hist.get().is_empty(),
            move || {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(12.0))
                    .child(history_card("monitor.history_cpu_title", hist, true))
                    .child(history_card("monitor.history_mem_title", hist, false))
                    .child(history_frames(hist, pick))
            },
        ))
}

fn alert_banner(alerts: Signal<Option<AlertsData>>) -> impl IntoElement {
    when(
        move || alerts.get().map(|a| !a.active.is_empty()).unwrap_or(false),
        move || {
            inline_alert(
                move || {
                    let Some(data) = alerts.get() else {
                        return String::new();
                    };
                    let lines: Vec<String> = data
                        .active
                        .iter()
                        .map(|a| {
                            t!(
                                "monitor.alerts_active_item",
                                kind = alert_kind_label(&a.kind),
                                value = format!("{:.1}", a.value),
                                threshold = trim_number(a.threshold),
                                since = crate::pages::format_datetime_utc8(
                                    a.since_ts.max(0) as u64 * 1000
                                )
                            )
                            .to_string()
                        })
                        .collect();
                    t!("monitor.alerts_active_banner", detail = lines.join("；")).to_string()
                },
                || Tone::Warning,
            )
        },
    )
}

fn alerts_modal(state: MonitorState) -> impl IntoElement {
    let open_state = state.clone();
    let enabled = state.alert_enabled;
    let cpu = state.alert_cpu;
    let mem = state.alert_mem;
    let disk = state.alert_disk;
    let error = state.alert_error;
    let saving = state.alert_saving;
    let alerts = state.alerts;
    let save_state = state.clone();
    let cancel_state = state.clone();
    let notify_state = state.clone();

    let mut recent_rows: Vec<View> = Vec::with_capacity(20);
    for i in 0..20 {
        recent_rows.push(view().w_full().flex_col().child(when(
            move || alerts.get().map(|a| a.recent.len() > i).unwrap_or(false),
            move || {
                text(move || {
                    alerts
                        .get()
                        .and_then(|a| a.recent.get(i).cloned())
                        .map(|r| {
                            t!(
                                "monitor.alerts_recent_item",
                                time =
                                    crate::pages::format_datetime_utc8(r.ts.max(0) as u64 * 1000),
                                kind = alert_kind_label(&r.kind),
                                value = format!("{:.1}", r.value),
                                threshold = trim_number(r.threshold)
                            )
                            .to_string()
                        })
                        .unwrap_or_default()
                })
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().muted_foreground)
            },
        )));
    }

    dialog()
        .on_cancel(move || open_state.close_alert_modal())
        .child(
            view()
                .w_full()
                .h_full()
                .items_center()
                .justify_center()
                .bg(move || theme().foreground.opacity(0.32))
                .child(
                    card()
                        .w(move || px(480.0_f32.min((window().width.0 - 32.0).max(240.0))))
                        .max_h(move || px((window().height.0 - 48.0).max(240.0)))
                        .child(
                            text(t!("monitor.alerts_title"))
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(10.0))
                                .child(filter_chip(
                                    t!("monitor.alerts_enabled").to_string(),
                                    move || enabled.get(),
                                    move || enabled.set(!enabled.get()),
                                ))
                                .child(
                                    text(move || {
                                        if enabled.get() {
                                            t!("monitor.alerts_state_on").to_string()
                                        } else {
                                            t!("monitor.alerts_state_off").to_string()
                                        }
                                    })
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                                ),
                        )
                        .child(field_group(
                            t!("monitor.alerts_cpu").to_string(),
                            text_field("90".to_string(), cpu, move |value| cpu.set(value)),
                            None,
                        ))
                        .child(field_group(
                            t!("monitor.alerts_memory").to_string(),
                            text_field("90".to_string(), mem, move |value| mem.set(value)),
                            None,
                        ))
                        .child(field_group(
                            t!("monitor.alerts_disk").to_string(),
                            text_field("90".to_string(), disk, move |value| disk.set(value)),
                            None,
                        ))
                        .child(
                            text(t!("monitor.alerts_hint"))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(when(
                            move || error.get().is_some(),
                            move || {
                                inline_alert(
                                    move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                                    || Tone::Danger,
                                )
                            },
                        ))
                        .child(
                            text(t!("monitor.alerts_recent_title"))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(when(
                            move || alerts.get().map(|a| a.recent.is_empty()).unwrap_or(true),
                            move || {
                                text(t!("monitor.alerts_recent_empty"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground)
                            },
                        ))
                        .children(recent_rows)
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_end()
                                .gap(px(8.0))
                                .child(button_secondary_state(
                                    t!("monitor.notify_button"),
                                    move || saving.get(),
                                    move || notify_state.open_notify_modal(),
                                ))
                                .child(button_secondary_state(
                                    t!("monitor.alerts_cancel"),
                                    move || saving.get(),
                                    move || cancel_state.close_alert_modal(),
                                ))
                                .child(button_primary_state(
                                    t!("monitor.alerts_save"),
                                    move || saving.get(),
                                    move || save_state.save_alerts(),
                                )),
                        ),
                ),
        )
}

fn notify_modal(state: MonitorState) -> impl IntoElement {
    let open_state = state.clone();
    let save_form_state = state.clone();
    let draft_test_state = state.clone();
    let reset_state = state.clone();
    let final_save_state = state.clone();
    let close_state = state.clone();
    let saving = state.notify_saving;
    let testing = state.notify_testing;
    let error = state.notify_error;
    let result = state.notify_test_result;
    let result_ok = state.notify_test_ok;
    let recovery = state.notify_recovery;
    let duration = state.notify_duration;
    let repeat = state.notify_repeat;
    let editing = state.notify_editing;
    let form_name = state.notify_form_name;
    let form_kind = state.notify_form_kind;
    let form_url = state.notify_form_url;
    let form_token = state.notify_form_token;
    let form_target = state.notify_form_target;
    let events = state.notify_events;
    let channels = state.notify_channels;

    let channel_rows_state = state.clone();

    let mut kind_row = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0));
    for kind in NOTIFY_KINDS {
        kind_row = kind_row.child(filter_chip(
            notify_kind_label(kind),
            move || form_kind.get() == kind,
            move || form_kind.set(kind.to_string()),
        ));
    }

    dialog()
        .on_cancel(move || open_state.close_notify_modal())
        .child(
            view()
                .w_full()
                .h_full()
                .items_center()
                .justify_center()
                .bg(move || theme().foreground.opacity(0.32))
                .child(
                    card()
                        .w(move || px(620.0_f32.min((window().width.0 - 32.0).max(260.0))))
                        .max_h(move || px((window().height.0 - 48.0).max(260.0)))
                        .child(
                            text(t!("monitor.notify_title"))
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(
                            scroll()
                                .w_full()
                                .min_w(px(0.0))
                                .max_h(move || px((window().height.0 - 210.0).max(180.0)))
                                .child(
                                    view()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex_col()
                                        .gap(px(10.0))
                                        .child(
                                            view()
                                                .w_full()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(10.0))
                                                .child(filter_chip(
                                                    t!("monitor.notify_recovery").to_string(),
                                                    move || recovery.get(),
                                                    move || recovery.set(!recovery.get()),
                                                ))
                                                .child(
                                                    text(move || {
                                                        if recovery.get() {
                                                            t!("monitor.notify_recovery_on")
                                                                .to_string()
                                                        } else {
                                                            t!("monitor.notify_recovery_off")
                                                                .to_string()
                                                        }
                                                    })
                                                    .text_size(px(12.0))
                                                    .text_color(move || theme().muted_foreground),
                                                ),
                                        )
                                        .child(
                                            view()
                                                .w_full()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_start()
                                                .gap(px(10.0))
                                                .child(view().flex_1().min_w(px(0.0)).child(
                                                    field_group(
                                                        t!("monitor.notify_duration").to_string(),
                                                        text_field(
                                                            "60".to_string(),
                                                            duration,
                                                            move |value| duration.set(value),
                                                        ),
                                                        None,
                                                    ),
                                                ))
                                                .child(view().flex_1().min_w(px(0.0)).child(
                                                    field_group(
                                                        t!("monitor.notify_repeat").to_string(),
                                                        text_field(
                                                            "1800".to_string(),
                                                            repeat,
                                                            move |value| repeat.set(value),
                                                        ),
                                                        None,
                                                    ),
                                                )),
                                        )
                                        .child(
                                            text(t!("monitor.notify_rules_hint"))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        )
                                        .child(
                                            text(t!("monitor.notify_channels_title"))
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().card_foreground),
                                        )
                                        .child(
                                            view()
                                                .w_full()
                                                .flex_col()
                                                .gap(px(6.0))
                                                .child(when(
                                                    move || channels.get().is_empty(),
                                                    move || {
                                                        text(t!("monitor.notify_channels_empty"))
                                                            .text_size(px(12.0))
                                                            .text_color(move || {
                                                                theme().muted_foreground
                                                            })
                                                    },
                                                ))
                                                .child(dynamic(move || {
                                                    let list = channels.get();
                                                    let mut col =
                                                        view().w_full().flex_col().gap(px(6.0));
                                                    for index in 0..list.len() {
                                                        col = col.child(channel_row(
                                                            channel_rows_state.clone(),
                                                            index,
                                                        ));
                                                    }
                                                    col
                                                })),
                                        )
                                        .child(
                                            view()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .flex_col()
                                                .gap(px(8.0))
                                                .px(px(12.0))
                                                .py(px(12.0))
                                                .rounded(px(10.0))
                                                .border_1()
                                                .border_color(move || theme().border)
                                                .child(
                                                    view()
                                                        .w_full()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .child(
                                                            text(t!("monitor.notify_form_title"))
                                                                .text_size(px(12.0))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(move || {
                                                                    theme().foreground
                                                                }),
                                                        )
                                                        .child(when(
                                                            move || editing.get() >= 0,
                                                            move || {
                                                                status_badge(
                                                                    t!("monitor.notify_editing")
                                                                        .to_string(),
                                                                    || Tone::Info,
                                                                )
                                                            },
                                                        )),
                                                )
                                                .child(field_group(
                                                    t!("monitor.notify_channel_name").to_string(),
                                                    text_field(
                                                        "Telegram 运维群".to_string(),
                                                        form_name,
                                                        move |value| form_name.set(value),
                                                    ),
                                                    None,
                                                ))
                                                .child(field_group(
                                                    t!("monitor.notify_channel_kind").to_string(),
                                                    kind_row,
                                                    None,
                                                ))
                                                .child(field_group(
                                                    t!("monitor.notify_channel_url").to_string(),
                                                    text_field(
                                                        "https://...".to_string(),
                                                        form_url,
                                                        move |value| form_url.set(value),
                                                    ),
                                                    Some(
                                                        t!("monitor.notify_channel_url_hint")
                                                            .to_string(),
                                                    ),
                                                ))
                                                .child(field_group(
                                                    t!("monitor.notify_channel_token").to_string(),
                                                    text_field(
                                                        "token / key".to_string(),
                                                        form_token,
                                                        move |value| form_token.set(value),
                                                    ),
                                                    None,
                                                ))
                                                .child(field_group(
                                                    t!("monitor.notify_channel_target").to_string(),
                                                    text_field(
                                                        "-100123456 / topic".to_string(),
                                                        form_target,
                                                        move |value| form_target.set(value),
                                                    ),
                                                    None,
                                                ))
                                                .child(
                                                    view()
                                                        .w_full()
                                                        .flex_row()
                                                        .flex_wrap()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .child(button_primary_state(
                                                            t!("monitor.notify_save_channel"),
                                                            move || saving.get(),
                                                            move || {
                                                                save_form_state
                                                                    .notify_save_channel()
                                                            },
                                                        ))
                                                        .child(button_secondary_state(
                                                            t!("monitor.notify_test_draft"),
                                                            move || testing.get(),
                                                            move || {
                                                                draft_test_state.notify_test_draft()
                                                            },
                                                        ))
                                                        .child(button_secondary_state(
                                                            t!("monitor.notify_reset_form"),
                                                            move || saving.get(),
                                                            move || reset_state.notify_reset_form(),
                                                        )),
                                                ),
                                        ),
                                ),
                        )
                        .child(when(
                            move || error.get().is_some(),
                            move || {
                                inline_alert(
                                    move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                                    || Tone::Danger,
                                )
                            },
                        ))
                        .child(when(
                            move || result.get().is_some(),
                            move || {
                                inline_alert(
                                    move || result.get().map(|e| e.to_string()).unwrap_or_default(),
                                    move || {
                                        if result_ok.get() {
                                            Tone::Success
                                        } else {
                                            Tone::Danger
                                        }
                                    },
                                )
                            },
                        ))
                        .child(
                            text(t!("monitor.notify_events_title"))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(when(
                            move || events.get().is_empty(),
                            move || {
                                text(t!("monitor.notify_events_empty"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground)
                            },
                        ))
                        .child(dynamic(move || {
                            let list = events.get();
                            let mut col = view().w_full().flex_col().gap(px(4.0));
                            for event in list.iter().take(8) {
                                col = col.child(event_row(event.clone()));
                            }
                            col
                        }))
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_end()
                                .gap(px(8.0))
                                .child(button_secondary_state(
                                    t!("monitor.notify_cancel"),
                                    move || saving.get(),
                                    move || close_state.close_notify_modal(),
                                ))
                                .child(button_primary_state(
                                    t!("monitor.notify_save"),
                                    move || saving.get(),
                                    move || final_save_state.notify_save(),
                                )),
                        ),
                ),
        )
}

const NOTIFY_KINDS: [&str; 9] = [
    "webhook",
    "telegram",
    "dingtalk",
    "feishu",
    "wecom",
    "ntfy",
    "gotify",
    "bark",
    "serverchan",
];

fn notify_kind_label(kind: &str) -> String {
    match kind {
        "webhook" => t!("monitor.notify_kind_webhook").to_string(),
        "telegram" => t!("monitor.notify_kind_telegram").to_string(),
        "dingtalk" => t!("monitor.notify_kind_dingtalk").to_string(),
        "feishu" => t!("monitor.notify_kind_feishu").to_string(),
        "wecom" => t!("monitor.notify_kind_wecom").to_string(),
        "ntfy" => t!("monitor.notify_kind_ntfy").to_string(),
        "gotify" => t!("monitor.notify_kind_gotify").to_string(),
        "bark" => t!("monitor.notify_kind_bark").to_string(),
        "serverchan" => t!("monitor.notify_kind_serverchan").to_string(),
        other => other.to_string(),
    }
}

fn next_channel_id(channels: &[NotifyChannel]) -> String {
    (1..=9999)
        .map(|n| format!("ch{n}"))
        .find(|id| !channels.iter().any(|channel| &channel.id == id))
        .unwrap_or_else(|| "ch9999".to_string())
}

fn parse_secs(raw: &str, max: u32) -> Option<u32> {
    let value: u32 = raw.trim().parse().ok()?;
    (value <= max).then_some(value)
}

fn notify_channel_issue(channel: &NotifyChannel) -> bool {
    let name = channel.name.trim();
    if name.is_empty() || name.chars().count() > 48 {
        return true;
    }
    let url = channel.url.trim();
    let http = |value: &str| {
        (value.starts_with("http://") || value.starts_with("https://")) && value.len() > 8
    };
    if !url.is_empty() && !http(url) {
        return true;
    }
    let token = channel.token.trim();
    let target = channel.target.trim();
    match channel.kind.as_str() {
        "webhook" | "dingtalk" | "feishu" | "wecom" => !http(url),
        "gotify" => !http(url) || token.is_empty(),
        "telegram" => token.is_empty() || target.is_empty(),
        "ntfy" => target.is_empty(),
        "bark" | "serverchan" => token.is_empty(),
        _ => true,
    }
}

fn notify_channel_json(channel: &NotifyChannel) -> serde_json::Value {
    json!({
        "id": channel.id,
        "name": channel.name,
        "kind": channel.kind,
        "enabled": channel.enabled,
        "url": channel.url,
        "token": channel.token,
        "target": channel.target,
    })
}

fn channel_row(state: MonitorState, index: usize) -> View {
    let channels = state.notify_channels;
    let saving = state.notify_saving;
    let testing = state.notify_testing;
    let toggle_state = state.clone();
    let edit_state = state.clone();
    let test_state = state.clone();
    let remove_state = state.clone();
    view()
        .w_full()
        .flex_col()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(move || {
                        channels
                            .get()
                            .get(index)
                            .map(|channel| {
                                format!("{} · {}", channel.name, notify_kind_label(&channel.kind))
                            })
                            .unwrap_or_default()
                    })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
                )
                .child(view().flex_1())
                .child(status_badge(
                    move || {
                        if channels
                            .get()
                            .get(index)
                            .map(|channel| channel.enabled)
                            .unwrap_or(false)
                        {
                            t!("monitor.notify_enabled").to_string()
                        } else {
                            t!("monitor.notify_disabled").to_string()
                        }
                    },
                    move || {
                        if channels
                            .get()
                            .get(index)
                            .map(|channel| channel.enabled)
                            .unwrap_or(false)
                        {
                            Tone::Success
                        } else {
                            Tone::Muted
                        }
                    },
                )),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(button_secondary_state(
                    t!("monitor.notify_toggle"),
                    move || saving.get(),
                    move || toggle_state.notify_toggle_channel(index),
                ))
                .child(button_secondary_state(
                    t!("monitor.notify_edit"),
                    move || saving.get(),
                    move || edit_state.notify_edit_channel(index),
                ))
                .child(button_secondary_state(
                    t!("monitor.notify_test"),
                    move || testing.get(),
                    move || test_state.notify_test_channel(index),
                ))
                .child(button_danger_outline(
                    t!("monitor.notify_remove"),
                    move || saving.get(),
                    move || remove_state.notify_remove_channel(index),
                )),
        )
}

fn event_row(event: NotifyEvent) -> impl IntoElement {
    let action = if event.event == "resolved" {
        t!("monitor.notify_event_resolved").to_string()
    } else {
        t!("monitor.notify_event_firing").to_string()
    };
    let line = t!(
        "monitor.notify_event_item",
        time = crate::pages::format_datetime_utc8(event.ts.max(0) as u64 * 1000),
        kind = alert_kind_label(&event.kind),
        event = action,
        value = format!("{:.1}", event.value),
        threshold = format!("{:.1}", event.threshold),
        sent = event.sent,
        failed = event.failed
    )
    .to_string();
    text(SharedString::from(line))
        .text_size(px(11.0))
        .line_height(px(16.0))
        .text_color(move || theme().muted_foreground)
}

pub fn monitor_page(state: MonitorState, wide: Memo<bool>) -> impl IntoElement {
    state.ensure_connected();
    state.ensure_history_started();
    let system = state.system;
    let latest = state.latest;
    let cpu_hist = state.cpu_hist;
    let mem_hist = state.mem_hist;
    let status = state.status;
    let connected = state.connected;
    let error = state.error;
    let alerts = state.alerts;
    let notice = state.alert_notice;
    let alert_open = state.alert_open;
    let notify_open = state.notify_open;
    let alert_state = state.clone();
    let notify_state = state.clone();
    let open_state = state.clone();
    let hist_state = state.clone();

    let content = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(14.0))
        .child(header_row(system, latest, status, connected))
        .child(when(
            move || error.get().is_some(),
            move || {
                inline_alert(
                    move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ))
        .child(alert_banner(alerts))
        .child(when(
            move || notice.get().is_some(),
            move || {
                inline_alert(
                    move || notice.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Success,
                )
            },
        ))
        .child(when(
            move || {
                latest
                    .get()
                    .map(|s| !s.degraded.is_empty())
                    .unwrap_or(false)
            },
            move || {
                inline_alert(
                    move || match latest.get() {
                        Some(s) => {
                            nsh_core::t!("monitor.degraded", detail = s.degraded.join("; "))
                        }
                        None => String::new(),
                    },
                    || Tone::Warning,
                )
            },
        ))
        .child(when(
            move || wide.get(),
            move || {
                view()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .gap(px(12.0))
                            .items_start()
                            .child(cpu_card(latest))
                            .child(memory_card(latest)),
                    )
                    .child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .gap(px(12.0))
                            .items_start()
                            .child(trend_card(latest, cpu_hist, "monitor.cpu_trend", true))
                            .child(trend_card(latest, mem_hist, "monitor.mem_trend", false)),
                    )
            },
        ))
        .child(when(
            move || !wide.get(),
            move || {
                view()
                    .flex_col()
                    .gap(px(12.0))
                    .child(cpu_card(latest))
                    .child(memory_card(latest))
                    .child(trend_card(latest, cpu_hist, "monitor.cpu_trend", true))
                    .child(trend_card(latest, mem_hist, "monitor.mem_trend", false))
            },
        ))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary_state(
                    t!("monitor.alerts_button"),
                    || false,
                    move || open_state.open_alert_modal(),
                )),
        )
        .child(history_section(hist_state))
        .child(disks_card(latest))
        .child(filesystems_card(latest))
        .child(networks_card(latest));

    view()
        .w_full()
        .min_w(px(0.0))
        .h_full()
        .flex_col()
        .child(scroll().flex_1().w_full().min_w(px(0.0)).child(content))
        .child(when(
            move || alert_open.get(),
            move || alerts_modal(alert_state.clone()),
        ))
        .child(when(
            move || notify_open.get(),
            move || notify_modal(notify_state.clone()),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(kind: &str) -> NotifyChannel {
        NotifyChannel {
            id: "ch1".into(),
            name: "ops".into(),
            kind: kind.into(),
            enabled: true,
            url: "https://example.com/hook".into(),
            token: "tok".into(),
            target: "123".into(),
        }
    }

    #[test]
    fn next_channel_id_skips_used_identifiers() {
        let mut channels = vec![channel("webhook")];
        assert_eq!(next_channel_id(&channels), "ch2");
        channels.push(NotifyChannel {
            id: "ch2".into(),
            ..channel("webhook")
        });
        assert_eq!(next_channel_id(&channels), "ch3");
        assert_eq!(next_channel_id(&[]), "ch1");
    }

    #[test]
    fn channel_validation_matches_backend_rules() {
        assert!(!notify_channel_issue(&channel("webhook")));
        let mut bad = channel("webhook");
        bad.url = "ftp://example.com".into();
        assert!(notify_channel_issue(&bad));
        let mut empty_name = channel("ntfy");
        empty_name.name = " ".into();
        assert!(notify_channel_issue(&empty_name));
        let mut telegram = channel("telegram");
        telegram.url = String::new();
        assert!(!notify_channel_issue(&telegram));
        telegram.target = String::new();
        assert!(notify_channel_issue(&telegram));
        let mut gotify = channel("gotify");
        gotify.url = String::new();
        assert!(notify_channel_issue(&gotify));
        let mut unknown = channel("unknown");
        assert!(notify_channel_issue(&unknown));
        unknown.kind = "serverchan".into();
        unknown.token = "SCT".into();
        unknown.url = String::new();
        assert!(!notify_channel_issue(&unknown));
    }

    #[test]
    fn rule_seconds_parse_with_bounds() {
        assert_eq!(parse_secs(" 60 ", 3600), Some(60));
        assert_eq!(parse_secs("0", 3600), Some(0));
        assert_eq!(parse_secs("3600", 3600), Some(3600));
        assert_eq!(parse_secs("3601", 3600), None);
        assert_eq!(parse_secs("-1", 3600), None);
        assert_eq!(parse_secs("1.5", 3600), None);
        assert_eq!(parse_secs("abc", 3600), None);
        assert_eq!(parse_secs("86400", 86_400), Some(86_400));
    }

    #[test]
    fn channel_json_roundtrips_backend_shape() {
        let channel = channel("telegram");
        let value = notify_channel_json(&channel);
        let parsed: NotifyChannel = serde_json::from_value(value).unwrap();
        assert_eq!(parsed, channel);
        let defaults: NotifyConfigData = serde_json::from_str("{}").unwrap();
        assert!(defaults.recovery);
        assert_eq!(defaults.duration_secs, 60);
        assert_eq!(defaults.repeat_secs, 1800);
    }
}
