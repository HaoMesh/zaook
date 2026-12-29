//! 阶段 4 前端：进程 / 端口 / systemd 服务 / 计划任务（Crontab）。
//!
//! 所有状态放在 [`OpsState`]（Rc 包裹的 Signal 集合），闭包只捕获 Copy 的 Signal。
//! 危险操作一律先进入确认弹窗，确认后由后端再次校验 `confirm: true` 并写审计日志。

use std::rc::Rc;

use nsh_base::{button, dialog, editor, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::monitor::fmt_bytes;
use crate::ui::{
    Tone, button_danger, button_primary, button_secondary, card, filter_chip as ui_filter_chip,
    inline_alert, text_field, tone_fg,
};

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
pub struct UnitSaveResult {
    pub content: String,
    pub sha256: String,
    #[allow(dead_code)]
    pub backup_path: Option<String>,
    pub verified: bool,
    pub backups: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CronJobData {
    pub line_no: usize,
    pub enabled: bool,
    pub schedule: String,
    pub command: String,
    pub raw: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CronData {
    pub available: bool,
    pub raw: String,
    pub jobs: Vec<CronJobData>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OkResult {
    pub ok: bool,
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
    CronSave,
}

impl ConfirmAction {
    fn title(&self) -> String {
        match self {
            Self::ProcessSignal { signal, .. } => format!("终止进程（SIG{signal}）"),
            Self::ServiceAction { action, .. } => format!("服务操作：{action}"),
            Self::UnitSave { unit, .. } => format!("保存单元文件：{unit}"),
            Self::UnitRollback { unit, .. } => format!("回滚单元文件：{unit}"),
            Self::CronSave => "保存计划任务".to_string(),
        }
    }
    fn detail(&self) -> String {
        match self {
            Self::ProcessSignal { pid, name, .. } => {
                format!("确认向进程 {pid}（{name}）发送终止信号？该操作会立即生效并记入审计日志。")
            }
            Self::ServiceAction { unit, action } => {
                format!("确认对 {unit} 执行 {action}？操作将立即影响系统服务并记入审计日志。")
            }
            Self::UnitSave { unit, .. } => {
                format!("确认写入 {unit} 的新内容？保存前会自动备份旧文件并执行 daemon-reload。")
            }
            Self::UnitRollback { unit, backup } => {
                format!("确认用备份回滚 {unit}？\n备份：{backup}")
            }
            Self::CronSave => "确认写入 Crontab？旧内容会先备份到数据目录。".to_string(),
        }
    }
}

pub struct OpsInner {
    pub tab: Signal<OpsTab>,
    // 进程
    pub procs: Signal<Vec<ProcessInfo>>,
    pub proc_total: Signal<u32>,
    pub proc_search: Signal<String>,
    pub proc_sort: Signal<SharedString>,
    pub proc_error: Signal<Option<SharedString>>,
    pub proc_loaded: Signal<bool>,
    // 端口
    pub ports: Signal<Vec<PortInfoData>>,
    pub port_error: Signal<Option<SharedString>>,
    pub port_loaded: Signal<bool>,
    pub port_pid_filter: Signal<Option<u32>>,
    // 服务
    pub svc_available: Signal<bool>,
    pub svc_reason: Signal<Option<SharedString>>,
    pub svc_items: Signal<Vec<ServiceInfoData>>,
    pub svc_filter: Signal<SharedString>,
    pub svc_error: Signal<Option<SharedString>>,
    pub svc_loaded: Signal<bool>,
    // 日志弹窗
    pub journal_unit: Signal<Option<SharedString>>,
    pub journal_text: Signal<String>,
    pub journal_error: Signal<Option<SharedString>>,
    pub journal_follow: Signal<bool>,
    pub journal_follow_error: Signal<Option<SharedString>>,
    // 单元编辑弹窗
    pub unit_data: Signal<Option<UnitData>>,
    pub unit_draft: Signal<String>,
    pub unit_preview_diff: Signal<bool>,
    pub unit_error: Signal<Option<SharedString>>,
    // 计划任务
    pub cron_available: Signal<bool>,
    pub cron_raw: Signal<String>,
    pub cron_draft: Signal<String>,
    pub cron_jobs: Signal<Vec<CronJobData>>,
    pub cron_note: Signal<Option<SharedString>>,
    pub cron_error: Signal<Option<SharedString>>,
    pub cron_loaded: Signal<bool>,
    pub cron_busy: Signal<bool>,
    pub cron_raw_view: Signal<bool>,
    pub cron_add_sched: Signal<String>,
    pub cron_add_cmd: Signal<String>,
    pub cron_validation: Signal<Option<SharedString>>,
    // 通用
    pub confirm: Signal<Option<ConfirmAction>>,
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
        Self {
            inner: Rc::new(OpsInner {
                tab: signal(OpsTab::Processes),
                procs: signal(Vec::<ProcessInfo>::new()),
                proc_total: signal(0u32),
                proc_search: signal(String::new()),
                proc_sort: signal(SharedString::from("cpu")),
                proc_error: signal(None),
                proc_loaded: signal(false),
                ports: signal(Vec::<PortInfoData>::new()),
                port_error: signal(None),
                port_loaded: signal(false),
                port_pid_filter: signal(None),
                svc_available: signal(true),
                svc_reason: signal(None),
                svc_items: signal(Vec::<ServiceInfoData>::new()),
                svc_filter: signal(SharedString::from("all")),
                svc_error: signal(None),
                svc_loaded: signal(false),
                journal_unit: signal(None),
                journal_text: signal(String::new()),
                journal_error: signal(None),
                journal_follow: signal(false),
                journal_follow_error: signal(None),
                unit_data: signal(None),
                unit_draft: signal(String::new()),
                unit_preview_diff: signal(false),
                unit_error: signal(None),
                cron_available: signal(true),
                cron_raw: signal(String::new()),
                cron_draft: signal(String::new()),
                cron_jobs: signal(Vec::<CronJobData>::new()),
                cron_note: signal(None),
                cron_error: signal(None),
                cron_loaded: signal(false),
                cron_busy: signal(false),
                cron_raw_view: signal(false),
                cron_add_sched: signal(String::new()),
                cron_add_cmd: signal(String::new()),
                cron_validation: signal(None),
                confirm: signal(None),
                busy: signal(false),
                toast: signal(None),
            }),
        }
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
            st.proc_error.set(None);
            st.proc_loaded.set(true);
        }
        Err(e) => st.proc_error.set(Some(SharedString::from(e))),
    }
}

async fn load_ports(st: OpsState) {
    match crate::api_get_authed::<PortsData>("/api/v1/ports").await {
        Ok(data) => {
            st.ports.set(data.items);
            st.port_error.set(None);
            st.port_loaded.set(true);
        }
        Err(e) => st.port_error.set(Some(SharedString::from(e))),
    }
}

async fn load_services(st: OpsState) {
    match crate::api_get_authed::<ServiceListData>("/api/v1/services").await {
        Ok(data) => {
            st.svc_available.set(data.available);
            st.svc_reason.set(data.reason.map(SharedString::from));
            st.svc_items.set(data.items);
            st.svc_error.set(None);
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
                    st.journal_text.update(|text| {
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        text.push_str(&line);
                        text.push('\n');
                        if text.len() > 200_000 {
                            let mut cut = text.len() - 200_000;
                            while cut < text.len() && !text.is_char_boundary(cut) {
                                cut += 1;
                            }
                            text.drain(0..cut);
                        }
                    });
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

fn open_journal(st: OpsState, unit: String) {
    stop_journal_socket();
    st.journal_unit.set(Some(SharedString::from(unit.clone())));
    st.journal_text.set(String::new());
    st.journal_error.set(None);
    st.journal_follow.set(false);
    st.journal_follow_error.set(None);
    spawn(load_journal(st, unit));
}

fn close_journal(st: &OpsState) {
    stop_journal_socket();
    st.journal_follow.set(false);
    st.journal_follow_error.set(None);
    st.journal_unit.set(None);
}

fn toggle_journal_follow(st: OpsState) {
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

#[derive(Debug, Deserialize)]
struct CronValidateError {
    #[serde(default)]
    line: u32,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Default, Deserialize)]
struct CronValidateData {
    #[serde(default)]
    valid: bool,
    #[serde(default)]
    errors: Vec<CronValidateError>,
}

fn cron_validation_message(data: &CronValidateData) -> Option<SharedString> {
    if data.valid {
        None
    } else {
        Some(SharedString::from(
            data.errors
                .iter()
                .map(|e| format!("第 {} 行：{}", e.line, e.message))
                .collect::<Vec<_>>()
                .join("；"),
        ))
    }
}

async fn validate_cron(st: OpsState, content: String) {
    match crate::api_post_authed::<CronValidateData>(
        "/api/v1/cron/validate",
        &json!({"content": content}),
    )
    .await
    {
        Ok(data) => st.cron_validation.set(cron_validation_message(&data)),
        Err(e) => st.cron_error.set(Some(SharedString::from(e))),
    }
}

async fn validate_and_save_cron(state: OpsState) {
    let content = state.cron_draft.get_untracked();
    match crate::api_post_authed::<CronValidateData>(
        "/api/v1/cron/validate",
        &json!({"content": content}),
    )
    .await
    {
        Ok(data) => match cron_validation_message(&data) {
            Some(message) => state.cron_validation.set(Some(message)),
            None => {
                state.cron_validation.set(None);
                state.confirm.set(Some(ConfirmAction::CronSave));
            }
        },
        Err(e) => state.cron_error.set(Some(SharedString::from(e))),
    }
}

async fn load_journal(st: OpsState, unit: String) {
    let path = format!("/api/v1/services/{}/journal?lines=200", url_encode(&unit));
    match crate::api_get_authed::<JournalData>(&path).await {
        Ok(data) => {
            st.journal_text.set(data.lines.join("\n"));
            st.journal_error.set(data.error.map(SharedString::from));
        }
        Err(e) => {
            st.journal_text.set(String::new());
            st.journal_error.set(Some(SharedString::from(e)));
        }
    }
}

async fn open_unit_editor(st: OpsState, unit: String) {
    st.unit_error.set(None);
    st.unit_preview_diff.set(false);
    let path = format!("/api/v1/services/{}/unit", url_encode(&unit));
    match crate::api_get_authed::<UnitData>(&path).await {
        Ok(data) => {
            st.unit_draft.set(data.content.clone());
            st.unit_data.set(Some(data));
        }
        Err(e) => {
            st.toast.set(Some(SharedString::from(e)));
        }
    }
}

async fn load_cron(st: OpsState) {
    match crate::api_get_authed::<CronData>("/api/v1/cron").await {
        Ok(data) => {
            st.cron_available.set(data.available);
            st.cron_raw.set(data.raw.clone());
            st.cron_draft.set(data.raw);
            st.cron_jobs.set(data.jobs);
            st.cron_note.set(data.note.map(SharedString::from));
            st.cron_error.set(None);
            st.cron_validation.set(None);
            st.cron_loaded.set(true);
        }
        Err(e) => st.cron_error.set(Some(SharedString::from(e))),
    }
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
    st.busy.set(true);
    st.toast.set(None);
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
            .map(|_| format!("已向进程 {pid} 发送 SIG{signal}"))
        }
        ConfirmAction::ServiceAction { unit, action } => {
            let body = serde_json::json!({ "action": action, "confirm": true });
            crate::api_post_authed::<serde_json::Value>(
                &format!("/api/v1/services/{}/action", url_encode(unit)),
                &body,
            )
            .await
            .map(|_| format!("{unit}：{action} 已执行"))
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
                if res.verified {
                    format!("{unit} 已保存并通过 systemd-analyze 校验")
                } else {
                    format!("{unit} 已保存（当前环境无 systemd-analyze，未执行校验）")
                }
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
                format!("{unit} 已回滚到所选备份")
            })
        }
        ConfirmAction::CronSave => {
            let content = st.cron_draft.get_untracked();
            let body = serde_json::json!({ "content": content, "confirm": true });
            crate::api_put_authed::<serde_json::Value>("/api/v1/cron", &body)
                .await
                .map(|_| "计划任务已保存".to_string())
        }
    };
    st.busy.set(false);
    st.confirm.set(None);
    match result {
        Ok(msg) => {
            st.toast.set(Some(SharedString::from(msg)));
            match action {
                ConfirmAction::ProcessSignal { .. } | ConfirmAction::ServiceAction { .. } => {
                    let tab = st.tab.get_untracked();
                    match tab {
                        OpsTab::Processes => {
                            spawn(load_procs(st.clone()));
                        }
                        OpsTab::Ports => {
                            spawn(load_ports(st.clone()));
                        }
                        OpsTab::Services => {
                            spawn(load_services(st.clone()));
                        }
                    }
                }
                ConfirmAction::CronSave => {
                    spawn(load_cron(st.clone()));
                }
                _ => {}
            }
        }
        Err(e) => {
            st.toast
                .set(Some(SharedString::from(format!("操作失败：{e}"))));
            // 刷新当前列表，避免界面停留在过期数据上
            match st.tab.get_untracked() {
                OpsTab::Processes => {
                    spawn(load_procs(st.clone()));
                }
                OpsTab::Ports => {
                    spawn(load_ports(st.clone()));
                }
                OpsTab::Services => {
                    spawn(load_services(st.clone()));
                }
            };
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
        return vec!["（内容过大，跳过 diff 预览）".to_string()];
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
        out.push("…（预览截断）".to_string());
    }
    out
}

// ---------------------------------------------------------------------------
// 页面：服务（进程 / 端口 / 服务 三标签）
// ---------------------------------------------------------------------------

fn tab_button(
    label: String,
    tab: OpsTab,
    state: OpsState,
    on_select: impl Fn() + 'static,
) -> impl IntoElement {
    let tab_sig = state.tab;
    button()
        .h(px(32.0))
        .px(px(14.0))
        .flex_row()
        .items_center()
        .rounded(px(8.0))
        .bg(move || {
            if tab_sig.get() == tab {
                theme().primary
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if tab_sig.get() == tab {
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
                    if tab_sig.get() == tab {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

/// 页内工具栏行：页面标题与副标题由顶栏统一展示，页内不再重复。
fn page_header(
    _title_key: &'static str,
    _subtitle_key: &'static str,
    right: impl IntoElement,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(right)
}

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

fn small_button(label: String, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .h(px(24.0))
        .px(px(8.0))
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

fn sort_chip(key: &'static str, label: String, state: OpsState) -> impl IntoElement {
    let sig = state.proc_sort;
    button()
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .rounded(px(999.0))
        .border_1()
        .border_color(move || {
            if sig.get().as_ref() == key {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if sig.get().as_ref() == key {
                theme().primary
            } else {
                theme().background
            }
        })
        .on_press(move || {
            state.proc_sort.set(SharedString::from(key));
            spawn(load_procs(state.clone()));
        })
        .child(text(label).text_size(px(11.0)).text_color(move || {
            if sig.get().as_ref() == key {
                theme().primary_foreground
            } else {
                theme().foreground
            }
        }))
}

fn filter_chip(key: &'static str, label: String, filter: Signal<SharedString>) -> impl IntoElement {
    button()
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .rounded(px(999.0))
        .border_1()
        .border_color(move || {
            if filter.get().as_ref() == key {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if filter.get().as_ref() == key {
                theme().primary
            } else {
                theme().background
            }
        })
        .on_press(move || {
            filter.set(SharedString::from(key));
        })
        .child(text(label).text_size(px(11.0)).text_color(move || {
            if filter.get().as_ref() == key {
                theme().primary_foreground
            } else {
                theme().foreground
            }
        }))
}

fn processes_panel(state: OpsState) -> impl IntoElement {
    let st_search = state.clone();
    let st_clear = state.clone();

    let procs = state.procs;
    let total = state.proc_total;
    let error = state.proc_error;
    let loaded = state.proc_loaded;
    let search_sig = state.proc_search;

    let state_rows = state.clone();
    let rows = each(
        procs,
        |p: &ProcessInfo| p.pid,
        move |item: ReadSignal<ProcessInfo>, _idx: ReadSignal<usize>| {
            let st_ports = state_rows.clone();
            let st_kill = state_rows.clone();
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(cell(move || item.get().pid.to_string(), 64.0, true))
                .child(
                    text(move || item.get().name)
                        .w(px(150.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .overflow_hidden()
                        .truncate(),
                )
                .child(cell(move || item.get().user, 80.0, false))
                .child(cell(
                    move || format!("{:.1}%", item.get().cpu_pct),
                    62.0,
                    false,
                ))
                .child(cell(move || fmt_bytes(item.get().rss_bytes), 76.0, false))
                .child(cell(move || item.get().state, 84.0, false))
                .child(
                    button()
                        .h(px(24.0))
                        .px(px(8.0))
                        .flex_row()
                        .items_center()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .on_press(move || {
                            let pid = item.get().pid;
                            st_ports.tab.set(OpsTab::Ports);
                            st_ports.port_pid_filter.set(Some(pid));
                            spawn(load_ports(st_ports.clone()));
                        })
                        .child(
                            text(nsh_core::t!("ops.view_ports"))
                                .text_size(px(11.0))
                                .text_color(move || theme().foreground),
                        ),
                )
                .child(
                    button()
                        .h(px(24.0))
                        .px(px(8.0))
                        .flex_row()
                        .items_center()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(move || theme().destructive.opacity(0.4))
                        .bg(move || theme().destructive.opacity(0.08))
                        .on_press(move || {
                            let p = item.get();
                            st_kill.confirm.set(Some(ConfirmAction::ProcessSignal {
                                pid: p.pid,
                                name: p.name,
                                start_ticks: p.start_ticks,
                                signal: "TERM".to_string(),
                            }));
                        })
                        .child(
                            text(nsh_core::t!("ops.terminate"))
                                .text_size(px(11.0))
                                .text_color(move || theme().destructive),
                        ),
                )
        },
    );

    let st_refresh = state.clone();
    view().w_full().flex_col().gap(px(12.0)).child(
        card()
            .child(
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(view().flex_1().min_w(px(160.0)).child(text_field(
                        nsh_core::t!("ops.proc_search_placeholder"),
                        search_sig,
                        {
                            let st_ch = st_search.clone();
                            move |value| {
                                st_ch.proc_search.set(value);
                            }
                        },
                    )))
                    .child(small_button(nsh_core::t!("ops.search"), move || {
                        let s = st_search.clone();
                        spawn(load_procs(s));
                    }))
                    .child(small_button(nsh_core::t!("ops.clear"), move || {
                        st_clear.proc_search.set(String::new());
                        spawn(load_procs(st_clear.clone()));
                    }))
                    .child(small_button(nsh_core::t!("common.refresh"), move || {
                        let s = st_refresh.clone();
                        spawn(load_procs(s));
                    }))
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
                    ))
                    .child(
                        text(move || nsh_core::t!("ops.proc_total", n = total.get()))
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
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
                    view()
                        .w_full()
                        .min_w(px(760.0))
                        .flex_col()
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .px(px(10.0))
                                .py(px(4.0))
                                .child(th(nsh_core::t!("ops.th_pid"), 64.0))
                                .child(th(nsh_core::t!("ops.th_name"), 150.0))
                                .child(th(nsh_core::t!("ops.th_user"), 80.0))
                                .child(th(nsh_core::t!("ops.th_cpu"), 62.0))
                                .child(th(nsh_core::t!("ops.th_mem"), 76.0))
                                .child(th(nsh_core::t!("ops.th_state"), 84.0)),
                        )
                        .child(
                            scroll()
                                .w_full()
                                .h(px(440.0))
                                .child(view().w_full().flex_col().child(rows)),
                        ),
                ),
            )
            .child(when(
                move || loaded.get() && procs.get().is_empty(),
                move || {
                    text(nsh_core::t!("ops.proc_empty"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground)
                },
            )),
    )
}

fn ports_panel(state: OpsState) -> impl IntoElement {
    let st_refresh = state.clone();
    let st_clear = state.clone();
    let ports = state.ports;
    let error = state.port_error;
    let loaded = state.port_loaded;
    let filter_pid = state.port_pid_filter;

    let rows = each(
        ports,
        |p: &PortInfoData| (p.proto.clone(), p.address.clone(), p.port, p.inode),
        move |item: ReadSignal<PortInfoData>, _idx: ReadSignal<usize>| {
            let st_jump = state.clone();
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(cell(move || item.get().proto, 56.0, false))
                .child(cell(
                    move || format!("{}:{}", item.get().address, item.get().port),
                    210.0,
                    true,
                ))
                .child(cell(move || item.get().state, 76.0, false))
                .child(cell(
                    move || {
                        item.get()
                            .pid
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| "--".to_string())
                    },
                    64.0,
                    false,
                ))
                .child(cell(
                    move || item.get().process.unwrap_or_else(|| "--".to_string()),
                    140.0,
                    false,
                ))
                .child(when(
                    move || item.get().pid.is_some(),
                    move || {
                        let st_jump_in = st_jump.clone();
                        button()
                            .h(px(24.0))
                            .px(px(8.0))
                            .flex_row()
                            .items_center()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(move || theme().border)
                            .on_press(move || {
                                if let Some(pid) = item.get().pid {
                                    st_jump_in.tab.set(OpsTab::Processes);
                                    st_jump_in.proc_search.set(pid.to_string());
                                    spawn(load_procs(st_jump_in.clone()));
                                }
                            })
                            .child(
                                text(nsh_core::t!("ops.view_process"))
                                    .text_size(px(11.0))
                                    .text_color(move || theme().foreground),
                            )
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
                    .child(
                        text(move || match filter_pid.get() {
                            Some(pid) => nsh_core::t!("ops.port_filter_pid", pid = pid),
                            None => nsh_core::t!("ops.port_all"),
                        })
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                    )
                    .child(when(
                        move || filter_pid.get().is_some(),
                        move || {
                            let st_cl = st_clear.clone();
                            small_button(nsh_core::t!("ops.clear_filter"), move || {
                                st_cl.port_pid_filter.set(None);
                                spawn(load_ports(st_cl.clone()));
                            })
                        },
                    ))
                    .child(small_button(nsh_core::t!("common.refresh"), move || {
                        let s = st_refresh.clone();
                        spawn(load_ports(s));
                    })),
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
                    view()
                        .w_full()
                        .min_w(px(710.0))
                        .flex_col()
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .px(px(10.0))
                                .py(px(4.0))
                                .child(th(nsh_core::t!("ops.th_proto"), 56.0))
                                .child(th(nsh_core::t!("ops.th_local"), 210.0))
                                .child(th(nsh_core::t!("ops.th_state"), 76.0))
                                .child(th(nsh_core::t!("ops.th_pid"), 64.0))
                                .child(th(nsh_core::t!("ops.th_process"), 140.0)),
                        )
                        .child(
                            scroll()
                                .w_full()
                                .h(px(440.0))
                                .child(view().w_full().flex_col().child(rows)),
                        ),
                ),
            )
            .child(when(
                move || loaded.get() && ports.get().is_empty(),
                move || {
                    text(nsh_core::t!("ops.port_empty"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground)
                },
            )),
    )
}

fn tier_for_state(active: &str) -> Tone {
    match active {
        "active" => Tone::Success,
        "failed" => Tone::Danger,
        "activating" | "deactivating" | "reloading" => Tone::Warning,
        _ => Tone::Muted,
    }
}

fn services_panel(state: OpsState) -> impl IntoElement {
    let st_refresh = state.clone();
    let st_alert = state.clone();

    let available = state.svc_available;
    let reason = state.svc_reason;
    let items = state.svc_items;
    let error = state.svc_error;
    let filter = state.svc_filter;

    let state_svc_rows = state.clone();
    let rows = each(
        move || {
            let f = filter.get();
            items
                .get()
                .into_iter()
                .filter(|s| match f.as_ref() {
                    "running" => s.active == "active",
                    "failed" => s.active == "failed",
                    "stopped" => s.active == "inactive",
                    _ => true,
                })
                .collect::<Vec<_>>()
        },
        |s: &ServiceInfoData| s.unit.clone(),
        move |item: ReadSignal<ServiceInfoData>, _idx: ReadSignal<usize>| {
            let st_log = state_svc_rows.clone();
            let st_edit = state_svc_rows.clone();
            let st_act = state_svc_rows.clone();
            let st_act2 = state_svc_rows.clone();
            let st_act3 = state_svc_rows.clone();
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(
                    text(move || item.get().unit)
                        .w(px(230.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .overflow_hidden()
                        .truncate(),
                )
                .child(
                    view()
                        .w(px(86.0))
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            view()
                                .w(px(7.0))
                                .h(px(7.0))
                                .rounded(px(999.0))
                                .bg(move || tone_fg(tier_for_state(&item.get().active))),
                        )
                        .child(
                            text(move || item.get().active)
                                .text_size(px(11.0))
                                .text_color(move || tone_fg(tier_for_state(&item.get().active))),
                        ),
                )
                .child(
                    text(move || item.get().description)
                        .flex_1()
                        .min_w(px(160.0))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground)
                        .overflow_hidden()
                        .truncate(),
                )
                .child(small_button(nsh_core::t!("ops.view_logs"), move || {
                    let unit = item.get().unit;
                    open_journal(st_log.clone(), unit);
                }))
                .child(small_button(nsh_core::t!("ops.edit_unit"), move || {
                    let unit = item.get().unit;
                    spawn(open_unit_editor(st_edit.clone(), unit));
                }))
                .child(when(
                    move || item.get().active == "active",
                    move || {
                        let st_in = st_act.clone();
                        small_button(nsh_core::t!("ops.svc_stop"), move || {
                            let unit = item.get().unit;
                            st_in.confirm.set(Some(ConfirmAction::ServiceAction {
                                unit,
                                action: "stop".to_string(),
                            }));
                        })
                    },
                ))
                .child(when(
                    move || item.get().active != "active",
                    move || {
                        let st_in = st_act2.clone();
                        small_button(nsh_core::t!("ops.svc_start"), move || {
                            let unit = item.get().unit;
                            st_in.confirm.set(Some(ConfirmAction::ServiceAction {
                                unit,
                                action: "start".to_string(),
                            }));
                        })
                    },
                ))
                .child(small_button(nsh_core::t!("ops.svc_restart"), move || {
                    let unit = item.get().unit;
                    st_act3.confirm.set(Some(ConfirmAction::ServiceAction {
                        unit,
                        action: "restart".to_string(),
                    }));
                }))
        },
    );

    view()
        .w_full()
        .flex_col()
        .gap(px(12.0))
        .child(when(
            move || !available.get(),
            move || {
                let st = st_alert.clone();
                card()
                    .child(inline_alert(
                        move || reason.get().map(|r| r.to_string()).unwrap_or_default(),
                        || Tone::Warning,
                    ))
                    .child(view().flex_row().gap(px(8.0)).child(small_button(
                        nsh_core::t!("common.retry"),
                        move || {
                            let s = st.clone();
                            spawn(load_services(s));
                        },
                    )))
            },
        ))
        .child({
            let _ = available;
            card()
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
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
                        ))
                        .child(small_button(nsh_core::t!("common.refresh"), move || {
                            let s = st_refresh.clone();
                            spawn(load_services(s));
                        })),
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
                        view()
                            .w_full()
                            .min_w(px(820.0))
                            .flex_col()
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(10.0))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .child(th(nsh_core::t!("ops.th_unit"), 230.0))
                                    .child(th(nsh_core::t!("ops.th_state"), 86.0))
                                    .child(th(nsh_core::t!("ops.th_desc"), 200.0)),
                            )
                            .child(
                                scroll()
                                    .w_full()
                                    .h(px(440.0))
                                    .child(view().w_full().flex_col().child(rows)),
                            ),
                    ),
                )
        })
}

pub fn services_page(state: OpsState, wide: Memo<bool>) -> impl IntoElement {
    let _ = wide;
    let st_tab_p = state.clone();
    let st_tab_ports = state.clone();
    let st_tab_svc = state.clone();
    let st_refresh = state.clone();
    let st_w_proc = state.clone();
    let st_w_ports = state.clone();
    let st_w_svc = state.clone();
    let tab = state.tab;

    // 进入页面时按当前标签加载一次
    match tab.get_untracked() {
        OpsTab::Processes => {
            if !state.proc_loaded.get_untracked() {
                spawn(load_procs(state.clone()));
            }
        }
        OpsTab::Ports => {
            if !state.port_loaded.get_untracked() {
                spawn(load_ports(state.clone()));
            }
        }
        OpsTab::Services => {
            if !state.svc_loaded.get_untracked() {
                spawn(load_services(state.clone()));
            }
        }
    }

    crate::ui_layout::page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(page_header(
                "pages.services.title",
                "pages.services.subtitle",
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(tab_button(
                        nsh_core::t!("ops.tab_processes"),
                        OpsTab::Processes,
                        state.clone(),
                        move || {
                            st_tab_p.tab.set(OpsTab::Processes);
                            if !st_tab_p.proc_loaded.get_untracked() {
                                spawn(load_procs(st_tab_p.clone()));
                            }
                        },
                    ))
                    .child(tab_button(
                        nsh_core::t!("ops.tab_ports"),
                        OpsTab::Ports,
                        state.clone(),
                        move || {
                            st_tab_ports.tab.set(OpsTab::Ports);
                            spawn(load_ports(st_tab_ports.clone()));
                        },
                    ))
                    .child(tab_button(
                        nsh_core::t!("ops.tab_services"),
                        OpsTab::Services,
                        state.clone(),
                        move || {
                            st_tab_svc.tab.set(OpsTab::Services);
                            spawn(load_services(st_tab_svc.clone()));
                        },
                    ))
                    .child(small_button(nsh_core::t!("common.refresh"), move || {
                        let s = st_refresh.clone();
                        match s.tab.get_untracked() {
                            OpsTab::Processes => {
                                spawn(load_procs(s));
                            }
                            OpsTab::Ports => {
                                spawn(load_ports(s));
                            }
                            OpsTab::Services => {
                                spawn(load_services(s));
                            }
                        }
                    })),
            ))
            .child(when(
                move || tab.get() == OpsTab::Processes,
                move || processes_panel(st_w_proc.clone()),
            ))
            .child(when(
                move || tab.get() == OpsTab::Ports,
                move || ports_panel(st_w_ports.clone()),
            ))
            .child(when(
                move || tab.get() == OpsTab::Services,
                move || services_panel(st_w_svc.clone()),
            )),
    )
}

// ---------------------------------------------------------------------------
// 页面：计划任务（Crontab）
// ---------------------------------------------------------------------------

fn cron_jobs_rows(st_rows: OpsState) -> AnyElement {
    let jobs = st_rows.cron_jobs;
    each(
        jobs,
        |j: &CronJobData| j.line_no,
        move |item: ReadSignal<CronJobData>, _idx: ReadSignal<usize>| {
            let st_toggle = st_rows.clone();
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(
                    view()
                        .w(px(64.0))
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(view().w(px(7.0)).h(px(7.0)).rounded(px(999.0)).bg(move || {
                            if item.get().enabled {
                                tone_fg(Tone::Success)
                            } else {
                                tone_fg(Tone::Muted)
                            }
                        }))
                        .child(
                            text(move || {
                                if item.get().enabled {
                                    nsh_core::t!("ops.cron_on")
                                } else {
                                    nsh_core::t!("ops.cron_off")
                                }
                            })
                            .text_size(px(11.0))
                            .text_color(move || {
                                if item.get().enabled {
                                    tone_fg(Tone::Success)
                                } else {
                                    theme().muted_foreground
                                }
                            }),
                        ),
                )
                .child(
                    text(move || item.get().schedule)
                        .w(px(150.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .overflow_hidden()
                        .truncate(),
                )
                .child(
                    text(move || item.get().command)
                        .flex_1()
                        .min_w(px(200.0))
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground)
                        .overflow_hidden()
                        .truncate(),
                )
                .child(
                    text(move || format!("L{}", item.get().line_no + 1))
                        .w(px(44.0))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(small_button(nsh_core::t!("ops.cron_toggle"), move || {
                    let line_no = item.get().line_no;
                    let st = st_toggle.clone();
                    spawn(async move {
                        let body = serde_json::json!({ "line_no": line_no });
                        match crate::api_post_authed::<serde_json::Value>(
                            "/api/v1/cron/toggle",
                            &body,
                        )
                        .await
                        {
                            Ok(_) => {
                                st.toast.set(Some(SharedString::from(nsh_core::t!(
                                    "ops.cron_toggled"
                                ))));
                                load_cron(st.clone()).await;
                            }
                            Err(e) => {
                                st.toast.set(Some(SharedString::from(format!(
                                    "{}: {e}",
                                    nsh_core::t!("ops.failed")
                                ))));
                            }
                        }
                    });
                }))
        },
    )
}

pub fn cron_page(state: OpsState) -> impl IntoElement {
    if !state.cron_loaded.get_untracked() {
        spawn(load_cron(state.clone()));
    }
    let st_refresh = state.clone();
    let st_header_add = state.clone();

    let available = state.cron_available;
    let note = state.cron_note;
    let error = state.cron_error;
    let jobs = state.cron_jobs;
    let draft = state.cron_draft;
    let raw_orig = state.cron_raw;
    let loaded = state.cron_loaded;
    let busy = state.cron_busy;
    let preview = state.unit_preview_diff;
    let validation = state.cron_validation;
    let toast = state.toast;

    crate::ui_layout::page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(page_header(
                "pages.cron.title",
                "pages.cron.subtitle",
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(small_button(nsh_core::t!("ops.cron_add_form"), move || {
                        let cur = st_header_add.cron_raw_view.get_untracked();
                        st_header_add.cron_raw_view.set(!cur);
                    }))
                    .child(small_button(nsh_core::t!("common.refresh"), move || {
                        let s = st_refresh.clone();
                        spawn(load_cron(s));
                    })),
            ))
            .child(when(
                move || !available.get(),
                move || {
                    card().child(inline_alert(
                        move || {
                            note.get()
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| nsh_core::t!("ops.crontab_unavailable"))
                        },
                        || Tone::Warning,
                    ))
                },
            ))
            .child(when(
                move || available.get(),
                move || {
                    let jobs_rows = cron_jobs_rows(state.clone());
                    let s_diff = state.clone();
                    let s_reset = state.clone();
                    let s_sched = state.clone();
                    let s_cmd = state.clone();
                    let s_add = state.clone();
                    let s_save = state.clone();
                    let s_check = state.clone();
                    let s_edit_clear = state.clone();
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(12.0))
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
                            move || note.get().is_some(),
                            move || {
                                inline_alert(
                                    move || note.get().map(|e| e.to_string()).unwrap_or_default(),
                                    || Tone::Warning,
                                )
                            },
                        ))
                        .child(
                            card()
                                .child(
                                    text(nsh_core::t!("ops.cron_jobs_title"))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(
                                    scroll().horizontal().w_full().min_w(px(0.0)).child(
                                        view()
                                            .w_full()
                                            .min_w(px(620.0))
                                            .flex_col()
                                            .child(
                                                view()
                                                    .w_full()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(10.0))
                                                    .px(px(10.0))
                                                    .py(px(4.0))
                                                    .child(th(nsh_core::t!("ops.th_state"), 64.0))
                                                    .child(th(
                                                        nsh_core::t!("ops.th_schedule"),
                                                        150.0,
                                                    ))
                                                    .child(th(
                                                        nsh_core::t!("ops.th_command"),
                                                        240.0,
                                                    )),
                                            )
                                            .child(scroll().w_full().h(px(200.0)).child(
                                                view().w_full().flex_col().child(jobs_rows),
                                            )),
                                    ),
                                )
                                .child(when(
                                    move || loaded.get() && jobs.get().is_empty(),
                                    move || {
                                        text(nsh_core::t!("ops.cron_empty"))
                                            .text_size(px(12.0))
                                            .text_color(move || theme().muted_foreground)
                                    },
                                ))
                                .child(
                                    text(move || {
                                        if draft.get() != raw_orig.get() {
                                            nsh_core::t!("ops.cron_unsaved")
                                        } else {
                                            String::new()
                                        }
                                    })
                                    .text_size(px(11.0))
                                    .text_color(move || tone_fg(Tone::Warning)),
                                ),
                        )
                        .child(
                            card()
                                .child(
                                    view()
                                        .w_full()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            text(nsh_core::t!("ops.cron_editor_title"))
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().card_foreground),
                                        )
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(small_button(
                                                    nsh_core::t!("ops.cron_validate"),
                                                    move || {
                                                        let content =
                                                            s_check.cron_draft.get_untracked();
                                                        spawn(validate_cron(
                                                            s_check.clone(),
                                                            content,
                                                        ));
                                                    },
                                                ))
                                                .child(small_button(
                                                    nsh_core::t!("ops.preview_diff"),
                                                    move || {
                                                        let cur = s_diff
                                                            .unit_preview_diff
                                                            .get_untracked();
                                                        s_diff.unit_preview_diff.set(!cur);
                                                    },
                                                ))
                                                .child(small_button(
                                                    nsh_core::t!("ops.cron_reset"),
                                                    move || {
                                                        let orig = s_reset.cron_raw.get_untracked();
                                                        s_reset.cron_draft.set(orig);
                                                    },
                                                )),
                                        ),
                                )
                                .child(when(
                                    move || preview.get(),
                                    move || {
                                        let lines = line_diff(&raw_orig.get(), &draft.get());
                                        scroll().horizontal().w_full().max_h(px(200.0)).child(
                                            text(move || lines.join("\n"))
                                                .w_full()
                                                .text_size(px(11.0))
                                                .line_height(px(17.0))
                                                .text_color(move || theme().muted_foreground),
                                        )
                                    },
                                ))
                                .child(
                                    view()
                                        .w_full()
                                        .h(px(260.0))
                                        .rounded(px(8.0))
                                        .border_1()
                                        .border_color(move || theme().border)
                                        .overflow_hidden()
                                        .child(
                                            editor()
                                                .w_full()
                                                .h(px(260.0))
                                                .language("plaintext")
                                                .line_numbers(true)
                                                .soft_wrap(true)
                                                .value(move || SharedString::from(draft.get()))
                                                .on_change(move |value: &SharedString| {
                                                    draft.set(value.to_string());
                                                    s_edit_clear.cron_validation.set(None);
                                                }),
                                        ),
                                )
                                .child(when(
                                    move || validation.get().is_some(),
                                    move || {
                                        inline_alert(
                                            move || {
                                                validation
                                                    .get()
                                                    .map(|e| e.to_string())
                                                    .unwrap_or_default()
                                            },
                                            || Tone::Warning,
                                        )
                                    },
                                ))
                                .child(
                                    view()
                                        .w_full()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(view().flex_1().min_w(px(180.0)).child(text_field(
                                            nsh_core::t!("ops.cron_add_sched_placeholder"),
                                            state.cron_add_sched,
                                            move |value| s_sched.cron_add_sched.set(value),
                                        )))
                                        .child(view().flex_1().min_w(px(180.0)).child(text_field(
                                            nsh_core::t!("ops.cron_add_cmd_placeholder"),
                                            state.cron_add_cmd,
                                            move |value| s_cmd.cron_add_cmd.set(value),
                                        )))
                                        .child(small_button(
                                            nsh_core::t!("ops.cron_add_line"),
                                            move || {
                                                let sched = s_add
                                                    .cron_add_sched
                                                    .get_untracked()
                                                    .trim()
                                                    .to_string();
                                                let cmd = s_add
                                                    .cron_add_cmd
                                                    .get_untracked()
                                                    .trim()
                                                    .to_string();
                                                if sched.is_empty() || cmd.is_empty() {
                                                    s_add.toast.set(Some(SharedString::from(
                                                        nsh_core::t!("ops.cron_add_need_both"),
                                                    )));
                                                    return;
                                                }
                                                let mut cur = s_add.cron_draft.get_untracked();
                                                if !cur.is_empty() && !cur.ends_with('\n') {
                                                    cur.push('\n');
                                                }
                                                cur.push_str(&format!("{sched} {cmd}\n"));
                                                s_add.cron_draft.set(cur);
                                                s_add.cron_add_sched.set(String::new());
                                                s_add.cron_add_cmd.set(String::new());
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
                                        .child(button_primary(
                                            nsh_core::t!("ops.cron_save"),
                                            move || {
                                                let st = s_save.clone();
                                                spawn(validate_and_save_cron(st));
                                            },
                                        ))
                                        .child(when(
                                            move || busy.get(),
                                            move || {
                                                text(nsh_core::t!("ops.saving"))
                                                    .text_size(px(12.0))
                                                    .text_color(move || theme().muted_foreground)
                                            },
                                        )),
                                ),
                        )
                },
            ))
            .child(when(
                move || toast.get().is_some(),
                move || {
                    inline_alert(
                        move || toast.get().map(|t| t.to_string()).unwrap_or_default(),
                        || Tone::Success,
                    )
                },
            )),
    )
}

// ---------------------------------------------------------------------------
// 全局弹层：确认框 / 日志 / 单元编辑器 / 提示
// ---------------------------------------------------------------------------

pub fn ops_overlays(state: OpsState) -> View {
    let confirm = state.confirm;
    let busy = state.busy;
    let st_y = state.clone();
    let st_cancel = state.clone();
    let st_jcancel = state.clone();
    let j_open = state.journal_unit;
    let journal_error = state.journal_error;
    let journal_text = state.journal_text;
    let j_follow = state.journal_follow;
    let j_follow_err = state.journal_follow_error;
    let st_ucl = state.clone();
    let unit_open = state.unit_data;
    let unit_error = state.unit_error;
    let st_draft = state.unit_draft;
    let st_pv = state.unit_preview_diff;
    let toast = state.toast;

    let confirm_dialog = when(
        move || confirm.get().is_some(),
        move || {
            let s_cancel_esc = st_cancel.clone();
            let s_cancel_btn = st_cancel.clone();
            let s_danger = st_y.clone();
            dialog()
            .on_cancel(move || s_cancel_esc.confirm.set(None))
            .child(
                view()
                    .w_full()
                    .h_full()
                    .bg(theme().foreground.opacity(0.32))
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(
                        view()
                            .w(move || px(460.0_f32.min((window().width.0 - 32.0).max(260.0))))
                            .max_h(move || px((window().height.0 - 32.0).max(240.0)))
                            .overflow_hidden()
                            .flex_col()
                            .gap(px(12.0))
                            .p(px(20.0))
                            .rounded(px(10.0))
                            .bg(move || theme().card)
                            .border_1()
                            .border_color(move || theme().border)
                            .child(
                                text(move || {
                                    confirm.get().map(|a| a.title()).unwrap_or_default()
                                })
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                            )
                            .child(
                                text(move || {
                                    confirm.get().map(|a| a.detail()).unwrap_or_default()
                                })
                                .text_size(px(12.0))
                                .line_height(px(19.0))
                                .text_color(move || theme().muted_foreground),
                            )
                            .child(when(
                                move || {
                                    matches!(
                                        confirm.get(),
                                        Some(ConfirmAction::ProcessSignal { signal, .. }) if signal == "TERM"
                                    )
                                },
                                move || {
                                    small_button(
                                        nsh_core::t!("ops.upgrade_kill"),
                                        move || {
                                            if let Some(ConfirmAction::ProcessSignal {
                                                pid,
                                                name,
                                                start_ticks,
                                                ..
                                            }) = confirm.get()
                                            {
                                                confirm.set(Some(ConfirmAction::ProcessSignal {
                                                    pid,
                                                    name,
                                                    start_ticks,
                                                    signal: "KILL".to_string(),
                                                }));
                                            }
                                        },
                                    )
                                },
                            ))
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .justify_end()
                                    .gap(px(8.0))
                                    .child(button_secondary(
                                        nsh_core::t!("ops.cancel"),
                                        move || {
                                            s_cancel_btn.confirm.set(None);
                                        },
                                    ))
                                    .child(button_danger(
                                        nsh_core::t!("ops.confirm"),
                                        move || {
                                            if busy.get_untracked() {
                                                return;
                                            }
                                            if let Some(action) = confirm.get_untracked() {
                                                let s = s_danger.clone();
                                                spawn(run_confirm(s, action));
                                            }
                                        },
                                    )),
                            ),
                    ),
            )
        },
    );

    let journal_dialog = when(
        move || j_open.get().is_some(),
        move || {
            let s_esc = st_jcancel.clone();
            let s_close = st_jcancel.clone();
            let s_follow = st_jcancel.clone();
            dialog().on_cancel(move || close_journal(&s_esc)).child(
                view()
                    .w_full()
                    .h_full()
                    .bg(theme().foreground.opacity(0.32))
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(
                        view()
                            .w(move || px(860.0_f32.min((window().width.0 - 32.0).max(260.0))))
                            .h(move || px(560.0_f32.min((window().height.0 - 32.0).max(260.0))))
                            .overflow_hidden()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(18.0))
                            .rounded(px(10.0))
                            .bg(move || theme().card)
                            .border_1()
                            .border_color(move || theme().border)
                            .child(
                                text(move || {
                                    nsh_core::t!(
                                        "ops.journal_title",
                                        unit =
                                            j_open.get().map(|u| u.to_string()).unwrap_or_default()
                                    )
                                })
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground)
                                .max_w_full()
                                .truncate(),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(ui_filter_chip(
                                        nsh_core::t!("ops.journal_follow").to_string(),
                                        move || j_follow.get(),
                                        move || toggle_journal_follow(s_follow.clone()),
                                    ))
                                    .child(
                                        text(move || {
                                            if j_follow.get() {
                                                nsh_core::t!("ops.journal_follow_on").to_string()
                                            } else {
                                                nsh_core::t!("ops.journal_follow_off").to_string()
                                            }
                                        })
                                        .text_size(px(11.0))
                                        .text_color(move || theme().muted_foreground),
                                    ),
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
                                scroll().flex_1().w_full().min_w(px(0.0)).child(
                                    scroll().horizontal().w_full().child(
                                        text(move || journal_text.get())
                                            .text_size(px(11.0))
                                            .line_height(px(17.0))
                                            .text_color(move || theme().foreground),
                                    ),
                                ),
                            )
                            .child(view().w_full().flex_row().justify_end().child(
                                button_secondary(nsh_core::t!("ops.close"), move || {
                                    close_journal(&s_close);
                                }),
                            )),
                    ),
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
            dialog().on_cancel(move || s_esc.unit_data.set(None)).child(
                view()
                    .w_full()
                    .h_full()
                    .bg(theme().foreground.opacity(0.32))
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(
                        view()
                            .w(move || px(900.0_f32.min((window().width.0 - 32.0).max(260.0))))
                            .h(move || px(640.0_f32.min((window().height.0 - 32.0).max(260.0))))
                            .overflow_hidden()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(18.0))
                            .rounded(px(10.0))
                            .bg(move || theme().card)
                            .border_1()
                            .border_color(move || theme().border)
                            .child(
                                text(move || match unit_open.get() {
                                    Some(u) => {
                                        nsh_core::t!("ops.unit_title", unit = u.unit, path = u.path)
                                    }
                                    None => String::new(),
                                })
                                .max_w_full()
                                .truncate()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                            )
                            .child(when(
                                move || unit_error.get().is_some(),
                                move || {
                                    inline_alert(
                                        move || {
                                            unit_error
                                                .get()
                                                .map(|e| e.to_string())
                                                .unwrap_or_default()
                                        },
                                        || Tone::Danger,
                                    )
                                },
                            ))
                            .child(when(
                                move || st_pv.get(),
                                move || {
                                    let lines = match (unit_open.get(), st_draft.get()) {
                                        (Some(u), d) => line_diff(&u.content, &d),
                                        _ => Vec::new(),
                                    };
                                    scroll().w_full().h(px(180.0)).child(
                                        scroll().horizontal().w_full().child(
                                            text(move || lines.join("\n"))
                                                .text_size(px(11.0))
                                                .line_height(px(17.0))
                                                .text_color(move || theme().muted_foreground),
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
                                            .on_change(move |value: &SharedString| {
                                                draft_ed.set(value.to_string());
                                            }),
                                    ),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        text(move || match unit_open.get() {
                                            Some(u) if !u.editable => {
                                                nsh_core::t!("ops.unit_readonly_hint")
                                            }
                                            Some(u) if !u.backups.is_empty() => {
                                                nsh_core::t!(
                                                    "ops.unit_backups",
                                                    n = u.backups.len()
                                                )
                                            }
                                            _ => String::new(),
                                        })
                                        .text_size(px(11.0))
                                        .text_color(move || theme().muted_foreground),
                                    )
                                    .child(
                                        view()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(small_button(
                                                nsh_core::t!("ops.preview_diff"),
                                                move || {
                                                    let cur =
                                                        s_pv.unit_preview_diff.get_untracked();
                                                    s_pv.unit_preview_diff.set(!cur);
                                                },
                                            ))
                                            .child(small_button(
                                                nsh_core::t!("ops.unit_rollback"),
                                                move || {
                                                    if let Some(u) = unit_open.get()
                                                        && let Some(b) = u.backups.first()
                                                    {
                                                        s_roll.confirm.set(Some(
                                                            ConfirmAction::UnitRollback {
                                                                unit: u.unit,
                                                                backup: b.clone(),
                                                            },
                                                        ));
                                                    }
                                                },
                                            ))
                                            .child(button_secondary(
                                                nsh_core::t!("ops.close"),
                                                move || {
                                                    s_close.unit_data.set(None);
                                                },
                                            ))
                                            .child(button_primary(
                                                nsh_core::t!("ops.unit_save"),
                                                move || {
                                                    if let Some(u) = unit_open.get() {
                                                        if !u.editable {
                                                            return;
                                                        }
                                                        s_save.confirm.set(Some(
                                                            ConfirmAction::UnitSave {
                                                                unit: u.unit,
                                                                sha256: u.sha256,
                                                            },
                                                        ));
                                                    }
                                                },
                                            )),
                                    ),
                            ),
                    ),
            )
        },
    );

    let toast_box = when(
        move || toast.get().is_some(),
        move || {
            view().w_full().flex_row().justify_end().child(
                button()
                    .max_w(move || px(520.0_f32.min((window().width.0 - 32.0).max(200.0))))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(move || theme().card)
                    .border_1()
                    .border_color(move || theme().border)
                    .on_press(move || toast.set(None))
                    .child(
                        text(move || toast.get().map(|t| t.to_string()).unwrap_or_default())
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                    ),
            )
        },
    );

    view()
        .flex_col()
        .child(toast_box)
        .child(confirm_dialog)
        .child(journal_dialog)
        .child(unit_dialog)
}
