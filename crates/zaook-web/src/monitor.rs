//! 阶段 3：系统概览与实时监控页面（纯 Rust NSH）。
//!
//! 数据来源：
//! - 连接建立时服务端主动下发 `snapshot`（含系统静态信息 + 最近采样历史），用于首屏与断线重同步；
//! - 之后每秒推送 `sample`；
//! - 断线后 3 秒自动重连。

use std::{cell::Cell, collections::BTreeMap, ops::Deref, rc::Rc};

use nsh_base::{
    SelectItem, button, number_input, select, switch, tab, table, table_body, table_cell,
    table_head, table_header, table_row, tabs, theme, toggle, toggle_group,
};
use nsh_core::prelude::*;
use serde::Deserialize;

use crate::icons::{Icon, ui_icon};
use crate::pages::feedback::{busy_label, copy_button, danger_confirm_button, with_text_tooltip};
use crate::ui::{
    ModalFrame, ModalTabsFrame, Tone, button_danger_outline, button_primary_state,
    button_secondary_state, card, field_group, inline_alert, modal_frame, modal_tabs_frame,
    password_field, status_badge, text_field, tone_fg,
};
use crate::ui_layout::{
    self, ModuleTab, action_group, empty_state, loading_state, module_tabs, page_shell,
};
use crate::website_ui::feedback::{data_row, head_row};
use serde_json::json;

pub(crate) mod charts;

#[cfg(target_arch = "wasm32")]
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

#[cfg(target_arch = "wasm32")]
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

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct HistoryConfigData {
    pub persist_interval_secs: u32,
    pub retention_days: u32,
}

impl Default for HistoryConfigData {
    fn default() -> Self {
        Self {
            persist_interval_secs: 5,
            retention_days: 1,
        }
    }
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
    pub quiet_enabled: bool,
    pub quiet_start: String,
    pub quiet_end: String,
    pub daily_limit: u32,
    pub channels: Vec<NotifyChannel>,
}

