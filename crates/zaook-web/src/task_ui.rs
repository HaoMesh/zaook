//! 消息盒子与后台任务中心：任务列表 / 消息列表 / 执行日志三页签，
//! 轮询 `/api/v1/tasks` 进度，支持取消、清空、队列异常恢复与实时日志查看。

mod deploy;

#[allow(unused_imports)]
pub use deploy::{deploy_dialog, deploy_page};

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use nsh_base::{TabElement, alert_dialog, button, progress, tab, tabs, theme};
use nsh_core::{geometry::Axis, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::icons::{Icon, icon, ui_icon};
use crate::pages::feedback::{busy_label, copy_button, with_text_tooltip};
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_secondary_state, card, inline_alert,
    modal_frame, status_badge, tone_fg,
};
use crate::ui_layout::{action_group, empty_state, error_state, loading_state, text_tooltip};

/// 轮询间隔：4 秒
const POLL_INTERVAL: Duration = Duration::from_secs(4);
/// 连续读取失败达到该次数时提示队列异常
const QUEUE_ERROR_THRESHOLD: u32 = 2;
/// 任务进度超过该毫秒数未变化视为长时间无进展
const STALL_THRESHOLD_MS: u64 = 120_000;
/// 日志最大保留行数，控制 1C1G 机器内存占用
const MAX_LOG_LINES: usize = 200;
const EVENTS_API: &str = "/api/v1/events";
const SYSLOG_API: &str = "/api/v1/syslogs/query";

// ---------------------------------------------------------------------------
// 后端 API 契约数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct TaskItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub status: String, // "running" | "done" | "failed" | "cancelled"
    #[serde(default)]
    pub progress: Option<u8>,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub started_at_ms: u64,
    #[serde(default)]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub cancellable: bool,
    #[serde(default)]
    pub ref_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct TaskList {
    #[serde(default)]
    pub items: Vec<TaskItem>,
    #[serde(default)]
    pub running: usize,
    #[serde(default)]
    pub total: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct CancelTaskResp {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct ClearTasksResp {
    #[serde(default)]
    pub cleared: usize,
}

/// 站内通知（复用 `/api/v1/events`）。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct BoxMessage {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub level: String,
    #[serde(default, rename = "read_at", deserialize_with = "deserialize_read_at")]
    pub read: bool,
    #[serde(default)]
    pub created_at: i64,
}

fn deserialize_read_at<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    Ok(Option::<i64>::deserialize(value)?.is_some())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Default)]
struct EventBatch {
    #[serde(default)]
    items: Vec<BoxMessage>,
    #[serde(default)]
    unread_count: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Default)]
struct UnreadCount {
    #[serde(default)]
    unread_count: u64,
}

/// journald 日志行（复用 `/api/v1/syslogs/query`）。
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
enum LogTime {
    Unix(u64),
    Text(String),
}

impl LogTime {
    fn label(&self) -> String {
        match self {
            Self::Unix(secs) => crate::pages::format_datetime_utc8(secs.saturating_mul(1000)),
            Self::Text(text) if !text.is_empty() => text.clone(),
            _ => nsh_core::t!("common.unknown"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Default)]
struct SyslogLine {
    #[serde(default)]
    time: Option<LogTime>,
    #[serde(default)]
    level: String,
    #[serde(default)]
    unit: String,
    #[serde(default)]
    message: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Default)]
struct SyslogResp {
    #[serde(default)]
    lines: Vec<SyslogLine>,
    #[serde(default)]
    total: usize,
}

/// 执行日志视图的一行：既包含任务轮询快照，也包含 journald 关联日志。
#[derive(Clone, Debug, PartialEq)]
struct LogEntry {
    time: String,
    tone: Tone,
    source: String,
    message: String,
}

// ---------------------------------------------------------------------------
// 格式化与状态辅助函数（公开供单元测试验证）
// ---------------------------------------------------------------------------

/// 格式化耗时：
/// - `< 60,000 ms` 为 `"{secs}s"`
/// - `>= 60,000 ms` 为 `"{mins}m {rem_secs}s"`
pub fn fmt_elapsed(ms: u64) -> String {
    let total_secs = ms / 1000;
    if total_secs < 60 {
        format!("{}s", total_secs)
    } else {
        let mins = total_secs / 60;
        let rem_secs = total_secs % 60;
        format!("{}m {}s", mins, rem_secs)
    }
}

/// 状态元数据映射：返回 `(i18n key, Tone)`
pub fn status_meta(status: &str) -> (&'static str, Tone) {
    match status {
        "running" => ("task_ui.status_running", Tone::Success),
        "done" => ("task_ui.status_done", Tone::Success),
        "failed" => ("task_ui.status_failed", Tone::Danger),
        "cancelled" => ("task_ui.status_cancelled", Tone::Muted),
        _ => ("servers_ui.status_unknown", Tone::Muted),
    }
}

/// 根据任务 `kind` 选择对应的图标，覆盖后端 `tasks.start` 实际发出的全部 kind。
pub fn task_kind_icon(kind: &str) -> Icon {
    match kind {
        "backup" | "file_archive" | "file_extract" | "archive" | "compress" | "extract" => {
            Icon::FileArchive
        }
        "file_upload" | "upload" => Icon::Upload,
        "download" => Icon::Download,
        "docker_pull" | "docker" | "app_docker" => Icon::Docker,
        "app_action" | "app_system" | "app_plugin" => Icon::Modules,
        "disk_scan" => Icon::HardDrive,
        "copy" => Icon::Copy,
        "delete" | "remove" => Icon::Trash2,
        _ => Icon::Refresh,
    }
}

/// 计算有效耗时（优先取 `elapsed_ms`，若为 0 且有 `finished_at_ms` 则用时间差兜底）
pub fn effective_elapsed_ms(item: &TaskItem) -> u64 {
    if item.elapsed_ms > 0 {
        item.elapsed_ms
    } else if let Some(fin) = item.finished_at_ms {
        fin.saturating_sub(item.started_at_ms)
    } else {
        0
    }
}

/// 判断是否有已结束（可清空）的任务
pub fn has_finished_tasks(items: &[TaskItem]) -> bool {
    items.iter().any(|i| i.status != "running")
}

/// 判断单条运行中任务是否长时间无进展。
pub fn is_stalled(
    item: &TaskItem,
    last_progress: Option<u8>,
    last_change_ms: u64,
    now_ms: u64,
) -> bool {
    if item.status != "running" || last_change_ms == 0 {
        return false;
    }
    last_progress == item.progress && now_ms.saturating_sub(last_change_ms) >= STALL_THRESHOLD_MS
}

/// 找出所有进度停滞的运行中任务 ID。
pub fn stalled_task_ids(
    items: &[TaskItem],
    progress_at: &BTreeMap<String, u64>,
    last_progress: &BTreeMap<String, Option<u8>>,
    now: u64,
) -> Vec<String> {
    items
        .iter()
        .filter(|item| {
            let Some(changed) = progress_at.get(&item.id).copied() else {
                return false;
            };
            is_stalled(
                item,
                last_progress.get(&item.id).copied().flatten(),
                changed,
                now,
            )
        })
        .map(|item| item.id.clone())
        .collect()
}

/// 站内消息未读数。
#[allow(dead_code)]
pub fn message_unread_count(messages: &[BoxMessage]) -> usize {
    messages.iter().filter(|m| !m.read).count()
}

/// 关联 journald 日志查询 URL：只按任务关键词过滤，沿用现有 syslogs 接口。
pub fn task_log_url(task_id: &str) -> String {
    format!(
        "{SYSLOG_API}?source=journald&level=all&keyword={}&lines={MAX_LOG_LINES}",
        query_encode(task_id)
    )
}

fn now_ms() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        (js_sys::Date::now().max(0.0)) as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// 路径段安全编码（替换斜杠等防注入，一般 id 不含特殊字符）。
fn urlencoding_path(s: &str) -> String {
    s.replace('/', "%2F")
}

/// 查询参数值编码：保留 ASCII 字母数字与 `-_.~`，其余按 UTF-8 字节百分号编码。
fn query_encode(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 站内消息状态（复用 /api/v1/events）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct MessageBoxState {
    owner: Owner,
    items: Signal<Vec<BoxMessage>>,
    unread: Signal<u64>,
    loading: Signal<bool>,
    loaded: Signal<bool>,
    error: Signal<Option<String>>,
    notice: Signal<Option<(Tone, String)>>,
}

impl MessageBoxState {
    fn new() -> Self {
        let state = Self {
            owner: Owner::current(),
            items: signal(Vec::new()),
            unread: signal(0),
            loading: signal(false),
            loaded: signal(false),
            error: signal(None),
            notice: signal(None),
        };
        crate::command_ui::bridge_tone_message(state.notice);
        state
    }

    fn refresh(self) {
        if !crate::hub_ui::permitted("bots.read") || self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        let url = format!("{EVENTS_API}?limit=25&unread=false");
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<EventBatch>(&url).await {
                Ok(batch) => {
                    self.items.set(batch.items);
                    self.unread.set(batch.unread_count);
                    self.loaded.set(true);
                }
                Err(err) => self.error.set(Some(nsh_core::t!(
                    "task_ui.messages_load_failed",
                    err = err
                ))),
            }
            self.loading.set(false);
        });
    }

