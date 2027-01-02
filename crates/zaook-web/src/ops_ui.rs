//! 阶段 4 前端：进程 / 端口 / systemd 服务 / 计划任务（Crontab）。
//!
//! 所有状态放在 [`OpsState`]（Rc 包裹的 Signal 集合），闭包只捕获 Copy 的 Signal。
//! 危险操作一律先进入确认弹窗，确认后由后端再次校验 `confirm: true` 并写审计日志。

use std::rc::Rc;

use nsh_base::{
    alert_dialog, button, editor, tab, table, table_body, table_cell, table_head, table_header,
    table_row, tabs, theme, toggle, toggle_group,
};
use nsh_core::prelude::*;
use serde::Deserialize;

use crate::monitor::fmt_bytes;
use crate::pages::feedback::{busy_label, copy_button, copyable_row, with_text_tooltip};
use crate::ui::{
    Tone, button_danger_outline, button_secondary, button_secondary_state, card, inline_alert,
    mono_font, status_badge, text_field, tone_fg,
};
use crate::ui_layout::{action_group, empty_state, loading_state, page_shell, toolbar};

// ---------------------------------------------------------------------------
// API 数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub user: String,
    pub state: String,
    pub cpu_pct: f64,
    pub rss_bytes: u64,
    pub mem_pct: f64,
    pub started_at: u64,
    pub start_ticks: u64,
    pub cmdline: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ProcessListData {
    pub items: Vec<ProcessInfo>,
    pub total: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct PortInfoData {
    pub proto: String,
    pub address: String,
    pub port: u16,
    pub state: String,
    pub inode: u64,
    pub pid: Option<u32>,
    pub process: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PortsData {
    pub items: Vec<PortInfoData>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ServiceInfoData {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ServiceListData {
    pub available: bool,
    pub reason: Option<String>,
    pub items: Vec<ServiceInfoData>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct JournalData {
    pub lines: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct UnitData {
    pub unit: String,
    pub path: String,
    pub content: String,
    pub sha256: String,
    pub editable: bool,
    pub backups: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OkResult {
    pub ok: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UnitSaveResult {
    pub content: String,
    pub sha256: String,
    pub verified: bool,
    pub backups: Vec<String>,
}

// ---------------------------------------------------------------------------
// 状态与确认动作
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpsTab {
    Processes,
    Ports,
    Services,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConfirmAction {
    ProcessSignal {
        pid: u32,
        name: String,
        start_ticks: u64,
        signal: String,
    },
    ServiceAction {
        unit: String,
        action: String,
    },
    UnitSave {
        unit: String,
        sha256: String,
    },
    UnitRollback {
        unit: String,
        backup: String,
    },
}

fn service_action_label(action: &str) -> String {
    match action {
        "stop" => nsh_core::t!("core3_ops_service_stop"),
        "start" => nsh_core::t!("core3_ops_service_start"),
        "restart" => nsh_core::t!("core3_ops_service_restart"),
        other => other.to_string(),
    }
}

impl ConfirmAction {
    fn title(&self) -> String {
        match self {
            Self::ProcessSignal { signal, .. } => t!("core6_ops_confirm_signal", signal = signal),
            Self::ServiceAction { action, .. } => service_action_label(action),
            Self::UnitSave { unit, .. } => t!("core6_ops_confirm_save", unit = unit),
            Self::UnitRollback { unit, .. } => t!("core6_ops_confirm_rollback", unit = unit),
        }
    }
    fn detail(&self) -> String {
        match self {
            Self::ProcessSignal {
                pid, name, signal, ..
            } => nsh_core::t!(
                if signal == "KILL" {
                    "core5_ops_kill_scope"
                } else {
                    "core5_ops_terminate_scope"
                },
                pid = *pid,
                name = name.as_str(),
            ),
            Self::ServiceAction { unit, action } => nsh_core::t!(
                match action.as_str() {
                    "stop" => "core5_ops_stop_scope",
                    "restart" => "core5_ops_restart_scope",
                    _ => "core5_ops_start_scope",
                },
                unit = unit.as_str(),
            ),
            Self::UnitSave { unit, .. } => {
                nsh_core::t!("core5_ops_unit_save_scope", unit = unit.as_str())
            }
            Self::UnitRollback { unit, backup } => nsh_core::t!(
                "core5_ops_unit_rollback_scope",
                unit = unit.as_str(),
                path = backup.as_str()
            ),
        }
    }
}

pub struct OpsInner {
    owner: Owner,
    pub tab: Signal<OpsTab>,
    // 进程
    pub procs: Signal<Vec<ProcessInfo>>,
    pub proc_total: Signal<u32>,
    pub proc_search: Signal<String>,
    pub proc_sort: Signal<SharedString>,
    pub proc_error: Signal<Option<SharedString>>,
    pub proc_loaded: Signal<bool>,
    proc_loading: Signal<bool>,
    // 端口
    pub ports: Signal<Vec<PortInfoData>>,
    pub port_error: Signal<Option<SharedString>>,
    pub port_loaded: Signal<bool>,
    port_loading: Signal<bool>,
    pub port_pid_filter: Signal<Option<u32>>,
    // 服务
    pub svc_available: Signal<bool>,
    pub svc_reason: Signal<Option<SharedString>>,
    pub svc_items: Signal<Vec<ServiceInfoData>>,
    pub svc_filter: Signal<SharedString>,
    pub svc_error: Signal<Option<SharedString>>,
    pub svc_loaded: Signal<bool>,
    svc_loading: Signal<bool>,
    // 日志弹窗
    pub journal_unit: Signal<Option<SharedString>>,
    pub journal_lines: Signal<Vec<SharedString>>,
    pub journal_error: Signal<Option<SharedString>>,
    journal_loading: Signal<bool>,
    journal_request: Signal<u64>,
    pub journal_follow: Signal<bool>,
    pub journal_follow_error: Signal<Option<SharedString>>,
    // 单元编辑弹窗
    pub unit_data: Signal<Option<UnitData>>,
    pub unit_draft: Signal<String>,
    pub unit_preview_diff: Signal<bool>,
    unit_loading: Signal<bool>,
    unit_notice: Signal<Option<SharedString>>,
    // 通用
    pub confirm: Signal<Option<DialogCloser>>,
    pub busy: Signal<bool>,
    pub toast: Signal<Option<SharedString>>,
}

#[derive(Clone)]
pub struct OpsState {
    pub inner: Rc<OpsInner>,
}

impl std::ops::Deref for OpsState {
    type Target = OpsInner;
    fn deref(&self) -> &OpsInner {
        &self.inner
    }
}

impl OpsState {
    pub fn new() -> Self {
        let state = Self {
            inner: Rc::new(OpsInner {
                owner: Owner::current(),
                tab: signal(OpsTab::Processes),
                procs: signal(Vec::<ProcessInfo>::new()),
                proc_total: signal(0u32),
                proc_search: signal(String::new()),
                proc_sort: signal(SharedString::from("cpu")),
                proc_error: signal(None),
                proc_loaded: signal(false),
                proc_loading: signal(false),
                ports: signal(Vec::<PortInfoData>::new()),
                port_error: signal(None),
                port_loaded: signal(false),
                port_loading: signal(false),
                port_pid_filter: signal(None),
                svc_available: signal(true),
                svc_reason: signal(None),
                svc_items: signal(Vec::<ServiceInfoData>::new()),
                svc_filter: signal(SharedString::from("all")),
                svc_error: signal(None),
                svc_loaded: signal(false),
                svc_loading: signal(false),
                journal_unit: signal(None),
                journal_lines: signal(Vec::new()),
                journal_error: signal(None),
                journal_loading: signal(false),
                journal_request: signal(0),
                journal_follow: signal(false),
                journal_follow_error: signal(None),
                unit_data: signal(None),
                unit_draft: signal(String::new()),
                unit_preview_diff: signal(false),
                unit_loading: signal(false),
                unit_notice: signal(None),
                confirm: signal_with(None, SignalEquals::Never),
                busy: signal(false),
                toast: signal(None),
            }),
        };
        crate::command_ui::bridge_plain(state.unit_notice, Tone::Success);
        // 页面卸载时收回仍挂在屏幕上的系统确认框，避免答案落到已离开的页面。
        state.owner.run(|| {
            let st = state.clone();
            cleanup(move || {
                if let Some(closer) = st.confirm.get_untracked() {
                    st.confirm.set(None);
                    closer.close();
                }
            });
        });
        state
    }

    fn loading(&self, tab: OpsTab) -> Signal<bool> {
        match tab {
            OpsTab::Processes => self.proc_loading,
            OpsTab::Ports => self.port_loading,
            OpsTab::Services => self.svc_loading,
        }
    }

    fn load(&self, tab: OpsTab) {
        let loading = self.loading(tab);
        if loading.get_untracked() {
            return;
        }
        loading.set(true);
        let state = self.clone();
        crate::spawn_root(self.owner, async move {
            match tab {
                OpsTab::Processes => load_procs(state).await,
                OpsTab::Ports => load_ports(state).await,
                OpsTab::Services => load_services(state).await,
            }
            loading.set(false);
        });
    }

    /// 危险操作一律先由原生确认弹窗二次确认；只有明确确认才发请求。
    fn ask_confirm(&self, action: ConfirmAction) {
        if self.busy.get_untracked() {
            return;
        }
        // 覆盖仍在屏幕上的旧确认，避免两个弹窗争同一个动作。
        if let Some(previous) = self.confirm.get_untracked() {
            previous.close();
            self.confirm.set(None);
        }
        let kill_switch = matches!(
            &action,
            ConfirmAction::ProcessSignal { signal, .. } if signal.as_str() == "TERM"
        );
        let destructive = match &action {
            ConfirmAction::ProcessSignal { .. } | ConfirmAction::UnitRollback { .. } => true,
            ConfirmAction::ServiceAction { action, .. } => action.as_str() != "start",
            ConfirmAction::UnitSave { .. } => false,
        };
        let title = action.title();
        let detail = action.detail();
        let options = alert_dialog()
            .title(title)
            .description(detail)
            .cancel("cancel", nsh_core::t!("ops.cancel"))
            .close_on_escape(true);
        let options = if kill_switch {
            options.action("kill", nsh_core::t!("ops.upgrade_kill"))
        } else {
            options
        };
        let options = if destructive {
            options.destructive("confirm", nsh_core::t!("ops.confirm"))
        } else {
            options.action("confirm", nsh_core::t!("ops.confirm"))
        };
        let shown = options.show();
        let Some(closer) = shown.closer() else {
            return;
        };
        self.confirm.set(Some(closer));
        let state = self.clone();
        crate::spawn_root(self.owner, async move {
            let picked = shown
                .await
                .ok()
                .and_then(|answer| answer.action.map(|action| action.to_string()));
            state.confirm.set(None);
            match picked.as_deref() {
                Some("confirm") => state.submit_confirm(action),
                // 先发 SIGTERM 后仍可升级为强制终止：关弹窗后重开一轮确认。
                Some("kill") => {
                    if let ConfirmAction::ProcessSignal {
                        pid,
                        name,
                        start_ticks,
                        ..
                    } = action
                    {
                        state.ask_confirm(ConfirmAction::ProcessSignal {
                            pid,
                            name,
                            start_ticks,
                            signal: "KILL".to_string(),
                        });
                    }
                }
                _ => {}
            }
        });
    }

    /// 确认后发请求：期间 `busy` 为真，阻止重复提交。
    fn submit_confirm(&self, action: ConfirmAction) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.unit_notice.set(None);
        self.toast.set(None);
        let state = self.clone();
        crate::spawn_root(self.owner, run_confirm(state, action));
    }
}

impl Default for OpsState {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// 数据加载
// ---------------------------------------------------------------------------

async fn load_procs(st: OpsState) {
    st.proc_error.set(None);
    let search = st.proc_search.get_untracked();
    let sort = st.proc_sort.get_untracked();
    let path = format!(
        "/api/v1/processes?sort={}&order=desc&limit=200&search={}",
        sort,
        url_encode(&search)
    );
    match crate::api_get_authed::<ProcessListData>(&path).await {
        Ok(data) => {
            st.procs.set(data.items);
            st.proc_total.set(data.total as u32);
            st.proc_loaded.set(true);
        }
        Err(e) => st.proc_error.set(Some(SharedString::from(e))),
    }
}

async fn load_ports(st: OpsState) {
    st.port_error.set(None);
    match crate::api_get_authed::<PortsData>("/api/v1/ports").await {
        Ok(data) => {
            st.ports.set(data.items);
            st.port_loaded.set(true);
        }
        Err(e) => st.port_error.set(Some(SharedString::from(e))),
    }
}

async fn load_services(st: OpsState) {
    st.svc_error.set(None);
    match crate::api_get_authed::<ServiceListData>("/api/v1/services").await {
        Ok(data) => {
            st.svc_available.set(data.available);
            st.svc_reason.set(data.reason.map(SharedString::from));
            st.svc_items.set(data.items);
            st.svc_loaded.set(true);
        }
        Err(e) => st.svc_error.set(Some(SharedString::from(e))),
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static JOURNAL_SOCKET: std::cell::RefCell<Option<web_sys::WebSocket>> =
        const { std::cell::RefCell::new(None) };
    static JOURNAL_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(target_arch = "wasm32")]
fn journal_ws_url(unit: &str, lines: u32) -> String {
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
                "{scheme}://{}/api/v1/ws/services/journal",
                loc.host().unwrap_or_else(|_| "127.0.0.1".into())
            )
        } else {
            "ws://127.0.0.1/api/v1/ws/services/journal".to_string()
        }
    } else {
        format!(
            "{}/api/v1/ws/services/journal",
            base.replacen("http://", "ws://", 1)
                .replacen("https://", "wss://", 1)
        )
    };
    url.push_str(&format!("?unit={}&lines={lines}", url_encode(unit)));
    if let Some(token) = crate::session_token() {
        url.push_str("&token=");
        url.push_str(&url_encode(&token));
    }
    url
}

#[cfg(target_arch = "wasm32")]
fn stop_journal_socket() {
    JOURNAL_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    JOURNAL_SOCKET.with(|slot| {
        if let Some(ws) = slot.borrow_mut().take() {
            ws.set_onmessage(None);
            ws.set_onclose(None);
            ws.set_onerror(None);
            let _ = ws.close();
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn stop_journal_socket() {}

#[cfg(target_arch = "wasm32")]
fn start_journal_socket(st: OpsState, unit: String) {
    use futures_channel::mpsc;
    use wasm_bindgen::{JsCast, closure::Closure};
    use web_sys::{MessageEvent, WebSocket};

    enum JMsg {
        Line(String),
        Error(String),
        Closed,
    }
    stop_journal_socket();
    let generation = JOURNAL_GEN.with(|g| {
        let v = g.get().wrapping_add(1);
        g.set(v);
        v
    });
    let url = journal_ws_url(&unit, 200);
    let ws = match WebSocket::new(&url) {
        Ok(w) => w,
        Err(_) => {
            st.journal_follow.set(false);
            st.journal_follow_error
                .set(Some(SharedString::from(nsh_core::t!(
                    "ops.journal_follow_failed"
                ))));
            return;
        }
    };
    let (tx, mut rx) = mpsc::unbounded::<JMsg>();
    let tx_msg = tx.clone();
    let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
        let Some(raw) = e.data().as_string() else {
            return;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return;
        };
        if let Some(line) = v.get("line").and_then(|x| x.as_str()) {
            let _ = tx_msg.unbounded_send(JMsg::Line(line.to_string()));
        } else if let Some(err) = v.get("error").and_then(|x| x.as_str()) {
            let message = v
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or(err)
                .to_string();
            let _ = tx_msg.unbounded_send(JMsg::Error(message));
        }
    });
    ws.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));
    on_msg.forget();
    let tx_close = tx.clone();
    let on_close = Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |_| {
        let _ = tx_close.unbounded_send(JMsg::Closed);
    });
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    on_close.forget();
    let on_err = Closure::<dyn FnMut()>::new(|| {});
    ws.set_onerror(Some(on_err.as_ref().unchecked_ref()));
    on_err.forget();
    JOURNAL_SOCKET.with(|slot| {
        *slot.borrow_mut() = Some(ws);
    });
    spawn(async move {
        while let Ok(msg) = rx.recv().await {
            if JOURNAL_GEN.with(|g| g.get()) != generation {
                break;
            }
            match msg {
                JMsg::Line(line) => {
                    st.journal_lines
                        .update(|lines| push_journal_lines(lines, &line));
                }
                JMsg::Error(message) => {
                    st.journal_follow_error
                        .set(Some(SharedString::from(message)));
                }
                JMsg::Closed => {
                    if st.journal_unit.get_untracked().is_some()
                        && st.journal_follow.get_untracked()
                    {
                        st.journal_follow.set(false);
                        st.journal_follow_error
                            .set(Some(SharedString::from(nsh_core::t!(
                                "ops.journal_follow_closed"
                            ))));
                    }
                    break;
                }
            }
        }
    });
}

/// 日志行上限：与初次拉取一致，超出后丢弃最早的行，避免长期跟随把内存吃满。
#[cfg(target_arch = "wasm32")]
const JOURNAL_MAX_LINES: usize = 2000;

/// 追加一段流式日志（可能含多行），并把总量限制在上限内。
#[cfg(target_arch = "wasm32")]
fn push_journal_lines(lines: &mut Vec<SharedString>, chunk: &str) {
    for line in chunk.split('\n') {
        lines.push(SharedString::from(line.to_owned()));
    }
    if lines.len() > JOURNAL_MAX_LINES {
        let cut = lines.len() - JOURNAL_MAX_LINES;
        lines.drain(0..cut);
    }
}

fn open_journal(st: OpsState, unit: String) {
    stop_journal_socket();
    st.journal_unit.set(Some(SharedString::from(unit.clone())));
    st.journal_lines.set(Vec::new());
    st.journal_error.set(None);
    st.journal_follow.set(false);
    st.journal_follow_error.set(None);
    st.journal_loading.set(true);
    let request = st.journal_request.get_untracked().wrapping_add(1);
    st.journal_request.set(request);
    crate::spawn_root(st.owner, load_journal(st, unit, request));
}

fn close_journal(st: &OpsState) {
    stop_journal_socket();
    st.journal_follow.set(false);
    st.journal_follow_error.set(None);
    st.journal_unit.set(None);
    st.journal_request
        .update(|request| *request = request.wrapping_add(1));
    st.journal_loading.set(false);
}

fn toggle_journal_follow(st: OpsState) {
    if st.journal_loading.get_untracked() {
        return;
    }
    if st.journal_follow.get_untracked() {
        stop_journal_socket();
        st.journal_follow.set(false);
        return;
    }
    let Some(unit) = st.journal_unit.get_untracked() else {
        return;
    };
    st.journal_follow_error.set(None);
    st.journal_follow.set(true);
    #[cfg(target_arch = "wasm32")]
    start_journal_socket(st.clone(), unit.to_string());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = unit;
        st.journal_follow.set(false);
    }
}

async fn load_journal(st: OpsState, unit: String, request: u64) {
    let path = format!("/api/v1/services/{}/journal?lines=200", url_encode(&unit));
    let result = crate::api_get_authed::<JournalData>(&path).await;
    if st.journal_request.get_untracked() != request {
        return;
    }
    st.journal_loading.set(false);
    match result {
        Ok(data) => {
            st.journal_lines
                .set(data.lines.into_iter().map(SharedString::from).collect());
            st.journal_error.set(data.error.map(SharedString::from));
        }
        Err(e) => {
            st.journal_lines.set(Vec::new());
            st.journal_error.set(Some(SharedString::from(e)));
        }
    }
}

fn open_unit_editor(st: OpsState, unit: String) {
    if st.unit_loading.get_untracked() {
        return;
    }
    st.unit_loading.set(true);
    st.unit_notice.set(None);
    st.toast.set(None);
    st.unit_preview_diff.set(false);
    crate::spawn_root(st.owner, async move {
        let path = format!("/api/v1/services/{}/unit", url_encode(&unit));
        let result = crate::api_get_authed::<UnitData>(&path).await;
        st.unit_loading.set(false);
        match result {
            Ok(data) => {
                st.unit_draft.set(data.content.clone());
                st.unit_data.set(Some(data));
            }
            Err(e) => {
                st.toast.set(Some(
                    t!(
                        "core6_ops_action_error",
                        label = t!("ops.failed"),
                        error = e
                    )
                    .into(),
                ));
            }
        }
    });
}

fn url_encode(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 确认动作执行
// ---------------------------------------------------------------------------

async fn run_confirm(st: OpsState, action: ConfirmAction) {
    let result: Result<String, String> = match &action {
        ConfirmAction::ProcessSignal {
            pid,
            start_ticks,
            signal,
            ..
        } => {
            let body = serde_json::json!({
                "signal": signal, "start_ticks": start_ticks, "confirm": true
            });
            crate::api_post_authed::<serde_json::Value>(
                &format!("/api/v1/processes/{pid}/signal"),
                &body,
            )
            .await
            .map(|_| t!("core6_ops_signal_sent", pid = pid, signal = signal))
        }
        ConfirmAction::ServiceAction { unit, action } => {
            let body = serde_json::json!({ "action": action, "confirm": true });
            crate::api_post_authed::<serde_json::Value>(
                &format!("/api/v1/services/{}/action", url_encode(unit)),
                &body,
            )
            .await
            .map(|_| {
                t!(
                    "core6_ops_service_done",
                    unit = unit,
                    action = service_action_label(action)
                )
            })
        }
        ConfirmAction::UnitSave { unit, sha256 } => {
            let content = st.unit_draft.get_untracked();
            let body = serde_json::json!({
                "content": content, "base_sha256": sha256, "confirm": true
            });
            crate::api_put_authed::<UnitSaveResult>(
                &format!("/api/v1/services/{}/unit", url_encode(unit)),
                &body,
            )
            .await
            .map(|res| {
                st.unit_draft.set(res.content.clone());
                if let Some(mut cur) = st.unit_data.get_untracked() {
                    cur.content = res.content;
                    cur.sha256 = res.sha256;
                    cur.backups = res.backups;
                    st.unit_data.set(Some(cur));
                }
                st.unit_preview_diff.set(false);
                t!(
                    if res.verified {
                        "core6_ops_unit_saved_verified"
                    } else {
                        "core6_ops_unit_saved_unverified"
                    },
                    unit = unit
                )
            })
        }
        ConfirmAction::UnitRollback { unit, backup } => {
            let body = serde_json::json!({ "backup_path": backup, "confirm": true });
            crate::api_post_authed::<serde_json::Value>(
                &format!("/api/v1/services/{}/unit/rollback", url_encode(unit)),
                &body,
            )
            .await
            .map(|res| {
                if let Some(content) = res.get("content").and_then(|v| v.as_str()) {
                    st.unit_draft.set(content.to_string());
                    if let Some(mut cur) = st.unit_data.get_untracked() {
                        cur.content = content.to_string();
                        if let Some(sha) = res.get("sha256").and_then(|v| v.as_str()) {
                            cur.sha256 = sha.to_string();
                        }
                        if let Ok(backups) =
                            serde_json::from_value::<Vec<String>>(res["backups"].clone())
                        {
                            cur.backups = backups;
                        }
                        st.unit_data.set(Some(cur));
                    }
                }
                t!("core6_ops_unit_rolled_back", unit = unit)
            })
        }
    };
    st.busy.set(false);
    match result {
        Ok(msg) => {
            let message = SharedString::from(msg);
            match action {
                ConfirmAction::ProcessSignal { .. } | ConfirmAction::ServiceAction { .. } => {
                    st.toast.set(Some(message));
                    st.load(st.tab.get_untracked());
                }
                ConfirmAction::UnitSave { .. } | ConfirmAction::UnitRollback { .. } => {
                    st.unit_notice.set(Some(message))
                }
            }
        }
        Err(error) => {
            st.toast.set(Some(SharedString::from(t!(
                "core6_ops_action_error",
                label = t!("ops.failed"),
                error = error
            ))));
            // 刷新当前列表，避免界面停留在过期数据上
            st.load(st.tab.get_untracked());
        }
    }
}

// ---------------------------------------------------------------------------
// 简单行级 diff（LCS）
// ---------------------------------------------------------------------------

fn line_diff(old: &str, new: &str) -> Vec<String> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let (n, m) = (a.len(), b.len());
    if n * m > 4_000_000 {
        return vec![t!("core6_ops_diff_too_large")];
    }
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(format!("  {}", a[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(format!("- {}", a[i]));
            i += 1;
        } else {
            out.push(format!("+ {}", b[j]));
            j += 1;
        }
    }
    while i < n {
        out.push(format!("- {}", a[i]));
        i += 1;
    }
    while j < m {
        out.push(format!("+ {}", b[j]));
        j += 1;
    }
    if out.len() > 400 {
        out.truncate(400);
        out.push(t!("core6_ops_diff_truncated"));
    }
    out
}

// ---------------------------------------------------------------------------
// 页面：服务（进程 / 端口 / 服务 三标签）
// ---------------------------------------------------------------------------

fn cell(value: impl Fn() -> String + Copy + 'static, width: f32, mono: bool) -> impl IntoElement {
    text(value)
        .w(px(width))
        .text_size(px(12.0))
        .font_weight(FontWeight::NORMAL)
        .text_color(move || {
            if mono {
                theme().foreground
            } else {
                theme().muted_foreground
            }
        })
        .overflow_hidden()
        .truncate()
}

fn th(label: String, width: f32) -> impl IntoElement {
    text(label)
        .w(px(width))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().muted_foreground)
}

/// 原生页签：选中态、方向键与读屏语义都由 `tab()` / `tabs()` 提供。
fn view_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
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

/// 原生开关式按钮：按下态与读屏语义由 `toggle()` 提供，外观沿用主题色。
fn toggle_chip(
    label: String,
    pressed: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(bool) + 'static,
) -> nsh_base::ToggleElement {
    toggle()
        .pressed(pressed)
        .accessibility_label(label.clone())
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if pressed() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if pressed() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .on_change(move |next: &bool| on_change(*next))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if pressed() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

/// 进程排序按钮：切换后重新拉取。
fn sort_chip(key: &'static str, label: String, state: OpsState) -> nsh_base::ToggleElement {
    let sort = state.proc_sort;
    toggle_chip(
        label,
        move || sort.get().as_ref() == key,
        move |_| {
            if !state.proc_loading.get_untracked() {
                state.proc_sort.set(SharedString::from(key));
                state.load(OpsTab::Processes);
            }
        },
    )
}

/// 服务状态筛选按钮。
fn filter_chip(
    key: &'static str,
    label: String,
    filter: Signal<SharedString>,
) -> nsh_base::ToggleElement {
    toggle_chip(
        label,
        move || filter.get().as_ref() == key,
        move |_| filter.set(SharedString::from(key)),
    )
}

fn processes_panel(state: OpsState) -> impl IntoElement {
    let st_search = state.clone();
    let st_clear = state.clone();
    let st_empty = state.clone();

    let procs = state.procs;
    let total = state.proc_total;
    let error = state.proc_error;
    let loaded = state.proc_loaded;
    let loading = state.proc_loading;
    let busy = state.busy;
    let search_sig = state.proc_search;

    let state_rows = state.clone();
    let rows = each(
        procs,
        |p: &ProcessInfo| p.pid,
        move |item: ReadSignal<ProcessInfo>, _idx: ReadSignal<usize>| {
            let st_ports = state_rows.clone();
            let st_kill = state_rows.clone();
            let name = move || item.with(|process| process.name.clone());
            table_row()
                .w_full()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(
                    table_cell()
                        .w(px(106.0))
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(cell(
                            move || item.with(|process| process.pid.to_string()),
                            58.0,
                            true,
                        ))
                        .child(copy_button(nsh_core::t!("ops.th_pid"), move || {
                            item.with_untracked(|process| process.pid.to_string().into())
                        })),
                )
                .child(
                    table_cell().flex_none().child(with_text_tooltip(
                        text(name)
                            .w(px(150.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().foreground)
                            .truncate(),
                        name,
                    )),
                )
                .child(
                    table_cell()
                        .flex_none()
                        .child(cell(move || item.get().user, 80.0, false)),
                )
                .child(table_cell().flex_none().child(cell(
                    move || format!("{:.1}%", item.get().cpu_pct),
                    62.0,
                    false,
                )))
                .child(table_cell().flex_none().child(cell(
                    move || fmt_bytes(item.get().rss_bytes),
                    76.0,
                    false,
                )))
                .child(table_cell().w(px(104.0)).flex_none().child(status_badge(
                    move || item.get().state,
                    move || process_state_tone(&item.get().state),
                )))
                .child(table_cell().flex_none().child(button_secondary(
                    nsh_core::t!("ops.view_ports"),
                    move || {
                        let pid = item.get().pid;
                        st_ports.tab.set(OpsTab::Ports);
                        st_ports.port_pid_filter.set(Some(pid));
                        st_ports.load(OpsTab::Ports);
                    },
                )))
                .child(table_cell().flex_none().child(button_danger_outline(
                    t!("ops.terminate"),
                    move || busy.get() || loading.get(),
                    move || {
                        let p = item.get();
                        st_kill.ask_confirm(ConfirmAction::ProcessSignal {
                            pid: p.pid,
                            name: p.name,
                            start_ticks: p.start_ticks,
                            signal: "TERM".to_string(),
                        });
                    },
                )))
        },
    );

    view().w_full().flex_col().gap(px(12.0)).child(
        card()
            .child(
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        view().flex_1().min_w(px(160.0)).max_w_full().child(
                            text_field(
                                t!("ops.proc_search_placeholder"),
                                search_sig,
                                move |value| search_sig.set(value),
                            )
                            .readonly(move || loading.get())
                            .on_submit({
                                let state = st_search.clone();
                                move |_: &str| state.load(OpsTab::Processes)
                            }),
                        ),
                    )
                    .child(button_secondary_state(
                        t!("ops.search"),
                        move || loading.get(),
                        move || st_search.load(OpsTab::Processes),
                    ))
                    .child(button_secondary_state(
                        t!("ops.clear"),
                        move || loading.get(),
                        move || {
                            st_clear.proc_search.set(String::new());
                            st_clear.load(OpsTab::Processes);
                        },
                    ))
                    .child(
                        toggle_group()
                            .axis(nsh_core::geometry::Axis::Horizontal)
                            .accessibility_label(nsh_core::t!("ops.sort_label"))
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(sort_chip(
                                "cpu",
                                nsh_core::t!("ops.sort_cpu"),
                                state.clone(),
                            ))
                            .child(sort_chip(
                                "mem",
                                nsh_core::t!("ops.sort_mem"),
                                state.clone(),
                            ))
                            .child(sort_chip(
                                "pid",
                                nsh_core::t!("ops.sort_pid"),
                                state.clone(),
                            )),
                    )
                    .child(status_badge(
                        move || nsh_core::t!("ops.proc_total", n = total.get()),
                        || Tone::Info,
                    ))
                    .child(status_badge(
                        move || {
                            let count = procs
                                .with(|list| list.iter().filter(|p| p.state == "running").count());
                            format!("{} {count}", nsh_core::t!("ops.filter_running"))
                        },
                        move || {
                            let count = procs
                                .with(|list| list.iter().filter(|p| p.state == "running").count());
                            if count > 0 {
                                Tone::Success
                            } else {
                                Tone::Muted
                            }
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
            ))
            .child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    table()
                        .w_full()
                        .min_w(px(780.0))
                        .flex_col()
                        .accessibility_label(nsh_core::t!("ops.tab_processes"))
                        .child(
                            table_header().w_full().min_w(px(0.0)).flex_col().child(
                                table_row()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .items_center()
                                    .gap(px(10.0))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_pid"), 106.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_name"), 150.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_user"), 80.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_cpu"), 62.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_mem"), 76.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_state"), 104.0)),
                                    ),
                            ),
                        )
                        .child(
                            scroll()
                                .w_full()
                                .h(px(440.0))
                                .child(table_body().w_full().min_w(px(0.0)).flex_col().child(rows)),
                        ),
                ),
            )
            .child(when(
                move || loading.get() && procs.with(Vec::is_empty),
                move || loading_state(nsh_core::t!("core3_ops_loading_processes")),
            ))
            .child(when(
                move || {
                    loaded.get()
                        && !loading.get()
                        && procs.with(Vec::is_empty)
                        && error.with(Option::is_none)
                },
                move || {
                    let label_state = st_empty.clone();
                    let press_state = st_empty.clone();
                    empty_state(
                        nsh_core::t!("ops.proc_empty"),
                        Some(nsh_core::t!("core3_ops_proc_empty_desc")),
                        Some(
                            button_secondary_state(
                                move || {
                                    if label_state
                                        .proc_search
                                        .with(|value| !value.trim().is_empty())
                                    {
                                        nsh_core::t!("core3_ops_clear_search")
                                    } else {
                                        nsh_core::t!("common.refresh")
                                    }
                                },
                                move || loading.get(),
                                move || {
                                    if !press_state
                                        .proc_search
                                        .with_untracked(|value| value.trim().is_empty())
                                    {
                                        press_state.proc_search.set(String::new());
                                    }
                                    press_state.load(OpsTab::Processes);
                                },
                            )
                            .into_element(),
                        ),
                    )
                },
            )),
    )
}