impl Default for NotifyConfigData {
    fn default() -> Self {
        Self {
            recovery: true,
            repeat_secs: 1800,
            duration_secs: 60,
            quiet_enabled: false,
            quiet_start: String::new(),
            quiet_end: String::new(),
            daily_limit: 0,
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

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AlertRuleItem {
    pub id: i64,
    pub name: String,
    pub metric: String,
    pub operator: String,
    pub threshold: f64,
    pub duration_sec: i64,
    pub level: String,
    pub enabled: bool,
    pub channels: Vec<i64>,
    pub last_triggered_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AlertRuleList {
    #[serde(default)]
    pub items: Vec<AlertRuleItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AlertChannelConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub from: String,
    pub to: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AlertChannelItem {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub config: AlertChannelConfig,
    pub has_password: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AlertChannelList {
    #[serde(default)]
    pub items: Vec<AlertChannelItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AlertEventItem {
    pub id: i64,
    pub rule_id: Option<i64>,
    pub rule_name: String,
    pub ts: i64,
    pub kind: String,
    pub event: String,
    pub metric: String,
    pub value: f64,
    pub threshold: f64,
    pub level: String,
    pub message: String,
    pub status: String,
    pub triggered_at: Option<i64>,
    pub resolved_at: Option<i64>,
    pub sent: i64,
    pub failed: i64,
    pub detail: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AlertEventList {
    #[serde(default)]
    pub items: Vec<AlertEventItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProcessSnapshotItem {
    pub ts: i64,
    pub pid: i64,
    pub name: String,
    pub cpu: f64,
    pub mem: f64,
    pub cmd: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct SnapshotGroup {
    pub ts: i64,
    pub procs: Vec<ProcessSnapshotItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SnapshotList {
    #[serde(default)]
    pub items: Vec<SnapshotGroup>,
}

#[cfg(target_arch = "wasm32")]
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

fn fmt_iops(v: Option<f64>) -> String {
    match v {
        Some(n) if n.is_finite() => format!("{n:.0}"),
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
    #[cfg(target_arch = "wasm32")]
    connecting: Cell<bool>,
    socket_generation: Cell<Option<u64>>,
    owner: Owner,
    history_owner: Cell<Option<Owner>>,
    pub history_range: Signal<SharedString>,
    pub history_preset: Signal<SharedString>,
    pub custom_from: Signal<String>,
    pub custom_to: Signal<String>,
    history_seq: Signal<u64>,
    pub history: Signal<Vec<HistoryPoint>>,
    pub history_visible: Signal<Vec<HistoryPoint>>,
    pub history_loading: Signal<bool>,
    pub history_error: Signal<Option<SharedString>>,
    pub history_config: Signal<HistoryConfigData>,
    pub history_cfg_open: Signal<bool>,
    pub history_cfg_saving: Signal<bool>,
    pub history_cfg_error: Signal<Option<SharedString>>,
    pub history_cfg_interval: Signal<String>,
    pub history_cfg_retention: Signal<String>,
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
    notify_loading: Signal<bool>,
    notify_loaded: Signal<bool>,
    notify_draft_notice: Signal<Option<SharedString>>,
    pub notify_error: Signal<Option<SharedString>>,
    pub notify_test_result: Signal<Option<SharedString>>,
    pub notify_test_ok: Signal<bool>,
    pub notify_channels: Signal<Vec<NotifyChannel>>,
    pub notify_events: Signal<Vec<NotifyEvent>>,
    pub notify_recovery: Signal<bool>,
    pub notify_duration: Signal<String>,
    pub notify_repeat: Signal<String>,
    pub notify_quiet_enabled: Signal<bool>,
    pub notify_quiet_start: Signal<String>,
    pub notify_quiet_end: Signal<String>,
    pub notify_daily_limit: Signal<String>,
    pub notify_editing: Signal<i32>,
    pub notify_form_name: Signal<String>,
    pub notify_form_kind: Signal<String>,
    pub notify_form_url: Signal<String>,
    pub notify_form_token: Signal<String>,
    pub notify_form_target: Signal<String>,
    pub tab: Signal<SharedString>,
    pub alert_center_tab: Signal<SharedString>,
    pub rules: Signal<Vec<AlertRuleItem>>,
    pub rules_loading: Signal<bool>,
    pub rules_error: Signal<Option<SharedString>>,
    pub rules_notice: Signal<Option<SharedString>>,
    pub rule_open: Signal<bool>,
    pub rule_saving: Signal<bool>,
    pub rule_editing: Signal<i64>,
    pub rule_form_name: Signal<String>,
    pub rule_form_metric: Signal<String>,
    pub rule_form_operator: Signal<String>,
    pub rule_form_threshold: Signal<String>,
    pub rule_form_duration: Signal<String>,
    pub rule_form_level: Signal<String>,
    pub rule_form_enabled: Signal<bool>,
    pub rule_form_channels: Signal<Vec<i64>>,
    pub rule_form_error: Signal<Option<SharedString>>,
    pub channels: Signal<Vec<AlertChannelItem>>,
    pub channels_loading: Signal<bool>,
    pub channels_error: Signal<Option<SharedString>>,
    pub channels_notice: Signal<Option<SharedString>>,
    pub channel_open: Signal<bool>,
    pub channel_saving: Signal<bool>,
    pub channel_testing: Signal<i64>,
    pub channel_editing: Signal<i64>,
    pub channel_form_name: Signal<String>,
    pub channel_form_kind: Signal<String>,
    pub channel_form_enabled: Signal<bool>,
    pub channel_form_has_password: Signal<bool>,
    pub channel_form_host: Signal<String>,
    pub channel_form_port: Signal<String>,
    pub channel_form_user: Signal<String>,
    pub channel_form_password: Signal<String>,
    pub channel_form_from: Signal<String>,
    pub channel_form_to: Signal<String>,
    pub channel_form_url: Signal<String>,
    pub channel_form_error: Signal<Option<SharedString>>,
    pub channel_test_result: Signal<Option<SharedString>>,
    pub channel_test_ok: Signal<bool>,
    pub events: Signal<Vec<AlertEventItem>>,
    pub events_loading: Signal<bool>,
    events_request: Signal<u64>,
    event_acknowledging: Signal<Option<i64>>,
    pub events_error: Signal<Option<SharedString>>,
    pub events_notice: Signal<Option<SharedString>>,
    pub events_status: Signal<SharedString>,
    pub events_level: Signal<SharedString>,
    pub events_metric: Signal<SharedString>,
    pub snapshots: Signal<Vec<SnapshotGroup>>,
    pub snapshots_loading: Signal<bool>,
    pub snapshots_error: Signal<Option<SharedString>>,
    pub delete_confirm: Signal<Option<DeleteTarget>>,
    delete_busy: Signal<bool>,
    delete_error: Signal<Option<SharedString>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteTarget {
    Rule(i64),
    Channel(i64),
    Event(i64),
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
            inner: Rc::new({
                let inner = Inner {
                    system: signal::<Option<SystemStatic>>(None),
                    latest: signal::<Option<Sample>>(None),
                    cpu_hist: signal::<Vec<f64>>(Vec::new()),
                    mem_hist: signal::<Vec<f64>>(Vec::new()),
                    status: signal::<SharedString>(SharedString::from(nsh_core::t!(
                        "monitor.ws_idle"
                    ))),
                    connected: signal::<bool>(false),
                    error: signal::<Option<SharedString>>(None),
                    #[cfg(target_arch = "wasm32")]
                    connecting: Cell::new(false),
                    socket_generation: Cell::new(None),
                    owner: Owner::current(),
                    history_owner: Cell::new(None),
                    history_range: signal::<SharedString>(SharedString::from("24h")),
                    history_preset: signal::<SharedString>(SharedString::from("today")),
                    custom_from: signal(String::new()),
                    custom_to: signal(String::new()),
                    history_seq: signal(0_u64),
                    history: signal::<Vec<HistoryPoint>>(Vec::new()),
                    history_visible: signal::<Vec<HistoryPoint>>(Vec::new()),
                    history_loading: signal::<bool>(false),
                    history_error: signal::<Option<SharedString>>(None),
                    history_config: signal::<HistoryConfigData>(HistoryConfigData::default()),
                    history_cfg_open: signal::<bool>(false),
                    history_cfg_saving: signal::<bool>(false),
                    history_cfg_error: signal::<Option<SharedString>>(None),
                    history_cfg_interval: signal::<String>("5".to_string()),
                    history_cfg_retention: signal::<String>("1".to_string()),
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
                    notify_loading: signal(false),
                    notify_loaded: signal(false),
                    notify_draft_notice: signal(None),
                    notify_error: signal::<Option<SharedString>>(None),
                    notify_test_result: signal::<Option<SharedString>>(None),
                    notify_test_ok: signal::<bool>(false),
                    notify_channels: signal::<Vec<NotifyChannel>>(Vec::new()),
                    notify_events: signal::<Vec<NotifyEvent>>(Vec::new()),
                    notify_recovery: signal::<bool>(true),
                    notify_duration: signal::<String>("60".to_string()),
                    notify_repeat: signal::<String>("1800".to_string()),
                    notify_quiet_enabled: signal::<bool>(false),
                    notify_quiet_start: signal::<String>("23:00".to_string()),
                    notify_quiet_end: signal::<String>("07:00".to_string()),
                    notify_daily_limit: signal::<String>("0".to_string()),
                    notify_editing: signal::<i32>(-1),
                    notify_form_name: signal::<String>(String::new()),
                    notify_form_kind: signal::<String>("webhook".to_string()),
                    notify_form_url: signal::<String>(String::new()),
                    notify_form_token: signal::<String>(String::new()),
                    notify_form_target: signal::<String>(String::new()),
                    tab: signal::<SharedString>(SharedString::from("live")),
                    alert_center_tab: signal::<SharedString>(SharedString::from("list")),
                    rules: signal::<Vec<AlertRuleItem>>(Vec::new()),
                    rules_loading: signal::<bool>(false),
                    rules_error: signal::<Option<SharedString>>(None),
                    rules_notice: signal::<Option<SharedString>>(None),
                    rule_open: signal::<bool>(false),
                    rule_saving: signal::<bool>(false),
                    rule_editing: signal::<i64>(0),
                    rule_form_name: signal::<String>(String::new()),
                    rule_form_metric: signal::<String>("cpu".to_string()),
                    rule_form_operator: signal::<String>("gt".to_string()),
                    rule_form_threshold: signal::<String>("90".to_string()),
                    rule_form_duration: signal::<String>("60".to_string()),
                    rule_form_level: signal::<String>("warning".to_string()),
                    rule_form_enabled: signal::<bool>(true),
                    rule_form_channels: signal::<Vec<i64>>(Vec::new()),
                    rule_form_error: signal::<Option<SharedString>>(None),
                    channels: signal::<Vec<AlertChannelItem>>(Vec::new()),
                    channels_loading: signal::<bool>(false),
                    channels_error: signal::<Option<SharedString>>(None),
                    channels_notice: signal::<Option<SharedString>>(None),
                    channel_open: signal::<bool>(false),
                    channel_saving: signal::<bool>(false),
                    channel_testing: signal::<i64>(0),
                    channel_editing: signal::<i64>(0),
                    channel_form_name: signal::<String>(String::new()),
                    channel_form_kind: signal::<String>("smtp".to_string()),
                    channel_form_enabled: signal::<bool>(true),
                    channel_form_has_password: signal::<bool>(false),
                    channel_form_host: signal::<String>(String::new()),
                    channel_form_port: signal::<String>("25".to_string()),
                    channel_form_user: signal::<String>(String::new()),
                    channel_form_password: signal::<String>(String::new()),
                    channel_form_from: signal::<String>(String::new()),
                    channel_form_to: signal::<String>(String::new()),
                    channel_form_url: signal::<String>(String::new()),
                    channel_form_error: signal::<Option<SharedString>>(None),
                    channel_test_result: signal::<Option<SharedString>>(None),
                    channel_test_ok: signal::<bool>(false),
                    events: signal::<Vec<AlertEventItem>>(Vec::new()),
                    events_loading: signal::<bool>(false),
                    events_request: signal(0),
                    event_acknowledging: signal(None),
                    events_error: signal::<Option<SharedString>>(None),
                    events_notice: signal::<Option<SharedString>>(None),
                    events_status: signal::<SharedString>(SharedString::from("all")),
                    events_level: signal::<SharedString>(SharedString::from("all")),
                    delete_confirm: signal::<Option<DeleteTarget>>(None),
                    delete_busy: signal(false),
                    delete_error: signal(None),
                    events_metric: signal::<SharedString>(SharedString::from("all")),
                    snapshots: signal::<Vec<SnapshotGroup>>(Vec::new()),
                    snapshots_loading: signal::<bool>(false),
                    snapshots_error: signal::<Option<SharedString>>(None),
                };
                crate::command_ui::bridge_plain(inner.alert_notice, Tone::Success);
                crate::command_ui::bridge_plain(inner.notify_draft_notice, Tone::Success);
                crate::command_ui::bridge_plain(inner.rules_notice, Tone::Success);
                crate::command_ui::bridge_plain(inner.channels_notice, Tone::Success);
                crate::command_ui::bridge_plain(inner.events_notice, Tone::Success);
                inner
            }),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn apply_snapshot(&self, snap: MetricsSnapshot) {
        self.system.set(Some(snap.system));
        let mut cpu_hist: Vec<_> = snap
            .samples
            .iter()
            .rev()
            .filter_map(|s| s.cpu.usage_pct)
            .take(HISTORY_POINTS)
            .collect();
        cpu_hist.reverse();
        let recent = &snap.samples[snap.samples.len().saturating_sub(HISTORY_POINTS)..];
        let mem_hist = recent.iter().map(mem_pct).collect();
        self.cpu_hist.set(cpu_hist);
        self.mem_hist.set(mem_hist);
        if let Some(last) = snap.samples.last() {
            self.latest.set(Some(last.clone()));
        }
        self.error.set(snap.last_error.map(SharedString::from));
    }

    #[cfg(target_arch = "wasm32")]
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

#[cfg(target_arch = "wasm32")]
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

/// 401 / 登出时立即关闭监控 WebSocket；无需持有 `MonitorState`。
pub(crate) fn stop_metrics_socket() {
    #[cfg(target_arch = "wasm32")]
    {
        METRICS_SOCKET.with(|slot| {
            if let Some(ws) = slot.borrow_mut().take() {
                let _ = ws.close();
            }
        });
    }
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
    /// 会话结束时断开监控 WebSocket 并阻止在途消息或重连继续写入状态。
    pub fn stop_session(&self) {
        self.socket_generation.set(None);
        #[cfg(target_arch = "wasm32")]
        {
            self.connecting.set(false);
            self.connected.set(false);
            self.status
                .set(SharedString::from(nsh_core::t!("monitor.ws_idle")));
            self.error.set(None);
            stop_metrics_socket();
        }
    }

    /// 进入监控页时确保当前会话的 WebSocket 已建立（幂等）。
    pub fn ensure_connected(&self) {
        let generation = crate::current_session_generation();
        if self.socket_generation.get() == Some(generation) {
            return;
        }
        self.socket_generation.set(Some(generation));
        #[cfg(target_arch = "wasm32")]
        {
            if self.connecting.get() {
                return;
            }
            self.connecting.set(true);
            self.open_socket(generation);
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn open_socket(&self, generation: u64) {
        if self.socket_generation.get() != Some(generation) || !crate::session_matches(generation) {
            return;
        }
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
                self.schedule_retry(generation);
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
                if state.socket_generation.get() != Some(generation)
                    || !crate::session_matches(generation)
                {
                    break;
                }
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
                        state.schedule_retry(generation);
                        break;
                    }
                }
            }
        });
    }

    #[cfg(target_arch = "wasm32")]
    fn schedule_retry(&self, generation: u64) {
        // 回调经 NSH `set_timeout` 在所属 Owner 的响应式上下文中执行；
        // 不能在原生 JS 定时器回调里直接写 Signal（会触发 no reactive runtime）。
        let st = self.clone();
        let owner = self.owner;
        owner.clone().run(move || {
            set_timeout(std::time::Duration::from_secs(3), move || {
                if st.socket_generation.get() == Some(generation)
                    && crate::session_matches(generation)
                {
                    st.open_socket(generation);
                }
            });
        });
    }

    fn next_history_seq(&self) -> u64 {
        let seq = self.history_seq.get_untracked().wrapping_add(1);
        self.history_seq.set(seq);
        seq
    }

    /// 仅当区间选择与会话代际未变时才提交历史结果，保留真实错误与空态区分。
    fn apply_history_result(&self, seq: u64, generation: u64, result: Result<HistoryData, String>) {
        if self.history_seq.get_untracked() != seq || !crate::session_matches(generation) {
            return;
        }
        match result {
            Ok(data) => {
                self.history.set(data.points);
                self.history_error.set(None);
            }
            Err(e) => {
                self.history.set(Vec::new());
                self.history_error.set(Some(SharedString::from(e)));
            }
        }
        self.history_loading.set(false);
    }

    fn refresh_history(&self) {
        let st = self.clone();
        let seq = st.next_history_seq();
        let generation = crate::current_session_generation();
        let range = st.history_range.get_untracked().to_string();
        st.history_loading.set(true);
        crate::spawn_root(self.owner, async move {
            let path = format!("/api/v1/system/metrics/history?range={range}");
            let result = crate::api_get_authed::<HistoryData>(&path).await;
            st.apply_history_result(seq, generation, result);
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

    fn start_history(&self) {
        if self.history_owner.get().is_some() {
            return;
        }
        self.history_owner.set(Some(Owner::current()));
        let state = self.clone();
        let visible = self.clone();
        effect(move || {
            let now = (nsh_core::time::unix_ms() / 1000.0) as i64;
            let points = visible_history(
                &visible.history.get(),
                visible.history_preset.get().as_ref(),
                &visible.custom_from.get(),
                &visible.custom_to.get(),
                now,
            );
            visible.history_visible.set(points);
        });
        cleanup(move || {
            state.history_owner.set(None);
            state.tab.set("live".into());
            state.alert_center_tab.set("list".into());
            state.alert_open.set(false);
            state.notify_open.set(false);
            state.history_cfg_open.set(false);
            state.rule_open.set(false);
            state.channel_open.set(false);
        });
        self.refresh_history_data();
        self.refresh_history_config(false);
        self.refresh_notify();
        self.refresh_rules();
        self.refresh_channels();
        self.refresh_events();
        self.refresh_snapshots();
        #[cfg(target_arch = "wasm32")]
        self.schedule_history_poll();
    }

    #[cfg(target_arch = "wasm32")]
    fn schedule_history_poll(&self) {
        let st = self.clone();
        let Some(owner) = self.history_owner.get() else {
            return;
        };
        owner.run(move || {
            set_timeout(std::time::Duration::from_secs(15), move || {
                st.refresh_history_data();
                st.refresh_notify();
                st.refresh_events();
                st.refresh_snapshots();
                st.schedule_history_poll();
            });
        });
    }

    /// 切换「昨天 / 今天 / 最近七天 / 自定义」并映射到后端已有的范围查询。
    pub fn set_history_preset(&self, preset: &'static str) {
        if self.history_owner.get().is_none() {
            return;
        }
        let range = history_query_range(
            preset,
            &self.custom_from.get_untracked(),
            &self.custom_to.get_untracked(),
        );
        self.history_preset.set(SharedString::from(preset));
        self.history_range.set(SharedString::from(range));
        self.refresh_history();
    }

    /// 自定义起止时间变化时重新查询并刷新报表。
    pub fn apply_custom_history(&self) {
        if self.history_owner.get().is_none() {
            return;
        }
        let range = history_query_range(
            "custom",
            &self.custom_from.get_untracked(),
            &self.custom_to.get_untracked(),
        );
        self.history_preset.set(SharedString::from("custom"));
        self.history_range.set(SharedString::from(range));
        self.refresh_history();
    }

    fn refresh_history_config(&self, apply_draft: bool) {
        if self.history_owner.get().is_none() {
            return;
        }
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            if let Ok(cfg) =
                crate::api_get_authed::<HistoryConfigData>("/api/v1/system/metrics/config").await
            {
                st.history_config.set(cfg.clone());
                if apply_draft && !st.history_cfg_saving.get_untracked() {
                    st.history_cfg_interval
                        .set(cfg.persist_interval_secs.to_string());
                    st.history_cfg_retention.set(cfg.retention_days.to_string());
                }
            }
        });
    }

    pub fn open_history_cfg_modal(&self) {
        if self.history_owner.get().is_none() {
            return;
        }
        let cfg = self.history_config.get_untracked();
        self.history_cfg_interval
            .set(cfg.persist_interval_secs.to_string());
        self.history_cfg_retention
            .set(cfg.retention_days.to_string());
        self.history_cfg_error.set(None);
        self.history_cfg_open.set(true);
        self.refresh_history_config(true);
    }

    pub fn close_history_cfg_modal(&self) {
        if self.history_cfg_saving.get_untracked() {
            return;
        }
        self.history_cfg_open.set(false);
        self.history_cfg_error.set(None);
    }

    pub fn save_history_config(&self) {
        if self.history_cfg_saving.get_untracked() {
            return;
        }
        let interval = parse_u32_range(&self.history_cfg_interval.get_untracked(), 5, 300);
        let retention = parse_u32_range(&self.history_cfg_retention.get_untracked(), 1, 30);
        let (Some(persist_interval_secs), Some(retention_days)) = (interval, retention) else {
            self.history_cfg_error.set(Some(SharedString::from(
                t!("monitor.history_cfg_invalid").to_string(),
            )));
            return;
        };
        self.history_cfg_saving.set(true);
        self.history_cfg_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({
                "persist_interval_secs": persist_interval_secs,
                "retention_days": retention_days,
            });
            match crate::api_put_authed::<HistoryConfigData>("/api/v1/system/metrics/config", &body)
                .await
            {
                Ok(cfg) => {
                    st.history_config.set(cfg.clone());
                    st.history_cfg_interval
                        .set(cfg.persist_interval_secs.to_string());
                    st.history_cfg_retention.set(cfg.retention_days.to_string());
                    st.history_cfg_open.set(false);
                    st.alert_notice.set(Some(SharedString::from(
                        t!("monitor.history_cfg_saved").to_string(),
                    )));
                }
                Err(e) => st.history_cfg_error.set(Some(SharedString::from(e))),
            }
            st.history_cfg_saving.set(false);
        });
    }

    pub fn open_alert_modal(&self) {
        if self.history_owner.get().is_none() {
            return;
        }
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
        self.alert_notice.set(None);
        self.notify_loaded.set(false);
        self.notify_draft_notice.set(None);
        self.notify_channels.set(Vec::new());
        self.notify_events.set(Vec::new());
        self.notify_recovery.set(true);
        self.notify_duration.set("60".to_string());
        self.notify_repeat.set("1800".to_string());
        self.notify_quiet_enabled.set(false);
        self.notify_quiet_start.set("23:00".to_string());
        self.notify_quiet_end.set("07:00".to_string());
        self.notify_daily_limit.set("0".to_string());
        self.notify_error.set(None);
        self.notify_test_result.set(None);
        self.notify_reset_form();
        self.notify_open.set(true);
        self.refresh_notify();
    }

    pub fn close_notify_modal(&self) {
        if self.notify_saving.get_untracked() || self.notify_testing.get_untracked() {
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

    fn refresh_notify(&self) {
        if self.notify_loading.get_untracked() {
            return;
        }
        self.notify_loading.set(true);
        self.notify_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<NotifyData>("/api/v1/system/metrics/alerts/notify").await
            {
                Ok(data) => {
                    st.notify_events.set(data.events);
                    st.notify_channels.set(data.config.channels);
                    st.notify_recovery.set(data.config.recovery);
                    st.notify_duration
                        .set(data.config.duration_secs.to_string());
                    st.notify_repeat.set(data.config.repeat_secs.to_string());
                    st.notify_quiet_enabled.set(data.config.quiet_enabled);
                    st.notify_quiet_start
                        .set(if data.config.quiet_start.is_empty() {
                            "23:00".to_string()
                        } else {
                            data.config.quiet_start
                        });
                    st.notify_quiet_end
                        .set(if data.config.quiet_end.is_empty() {
                            "07:00".to_string()
                        } else {
                            data.config.quiet_end
                        });
                    st.notify_daily_limit
                        .set(data.config.daily_limit.to_string());
                    st.notify_loaded.set(true);
                }
                Err(error) => st.notify_error.set(Some(error.into())),
            }
            st.notify_loading.set(false);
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
        self.notify_draft_notice
            .set(Some(t!("core5_monitor_channel_draft").into()));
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
        self.notify_draft_notice
            .set(Some(t!("core5_monitor_channel_removal_draft").into()));
    }

    pub fn notify_save(&self) {
        if self.notify_saving.get_untracked()
            || self.notify_testing.get_untracked()
            || !self.notify_loaded.get_untracked()
        {
            return;
        }
        let duration = parse_secs(&self.notify_duration.get_untracked(), 3600);
        let repeat = parse_secs(&self.notify_repeat.get_untracked(), 86_400);
        let daily_limit = parse_secs(&self.notify_daily_limit.get_untracked(), 10_000);
        let quiet_enabled = self.notify_quiet_enabled.get_untracked();
        let quiet_start = self.notify_quiet_start.get_untracked().trim().to_string();
        let quiet_end = self.notify_quiet_end.get_untracked().trim().to_string();
        let quiet_valid = if quiet_enabled {
            matches!(
                (parse_hhmm(&quiet_start), parse_hhmm(&quiet_end)),
                (Some(s), Some(e)) if s != e
            )
        } else {
            (quiet_start.is_empty() || parse_hhmm(&quiet_start).is_some())
                && (quiet_end.is_empty() || parse_hhmm(&quiet_end).is_some())
        };
        let (Some(duration_secs), Some(repeat_secs), Some(daily_limit)) =
            (duration, repeat, daily_limit)
        else {
            self.notify_error.set(Some(SharedString::from(
                t!("monitor.notify_invalid_rule").to_string(),
            )));
            return;
        };
        if !quiet_valid {
            self.notify_error.set(Some(SharedString::from(
                t!("monitor.notify_invalid_rule").to_string(),
            )));
            return;
        }
        let config = NotifyConfigData {
            recovery: self.notify_recovery.get_untracked(),
            repeat_secs,
            duration_secs,
            quiet_enabled,
            quiet_start,
            quiet_end,
            daily_limit,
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
                "quiet_enabled": config.quiet_enabled,
                "quiet_start": config.quiet_start,
                "quiet_end": config.quiet_end,
                "daily_limit": config.daily_limit,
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
                    st.notify_quiet_enabled.set(data.config.quiet_enabled);
                    st.notify_quiet_start.set(data.config.quiet_start);
                    st.notify_quiet_end.set(data.config.quiet_end);
                    st.notify_daily_limit
                        .set(data.config.daily_limit.to_string());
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

    // -----------------------------------------------------------------------
    // 告警中心：规则 / 渠道 / 记录 / 进程快照
    // -----------------------------------------------------------------------

    pub fn set_tab(&self, tab: &'static str) {
        if self.tab.get_untracked().as_ref() == tab {
            return;
        }
        self.tab.set(SharedString::from(tab));
        match tab {
            "history" => {
                self.refresh_history_data();
                self.refresh_events();
                self.refresh_snapshots();
            }
            "daily" | "alerts" => {
                self.refresh_history_data();
                self.refresh_events();
            }
            _ => self.refresh_snapshots(),
        }
    }

    pub fn set_alert_center_tab(&self, tab: &'static str) {
        if self.alert_center_tab.get_untracked().as_ref() == tab {
            return;
        }
        self.alert_center_tab.set(SharedString::from(tab));
        match tab {
            "settings" => {
                self.refresh_rules();
                self.refresh_channels();
                self.refresh_notify();
            }
            "logs" => {
                self.refresh_events();
                self.refresh_notify();
            }
            _ => {
                self.refresh_events();
                self.refresh_alerts();
                self.refresh_rules();
            }
        }
    }

    fn refresh_rules(&self) {
        if self.history_owner.get().is_none() {
            return;
        }
        let st = self.clone();
        st.rules_loading.set(true);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<AlertRuleList>("/api/v1/alerts/rules").await {
                Ok(data) => {
                    st.rules.set(data.items);
                    st.rules_error.set(None);
                }
                Err(e) => st.rules_error.set(Some(SharedString::from(e))),
            }
            st.rules_loading.set(false);
        });
    }

    fn refresh_channels(&self) {
        if self.history_owner.get().is_none() {
            return;
        }
        let st = self.clone();
        st.channels_loading.set(true);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<AlertChannelList>("/api/v1/alerts/channels").await {
                Ok(data) => {
                    st.channels.set(data.items);
                    st.channels_error.set(None);
                }
                Err(e) => st.channels_error.set(Some(SharedString::from(e))),
            }
            st.channels_loading.set(false);
        });
    }

    pub fn refresh_events(&self) {
        if self.history_owner.get().is_none() {
            return;
        }
        let st = self.clone();
        st.events_loading.set(true);
        let request = st.events_request.get_untracked().wrapping_add(1);
        st.events_request.set(request);
        let status = st.events_status.get_untracked().to_string();
        let level = st.events_level.get_untracked().to_string();
        let metric = st.events_metric.get_untracked().to_string();
        crate::spawn_root(self.owner, async move {
            let mut path = String::from("/api/v1/alerts/events?limit=200");
            if status != "all" {
                path.push_str("&status=");
                path.push_str(&status);
            }
            if level != "all" {
                path.push_str("&level=");
                path.push_str(&level);
            }
            if metric != "all" {
                path.push_str("&metric=");
                path.push_str(&metric);
            }
            let result = crate::api_get_authed::<AlertEventList>(&path).await;
            if st.events_request.get_untracked() != request {
                return;
            }
            match result {
                Ok(data) => {
                    st.events.set(data.items);
                    st.events_error.set(None);
                }
                Err(e) => st.events_error.set(Some(SharedString::from(e))),
            }
            st.events_loading.set(false);
        });
    }

    pub fn refresh_snapshots(&self) {
        if self.history_owner.get().is_none() {
            return;
        }
        let st = self.clone();
        st.snapshots_loading.set(true);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<SnapshotList>("/api/v1/alerts/snapshots?limit=12").await {
                Ok(data) => {
                    st.snapshots.set(data.items);
                    st.snapshots_error.set(None);
                }
                Err(e) => st.snapshots_error.set(Some(SharedString::from(e))),
            }
            st.snapshots_loading.set(false);
        });
    }

    pub fn open_rule_modal(&self, rule: Option<AlertRuleItem>) {
        match rule {
            Some(rule) => {
                self.rule_editing.set(rule.id);
                self.rule_form_name.set(rule.name);
                self.rule_form_metric.set(rule.metric);
                self.rule_form_operator.set(rule.operator);
                self.rule_form_threshold.set(trim_number(rule.threshold));
                self.rule_form_duration.set(rule.duration_sec.to_string());
                self.rule_form_level.set(rule.level);
                self.rule_form_enabled.set(rule.enabled);
                self.rule_form_channels.set(rule.channels);
            }
            None => {
                self.rule_editing.set(0);
                self.rule_form_name.set(String::new());
                self.rule_form_metric.set("cpu".to_string());
                self.rule_form_operator.set("gt".to_string());
                self.rule_form_threshold.set("90".to_string());
                self.rule_form_duration.set("60".to_string());
                self.rule_form_level.set("warning".to_string());
                self.rule_form_enabled.set(true);
                self.rule_form_channels.set(Vec::new());
            }
        }
        self.rule_form_error.set(None);
        self.rule_open.set(true);
        self.refresh_channels();
    }

    pub fn close_rule_modal(&self) {
        if self.rule_saving.get_untracked() {
            return;
        }
        self.rule_open.set(false);
    }

    pub fn rule_toggle_channel(&self, id: i64) {
        self.rule_form_channels.update(|list| {
            if let Some(pos) = list.iter().position(|value| *value == id) {
                list.remove(pos);
            } else {
                list.push(id);
            }
        });
    }

    pub fn save_rule(&self) {
        if self.rule_saving.get_untracked() {
            return;
        }
        let name = self.rule_form_name.get_untracked().trim().to_string();
        if name.is_empty() {
            self.rule_form_error.set(Some(SharedString::from(
                t!("monitor.rules_name_required").to_string(),
            )));
            return;
        }
        let metric = self.rule_form_metric.get_untracked();
        let Ok(threshold) = self
            .rule_form_threshold
            .get_untracked()
            .trim()
            .parse::<f64>()
        else {
            self.rule_form_error.set(Some(SharedString::from(
                t!("monitor.rules_invalid_threshold").to_string(),
            )));
            return;
        };
        let percent_metric = matches!(metric.as_str(), "cpu" | "mem" | "disk" | "process");
        if !threshold.is_finite()
            || (percent_metric && !(0.0..=100.0).contains(&threshold))
            || (!percent_metric && threshold < 0.0)
        {
            self.rule_form_error.set(Some(SharedString::from(
                t!("monitor.rules_invalid_threshold").to_string(),
            )));
            return;
        }
        let Ok(duration_sec) = self
            .rule_form_duration
            .get_untracked()
            .trim()
            .parse::<i64>()
        else {
            self.rule_form_error.set(Some(SharedString::from(
                t!("monitor.rules_invalid_duration").to_string(),
            )));
            return;
        };
        if !(0..=86_400).contains(&duration_sec) {
            self.rule_form_error.set(Some(SharedString::from(
                t!("monitor.rules_invalid_duration").to_string(),
            )));
            return;
        }
        let editing = self.rule_editing.get_untracked();
        let body = json!({
            "name": name,
            "metric": metric,
            "operator": self.rule_form_operator.get_untracked(),
            "threshold": threshold,
            "duration_sec": duration_sec,
            "level": self.rule_form_level.get_untracked(),
            "enabled": self.rule_form_enabled.get_untracked(),
            "channels": self.rule_form_channels.get_untracked(),
        });
        self.rule_saving.set(true);
        self.rule_form_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let result = if editing > 0 {
                crate::api_put_authed::<AlertRuleItem>(
                    &format!("/api/v1/alerts/rules/{editing}"),
                    &body,
                )
                .await
                .map(|_| ())
            } else {
                crate::api_post_authed::<AlertRuleItem>("/api/v1/alerts/rules", &body)
                    .await
                    .map(|_| ())
            };
            match result {
                Ok(()) => {
                    st.rule_open.set(false);
                    st.rules_notice.set(Some(SharedString::from(
                        t!("monitor.rules_saved").to_string(),
                    )));
                    st.refresh_rules();
                }
                Err(e) => st.rule_form_error.set(Some(SharedString::from(e))),
            }
            st.rule_saving.set(false);
        });
    }

    pub fn toggle_rule(&self, id: i64) {
        if self.rule_saving.get_untracked() || self.rules_loading.get_untracked() {
            return;
        }
        let Some(rule) = self
            .rules
            .get_untracked()
            .iter()
            .find(|rule| rule.id == id)
            .cloned()
        else {
            return;
        };
        self.rule_saving.set(true);
        self.rules_notice.set(None);
        self.rules_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({
                "name": rule.name,
                "metric": rule.metric,
                "operator": rule.operator,
                "threshold": rule.threshold,
                "duration_sec": rule.duration_sec,
                "level": rule.level,
                "enabled": !rule.enabled,
                "channels": rule.channels,
            });
            match crate::api_put_authed::<AlertRuleItem>(
                &format!("/api/v1/alerts/rules/{id}"),
                &body,
            )
            .await
            {
                Ok(_) => {
                    st.rules_notice.set(Some(SharedString::from(
                        t!("monitor.rules_saved").to_string(),
                    )));
                    st.refresh_rules();
                }
                Err(e) => st.rules_error.set(Some(SharedString::from(e))),
            }
            st.rule_saving.set(false);
        });
    }

    pub fn delete_rule(&self, id: i64) {
        self.prepare_delete(DeleteTarget::Rule(id));
    }

    fn prepare_delete(&self, target: DeleteTarget) {
        if !self.delete_busy.get_untracked() {
            self.delete_error.set(None);
            self.delete_confirm.set(Some(target));
        }
    }

    pub fn execute_delete(&self) {
        if self.delete_busy.get_untracked() {
            return;
        }
        let Some(target) = self.delete_confirm.get_untracked() else {
            return;
        };
        self.delete_busy.set(true);
        self.delete_error.set(None);
        let st = self.clone();
        let path = match target {
            DeleteTarget::Rule(id) => format!("/api/v1/alerts/rules/{id}"),
            DeleteTarget::Channel(id) => format!("/api/v1/alerts/channels/{id}"),
            DeleteTarget::Event(id) => format!("/api/v1/alerts/events/{id}"),
        };
        crate::spawn_root(self.owner, async move {
            let result = crate::api_delete_ok_authed(&path).await;
            st.delete_busy.set(false);
            match result {
                Ok(()) => {
                    st.delete_confirm.set(None);
                    match target {
                        DeleteTarget::Rule(_) => {
                            st.rules_notice.set(Some(SharedString::from(
                                t!("monitor.rules_deleted").to_string(),
                            )));
                            st.refresh_rules();
                        }
                        DeleteTarget::Channel(_) => {
                            st.channels_notice.set(Some(SharedString::from(
                                t!("monitor.channels_deleted").to_string(),
                            )));
                            st.refresh_channels();
                            st.refresh_rules();
                        }
                        DeleteTarget::Event(_) => {
                            st.events_notice.set(Some(SharedString::from(
                                t!("monitor.events_deleted").to_string(),
                            )));
                            st.refresh_events();
                        }
                    }
                }
                Err(e) => st.delete_error.set(Some(e.into())),
            }
        });
    }

    pub fn open_channel_modal(&self, channel: Option<AlertChannelItem>) {
        match channel {
            Some(channel) => {
                self.channel_editing.set(channel.id);
                self.channel_form_name.set(channel.name);
                self.channel_form_kind.set(channel.kind);
                self.channel_form_enabled.set(channel.enabled);
                self.channel_form_has_password.set(channel.has_password);
                self.channel_form_host.set(channel.config.host);
                self.channel_form_port.set(if channel.config.port == 0 {
                    "25".to_string()
                } else {
                    channel.config.port.to_string()
                });
                self.channel_form_user.set(channel.config.user);
                self.channel_form_password.set(String::new());
                self.channel_form_from.set(channel.config.from);
                self.channel_form_to.set(channel.config.to);
                self.channel_form_url.set(channel.config.url);
            }
            None => {
                self.channel_editing.set(0);
                self.channel_form_name.set(String::new());
                self.channel_form_kind.set("smtp".to_string());
                self.channel_form_enabled.set(true);
                self.channel_form_has_password.set(false);
                self.channel_form_host.set(String::new());
                self.channel_form_port.set("25".to_string());
                self.channel_form_user.set(String::new());
                self.channel_form_password.set(String::new());
                self.channel_form_from.set(String::new());
                self.channel_form_to.set(String::new());
                self.channel_form_url.set(String::new());
            }
        }
        self.channel_form_error.set(None);
        self.channel_test_result.set(None);
        self.channel_open.set(true);
    }

    pub fn close_channel_modal(&self) {
        if self.channel_saving.get_untracked() {
            return;
        }
        self.channel_open.set(false);
    }

    pub fn save_channel(&self) {
        if self.channel_saving.get_untracked() {
            return;
        }
        let name = self.channel_form_name.get_untracked().trim().to_string();
        if name.is_empty() {
            self.channel_form_error.set(Some(SharedString::from(
                t!("monitor.channels_invalid_name").to_string(),
            )));
            return;
        }
        let kind = self.channel_form_kind.get_untracked();
        let config = match kind.as_str() {
            "smtp" => {
                let host = self.channel_form_host.get_untracked().trim().to_string();
                let port = self
                    .channel_form_port
                    .get_untracked()
                    .trim()
                    .parse::<u16>()
                    .unwrap_or(0);
                let from = self.channel_form_from.get_untracked().trim().to_string();
                let to = self.channel_form_to.get_untracked().trim().to_string();
                if host.is_empty() || port == 0 || !from.contains('@') || !to.contains('@') {
                    self.channel_form_error.set(Some(SharedString::from(
                        t!("monitor.channels_invalid_smtp").to_string(),
                    )));
                    return;
                }
                json!({
                    "host": host,
                    "port": port,
                    "user": self.channel_form_user.get_untracked().trim(),
                    "pass": self.channel_form_password.get_untracked().trim(),
                    "from": from,
                    "to": to,
                })
            }
            "webhook" => {
                let url = self.channel_form_url.get_untracked().trim().to_string();
                if !(url.starts_with("http://") || url.starts_with("https://")) || url.len() <= 8 {
                    self.channel_form_error.set(Some(SharedString::from(
                        t!("monitor.channels_invalid_webhook").to_string(),
                    )));
                    return;
                }
                json!({ "url": url })
            }
            _ => json!({}),
        };
        let editing = self.channel_editing.get_untracked();
        let body = json!({
            "name": name,
            "kind": kind,
            "enabled": self.channel_form_enabled.get_untracked(),
            "config": config,
        });
        self.channel_saving.set(true);
        self.channel_form_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let result = if editing > 0 {
                crate::api_put_authed::<AlertChannelItem>(
                    &format!("/api/v1/alerts/channels/{editing}"),
                    &body,
                )
                .await
                .map(|_| ())
            } else {
                crate::api_post_authed::<AlertChannelItem>("/api/v1/alerts/channels", &body)
                    .await
                    .map(|_| ())
            };
            match result {
                Ok(()) => {
                    st.channel_open.set(false);
                    st.channels_notice.set(Some(SharedString::from(
                        t!("monitor.channels_saved").to_string(),
                    )));
                    st.refresh_channels();
                    st.refresh_rules();
                }
                Err(e) => st.channel_form_error.set(Some(SharedString::from(e))),
            }
            st.channel_saving.set(false);
        });
    }

    pub fn toggle_channel(&self, id: i64) {
        if self.channel_saving.get_untracked()
            || self.channels_loading.get_untracked()
            || self.channel_testing.get_untracked() != 0
        {
            return;
        }
        let Some(channel) = self
            .channels
            .get_untracked()
            .iter()
            .find(|channel| channel.id == id)
            .cloned()
        else {
            return;
        };
        let config = match channel.kind.as_str() {
            "smtp" => json!({
                "host": channel.config.host,
                "port": channel.config.port,
                "user": channel.config.user,
                "pass": "",
                "from": channel.config.from,
                "to": channel.config.to,
            }),
            "webhook" => json!({ "url": channel.config.url }),
            _ => json!({}),
        };
        self.channel_saving.set(true);
        self.channels_notice.set(None);
        self.channels_error.set(None);
        self.channel_test_result.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({
                "name": channel.name,
                "kind": channel.kind,
                "enabled": !channel.enabled,
                "config": config,
            });
            match crate::api_put_authed::<AlertChannelItem>(
                &format!("/api/v1/alerts/channels/{id}"),
                &body,
            )
            .await
            {
                Ok(_) => {
                    st.channels_notice.set(Some(SharedString::from(
                        t!("monitor.channels_saved").to_string(),
                    )));
                    st.refresh_channels();
                }
                Err(e) => st.channels_error.set(Some(SharedString::from(e))),
            }
            st.channel_saving.set(false);
        });
    }

    pub fn delete_channel(&self, id: i64) {
        self.prepare_delete(DeleteTarget::Channel(id));
    }