    fn mark_read(self, id: i64) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            let path = format!("{EVENTS_API}/{id}/read");
            match crate::api_post_authed::<UnreadCount>(&path, &json!({})).await {
                Ok(count) => {
                    self.unread.set(count.unread_count);
                    self.items.update(|items| {
                        if let Some(item) = items.iter_mut().find(|item| item.id == id) {
                            item.read = true;
                        }
                    });
                    self.notice.set(Some((
                        Tone::Success,
                        nsh_core::t!("task_ui.messages_marked"),
                    )));
                }
                Err(err) => self.error.set(Some(nsh_core::t!(
                    "task_ui.messages_load_failed",
                    err = err
                ))),
            }
            self.loading.set(false);
        });
    }

    fn mark_all(self) {
        let Some(last) = self
            .items
            .with_untracked(|items| items.first().map(|m| m.id))
        else {
            return;
        };
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            let path = format!("{EVENTS_API}/read-all?through={last}");
            match crate::api_post_authed::<UnreadCount>(&path, &json!({})).await {
                Ok(count) => {
                    self.unread.set(count.unread_count);
                    self.items.update(|items| {
                        for item in items.iter_mut() {
                            item.read = true;
                        }
                    });
                    self.notice.set(Some((
                        Tone::Success,
                        nsh_core::t!("task_ui.messages_all_read"),
                    )));
                }
                Err(err) => self.error.set(Some(nsh_core::t!(
                    "task_ui.messages_load_failed",
                    err = err
                ))),
            }
            self.loading.set(false);
        });
    }
}

// ---------------------------------------------------------------------------
// 执行日志状态（复用 /api/v1/tasks 快照 + /api/v1/syslogs/query）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TaskLogState {
    owner: Owner,
    lines: Signal<Vec<SyslogLine>>,
    loading: Signal<bool>,
    error: Signal<Option<String>>,
    req_gen: Signal<u64>,
}

impl TaskLogState {
    fn new() -> Self {
        Self {
            owner: Owner::current(),
            lines: signal(Vec::new()),
            loading: signal(false),
            error: signal(None),
            req_gen: signal(0),
        }
    }

    fn clear(self) {
        self.lines.set(Vec::new());
        self.error.set(None);
        self.req_gen.update(|g| *g = g.wrapping_add(1));
    }