fn ports_panel(state: OpsState) -> impl IntoElement {
    let st_clear = state.clone();
    let st_empty = state.clone();
    let ports = state.ports;
    let error = state.port_error;
    let loaded = state.port_loaded;
    let loading = state.port_loading;
    let proc_loading = state.proc_loading;
    let filter_pid = state.port_pid_filter;

    let rows = each(
        ports,
        |p: &PortInfoData| (p.proto.clone(), p.address.clone(), p.port, p.inode),
        move |item: ReadSignal<PortInfoData>, _idx: ReadSignal<usize>| {
            let st_jump = state.clone();
            let endpoint = move || {
                item.with(|port| {
                    if port.address.contains(':') && !port.address.starts_with('[') {
                        format!("[{}]:{}", port.address, port.port)
                    } else {
                        format!("{}:{}", port.address, port.port)
                    }
                })
            };
            table_row()
                .w_full()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(
                    table_cell()
                        .w(px(68.0))
                        .flex_none()
                        .child(status_badge(move || item.get().proto, || Tone::Info)),
                )
                .child(
                    table_cell()
                        .w(px(210.0))
                        .min_w(px(0.0))
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(with_text_tooltip(cell(endpoint, 172.0, true), endpoint).flex_1())
                        .child(copy_button(nsh_core::t!("core5_ip_address"), move || {
                            item.with_untracked(|port| SharedString::from(port.address.clone()))
                        })),
                )
                .child(table_cell().w(px(110.0)).flex_none().child(status_badge(
                    move || item.get().state,
                    move || port_state_tone(&item.get().state),
                )))
                .child(table_cell().flex_none().child(cell(
                    move || {
                        item.get()
                            .pid
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| "--".to_string())
                    },
                    64.0,
                    false,
                )))
                .child(table_cell().flex_none().child(cell(
                    move || item.get().process.unwrap_or_else(|| "--".to_string()),
                    140.0,
                    false,
                )))
                .child(when(
                    move || item.get().pid.is_some(),
                    move || {
                        let st_jump_in = st_jump.clone();
                        table_cell().flex_none().child(button_secondary_state(
                            nsh_core::t!("ops.view_process"),
                            move || proc_loading.get(),
                            move || {
                                if let Some(pid) = item.get().pid {
                                    st_jump_in.tab.set(OpsTab::Processes);
                                    st_jump_in.proc_search.set(pid.to_string());
                                    st_jump_in.load(OpsTab::Processes);
                                }
                            },
                        ))
                    },
                ))
        },
    );

    view().w_full().flex_col().gap(px(12.0)).child(
        card()
            .child(
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(status_badge(
                        move || match filter_pid.get() {
                            Some(pid) => nsh_core::t!("ops.port_filter_pid", pid = pid),
                            None => nsh_core::t!("ops.port_all"),
                        },
                        || Tone::Info,
                    ))
                    .child(status_badge(
                        move || nsh_core::t!("core2_ops_port_count", count = ports.with(Vec::len)),
                        || Tone::Info,
                    ))
                    .child(when(
                        move || filter_pid.get().is_some(),
                        move || {
                            let st_cl = st_clear.clone();
                            button_secondary_state(
                                t!("ops.clear_filter"),
                                move || loading.get(),
                                move || {
                                    st_cl.port_pid_filter.set(None);
                                    st_cl.load(OpsTab::Ports);
                                },
                            )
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
            ))
            .child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    table()
                        .w_full()
                        .min_w(px(760.0))
                        .flex_col()
                        .accessibility_label(nsh_core::t!("ops.tab_ports"))
                        .child(
                            table_header().w_full().min_w(px(0.0)).flex_col().child(
                                table_row()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .items_center()
                                    .gap(px(10.0))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_proto"), 68.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_local"), 210.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_state"), 110.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_pid"), 64.0)),
                                    )
                                    .child(
                                        table_head()
                                            .flex_none()
                                            .child(th(nsh_core::t!("ops.th_process"), 140.0)),
                                    ),
                            ),
                        )
                        .child(
                            scroll()
                                .w_full()
                                .h(px(440.0))
                                .child(table_body().w_full().min_w(px(0.0)).flex_col().child(rows)),
                        ),
                ),
            )
            .child(when(
                move || loading.get() && ports.with(Vec::is_empty),
                move || loading_state(nsh_core::t!("core3_ops_loading_ports")),
            ))
            .child(when(
                move || {
                    loaded.get()
                        && !loading.get()
                        && ports.with(Vec::is_empty)
                        && error.with(Option::is_none)
                },
                move || {
                    let label_state = st_empty.clone();
                    let press_state = st_empty.clone();
                    empty_state(
                        nsh_core::t!("ops.port_empty"),
                        Some(nsh_core::t!("core3_ops_port_empty_desc")),
                        Some(
                            button_secondary_state(
                                move || {
                                    if label_state.port_pid_filter.get().is_some() {
                                        nsh_core::t!("ops.clear_filter")
                                    } else {
                                        nsh_core::t!("common.refresh")
                                    }
                                },
                                move || loading.get(),
                                move || {
                                    if press_state.port_pid_filter.get_untracked().is_some() {
                                        press_state.port_pid_filter.set(None);
                                    }
                                    press_state.load(OpsTab::Ports);
                                },
                            )
                            .into_element(),
                        ),
                    )
                },
            )),
    )
}