    pub fn test_channel(&self, id: i64) {
        if self.channel_testing.get_untracked() != 0 || self.channel_saving.get_untracked() {
            return;
        }
        self.channel_testing.set(id);
        self.channel_test_result.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            match crate::api_post_authed::<NotifyTestResult>(
                &format!("/api/v1/alerts/channels/{id}/test"),
                &json!({}),
            )
            .await
            {
                Ok(result) => {
                    st.channel_test_ok.set(result.ok);
                    if result.ok {
                        st.channel_test_result.set(Some(SharedString::from(
                            t!("monitor.channels_test_ok").to_string(),
                        )));
                    } else {
                        let detail = result.error.unwrap_or_default();
                        st.channel_test_result.set(Some(SharedString::from(format!(
                            "{}: {detail}",
                            t!("monitor.channels_test_failed")
                        ))));
                    }
                }
                Err(e) => {
                    st.channel_test_ok.set(false);
                    st.channel_test_result.set(Some(SharedString::from(e)));
                }
            }
            st.channel_testing.set(0);
        });
    }

    pub fn set_events_status(&self, value: &'static str) {
        if self.events_status.get_untracked().as_ref() == value {
            return;
        }
        self.events_status.set(SharedString::from(value));
        self.refresh_events();
    }

    pub fn set_events_level(&self, value: &'static str) {
        if self.events_level.get_untracked().as_ref() == value {
            return;
        }
        self.events_level.set(SharedString::from(value));
        self.refresh_events();
    }

    pub fn set_events_metric(&self, value: &'static str) {
        if self.events_metric.get_untracked().as_ref() == value {
            return;
        }
        self.events_metric.set(SharedString::from(value));
        self.refresh_events();
    }

    pub fn ack_event(&self, id: i64) {
        if self.event_acknowledging.get_untracked().is_some() || self.events_loading.get_untracked()
        {
            return;
        }
        self.event_acknowledging.set(Some(id));
        self.events_notice.set(None);
        self.events_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            match crate::api_post_ok_authed(&format!("/api/v1/alerts/events/{id}/ack"), &json!({}))
                .await
            {
                Ok(()) => {
                    st.events_notice.set(Some(SharedString::from(
                        t!("monitor.events_acked").to_string(),
                    )));
                    st.refresh_events();
                }
                Err(e) => st.events_error.set(Some(SharedString::from(e))),
            }
            st.event_acknowledging.set(None);
        });
    }

    pub fn delete_event(&self, id: i64) {
        self.prepare_delete(DeleteTarget::Event(id));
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

fn ws_status_tone(connected: bool, status: &str) -> Tone {
    if connected {
        return Tone::Success;
    }
    let connecting = t!("monitor.ws_connecting");
    if status == connecting.as_str() {
        return Tone::Warning;
    }
    let idle = t!("monitor.ws_idle");
    if status == idle.as_str() {
        return Tone::Muted;
    }
    Tone::Danger
}

fn header_row(
    system: Signal<Option<SystemStatic>>,
    latest: Signal<Option<Sample>>,
    status: Signal<SharedString>,
    connected: Signal<bool>,
) -> View {
    let system_label = move || {
        system.with(|current| match current {
            Some(s) => t!(
                "core6_monitor_system",
                host = s.hostname,
                os = s.os_name,
                kernel = s.kernel_version,
                cpu = s.cpu_model,
                cores = s.logical_cores
            ),
            None => t!("monitor.connecting_first"),
        })
    };
    view().child(ui_layout::toolbar(
        with_text_tooltip(ui_layout::td_muted(system_label), system_label)
            .flex_1()
            .min_w(px(160.0)),
        ui_layout::action_group()
            .child(status_badge(status, move || {
                status.with(|value| ws_status_tone(connected.get(), value.as_ref()))
            }))
            .child(ui_layout::td_muted(move || {
                latest.with(|sample| match sample {
                    Some(s) => t!("monitor.updated_at", time = fmt_clock(s.timestamp_ms)),
                    None => t!("monitor.updated_pending"),
                })
            })),
    ))
}

const MAX_CORE_CELLS: usize = 64;

fn cpu_card(latest: Signal<Option<Sample>>) -> View {
    let core_indexes: Signal<Vec<usize>> = signal(Vec::new());
    let sync_indexes = core_indexes;
    let source = latest;
    effect(move || {
        let len = source
            .get()
            .map(|s| s.cpu.per_core_pct.len().min(MAX_CORE_CELLS))
            .unwrap_or(0);
        if sync_indexes.with(|v| v.len()) != len {
            sync_indexes.set((0..len).collect());
        }
    });

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("monitor.cpu_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(status_badge(
                    move || {
                        let count = latest
                            .get()
                            .map(|s| s.cpu.logical_cores.max(s.cpu.per_core_pct.len()))
                            .unwrap_or(0);
                        nsh_core::t!("monitor.cpu_cores_badge", count = count).to_string()
                    },
                    move || match latest.get().and_then(|s| s.cpu.usage_pct) {
                        Some(v) if v >= 90.0 => Tone::Danger,
                        Some(v) if v >= 75.0 => Tone::Warning,
                        Some(_) => Tone::Success,
                        None => Tone::Muted,
                    },
                )),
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
            .text_color(move || {
                latest
                    .get()
                    .and_then(|s| s.cpu.usage_pct)
                    .map(|pct| tone_fg(usage_tone(pct)))
                    .unwrap_or_else(|| tone_fg(Tone::Muted))
            }),
        )
        .child(charts::meter(
            t!("monitor.cpu_title"),
            move || latest.with(|s| s.as_ref().and_then(|s| s.cpu.usage_pct).unwrap_or_default()),
            8.0,
        ))
        .child(
            text(move || {
                let Some(s) = latest.get() else {
                    return dash();
                };
                let vals: Vec<f64> = s.cpu.per_core_pct.iter().filter_map(|v| *v).collect();
                if vals.is_empty() {
                    return nsh_core::t!("monitor.cpu_warmup").to_string();
                }
                let peak = vals.iter().cloned().fold(0.0_f64, f64::max);
                let avg = vals.iter().sum::<f64>() / vals.len() as f64;
                let freq = s.cpu.freq_mhz.iter().cloned().fold(0.0_f64, f64::max) / 1000.0;
                nsh_core::t!(
                    "monitor.cpu_summary",
                    peak = format!("{peak:.1}%"),
                    avg = format!("{avg:.1}%"),
                    freq = format!("{freq:.2}")
                )
                .to_string()
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .child(each(
                    core_indexes,
                    |idx: &usize| *idx,
                    move |idx: ReadSignal<usize>, _| {
                        let reading = computed(move || {
                            latest.with(|s| {
                                s.as_ref()
                                    .and_then(|s| {
                                        s.cpu.per_core_pct.get(idx.get()).copied().flatten()
                                    })
                                    .map(|v| v.clamp(0.0, 100.0))
                            })
                        });
                        let tone = move || reading.get().map(usage_tone).unwrap_or(Tone::Muted);
                        view()
                            .w(px(78.0))
                            .flex_col()
                            .gap(px(4.0))
                            .rounded(px(6.0))
                            .px(px(6.0))
                            .py(px(5.0))
                            .bg(move || theme().muted.opacity(0.45))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        text(move || format!("C{}", idx.get()))
                                            .text_size(px(10.0))
                                            .text_color(move || theme().muted_foreground),
                                    )
                                    .child(
                                        text(move || fmt_pct(reading.get()))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(move || tone_fg(tone())),
                                    ),
                            )
                            .child(charts::meter(
                                move || format!("CPU {}", idx.get()),
                                move || reading.get().unwrap_or_default(),
                                4.0,
                            ))
                    },
                ))
                .child(when(
                    move || {
                        latest
                            .get()
                            .is_some_and(|s| s.cpu.per_core_pct.len() > MAX_CORE_CELLS)
                    },
                    move || {
                        status_badge(
                            move || {
                                let extra = latest
                                    .get()
                                    .map(|s| s.cpu.per_core_pct.len() - MAX_CORE_CELLS)
                                    .unwrap_or(0);
                                nsh_core::t!("monitor.cpu_more_cores", count = extra).to_string()
                            },
                            || Tone::Muted,
                        )
                    },
                )),
        )
}

fn memory_card(latest: Signal<Option<Sample>>) -> View {
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("monitor.mem_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(status_badge(
                    move || match latest.get() {
                        Some(s) if s.memory.swap_total_bytes > 0 => {
                            let pct = s.memory.swap_used_bytes as f64
                                / s.memory.swap_total_bytes as f64
                                * 100.0;
                            nsh_core::t!("monitor.swap_badge", pct = format!("{pct:.0}%"))
                                .to_string()
                        }
                        Some(_) => nsh_core::t!("monitor.swap_badge_none").to_string(),
                        None => dash(),
                    },
                    move || match latest.get() {
                        Some(s) if s.memory.swap_total_bytes > 0 => {
                            let pct = s.memory.swap_used_bytes as f64
                                / s.memory.swap_total_bytes as f64
                                * 100.0;
                            usage_tone(pct)
                        }
                        _ => Tone::Muted,
                    },
                )),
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
            .text_color(move || {
                latest
                    .get()
                    .map(|s| tone_fg(usage_tone(mem_pct(&s))))
                    .unwrap_or_else(|| tone_fg(Tone::Muted))
            }),
        )
        .child(charts::meter(
            t!("monitor.mem_title"),
            move || latest.with(|s| s.as_ref().map(mem_pct).unwrap_or_default()),
            8.0,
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
    let hover = signal(None::<u32>);
    let current_pct = move || {
        if let Some(i) = hover.get() {
            return hist.with(|v| v.get(i as usize).copied());
        }
        latest.with(|s| {
            s.as_ref().and_then(|s| {
                if which_cpu {
                    s.cpu.usage_pct
                } else {
                    Some(mem_pct(s))
                }
            })
        })
    };
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!(title_key))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(status_badge(
                    move || fmt_pct(current_pct()),
                    move || current_pct().map(usage_tone).unwrap_or(Tone::Muted),
                )),
        )
        .child(
            view()
                .w_full()
                .rounded(px(8.0))
                .px(px(8.0))
                .py(px(8.0))
                .bg(move || theme().muted.opacity(0.3))
                .child(charts::usage_bars(
                    t!(title_key),
                    move || hist.get(),
                    68.0,
                    hover,
                )),
        )
        .child(
            text(move || {
                hist.with(|v| {
                    if v.is_empty() {
                        return dash();
                    }
                    let max = v.iter().copied().fold(f64::MIN, f64::max);
                    let min = v.iter().copied().fold(f64::MAX, f64::min);
                    t!(
                        "monitor.range_detail",
                        min = format!("{min:.1}%"),
                        max = format!("{max:.1}%"),
                        count = v.len()
                    )
                })
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
}

#[derive(Deserialize, PartialEq)]
struct GpuDevice {
    index: u32,
    name: String,
    utilization_pct: Option<u32>,
    memory_used_mib: Option<u64>,
    memory_total_mib: Option<u64>,
    temperature_c: Option<u32>,
    power_w: Option<f64>,
}

#[derive(Deserialize, PartialEq)]
struct GpuView {
    available: bool,
    devices: Vec<GpuDevice>,
}

#[derive(Clone, PartialEq)]
enum GpuState {
    Loading,
    Unavailable,
    Failed,
    Ready(Rc<GpuView>),
}

// The live tab owns both the request and its next timer. Slow probes never overlap.
fn poll_gpu(state: Signal<GpuState>) {
    spawn(async move {
        let next = match crate::api_get_authed::<GpuView>("/api/v1/system/gpu").await {
            Ok(data) if data.available => GpuState::Ready(Rc::new(data)),
            Ok(_) => GpuState::Unavailable,
            Err(_) => GpuState::Failed,
        };
        let seconds = if matches!(next, GpuState::Unavailable) {
            30
        } else {
            5
        };
        state.set(next);
        set_timeout(std::time::Duration::from_secs(seconds), move || {
            poll_gpu(state)
        });
    });
}

fn gpu_memory_pct(used: Option<u64>, total: Option<u64>) -> Option<f64> {
    let total = total.filter(|v| *v > 0)?;
    Some(used?.min(total) as f64 / total as f64 * 100.0)
}

fn fmt_gpu_memory(used: Option<u64>, total: Option<u64>) -> String {
    let mib = |value: Option<u64>| value.map(|v| v.to_string()).unwrap_or_else(dash);
    match (used, total) {
        (None, None) => dash(),
        _ => format!("{} / {} MiB", mib(used), mib(total)),
    }
}

fn fmt_gpu_power(watts: Option<f64>) -> String {
    watts.map(|w| format!("{w:.1} W")).unwrap_or_else(dash)
}

fn gpu_meter(label: &'static str, value: String, pct: Option<f64>) -> View {
    let row = view()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(ui_layout::toolbar(
            ui_layout::th(t!(label)),
            ui_layout::td(value),
        ));
    match pct {
        Some(pct) => row.child(charts::meter(t!(label), move || pct, 8.0)),
        None => row,
    }
}

fn gpu_temp_tone(temp_c: Option<u32>) -> Tone {
    match temp_c {
        Some(t) if t >= 85 => Tone::Danger,
        Some(t) if t >= 75 => Tone::Warning,
        Some(_) => Tone::Success,
        None => Tone::Muted,
    }
}

fn gpu_row(device: &GpuDevice, wide: bool) -> View {
    let temperature = device
        .temperature_c
        .map(|v| format!("{v} °C"))
        .unwrap_or_else(dash);
    let temp_tone = gpu_temp_tone(device.temperature_c);
    let power_tone = if device.power_w.is_some() {
        Tone::Info
    } else {
        Tone::Muted
    };
    let sensors = ui_layout::action_group()
        .child(status_badge(
            t!("monitor.gpu.temperature", value = temperature),
            move || temp_tone,
        ))
        .child(status_badge(
            t!("monitor.gpu.power", value = fmt_gpu_power(device.power_w)),
            move || power_tone,
        ));
    let utilization = gpu_meter(
        "monitor.gpu.utilization",
        fmt_pct(device.utilization_pct.map(f64::from)),
        device.utilization_pct.map(f64::from),
    );
    let memory = gpu_meter(
        "monitor.gpu.memory",
        fmt_gpu_memory(device.memory_used_mib, device.memory_total_mib),
        gpu_memory_pct(device.memory_used_mib, device.memory_total_mib),
    );
    let meters = view().min_w(px(0.0)).w_full().gap(px(12.0));
    let meters = if wide {
        meters
            .flex_row()
            .child(utilization.flex_1())
            .child(memory.flex_1())
    } else {
        meters
            .flex_col()
            .child(utilization.w_full())
            .child(memory.w_full())
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .rounded(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .bg(move || theme().muted.opacity(0.35))
        .child(ui_layout::toolbar(
            ui_layout::td(format!("#{} · {}", device.index, device.name)),
            sensors,
        ))
        .child(meters)
}

fn gpu_card(wide: Memo<bool>) -> impl IntoElement {
    let state = signal(GpuState::Loading);
    poll_gpu(state);
    dynamic(move || {
        let title = section_title("monitor.gpu.title");
        let (hint, hint_tone, desc_key) = match state.get() {
            GpuState::Loading => (
                "monitor.gpu.loading",
                Tone::Warning,
                "core3_monitor_gpu_loading_desc",
            ),
            GpuState::Unavailable => (
                "monitor.gpu.empty",
                Tone::Muted,
                "core3_monitor_gpu_empty_desc",
            ),
            GpuState::Failed => (
                "monitor.gpu.error",
                Tone::Danger,
                "core3_monitor_gpu_error_desc",
            ),
            GpuState::Ready(data) => {
                let wide = wide.get();
                let mut panel = card().w_full().gap(px(14.0)).child(title);
                if data.devices.is_empty() {
                    return panel.child(empty_state(
                        t!("monitor.gpu.empty"),
                        Some(t!("core3_monitor_gpu_empty_desc")),
                        None,
                    ));
                }
                for device in &data.devices {
                    panel = panel.child(gpu_row(device, wide));
                }
                return panel;
            }
        };
        card()
            .w_full()
            .child(ui_layout::toolbar(
                title,
                status_badge(t!(hint).to_string(), move || hint_tone),
            ))
            .child(
                text(t!(desc_key))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            )
    })
}

fn section_title(key: &'static str) -> impl IntoElement {
    text(nsh_core::t!(key))
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground)
}

/// 原生表头单元格：宽度由列定义，文字沿用页面表格样式。
fn head_cell(width: f32, label: String) -> impl IntoElement {
    table_head()
        .w(px(width))
        .flex_none()
        .overflow_hidden()
        .child(ui_layout::th(label))
}

/// 原生数据单元格，内容由调用方给出（`td` / `td_muted`）。
fn body_cell(width: f32, content: impl IntoElement) -> impl IntoElement {
    table_cell()
        .w(px(width))
        .flex_none()
        .overflow_hidden()
        .child(content)
}

/// 占据剩余宽度的表头列，用于让表格铺满卡片而不在右侧留空洞。
fn head_cell_flex(min_w: f32, label: String) -> impl IntoElement {
    table_head()
        .flex_1()
        .min_w(px(min_w))
        .overflow_hidden()
        .child(ui_layout::th(label))
}

fn body_cell_flex(min_w: f32, content: impl IntoElement) -> impl IntoElement {
    table_cell()
        .flex_1()
        .min_w(px(min_w))
        .overflow_hidden()
        .child(content)
}

/// 原生开关 + 文案，用于告警、通知与规则表单里的布尔设置。
fn switch_row(
    label: String,
    value: Signal<bool>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let shown = label.clone();
    switch()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .checked(move || value.get())
        .disabled(disabled)
        .accessibility_label(label)
        .track_class("w-10 h-6 rounded-full bg-input checked:bg-primary transition-colors")
        .thumb_class(
            "w-5 h-5 rounded-full bg-background checked:translate-x-4 transition-transform",
        )
        .on_change(move |checked: &bool| value.set(*checked))
        .child(
            text(shown)
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

/// 原生数字输入；范围校验仍留在应用层，越界草稿报错而不是被钳制。
fn number_field(
    label: String,
    value: Signal<String>,
    disabled: impl Fn() -> bool + Copy + 'static,
    hint: Option<String>,
) -> View {
    let field_label = label.clone();
    field_group(
        label,
        number_input()
            .w_full()
            .h(px(32.0))
            .app_class(
                "flex-row items-center rounded-md border border-input bg-background disabled:opacity-50",
            )
            .input_class("flex-1 text-center text-foreground text-sm")
            .input_style(|s| s.h(px(30.0)))
            .accessibility_label(field_label)
            .step(1.0)
            .decrement_button(ui_layout::td("−"))
            .increment_button(ui_layout::td("+"))
            .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .disabled(disabled)
            .value(move || value.get().trim().parse::<f64>().ok())
            .on_change(move |next: &Option<f64>| {
                value.set(next.map(trim_number).unwrap_or_default());
            }),
        hint,
    )
}

const METRIC_OPTIONS: [(&str, &str); 6] = [
    ("cpu", "monitor.metric_cpu"),
    ("mem", "monitor.metric_mem"),
    ("disk", "monitor.metric_disk"),
    ("net", "monitor.metric_net"),
    ("load", "monitor.metric_load"),
    ("process", "monitor.metric_process"),
];

const OPERATOR_OPTIONS: [(&str, &str); 2] =
    [("gt", "monitor.operator_gt"), ("lt", "monitor.operator_lt")];

const LEVEL_OPTIONS: [(&str, &str); 3] = [
    ("info", "monitor.level_info"),
    ("warning", "monitor.level_warning"),
    ("critical", "monitor.level_critical"),
];

const CHANNEL_KIND_OPTIONS: [(&str, &str); 3] = [
    ("smtp", "monitor.channel_kind_smtp"),
    ("webhook", "monitor.channel_kind_webhook"),
    ("dashboard", "monitor.channel_kind_dashboard"),
];

const EVENT_STATUS_OPTIONS: [(&str, &str); 4] = [
    ("all", "monitor.events_status_all"),
    ("open", "monitor.events_status_open"),
    ("acknowledged", "monitor.events_status_acknowledged"),
    ("resolved", "monitor.events_status_resolved"),
];

const EVENT_LEVEL_OPTIONS: [(&str, &str); 4] = [
    ("all", "monitor.events_level_all"),
    ("info", "monitor.level_info"),
    ("warning", "monitor.level_warning"),
    ("critical", "monitor.level_critical"),
];

const EVENT_METRIC_OPTIONS: [(&str, &str); 7] = [
    ("all", "monitor.events_metric_all"),
    ("cpu", "monitor.metric_cpu"),
    ("mem", "monitor.metric_mem"),
    ("disk", "monitor.metric_disk"),
    ("net", "monitor.metric_net"),
    ("load", "monitor.metric_load"),
    ("process", "monitor.metric_process"),
];

fn key_items(options: &'static [(&'static str, &'static str)]) -> Vec<SelectItem> {
    options
        .iter()
        .map(|(value, key)| SelectItem::new(*value, t!(*key)))
        .collect()
}

fn option_value(
    options: &'static [(&'static str, &'static str)],
    picked: &str,
) -> Option<&'static str> {
    options
        .iter()
        .find(|(value, _)| *value == picked)
        .map(|(value, _)| *value)
}

/// 原生下拉：选项文案由调用方给出，选中值由 `apply` 写回。
fn choice_field(
    label: String,
    items: Vec<SelectItem>,
    current: impl Fn() -> SharedString + Copy + 'static,
    apply: impl Fn(SharedString) + 'static,
) -> impl IntoElement {
    let titles = items.clone();
    let trigger = view()
        .w_full()
        .h(px(32.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_between()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .child(
            text(move || {
                let picked = current();
                titles
                    .iter()
                    .find(|item| item.value.as_ref() == picked.as_ref())
                    .map(|item| item.title.clone())
                    .unwrap_or(picked)
            })
            .text_size(px(13.0))
            .text_color(move || theme().foreground),
        )
        .child(ui_icon(Icon::ChevronDown, 15.0).text_color(move || theme().muted_foreground));
    select()
        .w_full()
        .accessibility_label(label)
        .items(items)
        .trigger(trigger)
        .popup_class("rounded-md border border-border bg-card p-1")
        .item_class("rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted")
        .value(move || Some(current()))
        .on_change(move |selected: &Option<SharedString>| {
            if let Some(selected) = selected {
                apply(selected.clone());
            }
        })
}

fn card_placeholder(
    loading: impl Fn() -> bool + Copy + 'static,
    empty: impl Fn() -> bool + Copy + 'static,
    loading_key: &'static str,
    title_key: &'static str,
    desc_key: &'static str,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .child(when(loading, move || {
            loading_state(nsh_core::t!(loading_key))
        }))
        .child(when(empty, move || {
            empty_state(nsh_core::t!(title_key), Some(nsh_core::t!(desc_key)), None)
        }))
}

fn disks_card(latest: Signal<Option<Sample>>) -> View {
    let mut rows: Vec<AnyElement> = Vec::with_capacity(MAX_ROWS);
    for i in 0..MAX_ROWS {
        rows.push(
            when(
                move || latest.get().map(|s| s.disks.len() > i).unwrap_or(false),
                move || {
                    table_row()
                        .w_full()
                        .items_center()
                        .gap(px(12.0))
                        .py(px(6.0))
                        .border_b_1()
                        .border_color(move || theme().border)
                        .child(body_cell_flex(
                            140.0,
                            ui_layout::td(move || {
                                latest
                                    .get()
                                    .and_then(|s| s.disks.get(i).map(|d| d.device.clone()))
                                    .unwrap_or_else(dash)
                            }),
                        ))
                        .child(body_cell(
                            120.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.disks.get(i).map(|d| fmt_rate(d.read_bytes_per_sec))
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                        .child(body_cell(
                            120.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.disks.get(i).map(|d| fmt_rate(d.write_bytes_per_sec))
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                        .child(body_cell(
                            140.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.disks.get(i).map(|d| {
                                            format!(
                                                "{} / {}",
                                                fmt_iops(d.read_iops),
                                                fmt_iops(d.write_iops)
                                            )
                                        })
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                        .child(body_cell(
                            180.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.disks.get(i).map(|d| {
                                            format!(
                                                "{} / {}",
                                                fmt_bytes(d.total_read_bytes),
                                                fmt_bytes(d.total_write_bytes)
                                            )
                                        })
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                },
            )
            .into_element(),
        );
    }
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(section_title("monitor.disks_title"))
                .child(status_badge(
                    move || {
                        let count = latest.get().map(|s| s.disks.len()).unwrap_or(0);
                        nsh_core::t!("monitor.disks_count", count = count).to_string()
                    },
                    || Tone::Info,
                )),
        )
        .child(
            scroll().horizontal().w_full().min_w(px(0.0)).child(
                table()
                    .accessibility_label(t!("monitor.disks_title"))
                    .min_w(px(760.0))
                    .w_full()
                    .flex_col()
                    .child(
                        table_header().w_full().child(
                            table_row()
                                .w_full()
                                .items_center()
                                .gap(px(12.0))
                                .child(head_cell_flex(140.0, t!("monitor.th_device")))
                                .child(head_cell(120.0, t!("monitor.th_read")))
                                .child(head_cell(120.0, t!("monitor.th_write")))
                                .child(head_cell(140.0, t!("monitor.th_iops")))
                                .child(head_cell(180.0, t!("monitor.th_total_rw"))),
                        ),
                    )
                    .child(table_body().w_full().flex_col().children(rows)),
            ),
        )
        .child(card_placeholder(
            move || latest.get().is_none(),
            move || latest.get().map(|s| s.disks.is_empty()).unwrap_or(false),
            "core3_monitor_disks_loading",
            "monitor.disks_empty",
            "core3_monitor_disks_empty_desc",
        ))
}

fn filesystems_card(latest: Signal<Option<Sample>>) -> View {
    let mut rows: Vec<View> = Vec::with_capacity(MAX_ROWS);
    for i in 0..MAX_ROWS {
        let label = move || {
            latest.with(|sample| {
                sample
                    .as_ref()
                    .and_then(|sample| sample.filesystems.get(i))
                    .map(|fs| format!("{}  ({})", fs.mount_point, fs.device))
                    .unwrap_or_else(dash)
            })
        };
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
                                with_text_tooltip(
                                    text(label)
                                        .min_w(px(0.0))
                                        .max_w_full()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().foreground),
                                    label,
                                )
                                .flex_1(),
                            )
                            .child(copy_button(t!("core5_monitor_mount_path"), move || {
                                latest.with_untracked(|sample| {
                                    sample
                                        .as_ref()
                                        .and_then(|sample| sample.filesystems.get(i))
                                        .map(|fs| SharedString::from(fs.mount_point.clone()))
                                        .unwrap_or_default()
                                })
                            }))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        text(move || {
                                            latest
                                                .get()
                                                .and_then(|s| {
                                                    s.filesystems.get(i).map(|f| {
                                                        format!(
                                                            "{} / {}",
                                                            fmt_bytes(f.used_bytes),
                                                            fmt_bytes(f.total_bytes)
                                                        )
                                                    })
                                                })
                                                .unwrap_or_else(dash)
                                        })
                                        .text_size(px(12.0))
                                        .text_color(move || theme().muted_foreground),
                                    )
                                    .child(status_badge(
                                        move || {
                                            latest
                                                .get()
                                                .and_then(|s| {
                                                    s.filesystems
                                                        .get(i)
                                                        .map(|f| format!("{:.1}%", f.usage_pct))
                                                })
                                                .unwrap_or_else(dash)
                                        },
                                        move || {
                                            latest
                                                .get()
                                                .and_then(|s| {
                                                    s.filesystems
                                                        .get(i)
                                                        .map(|f| usage_tone(f.usage_pct))
                                                })
                                                .unwrap_or(Tone::Muted)
                                        },
                                    )),
                            ),
                    )
                    .child(charts::meter(
                        label,
                        move || {
                            latest.with(|s| {
                                s.as_ref()
                                    .and_then(|s| s.filesystems.get(i))
                                    .map_or(0.0, |fs| fs.usage_pct)
                            })
                        },
                        8.0,
                    ))
            },
        )));
    }
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(section_title("monitor.fs_title"))
                .child(status_badge(
                    move || {
                        let count = latest.get().map(|s| s.filesystems.len()).unwrap_or(0);
                        nsh_core::t!("monitor.fs_count", count = count).to_string()
                    },
                    || Tone::Info,
                )),
        )
        .children(rows)
        .child(card_placeholder(
            move || latest.get().is_none(),
            move || {
                latest
                    .get()
                    .map(|s| s.filesystems.is_empty())
                    .unwrap_or(false)
            },
            "core3_monitor_fs_loading",
            "monitor.fs_empty",
            "core3_monitor_fs_empty_desc",
        ))
}