    fn fetch(self, id: String) {
        if id.trim().is_empty() || self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        let req = self.req_gen.get_untracked().wrapping_add(1);
        self.req_gen.set(req);
        crate::spawn_root(self.owner, async move {
            let result = crate::api_get_authed::<SyslogResp>(&task_log_url(&id)).await;
            if self.req_gen.get_untracked() != req {
                return;
            }
            self.loading.set(false);
            match result {
                Ok(resp) => {
                    let mut lines = resp.lines;
                    if lines.len() > MAX_LOG_LINES {
                        lines.drain(..lines.len() - MAX_LOG_LINES);
                    }
                    self.lines.set(lines);
                }
                Err(err) => {
                    self.lines.set(Vec::new());
                    self.error
                        .set(Some(nsh_core::t!("task_ui.log_load_failed", err = err)));
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// 状态管理器
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
enum TaskAction {
    Cancel { id: String, target: String },
    ClearFinished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoxTab {
    Tasks,
    Messages,
    Logs,
}

#[derive(Clone, Copy)]
pub struct TaskCenterState {
    pub open: Signal<bool>,
    pub items: Signal<Vec<TaskItem>>,
    pub running_count: Signal<usize>,
    pub total_count: Signal<usize>,
    pub error_msg: Signal<Option<String>>,
    notice: Signal<Option<(Tone, String)>>,
    confirming: Signal<bool>,
    pub action_busy: Signal<bool>,
    pub alive: Signal<bool>,
    pub loaded: Signal<bool>,
    loading: Signal<bool>,
    pub poll_gen: Signal<u64>,
    pub owner: Owner,
    active_tab: Signal<BoxTab>,
    selected_task_id: Signal<String>,
    consecutive_errors: Signal<u32>,
    last_progress: Signal<BTreeMap<String, Option<u8>>>,
    progress_at: Signal<BTreeMap<String, u64>>,
    messages: MessageBoxState,
    logs: TaskLogState,
}

impl TaskCenterState {
    pub fn new() -> Self {
        let owner = Owner::current();
        let state = Self {
            open: signal(false),
            items: signal(Vec::new()),
            running_count: signal(0),
            total_count: signal(0),
            error_msg: signal(None),
            notice: signal(None),
            confirming: signal(false),
            action_busy: signal(false),
            alive: signal(true),
            loaded: signal(false),
            loading: signal(false),
            poll_gen: signal(0),
            owner,
            active_tab: signal(BoxTab::Tasks),
            selected_task_id: signal(String::new()),
            consecutive_errors: signal(0),
            last_progress: signal(BTreeMap::<String, Option<u8>>::new()),
            progress_at: signal(BTreeMap::<String, u64>::new()),
            messages: MessageBoxState::new(),
            logs: TaskLogState::new(),
        };
        crate::command_ui::bridge_tone_message(state.notice);
        state
    }

    pub fn stop(self) {
        self.alive.set(false);
        self.poll_gen
            .set(self.poll_gen.get_untracked().wrapping_add(1));
        self.logs
            .req_gen
            .set(self.logs.req_gen.get_untracked().wrapping_add(1));
    }

    fn select_tab(self, next: BoxTab) {
        self.active_tab.set(next);
        match next {
            BoxTab::Tasks => self.fetch_tasks(false),
            BoxTab::Messages => self.messages.refresh(),
            BoxTab::Logs => self.refresh_logs(),
        }
    }

    fn select_task(self, id: String) {
        self.selected_task_id.set(id.clone());
        self.active_tab.set(BoxTab::Logs);
        self.logs.fetch(id);
    }

    fn refresh_logs(self) {
        let id = self.selected_task_id.get_untracked();
        if id.is_empty() {
            self.logs.clear();
        } else {
            self.logs.fetch(id);
        }
    }

    /// 队列异常时的重置入口：清空停滞跟踪并重新拉取，不伪造后端操作成功。
    fn reset_queue(self) {
        self.consecutive_errors.set(0);
        self.last_progress.set(BTreeMap::new());
        self.progress_at.set(BTreeMap::new());
        self.error_msg.set(None);
        self.poll_gen
            .update(|generation| *generation = generation.wrapping_add(1));
        self.loading.set(false);
        self.notice.set(Some((
            Tone::Success,
            nsh_core::t!("task_ui.queue_reset_done"),
        )));
        self.fetch_tasks(false);
    }

    /// 重启面板队列入口：后端暂无独立接口，明确提示并引导前往服务管理。
    fn request_queue_restart(self) {
        self.notice.set(Some((
            Tone::Warning,
            nsh_core::t!("task_ui.queue_restart_toast"),
        )));
        self.reset_queue();
    }

    pub fn fetch_tasks(self, silent: bool) {
        if !self.alive.get_untracked()
            || self.loading.get_untracked()
            || self.action_busy.get_untracked()
        {
            return;
        }
        self.loading.set(true);
        if !silent {
            self.error_msg.set(None);
        }
        let generation = self.poll_gen.get_untracked();
        crate::spawn_root(self.owner, async move {
            let result = crate::api_get_authed::<TaskList>("/api/v1/tasks").await;
            if self.poll_gen.get_untracked() != generation {
                return;
            }
            self.loading.set(false);
            match result {
                Ok(list) => {
                    let now = now_ms();
                    self.last_progress.update(|prev| {
                        prev.retain(|id, _| list.items.iter().any(|task| task.id == *id));
                    });
                    self.progress_at.update(|times| {
                        times.retain(|id, _| list.items.iter().any(|task| task.id == *id));
                        for task in &list.items {
                            if task.status != "running" {
                                continue;
                            }
                            let unchanged = self
                                .last_progress
                                .with_untracked(|p| p.get(&task.id).copied().flatten())
                                == task.progress;
                            if !unchanged || !times.contains_key(&task.id) {
                                times.insert(task.id.clone(), now);
                            }
                        }
                    });
                    self.last_progress.set(
                        list.items
                            .iter()
                            .filter(|task| task.status == "running")
                            .map(|task| (task.id.clone(), task.progress))
                            .collect(),
                    );
                    self.items.set(list.items);
                    self.running_count.set(list.running);
                    self.total_count.set(list.total);
                    self.consecutive_errors.set(0);
                    self.loaded.set(true);
                    if self.active_tab.get_untracked() == BoxTab::Logs
                        && !self.selected_task_id.with_untracked(String::is_empty)
                    {
                        self.refresh_logs();
                    }
                }
                Err(err)
                    if !silent || (self.open.get_untracked() && !self.loaded.get_untracked()) =>
                {
                    self.consecutive_errors
                        .update(|count| *count = count.saturating_add(1));
                    self.error_msg
                        .set(Some(nsh_core::t!("task_ui.load_failed", err = err)));
                }
                Err(_) => {
                    self.consecutive_errors
                        .update(|count| *count = count.saturating_add(1));
                }
            }
        });
    }

    /// 危险操作由系统弹窗二次确认；确认后才发请求。
    fn request_action(self, action: TaskAction) {
        if self.action_busy.get_untracked() || self.confirming.get_untracked() {
            return;
        }
        let (title, warning, confirm_label) = match &action {
            TaskAction::Cancel { target, .. } => (
                nsh_core::t!("core5_task_cancel"),
                nsh_core::t!("core5_task_cancel_scope", task = target.as_str()),
                nsh_core::t!("core5_task_cancel"),
            ),
            TaskAction::ClearFinished => (
                nsh_core::t!("task_ui.clear_finished"),
                nsh_core::t!("core5_tasks_clear_scope"),
                nsh_core::t!("task_ui.clear_finished"),
            ),
        };
        self.error_msg.set(None);
        let shown = alert_dialog()
            .title(title)
            .description(warning)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("confirm", confirm_label)
            .close_on_escape(true)
            .show();
        if shown.closer().is_none() {
            return;
        }
        self.confirming.set(true);
        crate::spawn_root(self.owner, async move {
            let reply = shown.await;
            self.confirming.set(false);
            if reply.is_ok_and(|result| result.action.as_deref() == Some("confirm")) {
                self.submit_action(action);
            }
        });
    }

    fn submit_action(self, action: TaskAction) {
        if self.action_busy.get_untracked() {
            return;
        }
        self.action_busy.set(true);
        self.error_msg.set(None);
        self.poll_gen
            .update(|generation| *generation = generation.wrapping_add(1));
        self.loading.set(false);
        crate::spawn_root(self.owner, async move {
            let result = match &action {
                TaskAction::Cancel { id, target } => {
                    let path = format!("/api/v1/tasks/{}/cancel", urlencoding_path(id));
                    crate::api_post_authed::<CancelTaskResp>(&path, &json!({}))
                        .await
                        .map(|_| nsh_core::t!("core5_task_cancelled", task = target.as_str()))
                        .map_err(|err| nsh_core::t!("task_ui.cancel_failed", err = err))
                }
                TaskAction::ClearFinished => {
                    crate::api_post_authed::<ClearTasksResp>("/api/v1/tasks/clear", &json!({}))
                        .await
                        .map(|response| {
                            nsh_core::t!("core5_tasks_cleared", count = response.cleared)
                        })
                        .map_err(|err| nsh_core::t!("task_ui.clear_failed", err = err))
                }
            };
            if !self.alive.get_untracked() {
                return;
            }
            self.action_busy.set(false);
            match result {
                Ok(notice) => {
                    if matches!(action, TaskAction::ClearFinished) {
                        self.items
                            .update(|items| items.retain(|item| item.status == "running"));
                        self.last_progress.set(BTreeMap::new());
                        self.progress_at.set(BTreeMap::new());
                        let running = self.items.with_untracked(Vec::len);
                        self.running_count.set(running);
                        self.total_count.set(running);
                    }
                    self.notice.set(Some((Tone::Success, notice)));
                    self.fetch_tasks(false);
                }
                Err(error) => self.error_msg.set(Some(error)),
            }
        });
    }
}

// ---------------------------------------------------------------------------
// 顶栏入口按钮与消息盒子弹窗
// ---------------------------------------------------------------------------

/// 后台任务中心入口及三页签消息盒子；`compact` 为真时只显示图标与计数徽标。
pub fn task_center(compact: impl Fn() -> bool + 'static) -> impl IntoElement {
    let compact: Rc<dyn Fn() -> bool> = Rc::new(compact);
    let state = TaskCenterState::new();

    state.fetch_tasks(true);
    state.messages.refresh();

    {
        let st = state;
        set_interval(POLL_INTERVAL, move || {
            if !st.alive.get_untracked() {
                return;
            }
            st.fetch_tasks(true);
        });
    }

    cleanup({
        let st = state;
        move || st.stop()
    });

    let st_btn = state;
    let st_panel = state;
    let compact_btn = compact.clone();
    let compact_text = compact;

    view()
        .flex_row()
        .items_center()
        .child(
            button()
                .h(px(30.0))
                .px(move || px(if compact_btn() { 7.0 } else { 10.0 }))
                .flex_row()
                .items_center()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .hover(move |s| s.bg(move || theme().accent))
                .accessibility_label(t!("task_ui.message_box_title"))
                .tooltip(text_tooltip(t!("task_ui.message_box_title")))
                .on_press(move || {
                    st_btn.open.set(true);
                    st_btn.active_tab.set(BoxTab::Tasks);
                    st_btn.fetch_tasks(false);
                })
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(Icon::Refresh).text_color(move || theme().foreground))
                        .child(when(
                            move || !compact_text(),
                            move || {
                                text(t!("core6_task_title"))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().foreground)
                            },
                        ))
                        .child(when(
                            move || st_btn.running_count.get() > 0,
                            move || {
                                let running = st_btn.running_count;
                                view()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(999.0))
                                    .bg(move || tone_fg(Tone::Success).opacity(0.14))
                                    .child(
                                        text(move || running.get().to_string())
                                            .text_color(move || tone_fg(Tone::Success))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                            },
                        )),
                ),
        )
        .child(when(
            move || st_panel.open.get(),
            move || {
                dynamic(move || {
                    let close = Rc::new(move || st_panel.open.set(false));
                    let footer = action_group().child(button_secondary_state(
                        busy_label(
                            nsh_core::t!("common.refresh"),
                            nsh_core::t!("core5_refreshing"),
                            move || st_panel.loading.get(),
                        ),
                        move || st_panel.loading.get() || st_panel.action_busy.get(),
                        move || match st_panel.active_tab.get_untracked() {
                            BoxTab::Tasks => st_panel.fetch_tasks(false),
                            BoxTab::Messages => st_panel.messages.refresh(),
                            BoxTab::Logs => st_panel.refresh_logs(),
                        },
                    ));
                    modal_frame(
                        ModalFrame::new(
                            t!("task_ui.message_box_title"),
                            620.0,
                            close,
                            render_message_box(st_panel),
                        )
                        .subtitle(nsh_core::t!("task_ui.message_box_subtitle"))
                        .footer(footer),
                    )
                    .into_element()
                })
            },
        ))
}

/// 页签：与其余原生 `tabs()` 一致，选中态用主题主色，可带计数徽标。
fn box_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    badge: impl Fn() -> Option<usize> + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> TabElement {
    tab()
        .selected(selected)
        .on_press(move |_: &()| on_press())
        .h(px(28.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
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
        .child(when(
            move || badge().is_some_and(|count| count > 0),
            move || status_badge(move || badge().unwrap_or(0).to_string(), || Tone::Warning),
        ))
}

/// 消息盒子主体：三个原生页签切换任务列表 / 消息列表 / 执行日志。
fn render_message_box(st: TaskCenterState) -> View {
    let tab_bar = tabs()
        .orientation(Some(Axis::Horizontal))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(box_tab(
            t!("task_ui.tab_tasks"),
            move || st.active_tab.get() == BoxTab::Tasks,
            move || Some(st.running_count.get()),
            move || st.select_tab(BoxTab::Tasks),
        ))
        .child(box_tab(
            t!("task_ui.tab_messages"),
            move || st.active_tab.get() == BoxTab::Messages,
            move || {
                if crate::hub_ui::permitted("bots.read") {
                    Some(st.messages.unread.get() as usize)
                } else {
                    None
                }
            },
            move || st.select_tab(BoxTab::Messages),
        ))
        .child(box_tab(
            t!("task_ui.tab_logs"),
            move || st.active_tab.get() == BoxTab::Logs,
            move || None,
            move || st.select_tab(BoxTab::Logs),
        ));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(tab_bar)
        .child(when(
            move || st.active_tab.get() == BoxTab::Tasks,
            move || render_task_panel_content(st),
        ))
        .child(when(
            move || st.active_tab.get() == BoxTab::Messages,
            move || render_messages(st.messages),
        ))
        .child(when(
            move || st.active_tab.get() == BoxTab::Logs,
            move || render_task_logs(st),
        ))
}

/// 渲染「任务列表」内容：队列健康态、失败提示、进度与取消/查看日志动作。
fn render_task_panel_content(st: TaskCenterState) -> View {
    let st_alert = st;
    let st_empty = st;
    let st_list = st;
    let st_summary = st;

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            action_group()
                .gap(px(8.0))
                .child(status_badge(
                    move || {
                        let run = st_summary.running_count.get();
                        nsh_core::t!("task_ui.running_count", count = run)
                    },
                    move || {
                        if st_summary.running_count.get() > 0 {
                            Tone::Success
                        } else {
                            Tone::Muted
                        }
                    },
                ))
                .child(status_badge(
                    move || {
                        let total = st_summary.total_count.get();
                        nsh_core::t!("core3_task_total_count", count = total)
                    },
                    || Tone::Info,
                ))
                .child(when(
                    move || st_summary.active_tab.get() == BoxTab::Tasks,
                    move || {
                        button_secondary_state(
                            nsh_core::t!("task_ui.clear_finished"),
                            move || {
                                st_summary.action_busy.get()
                                    || !st_summary.items.with(|items| has_finished_tasks(items))
                            },
                            move || st_summary.request_action(TaskAction::ClearFinished),
                        )
                    },
                )),
        )
        .child(when(
            move || st_alert.error_msg.get().is_some(),
            move || {
                let err_sig = st_alert.error_msg;
                inline_alert(move || err_sig.get().unwrap_or_default(), || Tone::Danger)
            },
        ))
        .child(render_queue_health(st))
        .child(when(
            move || st_empty.items.with(Vec::is_empty) && st_empty.loading.get(),
            move || loading_state(nsh_core::t!("core3_task_loading")),
        ))
        .child(when(
            move || {
                st_empty.items.with(Vec::is_empty)
                    && !st_empty.loading.get()
                    && st_empty.loaded.get()
                    && st_empty.error_msg.with(Option::is_none)
                    && st_empty.consecutive_errors.get() < QUEUE_ERROR_THRESHOLD
            },
            move || {
                let refresh_state = st_empty;
                empty_state(
                    nsh_core::t!("core3_task_empty_title"),
                    Some(nsh_core::t!("core3_task_empty_desc")),
                    Some(
                        button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            move || refresh_state.loading.get() || refresh_state.action_busy.get(),
                            move || refresh_state.fetch_tasks(false),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(when(
            move || st.error_msg.with(Option::is_some),
            move || {
                button_secondary_state(
                    busy_label(
                        nsh_core::t!("task_ui.retry_fetch"),
                        nsh_core::t!("core5_refreshing"),
                        move || st.loading.get(),
                    ),
                    move || st.loading.get(),
                    move || st.fetch_tasks(false),
                )
            },
        ))
        .child(when(
            move || !st_list.items.with(Vec::is_empty),
            move || {
                list(
                    move || st_list.items.with(Vec::len),
                    move |at| render_task_item(st_list, at.index()),
                )
                .key_at(move |index| {
                    st_list.items.with(|items| {
                        items
                            .get(index)
                            .map_or_else(String::new, |task| task.id.clone())
                    })
                })
                .estimated_item_size(px(168.0))
                .label(nsh_core::t!("core6_task_title"))
                .w_full()
                .min_w(px(0.0))
                .h(px(360.0))
            },
        ))
}

/// 队列异常 / 长时间无进展时的明确错误态与恢复入口。
fn render_queue_health(st: TaskCenterState) -> impl IntoElement {
    when(
        move || {
            // 轮询结束时随 loading 变化重新评估停滞状态。
            let _ = st.loading.get();
            st.consecutive_errors.get() >= QUEUE_ERROR_THRESHOLD
                || !stalled_task_ids(
                    &st.items.with_untracked(|items| items.clone()),
                    &st.progress_at.with_untracked(|m| m.clone()),
                    &st.last_progress.with_untracked(|m| m.clone()),
                    now_ms(),
                )
                .is_empty()
        },
        move || {
            let stalled = stalled_task_ids(
                &st.items.with_untracked(|items| items.clone()),
                &st.progress_at.with_untracked(|m| m.clone()),
                &st.last_progress.with_untracked(|m| m.clone()),
                now_ms(),
            );
            let queue_broken = st.consecutive_errors.get() >= QUEUE_ERROR_THRESHOLD;
            let (title, desc) = if queue_broken {
                (
                    nsh_core::t!("task_ui.queue_error"),
                    nsh_core::t!("task_ui.queue_error_desc"),
                )
            } else {
                (
                    nsh_core::t!("task_ui.queue_stalled"),
                    nsh_core::t!(
                        "task_ui.queue_stalled_desc",
                        secs = STALL_THRESHOLD_MS / 1000,
                        tasks = stalled.join(", ")
                    ),
                )
            };
            view()
                .w_full()
                .flex_col()
                .gap(px(8.0))
                .child(error_state(title))
                .child(inline_alert(desc, || Tone::Warning))
                .child(
                    action_group()
                        .child(button_secondary_state(
                            nsh_core::t!("task_ui.retry_fetch"),
                            move || st.loading.get(),
                            move || st.fetch_tasks(false),
                        ))
                        .child(button_secondary_state(
                            nsh_core::t!("task_ui.queue_reset"),
                            || false,
                            move || st.reset_queue(),
                        ))
                        .child(button_danger_outline(
                            nsh_core::t!("task_ui.queue_restart"),
                            move || st.loading.get(),
                            move || st.request_queue_restart(),
                        ))
                        .child(button_secondary_state(
                            nsh_core::t!("task_ui.go_services"),
                            || false,
                            || crate::navigate("services"),
                        )),
                )
        },
    )
}

fn task_kind_meta(kind: &str) -> (&'static str, Tone) {
    let key = match kind {
        "backup" => "core6_kind_backup",
        "file_archive" | "archive" | "compress" => "core6_task_kind_archive",
        "file_extract" | "extract" => "core6_task_kind_extract",
        "file_upload" | "upload" => "files_ui.upload",
        "download" => "files_ui.download",
        "docker_pull" | "docker" | "app_docker" => "nav.docker",
        "app_action" | "app_system" | "app_plugin" => "core6_task_kind_app_action",
        "disk_scan" => "core6_task_kind_disk_scan",
        "copy" => "files_ui.copy",
        "delete" | "remove" => "common.delete",
        _ => return ("servers_ui.status_unknown", Tone::Muted),
    };
    (key, Tone::Info)
}

/// 渲染第 `index` 条任务卡片：按位置从列表信号读取，虚拟列表复用时仍响应式更新。
fn render_task_item(st: TaskCenterState, index: usize) -> View {
    let items = st.items;
    let id = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| task.id.clone())
        })
    };
    let title = move || {
        items.with(|list| {
            list.get(index).map_or_else(String::new, |task| {
                if task.title.is_empty() {
                    task.id.clone()
                } else {
                    task.title.clone()
                }
            })
        })
    };
    let elapsed = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| fmt_elapsed(effective_elapsed_ms(task)))
        })
    };
    let status_label = move || {
        items.with(|list| {
            t!(list.get(index).map_or("servers_ui.status_unknown", |task| {
                status_meta(&task.status).0
            }))
        })
    };
    let status_tone = move || {
        items.with(|list| {
            list.get(index)
                .map_or(Tone::Muted, |task| status_meta(&task.status).1)
        })
    };
    let is_failed =
        move || items.with(|list| list.get(index).is_some_and(|task| task.status == "failed"));
    let kind_label = move || {
        items.with(|list| {
            t!(list.get(index).map_or("servers_ui.status_unknown", |task| {
                task_kind_meta(&task.kind).0
            }))
        })
    };
    let kind_tone = move || {
        items.with(|list| {
            list.get(index)
                .map_or(Tone::Muted, |task| task_kind_meta(&task.kind).1)
        })
    };
    let kind_icon = move || {
        items.with(|list| {
            list.get(index)
                .map_or(Icon::Refresh, |task| task_kind_icon(&task.kind))
        })
    };
    let target = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| task.target.clone())
        })
    };
    let detail = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| task.detail.clone())
        })
    };
    let progress_pct = move || {
        items.with(|list| {
            list.get(index)
                .and_then(|task| task.progress)
                .map(|pct| pct.min(100))
        })
    };
    let cancellable = move || {
        items.with(|list| {
            list.get(index)
                .is_some_and(|task| task.cancellable && task.status == "running")
        })
    };

    card().mb(px(8.0)).p(px(12.0)).child(
        view()
            .flex_col()
            .gap(px(6.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(dynamic(move || {
                                ui_icon(kind_icon(), 16.0)
                                    .text_color(move || theme().muted_foreground)
                            }))
                            .child(
                                with_text_tooltip(
                                    text(title)
                                        .min_w(px(0.0))
                                        .max_w_full()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().foreground),
                                    title,
                                )
                                .flex_1(),
                            ),
                    )
                    .child(
                        view()
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                text(elapsed)
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(status_badge(status_label, status_tone)),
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
                    .child(status_badge(kind_label, kind_tone))
                    .child(when(
                        move || !target().is_empty(),
                        move || {
                            with_text_tooltip(crate::ui_layout::td_muted(target), target).flex_1()
                        },
                    ))
                    .child(copy_button(nsh_core::t!("core5_task_id"), move || {
                        id().into()
                    })),
            )
            .child(when(
                move || progress_pct().is_some(),
                move || {
                    view()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            view().flex_row().items_center().justify_between().child(
                                text(move || {
                                    let pct = progress_pct().unwrap_or(0);
                                    nsh_core::t!("task_ui.progress", pct = pct)
                                })
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                            ),
                        )
                        .child(
                            progress()
                                .w_full()
                                .h(px(6.0))
                                .value(move || progress_pct().unwrap_or(0) as f32)
                                .accessibility_label(nsh_core::t!("task_ui.progress_label"))
                                .track_class("w-full h-full rounded-full bg-muted overflow-hidden")
                                .indicator_class("h-full rounded-full bg-primary"),
                        )
                },
            ))
            .child(when(
                move || !detail().is_empty() && !is_failed(),
                move || with_text_tooltip(crate::ui_layout::td_muted(detail), detail),
            ))
            .child(when(is_failed, move || {
                let retry_st = st;
                view()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inline_alert(
                        move || {
                            let msg = detail();
                            if msg.is_empty() {
                                nsh_core::t!("task_ui.failed_hint")
                            } else {
                                msg
                            }
                        },
                        || Tone::Danger,
                    ))
                    .child(action_group().child(button_secondary_state(
                        nsh_core::t!("task_ui.retry_fetch"),
                        move || retry_st.loading.get(),
                        move || retry_st.fetch_tasks(false),
                    )))
            }))
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .mt(px(4.0))
                    .child(button_secondary_state(
                        nsh_core::t!("task_ui.view_logs"),
                        || false,
                        move || st.select_task(id()),
                    ))
                    .child(when(cancellable, move || {
                        button_danger_outline(
                            move || {
                                if st.action_busy.get() {
                                    nsh_core::t!("core4_task_cancelling").to_string()
                                } else {
                                    nsh_core::t!("core5_task_cancel").to_string()
                                }
                            },
                            move || st.action_busy.get(),
                            move || {
                                st.request_action(TaskAction::Cancel {
                                    id: id(),
                                    target: title(),
                                })
                            },
                        )
                    })),
            ),
    )
}

