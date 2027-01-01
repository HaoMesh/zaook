//! 进程管理页：进程列表（按 ppid 缩进的进程树）、端口占用与终止进程确认。
//!
//! 页面自带 [`ProcessState`]，在挂载时创建 Signal 与定时器；所有异步写回统一经
//! `crate::spawn_root`。终止进程必须二次确认，并把进程原始 `start_ticks` 回传后端，
//! 由服务端校验，避免 PID 复用造成误杀。

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use nsh_base::data_table::ColumnFixed;
use nsh_base::text_view::PartStyle;
use nsh_base::{
    DataTableApi, DataTableCell, DataTableColumn, DataTableRows, DataTableStyles, button, checkbox,
    data_table, radio, radio_group, theme,
};
use nsh_core::element::StyleRefinement;
use nsh_core::geometry::Axis;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::files_ui::{copy_button, inline_feedback};
use crate::icons::{Icon, icon};
use crate::monitor::fmt_bytes;
use crate::network_ui::format_endpoint;
use crate::ui::{
    ModalFrame, Tone, button_danger, button_secondary, button_secondary_state, card, inline_alert,
    modal_frame, status_badge, text_field,
};
use crate::ui_layout::text_tooltip;

/// 自动轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// 进程树最多展示 4 层（缩进 0..=3）。
const MAX_TREE_DEPTH: usize = 4;

/// 两张表共用的视口与行高；DataTable 只创建视口附近的单元格。
const TABLE_HEIGHT: f32 = 430.0;
const TABLE_ROW_HEIGHT: f32 = 36.0;
const TABLE_HEADER_HEIGHT: f32 = 30.0;
const INDENT_STEP: f32 = 14.0;

const COL_SELECT: f32 = 40.0;
const COL_PID: f32 = 60.0;
const COL_PPID: f32 = 60.0;
const COL_NAME: f32 = 180.0;
const COL_USER: f32 = 84.0;
const COL_STATE: f32 = 100.0;
const COL_CPU: f32 = 62.0;
const COL_MEM: f32 = 62.0;
const COL_RSS: f32 = 82.0;
const COL_CMDLINE: f32 = 260.0;
const COL_ACTIONS: f32 = 240.0;

const COL_PROTO: f32 = 60.0;
const COL_ADDRESS: f32 = 220.0;
const COL_PORT: f32 = 68.0;
const COL_PORT_STATE: f32 = 118.0;
const COL_PORT_PID: f32 = 68.0;
const COL_PROCESS: f32 = 160.0;
const COL_PORT_ACTIONS: f32 = 88.0;