fn net_state_label(operstate: &str) -> String {
    match operstate {
        "up" => t!("core4_net_state_up").to_string(),
        "down" => t!("core4_net_state_down").to_string(),
        _ => t!("core4_net_state_unknown").to_string(),
    }
}

fn net_state_tone(operstate: &str) -> Tone {
    match operstate {
        "up" => Tone::Success,
        "down" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn networks_card(latest: Signal<Option<Sample>>) -> View {
    let mut rows: Vec<AnyElement> = Vec::with_capacity(MAX_ROWS);
    for i in 0..MAX_ROWS {
        rows.push(
            when(
                move || latest.get().map(|s| s.networks.len() > i).unwrap_or(false),
                move || {
                    table_row()
                        .w_full()
                        .items_center()
                        .gap(px(12.0))
                        .py(px(6.0))
                        .border_b_1()
                        .border_color(move || theme().border)
                        .child(body_cell_flex(
                            180.0,
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(ui_layout::td(move || {
                                    latest
                                        .get()
                                        .and_then(|s| {
                                            s.networks.get(i).map(|n| n.interface.clone())
                                        })
                                        .unwrap_or_else(dash)
                                }))
                                .child(status_badge(
                                    move || {
                                        latest
                                            .get()
                                            .and_then(|s| {
                                                s.networks
                                                    .get(i)
                                                    .map(|n| net_state_label(&n.operstate))
                                            })
                                            .unwrap_or_else(|| {
                                                t!("core4_net_state_unknown").to_string()
                                            })
                                    },
                                    move || {
                                        latest
                                            .get()
                                            .and_then(|s| {
                                                s.networks
                                                    .get(i)
                                                    .map(|n| net_state_tone(&n.operstate))
                                            })
                                            .unwrap_or(Tone::Muted)
                                    },
                                )),
                        ))
                        .child(body_cell(
                            120.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.networks.get(i).map(|n| fmt_rate(n.rx_bytes_per_sec))
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                        .child(body_cell(
                            120.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.networks.get(i).map(|n| fmt_rate(n.tx_bytes_per_sec))
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                        .child(body_cell(
                            120.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.networks.get(i).map(|n| fmt_bytes(n.total_rx_bytes))
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                        .child(body_cell(
                            120.0,
                            ui_layout::td_muted(move || {
                                latest
                                    .get()
                                    .and_then(|s| {
                                        s.networks.get(i).map(|n| fmt_bytes(n.total_tx_bytes))
                                    })
                                    .unwrap_or_else(dash)
                            }),
                        ))
                },
            )
            .into_element(),
        );
    }
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(section_title("monitor.nets_title"))
                .child(status_badge(
                    move || {
                        let count = latest.get().map(|s| s.networks.len()).unwrap_or(0);
                        nsh_core::t!("monitor.nets_count", count = count).to_string()
                    },
                    || Tone::Info,
                )),
        )
        .child(
            scroll().horizontal().w_full().min_w(px(0.0)).child(
                table()
                    .accessibility_label(t!("monitor.nets_title"))
                    .min_w(px(740.0))
                    .w_full()
                    .flex_col()
                    .child(
                        table_header().w_full().child(
                            table_row()
                                .w_full()
                                .items_center()
                                .gap(px(12.0))
                                .child(head_cell_flex(180.0, t!("core4_monitor_th_interface")))
                                .child(head_cell(120.0, t!("core4_monitor_th_rx")))
                                .child(head_cell(120.0, t!("core4_monitor_th_tx")))
                                .child(head_cell(120.0, t!("core4_monitor_th_total_rx")))
                                .child(head_cell(120.0, t!("monitor.th_total_tx"))),
                        ),
                    )
                    .child(table_body().w_full().flex_col().children(rows)),
            ),
        )
        .child(card_placeholder(
            move || latest.get().is_none(),
            move || latest.get().map(|s| s.networks.is_empty()).unwrap_or(false),
            "core3_monitor_nets_loading",
            "monitor.nets_empty",
            "core3_monitor_nets_empty_desc",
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

fn history_buckets(points: &[HistoryPoint], cpu: bool) -> Vec<f64> {
    let count = points.len().min(HISTORY_BARS);
    (0..count)
        .map(|i| {
            let range = i * points.len() / count..(i + 1) * points.len() / count;
            let (sum, n) = points[range]
                .iter()
                .filter_map(|p| history_value(p, cpu))
                .fold((0.0, 0usize), |(sum, n), v| (sum + v, n + 1));
            if n == 0 { f64::NAN } else { sum / n as f64 }
        })
        .collect()
}

fn history_stats(points: &[HistoryPoint], cpu: bool) -> String {
    let mut min = f64::MAX;
    let mut max = f64::MIN;
    let mut count = 0;
    let mut sum = 0.0;
    for value in points.iter().filter_map(|p| history_value(p, cpu)) {
        min = min.min(value);
        max = max.max(value);
        sum += value;
        count += 1;
    }
    if count == 0 {
        return dash();
    }
    t!(
        "monitor.history_stats",
        min = format!("{min:.1}"),
        max = format!("{max:.1}"),
        avg = format!("{:.1}", sum / count as f64),
        count = count
    )
}

const UTC8_OFFSET_SECS: i64 = 8 * 3600;

/// UTC+8 当天的起止 Unix 秒（左闭右开）。
fn utc8_day_bounds(ts: i64) -> (i64, i64) {
    let local = ts + UTC8_OFFSET_SECS;
    let day = local.div_euclid(86_400);
    (
        day * 86_400 - UTC8_OFFSET_SECS,
        (day + 1) * 86_400 - UTC8_OFFSET_SECS,
    )
}

/// 解析 `YYYY-MM-DD` 或 `YYYY-MM-DDTHH:MM`（按 UTC+8 解释），返回 Unix 秒。
fn parse_utc8_datetime(raw: &str, end_of_day: bool) -> Option<i64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (date, time) = match raw.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (raw, None),
    };
    let mut parts = date.split('-');
    let year = parts.next()?.parse::<i64>().ok()?;
    let month = parts.next()?.parse::<u32>().ok()?;
    let day = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant 的 days_from_civil，避免 chrono 依赖。
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let seconds = if let Some(time) = time {
        let mut clocks = time.split(':');
        let hour = clocks.next()?.parse::<i64>().ok()?;
        let minute = clocks.next()?.parse::<i64>().ok()?;
        if clocks.next().is_some() || !(0..24).contains(&hour) || !(0..60).contains(&minute) {
            return None;
        }
        hour * 3600 + minute * 60 + if end_of_day { 59 } else { 0 }
    } else if end_of_day {
        86_399
    } else {
        0
    };
    Some(days * 86_400 + seconds - UTC8_OFFSET_SECS)
}

/// 快捷范围映射到后端已有的历史查询区间；客户端再按 UTC+8 精筛。
fn history_query_range(preset: &str, custom_from: &str, custom_to: &str) -> &'static str {
    match preset {
        "today" => "24h",
        "yesterday" => "7d",
        "custom" => {
            let from = parse_utc8_datetime(custom_from, false);
            let to = parse_utc8_datetime(custom_to, true);
            match (from, to) {
                (Some(a), Some(b)) if b.saturating_sub(a) <= 7 * 86_400 => "7d",
                _ => "30d",
            }
        }
        _ => "7d",
    }
}

/// 按「昨天 / 今天 / 最近七天 / 自定义」过滤历史采样点；单位与后端一致。
fn visible_history(
    points: &[HistoryPoint],
    preset: &str,
    custom_from: &str,
    custom_to: &str,
    now_ts: i64,
) -> Vec<HistoryPoint> {
    let window = match preset {
        "today" => Some(utc8_day_bounds(now_ts)),
        "yesterday" => Some(utc8_day_bounds(now_ts.saturating_sub(86_400))),
        "7d" => Some((now_ts.saturating_sub(7 * 86_400), now_ts.saturating_add(1))),
        "custom" => {
            let from = parse_utc8_datetime(custom_from, false);
            let to = parse_utc8_datetime(custom_to, true);
            match (from, to) {
                (Some(a), Some(b)) => Some((a, b)),
                (Some(a), None) => Some((a, i64::MAX)),
                (None, Some(b)) => Some((i64::MIN, b)),
                (None, None) => None,
            }
        }
        _ => None,
    };
    let Some((start, end)) = window else {
        return points.to_vec();
    };
    points
        .iter()
        .filter(|point| point.ts >= start && point.ts <= end)
        .cloned()
        .collect()
}

fn fmt_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let minutes = (secs % 3600) / 60;
    if days > 0 {
        t!(
            "monitor.daily_uptime_days",
            days = days,
            hours = hours,
            minutes = minutes
        )
        .to_string()
    } else {
        t!(
            "monitor.daily_uptime_hours",
            hours = hours,
            minutes = minutes
        )
        .to_string()
    }
}

/// 后端字节/秒转换为面板日报展示单位 KB/s。
fn fmt_kb_per_sec(bytes_per_sec: Option<f64>) -> String {
    match bytes_per_sec {
        Some(v) if v.is_finite() => format!("{:.1} KB/s", v / 1024.0),
        _ => dash(),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct DailySummary {
    peak_cpu: f64,
    avg_cpu: f64,
    peak_mem: f64,
    avg_mem: f64,
    samples: usize,
    alerts: usize,
    uptime: String,
}

fn daily_summary(
    points: &[HistoryPoint],
    recent_alerts: &[RecentAlert],
    events: &[AlertEventItem],
    uptime_seconds: u64,
    window: Option<(i64, i64)>,
) -> DailySummary {
    let in_window = |ts: i64| window.is_none_or(|(start, end)| ts >= start && ts <= end);
    let (peak_cpu, avg_cpu, peak_mem, avg_mem, samples) = {
        let mut pc = 0.0_f64;
        let mut sc = 0.0_f64;
        let mut pm = 0.0_f64;
        let mut sm = 0.0_f64;
        let mut cn = 0_usize;
        let mut mn = 0_usize;
        for point in points {
            if let Some(cpu) = history_value(point, true) {
                pc = pc.max(cpu);
                sc += cpu;
                cn += 1;
            }
            if let Some(mem) = history_value(point, false) {
                pm = pm.max(mem);
                sm += mem;
                mn += 1;
            }
        }
        (
            pc,
            sc / cn.max(1) as f64,
            pm,
            sm / mn.max(1) as f64,
            cn.max(mn),
        )
    };
    let alerts = events.iter().filter(|event| in_window(event.ts)).count()
        + recent_alerts
            .iter()
            .filter(|alert| in_window(alert.ts))
            .count();
    DailySummary {
        peak_cpu,
        avg_cpu,
        peak_mem,
        avg_mem,
        samples,
        alerts,
        uptime: fmt_uptime(uptime_seconds),
    }
}

/// 运行日报百分比指标：与实时监控同一套阈值语义色（90% 危险、75% 警告，其余正常前景色）。
fn daily_pct_color(pct: f64) -> AdaptiveColor {
    if pct >= 90.0 {
        tone_fg(Tone::Danger)
    } else if pct >= 75.0 {
        tone_fg(Tone::Warning)
    } else {
        theme().foreground
    }
}

/// 运行日报告警次数：0 次保持中性灰，有告警才使用警告色。
fn daily_alert_color(count: usize) -> AdaptiveColor {
    if count == 0 {
        tone_fg(Tone::Muted)
    } else {
        tone_fg(Tone::Warning)
    }
}

fn history_card(title_key: &'static str, hist: Signal<Vec<HistoryPoint>>, cpu: bool) -> View {
    let hover = signal(None::<u32>);
    let values = computed(move || hist.with(|points| history_buckets(points, cpu)));
    let reading = computed(move || match hover.get() {
        Some(i) => values.with(|v| v.get(i as usize).copied().filter(|x| x.is_finite())),
        None => hist.with(|v| v.last().and_then(|p| history_value(p, cpu))),
    });
    let summary = computed(move || hist.with(|v| history_stats(v, cpu)));
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_1()
        .child(ui_layout::toolbar(
            text(t!(title_key))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
            status_badge(
                move || fmt_pct(reading.get()),
                move || reading.get().map(usage_tone).unwrap_or(Tone::Muted),
            ),
        ))
        .child(charts::usage_bars(
            t!(title_key),
            move || values.get(),
            100.0,
            hover,
        ))
        .child(
            text(move || {
                if let Some(i) = hover.get()
                    && let Some(label) = hist.with(|points| {
                        let count = points.len().min(HISTORY_BARS);
                        let i = i as usize;
                        if i >= count {
                            return None;
                        }
                        let first = i * points.len() / count;
                        let last = (i + 1) * points.len() / count - 1;
                        let time = |index: usize| fmt_clock(points[index].ts.max(0) as u64 * 1000);
                        Some(if first == last {
                            time(first)
                        } else {
                            format!("{} – {}", time(first), time(last))
                        })
                    })
                {
                    return label;
                }
                summary.get()
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
}

fn history_export_url(range: &str, format: &str) -> String {
    format!(
        "{}/api/v1/system/metrics/history/export?range={range}&format={format}",
        crate::api_base()
    )
}

fn open_url(url: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(url, "_blank");
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = url;
    }
}

/// 供历史趋势与面板日报共用的快捷范围切换与自定义时间输入。
fn history_range_bar(state: MonitorState) -> View {
    let preset = state.history_preset;
    let custom_from = state.custom_from;
    let custom_to = state.custom_to;
    let mut range_tabs = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(t!("monitor.history_range_label"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0));
    for (key, label_key) in [
        ("yesterday", "monitor.range_yesterday"),
        ("today", "monitor.range_today"),
        ("7d", "monitor.range_last_7d"),
        ("custom", "monitor.range_custom"),
    ] {
        let click = state.clone();
        range_tabs = range_tabs.child(page_tab(
            t!(label_key),
            move || preset.get().as_ref() == key,
            move || click.set_history_preset(key),
        ));
    }
    let apply_state = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(range_tabs)
        .child(when(
            move || preset.get().as_ref() == "custom",
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(field_group(
                        t!("monitor.range_custom_from").to_string(),
                        text_field("2027-01-01T00:00".to_string(), custom_from, move |v| {
                            custom_from.set(v)
                        }),
                        None,
                    ))
                    .child(field_group(
                        t!("monitor.range_custom_to").to_string(),
                        text_field("2027-01-01T23:59".to_string(), custom_to, move |v| {
                            custom_to.set(v)
                        }),
                        None,
                    ))
                    .child({
                        let apply = apply_state.clone();
                        button_secondary_state(
                            t!("monitor.range_custom_apply").to_string(),
                            || false,
                            move || apply.apply_custom_history(),
                        )
                    })
            },
        ))
}

fn history_section(state: MonitorState, wide: Memo<bool>) -> View {
    let hist = state.history_visible;
    let range = state.history_range;
    let loading = state.history_loading;
    let herror = state.history_error;
    let cfg_state = state.clone();
    let st_refresh = state.clone();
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
                        .child(button_secondary_state(
                            t!("monitor.history_cfg_button"),
                            || false,
                            move || cfg_state.open_history_cfg_modal(),
                        ))
                        .child(button_secondary_state(
                            t!("monitor.history_export_csv"),
                            || false,
                            move || {
                                open_url(&history_export_url(range.get().as_ref(), "csv"));
                            },
                        ))
                        .child(button_secondary_state(
                            t!("monitor.history_export_json"),
                            || false,
                            move || {
                                open_url(&history_export_url(range.get().as_ref(), "json"));
                            },
                        )),
                ),
        )
        .child(history_range_bar(state.clone()))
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
            move || loading_state(t!("monitor.history_loading")),
        ))
        .child(when(
            move || !loading.get() && hist.get().is_empty() && herror.get().is_none(),
            move || {
                let refresh_state = st_refresh.clone();
                card().child(empty_state(
                    t!("monitor.history_empty"),
                    Some(t!("core3_monitor_history_empty_desc")),
                    Some(
                        button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            move || loading.get(),
                            move || refresh_state.refresh_history(),
                        )
                        .into_element(),
                    ),
                ))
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
                    .child(inline_alert(t!("monitor.history_unit_hint"), || Tone::Info))
                    .child(when(
                        move || wide.get(),
                        move || {
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .gap(px(12.0))
                                .items_stretch()
                                .child(history_card("monitor.history_cpu_title", hist, true))
                                .child(history_card("monitor.history_mem_title", hist, false))
                        },
                    ))
                    .child(when(
                        move || !wide.get(),
                        move || {
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_col()
                                .gap(px(12.0))
                                .child(history_card("monitor.history_cpu_title", hist, true))
                                .child(history_card("monitor.history_mem_title", hist, false))
                        },
                    ))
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
                    t!(
                        "monitor.alerts_active_banner",
                        detail = lines.join(&t!("core6_monitor_alert_separator"))
                    )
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

    let on_close: Rc<dyn Fn()> = Rc::new(move || open_state.close_alert_modal());
    let body = view()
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
                .child(switch_row(
                    t!("monitor.alerts_enabled").to_string(),
                    enabled,
                    move || saving.get(),
                ))
                .child(status_badge(
                    move || {
                        if enabled.get() {
                            t!("monitor.alerts_state_on").to_string()
                        } else {
                            t!("monitor.alerts_state_off").to_string()
                        }
                    },
                    move || {
                        if enabled.get() {
                            Tone::Success
                        } else {
                            Tone::Danger
                        }
                    },
                )),
        )
        .child(number_field(
            t!("monitor.alerts_cpu").to_string(),
            cpu,
            move || saving.get(),
            None,
        ))
        .child(number_field(
            t!("monitor.alerts_memory").to_string(),
            mem,
            move || saving.get(),
            None,
        ))
        .child(number_field(
            t!("monitor.alerts_disk").to_string(),
            disk,
            move || saving.get(),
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
                empty_state(
                    t!("monitor.alerts_recent_empty"),
                    Some(t!("core3_monitor_alerts_recent_desc")),
                    None,
                )
            },
        ))
        .children(recent_rows);
    let footer = view()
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
            busy_label(t!("monitor.alerts_save"), t!("core5_saving"), move || {
                saving.get()
            }),
            move || saving.get(),
            move || save_state.save_alerts(),
        ));
    modal_frame(ModalFrame::new(t!("monitor.alerts_title"), 480.0, on_close, body).footer(footer))
}

fn parse_u32_range(raw: &str, min: u32, max: u32) -> Option<u32> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|v| (min..=max).contains(v))
}

fn history_cfg_modal(state: MonitorState) -> impl IntoElement {
    let open_state = state.clone();
    let cancel_state = state.clone();
    let save_state = state.clone();
    let interval = state.history_cfg_interval;
    let retention = state.history_cfg_retention;
    let error = state.history_cfg_error;
    let saving = state.history_cfg_saving;
    let retention_days = state.history_config.with(|cfg| cfg.retention_days);
    let monitoring_on = state.history_owner.get().is_some();

    let on_close: Rc<dyn Fn()> = Rc::new(move || open_state.close_history_cfg_modal());
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            action_group()
                .child(status_badge(t!("monitor.setting_monitor_enabled"), || {
                    Tone::Info
                }))
                .child(status_badge(
                    if monitoring_on {
                        t!("monitor.alerts_state_on")
                    } else {
                        t!("monitor.alerts_state_off")
                    },
                    move || {
                        if monitoring_on {
                            Tone::Success
                        } else {
                            Tone::Danger
                        }
                    },
                ))
                .child(status_badge(
                    t!("monitor.setting_retention_days", days = retention_days),
                    || Tone::Info,
                )),
        )
        .child(number_field(
            t!("monitor.history_cfg_interval").to_string(),
            interval,
            move || saving.get(),
            None,
        ))
        .child(number_field(
            t!("monitor.history_cfg_retention").to_string(),
            retention,
            move || saving.get(),
            None,
        ))
        .child(
            text(t!("monitor.history_cfg_hint"))
                .text_size(px(11.0))
                .line_height(px(16.0))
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
        ));
    let footer = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(button_secondary_state(
            t!("monitor.alerts_cancel"),
            move || saving.get(),
            move || cancel_state.close_history_cfg_modal(),
        ))
        .child(button_primary_state(
            busy_label(t!("monitor.alerts_save"), t!("core5_saving"), move || {
                saving.get()
            }),
            move || saving.get(),
            move || save_state.save_history_config(),
        ));
    modal_frame(
        ModalFrame::new(t!("monitor.history_cfg_title"), 440.0, on_close, body).footer(footer),
    )
}