/// 渲染「消息列表」：站内通知、未读标记与安全确认。
fn render_messages(st: MessageBoxState) -> View {
    if !crate::hub_ui::permitted("bots.read") {
        return error_state(nsh_core::t!("task_ui.messages_denied"));
    }
    let st_err = st;
    let st_list = st;

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            action_group()
                .child(status_badge(
                    move || nsh_core::t!("task_ui.messages_unread", count = st.unread.get()),
                    move || {
                        if st.unread.get() > 0 {
                            Tone::Warning
                        } else {
                            Tone::Muted
                        }
                    },
                ))
                .child(button_secondary_state(
                    nsh_core::t!("task_ui.messages_read_all"),
                    move || st.loading.get() || st.unread.get() == 0,
                    move || st.mark_all(),
                ))
                .child(button_secondary_state(
                    nsh_core::t!("task_ui.messages_open_inbox"),
                    || false,
                    || crate::navigate("events"),
                )),
        )
        .child(when(
            move || st_err.error.get().is_some(),
            move || {
                let sig = st_err.error;
                inline_alert(move || sig.get().unwrap_or_default(), || Tone::Danger)
            },
        ))
        .child(when(
            move || st.loading.get() && st.items.with(Vec::is_empty),
            move || loading_state(nsh_core::t!("core6_events_loading")),
        ))
        .child(when(
            move || {
                st.items.with(Vec::is_empty)
                    && !st.loading.get()
                    && st.loaded.get()
                    && st.error.with(Option::is_none)
            },
            move || {
                empty_state(
                    nsh_core::t!("task_ui.messages_empty"),
                    Some(nsh_core::t!("task_ui.messages_empty_desc")),
                    Some(
                        button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            move || st.loading.get(),
                            move || st.refresh(),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(when(
            move || !st_list.items.with(Vec::is_empty),
            move || {
                list(
                    move || st_list.items.with(Vec::len),
                    move |at| render_message_item(st_list, at.index()),
                )
                .key_at(move |index| {
                    st_list.items.with(|items| {
                        items
                            .get(index)
                            .map_or_else(String::new, |item| item.id.to_string())
                    })
                })
                .estimated_item_size(px(96.0))
                .label(nsh_core::t!("task_ui.tab_messages"))
                .w_full()
                .min_w(px(0.0))
                .h(px(340.0))
            },
        ))
}

fn render_message_item(st: MessageBoxState, index: usize) -> View {
    let items = st.items;
    let id = move || items.with(|list| list.get(index).map(|m| m.id).unwrap_or_default());
    let unread = move || items.with(|list| list.get(index).is_some_and(|m| !m.read));
    let title = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |m| m.title.clone())
        })
    };
    let detail = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |m| m.detail.clone())
        })
    };
    let kind =
        move || items.with(|list| list.get(index).map_or_else(String::new, |m| m.kind.clone()));
    let level_tone = move || {
        items.with(|list| match list.get(index).map(|m| m.level.as_str()) {
            Some("error") => Tone::Danger,
            Some("warning") => Tone::Warning,
            Some("info") => Tone::Info,
            _ => Tone::Muted,
        })
    };
    let stamp_label = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |m| crate::hub_ui::stamp(m.created_at))
        })
    };

    card().mb(px(8.0)).p(px(12.0)).child(
        view()
            .flex_col()
            .gap(px(6.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        text(title)
                            .min_w(px(0.0))
                            .max_w_full()
                            .truncate()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().foreground),
                    )
                    .child(
                        action_group()
                            .child(when(unread, || {
                                status_badge(t!("core6_events_unread"), || Tone::Warning)
                            }))
                            .child(
                                text(stamp_label)
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    ),
            )
            .child(
                action_group()
                    .child(when(
                        move || !kind().is_empty(),
                        move || status_badge(kind, || Tone::Info),
                    ))
                    .child(status_badge(t!("syslog.message"), level_tone))
                    .child(when(unread, move || {
                        button_secondary_state(
                            nsh_core::t!("task_ui.messages_mark_read"),
                            move || st.loading.get(),
                            move || st.mark_read(id()),
                        )
                    })),
            )
            .child(when(
                move || !detail().is_empty(),
                move || with_text_tooltip(crate::ui_layout::td_muted(detail), detail),
            )),
    )
}