// ---------------------------------------------------------------------------
// API 数据类型（对齐 /api/v1/processes 与 /api/v1/ports）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct ProcessInfo {
    pid: u32,
    ppid: u32,
    name: String,
    user: String,
    state: String,
    cpu_pct: f64,
    rss_bytes: u64,
    mem_pct: f64,
    started_at: u64,
    start_ticks: u64,
    cmdline: String,
    #[serde(default)]
    exe: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    nice: i32,
    #[serde(default)]
    threads: u32,
    #[serde(default)]
    fds: u32,
    #[serde(default)]
    io_read_bytes: u64,
    #[serde(default)]
    io_write_bytes: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct SmapsSummary {
    pss_kb: u64,
    rss_kb: u64,
    shared_clean_kb: u64,
    private_dirty_kb: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct FdEntry {
    fd: i32,
    target: String,
    kind: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct MapEntry {
    perms: String,
    size_kb: u64,
    path: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct ThreadEntry {
    tid: u32,
    name: String,
    state: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct ProcessDetail {
    #[serde(flatten)]
    info: ProcessInfo,
    #[serde(default)]
    environ: Vec<String>,
    #[serde(default)]
    cpus_allowed: Vec<u32>,
    #[serde(default, rename = "fd_list")]
    fds: Vec<FdEntry>,
    #[serde(default)]
    fds_total: usize,
    #[serde(default)]
    maps: Vec<MapEntry>,
    #[serde(default)]
    maps_total: usize,
    #[serde(default)]
    smaps: SmapsSummary,
    #[serde(default, rename = "thread_list")]
    threads: Vec<ThreadEntry>,
    #[serde(default)]
    threads_total: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct ConnInfo {
    proto: String,
    local_addr: String,
    local_port: u16,
    #[serde(default)]
    remote_addr: String,
    #[serde(default)]
    remote_port: u16,
    state: String,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    process: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct ConnectionsData {
    #[serde(default)]
    items: Vec<ConnInfo>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Occupant {
    pid: u32,
    name: String,
    user: String,
    kind: String,
    detail: String,
}

#[derive(Clone, Debug, Deserialize)]
struct OccupancyData {
    #[serde(default)]
    items: Vec<Occupant>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct BatchResult {
    #[serde(default)]
    total: usize,
    #[serde(default)]
    succeeded: usize,
    #[serde(default)]
    results: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize)]
struct ProcessListData {
    items: Vec<ProcessInfo>,
    total: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct PortInfo {
    proto: String,
    address: String,
    port: u16,
    state: String,
    inode: u64,
    pid: Option<u32>,
    process: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct PortsData {
    items: Vec<PortInfo>,
}

// ---------------------------------------------------------------------------
// 状态与展示模型
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessTab {
    Processes,
    Ports,
    Occupancy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortKey {
    Cpu,
    Memory,
    Rss,
}

impl SortKey {
    /// 服务端支持的排序键；RSS 由客户端重新排序，先按内存取回全量候选。
    fn api_value(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory | Self::Rss => "mem",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignalKind {
    Term,
    Kill,
}

impl SignalKind {
    fn api_value(self) -> &'static str {
        match self {
            Self::Term => "TERM",
            Self::Kill => "KILL",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ConfirmTarget {
    pid: u32,
    name: String,
    user: String,
    cmdline: String,
    start_ticks: u64,
    signal: SignalKind,
}

/// 一行进程：原始数据加进程树缩进层级。
#[derive(Clone, Debug, PartialEq)]
struct ProcessRow {
    info: Rc<ProcessInfo>,
    depth: usize,
}

/// 过滤、排序、树深与表格列数据同源的一次派生；空态、渲染与行动作都读它。
#[derive(Clone, PartialEq)]
struct ProcessTableSnapshot {
    rows: Vec<ProcessRow>,
    data: DataTableRows,
}

impl ProcessTableSnapshot {
    fn from_items(items: &[Rc<ProcessInfo>], query: &str, sort: SortKey) -> Self {
        let rows = process_rows(items, query, sort);
        let data = DataTableRows::new(rows.len())
            .numbers("pid", rows.iter().map(|row| row.info.pid as f64))
            .numbers("ppid", rows.iter().map(|row| row.info.ppid as f64))
            .texts("name", rows.iter().map(|row| row.info.name.clone()))
            .texts("user", rows.iter().map(|row| row.info.user.clone()))
            .texts("state", rows.iter().map(|row| state_label(&row.info.state)))
            // 数值列保留原始精度，显示格式只在可见单元格里生成。
            .numbers("cpu", rows.iter().map(|row| row.info.cpu_pct))
            .numbers("mem", rows.iter().map(|row| row.info.mem_pct))
            .numbers("rss", rows.iter().map(|row| row.info.rss_bytes as f64))
            .texts("cmdline", rows.iter().map(|row| row.info.cmdline.clone()));
        Self { rows, data }
    }
}

/// 端口过滤与表格列数据的单一派生快照。
#[derive(Clone, PartialEq)]
struct PortTableSnapshot {
    rows: Vec<Rc<PortInfo>>,
    data: DataTableRows,
}

impl PortTableSnapshot {
    fn from_items(items: &[Rc<PortInfo>], query: &str) -> Self {
        let rows = filter_ports(items, query);
        let data = DataTableRows::new(rows.len())
            .texts("proto", rows.iter().map(|port| port.proto.clone()))
            .texts(
                "address",
                rows.iter()
                    .map(|port| format_endpoint(&port.address, port.port)),
            )
            .numbers("port", rows.iter().map(|port| port.port as f64))
            .texts("state", rows.iter().map(|port| port.state.clone()))
            .texts(
                "pid",
                rows.iter().map(|port| {
                    port.pid
                        .map_or_else(|| "—".to_string(), |pid| pid.to_string())
                }),
            )
            .texts(
                "process",
                rows.iter()
                    .map(|port| port.process.clone().unwrap_or_else(|| "—".to_string())),
            );
        Self { rows, data }
    }
}

struct ProcessInner {
    owner: Owner,
    tab: Signal<ProcessTab>,
    // 进程
    procs: Signal<Vec<Rc<ProcessInfo>>>,
    process_snapshot: Memo<ProcessTableSnapshot>,
    process_table_ref: ComponentRef<nsh_base::DataTable>,
    proc_total: Signal<usize>,
    procs_loaded: Signal<bool>,
    proc_loading: Signal<bool>,
    proc_error: Signal<Option<SharedString>>,
    search: Signal<String>,
    sort: Signal<SortKey>,
    // 端口
    ports: Signal<Vec<Rc<PortInfo>>>,
    port_snapshot: Memo<PortTableSnapshot>,
    port_table_ref: ComponentRef<nsh_base::DataTable>,
    ports_loaded: Signal<bool>,
    port_loading: Signal<bool>,
    port_error: Signal<Option<SharedString>>,
    port_filter: Signal<String>,
    // 跳转高亮
    highlight: Signal<Option<u32>>,
    // 终止确认
    confirm: Signal<Option<ConfirmTarget>>,
    confirm_error: Signal<Option<SharedString>>,
    busy: Signal<bool>,
    notice: Signal<Option<(Tone, String)>>,
    // 批量选择与批量确认
    selected: Signal<Vec<u32>>,
    batch_confirm: Signal<Option<SignalKind>>,
    batch_busy: Signal<bool>,
    batch_error: Signal<Option<SharedString>>,
    // 进程详情
    detail: Signal<Option<ProcessDetail>>,
    detail_pid: Signal<Option<u32>>,
    detail_busy: Signal<bool>,
    detail_error: Signal<Option<SharedString>>,
    detail_notice: Signal<Option<SharedString>>,
    nice_input: Signal<String>,
    affinity_input: Signal<String>,
    // 端口连接与断开
    conn_port: Signal<Option<u16>>,
    conn_items: Signal<Vec<ConnInfo>>,
    conn_error: Signal<Option<SharedString>>,
    conn_notice: Signal<Option<SharedString>>,
    conn_busy: Signal<bool>,
    conn_confirm: Signal<bool>,
    // 文件占用
    occ_path: Signal<String>,
    occ_items: Signal<Vec<Occupant>>,
    occ_loaded: Signal<bool>,
    occ_error: Signal<Option<SharedString>>,
    occ_busy: Signal<bool>,
    // 轮询与请求代际：新请求会作废旧响应
    load_gen: Signal<u64>,
    poll_gen: Signal<u64>,
    started: Rc<Cell<bool>>,
}

#[derive(Clone)]
struct ProcessState {
    inner: Rc<ProcessInner>,
}

impl std::ops::Deref for ProcessState {
    type Target = ProcessInner;

    fn deref(&self) -> &ProcessInner {
        &self.inner
    }
}

impl ProcessState {
    fn new() -> Self {
        let procs = signal(Vec::<Rc<ProcessInfo>>::new());
        let search = signal(String::new());
        let sort = signal(SortKey::Cpu);
        let ports = signal(Vec::<Rc<PortInfo>>::new());
        let port_filter = signal(String::new());
        let process_snapshot = computed({
            let (procs, query, sort) = (procs, search, sort);
            move || ProcessTableSnapshot::from_items(&procs.get(), &query.get(), sort.get())
        });
        let port_snapshot = computed({
            let (ports, query) = (ports, port_filter);
            move || PortTableSnapshot::from_items(&ports.get(), &query.get())
        });
        Self {
            inner: Rc::new(ProcessInner {
                owner: Owner::current(),
                tab: signal(ProcessTab::Processes),
                procs,
                process_snapshot,
                process_table_ref: component_ref::<nsh_base::DataTable>(),
                proc_total: signal(0usize),
                procs_loaded: signal(false),
                proc_loading: signal(false),
                proc_error: signal(None),
                search,
                sort,
                ports,
                port_snapshot,
                port_table_ref: component_ref::<nsh_base::DataTable>(),
                ports_loaded: signal(false),
                port_loading: signal(false),
                port_error: signal(None),
                port_filter,
                highlight: signal(None),
                confirm: signal(None),
                confirm_error: signal(None),
                busy: signal(false),
                notice: signal(None),
                selected: signal(Vec::<u32>::new()),
                batch_confirm: signal(None),
                batch_busy: signal(false),
                batch_error: signal(None),
                detail: signal(None),
                detail_pid: signal(None),
                detail_busy: signal(false),
                detail_error: signal(None),
                detail_notice: signal(None),
                nice_input: signal(String::new()),
                affinity_input: signal(String::new()),
                conn_port: signal(None),
                conn_items: signal(Vec::<ConnInfo>::new()),
                conn_error: signal(None),
                conn_notice: signal(None),
                conn_busy: signal(false),
                conn_confirm: signal(false),
                occ_path: signal(String::new()),
                occ_items: signal(Vec::<Occupant>::new()),
                occ_loaded: signal(false),
                occ_error: signal(None),
                occ_busy: signal(false),
                load_gen: signal(0u64),
                poll_gen: signal(0u64),
                started: Rc::new(Cell::new(false)),
            }),
        }
    }

    /// 页面挂载时加载首屏并启动 5 秒轮询；重复调用只生效一次。
    fn start(&self) {
        if self.started.replace(true) {
            return;
        }
        self.load_processes(false);
        self.schedule_poll();
    }

    fn next_load_generation(&self) -> u64 {
        let generation = self.load_gen.get_untracked().wrapping_add(1);
        self.load_gen.set(generation);
        generation
    }

    fn load_processes(&self, silent: bool) {
        let generation = self.next_load_generation();
        let search = self.search.get_untracked();
        let sort = self.sort.get_untracked();
        if !silent {
            self.proc_error.set(None);
            self.proc_loading.set(true);
        }
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let path = format!(
                "/api/v1/processes?search={}&sort={}&order=desc&limit=500",
                url_encode(search.trim()),
                sort.api_value(),
            );
            match crate::api_get_authed::<ProcessListData>(&path).await {
                Ok(data) => {
                    if st.load_gen.get_untracked() != generation {
                        return;
                    }
                    st.procs
                        .set(data.items.into_iter().map(Rc::new).collect::<Vec<_>>());
                    st.proc_total.set(data.total);
                    st.proc_error.set(None);
                    st.procs_loaded.set(true);
                    st.proc_loading.set(false);
                    st.reveal_highlighted_row();
                }
                Err(message) => {
                    if st.load_gen.get_untracked() != generation {
                        return;
                    }
                    st.proc_error.set(Some(SharedString::from(message)));
                    st.procs_loaded.set(true);
                    st.proc_loading.set(false);
                }
            }
        });
    }

    fn load_ports(&self, silent: bool) {
        let generation = self.next_load_generation();
        if !silent {
            self.port_error.set(None);
            self.port_loading.set(true);
        }
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<PortsData>("/api/v1/ports").await {
                Ok(data) => {
                    if st.load_gen.get_untracked() != generation {
                        return;
                    }
                    st.ports
                        .set(data.items.into_iter().map(Rc::new).collect::<Vec<_>>());
                    st.port_error.set(None);
                    st.ports_loaded.set(true);
                    st.port_loading.set(false);
                }
                Err(message) => {
                    if st.load_gen.get_untracked() != generation {
                        return;
                    }
                    st.port_error.set(Some(SharedString::from(message)));
                    st.ports_loaded.set(true);
                    st.port_loading.set(false);
                }
            }
        });
    }

    /// 切换标签：旧标签在途的请求与轮询令牌都会失效，再按新标签加载一次。
    fn select_tab(&self, tab: ProcessTab) {
        if self.tab.get_untracked() == tab {
            return;
        }
        self.tab.set(tab);
        self.schedule_poll();
        match tab {
            ProcessTab::Processes => self.load_processes(false),
            ProcessTab::Ports => self.load_ports(false),
            ProcessTab::Occupancy => {}
        }
    }

    /// 安排下一次轮询：令牌变化后，旧超时回调直接退出。
    fn schedule_poll(&self) {
        let token = self.poll_gen.get_untracked().wrapping_add(1);
        self.poll_gen.set(token);
        let st = self.clone();
        let owner = self.owner;
        owner.run(move || {
            set_timeout(POLL_INTERVAL, move || {
                if st.poll_gen.get_untracked() != token {
                    return;
                }
                st.poll_tick();
                st.schedule_poll();
            });
        });
    }

    fn poll_tick(&self) {
        if self.busy.get_untracked() || self.confirm.get_untracked().is_some() {
            return;
        }
        match self.tab.get_untracked() {
            ProcessTab::Processes => self.load_processes(true),
            ProcessTab::Ports => self.load_ports(true),
            ProcessTab::Occupancy => {}
        }
    }

    fn open_confirm(&self, info: &ProcessInfo, signal: SignalKind) {
        if !can_signal(info.pid) {
            return;
        }
        self.confirm_error.set(None);
        self.confirm.set(Some(ConfirmTarget {
            pid: info.pid,
            name: info.name.clone(),
            user: info.user.clone(),
            cmdline: info.cmdline.clone(),
            start_ticks: info.start_ticks,
            signal,
        }));
    }

    fn close_confirm(&self) {
        if self.busy.get_untracked() {
            return;
        }
        self.confirm.set(None);
        self.confirm_error.set(None);
    }

    fn submit_signal(&self) {
        if self.busy.get_untracked() {
            return;
        }
        let Some(target) = self.confirm.get_untracked() else {
            return;
        };
        self.busy.set(true);
        self.confirm_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({
                "signal": target.signal.api_value(),
                "start_ticks": target.start_ticks,
                "confirm": true,
            });
            let path = format!("/api/v1/processes/{}/signal", target.pid);
            let result = crate::api_post_ok_authed(&path, &body).await;
            st.busy.set(false);
            match result {
                Ok(()) => {
                    st.confirm.set(None);
                    st.confirm_error.set(None);
                    st.notice.set(Some((
                        Tone::Success,
                        nsh_core::t!(
                            "system6_process_signal_sent",
                            pid = target.pid,
                            name = target.name,
                            signal = target.signal.api_value(),
                        ),
                    )));
                    st.load_processes(false);
                }
                Err(message) => {
                    // 失败保留弹窗，错误信息内联展示。
                    st.confirm_error.set(Some(SharedString::from(message)));
                }
            }
        });
    }

    fn toggle_selected(&self, pid: u32) {
        self.selected.update(|list| {
            if let Some(index) = list.iter().position(|item| *item == pid) {
                list.remove(index);
            } else if can_signal(pid) {
                list.push(pid);
            }
        });
    }

    fn select_all_visible(&self) {
        let candidates: Vec<u32> = self.process_snapshot.with_untracked(|snapshot| {
            snapshot
                .rows
                .iter()
                .map(|row| row.info.pid)
                .filter(|pid| can_signal(*pid))
                .collect()
        });
        self.selected.set(candidates);
    }

    fn clear_selected(&self) {
        self.selected.set(Vec::new());
    }

    fn open_batch_confirm(&self, kind: SignalKind) {
        if self.selected.get_untracked().is_empty() {
            return;
        }
        self.batch_error.set(None);
        self.batch_confirm.set(Some(kind));
    }

    fn close_batch_confirm(&self) {
        if self.batch_busy.get_untracked() {
            return;
        }
        self.batch_confirm.set(None);
    }

    /// 批量目标始终从当前快照解析，避免刷新或重排后使用旧行的 start_ticks。
    fn batch_targets(&self) -> Vec<serde_json::Value> {
        let selected = self.selected.get_untracked();
        self.process_snapshot.with_untracked(|snapshot| {
            snapshot
                .rows
                .iter()
                .filter(|row| selected.contains(&row.info.pid) && can_signal(row.info.pid))
                .map(|row| json!({"pid": row.info.pid, "start_ticks": row.info.start_ticks}))
                .collect()
        })
    }

    /// 端口跳转或刷新后把高亮进程滚入可视区。
    fn reveal_highlighted_row(&self) {
        let Some(highlight) = self.highlight.get_untracked() else {
            return;
        };
        let row = self.process_snapshot.with_untracked(|snapshot| {
            snapshot
                .rows
                .iter()
                .position(|row| row.info.pid == highlight)
                .map(|index| index as u32)
        });
        if let Some(row) = row
            && let Some(api) = self.process_table_ref.api::<DataTableApi>()
        {
            api.scroll_to_row(row, Some(false));
        }
    }

    /// Enter 激活进程行：只读当前快照，永远打开该行当前对应的进程详情。
    fn activate_process_row(&self, row: u32) {
        let info = self.process_snapshot.with_untracked(|snapshot| {
            snapshot
                .rows
                .get(row as usize)
                .map(|item| item.info.clone())
        });
        if let Some(info) = info {
            self.open_detail(&info);
        }
    }

    /// Enter 激活端口行：有 PID 时跳转进程，否则查看该端口连接。
    fn activate_port_row(&self, row: u32) {
        let port = self
            .port_snapshot
            .with_untracked(|snapshot| snapshot.rows.get(row as usize).cloned());
        if let Some(port) = port {
            match port.pid {
                Some(pid) => self.jump_to_process(pid),
                None => self.open_connections(port.port),
            }
        }
    }

    fn submit_batch(&self) {
        if self.batch_busy.get_untracked() {
            return;
        }
        let Some(kind) = self.batch_confirm.get_untracked() else {
            return;
        };
        let targets = self.batch_targets();
        if targets.is_empty() {
            self.batch_error.set(Some(SharedString::from(nsh_core::t!(
                "system6_process_batch_empty"
            ))));
            return;
        }
        self.batch_busy.set(true);
        self.batch_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({"targets": targets, "signal": kind.api_value(), "confirm": true});
            match crate::api_post_authed::<BatchResult>("/api/v1/processes/signal", &body).await {
                Ok(result) => {
                    st.batch_busy.set(false);
                    let failed: Vec<String> = result
                        .results
                        .iter()
                        .filter(|item| item["ok"] != json!(true))
                        .map(|item| {
                            format!(
                                "{}: {}",
                                item["pid"],
                                item["message"]
                                    .as_str()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| nsh_core::t!("system6_process_failed"))
                            )
                        })
                        .collect();
                    let text = if failed.is_empty() {
                        nsh_core::t!(
                            "system6_process_batch_result",
                            signal = kind.api_value(),
                            succeeded = result.succeeded,
                            total = result.total,
                        )
                    } else {
                        nsh_core::t!(
                            "system6_process_batch_result_failed",
                            signal = kind.api_value(),
                            succeeded = result.succeeded,
                            total = result.total,
                            failed = failed
                                .iter()
                                .take(3)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", "),
                        )
                    };
                    if result.succeeded == 0 {
                        st.batch_error.set(Some(SharedString::from(text)));
                    } else {
                        st.batch_confirm.set(None);
                        st.selected.set(Vec::new());
                        let tone = if failed.is_empty() {
                            Tone::Success
                        } else {
                            Tone::Warning
                        };
                        st.notice.set(Some((tone, text)));
                    }
                    st.load_processes(true);
                }
                Err(message) => {
                    st.batch_busy.set(false);
                    st.batch_error.set(Some(SharedString::from(message)));
                }
            }
        });
    }

    fn open_detail(&self, info: &ProcessInfo) {
        self.detail_pid.set(Some(info.pid));
        self.detail.set(None);
        self.detail_error.set(None);
        self.detail_notice.set(None);
        self.nice_input.set(info.nice.to_string());
        self.affinity_input.set(String::new());
        self.load_detail();
    }

    fn close_detail(&self) {
        if self.detail_busy.get_untracked() {
            return;
        }
        self.detail_pid.set(None);
        self.detail.set(None);
        self.detail_error.set(None);
        self.detail_notice.set(None);
    }

    fn load_detail(&self) {
        let Some(pid) = self.detail_pid.get_untracked() else {
            return;
        };
        let st = self.clone();
        self.detail_busy.set(true);
        self.detail_error.set(None);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<ProcessDetail>(&format!("/api/v1/processes/{pid}")).await
            {
                Ok(detail) => {
                    st.nice_input.set(detail.info.nice.to_string());
                    st.affinity_input.set(format_cpu_list(&detail.cpus_allowed));
                    st.detail.set(Some(detail));
                    st.detail_error.set(None);
                }
                Err(message) => st.detail_error.set(Some(SharedString::from(message))),
            }
            st.detail_busy.set(false);
        });
    }

    fn detail_renice(&self) {
        if self.detail_busy.get_untracked() {
            return;
        }
        let Some(detail) = self.detail.get_untracked() else {
            return;
        };
        let Ok(nice) = self.nice_input.get_untracked().trim().parse::<i32>() else {
            self.detail_error.set(Some(SharedString::from(nsh_core::t!(
                "system6_process_nice_invalid"
            ))));
            return;
        };
        if !(-20..=19).contains(&nice) {
            self.detail_error.set(Some(SharedString::from(nsh_core::t!(
                "system6_process_nice_invalid"
            ))));
            return;
        }
        let st = self.clone();
        self.detail_busy.set(true);
        self.detail_error.set(None);
        self.detail_notice.set(None);
        crate::spawn_root(self.owner, async move {
            let body =
                json!({"nice": nice, "start_ticks": detail.info.start_ticks, "confirm": true});
            let path = format!("/api/v1/processes/{}/nice", detail.info.pid);
            match crate::api_post_ok_authed(&path, &body).await {
                Ok(()) => {
                    st.detail_notice.set(Some(SharedString::from(nsh_core::t!(
                        "system6_process_nice_applied",
                        nice = nice
                    ))));
                    st.detail_busy.set(false);
                    st.load_detail();
                    st.load_processes(true);
                }
                Err(message) => {
                    st.detail_error.set(Some(SharedString::from(message)));
                    st.detail_busy.set(false);
                }
            }
        });
    }

    fn detail_affinity(&self) {
        if self.detail_busy.get_untracked() {
            return;
        }
        let Some(detail) = self.detail.get_untracked() else {
            return;
        };
        let Some(cpus) = parse_cpu_input(&self.affinity_input.get_untracked()) else {
            self.detail_error.set(Some(SharedString::from(nsh_core::t!(
                "system6_process_affinity_invalid"
            ))));
            return;
        };
        let st = self.clone();
        self.detail_busy.set(true);
        self.detail_error.set(None);
        self.detail_notice.set(None);
        crate::spawn_root(self.owner, async move {
            let body =
                json!({"cpus": cpus, "start_ticks": detail.info.start_ticks, "confirm": true});
            let path = format!("/api/v1/processes/{}/affinity", detail.info.pid);
            match crate::api_post_ok_authed(&path, &body).await {
                Ok(()) => {
                    st.detail_notice.set(Some(SharedString::from(nsh_core::t!(
                        "system6_process_affinity_applied",
                        cpus = format_cpu_list(&cpus)
                    ))));
                    st.detail_busy.set(false);
                    st.load_detail();
                }
                Err(message) => {
                    st.detail_error.set(Some(SharedString::from(message)));
                    st.detail_busy.set(false);
                }
            }
        });
    }

    fn open_connections(&self, port: u16) {
        self.conn_port.set(Some(port));
        self.conn_items.set(Vec::new());
        self.conn_error.set(None);
        self.conn_notice.set(None);
        self.conn_confirm.set(false);
        self.load_connections();
    }

    fn close_connections(&self) {
        if self.conn_busy.get_untracked() {
            return;
        }
        self.conn_port.set(None);
        self.conn_items.set(Vec::new());
        self.conn_error.set(None);
    }

    fn load_connections(&self) {
        let Some(port) = self.conn_port.get_untracked() else {
            return;
        };
        let st = self.clone();
        self.conn_busy.set(true);
        self.conn_error.set(None);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<ConnectionsData>(&format!(
                "/api/v1/ports/{port}/connections"
            ))
            .await
            {
                Ok(data) => {
                    st.conn_items.set(data.items);
                    st.conn_error.set(None);
                }
                Err(message) => st.conn_error.set(Some(SharedString::from(message))),
            }
            st.conn_busy.set(false);
        });
    }

    fn toggle_conn_confirm(&self) {
        self.conn_confirm.set(!self.conn_confirm.get_untracked());
    }

    fn disconnect_connections(&self) {
        if self.conn_busy.get_untracked() || !self.conn_confirm.get_untracked() {
            return;
        }
        let Some(port) = self.conn_port.get_untracked() else {
            return;
        };
        let st = self.clone();
        self.conn_busy.set(true);
        self.conn_error.set(None);
        self.conn_notice.set(None);
        crate::spawn_root(self.owner, async move {
            let body = json!({"confirm": true});
            match crate::api_post_authed::<serde_json::Value>(
                &format!("/api/v1/ports/{port}/disconnect"),
                &body,
            )
            .await
            {
                Ok(data) => {
                    let detail = data["detail"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| nsh_core::t!("system6_process_disconnected"));
                    st.conn_notice.set(Some(SharedString::from(detail)));
                    st.conn_confirm.set(false);
                    st.load_connections();
                    st.load_ports(true);
                    return;
                }
                Err(message) => st.conn_error.set(Some(SharedString::from(message))),
            }
            st.conn_busy.set(false);
        });
    }

    fn search_occupancy(&self) {
        let path = self.occ_path.get_untracked().trim().to_string();
        if path.is_empty() || !path.starts_with('/') {
            self.occ_error.set(Some(SharedString::from(nsh_core::t!(
                "system6_process_occ_path_invalid"
            ))));
            self.occ_items.set(Vec::new());
            self.occ_loaded.set(true);
            return;
        }
        let st = self.clone();
        self.occ_busy.set(true);
        self.occ_error.set(None);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<OccupancyData>(&format!(
                "/api/v1/processes/occupying?path={}",
                url_encode(&path)
            ))
            .await
            {
                Ok(data) => {
                    st.occ_items.set(data.items);
                    st.occ_loaded.set(true);
                    st.occ_error.set(None);
                }
                Err(message) => {
                    st.occ_items.set(Vec::new());
                    st.occ_loaded.set(true);
                    st.occ_error.set(Some(SharedString::from(message)));
                }
            }
            st.occ_busy.set(false);
        });
    }

    /// 端口页点击 PID：切回进程标签，按 PID 搜索并高亮该进程。
    fn jump_to_process(&self, pid: u32) {
        self.tab.set(ProcessTab::Processes);
        self.search.set(pid.to_string());
        self.highlight.set(Some(pid));
        self.schedule_poll();
        self.load_processes(false);
    }
}