fn parse_hhmm(raw: &str) -> Option<u16> {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotifyTab {
    Policy,
    Channels,
    Events,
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
    let loading = state.notify_loading;
    let loaded = state.notify_loaded;
    let draft_notice = state.notify_draft_notice;
    let retry = state.clone();
    let blocked = move || saving.get() || testing.get() || !loaded.get();
    let error = state.notify_error;
    let result = state.notify_test_result;
    let result_ok = state.notify_test_ok;
    let recovery = state.notify_recovery;
    let duration = state.notify_duration;
    let repeat = state.notify_repeat;
    let quiet_enabled = state.notify_quiet_enabled;
    let quiet_start = state.notify_quiet_start;
    let quiet_end = state.notify_quiet_end;
    let daily_limit = state.notify_daily_limit;
    let editing = state.notify_editing;
    let form_name = state.notify_form_name;
    let form_kind = state.notify_form_kind;
    let form_url = state.notify_form_url;
    let form_token = state.notify_form_token;
    let form_target = state.notify_form_target;
    let events = state.notify_events;
    let channels = state.notify_channels;

    let channel_rows_state = state.clone();
    let tab = signal(NotifyTab::Policy);

    let on_close: Rc<dyn Fn()> = Rc::new(move || open_state.close_notify_modal());
    let policy_panel = move || {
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
                    .child(switch_row(
                        t!("monitor.notify_recovery").to_string(),
                        recovery,
                        || false,
                    ))
                    .child(status_badge(
                        move || {
                            if recovery.get() {
                                t!("monitor.notify_recovery_on").to_string()
                            } else {
                                t!("monitor.notify_recovery_off").to_string()
                            }
                        },
                        move || {
                            if recovery.get() {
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
                    .items_start()
                    .gap(px(10.0))
                    .child(view().flex_1().min_w(px(0.0)).child(number_field(
                        t!("monitor.notify_duration").to_string(),
                        duration,
                        || false,
                        None,
                    )))
                    .child(view().flex_1().min_w(px(0.0)).child(number_field(
                        t!("monitor.notify_repeat").to_string(),
                        repeat,
                        || false,
                        None,
                    ))),
            )
            .child(
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(switch_row(
                        t!("monitor.notify_quiet").to_string(),
                        quiet_enabled,
                        || false,
                    ))
                    .child(status_badge(
                        move || {
                            if quiet_enabled.get() {
                                t!("monitor.notify_quiet_on").to_string()
                            } else {
                                t!("monitor.notify_quiet_off").to_string()
                            }
                        },
                        move || {
                            if quiet_enabled.get() {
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
                    .items_start()
                    .gap(px(10.0))
                    .child(view().flex_1().min_w(px(0.0)).child(field_group(
                        t!("monitor.notify_quiet_start").to_string(),
                        text_field("23:00".to_string(), quiet_start, move |value| {
                            quiet_start.set(value)
                        }),
                        None,
                    )))
                    .child(view().flex_1().min_w(px(0.0)).child(field_group(
                        t!("monitor.notify_quiet_end").to_string(),
                        text_field("07:00".to_string(), quiet_end, move |value| {
                            quiet_end.set(value)
                        }),
                        None,
                    )))
                    .child(view().flex_1().min_w(px(0.0)).child(number_field(
                        t!("monitor.notify_daily_limit").to_string(),
                        daily_limit,
                        || false,
                        None,
                    ))),
            )
            .child(
                text(t!("monitor.notify_rules_hint"))
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            )
    };

    let channels_panel = move || {
        let save_form_state = save_form_state.clone();
        let draft_test_state = draft_test_state.clone();
        let reset_state = reset_state.clone();
        let kind_items: Vec<SelectItem> = NOTIFY_KINDS
            .into_iter()
            .map(|kind| SelectItem::new(kind, notify_kind_label(kind)))
            .collect();
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(6.0))
                    .child(when(
                        move || channels.get().is_empty(),
                        move || {
                            empty_state(
                                t!("monitor.notify_channels_empty"),
                                Some(t!("core3_monitor_notify_channels_empty_desc")),
                                None,
                            )
                        },
                    ))
                    .child(dynamic({
                        let rows_state = channel_rows_state.clone();
                        move || {
                            let list = channels.get();
                            let mut col = view().w_full().flex_col().gap(px(6.0));
                            for index in 0..list.len() {
                                col = col.child(channel_row(rows_state.clone(), index));
                            }
                            col
                        }
                    })),
            )
            .child(dynamic(move || {
                draft_notice
                    .get()
                    .map(|msg| inline_alert(msg, || Tone::Warning))
            }))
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
                                    .text_color(move || theme().foreground),
                            )
                            .child(when(
                                move || editing.get() >= 0,
                                move || {
                                    status_badge(t!("monitor.notify_editing"), || Tone::Warning)
                                },
                            )),
                    )
                    .child(field_group(
                        t!("monitor.notify_channel_name").to_string(),
                        text_field(
                            t!("core6_monitor_notify_name_hint"),
                            form_name,
                            move |value| form_name.set(value),
                        )
                        .readonly(blocked),
                        None,
                    ))
                    .child(field_group(
                        t!("monitor.notify_channel_kind").to_string(),
                        choice_field(
                            t!("monitor.notify_channel_kind").to_string(),
                            kind_items,
                            move || SharedString::from(form_kind.get()),
                            move |picked: SharedString| form_kind.set(picked.to_string()),
                        ),
                        None,
                    ))
                    .child(field_group(
                        t!("monitor.notify_channel_url").to_string(),
                        text_field("https://...".to_string(), form_url, move |value| {
                            form_url.set(value)
                        }),
                        Some(t!("monitor.notify_channel_url_hint").to_string()),
                    ))
                    .child(field_group(
                        t!("monitor.notify_channel_token").to_string(),
                        text_field("token / key".to_string(), form_token, move |value| {
                            form_token.set(value)
                        }),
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
                                blocked,
                                move || save_form_state.notify_save_channel(),
                            ))
                            .child(button_secondary_state(
                                busy_label(
                                    t!("monitor.notify_test_draft"),
                                    t!("core5_testing"),
                                    move || testing.get(),
                                ),
                                blocked,
                                move || draft_test_state.notify_test_draft(),
                            ))
                            .child(button_secondary_state(
                                t!("monitor.notify_reset_form"),
                                move || saving.get(),
                                move || reset_state.notify_reset_form(),
                            )),
                    ),
            )
    };

    let events_panel = move || {
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(
                text(t!("monitor.notify_events_title"))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().card_foreground),
            )
            .child(when(
                move || loaded.get() && events.with(Vec::is_empty),
                move || {
                    empty_state(
                        t!("monitor.notify_events_empty"),
                        Some(t!("core3_monitor_notify_events_empty_desc")),
                        None,
                    )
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
    };

    let panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .child(dynamic(move || match tab.get() {
            NotifyTab::Policy => policy_panel().into_element(),
            NotifyTab::Channels => channels_panel().into_element(),
            NotifyTab::Events => events_panel().into_element(),
        }));

    let panel_header = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(when(
            move || loading.get(),
            || loading_state(t!("core5_monitor_notify_loading")),
        ))
        .child(when(
            move || !loading.get() && !loaded.get() && error.with(Option::is_some),
            move || {
                let retry = retry.clone();
                button_secondary_state(
                    t!("common.retry"),
                    move || loading.get(),
                    move || retry.refresh_notify(),
                )
            },
        ))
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
        ));
    let footer = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(button_secondary_state(
            t!("monitor.notify_cancel"),
            move || saving.get() || testing.get(),
            move || close_state.close_notify_modal(),
        ))
        .child(button_primary_state(
            busy_label(t!("monitor.notify_save"), t!("core5_saving"), move || {
                saving.get()
            }),
            blocked,
            move || final_save_state.notify_save(),
        ));
    let tabs = move || {
        vec![
            ModuleTab::new(NotifyTab::Policy, t!("monitor.tab_rules")),
            ModuleTab::new(NotifyTab::Channels, t!("monitor.tab_channels")),
            ModuleTab::new(NotifyTab::Events, t!("monitor.tab_events")),
        ]
    };
    modal_tabs_frame(
        ModalTabsFrame::new(
            t!("monitor.notify_title"),
            780.0,
            560.0,
            on_close,
            tabs,
            move || Some(tab.get()),
            move |next| tab.set(next),
            panel,
        )
        .panel_header(panel_header)
        .footer(footer),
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
                            .map(|channel| channel.name.clone())
                            .unwrap_or_default()
                    })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
                )
                .child(status_badge(
                    move || {
                        channels
                            .get()
                            .get(index)
                            .map(|channel| notify_kind_label(&channel.kind))
                            .unwrap_or_default()
                    },
                    || Tone::Info,
                ))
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
                            Tone::Danger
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
                    move || saving.get() || testing.get(),
                    move || toggle_state.notify_toggle_channel(index),
                ))
                .child(button_secondary_state(
                    t!("monitor.notify_edit"),
                    move || saving.get() || testing.get(),
                    move || edit_state.notify_edit_channel(index),
                ))
                .child(button_secondary_state(
                    busy_label(t!("monitor.notify_test"), t!("core5_testing"), move || {
                        testing.get()
                    }),
                    move || saving.get() || testing.get(),
                    move || test_state.notify_test_channel(index),
                ))
                .child(button_danger_outline(
                    t!("core5_monitor_remove_draft"),
                    move || saving.get() || testing.get(),
                    move || remove_state.notify_remove_channel(index),
                )),
        )
}

fn event_row(event: NotifyEvent) -> impl IntoElement {
    let resolved = event.event == "resolved";
    let action = if resolved {
        t!("monitor.notify_event_resolved").to_string()
    } else {
        t!("monitor.notify_event_firing").to_string()
    };
    let tone = if resolved {
        Tone::Success
    } else {
        Tone::Danger
    };
    let line = t!(
        "core6_monitor_notify_event_line",
        time = crate::pages::format_datetime_utc8(event.ts.max(0) as u64 * 1000),
        kind = alert_kind_label(&event.kind),
        value = format!("{:.1}", event.value),
        threshold = format!("{:.1}", event.threshold),
    );
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(status_badge(action, move || tone))
        .child(
            text(SharedString::from(line))
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(delivery_badges(event.sent, event.failed))
}

fn delivery_badges(sent: i64, failed: i64) -> View {
    ui_layout::action_group()
        .child(status_badge(
            t!("core6_monitor_delivered", count = sent),
            move || {
                if sent > 0 { Tone::Success } else { Tone::Muted }
            },
        ))
        .child(status_badge(
            t!("core6_monitor_delivery_failed", count = failed),
            move || {
                if failed > 0 {
                    Tone::Danger
                } else {
                    Tone::Muted
                }
            },
        ))
}

const MONITOR_TABS: [(&str, &str); 4] = [
    ("live", "monitor.tab_live"),
    ("history", "monitor.tab_history"),
    ("daily", "monitor.tab_run_daily"),
    ("alerts", "monitor.tab_alert_center"),
];

const ALERT_CENTER_TABS: [(&str, &str); 3] = [
    ("list", "monitor.alert_tab_list"),
    ("settings", "monitor.alert_tab_settings"),
    ("logs", "monitor.alert_tab_logs"),
];

/// 告警日志中展示的发送成功/失败与原因，直接来自现有事件与通知事件数据。
fn event_delivery_reason(event: &AlertEventItem) -> String {
    let mut parts = Vec::new();
    if event.failed > 0 {
        let reason = serde_json::from_str::<serde_json::Value>(&event.detail)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .or_else(|| value.get("reason"))
                    .or_else(|| value.get("failed_reason"))
                    .or_else(|| value.get("delivery_errors"))
                    .and_then(|item| item.as_str().map(str::to_string))
            })
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| event.message.clone());
        parts.push(t!("monitor.logs_failed_reason", reason = reason).to_string());
    } else if event.sent > 0 {
        parts.push(t!("monitor.logs_delivered_ok").to_string());
    } else {
        parts.push(t!("monitor.logs_not_sent").to_string());
    }
    let detail = event.detail.trim();
    if !detail.is_empty() && !matches!(detail, "{}" | "null") && detail.len() <= 240 {
        parts.push(detail.to_string());
    }
    parts.join(" · ")
}

fn metric_label(metric: &str) -> String {
    match metric {
        "cpu" => t!("monitor.metric_cpu").to_string(),
        "mem" => t!("monitor.metric_mem").to_string(),
        "disk" => t!("monitor.metric_disk").to_string(),
        "net" => t!("monitor.metric_net").to_string(),
        "load" => t!("monitor.metric_load").to_string(),
        "process" => t!("monitor.metric_process").to_string(),
        other => other.to_string(),
    }
}

fn metric_unit(metric: &str) -> &'static str {
    match metric {
        "cpu" | "mem" | "disk" | "process" => "%",
        "net" => " KB/s",
        _ => "",
    }
}

fn operator_label(operator: &str) -> String {
    if operator == "lt" {
        t!("monitor.operator_lt").to_string()
    } else {
        t!("monitor.operator_gt").to_string()
    }
}

fn level_label(level: &str) -> String {
    match level {
        "info" => t!("monitor.level_info").to_string(),
        "critical" => t!("monitor.level_critical").to_string(),
        _ => t!("monitor.level_warning").to_string(),
    }
}

fn level_tone(level: &str) -> Tone {
    match level {
        "info" => Tone::Info,
        "critical" => Tone::Danger,
        _ => Tone::Warning,
    }
}

fn channel_kind_label(kind: &str) -> String {
    match kind {
        "smtp" => t!("monitor.channel_kind_smtp").to_string(),
        "webhook" => t!("monitor.channel_kind_webhook").to_string(),
        "dashboard" => t!("monitor.channel_kind_dashboard").to_string(),
        other => other.to_string(),
    }
}

fn event_status_label(status: &str) -> String {
    match status {
        "resolved" => t!("monitor.events_status_resolved").to_string(),
        "acknowledged" => t!("monitor.events_status_acknowledged").to_string(),
        _ => t!("monitor.events_status_open").to_string(),
    }
}

/// 一个原生页签（选中态由 `tabs()` 的语义与 `theme()` 呈现）。
fn page_tab(
    label: impl Into<SharedString>,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    let label = label.into();
    tab()
        .selected(selected)
        .on_press(move |_: &()| on_press())
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if selected() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn tab_bar(
    state: MonitorState,
    history_enabled: Memo<bool>,
    panel_ref: ElementRef,
) -> impl IntoElement {
    let current = state.tab;
    let mut items = vec![ModuleTab::new("live", t!("monitor.tab_live"))];
    if history_enabled.get() {
        for (key, label_key) in MONITOR_TABS.into_iter().skip(1) {
            items.push(ModuleTab::new(key, t!(label_key)));
        }
    }
    module_tabs(
        t!("monitor.tabs_label"),
        panel_ref,
        items,
        move || {
            let active = current.get();
            MONITOR_TABS
                .iter()
                .map(|(k, _)| *k)
                .find(|k| *k == active.as_ref())
        },
        move |key| state.set_tab(key),
    )
}

fn rule_row(state: MonitorState, rule: AlertRuleItem) -> View {
    let id = rule.id;
    let name = rule.name.clone();
    let metric_text = metric_label(&rule.metric);
    let condition = format!(
        "{} {}{}",
        operator_label(&rule.operator),
        trim_number(rule.threshold),
        metric_unit(&rule.metric)
    );
    let duration_text = t!("monitor.rules_duration_value", secs = rule.duration_sec).to_string();
    let level_text = level_label(&rule.level);
    let level_tone_value = level_tone(&rule.level);
    let enabled = rule.enabled;
    let enabled_text = if enabled {
        t!("monitor.rules_enabled").to_string()
    } else {
        t!("monitor.rules_disabled").to_string()
    };
    let enabled_tone = if enabled { Tone::Success } else { Tone::Danger };
    let channels = state.channels;
    let channel_ids = rule.channels.clone();
    let edit_rule = rule.clone();
    let toggle_state = state.clone();
    let edit_state = state.clone();
    let delete_state = state.clone();
    let saving = state.rule_saving;
    let loading = state.rules_loading;
    let busy = move || saving.get() || loading.get();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(name)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(
                    move || level_text.clone(),
                    move || level_tone_value,
                ))
                .child(status_badge(
                    move || enabled_text.clone(),
                    move || enabled_tone,
                ))
                .child(status_badge(
                    if enabled {
                        t!("monitor.task_running")
                    } else {
                        t!("monitor.task_stopped")
                    },
                    move || enabled_tone,
                )),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(metric_text, || Tone::Info))
                .child(
                    text(format!("{condition} · {duration_text}"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            text(move || {
                let list = channels.get();
                if channel_ids.is_empty() {
                    return t!("monitor.rules_no_channels").to_string();
                }
                channel_ids
                    .iter()
                    .map(|id| {
                        list.iter()
                            .find(|channel| channel.id == *id)
                            .map(|channel| channel.name.clone())
                            .unwrap_or_else(|| format!("#{id}"))
                    })
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(button_secondary_state(
                    busy_label(t!("monitor.rules_toggle"), t!("infra4_processing"), busy),
                    busy,
                    move || toggle_state.toggle_rule(id),
                ))
                .child(button_secondary_state(
                    t!("monitor.rules_edit"),
                    busy,
                    move || edit_state.open_rule_modal(Some(edit_rule.clone())),
                ))
                .child(button_danger_outline(
                    t!("monitor.rules_delete"),
                    busy,
                    move || delete_state.delete_rule(id),
                ))
                .child(copy_button(t!("core5_monitor_rule_id"), move || {
                    id.to_string().into()
                })),
        )
}

fn rules_tab(state: MonitorState, _wide: Memo<bool>) -> View {
    let new_state = state.clone();
    let empty_new_state = state.clone();
    let list_state = state.clone();
    let rules = state.rules;
    let loading = state.rules_loading;
    let error = state.rules_error;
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
                .child(section_title("monitor.rules_title"))
                .child(button_primary_state(
                    t!("monitor.rules_new").to_string(),
                    || false,
                    move || new_state.open_rule_modal(None),
                )),
        )
        .child(
            text(t!("monitor.rules_hint"))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(dynamic(move || {
            let list = rules.get();
            if list.is_empty() {
                return None;
            }
            let enabled = list.iter().filter(|rule| rule.enabled).count();
            let disabled = list.len().saturating_sub(enabled);
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(status_badge(
                        format!("{} {}", t!("monitor.rules_enabled"), enabled),
                        || Tone::Success,
                    ))
                    .child(status_badge(
                        format!("{} {}", t!("monitor.rules_disabled"), disabled),
                        move || {
                            if disabled > 0 {
                                Tone::Danger
                            } else {
                                Tone::Muted
                            }
                        },
                    )),
            )
        }))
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
            move || loading.get() && rules.get().is_empty(),
            move || loading_state(t!("monitor.rules_loading")),
        ))
        .child(when(
            move || !loading.get() && rules.get().is_empty(),
            move || {
                let create_state = empty_new_state.clone();
                card().child(empty_state(
                    t!("monitor.rules_empty"),
                    Some(t!("core3_monitor_rules_empty_desc")),
                    Some(
                        button_primary_state(
                            t!("monitor.rules_new"),
                            || false,
                            move || create_state.open_rule_modal(None),
                        )
                        .into_element(),
                    ),
                ))
            },
        ))
        .child(dynamic(move || {
            let list = rules.get();
            let mut col = view().w_full().min_w(px(0.0)).flex_col().gap(px(8.0));
            for rule in list {
                col = col.child(rule_row(list_state.clone(), rule));
            }
            col
        }))
}