/// 渲染「执行日志」：任务快照 + journald 关联日志，随任务轮询实时刷新。
fn render_task_logs(st: TaskCenterState) -> View {
    let selected_sig = st.selected_task_id;
    let st_logs = st.logs;
    let st_task = st;

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(when(
            move || selected_sig.get().is_empty(),
            move || {
                empty_state(
                    nsh_core::t!("task_ui.log_select_task"),
                    Some(nsh_core::t!("task_ui.log_select_task_desc")),
                    None,
                )
            },
        ))
        .child(when(
            move || !selected_sig.get().is_empty(),
            move || {
                dynamic(move || {
                    let selected = selected_sig.get();
                    let snapshot = st_task.items.with(|items| {
                        items
                            .iter()
                            .find(|item| item.id == selected)
                            .cloned()
                            .unwrap_or_default()
                    });
                    let selected_title = if snapshot.title.is_empty() {
                        selected.clone()
                    } else {
                        snapshot.title.clone()
                    };
                    let log_entries =
                        build_log_entries(&snapshot, &st_logs.lines.with(|l| l.clone()));
                    let status_tone = status_meta(&snapshot.status).1;

                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            action_group()
                                .child(status_badge(selected_title, move || status_tone))
                                .child(status_badge(t!("task_ui.log_live"), || Tone::Success))
                                .child(button_secondary_state(
                                    nsh_core::t!("task_ui.log_refresh"),
                                    move || st_logs.loading.get(),
                                    {
                                        let sel = selected.clone();
                                        move || st_logs.fetch(sel.clone())
                                    },
                                ))
                                .child(copy_button(nsh_core::t!("task_ui.log_copy"), move || {
                                    st_logs.lines.with(|lines| {
                                        lines
                                            .iter()
                                            .map(|line| line.message.as_str())
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                            .into()
                                    })
                                })),
                        )
                        .child(inline_alert(t!("task_ui.log_journal"), || Tone::Info))
                        .child(when(
                            move || st_logs.error.get().is_some(),
                            move || {
                                let sig = st_logs.error;
                                error_state(move || sig.get().unwrap_or_default())
                            },
                        ))
                        .child({
                            let entries = log_entries.clone();
                            when(
                                move || st_logs.loading.get() && entries.is_empty(),
                                move || loading_state(nsh_core::t!("core3_task_loading")),
                            )
                        })
                        .child({
                            let entries = log_entries.clone();
                            let sel = selected.clone();
                            let sel_btn = sel.clone();
                            when(
                                move || entries.is_empty() && st_logs.error.with(Option::is_none),
                                move || {
                                    empty_state(
                                        nsh_core::t!("task_ui.log_empty"),
                                        Some(nsh_core::t!("task_ui.log_empty_desc")),
                                        Some(
                                            button_secondary_state(
                                                nsh_core::t!("task_ui.log_refresh"),
                                                move || st_logs.loading.get(),
                                                {
                                                    let s = sel_btn.clone();
                                                    move || st_logs.fetch(s.clone())
                                                },
                                            )
                                            .into_element(),
                                        ),
                                    )
                                },
                            )
                        })
                        .child({
                            let entries_cond = log_entries.clone();
                            let entries_body = log_entries.clone();
                            when(
                                move || !entries_cond.is_empty(),
                                move || {
                                    let lines = entries_body.clone();
                                    view()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex_col()
                                        .gap(px(4.0))
                                        .children(lines.into_iter().map(|entry| {
                                            view()
                                                .w_full()
                                                .flex_row()
                                                .items_start()
                                                .gap(px(8.0))
                                                .px(px(8.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .bg(move || theme().muted.opacity(0.35))
                                                .child(
                                                    text(entry.time)
                                                        .flex_none()
                                                        .text_size(px(10.5))
                                                        .text_color(move || {
                                                            theme().muted_foreground
                                                        }),
                                                )
                                                .child(
                                                    status_badge(entry.source, move || entry.tone)
                                                        .flex_none(),
                                                )
                                                .child(
                                                    with_text_tooltip(
                                                        text(entry.message.clone())
                                                            .min_w(px(0.0))
                                                            .max_w_full()
                                                            .text_size(px(11.5))
                                                            .text_color(move || theme().foreground),
                                                        entry.message,
                                                    )
                                                    .flex_1(),
                                                )
                                        }))
                                },
                            )
                        })
                })
            },
        ))
}

/// 组合任务实时快照与 journald 日志：最新在前，随轮询自动更新。
fn build_log_entries(task: &TaskItem, lines: &[SyslogLine]) -> Vec<LogEntry> {
    let mut entries = Vec::with_capacity(lines.len() + 3);
    let status_tone = status_meta(&task.status).1;
    let snapshot_time = if task.started_at_ms > 0 {
        crate::pages::format_datetime_utc8(task.started_at_ms)
    } else {
        nsh_core::t!("common.unknown")
    };
    for line in lines.iter().rev() {
        let tone = match line.level.as_str() {
            "err" | "error" => Tone::Danger,
            "warning" | "warn" => Tone::Warning,
            _ => Tone::Info,
        };
        let source = if line.unit.is_empty() {
            nsh_core::t!("task_ui.log_journal")
        } else {
            line.unit.clone()
        };
        entries.push(LogEntry {
            time: line
                .time
                .as_ref()
                .map(LogTime::label)
                .unwrap_or_else(|| nsh_core::t!("common.unknown")),
            tone,
            source,
            message: line.message.clone(),
        });
    }
    if !task.detail.is_empty() {
        entries.push(LogEntry {
            time: snapshot_time.clone(),
            tone: status_tone,
            source: nsh_core::t!("task_ui.log_snapshot"),
            message: task.detail.clone(),
        });
    }
    entries.push(LogEntry {
        time: snapshot_time.clone(),
        tone: status_tone,
        source: nsh_core::t!("task_ui.log_snapshot"),
        message: format!(
            "{} · {} · {}",
            t!(status_meta(&task.status).0),
            task.progress
                .map(|pct| nsh_core::t!("task_ui.progress", pct = pct))
                .unwrap_or_else(|| nsh_core::t!("task_ui.status_running")),
            fmt_elapsed(effective_elapsed_ms(task))
        ),
    });
    entries
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fmt_elapsed() {
        assert_eq!(fmt_elapsed(0), "0s");
        assert_eq!(fmt_elapsed(999), "0s");
        assert_eq!(fmt_elapsed(45_200), "45s");
        assert_eq!(fmt_elapsed(60_000), "1m 0s");
        assert_eq!(fmt_elapsed(125_000), "2m 5s");
        assert_eq!(fmt_elapsed(3_661_000), "61m 1s");
    }

    #[test]
    fn test_status_meta() {
        let (lbl_r, tone_r) = status_meta("running");
        assert_eq!(lbl_r, "task_ui.status_running");
        assert_eq!(tone_r, Tone::Success);

        let (lbl_d, tone_d) = status_meta("done");
        assert_eq!(lbl_d, "task_ui.status_done");
        assert!(tone_d == Tone::Success);

        let (lbl_f, tone_f) = status_meta("failed");
        assert_eq!(lbl_f, "task_ui.status_failed");
        assert!(tone_f == Tone::Danger);

        let (lbl_c, tone_c) = status_meta("cancelled");
        assert_eq!(lbl_c, "task_ui.status_cancelled");
        assert!(tone_c == Tone::Muted);

        let (lbl_u, tone_u) = status_meta("unknown_val");
        assert_eq!(lbl_u, "servers_ui.status_unknown");
        assert!(tone_u == Tone::Muted);
    }

    #[test]
    fn test_task_kind_icons_cover_backend_kinds() {
        for kind in [
            "backup",
            "file_upload",
            "file_archive",
            "file_extract",
            "disk_scan",
            "docker_pull",
            "app_action",
            "app_system",
            "app_docker",
            "app_plugin",
        ] {
            assert_ne!(
                task_kind_icon(kind),
                Icon::Refresh,
                "kind {kind} has no icon"
            );
        }
        assert_eq!(task_kind_icon("backup"), Icon::FileArchive);
        assert_eq!(task_kind_icon("docker_pull"), Icon::Docker);
        assert_eq!(task_kind_icon("disk_scan"), Icon::HardDrive);
    }

    #[test]
    fn test_has_finished_tasks() {
        let items_all_running = vec![TaskItem {
            id: "1".into(),
            status: "running".into(),
            ..Default::default()
        }];
        assert!(!has_finished_tasks(&items_all_running));

        let items_mixed = vec![
            TaskItem {
                id: "1".into(),
                status: "running".into(),
                ..Default::default()
            },
            TaskItem {
                id: "2".into(),
                status: "done".into(),
                ..Default::default()
            },
        ];
        assert!(has_finished_tasks(&items_mixed));
    }

    #[test]
    fn test_effective_elapsed_ms() {
        let item1 = TaskItem {
            elapsed_ms: 12000,
            started_at_ms: 1000,
            finished_at_ms: Some(15000),
            ..Default::default()
        };
        assert_eq!(effective_elapsed_ms(&item1), 12000);

        let item2 = TaskItem {
            elapsed_ms: 0,
            started_at_ms: 1000,
            finished_at_ms: Some(6000),
            ..Default::default()
        };
        assert_eq!(effective_elapsed_ms(&item2), 5000);
    }

    #[test]
    fn test_task_center_state_init() {
        crate::with_page_owner(|| {
            let state = TaskCenterState::new();
            assert!(!state.open.get());
            assert_eq!(state.running_count.get(), 0);
            assert_eq!(state.total_count.get(), 0);
            assert!(state.items.get().is_empty());
            assert_eq!(state.active_tab.get(), BoxTab::Tasks);
            state.stop();
            assert!(!state.alive.get());
        });
    }

    #[test]
    fn test_stalled_detection() {
        let running = TaskItem {
            id: "job-1".into(),
            status: "running".into(),
            progress: Some(40),
            ..Default::default()
        };
        assert!(!is_stalled(&running, Some(40), 1_000_000, 1_000_000));
        assert!(!is_stalled(&running, Some(30), 1_000_000, 1_200_000));
        assert!(is_stalled(&running, Some(40), 1_000_000, 1_120_000));

        let mut progress_at = BTreeMap::new();
        let mut last_progress = BTreeMap::new();
        progress_at.insert("job-1".into(), 1_000_000);
        last_progress.insert("job-1".into(), Some(40));
        assert_eq!(
            stalled_task_ids(&[running.clone()], &progress_at, &last_progress, 1_130_000),
            vec!["job-1"]
        );
        assert!(
            stalled_task_ids(
                &[TaskItem {
                    status: "done".into(),
                    ..running
                }],
                &progress_at,
                &last_progress,
                1_130_000
            )
            .is_empty()
        );
    }

    #[test]
    fn test_task_log_url_and_message_unread() {
        assert_eq!(
            task_log_url("job 1&x"),
            "/api/v1/syslogs/query?source=journald&level=all&keyword=job%201%26x&lines=200"
        );
        let messages = vec![
            BoxMessage {
                id: 1,
                read: false,
                ..Default::default()
            },
            BoxMessage {
                id: 2,
                read: true,
                ..Default::default()
            },
        ];
        assert_eq!(message_unread_count(&messages), 1);
    }

    #[test]
    fn test_build_log_entries_puts_latest_first() {
        crate::with_page_owner(|| {
            let task = TaskItem {
                id: "job-1".into(),
                status: "running".into(),
                progress: Some(50),
                detail: "正在同步文件".into(),
                started_at_ms: 1_700_000_000_000,
                ..Default::default()
            };
            let lines = vec![
                SyslogLine {
                    time: Some(LogTime::Unix(1_700_000_001)),
                    level: "info".into(),
                    unit: "zaook.service".into(),
                    message: "旧日志".into(),
                },
                SyslogLine {
                    time: Some(LogTime::Text("Dec 29 08:00:02".into())),
                    level: "err".into(),
                    unit: String::new(),
                    message: "新日志".into(),
                },
            ];
            let entries = build_log_entries(&task, &lines);
            assert_eq!(entries.len(), 4);
            assert_eq!(entries[0].tone, Tone::Danger);
            assert_eq!(entries[0].message, "新日志");
            assert_eq!(entries[1].message, "旧日志");
            assert_eq!(entries[2].message, "正在同步文件");
            assert!(entries[3].message.contains("50") || entries[3].message.contains("progress"));
        });
    }
}