// ---------------------------------------------------------------------------
// 纯逻辑：过滤、排序与进程树缩进
// ---------------------------------------------------------------------------

fn matches_process(info: &ProcessInfo, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    info.pid.to_string() == query
        || info.name.to_ascii_lowercase().contains(query)
        || info.user.to_ascii_lowercase().contains(query)
        || info.cmdline.to_ascii_lowercase().contains(query)
        || info.exe.to_ascii_lowercase().contains(query)
}

fn sort_processes(items: &mut [Rc<ProcessInfo>], key: SortKey) {
    match key {
        SortKey::Cpu => items.sort_by(|a, b| {
            b.cpu_pct
                .partial_cmp(&a.cpu_pct)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        SortKey::Memory => items.sort_by(|a, b| {
            b.mem_pct
                .partial_cmp(&a.mem_pct)
                .unwrap_or(Ordering::Equal)
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        SortKey::Rss => items.sort_by(|a, b| {
            b.rss_bytes
                .cmp(&a.rss_bytes)
                .then_with(|| a.pid.cmp(&b.pid))
        }),
    }
}

/// 沿 ppid 链向上找层级；父进程不在当前列表（含根进程）时按顶层处理。
fn tree_depth(pid: u32, listed: &HashMap<u32, u32>) -> usize {
    let mut depth = 0;
    let mut cursor = pid;
    while depth + 1 < MAX_TREE_DEPTH {
        let Some(&parent) = listed.get(&cursor) else {
            break;
        };
        if parent == cursor || !listed.contains_key(&parent) {
            break;
        }
        depth += 1;
        cursor = parent;
    }
    depth
}

fn process_rows(items: &[Rc<ProcessInfo>], query: &str, sort: SortKey) -> Vec<ProcessRow> {
    let query = query.trim().to_ascii_lowercase();
    let mut selected: Vec<Rc<ProcessInfo>> = items
        .iter()
        .filter(|info| matches_process(info, &query))
        .cloned()
        .collect();
    sort_processes(&mut selected, sort);
    let parents: HashMap<u32, u32> = selected.iter().map(|info| (info.pid, info.ppid)).collect();
    selected
        .into_iter()
        .map(|info| ProcessRow {
            depth: tree_depth(info.pid, &parents),
            info,
        })
        .collect()
}

fn matches_port(info: &PortInfo, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    info.port.to_string().contains(query)
        || info
            .process
            .as_deref()
            .is_some_and(|name| name.to_ascii_lowercase().contains(query))
        || info.pid.is_some_and(|pid| pid.to_string() == query)
}

fn filter_ports(items: &[Rc<PortInfo>], query: &str) -> Vec<Rc<PortInfo>> {
    let query = query.trim().to_ascii_lowercase();
    items
        .iter()
        .filter(|info| matches_port(info, &query))
        .cloned()
        .collect()
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn format_cpu_list(cpus: &[u32]) -> String {
    cpus.iter()
        .map(|cpu| cpu.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn parse_cpu_input(raw: &str) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let cpu: u32 = part.parse().ok()?;
        if !out.contains(&cpu) {
            out.push(cpu);
        }
    }
    if out.is_empty() || out.len() > 64 {
        None
    } else {
        Some(out)
    }
}

fn occupant_kind_label(kind: &str) -> String {
    match kind {
        "fd" => nsh_core::t!("system6_process_kind_fd"),
        "map" => nsh_core::t!("system6_process_kind_map"),
        "cwd" => nsh_core::t!("system6_process_kind_cwd"),
        "exe" => nsh_core::t!("system6_process_kind_exe"),
        _ => nsh_core::t!("system6_process_kind_other"),
    }
}

// ---------------------------------------------------------------------------
// 展示辅助
// ---------------------------------------------------------------------------

fn state_label(state: &str) -> String {
    match state {
        "running" => nsh_core::t!("system6_process_state_running"),
        "sleeping" => nsh_core::t!("system6_process_state_sleeping"),
        "idle" => nsh_core::t!("system6_process_state_idle"),
        "disk-sleep" => nsh_core::t!("system6_process_state_disk_sleep"),
        "stopped" => nsh_core::t!("system6_process_state_stopped"),
        "zombie" => nsh_core::t!("system6_process_state_zombie"),
        "dead" => nsh_core::t!("system6_process_state_dead"),
        other => other.to_string(),
    }
}

fn state_tone(state: &str) -> Tone {
    match state {
        "running" => Tone::Success,
        "sleeping" | "idle" => Tone::Muted,
        "disk-sleep" | "stopped" => Tone::Warning,
        "zombie" | "dead" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn port_tone(state: &str) -> Tone {
    match state {
        "LISTEN" | "UNCONN" => Tone::Success,
        "ESTABLISHED" => Tone::Info,
        "TIME_WAIT" | "CLOSE_WAIT" | "SYN_SENT" | "FIN_WAIT_1" | "FIN_WAIT_2" | "LAST_ACK"
        | "CLOSING" => Tone::Warning,
        "CLOSED" => Tone::Danger,
        _ => Tone::Muted,
    }
}

/// 面板自身进程（仅原生端可知）与 PID 1 不允许发送信号。
#[cfg(not(target_arch = "wasm32"))]
fn current_pid() -> Option<u32> {
    Some(std::process::id())
}

#[cfg(target_arch = "wasm32")]
fn current_pid() -> Option<u32> {
    None
}

fn can_signal(pid: u32) -> bool {
    pid > 1 && current_pid() != Some(pid)
}

fn dt_column(key: &str, title: impl Into<SharedString>, width: f32) -> DataTableColumn {
    let mut column = DataTableColumn::default();
    column.key = key.to_string().into();
    column.title = Some(title.into());
    column.width = Some(px(width));
    column.min_width = Some(px(48.0));
    column
}

fn table_styles() -> DataTableStyles {
    let mut styles = DataTableStyles::default();
    styles.root = Some(PartStyle(
        StyleRefinement::default()
            .bg(move || theme().card)
            .border_1()
            .border_color(move || theme().border)
            .rounded(px(8.0))
            .into(),
    ));
    styles.header = Some(PartStyle(
        StyleRefinement::default()
            .bg(move || theme().background)
            .border_b_1()
            .border_color(move || theme().border)
            .into(),
    ));
    styles.header_cell = Some(PartStyle(
        StyleRefinement::default()
            .px(px(8.0))
            .py(px(6.0))
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground)
            .into(),
    ));
    styles.cell = Some(PartStyle(
        StyleRefinement::default()
            .px(px(8.0))
            .border_b_1()
            .border_color(move || theme().border)
            .text_size(px(12.0))
            .text_color(move || theme().foreground)
            .into(),
    ));
    styles.row_hover = Some(PartStyle(
        StyleRefinement::default().bg(move || theme().accent).into(),
    ));
    styles.row_selected = Some(PartStyle(
        StyleRefinement::default().bg(move || theme().accent).into(),
    ));
    styles.fixed_edge = Some(PartStyle(
        StyleRefinement::default()
            .border_r_1()
            .border_color(move || theme().border)
            .into(),
    ));
    styles
}

/// 批量复选模型与表格键盘导航选中态分开，只保存允许发送信号的 PID。
fn row_checkbox(state: ProcessState, row: u32) -> impl IntoElement {
    let snapshot = state.process_snapshot;
    let pid = snapshot.with_untracked(|snap| snap.rows.get(row as usize).map(|item| item.info.pid));
    let st_border = state.clone();
    let st_bg = state.clone();
    let st_checked = state.clone();
    let st_mark = state.clone();
    let st_change = state.clone();
    checkbox()
        .w(px(20.0))
        .h(px(20.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .border_1()
        .border_color(move || {
            if pid.is_some_and(|pid| st_border.selected.with(|list| list.contains(&pid))) {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if pid.is_some_and(|pid| st_checked.selected.with(|list| list.contains(&pid))) {
                theme().primary
            } else {
                theme().background
            }
        })
        .disabled(move || pid.is_none_or(|pid| !can_signal(pid)))
        .disabled_style(|s| s.opacity(0.45))
        .accessibility_label(pid.map_or_else(String::new, |pid| format!("PID {pid}")))
        .checked(move || pid.is_some_and(|pid| st_bg.selected.with(|list| list.contains(&pid))))
        .on_change(move |value: &bool| {
            if let Some(pid) = st_change
                .process_snapshot
                .with_untracked(|snap| snap.rows.get(row as usize).map(|item| item.info.pid))
                && *value != st_change.selected.with(|list| list.contains(&pid))
                && can_signal(pid)
            {
                st_change.toggle_selected(pid);
            }
        })
        .child(
            text(move || {
                if pid.is_some_and(|pid| st_mark.selected.with(|list| list.contains(&pid))) {
                    "✓"
                } else {
                    ""
                }
            })
            .text_size(px(11.0))
            .text_color(move || theme().primary_foreground),
        )
}

fn small_button(label: impl Into<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
    let label: SharedString = label.into();
    button()
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .hover(move |s| s.bg(move || theme().accent))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(11.0))
                .text_color(move || theme().foreground),
        )
}

fn row_signal_button(
    label: impl Into<SharedString>,
    danger: bool,
    disabled: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    button()
        .h(px(24.0))
        .px(px(8.0))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || theme().background)
        .border_1()
        .border_color(move || {
            if danger {
                theme().destructive.opacity(0.45)
            } else {
                theme().border
            }
        })
        .hover(move |s| {
            s.bg(move || {
                if danger {
                    theme().destructive.opacity(0.08)
                } else {
                    theme().accent
                }
            })
        })
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.45))
        .on_press(press)
        .child(text(label).text_size(px(11.0)).text_color(move || {
            if danger {
                theme().destructive
            } else {
                theme().foreground
            }
        }))
}

pub(super) fn danger_confirm_button(
    label: impl Into<SharedString>,
    busy: Signal<bool>,
    press: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    let label = label.into();
    let pending = press.clone();
    when(busy, move || {
        button_secondary_state(nsh_core::t!("infra4_processing"), || true, pending.clone())
    })
    .otherwise(move || button_danger(label.clone(), press.clone()))
}

fn detail_row(label: impl Into<SharedString>, value: impl Fn() -> String + Copy + 'static) -> View {
    let label: SharedString = label.into();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .child(
            text(label)
                .w(px(48.0))
                .flex_none()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .tooltip(text_tooltip(value))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().foreground),
        )
}

fn copy_detail_row(
    label: impl Into<SharedString>,
    copy_label: String,
    value: impl Fn() -> String + Copy + 'static,
    feedback: Signal<Option<(Tone, String)>>,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(detail_row(label, value).flex_1())
        .child(when(
            move || !value().is_empty(),
            move || {
                copy_button(copy_label.clone(), value, move |tone, msg| {
                    feedback.set(Some((tone, msg)))
                })
            },
        ))
}

fn tab_button(
    label: impl Into<SharedString>,
    tab: ProcessTab,
    current: Signal<ProcessTab>,
    on_select: impl Fn() + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    button()
        .h(px(32.0))
        .px(px(14.0))
        .flex_row()
        .items_center()
        .rounded(px(8.0))
        .bg(move || {
            if current.get() == tab {
                theme().primary
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if current.get() == tab {
                theme().primary
            } else {
                theme().border
            }
        })
        .on_press(on_select)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if current.get() == tab {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn sort_radio(
    key: SortKey,
    label: impl Into<SharedString>,
    sort: Signal<SortKey>,
    state: ProcessState,
) -> impl IntoElement {
    let label: SharedString = label.into();
    radio()
        .checked(move || sort.get() == key)
        .on_change(move |checked: &bool| {
            if *checked {
                state.sort.set(key);
                state.load_processes(false);
            }
        })
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .rounded(px(999.0))
        .border_1()
        .border_color(move || {
            if sort.get() == key {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if sort.get() == key {
                theme().primary
            } else {
                theme().background
            }
        })
        .child(text(label).text_size(px(11.0)).text_color(move || {
            if sort.get() == key {
                theme().primary_foreground
            } else {
                theme().foreground
            }
        }))
}

fn sort_group(state: ProcessState) -> impl IntoElement {
    let sort = state.sort;
    radio_group()
        .axis(Axis::Horizontal)
        .accessibility_label(nsh_core::t!("system6_process_sort"))
        .child(sort_radio(SortKey::Cpu, "CPU", sort, state.clone()))
        .child(sort_radio(
            SortKey::Memory,
            nsh_core::t!("system6_process_sort_memory"),
            sort,
            state.clone(),
        ))
        .child(sort_radio(SortKey::Rss, "RSS", sort, state))
}

// ---------------------------------------------------------------------------
// 页面局部
// ---------------------------------------------------------------------------

/// 页内工具栏行：页面标题与副标题由顶栏统一展示，页内不再重复。
fn page_header(state: ProcessState) -> impl IntoElement {
    let st_processes = state.clone();
    let st_ports = state.clone();
    let st_occ = state.clone();
    crate::ui_layout::action_group()
        .child(tab_button(
            nsh_core::t!("system6_process_tab_processes"),
            ProcessTab::Processes,
            state.tab,
            move || st_processes.select_tab(ProcessTab::Processes),
        ))
        .child(tab_button(
            nsh_core::t!("system6_process_tab_ports"),
            ProcessTab::Ports,
            state.tab,
            move || st_ports.select_tab(ProcessTab::Ports),
        ))
        .child(tab_button(
            nsh_core::t!("system6_process_tab_occupancy"),
            ProcessTab::Occupancy,
            state.tab,
            move || st_occ.select_tab(ProcessTab::Occupancy),
        ))
}

fn processes_toolbar(state: ProcessState) -> impl IntoElement {
    let st_input = state.clone();
    let st_search = state.clone();
    let st_clear = state.clone();
    let st_refresh = state.clone();
    let search = state.search;
    let procs = state.procs;
    let total = state.proc_total;
    let loading = state.proc_loading;
    let selected = state.selected;
    let st_all = state.clone();
    let st_batch_term = state.clone();
    let st_batch_kill = state.clone();
    let st_clear_sel = state.clone();

    view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(icon(Icon::Search).text_color(move || theme().muted_foreground))
        .child(view().flex_1().min_w(px(220.0)).child(text_field(
            nsh_core::t!("system6_process_filter_placeholder"),
            search,
            move |value| {
                st_input.search.set(value);
                st_input.highlight.set(None);
            },
        )))
        .child(small_button(nsh_core::t!("common.search"), move || {
            st_search.load_processes(false);
        }))
        .child(when(
            move || !search.with(String::is_empty),
            move || {
                let st_clear_inner = st_clear.clone();
                small_button(nsh_core::t!("system6_process_clear"), move || {
                    st_clear_inner.search.set(String::new());
                    st_clear_inner.highlight.set(None);
                    st_clear_inner.load_processes(false);
                })
            },
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(nsh_core::t!("system6_process_sort"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(sort_group(state.clone())),
        )
        .child(
            text(move || {
                nsh_core::t!(
                    "system6_process_loaded_count",
                    loaded = procs.with(Vec::len),
                    total = total.get()
                )
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            text(nsh_core::t!("system6_process_auto_refresh"))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(status_badge(
            move || {
                nsh_core::t!(
                    "system6_process_running_count",
                    count = procs.with(|list| list.iter().filter(|p| p.state == "running").count())
                )
            },
            || Tone::Success,
        ))
        .child(status_badge(
            move || {
                nsh_core::t!(
                    "system6_process_abnormal_count",
                    count = procs.with(|list| list
                        .iter()
                        .filter(|p| matches!(p.state.as_str(), "zombie" | "dead"))
                        .count())
                )
            },
            move || {
                if procs.with(|list| {
                    list.iter()
                        .any(|p| matches!(p.state.as_str(), "zombie" | "dead"))
                }) {
                    Tone::Danger
                } else {
                    Tone::Muted
                }
            },
        ))
        .child(small_button(
            nsh_core::t!("system6_process_select_all"),
            move || st_all.select_all_visible(),
        ))
        .child(button_secondary_state(
            move || {
                if loading.get() {
                    nsh_core::t!("infra4_processing")
                } else {
                    nsh_core::t!("common.refresh")
                }
            },
            move || loading.get(),
            move || {
                st_refresh.load_processes(false);
            },
        ))
        .child(when(
            move || !selected.with(Vec::is_empty),
            move || {
                let st_term = st_batch_term.clone();
                let st_kill = st_batch_kill.clone();
                let st_clear = st_clear_sel.clone();
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        text(move || {
                            nsh_core::t!(
                                "system6_process_selected_count",
                                count = selected.with(Vec::len)
                            )
                        })
                        .text_size(px(11.0))
                        .text_color(move || theme().primary),
                    )
                    .child(small_button(
                        nsh_core::t!("system6_process_batch_term"),
                        move || {
                            st_term.open_batch_confirm(SignalKind::Term);
                        },
                    ))
                    .child(small_button(
                        nsh_core::t!("system6_process_batch_kill"),
                        move || {
                            st_kill.open_batch_confirm(SignalKind::Kill);
                        },
                    ))
                    .child(small_button(
                        nsh_core::t!("system6_process_clear_selection"),
                        move || st_clear.clear_selected(),
                    ))
            },
        ))
}

fn process_columns(state: ProcessState) -> Vec<DataTableColumn> {
    let snapshot = state.process_snapshot;
    let info = move |row: u32| {
        snapshot.with_untracked(|snap| snap.rows.get(row as usize).map(|item| item.info.clone()))
    };
    let depth = move |row: u32| {
        snapshot.with_untracked(|snap| {
            snap.rows
                .get(row as usize)
                .map_or(0.0, |item| item.depth as f32 * INDENT_STEP)
        })
    };

    let mut select = dt_column("select", "", COL_SELECT);
    select.min_width = Some(px(COL_SELECT));
    select.max_width = Some(px(COL_SELECT));
    select.resizable = Some(false);
    select.movable = Some(false);
    select.selectable = Some(false);
    select.fixed = ColumnFixed::Left;
    let st_select = state.clone();
    select.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        row_checkbox(st_select.clone(), cell.row)
    }));

    let mut pid = dt_column("pid", "PID", COL_PID);
    let st_highlight = state.clone();
    pid.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let highlighted = info(cell.row).is_some_and(|item| {
            st_highlight
                .highlight
                .with(|value| *value == Some(item.pid))
        });
        view()
            .w_full()
            .h_full()
            .flex_row()
            .items_center()
            .bg(move || {
                if highlighted {
                    theme().accent
                } else {
                    theme().card
                }
            })
            .child(
                text(cell.text.clone())
                    .text_size(px(12.0))
                    .text_color(move || theme().foreground),
            )
            .into_element()
    }));

    let mut name = dt_column("name", nsh_core::t!("system6_process_col_name"), COL_NAME);
    name.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let label = info(cell.row)
            .map(|item| item.name.clone())
            .unwrap_or_default();
        let tip = label.clone();
        view()
            .w_full()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .child(view().w(px(depth(cell.row))).flex_none())
            .child(
                text(label)
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground)
                    .overflow_hidden()
                    .truncate()
                    .tooltip(text_tooltip(SharedString::from(tip))),
            )
            .into_element()
    }));

    let mut state_col = dt_column(
        "state",
        nsh_core::t!("system6_process_col_state"),
        COL_STATE,
    );
    state_col.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let (label, tone) = info(cell.row)
            .map(|item| (state_label(&item.state), state_tone(&item.state)))
            .unwrap_or_else(|| (String::new(), Tone::Muted));
        status_badge(label, move || tone).into_element()
    }));

    let mut cpu = dt_column("cpu", "CPU%", COL_CPU);
    cpu.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let label = info(cell.row).map_or_else(String::new, |item| format!("{:.1}%", item.cpu_pct));
        text(label)
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground)
            .into_element()
    }));

    let mut mem = dt_column("mem", nsh_core::t!("system6_process_col_mem"), COL_MEM);
    mem.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let label = info(cell.row).map_or_else(String::new, |item| format!("{:.1}%", item.mem_pct));
        text(label)
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground)
            .into_element()
    }));

    let mut rss = dt_column("rss", "RSS", COL_RSS);
    rss.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let label = info(cell.row).map_or_else(String::new, |item| fmt_bytes(item.rss_bytes));
        text(label)
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground)
            .into_element()
    }));

    let mut actions = dt_column(
        "actions",
        nsh_core::t!("system6_process_col_actions"),
        COL_ACTIONS,
    );
    actions.selectable = Some(false);
    actions.resizable = Some(false);
    actions.movable = Some(false);
    let st_detail = state.clone();
    let st_term = state.clone();
    let st_kill = state.clone();
    actions.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let row = cell.row;
        let st_d = st_detail.clone();
        let st_t = st_term.clone();
        let st_k = st_kill.clone();
        let blocked = move || info(row).is_none_or(|item| !can_signal(item.pid));
        view()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .child(row_signal_button(
                nsh_core::t!("system6_process_action_detail"),
                false,
                || false,
                move || {
                    if let Some(item) = info(row) {
                        st_d.open_detail(&item);
                    }
                },
            ))
            .child(row_signal_button(
                nsh_core::t!("system6_process_action_term"),
                false,
                blocked,
                move || {
                    if let Some(item) = info(row)
                        && can_signal(item.pid)
                    {
                        st_t.open_confirm(&item, SignalKind::Term);
                    }
                },
            ))
            .child(row_signal_button(
                nsh_core::t!("system6_process_action_kill"),
                true,
                blocked,
                move || {
                    if let Some(item) = info(row)
                        && can_signal(item.pid)
                    {
                        st_k.open_confirm(&item, SignalKind::Kill);
                    }
                },
            ))
            .into_element()
    }));

    vec![
        select,
        pid,
        name,
        dt_column("ppid", nsh_core::t!("system6_process_col_ppid"), COL_PPID),
        dt_column("user", nsh_core::t!("system6_process_col_user"), COL_USER),
        state_col,
        cpu,
        mem,
        rss,
        dt_column(
            "cmdline",
            nsh_core::t!("system6_process_col_cmdline"),
            COL_CMDLINE,
        ),
        actions,
    ]
}