fn channel_summary(channel: &AlertChannelItem) -> String {
    match channel.kind.as_str() {
        "smtp" => format!(
            "{}:{} · {} → {}",
            channel.config.host, channel.config.port, channel.config.user, channel.config.to
        ),
        "webhook" => channel.config.url.clone(),
        _ => t!("monitor.channels_dashboard_hint").to_string(),
    }
}

fn alert_channel_row(state: MonitorState, channel: AlertChannelItem) -> View {
    let id = channel.id;
    let name = channel.name.clone();
    let kind_text = channel_kind_label(&channel.kind);
    let summary = channel_summary(&channel);
    let password_text = if channel.has_password {
        t!("monitor.channels_password_set").to_string()
    } else {
        t!("monitor.channels_password_empty").to_string()
    };
    let enabled = channel.enabled;
    let enabled_text = if enabled {
        t!("monitor.rules_enabled").to_string()
    } else {
        t!("monitor.rules_disabled").to_string()
    };
    let has_password = channel.has_password;
    let enabled_tone = if enabled { Tone::Success } else { Tone::Danger };
    let testing = state.channel_testing;
    let saving = state.channel_saving;
    let loading = state.channels_loading;
    let busy = move || saving.get() || testing.get() != 0 || loading.get();
    let toggle_state = state.clone();
    let edit_state = state.clone();
    let test_state = state.clone();
    let delete_state = state.clone();
    let edit_channel = channel.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(name)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(kind_text, || Tone::Info))
                .child(status_badge(
                    move || enabled_text.clone(),
                    move || enabled_tone,
                )),
        )
        .child(with_text_tooltip(
            ui_layout::td_muted(summary.clone()),
            summary,
        ))
        .child(status_badge(password_text, move || {
            if has_password {
                Tone::Info
            } else {
                Tone::Muted
            }
        }))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(button_secondary_state(
                    busy_label(
                        t!("monitor.channels_toggle"),
                        t!("infra4_processing"),
                        move || saving.get() || loading.get(),
                    ),
                    busy,
                    move || toggle_state.toggle_channel(id),
                ))
                .child(button_secondary_state(
                    t!("monitor.channels_edit"),
                    busy,
                    move || edit_state.open_channel_modal(Some(edit_channel.clone())),
                ))
                .child(button_secondary_state(
                    busy_label(
                        t!("monitor.channels_test"),
                        t!("core5_testing"),
                        move || testing.get() == id,
                    ),
                    busy,
                    move || test_state.test_channel(id),
                ))
                .child(button_danger_outline(
                    t!("monitor.channels_delete"),
                    busy,
                    move || delete_state.delete_channel(id),
                ))
                .child(copy_button(t!("core5_monitor_channel_id"), move || {
                    id.to_string().into()
                })),
        )
}

fn channels_tab(state: MonitorState, _wide: Memo<bool>) -> View {
    let new_state = state.clone();
    let empty_new_state = state.clone();
    let list_state = state.clone();
    let channels = state.channels;
    let loading = state.channels_loading;
    let error = state.channels_error;
    let result = state.channel_test_result;
    let result_ok = state.channel_test_ok;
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
                .child(section_title("monitor.channels_title"))
                .child(button_primary_state(
                    t!("monitor.channels_new").to_string(),
                    || false,
                    move || new_state.open_channel_modal(None),
                )),
        )
        .child(
            text(t!("monitor.channels_hint"))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(dynamic(move || {
            let list = channels.get();
            if list.is_empty() {
                return None;
            }
            let enabled = list.iter().filter(|channel| channel.enabled).count();
            let disabled = list.len().saturating_sub(enabled);
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(status_badge(
                        format!("{} {}", t!("monitor.rules_enabled"), enabled),
                        || Tone::Success,
                    ))
                    .child(status_badge(
                        format!("{} {}", t!("monitor.rules_disabled"), disabled),
                        move || {
                            if disabled > 0 {
                                Tone::Danger
                            } else {
                                Tone::Muted
                            }
                        },
                    )),
            )
        }))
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
        .child(when(
            move || loading.get() && channels.get().is_empty(),
            move || loading_state(t!("monitor.channels_loading")),
        ))
        .child(when(
            move || !loading.get() && channels.get().is_empty(),
            move || {
                let create_state = empty_new_state.clone();
                card().child(empty_state(
                    t!("monitor.channels_empty"),
                    Some(t!("core3_monitor_channels_empty_desc")),
                    Some(
                        button_primary_state(
                            t!("monitor.channels_new"),
                            || false,
                            move || create_state.open_channel_modal(None),
                        )
                        .into_element(),
                    ),
                ))
            },
        ))
        .child(dynamic(move || {
            let list = channels.get();
            let mut col = view().w_full().min_w(px(0.0)).flex_col().gap(px(8.0));
            for channel in list {
                col = col.child(alert_channel_row(list_state.clone(), channel));
            }
            col
        }))
}

fn alert_event_row(state: MonitorState, event: AlertEventItem) -> View {
    let id = event.id;
    let metric = if event.metric.is_empty() {
        event.kind.clone()
    } else {
        event.metric.clone()
    };
    let metric_text = metric_label(&metric);
    let level_text = level_label(&event.level);
    let level_tone_value = level_tone(&event.level);
    let status_text = event_status_label(&event.status);
    let status_tone = match event.status.as_str() {
        "resolved" => Tone::Success,
        "acknowledged" => Tone::Warning,
        _ => Tone::Danger,
    };
    let can_ack = event.status == "open";
    let rule_name = if event.rule_name.is_empty() {
        format!("#{}", event.rule_id.unwrap_or(0))
    } else {
        event.rule_name.clone()
    };
    let time = crate::pages::format_datetime_utc8(event.ts.max(0) as u64 * 1000);
    let value_text = format!("{:.1}{}", event.value, metric_unit(&metric));
    let threshold_text = format!("{:.1}{}", event.threshold, metric_unit(&metric));
    let message = event.message.clone();
    let delivery = delivery_badges(event.sent, event.failed);
    let ack_state = state.clone();
    let delete_state = state.clone();
    let acknowledging = state.event_acknowledging;
    let loading = state.events_loading;
    let busy = move || acknowledging.with(Option::is_some) || loading.get();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(5.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(status_badge(
                    move || level_text.clone(),
                    move || level_tone_value,
                ))
                .child(
                    text(rule_name)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(
                    move || status_text.clone(),
                    move || status_tone,
                ))
                .child(
                    text(time)
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(metric_text, || Tone::Info))
                .child(
                    text(format!("{value_text} / {threshold_text}"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(with_text_tooltip(ui_layout::td(message.clone()), message))
        .child(delivery)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(when(
                    move || can_ack,
                    move || {
                        let ack_state = ack_state.clone();
                        button_secondary_state(
                            busy_label(
                                t!("monitor.events_ack"),
                                t!("infra4_processing"),
                                move || acknowledging.get() == Some(id),
                            ),
                            busy,
                            move || ack_state.ack_event(id),
                        )
                    },
                ))
                .child(button_danger_outline(
                    t!("monitor.events_delete"),
                    busy,
                    move || delete_state.delete_event(id),
                ))
                .child(copy_button(t!("core5_event_id"), move || {
                    id.to_string().into()
                })),
        )
}

const SNAPSHOT_COL_NAME: f32 = 160.0;
const SNAPSHOT_COL_PID: f32 = 96.0;
const SNAPSHOT_COL_PCT: f32 = 120.0;
const SNAPSHOT_COL_COMMAND_MIN: f32 = 200.0;
const SNAPSHOT_TABLE_H: f32 = 352.0;
const MAX_SNAPSHOT_POINTS: usize = 20;

#[derive(Clone, Debug, PartialEq)]
struct SnapshotProcRow {
    pid: i64,
    name: String,
    cpu: f64,
    mem: f64,
    cmd: String,
}

#[derive(Clone, Debug, PartialEq)]
struct SnapshotTimePoint {
    ts: i64,
    peak_cpu: f64,
    procs: Vec<SnapshotProcRow>,
    from_history: bool,
}

/// 合并定时快照（含完整命令行）与所选历史区间内的采样帧，按时间倒序去重。
fn build_snapshot_points(
    history: &[HistoryPoint],
    snapshots: &[SnapshotGroup],
) -> Vec<SnapshotTimePoint> {
    let mut by_ts: BTreeMap<i64, SnapshotTimePoint> = BTreeMap::new();
    for point in history
        .iter()
        .rev()
        .filter(|point| !point.top_procs.is_empty())
        .take(8)
    {
        let peak_cpu = point
            .top_procs
            .iter()
            .map(|proc_info| proc_info.cpu_pct)
            .fold(0.0_f64, f64::max);
        by_ts.insert(
            point.ts,
            SnapshotTimePoint {
                ts: point.ts,
                peak_cpu,
                procs: point
                    .top_procs
                    .iter()
                    .map(|proc_info| SnapshotProcRow {
                        pid: proc_info.pid as i64,
                        name: proc_info.name.clone(),
                        cpu: proc_info.cpu_pct,
                        mem: proc_info.mem_pct,
                        cmd: String::new(),
                    })
                    .collect(),
                from_history: true,
            },
        );
    }
    for group in snapshots.iter().filter(|group| !group.procs.is_empty()) {
        let peak_cpu = group
            .procs
            .iter()
            .map(|proc_info| proc_info.cpu)
            .fold(0.0_f64, f64::max);
        by_ts.insert(
            group.ts,
            SnapshotTimePoint {
                ts: group.ts,
                peak_cpu,
                procs: group
                    .procs
                    .iter()
                    .map(|proc_info| SnapshotProcRow {
                        pid: proc_info.pid,
                        name: proc_info.name.clone(),
                        cpu: proc_info.cpu,
                        mem: proc_info.mem,
                        cmd: proc_info.cmd.clone(),
                    })
                    .collect(),
                from_history: false,
            },
        );
    }
    let mut points: Vec<SnapshotTimePoint> = by_ts.into_values().collect();
    points.sort_by(|a, b| b.ts.cmp(&a.ts));
    points.truncate(MAX_SNAPSHOT_POINTS);
    points
}

fn snapshot_clock(ts: i64) -> String {
    let full = crate::pages::format_datetime_utc8(ts.max(0) as u64 * 1000);
    full.rsplit(' ').next().unwrap_or(full.as_str()).to_string()
}

fn snapshot_time_chip(
    item: ReadSignal<SnapshotTimePoint>,
    selected: Signal<Option<i64>>,
    active: impl Fn() -> Option<i64> + Copy + 'static,
) -> impl IntoElement {
    button()
        .flex_none()
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if active() == Some(item.get().ts) {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if active() == Some(item.get().ts) {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .on_press(move || {
            let ts = item.get_untracked().ts;
            selected.set(Some(ts));
        })
        .child(
            text(move || {
                let point = item.get();
                let clock = snapshot_clock(point.ts);
                let cpu = format!("{:.1}%", point.peak_cpu);
                if point.from_history {
                    t!("monitor.snapshots_chip_history", time = clock, cpu = cpu).to_string()
                } else {
                    t!("monitor.snapshots_chip_snapshot", time = clock, cpu = cpu).to_string()
                }
            })
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || {
                if active() == Some(item.get().ts) {
                    theme().primary_foreground
                } else {
                    theme().foreground
                }
            }),
        )
}

fn snapshot_pct_cell(width: f32, label_key: &'static str, value: f64) -> impl IntoElement {
    let tone = usage_tone(value);
    table_cell()
        .w(px(width))
        .flex_none()
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(view().flex_1().min_w(px(0.0)).child(charts::meter(
                    t!(label_key),
                    move || value.clamp(0.0, 100.0),
                    5.0,
                )))
                .child(
                    view()
                        .w(px(44.0))
                        .flex_none()
                        .flex_row()
                        .justify_end()
                        .child(
                            text(format!("{value:.1}%"))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || tone_fg(tone)),
                        ),
                ),
        )
}

fn snapshot_proc_row(proc_info: SnapshotProcRow) -> impl IntoElement {
    let SnapshotProcRow {
        pid,
        name,
        cpu,
        mem,
        cmd,
    } = proc_info;
    let pid_text = pid.to_string();
    let cmd_copy = cmd.clone();
    let has_cmd = !cmd_copy.is_empty();
    let cmd_display = if cmd.is_empty() {
        "-".to_string()
    } else {
        cmd.clone()
    };
    let cmd_tip = if cmd.is_empty() {
        cmd_display.clone()
    } else {
        cmd.clone()
    };
    data_row()
        .child(
            table_cell()
                .w(px(SNAPSHOT_COL_NAME))
                .flex_none()
                .overflow_hidden()
                .child(with_text_tooltip(
                    text(name.clone())
                        .min_w(px(0.0))
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                    name,
                )),
        )
        .child(
            table_cell()
                .w(px(SNAPSHOT_COL_PID))
                .flex_none()
                .overflow_hidden()
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(ui_layout::td_mono(pid_text.clone())),
                        )
                        .child(copy_button(t!("monitor.snapshots_copy_pid"), move || {
                            SharedString::from(pid_text.clone())
                        })),
                ),
        )
        .child(snapshot_pct_cell(
            SNAPSHOT_COL_PCT,
            "monitor.snapshots_th_cpu",
            cpu,
        ))
        .child(snapshot_pct_cell(
            SNAPSHOT_COL_PCT,
            "monitor.snapshots_th_mem",
            mem,
        ))
        .child(
            table_cell()
                .flex_1()
                .min_w(px(SNAPSHOT_COL_COMMAND_MIN))
                .overflow_hidden()
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(with_text_tooltip(ui_layout::td_mono(cmd_display), cmd_tip).flex_1())
                        .child(when(
                            move || has_cmd,
                            move || {
                                let value = cmd_copy.clone();
                                copy_button(t!("monitor.snapshots_copy_command"), move || {
                                    SharedString::from(value.clone())
                                })
                            },
                        )),
                ),
        )
}