fn process_state_tone(state: &str) -> Tone {
    match state {
        "running" => Tone::Success,
        "sleeping" | "idle" => Tone::Muted,
        "disk-sleep" | "stopped" => Tone::Warning,
        "dead" | "zombie" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn port_state_tone(state: &str) -> Tone {
    match state {
        "LISTEN" | "BOUND" | "ESTABLISHED" => Tone::Success,
        "TIME_WAIT" | "CLOSE_WAIT" | "SYN_SENT" | "SYN_RECV" => Tone::Warning,
        _ => Tone::Muted,
    }
}

fn service_state_label(active: &str) -> String {
    match active {
        "active" => nsh_core::t!("ops.filter_running"),
        "failed" => nsh_core::t!("ops.filter_failed"),
        "inactive" => nsh_core::t!("ops.filter_stopped"),
        "activating" => nsh_core::t!("core2_ops_state_activating"),
        "deactivating" => nsh_core::t!("core2_ops_state_deactivating"),
        "reloading" => nsh_core::t!("core2_ops_state_reloading"),
        other => other.to_string(),
    }
}

fn service_matches_filter(active: &str, filter: &str) -> bool {
    match filter {
        "running" => active == "active",
        "failed" => active == "failed",
        "stopped" => active == "inactive",
        _ => true,
    }
}

fn tier_for_state(active: &str) -> Tone {
    match active {
        "active" => Tone::Success,
        "failed" | "inactive" | "dead" => Tone::Danger,
        "activating" | "deactivating" | "reloading" => Tone::Warning,
        _ => Tone::Muted,
    }
}

fn services_panel(state: OpsState) -> impl IntoElement {
    let st_alert = state.clone();
    let st_empty_services = state.clone();
    let st_empty_filtered = state.clone();

    let available = state.svc_available;
    let reason = state.svc_reason;
    let items = state.svc_items;
    let error = state.svc_error;
    let filter = state.svc_filter;
    let loaded = state.svc_loaded;
    let loading = state.svc_loading;
    let unit_loading = state.unit_loading;
    let busy = state.busy;
    let action_disabled = move || busy.get() || loading.get();

    let state_svc_rows = state.clone();
    let rows = each(
        move || {
            let f = filter.get();
            items
                .get()
                .into_iter()
                .filter(|s| service_matches_filter(&s.active, f.as_ref()))
                .collect::<Vec<_>>()
        },
        |s: &ServiceInfoData| s.unit.clone(),
        move |item: ReadSignal<ServiceInfoData>, _idx: ReadSignal<usize>| {
            let st_log = state_svc_rows.clone();
            let st_edit = state_svc_rows.clone();
            let st_act = state_svc_rows.clone();
            let st_act2 = state_svc_rows.clone();
            let st_act3 = state_svc_rows.clone();
            let unit = move || item.with(|service| service.unit.clone());
            let description = move || item.with(|service| service.description.clone());
            table_row()
                .w_full()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(
                    table_cell()
                        .flex_none()
                        .child(with_text_tooltip(cell(unit, 230.0, true), unit)),
                )
                .child(table_cell().w(px(110.0)).flex_none().child(status_badge(
                    move || service_state_label(&item.get().active),
                    move || tier_for_state(&item.get().active),
                )))
                .child(
                    table_cell()
                        .flex_1()
                        .min_w(px(160.0))
                        .child(with_text_tooltip(
                            crate::ui_layout::td_muted(description),
                            description,
                        )),
                )
                .child(table_cell().flex_none().child(button_secondary(
                    nsh_core::t!("ops.view_logs"),
                    move || {
                        let unit = item.get().unit;
                        open_journal(st_log.clone(), unit);
                    },
                )))
                .child(table_cell().flex_none().child(button_secondary_state(
                    busy_label(
                        nsh_core::t!("ops.edit_unit"),
                        nsh_core::t!("core5_ops_unit_loading"),
                        move || unit_loading.get(),
                    ),
                    move || unit_loading.get(),
                    move || open_unit_editor(st_edit.clone(), unit()),
                )))
                .child(when(
                    move || item.get().active == "active",
                    move || {
                        let st_in = st_act.clone();
                        table_cell().flex_none().child(button_danger_outline(
                            t!("ops.svc_stop"),
                            action_disabled,
                            move || {
                                let unit = item.get().unit;
                                st_in.ask_confirm(ConfirmAction::ServiceAction {
                                    unit,
                                    action: "stop".to_string(),
                                });
                            },
                        ))
                    },
                ))
                .child(when(
                    move || item.get().active != "active",
                    move || {
                        let st_in = st_act2.clone();
                        table_cell().flex_none().child(button_secondary_state(
                            t!("ops.svc_start"),
                            action_disabled,
                            move || {
                                let unit = item.get().unit;
                                st_in.ask_confirm(ConfirmAction::ServiceAction {
                                    unit,
                                    action: "start".to_string(),
                                });
                            },
                        ))
                    },
                ))
                .child(table_cell().flex_none().child(button_danger_outline(
                    t!("ops.svc_restart"),
                    action_disabled,
                    move || {
                        let unit = item.get().unit;
                        st_act3.ask_confirm(ConfirmAction::ServiceAction {
                            unit,
                            action: "restart".to_string(),
                        });
                    },
                )))
        },
    );

    view()
        .w_full()
        .flex_col()
        .gap(px(12.0))
        .child(when(
            move || !available.get() && !loading.get(),
            move || {
                let st = st_alert.clone();
                card()
                    .child(inline_alert(
                        move || reason.get().map(|r| r.to_string()).unwrap_or_default(),
                        || Tone::Warning,
                    ))
                    .child(action_group().child(button_secondary_state(
                        t!("common.retry"),
                        move || loading.get(),
                        move || st.load(OpsTab::Services),
                    )))
            },
        ))
        .child({
            card()
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(status_badge(
                            move || {
                                let count = items.with(|list| {
                                    list.iter().filter(|s| s.active == "active").count()
                                });
                                format!("{} {count}", nsh_core::t!("ops.filter_running"))
                            },
                            move || {
                                let count = items.with(|list| {
                                    list.iter().filter(|s| s.active == "active").count()
                                });
                                if count > 0 {
                                    Tone::Success
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            move || {
                                let count = items.with(|list| {
                                    list.iter().filter(|s| s.active == "failed").count()
                                });
                                format!("{} {count}", nsh_core::t!("ops.filter_failed"))
                            },
                            move || {
                                let count = items.with(|list| {
                                    list.iter().filter(|s| s.active == "failed").count()
                                });
                                if count > 0 { Tone::Danger } else { Tone::Muted }
                            },
                        ))
                        .child(status_badge(
                            move || {
                                let count = items.with(|list| {
                                    list.iter().filter(|s| s.active == "inactive").count()
                                });
                                format!("{} {count}", nsh_core::t!("ops.filter_stopped"))
                            },
                            move || {
                                let count = items.with(|list| {
                                    list.iter().filter(|s| s.active == "inactive").count()
                                });
                                if count > 0 { Tone::Danger } else { Tone::Muted }
                            },
                        )),
                )
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            toggle_group()
                                .axis(nsh_core::geometry::Axis::Horizontal)
                                .accessibility_label(nsh_core::t!("ops.th_state"))
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child(filter_chip("all", nsh_core::t!("ops.filter_all"), filter))
                                .child(filter_chip(
                                    "running",
                                    nsh_core::t!("ops.filter_running"),
                                    filter,
                                ))
                                .child(filter_chip(
                                    "failed",
                                    nsh_core::t!("ops.filter_failed"),
                                    filter,
                                ))
                                .child(filter_chip(
                                    "stopped",
                                    nsh_core::t!("ops.filter_stopped"),
                                    filter,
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
                .child(
                    scroll().horizontal().w_full().min_w(px(0.0)).child(
                        table()
                            .w_full()
                            .min_w(px(860.0))
                            .flex_col()
                            .accessibility_label(nsh_core::t!("ops.tab_services"))
                            .child(
                                table_header().w_full().min_w(px(0.0)).flex_col().child(
                                    table_row()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .items_center()
                                        .gap(px(10.0))
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .child(
                                            table_head()
                                                .flex_none()
                                                .child(th(nsh_core::t!("ops.th_unit"), 230.0)),
                                        )
                                        .child(
                                            table_head()
                                                .flex_none()
                                                .child(th(nsh_core::t!("ops.th_state"), 110.0)),
                                        )
                                        .child(
                                            table_head()
                                                .flex_none()
                                                .child(th(nsh_core::t!("ops.th_desc"), 200.0)),
                                        ),
                                ),
                            )
                            .child(scroll().w_full().h(px(440.0)).child(
                                table_body().w_full().min_w(px(0.0)).flex_col().child(rows),
                            )),
                    ),
                )
                .child(when(
                    move || loading.get() && items.with(Vec::is_empty),
                    move || loading_state(nsh_core::t!("core3_ops_loading_services")),
                ))
                .child(when(
                    move || {
                        loaded.get()
                            && !loading.get()
                            && available.get()
                            && items.with(Vec::is_empty)
                            && error.with(Option::is_none)
                    },
                    move || {
                        let press_state = st_empty_services.clone();
                        empty_state(
                            nsh_core::t!("core3_ops_svc_empty"),
                            Some(nsh_core::t!("core3_ops_svc_empty_desc")),
                            Some(
                                button_secondary_state(
                                    nsh_core::t!("common.refresh"),
                                    move || loading.get(),
                                    move || press_state.load(OpsTab::Services),
                                )
                                .into_element(),
                            ),
                        )
                    },
                ))
                .child(when(
                    move || {
                        loaded.get()
                            && !loading.get()
                            && error.with(Option::is_none)
                            && !items.with(Vec::is_empty)
                            && !items.with(|list| {
                                let f = filter.get();
                                list.iter()
                                    .any(|s| service_matches_filter(&s.active, f.as_ref()))
                            })
                    },
                    move || {
                        let filter_state = st_empty_filtered.clone();
                        empty_state(
                            nsh_core::t!("core3_ops_svc_filtered_empty"),
                            Some(nsh_core::t!("core3_ops_svc_filtered_desc")),
                            Some(
                                button_secondary_state(
                                    nsh_core::t!("ops.filter_all"),
                                    || false,
                                    move || filter_state.svc_filter.set(SharedString::from("all")),
                                )
                                .into_element(),
                            ),
                        )
                    },
                ))
        })
}

pub fn services_page(state: OpsState, _wide: Memo<bool>) -> impl IntoElement {
    let tab = state.tab;
    tab.set(OpsTab::Services);
    if !state.svc_loaded.get_untracked() {
        state.load(OpsTab::Services);
    }
    let loading = computed({
        let state = state.clone();
        move || state.loading(tab.get()).get()
    });
    let st_proc = state.clone();
    let st_ports = state.clone();
    let st_svc = state.clone();
    let tab_bar = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(nsh_core::t!("ops.tabs_label"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(view_tab(
            t!("ops.tab_processes").to_string(),
            move || tab.get() == OpsTab::Processes,
            move || {
                tab.set(OpsTab::Processes);
                if !st_proc.proc_loaded.get_untracked() {
                    st_proc.load(OpsTab::Processes);
                }
            },
        ))
        .child(view_tab(
            t!("ops.tab_ports").to_string(),
            move || tab.get() == OpsTab::Ports,
            move || {
                tab.set(OpsTab::Ports);
                st_ports.load(OpsTab::Ports);
            },
        ))
        .child(view_tab(
            t!("ops.tab_services").to_string(),
            move || tab.get() == OpsTab::Services,
            move || {
                tab.set(OpsTab::Services);
                st_svc.load(OpsTab::Services);
            },
        ));
    let refresh = state.clone();
    page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(toolbar(
                tab_bar,
                action_group().child(button_secondary_state(
                    busy_label(t!("common.refresh"), t!("core5_refreshing"), move || {
                        loading.get()
                    }),
                    move || loading.get(),
                    move || refresh.load(tab.get_untracked()),
                )),
            ))
            .child(dynamic(move || match tab.get() {
                OpsTab::Processes => processes_panel(state.clone()).into_element(),
                OpsTab::Ports => ports_panel(state.clone()).into_element(),
                OpsTab::Services => services_panel(state.clone()).into_element(),
            })),
    )
}

// ---------------------------------------------------------------------------
// 全局弹层：确认框 / 日志 / 单元编辑器 / 提示
// ---------------------------------------------------------------------------

pub fn ops_overlays(state: OpsState) -> View {
    let busy = state.busy;
    let st_jcancel = state.clone();
    let j_open = state.journal_unit;
    let journal_error = state.journal_error;
    let journal_loading = state.journal_loading;
    let journal_lines = state.journal_lines;
    let j_follow = state.journal_follow;
    let j_follow_err = state.journal_follow_error;
    let st_ucl = state.clone();
    let unit_open = state.unit_data;
    let unit_notice = state.unit_notice;
    let st_draft = state.unit_draft;
    let st_pv = state.unit_preview_diff;
    let toast = state.toast;

    let journal_dialog = when(
        move || j_open.get().is_some(),
        move || {
            let s_esc = st_jcancel.clone();
            let s_close = st_jcancel.clone();
            let s_follow = st_jcancel.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || close_journal(&s_esc));
            let title = SharedString::from(nsh_core::t!(
                "ops.journal_title",
                unit = j_open.get().map(|u| u.to_string()).unwrap_or_default()
            ));
            let body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_1()
                .min_h(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(button_secondary_state(
                            nsh_core::t!("ops.journal_follow"),
                            move || journal_loading.get(),
                            move || toggle_journal_follow(s_follow.clone()),
                        ))
                        .child(when(
                            move || !journal_lines.with(Vec::is_empty),
                            move || {
                                copy_button(nsh_core::t!("syslog.message"), move || {
                                    SharedString::from(journal_lines.with_untracked(|lines| {
                                        lines
                                            .iter()
                                            .map(|line| line.as_str())
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    }))
                                })
                            },
                        ))
                        .child(status_badge(
                            move || {
                                if j_follow.get() {
                                    nsh_core::t!("ops.journal_follow_on").to_string()
                                } else {
                                    nsh_core::t!("ops.journal_follow_off").to_string()
                                }
                            },
                            move || {
                                if j_follow.get() {
                                    Tone::Success
                                } else {
                                    Tone::Muted
                                }
                            },
                        )),
                )
                .child(when(
                    move || j_follow_err.get().is_some(),
                    move || {
                        inline_alert(
                            move || {
                                j_follow_err
                                    .get()
                                    .map(|e| e.to_string())
                                    .unwrap_or_default()
                            },
                            || Tone::Warning,
                        )
                    },
                ))
                .child(when(
                    move || journal_error.get().is_some(),
                    move || {
                        inline_alert(
                            move || {
                                journal_error
                                    .get()
                                    .map(|e| e.to_string())
                                    .unwrap_or_default()
                            },
                            || Tone::Danger,
                        )
                    },
                ))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_1()
                        .min_h(px(0.0))
                        .flex_col()
                        .gap(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(move || theme().muted)
                        .p(px(10.0))
                        .child(when(
                            move || journal_loading.get(),
                            || loading_state(nsh_core::t!("syslog.loading")),
                        ))
                        .child(when(
                            move || {
                                !journal_loading.get()
                                    && journal_error.with(Option::is_none)
                                    && journal_lines.with(Vec::is_empty)
                            },
                            || empty_state(nsh_core::t!("core3_ops_journal_empty"), None, None),
                        ))
                        .child(when(
                            move || journal_lines.with(|lines| !lines.is_empty()),
                            move || {
                                list(
                                    move || journal_lines.with(Vec::len),
                                    move |at| {
                                        text(move || {
                                            journal_lines.with(|lines| {
                                                lines.get(at.index()).cloned().unwrap_or_default()
                                            })
                                        })
                                        .font_family(mono_font)
                                        .text_size(px(11.0))
                                        .line_height(px(17.0))
                                        .text_color(move || theme().foreground)
                                    },
                                )
                                .estimated_item_size(px(17.0))
                                .follow_end(move || j_follow.get().then_some(px(36.0)))
                                .follow_end_animated(false)
                                .label(nsh_core::t!("ops.journal_label"))
                                .w_full()
                                .min_w(px(0.0))
                                .flex_1()
                                .min_h(px(0.0))
                            },
                        )),
                );
            let footer = view().child(button_secondary(nsh_core::t!("ops.close"), move || {
                close_journal(&s_close);
            }));
            crate::ui::modal_frame(
                crate::ui::ModalFrame::new(title, 860.0, on_close, body)
                    .height(560.0)
                    .subtitle(nsh_core::t!("core3_ops_journal_desc"))
                    .footer(footer),
            )
        },
    );

    let unit_dialog = when(
        move || unit_open.get().is_some(),
        move || {
            let s_esc = st_ucl.clone();
            let s_close = st_ucl.clone();
            let s_save = st_ucl.clone();
            let s_roll = st_ucl.clone();
            let s_pv = st_ucl.clone();
            let draft_ed = st_draft;
            let on_close: Rc<dyn Fn()> = Rc::new(move || s_esc.unit_data.set(None));
            let title = unit_open
                .with_untracked(|unit| {
                    unit.as_ref()
                        .map(|u| nsh_core::t!("core5_ops_unit_title", unit = u.unit.as_str()))
                })
                .unwrap_or_default();
            let body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_1()
                .min_h(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(dynamic(move || {
                    unit_notice
                        .get()
                        .map(|message| inline_alert(message, || Tone::Success))
                }))
                .child(copyable_row(
                    nsh_core::t!("core5_ops_unit_path"),
                    move || {
                        unit_open
                            .with(|unit| unit.as_ref().map(|u| u.path.clone()).unwrap_or_default())
                    },
                ))
                .child(copyable_row(
                    nsh_core::t!("core5_ops_unit_fingerprint"),
                    move || {
                        unit_open.with(|unit| {
                            unit.as_ref().map(|u| u.sha256.clone()).unwrap_or_default()
                        })
                    },
                ))
                .child(when(
                    move || st_pv.get(),
                    move || {
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                text(nsh_core::t!("core3_ops_diff_title"))
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .h(px(180.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(move || theme().border)
                                    .bg(move || theme().muted)
                                    .overflow_hidden()
                                    .p(px(8.0))
                                    .child(
                                        scroll().w_full().h_full().child(
                                            scroll().horizontal().w_full().child(
                                                text(move || {
                                                    match (unit_open.get(), st_draft.get()) {
                                                        (Some(u), d) => {
                                                            line_diff(&u.content, &d).join("\n")
                                                        }
                                                        _ => String::new(),
                                                    }
                                                })
                                                .font_family(mono_font)
                                                .text_size(px(11.0))
                                                .line_height(px(17.0))
                                                .text_color(move || theme().muted_foreground),
                                            ),
                                        ),
                                    ),
                            )
                    },
                ))
                .child(
                    view()
                        .w_full()
                        .flex_1()
                        .min_h(px(180.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .overflow_hidden()
                        .child(
                            editor()
                                .w_full()
                                .h_full()
                                .language("ini")
                                .line_numbers(true)
                                .soft_wrap(false)
                                .value(move || SharedString::from(draft_ed.get()))
                                .read_only(move || {
                                    busy.get()
                                        || !unit_open
                                            .with(|unit| unit.as_ref().is_some_and(|u| u.editable))
                                })
                                .on_change(move |c: &nsh_base::EditorChange| {
                                    draft_ed.set(c.value.to_string());
                                }),
                        ),
                );
            let footer = view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(dynamic(move || match unit_open.get() {
                    Some(u) if !u.editable => {
                        Some(status_badge(t!("ops.unit_readonly_hint"), || Tone::Info))
                    }
                    Some(u) if !u.backups.is_empty() => Some(status_badge(
                        nsh_core::t!("ops.unit_backups", n = u.backups.len()),
                        || Tone::Info,
                    )),
                    _ => None,
                }))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(toggle_chip(
                            nsh_core::t!("ops.preview_diff"),
                            move || st_pv.get(),
                            move |next: bool| s_pv.unit_preview_diff.set(next),
                        ))
                        .child(button_danger_outline(
                            nsh_core::t!("ops.unit_rollback"),
                            move || {
                                busy.get()
                                    || unit_open.with(|unit| {
                                        unit.as_ref().map(|u| u.backups.is_empty()).unwrap_or(true)
                                    })
                            },
                            move || {
                                if let Some(u) = unit_open.get()
                                    && let Some(b) = u.backups.first()
                                {
                                    s_roll.ask_confirm(ConfirmAction::UnitRollback {
                                        unit: u.unit,
                                        backup: b.clone(),
                                    });
                                }
                            },
                        ))
                        .child(button_secondary(nsh_core::t!("ops.close"), move || {
                            s_close.unit_data.set(None);
                        }))
                        .child(button_danger_outline(
                            nsh_core::t!("ops.unit_save"),
                            move || {
                                busy.get()
                                    || unit_open
                                        .with(|unit| !unit.as_ref().is_some_and(|u| u.editable))
                            },
                            move || {
                                if let Some(u) = unit_open.get_untracked().filter(|u| u.editable) {
                                    s_save.ask_confirm(ConfirmAction::UnitSave {
                                        unit: u.unit,
                                        sha256: u.sha256,
                                    });
                                }
                            },
                        )),
                );
            crate::ui::modal_frame(
                crate::ui::ModalFrame::new(title, 900.0, on_close, body)
                    .height(640.0)
                    .subtitle(nsh_core::t!("core3_ops_unit_desc"))
                    .badge(nsh_core::t!("dlgcore_config"), Tone::Info)
                    .footer(footer),
            )
        },
    );

    let toast_tone = move || {
        let prefix = nsh_core::t!("ops.failed");
        if toast.with(|message| {
            message
                .as_ref()
                .is_some_and(|m| m.starts_with(prefix.as_str()))
        }) {
            Tone::Danger
        } else {
            Tone::Success
        }
    };
    let toast_box = when(
        move || toast.get().is_some(),
        move || {
            view().w_full().flex_row().justify_end().child(
                button()
                    .max_w(move || px(520.0_f32.min((window().width.0 - 32.0).max(200.0))))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(move || tone_fg(toast_tone()).opacity(0.10))
                    .border_1()
                    .border_color(move || tone_fg(toast_tone()).opacity(0.35))
                    .accessibility_label(nsh_core::t!("common.close"))
                    .on_press(move || toast.set(None))
                    .child(
                        text(move || toast.get().map(|t| t.to_string()).unwrap_or_default())
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || tone_fg(toast_tone())),
                    ),
            )
        },
    );

    view()
        .flex_col()
        .child(toast_box)
        .child(journal_dialog)
        .child(unit_dialog)
}