fn processes_panel(state: ProcessState) -> impl IntoElement {
    let st_refresh = state.clone();
    let st_clear = state.clone();
    let st_table = state.clone();
    let st_activate = state.clone();
    let snapshot = state.process_snapshot;
    let search = state.search;
    let error = state.proc_error;
    let loaded = state.procs_loaded;
    let columns = process_columns(state.clone());

    card()
        .child(processes_toolbar(state))
        .child(when(
            move || error.with(Option::is_some),
            move || {
                inline_alert(
                    move || {
                        error
                            .get()
                            .map(|value| value.to_string())
                            .unwrap_or_default()
                    },
                    || Tone::Danger,
                )
            },
        ))
        .child(dynamic(move || {
            if !loaded.get() && error.with(Option::is_none) {
                return crate::ui_layout::loading_state(nsh_core::t!(
                    "system6_process_loading_processes"
                ))
                .into_element();
            }
            if loaded.get()
                && error.with(Option::is_none)
                && snapshot.with(|snap| snap.rows.is_empty())
            {
                let query = search.get();
                let filtered = !query.trim().is_empty();
                let title = if filtered {
                    nsh_core::t!("system6_process_empty_filtered_title")
                } else {
                    nsh_core::t!("system6_process_empty_processes_title")
                };
                let desc = if filtered {
                    nsh_core::t!("system6_process_empty_filtered_desc", query = query.trim())
                } else {
                    nsh_core::t!("system6_process_empty_processes_desc")
                };
                let action = if filtered {
                    let st = st_clear.clone();
                    button_secondary(nsh_core::t!("system6_process_clear_filter"), move || {
                        st.search.set(String::new());
                        st.highlight.set(None);
                        st.load_processes(false);
                    })
                    .into_element()
                } else {
                    let st = st_refresh.clone();
                    button_secondary(
                        nsh_core::t!("system6_process_refresh_processes"),
                        move || st.load_processes(false),
                    )
                    .into_element()
                };
                return crate::ui_layout::empty_state(
                    SharedString::from(title),
                    Some(desc),
                    Some(action),
                )
                .into_element();
            }
            data_table()
                .w_full()
                .h(px(TABLE_HEIGHT))
                .row_height(px(TABLE_ROW_HEIGHT))
                .header_height(px(TABLE_HEADER_HEIGHT))
                .columns(columns.clone())
                .data(move || snapshot.with(|snap| snap.data.clone()))
                .row_selectable(true)
                .column_selectable(false)
                .row_header(false)
                .styles(table_styles)
                .accessibility_label(nsh_core::t!("system6_process_table_label"))
                .component_ref(&st_table.process_table_ref)
                .on_row_activate({
                    let st = st_activate.clone();
                    move |row: &u32| st.activate_process_row(*row)
                })
                .into_element()
        }))
}