fn snapshots_card(state: MonitorState) -> View {
    let snapshots = state.snapshots;
    let history_points = state.history_visible;
    let loading = state.snapshots_loading;
    let history_loading = state.history_loading;
    let error = state.snapshots_error;
    let refresh_state = state.clone();
    let empty_refresh_state = state.clone();
    let points = computed(move || {
        history_points
            .with(|history| snapshots.with(|groups| build_snapshot_points(history, groups)))
    });
    let selected = signal::<Option<i64>>(None);
    let sort_cpu = signal(true);
    let selected_point = computed(move || {
        let list = points.get();
        if list.is_empty() {
            return None;
        }
        let wanted = selected.get();
        wanted
            .and_then(|ts| list.iter().find(|point| point.ts == ts).cloned())
            .or_else(|| list.first().cloned())
    });
    let active_ts = computed(move || selected_point.get().map(|point| point.ts));
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex_col()
        .gap(px(8.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(section_title("monitor.snapshots_title"))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            tabs()
                                .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                                .accessibility_label(t!("monitor.snapshots_sort_label"))
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(page_tab(
                                    t!("monitor.snapshots_sort_cpu"),
                                    move || sort_cpu.get(),
                                    move || sort_cpu.set(true),
                                ))
                                .child(page_tab(
                                    t!("monitor.snapshots_sort_mem"),
                                    move || !sort_cpu.get(),
                                    move || sort_cpu.set(false),
                                )),
                        )
                        .child(button_secondary_state(
                            busy_label(
                                t!("monitor.snapshots_refresh"),
                                t!("core5_refreshing"),
                                move || loading.get() || history_loading.get(),
                            ),
                            move || loading.get() || history_loading.get(),
                            move || {
                                refresh_state.refresh_snapshots();
                                refresh_state.refresh_history();
                            },
                        )),
                ),
        )
        .child(
            text(t!("monitor.snapshots_hint_merged"))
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
        .child(when(
            move || {
                (loading.get() || history_loading.get())
                    && points.with(Vec::is_empty)
                    && error.with(Option::is_none)
            },
            move || loading_state(t!("core3_monitor_snapshots_loading")),
        ))
        .child(when(
            move || {
                !loading.get()
                    && !history_loading.get()
                    && points.with(Vec::is_empty)
                    && error.with(Option::is_none)
            },
            move || {
                let refresh = empty_refresh_state.clone();
                empty_state(
                    t!("monitor.snapshots_empty"),
                    Some(t!("core3_monitor_snapshots_empty_desc")),
                    Some(
                        button_secondary_state(
                            t!("monitor.snapshots_refresh"),
                            move || loading.get() || history_loading.get(),
                            move || {
                                refresh.refresh_snapshots();
                                refresh.refresh_history();
                            },
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(when(
            move || !points.with(Vec::is_empty),
            move || {
                let active = move || active_ts.get();
                let chips = each(
                    move || points.get(),
                    |point: &SnapshotTimePoint| point.ts,
                    move |item, _| snapshot_time_chip(item, selected, active),
                );
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        scroll()
                            .horizontal()
                            .w_full()
                            .min_w(px(0.0))
                            .child(view().flex_row().items_center().gap(px(6.0)).child(chips)),
                    )
                    .child(dynamic(move || {
                        let point = selected_point.get()?;
                        let time =
                            crate::pages::format_datetime_utc8(point.ts.max(0) as u64 * 1000);
                        let (source_key, tone) = if point.from_history {
                            ("monitor.snapshots_source_history", Tone::Muted)
                        } else {
                            ("monitor.snapshots_source_snapshot", Tone::Info)
                        };
                        Some(
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    text(time)
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().foreground),
                                )
                                .child(status_badge(t!(source_key), move || tone))
                                .child(ui_layout::td_muted(t!(
                                    "monitor.snapshots_proc_count",
                                    count = point.procs.len()
                                ))),
                        )
                    }))
                    .child(
                        ui_layout::table_panel().child(
                            scroll().horizontal().w_full().min_w(px(0.0)).child(
                                table()
                                    .w_full()
                                    .min_w(px(720.0))
                                    .flex_col()
                                    .accessibility_label(t!("monitor.snapshots_table_label"))
                                    .child(
                                        table_header().w_full().child(
                                            head_row()
                                                .child(
                                                    table_head()
                                                        .w(px(SNAPSHOT_COL_NAME))
                                                        .flex_none()
                                                        .overflow_hidden()
                                                        .child(ui_layout::th(t!(
                                                            "monitor.snapshots_th_name"
                                                        ))),
                                                )
                                                .child(
                                                    table_head()
                                                        .w(px(SNAPSHOT_COL_PID))
                                                        .flex_none()
                                                        .overflow_hidden()
                                                        .child(ui_layout::th(t!(
                                                            "monitor.snapshots_th_pid"
                                                        ))),
                                                )
                                                .child(
                                                    table_head()
                                                        .w(px(SNAPSHOT_COL_PCT))
                                                        .flex_none()
                                                        .overflow_hidden()
                                                        .child(ui_layout::th(t!(
                                                            "monitor.snapshots_th_cpu"
                                                        ))),
                                                )
                                                .child(
                                                    table_head()
                                                        .w(px(SNAPSHOT_COL_PCT))
                                                        .flex_none()
                                                        .overflow_hidden()
                                                        .child(ui_layout::th(t!(
                                                            "monitor.snapshots_th_mem"
                                                        ))),
                                                )
                                                .child(
                                                    table_head()
                                                        .flex_1()
                                                        .min_w(px(SNAPSHOT_COL_COMMAND_MIN))
                                                        .overflow_hidden()
                                                        .child(ui_layout::th(t!(
                                                            "monitor.snapshots_th_command"
                                                        ))),
                                                ),
                                        ),
                                    )
                                    .child(
                                        scroll()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .h(px(SNAPSHOT_TABLE_H))
                                            .child(dynamic(move || {
                                                let mut body =
                                                    table_body().w_full().min_w(px(0.0)).flex_col();
                                                let Some(point) = selected_point.get() else {
                                                    return view()
                                                        .w_full()
                                                        .min_w(px(0.0))
                                                        .child(body);
                                                };
                                                let mut procs = point.procs;
                                                if sort_cpu.get() {
                                                    procs.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
                                                } else {
                                                    procs.sort_by(|a, b| b.mem.total_cmp(&a.mem));
                                                }
                                                if procs.is_empty() {
                                                    body = body.child(
                                                        view()
                                                            .w_full()
                                                            .min_w(px(0.0))
                                                            .px(px(12.0))
                                                            .py(px(16.0))
                                                            .child(
                                                                text(t!(
                                                                    "monitor.snapshots_point_empty"
                                                                ))
                                                                .text_size(px(12.0))
                                                                .text_color(move || {
                                                                    theme().muted_foreground
                                                                }),
                                                            ),
                                                    );
                                                } else {
                                                    body = body.children(
                                                        procs.into_iter().map(snapshot_proc_row),
                                                    );
                                                }
                                                view().w_full().min_w(px(0.0)).child(body)
                                            })),
                                    ),
                            ),
                        ),
                    )
            },
        ))
}

fn rule_modal(state: MonitorState) -> impl IntoElement {
    let open_state = state.clone();
    let save_state = state.clone();
    let cancel_state = state.clone();
    let chip_state = state.clone();
    let name = state.rule_form_name;
    let metric = state.rule_form_metric;
    let operator = state.rule_form_operator;
    let threshold = state.rule_form_threshold;
    let duration = state.rule_form_duration;
    let level = state.rule_form_level;
    let enabled = state.rule_form_enabled;
    let selected = state.rule_form_channels;
    let error = state.rule_form_error;
    let saving = state.rule_saving;
    let editing = state.rule_editing;
    let badge = if editing.get_untracked() > 0 {
        t!("dlgcore_edit")
    } else {
        t!("dlgcore_new")
    };
    let channels = state.channels;

    let metric_row = choice_field(
        t!("monitor.rules_field_metric").to_string(),
        key_items(&METRIC_OPTIONS),
        move || SharedString::from(metric.get()),
        move |picked: SharedString| metric.set(picked.to_string()),
    );

    let operator_row = choice_field(
        t!("monitor.rules_field_operator").to_string(),
        key_items(&OPERATOR_OPTIONS),
        move || SharedString::from(operator.get()),
        move |picked: SharedString| operator.set(picked.to_string()),
    );

    let level_row = choice_field(
        t!("monitor.rules_field_level").to_string(),
        key_items(&LEVEL_OPTIONS),
        move || SharedString::from(level.get()),
        move |picked: SharedString| level.set(picked.to_string()),
    );

    let on_close: Rc<dyn Fn()> = Rc::new(move || open_state.close_rule_modal());
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(field_group(
                    t!("monitor.rules_field_name").to_string(),
                    text_field(
                        t!("monitor.rules_name_placeholder").to_string(),
                        name,
                        move |value| name.set(value),
                    ),
                    None,
                ))
                .child(field_group(
                    t!("monitor.rules_field_metric").to_string(),
                    metric_row,
                    Some(t!("monitor.rules_metric_hint").to_string()),
                ))
                .child(field_group(
                    t!("monitor.rules_field_operator").to_string(),
                    operator_row,
                    None,
                ))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_start()
                        .gap(px(10.0))
                        .child(view().flex_1().min_w(px(0.0)).child(number_field(
                            t!("monitor.rules_field_threshold").to_string(),
                            threshold,
                            move || saving.get(),
                            None,
                        )))
                        .child(view().flex_1().min_w(px(0.0)).child(number_field(
                            t!("monitor.rules_field_duration").to_string(),
                            duration,
                            move || saving.get(),
                            Some(t!("monitor.rules_duration_hint").to_string()),
                        ))),
                )
                .child(field_group(
                    t!("monitor.rules_field_level").to_string(),
                    level_row,
                    None,
                ))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.0))
                        .child(switch_row(
                            t!("monitor.rules_enabled").to_string(),
                            enabled,
                            move || saving.get(),
                        ))
                        .child(status_badge(
                            move || {
                                if enabled.get() {
                                    t!("monitor.alerts_state_on").to_string()
                                } else {
                                    t!("monitor.alerts_state_off").to_string()
                                }
                            },
                            move || {
                                if enabled.get() {
                                    Tone::Success
                                } else {
                                    Tone::Danger
                                }
                            },
                        )),
                )
                .child(field_group(
                    t!("monitor.rules_field_channels").to_string(),
                    dynamic(move || {
                        let list = channels.get();
                        let mut row = toggle_group()
                            .axis(Some(nsh_core::geometry::Axis::Horizontal))
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0));
                        if list.is_empty() {
                            row = row.child(
                                text(t!("monitor.rules_no_channel_options"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                            );
                        } else {
                            for channel in list {
                                let id = channel.id;
                                let label = format!(
                                    "{} · {}",
                                    channel.name,
                                    channel_kind_label(&channel.kind)
                                );
                                let st = chip_state.clone();
                                let pressed = selected;
                                row = row.child(
                                    toggle()
                                        .pressed(move || pressed.get().contains(&id))
                                        .on_change(move |_: &bool| st.rule_toggle_channel(id))
                                        .h(px(26.0))
                                        .px(px(9.0))
                                        .flex_row()
                                        .items_center()
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(move || {
                                            if pressed.get().contains(&id) {
                                                theme().primary
                                            } else {
                                                theme().border
                                            }
                                        })
                                        .bg(move || {
                                            if pressed.get().contains(&id) {
                                                theme().primary
                                            } else {
                                                theme().background
                                            }
                                        })
                                        .child(text(label).text_size(px(11.5)).text_color(
                                            move || {
                                                if pressed.get().contains(&id) {
                                                    theme().primary_foreground
                                                } else {
                                                    theme().foreground
                                                }
                                            },
                                        )),
                                );
                            }
                        }
                        row
                    }),
                    Some(t!("monitor.rules_channels_hint").to_string()),
                )),
        )
        .child(when(
            move || error.get().is_some(),
            move || {
                inline_alert(
                    move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ));
    let footer = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(when(
            move || editing.get() > 0,
            move || status_badge(t!("monitor.notify_editing"), || Tone::Warning),
        ))
        .child(button_secondary_state(
            t!("monitor.alerts_cancel").to_string(),
            move || saving.get(),
            move || cancel_state.close_rule_modal(),
        ))
        .child(button_primary_state(
            busy_label(t!("monitor.alerts_save"), t!("core5_saving"), move || {
                saving.get()
            }),
            move || saving.get(),
            move || save_state.save_rule(),
        ));
    modal_frame(
        ModalFrame::new(t!("monitor.rule_modal_title"), 560.0, on_close, body)
            .badge(badge, Tone::Info)
            .footer(footer),
    )
}

fn channel_modal(state: MonitorState) -> impl IntoElement {
    let open_state = state.clone();
    let save_state = state.clone();
    let cancel_state = state.clone();
    let name = state.channel_form_name;
    let kind = state.channel_form_kind;
    let enabled = state.channel_form_enabled;
    let has_password = state.channel_form_has_password;
    let host = state.channel_form_host;
    let port = state.channel_form_port;
    let user = state.channel_form_user;
    let password = state.channel_form_password;
    let from = state.channel_form_from;
    let to = state.channel_form_to;
    let url = state.channel_form_url;
    let error = state.channel_form_error;
    let saving = state.channel_saving;
    let editing = state.channel_editing;
    let badge = if editing.get_untracked() > 0 {
        t!("dlgcore_edit")
    } else {
        t!("dlgcore_new")
    };
    let password_placeholder = if has_password.get_untracked() {
        t!("monitor.channels_password_keep").to_string()
    } else {
        t!("monitor.channels_password_placeholder").to_string()
    };

    let kind_row = choice_field(
        t!("monitor.channels_field_kind").to_string(),
        key_items(&CHANNEL_KIND_OPTIONS),
        move || SharedString::from(kind.get()),
        move |picked: SharedString| kind.set(picked.to_string()),
    );

    let on_close: Rc<dyn Fn()> = Rc::new(move || open_state.close_channel_modal());
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(field_group(
                    t!("monitor.channels_field_name").to_string(),
                    text_field(
                        t!("monitor.channels_name_placeholder").to_string(),
                        name,
                        move |value| name.set(value),
                    ),
                    None,
                ))
                .child(field_group(
                    t!("monitor.channels_field_kind").to_string(),
                    kind_row,
                    None,
                ))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.0))
                        .child(switch_row(
                            t!("monitor.rules_enabled").to_string(),
                            enabled,
                            move || saving.get(),
                        ))
                        .child(status_badge(
                            move || {
                                if enabled.get() {
                                    t!("monitor.alerts_state_on").to_string()
                                } else {
                                    t!("monitor.alerts_state_off").to_string()
                                }
                            },
                            move || {
                                if enabled.get() {
                                    Tone::Success
                                } else {
                                    Tone::Danger
                                }
                            },
                        )),
                )
                .child(when(
                    move || kind.get() == "smtp",
                    move || {
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .flex_wrap()
                                    .items_start()
                                    .gap(px(10.0))
                                    .child(view().flex_1().min_w(px(0.0)).child(field_group(
                                        t!("monitor.channels_field_host").to_string(),
                                        text_field(
                                            "smtp.example.com".to_string(),
                                            host,
                                            move |value| host.set(value),
                                        ),
                                        None,
                                    )))
                                    .child(view().flex_1().min_w(px(0.0)).child(number_field(
                                        t!("monitor.channels_field_port").to_string(),
                                        port,
                                        move || saving.get(),
                                        None,
                                    ))),
                            )
                            .child(field_group(
                                t!("monitor.channels_field_user").to_string(),
                                text_field("ops@example.com".to_string(), user, move |value| {
                                    user.set(value)
                                }),
                                None,
                            ))
                            .child(field_group(
                                t!("monitor.channels_field_password").to_string(),
                                password_field(
                                    password_placeholder.clone(),
                                    password,
                                    move |value| password.set(value),
                                ),
                                Some(t!("monitor.channels_password_hint").to_string()),
                            ))
                            .child(field_group(
                                t!("monitor.channels_field_from").to_string(),
                                text_field("ops@example.com".to_string(), from, move |value| {
                                    from.set(value)
                                }),
                                None,
                            ))
                            .child(field_group(
                                t!("monitor.channels_field_to").to_string(),
                                text_field(
                                    "a@example.com,b@example.com".to_string(),
                                    to,
                                    move |value| to.set(value),
                                ),
                                Some(t!("monitor.channels_to_hint").to_string()),
                            ))
                    },
                ))
                .child(when(
                    move || kind.get() == "webhook",
                    move || {
                        field_group(
                            t!("monitor.channels_field_url").to_string(),
                            text_field("https://...".to_string(), url, move |value| url.set(value)),
                            Some(t!("monitor.channels_url_hint").to_string()),
                        )
                    },
                ))
                .child(when(
                    move || kind.get() != "smtp" && kind.get() != "webhook",
                    move || {
                        text(t!("monitor.channels_dashboard_hint"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground)
                    },
                )),
        )
        .child(when(
            move || error.get().is_some(),
            move || {
                inline_alert(
                    move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ));
    let footer = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(when(
            move || editing.get() > 0,
            move || status_badge(t!("monitor.notify_editing"), || Tone::Warning),
        ))
        .child(button_secondary_state(
            t!("monitor.alerts_cancel").to_string(),
            move || saving.get(),
            move || cancel_state.close_channel_modal(),
        ))
        .child(button_primary_state(
            busy_label(t!("monitor.alerts_save"), t!("core5_saving"), move || {
                saving.get()
            }),
            move || saving.get(),
            move || save_state.save_channel(),
        ));
    modal_frame(
        ModalFrame::new(t!("monitor.channel_modal_title"), 560.0, on_close, body)
            .badge(badge, Tone::Info)
            .footer(footer),
    )
}

fn daily_io_row(
    kind: String,
    kind_tone: Tone,
    target: String,
    read: String,
    write: String,
    total: String,
) -> impl IntoElement {
    data_row()
        .child(
            table_cell()
                .flex_1()
                .min_w(px(180.0))
                .overflow_hidden()
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(status_badge(kind, move || kind_tone))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(with_text_tooltip(ui_layout::td(target.clone()), target)),
                        ),
                ),
        )
        .child(
            table_cell()
                .w(px(120.0))
                .flex_none()
                .overflow_hidden()
                .child(ui_layout::td_mono(read)),
        )
        .child(
            table_cell()
                .w(px(120.0))
                .flex_none()
                .overflow_hidden()
                .child(ui_layout::td_mono(write)),
        )
        .child(
            table_cell()
                .w(px(180.0))
                .flex_none()
                .overflow_hidden()
                .child(ui_layout::td_mono(total)),
        )
}

fn daily_io_table(latest: Signal<Option<Sample>>) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(section_title("monitor.daily_io_table_title"))
                .child(
                    view().flex_1().min_w(px(200.0)).child(
                        text(t!("monitor.daily_rate_hint"))
                            .text_size(px(11.5))
                            .text_color(move || theme().muted_foreground),
                    ),
                ),
        )
        .child(
            ui_layout::table_panel().child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    table()
                        .w_full()
                        .min_w(px(680.0))
                        .flex_col()
                        .accessibility_label(t!("monitor.daily_io_table_title"))
                        .child(
                            table_header().w_full().child(
                                head_row()
                                    .child(
                                        table_head()
                                            .flex_1()
                                            .min_w(px(180.0))
                                            .overflow_hidden()
                                            .child(ui_layout::th(t!(
                                                "monitor.daily_io_col_target"
                                            ))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(120.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .child(ui_layout::th(t!("monitor.daily_io_col_read"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(120.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .child(ui_layout::th(t!("monitor.daily_io_col_write"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(180.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .child(ui_layout::th(t!("monitor.daily_io_col_total"))),
                                    ),
                            ),
                        )
                        .child(dynamic(move || {
                            let mut body = table_body().w_full().min_w(px(0.0)).flex_col();
                            let mut count = 0_usize;
                            if let Some(sample) = latest.get() {
                                for disk in sample.disks {
                                    count += 1;
                                    body = body.child(daily_io_row(
                                        t!("monitor.daily_io_kind_disk").to_string(),
                                        Tone::Info,
                                        disk.device,
                                        fmt_kb_per_sec(disk.read_bytes_per_sec),
                                        fmt_kb_per_sec(disk.write_bytes_per_sec),
                                        format!(
                                            "{} / {}",
                                            fmt_bytes(disk.total_read_bytes),
                                            fmt_bytes(disk.total_write_bytes)
                                        ),
                                    ));
                                }
                                for net in sample.networks {
                                    count += 1;
                                    body = body.child(daily_io_row(
                                        t!("monitor.daily_io_kind_net").to_string(),
                                        Tone::Success,
                                        net.interface,
                                        fmt_kb_per_sec(net.rx_bytes_per_sec),
                                        fmt_kb_per_sec(net.tx_bytes_per_sec),
                                        format!(
                                            "{} / {}",
                                            fmt_bytes(net.total_rx_bytes),
                                            fmt_bytes(net.total_tx_bytes)
                                        ),
                                    ));
                                }
                            }
                            if count == 0 {
                                body = body.child(
                                    view()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .px(px(12.0))
                                        .py(px(16.0))
                                        .child(ui_layout::td_muted(t!("monitor.daily_io_empty"))),
                                );
                            }
                            view().w_full().min_w(px(0.0)).child(body)
                        })),
                ),
            ),
        )
}

/// 运行日报：汇总峰值、均值、告警次数与运行时长，数据全部来自现有历史/告警接口。
fn daily_report_view(state: MonitorState, wide: Memo<bool>) -> View {
    let hist = state.history_visible;
    let cfg_state = state.clone();
    let refresh_state = state.clone();
    let range = state.history_range;
    let history_loading = state.history_loading;
    let preset = state.history_preset;
    let custom_from = state.custom_from;
    let custom_to = state.custom_to;
    let summary_state = state.clone();
    let summary = computed(move || {
        let points = hist.get();
        let now = (nsh_core::time::unix_ms() / 1000.0) as i64;
        let window = match preset.get().as_ref() {
            "today" => Some(utc8_day_bounds(now)),
            "yesterday" => Some(utc8_day_bounds(now.saturating_sub(86_400))),
            "7d" => Some((now.saturating_sub(7 * 86_400), now.saturating_add(1))),
            "custom" => match (
                parse_utc8_datetime(&custom_from.get(), false),
                parse_utc8_datetime(&custom_to.get(), true),
            ) {
                (Some(a), Some(b)) => Some((a, b)),
                (Some(a), None) => Some((a, i64::MAX)),
                (None, Some(b)) => Some((i64::MIN, b)),
                (None, None) => None,
            },
            _ => None,
        };
        let recent = summary_state
            .alerts
            .get()
            .map(|data| data.recent)
            .unwrap_or_default();
        daily_summary(
            &points,
            &recent,
            &summary_state.events.get(),
            summary_state
                .latest
                .get()
                .map(|s| s.uptime_seconds)
                .unwrap_or(0),
            window,
        )
    });
    fn metric_card(
        label: String,
        value: impl IntoReactive<SharedString> + 'static,
        color: impl Fn() -> AdaptiveColor + Copy + 'static,
    ) -> View {
        card()
            .flex_1()
            .min_w(px(150.0))
            .flex_col()
            .gap(px(4.0))
            .child(ui_layout::td_muted(label))
            .child(
                text(value)
                    .font_family(crate::ui::mono_font)
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(move || color()),
            )
    }
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(section_title("monitor.tab_run_daily"))
                .child(
                    ui_layout::action_group()
                        .child(button_secondary_state(
                            t!("monitor.history_cfg_button"),
                            || false,
                            move || cfg_state.open_history_cfg_modal(),
                        ))
                        .child(button_secondary_state(
                            t!("monitor.history_export_csv"),
                            || false,
                            move || open_url(&history_export_url(range.get().as_ref(), "csv")),
                        ))
                        .child(button_secondary_state(
                            t!("common.refresh"),
                            move || history_loading.get(),
                            move || refresh_state.refresh_history_data(),
                        )),
                ),
        )
        .child(history_range_bar(state.clone()))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .child(metric_card(
                    t!("monitor.daily_peak_cpu"),
                    move || format!("{:.1}%", summary.get().peak_cpu),
                    move || daily_pct_color(summary.get().peak_cpu),
                ))
                .child(metric_card(
                    t!("monitor.daily_avg_cpu"),
                    move || format!("{:.1}%", summary.get().avg_cpu),
                    move || daily_pct_color(summary.get().avg_cpu),
                ))
                .child(metric_card(
                    t!("monitor.daily_peak_mem"),
                    move || format!("{:.1}%", summary.get().peak_mem),
                    move || daily_pct_color(summary.get().peak_mem),
                ))
                .child(metric_card(
                    t!("monitor.daily_avg_mem"),
                    move || format!("{:.1}%", summary.get().avg_mem),
                    move || daily_pct_color(summary.get().avg_mem),
                ))
                .child(metric_card(
                    t!("monitor.daily_alert_count"),
                    move || summary.get().alerts.to_string(),
                    move || daily_alert_color(summary.get().alerts),
                ))
                .child(metric_card(
                    t!("monitor.daily_uptime"),
                    move || summary.get().uptime.clone(),
                    move || theme().foreground,
                )),
        )
        .child(daily_io_table(state.latest))
        .child(when(
            move || wide.get(),
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .gap(px(12.0))
                    .items_stretch()
                    .child(history_card("monitor.history_cpu_title", hist, true))
                    .child(history_card("monitor.history_mem_title", hist, false))
            },
        ))
        .child(when(
            move || !wide.get(),
            move || {
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(12.0))
                    .child(history_card("monitor.history_cpu_title", hist, true))
                    .child(history_card("monitor.history_mem_title", hist, false))
            },
        ))
}

/// 告警通知中心：统一 `module_tabs` 组织「告警列表 / 告警设置 / 告警日志」三视图。
fn alert_center_view(state: MonitorState, wide: Memo<bool>) -> View {
    let current = state.alert_center_tab;
    let panel_ref = element_ref();
    let click = state.clone();
    let bar = module_tabs(
        t!("monitor.alert_center_label"),
        panel_ref,
        ALERT_CENTER_TABS
            .into_iter()
            .map(|(key, label_key)| ModuleTab::new(key, t!(label_key))),
        move || {
            let active = current.get();
            ALERT_CENTER_TABS
                .iter()
                .map(|(k, _)| *k)
                .find(|k| *k == active.as_ref())
        },
        move |key| click.set_alert_center_tab(key),
    );
    let list_state = state.clone();
    let settings_state = state.clone();
    let logs_state = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(bar)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .role(AccessibilityRole::TabPanel)
                .element_ref(&panel_ref)
                .child(dynamic(move || match current.get().as_ref() {
                    "settings" => alert_settings_view(settings_state.clone(), wide).into_element(),
                    "logs" => alert_logs_view(logs_state.clone()).into_element(),
                    _ => alert_list_view(list_state.clone()).into_element(),
                })),
        )
}

fn alert_list_view(state: MonitorState) -> View {
    let refresh_state = state.clone();
    let settings_state = state.clone();
    let events_state = state.clone();
    let alerts = state.alerts;
    let events = state.events;
    let error = state.events_error;
    let loading = state.events_loading;
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(ui_layout::toolbar(
            action_group().child(status_badge(
                move || {
                    let count = alerts.get().map(|data| data.active.len()).unwrap_or(0);
                    t!("monitor.alerts_active_banner", detail = count).to_string()
                },
                move || {
                    if alerts
                        .get()
                        .map(|data| !data.active.is_empty())
                        .unwrap_or(false)
                    {
                        Tone::Warning
                    } else {
                        Tone::Muted
                    }
                },
            )),
            action_group()
                .child(button_secondary_state(
                    t!("monitor.events_refresh"),
                    move || loading.get(),
                    move || refresh_state.refresh_events(),
                ))
                .child(button_secondary_state(
                    t!("monitor.alert_tab_settings"),
                    || false,
                    move || settings_state.set_alert_center_tab("settings"),
                )),
        ))
        .child(when(
            move || error.get().is_some(),
            move || {
                inline_alert(
                    move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ))
        .child(section_title("monitor.events_title"))
        .child(dynamic(move || {
            let list = events.get();
            if list.is_empty() {
                return Some(card().child(empty_state(
                    t!("monitor.events_empty"),
                    Some(t!("core3_monitor_events_empty_desc")),
                    None,
                )));
            }
            Some(
                view().w_full().flex_col().gap(px(8.0)).children(
                    list.into_iter()
                        .map(|event| alert_event_row(events_state.clone(), event)),
                ),
            )
        }))
}

fn alert_settings_view(state: MonitorState, wide: Memo<bool>) -> View {
    let notify_state = state.clone();
    let daily_limit = state.notify_daily_limit;
    let quiet_enabled = state.notify_quiet_enabled;
    let repeat_secs = state.notify_repeat;
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(rules_tab(state.clone(), wide))
        .child(
            card()
                .w_full()
                .flex_col()
                .gap(px(8.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(crate::ui_layout::td(t!("monitor.notify_title")))
                        .child(button_secondary_state(
                            t!("monitor.notify_button"),
                            || false,
                            move || notify_state.open_notify_modal(),
                        )),
                )
                .child(
                    action_group()
                        .child(status_badge(
                            move || t!("monitor.setting_daily_limit", limit = daily_limit.get()),
                            || Tone::Info,
                        ))
                        .child(status_badge(
                            move || {
                                if quiet_enabled.get() {
                                    t!("monitor.notify_quiet_on")
                                } else {
                                    t!("monitor.notify_quiet_off")
                                }
                            },
                            move || {
                                if quiet_enabled.get() {
                                    Tone::Info
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            move || t!("monitor.setting_repeat_secs", secs = repeat_secs.get()),
                            || Tone::Info,
                        )),
                )
                .child(inline_alert(t!("monitor.notify_rules_hint"), || Tone::Info)),
        )
        .child(channels_tab(state.clone(), wide))
}

fn alert_logs_view(state: MonitorState) -> View {
    let refresh_state = state.clone();
    let list_state = state.clone();
    let events = state.events;
    let notify_events = state.notify_events;
    let loading = state.events_loading;
    let notify_loading = state.notify_loading;
    let error = state.events_error;
    let status = state.events_status;
    let level = state.events_level;
    let metric = state.events_metric;
    let status_apply = state.clone();
    let level_apply = state.clone();
    let metric_apply = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(ui_layout::toolbar(
            action_group()
                .child(status_badge(
                    move || format!("{} {}", t!("monitor.events_title"), events.get().len()),
                    move || {
                        if events.get().is_empty() {
                            Tone::Muted
                        } else {
                            Tone::Info
                        }
                    },
                ))
                .child(status_badge(
                    move || {
                        format!(
                            "{} {}",
                            t!("monitor.notify_events_title"),
                            notify_events.get().len()
                        )
                    },
                    move || {
                        if notify_events.get().is_empty() {
                            Tone::Muted
                        } else {
                            Tone::Info
                        }
                    },
                )),
            action_group().child(button_secondary_state(
                t!("monitor.events_refresh"),
                move || loading.get() || notify_loading.get(),
                move || {
                    refresh_state.refresh_events();
                    refresh_state.refresh_notify();
                },
            )),
        ))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(140.0))
                        .max_w(px(220.0))
                        .child(choice_field(
                            t!("monitor.events_filter_status").to_string(),
                            key_items(&EVENT_STATUS_OPTIONS),
                            move || status.get(),
                            move |picked: SharedString| {
                                if let Some(value) = option_value(&EVENT_STATUS_OPTIONS, &picked) {
                                    status_apply.set_events_status(value);
                                }
                            },
                        )),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(140.0))
                        .max_w(px(220.0))
                        .child(choice_field(
                            t!("monitor.events_filter_level").to_string(),
                            key_items(&EVENT_LEVEL_OPTIONS),
                            move || level.get(),
                            move |picked: SharedString| {
                                if let Some(value) = option_value(&EVENT_LEVEL_OPTIONS, &picked) {
                                    level_apply.set_events_level(value);
                                }
                            },
                        )),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(140.0))
                        .max_w(px(220.0))
                        .child(choice_field(
                            t!("monitor.events_filter_metric").to_string(),
                            key_items(&EVENT_METRIC_OPTIONS),
                            move || metric.get(),
                            move |picked: SharedString| {
                                if let Some(value) = option_value(&EVENT_METRIC_OPTIONS, &picked) {
                                    metric_apply.set_events_metric(value);
                                }
                            },
                        )),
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
        .child(section_title("monitor.logs_delivery_title"))
        .child(dynamic(move || {
            let list = events.get();
            if list.is_empty() {
                return Some(card().child(empty_state(
                    t!("monitor.events_empty"),
                    Some(t!("core3_monitor_events_empty_desc")),
                    None,
                )));
            }
            Some(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(8.0))
                    .children(list.into_iter().map(|event| {
                        let reason = event_delivery_reason(&event);
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(4.0))
                            .child(alert_event_row(list_state.clone(), event))
                            .child(
                                text(reason)
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                    })),
            )
        }))
        .child(section_title("monitor.notify_events_title"))
        .child(dynamic(move || {
            let list = notify_events.get();
            if list.is_empty() {
                return Some(card().child(empty_state(
                    t!("monitor.notify_events_empty"),
                    None,
                    None,
                )));
            }
            Some(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(6.0))
                    .children(list.into_iter().map(event_row)),
            )
        }))
}

pub fn monitor_page_with_history(
    state: MonitorState,
    wide: Memo<bool>,
    history_enabled: Memo<bool>,
) -> impl IntoElement {
    state.ensure_connected();
    let hist_state = state.clone();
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
    let history_cfg_open = state.history_cfg_open;
    let rule_open = state.rule_open;
    let channel_open = state.channel_open;
    let tab = state.tab;
    let alert_state = state.clone();
    let notify_state = state.clone();
    let history_cfg_state = state.clone();
    let rule_modal_state = state.clone();
    let channel_modal_state = state.clone();
    let delete_confirm_state = state.clone();
    let delete_confirm_open = state.clone();
    let tab_state = state.clone();
    let live_state = state.clone();
    let history_state = state.clone();
    let daily_state = state.clone();
    let alert_center_state = state.clone();

    let content = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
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
        .child(when(
            move || history_enabled.get(),
            move || {
                hist_state.start_history();
                alert_banner(alerts)
            },
        ))
        .child(when(
            move || history_enabled.get() && notice.get().is_some(),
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
        .child({
            let panel_ref = element_ref();
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(12.0))
                .child(dynamic(move || {
                    tab_bar(tab_state.clone(), history_enabled, panel_ref)
                }))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(12.0))
                        .role(AccessibilityRole::TabPanel)
                        .element_ref(&panel_ref)
                        .child(when(
                            move || tab.get().as_ref() == "live",
                            move || {
                                let open_state = live_state.clone();
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_col()
                                    .gap(px(12.0))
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
                                                        .items_stretch()
                                                        .child(cpu_card(latest))
                                                        .child(memory_card(latest)),
                                                )
                                                .child(
                                                    view()
                                                        .w_full()
                                                        .min_w(px(0.0))
                                                        .flex_row()
                                                        .gap(px(12.0))
                                                        .items_stretch()
                                                        .child(trend_card(
                                                            latest,
                                                            cpu_hist,
                                                            "monitor.cpu_trend",
                                                            true,
                                                        ))
                                                        .child(trend_card(
                                                            latest,
                                                            mem_hist,
                                                            "monitor.mem_trend",
                                                            false,
                                                        )),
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
                                                .child(trend_card(
                                                    latest,
                                                    cpu_hist,
                                                    "monitor.cpu_trend",
                                                    true,
                                                ))
                                                .child(trend_card(
                                                    latest,
                                                    mem_hist,
                                                    "monitor.mem_trend",
                                                    false,
                                                ))
                                        },
                                    ))
                                    .child(when(
                                        move || history_enabled.get(),
                                        move || {
                                            let open_state = open_state.clone();
                                            view()
                                                .w_full()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .justify_end()
                                                .gap(px(8.0))
                                                .child(button_secondary_state(
                                                    t!("monitor.tab_alert_center"),
                                                    || false,
                                                    {
                                                        let os = open_state.clone();
                                                        move || os.set_tab("alerts")
                                                    },
                                                ))
                                                .child(button_secondary_state(
                                                    t!("monitor.alerts_button"),
                                                    || false,
                                                    move || open_state.open_alert_modal(),
                                                ))
                                        },
                                    ))
                                    .child(when(
                                        move || !history_enabled.get(),
                                        move || {
                                            inline_alert(
                                                t!("monitor.monitor_disabled_hint"),
                                                || Tone::Warning,
                                            )
                                        },
                                    ))
                                    .child(gpu_card(wide))
                                    .child(disks_card(latest))
                                    .child(filesystems_card(latest))
                                    .child(networks_card(latest))
                            },
                        ))
                        .child(when(
                            move || tab.get().as_ref() == "history",
                            move || {
                                let history_state = history_state.clone();
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_col()
                                    .gap(px(12.0))
                                    .child(when(
                                        move || history_enabled.get(),
                                        move || {
                                            view()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .flex_col()
                                                .gap(px(12.0))
                                                .child(history_section(history_state.clone(), wide))
                                                .child(snapshots_card(history_state.clone()))
                                        },
                                    ))
                                    .child(when(
                                        move || !history_enabled.get(),
                                        move || {
                                            inline_alert(
                                                t!("monitor.monitor_disabled_hint"),
                                                || Tone::Warning,
                                            )
                                        },
                                    ))
                            },
                        ))
                        .child(when(
                            move || tab.get().as_ref() == "daily",
                            move || daily_report_view(daily_state.clone(), wide),
                        ))
                        .child(when(
                            move || tab.get().as_ref() == "alerts",
                            move || alert_center_view(alert_center_state.clone(), wide),
                        )),
                )
        });

    view()
        .w_full()
        .min_w(px(0.0))
        .h_full()
        .flex_col()
        .child(page_shell(content))
        .child(when(
            move || alert_open.get(),
            move || alerts_modal(alert_state.clone()),
        ))
        .child(when(
            move || notify_open.get(),
            move || notify_modal(notify_state.clone()),
        ))
        .child(when(
            move || history_cfg_open.get(),
            move || history_cfg_modal(history_cfg_state.clone()),
        ))
        .child(when(
            move || rule_open.get(),
            move || rule_modal(rule_modal_state.clone()),
        ))
        .child(when(
            move || channel_open.get(),
            move || channel_modal(channel_modal_state.clone()),
        ))
        .child(dynamic(move || {
            delete_confirm_state
                .delete_confirm
                .get()
                .map(|target| delete_confirm_modal(delete_confirm_open.clone(), target))
        }))
}