fn ports_toolbar(state: ProcessState) -> impl IntoElement {
    let st_input = state.clone();
    let st_clear = state.clone();
    let st_refresh = state.clone();
    let filter = state.port_filter;
    let ports = state.ports;
    let loading = state.port_loading;

    view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(icon(Icon::Search).text_color(move || theme().muted_foreground))
        .child(view().flex_1().min_w(px(220.0)).child(text_field(
            nsh_core::t!("system6_process_port_filter_placeholder"),
            filter,
            move |value| st_input.port_filter.set(value),
        )))
        .child(when(
            move || !filter.with(String::is_empty),
            move || {
                let st_clear_inner = st_clear.clone();
                small_button(nsh_core::t!("system6_process_clear"), move || {
                    st_clear_inner.port_filter.set(String::new());
                })
            },
        ))
        .child(
            text(nsh_core::t!("system6_process_port_jump_hint"))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(status_badge(
            move || {
                nsh_core::t!(
                    "system6_process_port_listen_count",
                    count = ports.with(|list| list
                        .iter()
                        .filter(|p| matches!(p.state.as_str(), "LISTEN" | "UNCONN"))
                        .count())
                )
            },
            || Tone::Success,
        ))
        .child(status_badge(
            move || {
                nsh_core::t!(
                    "system6_process_port_established_count",
                    count =
                        ports.with(|list| list.iter().filter(|p| p.state == "ESTABLISHED").count())
                )
            },
            || Tone::Info,
        ))
        .child(
            text(move || nsh_core::t!("system6_process_port_total", count = ports.with(Vec::len)))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(button_secondary_state(
            move || {
                if loading.get() {
                    nsh_core::t!("infra4_processing")
                } else {
                    nsh_core::t!("common.refresh")
                }
            },
            move || loading.get(),
            move || {
                st_refresh.load_ports(false);
            },
        ))
}

fn port_columns(state: ProcessState) -> Vec<DataTableColumn> {
    let snapshot = state.port_snapshot;
    let port_at =
        move |row: u32| snapshot.with_untracked(|snap| snap.rows.get(row as usize).cloned());

    let mut proto = dt_column(
        "proto",
        nsh_core::t!("system6_process_col_proto"),
        COL_PROTO,
    );
    proto.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        status_badge(cell.text.clone(), || Tone::Info).into_element()
    }));

    let mut state_col = dt_column(
        "state",
        nsh_core::t!("system6_process_col_state"),
        COL_PORT_STATE,
    );
    state_col.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let (label, tone) = port_at(cell.row)
            .map(|port| (port.state.clone(), port_tone(&port.state)))
            .unwrap_or_else(|| (cell.text.to_string(), Tone::Muted));
        status_badge(label, move || tone).into_element()
    }));

    let mut pid = dt_column("pid", "PID", COL_PORT_PID);
    let st_jump = state.clone();
    pid.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let row = cell.row;
        let st = st_jump.clone();
        let has_pid = port_at(row).is_some_and(|port| port.pid.is_some());
        button()
            .h(px(22.0))
            .px(px(6.0))
            .rounded(px(5.0))
            .flex_row()
            .items_center()
            .hover(move |s| s.bg(move || theme().accent))
            .disabled(move || !has_pid)
            .disabled_style(|s| s.opacity(0.6))
            .on_press(move || {
                if let Some(port_pid) = port_at(row).and_then(|port| port.pid) {
                    st.jump_to_process(port_pid);
                }
            })
            .child(
                text(cell.text.clone())
                    .text_size(px(12.0))
                    .text_color(move || {
                        if has_pid {
                            theme().primary
                        } else {
                            theme().muted_foreground
                        }
                    }),
            )
            .into_element()
    }));

    let mut actions = dt_column(
        "actions",
        nsh_core::t!("system6_process_col_actions"),
        COL_PORT_ACTIONS,
    );
    actions.selectable = Some(false);
    actions.resizable = Some(false);
    actions.movable = Some(false);
    let st_conn = state.clone();
    actions.render_cell = Some(Renderer::new(move |cell: &DataTableCell| {
        let row = cell.row;
        let st = st_conn.clone();
        row_signal_button(
            nsh_core::t!("system6_process_action_connect"),
            false,
            || false,
            move || {
                if let Some(port) = port_at(row) {
                    st.open_connections(port.port);
                }
            },
        )
        .into_element()
    }));

    vec![
        proto,
        dt_column(
            "address",
            nsh_core::t!("system6_process_col_address"),
            COL_ADDRESS,
        ),
        dt_column("port", nsh_core::t!("system6_process_col_port"), COL_PORT),
        state_col,
        pid,
        dt_column(
            "process",
            nsh_core::t!("system6_process_col_process"),
            COL_PROCESS,
        ),
        actions,
    ]
}