fn delete_confirm_modal(state: MonitorState, target: DeleteTarget) -> impl IntoElement {
    let description = match target {
        DeleteTarget::Rule(id) => {
            let name = state
                .rules
                .with_untracked(|items| {
                    items
                        .iter()
                        .find(|item| item.id == id)
                        .map(|item| item.name.clone())
                })
                .unwrap_or_else(|| format!("#{id}"));
            t!("core5_monitor_delete_rule_scope", name = name)
        }
        DeleteTarget::Channel(id) => {
            let name = state
                .channels
                .with_untracked(|items| {
                    items
                        .iter()
                        .find(|item| item.id == id)
                        .map(|item| item.name.clone())
                })
                .unwrap_or_else(|| format!("#{id}"));
            t!("core5_monitor_delete_channel_scope", name = name)
        }
        DeleteTarget::Event(id) => t!("core5_monitor_delete_event_scope", id = id),
    };
    let confirm = state.delete_confirm;
    let error = state.delete_error;
    let pending = state.delete_busy;
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !pending.get_untracked() {
            confirm.set(None);
        }
    });
    let cancel = on_close.clone();
    let body = view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(inline_alert(description, || Tone::Warning))
        .child(dynamic(move || error.get().map(ui_layout::error_state)));
    let busy = move || pending.get();
    let footer = ui_layout::action_group()
        .child(button_secondary_state(
            t!("common.cancel"),
            busy,
            move || cancel(),
        ))
        .child(danger_confirm_button(
            t!("monitor.delete_confirm_btn"),
            t!("infra4_deleting"),
            busy,
            move || state.execute_delete(),
        ));
    modal_frame(
        ModalFrame::new(t!("monitor.delete_confirm_title"), 440.0, on_close, body)
            .badge(t!("chrome2_command_danger"), Tone::Danger)
            .footer(footer),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_buckets_keep_short_series_and_ignore_missing_memory() {
        assert!(history_buckets(&[], true).is_empty());
        let mut points = vec![HistoryPoint {
            cpu_percent: 97.0,
            ..Default::default()
        }];
        assert_eq!(history_buckets(&points, true), [97.0]);
        assert!(history_buckets(&points, false)[0].is_nan());
        points.resize(HISTORY_BARS * 2, HistoryPoint::default());
        points[0].mem_used_bytes = 4;
        points[0].mem_total_bytes = 8;
        points.last_mut().unwrap().cpu_percent = 100.0;
        let buckets = history_buckets(&points, true);
        assert_eq!(buckets.len(), HISTORY_BARS);
        assert_eq!(buckets[0], 48.5);
        assert_eq!(buckets[HISTORY_BARS - 1], 50.0);
        assert_eq!(history_buckets(&points, false)[0], 50.0);
    }

    #[test]
    fn gpu_formatting_preserves_missing_and_zero_readings() {
        assert_eq!(fmt_gpu_memory(Some(0), Some(8192)), "0 / 8192 MiB");
        assert_eq!(fmt_gpu_memory(None, Some(4096)), "-- / 4096 MiB");
        assert_eq!(fmt_gpu_memory(Some(256), None), "256 / -- MiB");
        assert_eq!(fmt_gpu_memory(None, None), "--");
        assert_eq!(fmt_gpu_power(None), "--");
        assert_eq!(fmt_gpu_power(Some(42.56)), "42.6 W");
        assert_eq!(fmt_gpu_power(Some(0.0)), "0.0 W");
    }

    #[test]
    fn gpu_memory_percentage_requires_a_total_and_caps_the_bar() {
        assert_eq!(gpu_memory_pct(Some(3), Some(8)), Some(37.5));
        assert_eq!(gpu_memory_pct(Some(0), Some(8)), Some(0.0));
        assert_eq!(gpu_memory_pct(Some(9), Some(8)), Some(100.0));
        assert_eq!(gpu_memory_pct(None, Some(8)), None);
        assert_eq!(gpu_memory_pct(Some(3), None), None);
        assert_eq!(gpu_memory_pct(Some(3), Some(0)), None);
    }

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
    fn history_config_defaults_and_range_validation() {
        let defaults: HistoryConfigData = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.persist_interval_secs, 5);
        assert_eq!(defaults.retention_days, 1);
        assert_eq!(parse_u32_range(" 5 ", 5, 300), Some(5));
        assert_eq!(parse_u32_range("300", 5, 300), Some(300));
        assert_eq!(parse_u32_range("4", 5, 300), None);
        assert_eq!(parse_u32_range("301", 5, 300), None);
        assert_eq!(parse_u32_range("1", 1, 30), Some(1));
        assert_eq!(parse_u32_range("30", 1, 30), Some(30));
        assert_eq!(parse_u32_range("0", 1, 30), None);
        assert_eq!(parse_u32_range("31", 1, 30), None);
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
    fn history_export_url_carries_selected_range_and_format() {
        let csv = history_export_url("6h", "csv");
        assert!(csv.ends_with("/api/v1/system/metrics/history/export?range=6h&format=csv"));
        let json = history_export_url("24h", "json");
        assert!(json.ends_with("/api/v1/system/metrics/history/export?range=24h&format=json"));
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
        assert!(!defaults.quiet_enabled);
        assert_eq!(defaults.daily_limit, 0);
        assert_eq!(parse_hhmm("23:00"), Some(23 * 60));
        assert_eq!(parse_hhmm("07:05"), Some(7 * 60 + 5));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("7:00"), None);
    }

    #[test]
    fn alert_center_types_decode_backend_payloads() {
        let rule: AlertRuleItem = serde_json::from_value(json!({
            "id": 3,
            "name": "cpu",
            "metric": "cpu",
            "operator": "gt",
            "threshold": 90.0,
            "duration_sec": 60,
            "level": "critical",
            "enabled": true,
            "channels": [1, 2],
            "last_triggered_at": null,
            "created_at": 10,
            "updated_at": 20
        }))
        .unwrap();
        assert_eq!(rule.channels, vec![1, 2]);
        assert_eq!(rule.duration_sec, 60);

        let channel: AlertChannelItem = serde_json::from_value(json!({
            "id": 1,
            "name": "mail",
            "kind": "smtp",
            "enabled": true,
            "config": {
                "host": "smtp.example.com",
                "port": 25,
                "user": "ops",
                "from": "ops@example.com",
                "to": "a@example.com"
            },
            "has_password": true,
            "created_at": 0,
            "updated_at": 0
        }))
        .unwrap();
        assert!(channel.has_password);
        assert_eq!(channel.config.port, 25);
        assert!(channel_summary(&channel).contains("smtp.example.com:25"));
        let webhook: AlertChannelItem = serde_json::from_value(json!({
            "id": 2,
            "name": "hook",
            "kind": "webhook",
            "enabled": true,
            "config": { "url": "https://hooks.example/zaook" }
        }))
        .unwrap();
        assert_eq!(channel_summary(&webhook), "https://hooks.example/zaook");

        let event: AlertEventItem = serde_json::from_value(json!({
            "id": 9,
            "rule_id": 3,
            "rule_name": "cpu",
            "ts": 100,
            "kind": "cpu",
            "event": "firing",
            "metric": "cpu",
            "value": 95.0,
            "threshold": 90.0,
            "level": "critical",
            "message": "msg",
            "status": "open",
            "triggered_at": 100,
            "resolved_at": null,
            "sent": 1,
            "failed": 0,
            "detail": "{}",
            "created_at": 100
        }))
        .unwrap();
        assert_eq!(event.status, "open");
        assert_eq!(event.rule_name, "cpu");

        let snapshots: SnapshotList = serde_json::from_value(json!({
            "items": [{
                "ts": 1000,
                "procs": [{
                    "ts": 1000,
                    "pid": 42,
                    "name": "nginx",
                    "cpu": 12.5,
                    "mem": 3.2,
                    "cmd": "nginx -g daemon off"
                }]
            }]
        }))
        .unwrap();
        assert_eq!(snapshots.items[0].procs[0].cmd, "nginx -g daemon off");
    }

    #[test]
    fn alert_center_labels_and_units_are_stable() {
        assert_eq!(metric_unit("cpu"), "%");
        assert_eq!(metric_unit("mem"), "%");
        assert_eq!(metric_unit("disk"), "%");
        assert_eq!(metric_unit("process"), "%");
        assert_eq!(metric_unit("net"), " KB/s");
        assert_eq!(metric_unit("load"), "");
        assert!(matches!(level_tone("info"), Tone::Info));
        assert!(matches!(level_tone("critical"), Tone::Danger));
        assert!(matches!(level_tone("warning"), Tone::Warning));
        crate::with_page_owner(|| {
            assert_eq!(
                channel_kind_label("smtp"),
                nsh_core::t!("monitor.channel_kind_smtp").to_string()
            );
            assert_eq!(
                event_status_label("resolved"),
                nsh_core::t!("monitor.events_status_resolved").to_string()
            );
            assert_eq!(
                metric_label("cpu"),
                nsh_core::t!("monitor.metric_cpu").to_string()
            );
            assert_eq!(
                operator_label("lt"),
                nsh_core::t!("monitor.operator_lt").to_string()
            );
            assert_eq!(
                level_label("critical"),
                nsh_core::t!("monitor.level_critical").to_string()
            );
        });
    }

    #[test]
    fn history_response_discards_stale_range_and_keeps_errors() {
        crate::with_page_owner(|| {
            let state = MonitorState::new();
            let generation = crate::current_session_generation();
            let seq = state.next_history_seq();
            let newest = state.next_history_seq();
            state.history_loading.set(true);

            state.apply_history_result(seq, generation, Err("late range response".to_string()));
            assert_eq!(state.history_error.get_untracked(), None);
            assert!(state.history_loading.get_untracked());

            state.apply_history_result(newest, generation, Err("offline".to_string()));
            assert_eq!(
                state.history_error.get_untracked().map(|v| v.to_string()),
                Some("offline".to_string())
            );
            assert!(state.history.with(Vec::is_empty));
            assert!(!state.history_loading.get_untracked());

            state.apply_history_result(newest, generation, Ok(HistoryData::default()));
            assert_eq!(state.history_error.get_untracked(), None);
            assert!(state.history.with(Vec::is_empty));
        });
    }

    #[test]
    fn history_ranges_map_to_backend_queries_and_filter_utc8_days() {
        let now = parse_utc8_datetime("2027-01-02T15:30", false).unwrap();
        assert_eq!(history_query_range("today", "", ""), "24h");
        assert_eq!(history_query_range("yesterday", "", ""), "7d");
        assert_eq!(history_query_range("7d", "", ""), "7d");
        assert_eq!(
            history_query_range("custom", "2026-12-01", "2026-12-20"),
            "30d"
        );
        assert_eq!(
            history_query_range("custom", "2027-01-01", "2027-01-02"),
            "7d"
        );

        let (start, end) = utc8_day_bounds(now);
        assert_eq!(start, parse_utc8_datetime("2027-01-02", false).unwrap());
        assert_eq!(end, parse_utc8_datetime("2027-01-03", false).unwrap());
        assert_eq!(
            parse_utc8_datetime("2027-01-02T23:59", true).unwrap() - start,
            86_399
        );
        assert_eq!(parse_utc8_datetime("2027-13-01", false), None);
        assert_eq!(parse_utc8_datetime("2027-01-02T24:00", false), None);

        let points = vec![
            HistoryPoint {
                ts: start - 60,
                cpu_percent: 10.0,
                ..Default::default()
            },
            HistoryPoint {
                ts: start + 60,
                cpu_percent: 20.0,
                ..Default::default()
            },
            HistoryPoint {
                ts: end - 60,
                cpu_percent: 40.0,
                ..Default::default()
            },
            HistoryPoint {
                ts: end + 60,
                cpu_percent: 90.0,
                ..Default::default()
            },
        ];
        let today = visible_history(&points, "today", "", "", now);
        assert_eq!(today.len(), 2);
        assert_eq!(today[0].cpu_percent, 20.0);
        assert_eq!(today[1].cpu_percent, 40.0);
        let yesterday = visible_history(&points, "yesterday", "", "", now);
        assert_eq!(yesterday.len(), 1);
        assert_eq!(yesterday[0].cpu_percent, 10.0);
        let custom = visible_history(
            &points,
            "custom",
            "2027-01-02T00:00",
            "2027-01-02T01:00",
            now,
        );
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].cpu_percent, 20.0);
    }

    #[test]
    fn daily_report_summary_and_kb_per_sec_units() {
        crate::with_page_owner(|| {
            let points = vec![
                HistoryPoint {
                    ts: 100,
                    cpu_percent: 20.0,
                    mem_used_bytes: 40,
                    mem_total_bytes: 100,
                    ..Default::default()
                },
                HistoryPoint {
                    ts: 200,
                    cpu_percent: 80.0,
                    mem_used_bytes: 80,
                    mem_total_bytes: 100,
                    ..Default::default()
                },
            ];
            let recent = vec![RecentAlert {
                ts: 150,
                ..Default::default()
            }];
            let events = vec![AlertEventItem {
                ts: 160,
                ..Default::default()
            }];
            let summary = daily_summary(&points, &recent, &events, 90_061, Some((0, 300)));
            assert_eq!(summary.peak_cpu, 80.0);
            assert_eq!(summary.avg_cpu, 50.0);
            assert_eq!(summary.peak_mem, 80.0);
            assert_eq!(summary.avg_mem, 60.0);
            assert_eq!(summary.samples, 2);
            assert_eq!(summary.alerts, 2);
            assert!(!summary.uptime.is_empty());
            assert_eq!(fmt_kb_per_sec(Some(2048.0)), "2.0 KB/s");
            assert_eq!(fmt_kb_per_sec(None), "--");
        });
    }

    #[test]
    fn alert_logs_expose_delivery_success_and_failure_reasons() {
        crate::with_page_owner(|| {
            let ok = AlertEventItem {
                sent: 1,
                failed: 0,
                ..Default::default()
            };
            assert!(event_delivery_reason(&ok).contains("monitor.logs_delivered_ok"));
            let failed = AlertEventItem {
                sent: 0,
                failed: 2,
                message: "mail rejected".into(),
                detail: r#"{"error":"smtp timeout"}"#.into(),
                ..Default::default()
            };
            let reason = event_delivery_reason(&failed);
            assert!(reason.contains("smtp timeout"));
            assert!(reason.contains("monitor.logs_failed_reason"));
            let silent = AlertEventItem::default();
            assert!(event_delivery_reason(&silent).contains("monitor.logs_not_sent"));
        });
    }

    #[test]
    fn destructive_actions_require_explicit_confirmation() {
        crate::with_page_owner(|| {
            let state = MonitorState::new();
            assert_eq!(state.delete_confirm.get_untracked(), None);
            state.delete_rule(7);
            assert_eq!(
                state.delete_confirm.get_untracked(),
                Some(DeleteTarget::Rule(7))
            );
            state.delete_channel(3);
            assert_eq!(
                state.delete_confirm.get_untracked(),
                Some(DeleteTarget::Channel(3))
            );
            state.delete_event(9);
            assert_eq!(
                state.delete_confirm.get_untracked(),
                Some(DeleteTarget::Event(9))
            );
        });
    }
}