fn ports_panel(state: ProcessState) -> impl IntoElement {
    let st_refresh = state.clone();
    let st_clear = state.clone();
    let st_table = state.clone();
    let st_activate = state.clone();
    let snapshot = state.port_snapshot;
    let ports = state.ports;
    let filter = state.port_filter;
    let error = state.port_error;
    let loaded = state.ports_loaded;
    let columns = port_columns(state.clone());

    card()
        .child(ports_toolbar(state))
        .child(when(
            move || error.with(Option::is_some),
            move || {
                inline_alert(
                    move || {
                        error
                            .get()
                            .map(|value| value.to_string())
                            .unwrap_or_default()
                    },
                    || Tone::Danger,
                )
            },
        ))
        .child(dynamic(move || {
            if !loaded.get() && error.with(Option::is_none) {
                return crate::ui_layout::loading_state(nsh_core::t!(
                    "system6_process_loading_ports"
                ))
                .into_element();
            }
            if loaded.get() && error.with(Option::is_none) && ports.with(Vec::is_empty) {
                let st_refresh = st_refresh.clone();
                return crate::ui_layout::empty_state(
                    SharedString::from(nsh_core::t!("system6_process_empty_ports_title")),
                    Some(nsh_core::t!("system6_process_empty_ports_desc")),
                    Some(
                        button_secondary(
                            nsh_core::t!("system6_process_refresh_ports"),
                            move || st_refresh.load_ports(false),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            if loaded.get()
                && error.with(Option::is_none)
                && snapshot.with(|snap| snap.rows.is_empty())
            {
                let query = filter.get();
                return crate::ui_layout::empty_state(
                    SharedString::from(nsh_core::t!("system6_process_empty_port_filtered_title")),
                    Some(nsh_core::t!(
                        "system6_process_empty_port_filtered_desc",
                        query = query.trim()
                    )),
                    Some(
                        button_secondary(nsh_core::t!("system6_process_clear_filter"), {
                            let st = st_clear.clone();
                            move || st.port_filter.set(String::new())
                        })
                        .into_element(),
                    ),
                )
                .into_element();
            }
            data_table()
                .w_full()
                .h(px(TABLE_HEIGHT))
                .row_height(px(TABLE_ROW_HEIGHT))
                .header_height(px(TABLE_HEADER_HEIGHT))
                .columns(columns.clone())
                .data(move || snapshot.with(|snap| snap.data.clone()))
                .row_selectable(true)
                .column_selectable(false)
                .row_header(false)
                .styles(table_styles)
                .accessibility_label(nsh_core::t!("system6_process_ports_table_label"))
                .component_ref(&st_table.port_table_ref)
                .on_row_activate({
                    let st = st_activate.clone();
                    move |row: &u32| st.activate_port_row(*row)
                })
                .into_element()
        }))
}

fn confirm_modal(state: ProcessState) -> impl IntoElement {
    let target = state.confirm;
    let error = state.confirm_error;
    let busy = state.busy;
    let st_cancel = state.clone();
    let st_confirm = state.clone();
    let st_close = state.clone();

    when(
        move || target.get().is_some(),
        move || {
            let signal = target.with(|item| item.as_ref().map(|item| item.signal));
            let is_kill = signal == Some(SignalKind::Kill);
            let title = match signal {
                Some(kind) => {
                    nsh_core::t!(
                        "system6_process_confirm_title_sig",
                        signal = kind.api_value()
                    )
                }
                None => nsh_core::t!("system6_process_confirm_title"),
            };
            let signal_label = if is_kill { "SIGKILL" } else { "SIGTERM" };
            let signal_tone = if is_kill { Tone::Danger } else { Tone::Warning };
            let on_close_state = st_close.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || {
                if !busy.get_untracked() {
                    on_close_state.close_confirm();
                }
            });
            let st_cancel_button = st_cancel.clone();
            let st_confirm_button = st_confirm.clone();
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
                        .gap(px(8.0))
                        .child(status_badge(signal_label, move || signal_tone))
                        .child(
                            text(if is_kill {
                                nsh_core::t!("system6_process_confirm_desc_kill")
                            } else {
                                nsh_core::t!("system6_process_confirm_desc_term")
                            })
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(detail_row("PID", move || {
                    target
                        .get()
                        .map(|item| item.pid.to_string())
                        .unwrap_or_default()
                }))
                .child(detail_row(
                    nsh_core::t!("system6_process_col_name"),
                    move || target.get().map(|item| item.name).unwrap_or_default(),
                ))
                .child(detail_row(
                    nsh_core::t!("system6_process_col_user"),
                    move || target.get().map(|item| item.user).unwrap_or_default(),
                ))
                .child(detail_row(
                    nsh_core::t!("system6_process_col_cmdline"),
                    move || target.get().map(|item| item.cmdline).unwrap_or_default(),
                ))
                .child(
                    text(move || match target.get().map(|item| item.signal) {
                        Some(SignalKind::Kill) => {
                            nsh_core::t!("system6_process_confirm_impact_kill")
                        }
                        _ => nsh_core::t!("system6_process_confirm_impact_term"),
                    })
                    .text_size(px(12.0))
                    .line_height(px(19.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(nsh_core::t!("system6_process_confirm_ticks_hint"))
                        .text_size(px(11.0))
                        .line_height(px(17.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(when(
                    move || error.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || {
                                error
                                    .get()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default()
                            },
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
                    nsh_core::t!("common.cancel"),
                    move || busy.get(),
                    move || st_cancel_button.close_confirm(),
                ))
                .child(danger_confirm_button(
                    nsh_core::t!("system6_process_confirm_action"),
                    busy,
                    move || st_confirm_button.submit_signal(),
                ));
            modal_frame(
                ModalFrame::new(title, 480.0, on_close, body)
                    .subtitle(nsh_core::t!("system6_process_confirm_subtitle"))
                    .badge(nsh_core::t!("chrome2_command_danger"), Tone::Danger)
                    .footer(footer),
            )
        },
    )
}

fn occupancy_panel(state: ProcessState) -> impl IntoElement {
    let st_rows = state.clone();
    let st_input = state.clone();
    let st_search = state.clone();
    let st_requery = state.clone();
    let path = state.occ_path;
    let items_sig = state.occ_items;
    let loaded = state.occ_loaded;
    let error = state.occ_error;
    let busy = state.occ_busy;

    card()
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(icon(Icon::Search).text_color(move || theme().muted_foreground))
                .child(view().flex_1().min_w(px(240.0)).child(text_field(
                    nsh_core::t!("system6_process_occ_placeholder"),
                    path,
                    move |value| st_input.occ_path.set(value),
                )))
                .child(button_secondary_state(
                    nsh_core::t!("system6_process_occ_query"),
                    move || busy.get(),
                    move || st_search.search_occupancy(),
                ))
                .child(status_badge(
                    move || {
                        nsh_core::t!(
                            "system6_process_occ_count",
                            count = items_sig.with(Vec::len)
                        )
                    },
                    move || {
                        if items_sig.with(Vec::len) > 0 {
                            Tone::Info
                        } else {
                            Tone::Muted
                        }
                    },
                ))
                .child(
                    text(nsh_core::t!("system6_process_occ_scan_hint"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(when(
            move || error.with(Option::is_some),
            move || {
                inline_alert(
                    move || {
                        error
                            .get()
                            .map(|value| value.to_string())
                            .unwrap_or_default()
                    },
                    || Tone::Danger,
                )
            },
        ))
        .child(dynamic(move || {
            if error.with(Option::is_some) {
                return view().into_element();
            }
            if !loaded.get() {
                return crate::ui_layout::empty_state(
                    SharedString::from(nsh_core::t!("system6_process_occ_wait_title")),
                    Some(nsh_core::t!("system6_process_occ_wait_desc")),
                    None,
                )
                .into_element();
            }
            if items_sig.with(Vec::is_empty) {
                let st = st_requery.clone();
                return crate::ui_layout::empty_state(
                    SharedString::from(nsh_core::t!("system6_process_occ_empty_title")),
                    Some(nsh_core::t!("system6_process_occ_empty_desc")),
                    Some(
                        button_secondary(nsh_core::t!("system6_process_occ_requery"), move || {
                            st.search_occupancy();
                        })
                        .into_element(),
                    ),
                )
                .into_element();
            }
            let st_row_state = st_rows.clone();
            let rows = each(
                move || items_sig.get(),
                |item: &Occupant| (item.pid, item.kind.clone(), item.detail.clone()),
                move |item, _index| {
                    let st = st_row_state.clone();
                    dynamic(move || {
                        let st_click = st.clone();
                        let occ = item.get();
                        let pid = occ.pid;
                        view()
                            .w_full()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(5.0))
                            .border_b_1()
                            .border_color(move || theme().border)
                            .child(
                                text(occ.pid.to_string())
                                    .w(px(64.0))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().foreground),
                            )
                            .child(
                                text(occ.name)
                                    .w(px(150.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(move || theme().foreground),
                            )
                            .child(
                                text(occ.user)
                                    .w(px(80.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(status_badge(occupant_kind_label(&occ.kind), || Tone::Info))
                            .child(
                                text(occ.detail)
                                    .flex_1()
                                    .min_w(px(120.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(row_signal_button(
                                nsh_core::t!("system6_process_action_view_process"),
                                false,
                                || false,
                                move || {
                                    st_click.jump_to_process(pid);
                                },
                            ))
                            .into_element()
                    })
                },
            );
            scroll()
                .w_full()
                .min_w(px(0.0))
                .child(view().w_full().flex_col().child(rows))
                .into_element()
        }))
}

fn batch_modal(state: ProcessState) -> impl IntoElement {
    let kind = state.batch_confirm;
    let error = state.batch_error;
    let busy = state.batch_busy;
    let selected = state.selected;
    let st_cancel = state.clone();
    let st_confirm = state.clone();
    let st_close = state.clone();

    when(
        move || kind.get().is_some(),
        move || {
            let current = kind.get();
            let is_kill = current == Some(SignalKind::Kill);
            let signal_label = if is_kill { "SIGKILL" } else { "SIGTERM" };
            let signal_tone = if is_kill { Tone::Danger } else { Tone::Warning };
            let title = match current {
                Some(item) => {
                    nsh_core::t!("system6_process_batch_title_sig", signal = item.api_value())
                }
                None => nsh_core::t!("system6_process_batch_title"),
            };
            let cancel = st_cancel.clone();
            let confirm = st_confirm.clone();
            let close_state = st_close.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || {
                if !busy.get_untracked() {
                    close_state.close_batch_confirm();
                }
            });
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
                        .gap(px(8.0))
                        .child(status_badge(signal_label, move || signal_tone))
                        .child(status_badge(
                            move || {
                                nsh_core::t!(
                                    "system6_process_selected_count",
                                    count = selected.with(Vec::len)
                                )
                            },
                            || Tone::Info,
                        )),
                )
                .child(
                    text(move || {
                        nsh_core::t!(
                            "system6_process_batch_impact",
                            count = selected.with(Vec::len),
                            signal = kind.get().map(|item| item.api_value()).unwrap_or("")
                        )
                    })
                    .text_size(px(12.0))
                    .line_height(px(19.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(when(
                    move || error.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || {
                                error
                                    .get()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default()
                            },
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
                    nsh_core::t!("common.cancel"),
                    move || busy.get(),
                    move || cancel.close_batch_confirm(),
                ))
                .child(danger_confirm_button(
                    nsh_core::t!("system6_process_confirm_action"),
                    busy,
                    move || confirm.submit_batch(),
                ));
            modal_frame(
                ModalFrame::new(title, 460.0, on_close, body)
                    .subtitle(nsh_core::t!("system6_process_batch_subtitle"))
                    .badge(nsh_core::t!("chrome2_command_danger"), Tone::Danger)
                    .footer(footer),
            )
        },
    )
}

fn section_hint(label: impl Into<SharedString>) -> impl IntoElement {
    let label: SharedString = label.into();
    text(label)
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().muted_foreground)
}

fn mono_block(value: impl IntoReactive<SharedString> + 'static) -> impl IntoElement {
    text(value)
        .w_full()
        .min_w(px(0.0))
        .text_size(px(11.0))
        .line_height(px(16.0))
        .text_color(move || theme().muted_foreground)
}

fn detail_modal(state: ProcessState) -> impl IntoElement {
    let detail = state.detail;
    let pid_sig = state.detail_pid;
    let error = state.detail_error;
    let notice = state.detail_notice;
    let busy = state.detail_busy;
    let nice = state.nice_input;
    let affinity = state.affinity_input;
    let st_close = state.clone();
    let st_refresh = state.clone();
    let st_nice = state.clone();
    let st_aff = state.clone();

    when(
        move || pid_sig.get().is_some(),
        move || {
            let close = st_close.clone();
            let refresh = st_refresh.clone();
            let apply_nice = st_nice.clone();
            let apply_aff = st_aff.clone();
            let close_state = st_close.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || {
                if !busy.get_untracked() {
                    close_state.close_detail();
                }
            });
            let title = nsh_core::t!(
                "system6_process_detail_title",
                pid = pid_sig.get().unwrap_or_default()
            );
            let copied = signal(None);
            let body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(when(
                    move || detail.with(|d| d.is_some()),
                    move || {
                        status_badge(
                            move || {
                                detail.with(|d| {
                                    d.as_ref()
                                        .map(|d| state_label(&d.info.state))
                                        .unwrap_or_default()
                                })
                            },
                            move || {
                                detail.with(|d| {
                                    d.as_ref()
                                        .map(|d| state_tone(&d.info.state))
                                        .unwrap_or(Tone::Muted)
                                })
                            },
                        )
                    },
                ))
                .child(when(
                    move || error.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || {
                                error
                                    .get()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default()
                            },
                            || Tone::Danger,
                        )
                    },
                ))
                .child(when(
                    move || notice.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || {
                                notice
                                    .get()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default()
                            },
                            || Tone::Success,
                        )
                    },
                ))
                .child(inline_feedback(copied))
                .child(when(
                    move || busy.get() && detail.with(Option::is_some),
                    || crate::ui_layout::loading_state(nsh_core::t!("infra4_processing")),
                ))
                .child(when(
                    move || detail.get().is_none() && error.with(Option::is_none),
                    || {
                        crate::ui_layout::loading_state(nsh_core::t!(
                            "system6_process_detail_loading"
                        ))
                    },
                ))
                .child(when(
                    move || detail.get().is_none() && error.with(Option::is_some),
                    || {
                        crate::ui_layout::empty_state(
                            SharedString::from(nsh_core::t!("system6_process_detail_error_title")),
                            Some(nsh_core::t!("system6_process_detail_error_desc")),
                            None,
                        )
                    },
                ))
                .child(when(
                    move || detail.get().is_some(),
                    move || {
                        let apply_nice = apply_nice.clone();
                        let apply_aff = apply_aff.clone();
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                scroll().w_full().min_w(px(0.0)).max_h(px(440.0)).child(
                                    view()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_col_name"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| d.info.name)
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(copy_detail_row(
                                            "PID",
                                            nsh_core::t!("system5_copy_id"),
                                            move || {
                                                pid_sig
                                                    .get()
                                                    .map(|pid| pid.to_string())
                                                    .unwrap_or_default()
                                            },
                                            copied,
                                        ))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_col_user"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| {
                                                        format!(
                                                            "{} · PPID {}",
                                                            d.info.user, d.info.ppid
                                                        )
                                                    })
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_detail_priority"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| format!("nice {}", d.info.nice))
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_detail_threads"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| {
                                                        nsh_core::t!(
                                                            "system6_process_detail_threads_value",
                                                            total = d.info.threads,
                                                            listed = d.threads.len()
                                                        )
                                                    })
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_detail_fds"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| {
                                                        nsh_core::t!(
                                                            "system6_process_detail_fds_value",
                                                            total = d.info.fds,
                                                            listed = d.fds_total
                                                        )
                                                    })
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_detail_started"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| {
                                                        crate::pages::format_datetime_utc8(
                                                            d.info.started_at.saturating_mul(1000),
                                                        )
                                                    })
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_detail_resource"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| {
                                                        nsh_core::t!(
                                                            "system6_process_detail_resource_value",
                                                            cpu = format!("{:.1}", d.info.cpu_pct),
                                                            mem = format!("{:.1}", d.info.mem_pct),
                                                            rss = fmt_bytes(d.info.rss_bytes)
                                                        )
                                                    })
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(detail_row("IO", move || {
                                            detail
                                                .get()
                                                .map(|d| {
                                                    nsh_core::t!(
                                                        "system6_process_detail_io_value",
                                                        read = fmt_bytes(d.info.io_read_bytes),
                                                        write = fmt_bytes(d.info.io_write_bytes)
                                                    )
                                                })
                                                .unwrap_or_default()
                                        }))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_detail_affinity"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| format_cpu_list(&d.cpus_allowed))
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(detail_row(
                                            nsh_core::t!("system6_process_detail_cmdline"),
                                            move || {
                                                detail
                                                    .get()
                                                    .map(|d| d.info.cmdline)
                                                    .unwrap_or_default()
                                            },
                                        ))
                                        .child(copy_detail_row(
                                            nsh_core::t!("system6_process_detail_exe"),
                                            nsh_core::t!("files_ui.copy_path"),
                                            move || {
                                                detail.with(|d| {
                                                    d.as_ref()
                                                        .map(|d| d.info.exe.clone())
                                                        .unwrap_or_default()
                                                })
                                            },
                                            copied,
                                        ))
                                        .child(copy_detail_row(
                                            nsh_core::t!("system6_process_detail_cwd"),
                                            nsh_core::t!("files_ui.copy_path"),
                                            move || {
                                                detail.with(|d| {
                                                    d.as_ref()
                                                        .map(|d| d.info.cwd.clone())
                                                        .unwrap_or_default()
                                                })
                                            },
                                            copied,
                                        ))
                                        .child(section_hint(nsh_core::t!(
                                            "system6_process_detail_env_title"
                                        )))
                                        .child(mono_block(move || {
                                            detail
                                                .get()
                                                .map(|d| {
                                                    if d.environ.is_empty() {
                                                        nsh_core::t!(
                                                            "system6_process_detail_env_empty"
                                                        )
                                                    } else {
                                                        d.environ
                                                            .iter()
                                                            .take(12)
                                                            .cloned()
                                                            .collect::<Vec<_>>()
                                                            .join("\n")
                                                    }
                                                })
                                                .unwrap_or_default()
                                        }))
                                        .child(section_hint(nsh_core::t!(
                                            "system6_process_detail_fds_title"
                                        )))
                                        .child(mono_block(move || {
                                            detail
                                                .get()
                                                .map(|d| {
                                                    if d.fds.is_empty() {
                                                        nsh_core::t!(
                                                            "system6_process_detail_fds_empty"
                                                        )
                                                    } else {
                                                        nsh_core::t!(
                                                            "system6_process_detail_fds_list",
                                                            total = d.fds_total,
                                                            items = d
                                                                .fds
                                                                .iter()
                                                                .take(20)
                                                                .map(|f| format!(
                                                                    "fd {} [{}] {}",
                                                                    f.fd, f.kind, f.target
                                                                ))
                                                                .collect::<Vec<_>>()
                                                                .join("\n")
                                                        )
                                                    }
                                                })
                                                .unwrap_or_default()
                                        }))
                                        .child(section_hint(nsh_core::t!(
                                            "system6_process_detail_maps_title"
                                        )))
                                        .child(mono_block(move || {
                                            detail
                                                .get()
                                                .map(|d| {
                                                    let maps = if d.maps.is_empty() {
                                                        nsh_core::t!(
                                                            "system6_process_detail_maps_empty"
                                                        )
                                                    } else {
                                                        d.maps
                                                            .iter()
                                                            .take(12)
                                                            .map(|m| {
                                                                format!(
                                                                    "{:>8} KB  {}  {}",
                                                                    m.size_kb, m.perms, m.path
                                                                )
                                                            })
                                                            .collect::<Vec<_>>()
                                                            .join("\n")
                                                    };
                                                    nsh_core::t!(
                                                        "system6_process_detail_maps_list",
                                                        total = d.maps_total,
                                                        maps = maps,
                                                        pss = d.smaps.pss_kb,
                                                        rss = d.smaps.rss_kb,
                                                        shared = d.smaps.shared_clean_kb,
                                                        dirty = d.smaps.private_dirty_kb
                                                    )
                                                })
                                                .unwrap_or_default()
                                        }))
                                        .child(section_hint(nsh_core::t!(
                                            "system6_process_detail_threads_title"
                                        )))
                                        .child(mono_block(move || {
                                            detail
                                                .get()
                                                .map(|d| {
                                                    if d.threads.is_empty() {
                                                        nsh_core::t!(
                                                            "system6_process_detail_threads_empty"
                                                        )
                                                    } else {
                                                        nsh_core::t!(
                                                            "system6_process_detail_threads_list",
                                                            total = d.threads_total,
                                                            items = d
                                                                .threads
                                                                .iter()
                                                                .take(16)
                                                                .map(|t| format!(
                                                                    "{}  {}  {}",
                                                                    t.tid, t.name, t.state
                                                                ))
                                                                .collect::<Vec<_>>()
                                                                .join("\n")
                                                        )
                                                    }
                                                })
                                                .unwrap_or_default()
                                        })),
                                ),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(section_hint("nice"))
                                            .child(view().w(px(64.0)).child(text_field(
                                                "0".to_string(),
                                                nice,
                                                move |value| nice.set(value),
                                            )))
                                            .child(button_secondary_state(
                                                nsh_core::t!("system6_process_detail_apply_nice"),
                                                move || busy.get(),
                                                move || apply_nice.detail_renice(),
                                            )),
                                    )
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(section_hint(nsh_core::t!(
                                                "system6_process_detail_affinity"
                                            )))
                                            .child(view().w(px(130.0)).child(text_field(
                                                "0,1".to_string(),
                                                affinity,
                                                move |value| affinity.set(value),
                                            )))
                                            .child(button_secondary_state(
                                                nsh_core::t!(
                                                    "system6_process_detail_apply_affinity"
                                                ),
                                                move || busy.get(),
                                                move || apply_aff.detail_affinity(),
                                            )),
                                    ),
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
                    nsh_core::t!("common.refresh"),
                    move || busy.get(),
                    move || refresh.load_detail(),
                ))
                .child(button_secondary_state(
                    nsh_core::t!("common.close"),
                    move || busy.get(),
                    move || close.close_detail(),
                ));
            modal_frame(
                ModalFrame::new(title, 660.0, on_close, body)
                    .subtitle(nsh_core::t!("system6_process_detail_subtitle"))
                    .footer(footer),
            )
        },
    )
}

fn connections_modal(state: ProcessState) -> impl IntoElement {
    let port = state.conn_port;
    let items = state.conn_items;
    let error = state.conn_error;
    let notice = state.conn_notice;
    let busy = state.conn_busy;
    let confirming = state.conn_confirm;
    let st_close = state.clone();
    let st_close_owner = state.clone();
    let st_empty = state.clone();
    let st_refresh = state.clone();
    let st_toggle = state.clone();
    let st_disconnect = state.clone();

    when(
        move || port.get().is_some(),
        move || {
            let close = st_close.clone();
            let refresh = st_refresh.clone();
            let toggle = st_toggle.clone();
            let disconnect = st_disconnect.clone();
            let close_owner = st_close_owner.clone();
            let st_empty = st_empty.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || {
                if !busy.get_untracked() {
                    close_owner.close_connections();
                }
            });
            let copied = signal(None);
            let rows = each(
                move || items.get(),
                |item: &ConnInfo| {
                    (
                        item.proto.clone(),
                        item.local_addr.clone(),
                        item.local_port,
                        item.remote_addr.clone(),
                        item.remote_port,
                    )
                },
                move |item, _index| {
                    dynamic(move || {
                        let conn = item.get();
                        let owner = match (&conn.process, conn.pid) {
                            (Some(name), Some(pid)) => format!("{name}（{pid}）"),
                            (None, Some(pid)) => format!("{pid}"),
                            _ => "—".to_string(),
                        };
                        let proto = conn.proto.clone();
                        let state_text = conn.state.clone();
                        let state_tone = port_tone(&state_text);
                        let endpoints = format!(
                            "{} → {}",
                            format_endpoint(&conn.local_addr, conn.local_port),
                            format_endpoint(&conn.remote_addr, conn.remote_port),
                        );
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(status_badge(proto, || Tone::Info))
                            .child(
                                text(endpoints.clone())
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .tooltip(text_tooltip(endpoints.clone()))
                                    .text_size(px(11.0))
                                    .line_height(px(17.0))
                                    .text_color(move || theme().foreground),
                            )
                            .child(copy_button(
                                nsh_core::t!("system5_copy_endpoints"),
                                move || endpoints.clone(),
                                move |tone, msg| copied.set(Some((tone, msg))),
                            ))
                            .child(status_badge(state_text, move || state_tone))
                            .child(
                                text(owner)
                                    .flex_none()
                                    .max_w(px(130.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .line_height(px(17.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                    })
                },
            );
            let content = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(status_badge(
                            move || {
                                nsh_core::t!(
                                    "system6_process_conn_count",
                                    count = items.with(Vec::len)
                                )
                            },
                            move || {
                                if items.with(Vec::len) > 0 {
                                    Tone::Info
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(
                            text(move || {
                                nsh_core::t!(
                                    "system6_process_conn_port",
                                    port = port.get().unwrap_or_default()
                                )
                            })
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(when(
                    move || error.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || {
                                error
                                    .get()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default()
                            },
                            || Tone::Danger,
                        )
                    },
                ))
                .child(when(
                    move || notice.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || {
                                notice
                                    .get()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default()
                            },
                            || Tone::Success,
                        )
                    },
                ))
                .child(when(busy, move || {
                    crate::ui_layout::loading_state(if confirming.get() {
                        nsh_core::t!("infra4_processing")
                    } else {
                        nsh_core::t!("system6_process_conn_loading")
                    })
                }))
                .child(when(
                    move || !busy.get() && error.with(Option::is_none) && items.with(Vec::is_empty),
                    move || {
                        let st = st_empty.clone();
                        crate::ui_layout::empty_state(
                            SharedString::from(nsh_core::t!("system6_process_conn_empty_title")),
                            Some(nsh_core::t!("system6_process_conn_empty_desc")),
                            Some(
                                button_secondary(
                                    nsh_core::t!("system6_process_conn_refresh"),
                                    move || {
                                        st.load_connections();
                                    },
                                )
                                .into_element(),
                            ),
                        )
                    },
                ))
                .child(
                    scroll()
                        .w_full()
                        .min_w(px(0.0))
                        .max_h(px(340.0))
                        .child(view().w_full().flex_col().gap(px(3.0)).child(rows)),
                )
                .child(inline_feedback(copied))
                .child(when(
                    move || confirming.get(),
                    || {
                        inline_alert(nsh_core::t!("system6_process_conn_confirm_hint"), || {
                            Tone::Warning
                        })
                    },
                ))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            move || busy.get(),
                            move || refresh.load_connections(),
                        ))
                        .child(when(
                            move || confirming.get(),
                            move || {
                                let disconnect = disconnect.clone();
                                danger_confirm_button(
                                    nsh_core::t!("system6_process_conn_confirm"),
                                    busy,
                                    move || disconnect.disconnect_connections(),
                                )
                            },
                        ))
                        .child(when(
                            move || !confirming.get(),
                            move || {
                                let toggle = toggle.clone();
                                row_signal_button(
                                    nsh_core::t!("system6_process_conn_disconnect_all"),
                                    true,
                                    move || busy.get(),
                                    move || toggle.toggle_conn_confirm(),
                                )
                            },
                        ))
                        .child(button_secondary_state(
                            nsh_core::t!("common.close"),
                            move || busy.get(),
                            move || close.close_connections(),
                        )),
                );
            let title = nsh_core::t!(
                "system6_process_conn_title",
                port = port.get().unwrap_or_default()
            );
            modal_frame(
                ModalFrame::new(title, 620.0, on_close, content)
                    .subtitle(nsh_core::t!("system6_process_conn_subtitle")),
            )
        },
    )
}

// ---------------------------------------------------------------------------
// 页面入口
// ---------------------------------------------------------------------------

pub fn process_page() -> impl IntoElement {
    let state = ProcessState::new();
    state.start();

    let st_processes = state.clone();
    let st_ports = state.clone();
    let st_occ = state.clone();
    let st_batch = state.clone();
    let st_detail = state.clone();
    let st_conn = state.clone();
    let tab = state.tab;
    let notice = state.notice;

    crate::ui_layout::page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(page_header(state.clone()))
            .child(inline_feedback(notice))
            .child(when(
                move || tab.get() == ProcessTab::Processes,
                move || processes_panel(st_processes.clone()),
            ))
            .child(when(
                move || tab.get() == ProcessTab::Ports,
                move || ports_panel(st_ports.clone()),
            ))
            .child(when(
                move || tab.get() == ProcessTab::Occupancy,
                move || occupancy_panel(st_occ.clone()),
            ))
            .child(confirm_modal(state.clone()))
            .child(batch_modal(st_batch))
            .child(detail_modal(st_detail))
            .child(connections_modal(st_conn)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Core, MountItem,
        element::{JsEvent, Root},
    };

    fn sample(
        pid: u32,
        ppid: u32,
        name: &str,
        user: &str,
        cmdline: &str,
        cpu_pct: f64,
        rss_bytes: u64,
    ) -> Rc<ProcessInfo> {
        Rc::new(ProcessInfo {
            pid,
            ppid,
            name: name.to_string(),
            user: user.to_string(),
            state: "sleeping".to_string(),
            cpu_pct,
            rss_bytes,
            mem_pct: 0.0,
            started_at: 0,
            start_ticks: 0,
            cmdline: cmdline.to_string(),
            exe: String::new(),
            cwd: String::new(),
            nice: 0,
            threads: 1,
            fds: 0,
            io_read_bytes: 0,
            io_write_bytes: 0,
        })
    }

    #[test]
    fn cpu_affinity_input_roundtrip_and_validation() {
        assert_eq!(parse_cpu_input("0, 1,1,3"), Some(vec![0, 1, 3]));
        assert_eq!(parse_cpu_input("2"), Some(vec![2]));
        assert_eq!(parse_cpu_input("0,,1"), Some(vec![0, 1]));
        assert_eq!(parse_cpu_input(""), None);
        assert_eq!(parse_cpu_input("a,b"), None);
        assert_eq!(parse_cpu_input("-1"), None);
        assert_eq!(format_cpu_list(&[0, 1, 2]), "0,1,2");
    }

    #[test]
    fn process_search_matches_exe_and_occupant_kinds() {
        crate::hub_ui::test_locale::run(|| {
            let mut info = Rc::try_unwrap(sample(9, 1, "nginx", "root", "nginx -g", 0.0, 0))
                .ok()
                .unwrap();
            info.exe = "/usr/sbin/nginx".to_string();
            assert!(matches_process(&info, "sbin"));
            assert!(matches_process(&info, "nginx"));
            assert!(!matches_process(&info, "postgres"));
            assert_eq!(occupant_kind_label("fd"), "打开文件");
            assert_eq!(occupant_kind_label("map"), "内存映射");
            assert_eq!(occupant_kind_label("cwd"), "工作目录");
            assert_eq!(occupant_kind_label("exe"), "可执行文件");
        });
    }

    fn port_entry(
        proto: &str,
        address: &str,
        port: u16,
        state: &str,
        pid: Option<u32>,
        process: Option<&str>,
    ) -> Rc<PortInfo> {
        Rc::new(PortInfo {
            proto: proto.to_string(),
            address: address.to_string(),
            port,
            state: state.to_string(),
            inode: 0,
            pid,
            process: process.map(str::to_string),
        })
    }

    #[test]
    fn process_tree_indents_at_most_four_levels_and_orphans_are_roots() {
        let items = vec![
            sample(1, 0, "init", "root", "/sbin/init", 0.0, 0),
            sample(2, 1, "systemd", "root", "", 0.0, 0),
            sample(3, 2, "sshd", "root", "", 0.0, 0),
            sample(4, 3, "bash", "alice", "", 0.0, 0),
            sample(5, 4, "vim", "alice", "", 0.0, 0),
            sample(9, 999, "orphan", "root", "", 0.0, 0),
        ];

        let rows = process_rows(&items, "", SortKey::Cpu);
        let depth = |pid: u32| {
            rows.iter()
                .find(|row| row.info.pid == pid)
                .expect("进程应在结果中")
                .depth
        };

        assert_eq!(depth(1), 0, "无父进程的进程视为顶层");
        assert_eq!(depth(2), 1);
        assert_eq!(depth(3), 2);
        assert_eq!(depth(4), 3);
        assert_eq!(depth(5), 3, "超过四层时截断在最深一级");
        assert_eq!(depth(9), 0, "父进程不在列表中时按顶层显示");
    }

    #[test]
    fn process_filter_matches_pid_name_user_and_cmdline() {
        let items = vec![
            sample(
                100,
                1,
                "nginx",
                "www-data",
                "nginx: worker process",
                3.0,
                1024,
            ),
            sample(
                200,
                1,
                "postgres",
                "postgres",
                "/usr/lib/postgresql/bin/postgres -D /var/lib/pg",
                1.0,
                2048,
            ),
            sample(300, 1, "bash", "alice", "bash -l", 0.0, 512),
        ];
        let pids = |query: &str| {
            process_rows(&items, query, SortKey::Cpu)
                .iter()
                .map(|row| row.info.pid)
                .collect::<Vec<_>>()
        };

        assert_eq!(pids("NGINX"), vec![100], "名称匹配不区分大小写");
        assert_eq!(pids("300"), vec![300], "PID 精确匹配");
        assert_eq!(pids("alice"), vec![300], "用户匹配");
        assert_eq!(pids("postgres -D"), vec![200], "命令行匹配");
        assert!(pids("不存在的进程").is_empty());
    }

    #[test]
    fn port_filter_matches_port_process_name_and_pid() {
        let ports = vec![
            port_entry("tcp", "0.0.0.0", 80, "LISTEN", Some(100), Some("nginx")),
            port_entry("tcp", "127.0.0.1", 8080, "LISTEN", None, None),
            port_entry("udp", "0.0.0.0", 53, "UNCONN", Some(456), Some("dnsmasq")),
        ];
        let matched = |query: &str| {
            filter_ports(&ports, query)
                .iter()
                .map(|port| port.port)
                .collect::<Vec<_>>()
        };

        assert_eq!(matched("80"), vec![80, 8080], "端口按子串匹配");
        assert_eq!(matched("NGINX"), vec![80], "进程名匹配不区分大小写");
        assert_eq!(matched("456"), vec![53], "PID 精确匹配");
        assert!(matched("9999").is_empty());
    }

    fn sample_metrics(pid: u32, cpu_pct: f64, mem_pct: f64, rss_bytes: u64) -> Rc<ProcessInfo> {
        let mut info = Rc::try_unwrap(sample(
            pid,
            1,
            &format!("proc-{pid}"),
            "root",
            "",
            cpu_pct,
            rss_bytes,
        ))
        .ok()
        .unwrap();
        info.mem_pct = mem_pct;
        Rc::new(info)
    }

    fn with_identity(mut info: Rc<ProcessInfo>, start_ticks: u64, nice: i32) -> Rc<ProcessInfo> {
        let value = Rc::make_mut(&mut info);
        value.start_ticks = start_ticks;
        value.nice = nice;
        info
    }

    #[test]
    fn process_snapshot_sorts_with_full_precision_and_shares_empty_state() {
        crate::hub_ui::test_locale::run(|| {
            let items = vec![
                sample_metrics(10, 12.345, 3.5, 4096),
                sample_metrics(20, 12.346, 2.0, 8192),
                sample_metrics(30, 1.0, 9.0, 2048),
            ];
            let pids = |snapshot: &ProcessTableSnapshot| {
                snapshot
                    .rows
                    .iter()
                    .map(|row| row.info.pid)
                    .collect::<Vec<_>>()
            };
            let cpu = ProcessTableSnapshot::from_items(&items, "", SortKey::Cpu);
            assert_eq!(pids(&cpu), vec![20, 10, 30]);
            assert_eq!(cpu.rows[0].info.cpu_pct, 12.346, "数值保持原精度");
            assert_eq!(cpu.data.len(), 3);
            assert_eq!(
                pids(&ProcessTableSnapshot::from_items(
                    &items,
                    "",
                    SortKey::Memory
                )),
                vec![30, 10, 20]
            );
            assert_eq!(
                pids(&ProcessTableSnapshot::from_items(&items, "", SortKey::Rss)),
                vec![20, 10, 30]
            );
            let filtered = ProcessTableSnapshot::from_items(&items, "proc-20", SortKey::Cpu);
            assert_eq!(pids(&filtered), vec![20]);
            assert_eq!(filtered.data.len(), 1);
            let empty = ProcessTableSnapshot::from_items(&items, "missing", SortKey::Cpu);
            assert!(empty.rows.is_empty());
            assert_eq!(empty.data.len(), 0);
        });
    }

    #[test]
    fn sort_refresh_and_batch_follow_the_current_snapshot_identity() {
        crate::hub_ui::test_locale::run(|| {
            let state = ProcessState::new();
            let old = with_identity(sample_metrics(10, 9.0, 1.0, 1024), 100, 0);
            let other = with_identity(sample_metrics(20, 1.0, 9.0, 2048), 200, 0);
            state.procs.set(vec![old.clone(), other.clone()]);
            state.selected.set(vec![10]);
            assert_eq!(
                state.batch_targets(),
                vec![json!({"pid": 10, "start_ticks": 100})]
            );

            // 模拟刷新与排序：PID 10 被新进程复用，start_ticks 与 nice 改变。
            let reused = with_identity(sample_metrics(10, 20.0, 1.0, 1024), 999, 7);
            state
                .procs
                .set(vec![other, reused, sample_metrics(30, 30.0, 0.5, 512)]);
            state.sort.set(SortKey::Cpu);
            assert_eq!(
                state
                    .process_snapshot
                    .with_untracked(|snap| snap.rows[0].info.pid),
                30
            );
            assert_eq!(
                state.batch_targets(),
                vec![json!({"pid": 10, "start_ticks": 999})],
                "批量操作读取刷新后的 start_ticks，而非旧行缓存"
            );

            // 快速激活排序后第 1 行应解析到当前 PID，而非刷新前的旧身份。
            state.activate_process_row(0);
            assert_eq!(state.detail_pid.get_untracked(), Some(30));
            state.activate_process_row(1);
            assert_eq!(state.detail_pid.get_untracked(), Some(10));
            assert_eq!(state.nice_input.get_untracked(), "7");
        });
    }

    thread_local! {
        /// 滚动前后 DataTable 自报的可见行范围。
        static VISIBLE_ROWS: std::cell::RefCell<Option<[(u32, u32); 2]>> =
            const { std::cell::RefCell::new(None) };
    }

    #[component]
    fn VirtualProcessTable() -> impl IntoElement {
        let state = ProcessState::new();
        let items = (0..500)
            .map(|i| {
                with_identity(
                    sample_metrics(1000 + i, i as f64 / 10.0, 0.5, 1024 + i as u64 * 64),
                    100 + i as u64,
                    0,
                )
            })
            .collect();
        state.procs.set(items);
        state.procs_loaded.set(true);
        let probe_state = state.clone();
        view()
            .child(button_secondary("probe".to_string(), move || {
                let api = probe_state
                    .process_table_ref
                    .api::<DataTableApi>()
                    .expect("DataTable 应已挂载");
                let before = api.visible_rows();
                api.scroll_to_row(400, Some(false));
                let after = api.visible_rows();
                VISIBLE_ROWS.with(|slot| {
                    *slot.borrow_mut() =
                        Some([(before.start, before.end), (after.start, after.end)]);
                });
            }))
            .child(processes_panel(state))
    }

    fn drain(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        let mut items = Vec::new();
        let mut events = Vec::new();
        // DataTable learns its viewport from layout events; deliver them
        // between commits so its recycled row slots mount what is in view.
        for _ in 0..12 {
            if let Some(batch) = core.commit() {
                items.extend(batch.items);
            }
            core.take_events(&mut events);
            if events.is_empty() {
                break;
            }
            for event in events.drain(..) {
                match event {
                    JsEvent::Event(id, kind, payload) => {
                        core.component_event(id, kind, &payload);
                    }
                    JsEvent::LayoutListener {
                        host,
                        id,
                        listener,
                        frame,
                    } => core.component_layout(host, id, &listener, frame),
                    _ => {}
                }
            }
        }
        items
    }

    fn row_labels(items: &[MountItem]) -> Vec<String> {
        items
            .iter()
            .filter_map(|item| match item {
                MountItem::Text { text, .. } if text.text.starts_with("proc-") => {
                    Some(text.text.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn process_table_mounts_only_nearby_rows_in_430pt_viewport() {
        let size = Size::new(px(390.0), px(430.0));
        let mut core = crate::hub_ui::test_locale::core(size);
        core.set_content_culling(false);
        core.mount_root(&Root::new::<VirtualProcessTable>(|| ()));
        let mounted = drain(&mut core);
        let initial = row_labels(&mounted);
        assert!(!initial.is_empty(), "视口内应呈现进程行");
        assert!(
            initial.len() < 500 / 4,
            "430pt 视口只应创建附近单元格，实际 {} 行",
            initial.len()
        );

        let probe = mounted.iter().rev().find_map(|item| {
            let MountItem::Text { id, text, .. } = item else {
                return None;
            };
            if text.text != "probe" {
                return None;
            }
            let mut node = *id;
            while !core.listens(node, EventKind::Press) {
                node = mounted.iter().rev().find_map(|m| match m {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })?;
            }
            Some(node)
        });
        core.component_event(
            probe.expect("DataTable API probe"),
            EventKind::Press,
            &EventPayload::None,
        );
        let [(before_start, before_end), (after_start, after_end)] =
            VISIBLE_ROWS.with(|slot| slot.borrow().unwrap());
        assert!(
            before_end.saturating_sub(before_start) < 125,
            "活跃行范围应远小于 500：{before_start}..{before_end}"
        );
        // The headless core has no engine to run the scroll action, so the
        // jump itself is verified in the browser; here the request must be
        // accepted and the mounted window must stay bounded.
        assert!(
            after_start <= 400 && before_end.saturating_sub(before_start) < 125,
            "跳转请求不应扩大挂载窗口：{after_start}..{after_end}"
        );
    }
}
