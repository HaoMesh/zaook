//! 多 Agent 协作工作台页面（`Page::Agents`）：房间、合并队列、代码仓库、供应商与模型、
//! Agent 设置五个子页；房间内提供消息流与 @mention/# 输入、成员座位、文件所有权与共享记忆、
//! 审批与合并队列、交接预览与新建弹窗。

mod markdown;

pub(crate) use self::markdown::chat_markdown;

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use nsh_base::{SelectItem, alert_dialog, button, switch, tab, tabs, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use crate::hub_ui::{copyable_value, danger_confirmation, working_label};
use crate::monitor::fmt_bytes;
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
    button_secondary_state, card, choice_field, field_group, inline_alert, kv_row, modal_frame,
    status_badge, text_field,
};
use crate::ui_layout::{
    SECTION_GAP, empty_state, form_cell, form_grid, loading_state, page_shell, td_muted, toolbar,
};

const API: &str = "/api/v1/agents";
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const MESSAGE_PAGE_SIZE: i64 = 100;
const MAX_RENDER_CHARS: usize = 8000;

// ---------------------------------------------------------------------------
// 后端 DTO
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct AdapterProbe {
    id: String,
    available: bool,
    version: String,
    models: Vec<String>,
    binary: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct StatusData {
    enabled: bool,
    adapters: Vec<AdapterProbe>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Repo {
    id: i64,
    name: String,
    root: String,
    default_branch: String,
    worktree_root: String,
    gate_command: String,
    created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Room {
    id: i64,
    repo_id: i64,
    name: String,
    branch: String,
    base_branch: String,
    worktree_path: String,
    mode: String,
    auto_merge: bool,
    status: String,
    created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Member {
    id: i64,
    room_id: i64,
    display_name: String,
    harness: String,
    model: String,
    role_prompt: String,
    isolated_worktree: Option<String>,
    is_leader: bool,
    native_session_id: Option<String>,
    status: String,
    budget_tokens: i64,
    used_tokens: i64,
    created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct MessageRow {
    id: i64,
    room_id: i64,
    member_id: Option<i64>,
    role: String,
    content: String,
    mentions: Vec<i64>,
    parent_message_id: Option<i64>,
    parent_task_id: Option<String>,
    silent: bool,
    created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct MemoryRow {
    id: i64,
    room_id: i64,
    kind: String,
    content: String,
    created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct LockRow {
    id: i64,
    room_id: i64,
    member_id: i64,
    path_glob: String,
    created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct MergeRow {
    id: i64,
    room_id: i64,
    repo_id: i64,
    branch: String,
    status: String,
    gate_output: String,
    error: String,
    created_at: i64,
    finished_at: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct RoomDetailData {
    room: Room,
    repo: Repo,
    members: Vec<Member>,
    locks: Vec<LockRow>,
    memory: Vec<MemoryRow>,
    merge_jobs: Vec<MergeRow>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct RepoListData {
    items: Vec<Repo>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct RoomListData {
    items: Vec<Room>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct MessageListData {
    items: Vec<MessageRow>,
    total: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct MergeListData {
    items: Vec<MergeRow>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct HandoffData {
    context: String,
    bytes: usize,
    limit: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum ModalKind {
    NewRepo,
    NewRoom,
    AddMember,
    Handoff,
    Review(i64),
}

#[derive(Clone, Copy, PartialEq)]
enum RoomAction {
    DeleteRoom(i64),
    RemoveMember(i64, i64),
    ReleaseLock(i64, i64),
    Interrupt(i64, i64),
}

/// 工作台子页：由外层导航选择后传入 [`agents_subpage`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentSubpage {
    Rooms,
    Merges,
    Repos,
    Providers,
    Settings,
}

// ---------------------------------------------------------------------------
// 格式化辅助
// ---------------------------------------------------------------------------

fn fmt_time(ts: i64) -> String {
    if ts <= 0 {
        return "--:--".to_string();
    }
    crate::pages::format_datetime_utc8((ts as u64).saturating_mul(1000))
}

fn truncate_display(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}…")
}

fn room_status_label(status: &str) -> String {
    match status {
        "active" => t!("platform6_agents_room_status_label_active"),
        "paused" => t!("platform6_agents_room_status_label_paused"),
        "merging" => t!("platform6_agents_room_status_label_merging"),
        _ => t!("platform6_unknown"),
    }
}

fn room_tone(status: &str) -> Tone {
    match status {
        "active" => Tone::Success,
        "paused" => Tone::Warning,
        "merging" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn member_status_label(status: &str) -> String {
    match status {
        "idle" => t!("platform6_agents_member_status_label_idle"),
        "running" => t!("platform6_status_running"),
        "error" => t!("platform6_agents_member_status_label_error"),
        "disabled" => t!("intercept.disabled"),
        _ => t!("platform6_unknown"),
    }
}

fn member_tone(status: &str) -> Tone {
    match status {
        "running" => Tone::Success,
        "error" | "disabled" => Tone::Danger,
        "idle" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn merge_status_label(status: &str) -> String {
    match status {
        "awaiting_approval" => t!("platform6_agents_merge_status_label_awaiting_approval"),
        "gating" => t!("platform6_agents_merge_status_label_gating"),
        "merging" => t!("platform6_agents_room_status_label_merging"),
        "merged" => t!("platform6_agents_merge_status_label_merged"),
        "failed" => t!("platform6_agents_merge_status_label_failed"),
        "rolled_back" => t!("platform6_agents_merge_status_label_rolled_back"),
        "rejected" => t!("platform6_agents_merge_status_label_rejected"),
        other => other.to_owned(),
    }
}

fn merge_tone(status: &str) -> Tone {
    match status {
        "merged" => Tone::Success,
        "failed" | "rolled_back" => Tone::Danger,
        "merging" => Tone::Info,
        "gating" => Tone::Info,
        "awaiting_approval" => Tone::Warning,
        "rejected" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn role_tone(role: &str) -> Tone {
    match role {
        "user" => Tone::Info,
        "agent" => Tone::Success,
        "approval" | "merge" => Tone::Warning,
        _ => Tone::Muted,
    }
}

fn room_title(room: &Room) -> String {
    format!("{} · {}", room.name, room.branch)
}

/// 一个原生页签：选中态、键盘行为与读屏语义由 `tab()` / `tabs()` 提供。
fn filter_tab(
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

/// 原生开关：布尔设置由 `switch()` 承担语义，外观只用主题色。
fn switch_field(
    label: impl Into<SharedString>,
    checked: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(bool) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    switch()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .checked(checked)
        .disabled(disabled)
        .accessibility_label(label.clone())
        .track_class("w-10 h-6 rounded-full bg-input checked:bg-primary transition-colors")
        .thumb_class(
            "w-5 h-5 rounded-full bg-background checked:translate-x-4 transition-transform",
        )
        .on_change(move |on: &bool| on_change(*on))
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

/// Map backend validation errors to readable Chinese; keep localized messages as-is.
fn humanize_agent_error(message: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return nsh_core::t!("agents_ui.error_generic").to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let key = if lower.contains("room not found") {
        "agents_ui.err_room_not_found"
    } else if lower.contains("repo not found") {
        "agents_ui.err_repo_not_found"
    } else if lower.contains("member not found") {
        "agents_ui.err_member_not_found"
    } else if lower.contains("job not found") {
        "agents_ui.err_job_not_found"
    } else if lower.contains("invalid repo name") {
        "agents_ui.err_invalid_repo_name"
    } else if lower.contains("invalid display_name") {
        "agents_ui.err_invalid_display_name"
    } else if lower.contains("unsupported harness") {
        "agents_ui.err_unsupported_harness"
    } else if lower.contains("binary is not available") {
        "agents_ui.err_harness_unavailable"
    } else if lower.contains("invalid path_glob") {
        "agents_ui.err_invalid_path_glob"
    } else if lower.contains("member does not belong to room") {
        "agents_ui.err_member_not_in_room"
    } else if lower.contains("message content must be") {
        "agents_ui.err_message_length"
    } else if lower.contains("memory content must be") {
        "agents_ui.err_memory_length"
    } else if lower.contains("cannot delete room while a merge is in progress") {
        "agents_ui.err_delete_during_merge"
    } else if lower.contains("multi-agent workbench is disabled")
        || lower.contains("agents_disabled")
    {
        "agents_ui.err_workbench_disabled"
    } else if lower.contains("job status is") {
        "agents_ui.err_job_status"
    } else if lower.contains("forbidden") {
        "agents_ui.err_forbidden"
    } else {
        return trimmed.to_string();
    };
    nsh_core::t!(key).to_string()
}

fn prepend_older_messages(existing: Vec<MessageRow>, older: Vec<MessageRow>) -> Vec<MessageRow> {
    let mut seen: HashSet<i64> = existing.iter().map(|m| m.id).collect();
    let mut merged: Vec<MessageRow> = older.into_iter().filter(|m| seen.insert(m.id)).collect();
    merged.extend(existing);
    merged.sort_by_key(|m| m.id);
    merged
}

fn is_agent_message(role: &str) -> bool {
    role == "agent"
}

fn message_markdown(row: &MessageRow) -> Option<SharedString> {
    is_agent_message(&row.role)
        .then(|| SharedString::from(truncate_display(&row.content, MAX_RENDER_CHARS)))
}

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct AgentsState {
    sub: AgentSubpage,
    enabled: Signal<bool>,
    adapters: Signal<Vec<AdapterProbe>>,
    repos: Signal<Vec<Repo>>,
    rooms: Signal<Vec<Room>>,
    selected_room: Signal<Option<i64>>,
    detail: Signal<Option<RoomDetailData>>,
    messages: Signal<Vec<MessageRow>>,
    message_total: Signal<i64>,
    merge_jobs: Signal<Vec<MergeRow>>,
    merge_target: Signal<String>,
    merge_filter: Signal<Option<i64>>,
    input: Signal<String>,
    error: Signal<Option<String>>,
    toast: Signal<Option<String>>,
    busy: Signal<bool>,
    loading: Signal<bool>,
    alive: Signal<bool>,
    modal: Signal<Option<ModalKind>>,
    confirm: Signal<Option<DialogCloser>>,
    confirm_seq: Signal<u64>,
    // 新建仓库表单
    repo_name: Signal<String>,
    repo_root: Signal<String>,
    repo_worktree_root: Signal<String>,
    repo_gate: Signal<String>,
    // 新建 Room 表单
    room_name: Signal<String>,
    room_branch: Signal<String>,
    room_base: Signal<String>,
    room_repo: Signal<String>,
    room_mode: Signal<String>,
    room_auto_merge: Signal<bool>,
    // 添加成员表单
    member_name: Signal<String>,
    member_harness: Signal<String>,
    member_model: Signal<String>,
    member_role: Signal<String>,
    member_isolated: Signal<bool>,
    member_leader: Signal<bool>,
    member_budget: Signal<String>,
    // 锁与记忆表单
    lock_member: Signal<String>,
    lock_glob: Signal<String>,
    memory_kind: Signal<String>,
    memory_content: Signal<String>,
    // 交接预览
    handoff_text: Signal<String>,
    handoff_meta: Signal<String>,
    review_reason: Signal<String>,
}

impl AgentsState {
    fn new(sub: AgentSubpage) -> Self {
        Self {
            sub,
            enabled: signal(false),
            adapters: signal(Vec::new()),
            repos: signal(Vec::new()),
            rooms: signal(Vec::new()),
            selected_room: signal(None),
            detail: signal(None),
            messages: signal(Vec::new()),
            message_total: signal(0),
            merge_jobs: signal(Vec::new()),
            merge_target: signal(String::new()),
            merge_filter: signal(None),
            input: signal(String::new()),
            error: signal(None),
            toast: signal(None),
            busy: signal(false),
            loading: signal(true),
            alive: signal(true),
            modal: signal(None),
            confirm: signal_with(None, SignalEquals::Never),
            confirm_seq: signal(0),
            repo_name: signal(String::new()),
            repo_root: signal(String::new()),
            repo_worktree_root: signal(String::new()),
            repo_gate: signal("bash scripts/check.sh".to_string()),
            room_name: signal(String::new()),
            room_branch: signal(String::new()),
            room_base: signal("main".to_string()),
            room_repo: signal(String::new()),
            room_mode: signal("p2p".to_string()),
            room_auto_merge: signal(true),
            member_name: signal(String::new()),
            member_harness: signal(String::new()),
            member_model: signal(String::new()),
            member_role: signal(String::new()),
            member_isolated: signal(false),
            member_leader: signal(false),
            member_budget: signal("0".to_string()),
            lock_member: signal(String::new()),
            lock_glob: signal(String::new()),
            memory_kind: signal("note".to_string()),
            memory_content: signal(String::new()),
            handoff_text: signal(String::new()),
            handoff_meta: signal(String::new()),
            review_reason: signal(String::new()),
        }
    }

    fn stop(self) {
        self.alive.set(false);
        self.drop_confirm();
    }

    /// 收起当前原生确认框：迟到答复因代际号不匹配而失效。
    fn drop_confirm(self) {
        if let Some(closer) = self.confirm.get_untracked() {
            self.confirm.set(None);
            self.confirm_seq.set(self.confirm_seq.get_untracked() + 1);
            closer.close();
        }
    }

    fn set_error(self, message: impl Into<String>) {
        self.error.set(Some(humanize_agent_error(&message.into())));
    }

    fn clear_feedback(self) {
        self.error.set(None);
        self.toast.set(None);
    }

    fn begin_action(self) -> bool {
        if self.busy.get_untracked() {
            return false;
        }
        self.busy.set(true);
        self.clear_feedback();
        true
    }

    /// 危险操作的原生确认：只有明确点下危险动作才请求，取消与关闭不产生写入。
    fn open_confirmation(self, action: RoomAction) {
        if self.busy.get_untracked() {
            return;
        }
        self.clear_feedback();
        self.drop_confirm();
        let (title, scope) = self.room_action_text(action);
        let shown = alert_dialog()
            .title(title.clone())
            .description(scope)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("confirm", title)
            .close_on_escape(true)
            .show();
        let Some(closer) = shown.closer() else {
            return;
        };
        let seq = self.confirm_seq.get_untracked() + 1;
        self.confirm_seq.set(seq);
        self.confirm.set(Some(closer));
        spawn(async move {
            let reply = shown.await;
            if self.confirm_seq.get_untracked() != seq {
                return;
            }
            self.confirm.set(None);
            if reply.is_ok_and(|answer| answer.action.as_deref() == Some("confirm")) {
                self.confirm_room_action(action);
            }
        });
    }

    /// 关闭工作台同样是危险操作，走原生确认框。
    fn open_disable_workbench(self) {
        if self.busy.get_untracked() {
            return;
        }
        self.clear_feedback();
        self.drop_confirm();
        let title = t!("platform6_agents_disable_workbench");
        let shown = alert_dialog()
            .title(title.clone())
            .description(t!("platform6_agents_disable_workbench_scope"))
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("disable", title)
            .close_on_escape(true)
            .show();
        let Some(closer) = shown.closer() else {
            return;
        };
        let seq = self.confirm_seq.get_untracked() + 1;
        self.confirm_seq.set(seq);
        self.confirm.set(Some(closer));
        spawn(async move {
            let reply = shown.await;
            if self.confirm_seq.get_untracked() != seq {
                return;
            }
            self.confirm.set(None);
            if reply.is_ok_and(|answer| answer.action.as_deref() == Some("disable")) {
                self.toggle_enabled(false);
            }
        });
    }

    /// 确认框标题与影响范围：取自当前房间详情，找不到时退化为编号。
    fn room_action_text(self, action: RoomAction) -> (String, String) {
        self.detail.with_untracked(|detail| match action {
            RoomAction::DeleteRoom(id) => {
                let room = detail
                    .as_ref()
                    .filter(|detail| detail.room.id == id)
                    .map_or_else(|| format!("#{id}"), |detail| room_title(&detail.room));
                (
                    t!("agents_ui.delete_room"),
                    t!("platform5_agent_delete_room_scope", room = room),
                )
            }
            RoomAction::RemoveMember(room, member) | RoomAction::Interrupt(room, member) => {
                let name = detail
                    .as_ref()
                    .filter(|detail| detail.room.id == room)
                    .and_then(|detail| detail.members.iter().find(|item| item.id == member))
                    .map_or_else(|| format!("#{member}"), |item| item.display_name.clone());
                if matches!(action, RoomAction::Interrupt(..)) {
                    (
                        t!("agents_ui.interrupt"),
                        t!("platform5_agent_interrupt_scope", member = name),
                    )
                } else {
                    (
                        t!("agents_ui.remove_member"),
                        t!("platform5_agent_remove_member_scope", member = name),
                    )
                }
            }
            RoomAction::ReleaseLock(room, lock) => {
                let path = detail
                    .as_ref()
                    .filter(|detail| detail.room.id == room)
                    .and_then(|detail| detail.locks.iter().find(|item| item.id == lock))
                    .map_or_else(|| format!("#{lock}"), |item| item.path_glob.clone());
                (
                    t!("platform5_agent_release_lock"),
                    t!("platform5_agent_release_lock_scope", path = path),
                )
            }
        })
    }

    fn refresh_all(self) {
        let st = self;
        st.loading.set(true);
        st.error.set(None);
        spawn(async move {
            st.load_status_inner().await;
            if st.enabled.get_untracked() {
                st.load_subpage_data().await;
            }
            st.loading.set(false);
        });
    }

    async fn load_status_inner(self) {
        match crate::api_get_authed::<StatusData>(&format!("{API}/status")).await {
            Ok(status) => {
                self.enabled.set(status.enabled);
                let selected = self.member_harness.get_untracked();
                if !status
                    .adapters
                    .iter()
                    .any(|a| a.available && a.id == selected)
                {
                    self.member_harness.set(
                        status
                            .adapters
                            .iter()
                            .find(|a| a.available)
                            .map(|a| a.id.clone())
                            .unwrap_or_default(),
                    );
                    self.member_model.set(String::new());
                }
                self.adapters.set(status.adapters);
            }
            Err(err) => self.set_error(format!("status: {err}")),
        }
    }

    async fn load_subpage_data(self) {
        match self.sub {
            AgentSubpage::Rooms => {
                self.load_lists_inner().await;
                self.load_room_inner().await;
            }
            AgentSubpage::Merges => {
                self.load_rooms_inner().await;
                self.load_merge_jobs_inner().await;
            }
            AgentSubpage::Repos => self.load_repos_inner().await,
            AgentSubpage::Providers | AgentSubpage::Settings => {}
        }
    }

    async fn load_repos_inner(self) {
        if let Ok(data) = crate::api_get_authed::<RepoListData>(&format!("{API}/repos")).await {
            if self.room_repo.get_untracked().is_empty()
                && let Some(first) = data.items.first()
            {
                self.room_repo.set(first.id.to_string());
            }
            self.repos.set(data.items);
        }
    }

    async fn load_rooms_inner(self) {
        if let Ok(data) = crate::api_get_authed::<RoomListData>(&format!("{API}/rooms")).await {
            let selected = self.selected_room.get_untracked();
            let needs_select =
                selected.is_none() || !data.items.iter().any(|r| Some(r.id) == selected);
            let target = self.merge_target.get_untracked();
            let needs_target =
                target.is_empty() || !data.items.iter().any(|r| r.id.to_string() == target);
            if let Some(filter) = self.merge_filter.get_untracked()
                && !data.items.iter().any(|r| r.id == filter)
            {
                self.merge_filter.set(None);
            }
            self.rooms.set(data.items);
            if needs_select && let Some(first) = self.rooms.get_untracked().first() {
                self.selected_room.set(Some(first.id));
            }
            if needs_target && let Some(first) = self.rooms.get_untracked().first() {
                self.merge_target.set(first.id.to_string());
            }
        }
    }

    async fn load_lists_inner(self) {
        self.load_repos_inner().await;
        self.load_rooms_inner().await;
    }

    async fn load_merge_jobs_inner(self) {
        let mut jobs = Vec::new();
        for room in self.rooms.get_untracked() {
            if let Ok(data) =
                crate::api_get_authed::<MergeListData>(&format!("{API}/rooms/{}/merge", room.id))
                    .await
            {
                jobs.extend(data.items);
            }
        }
        jobs.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        self.merge_jobs.set(jobs);
    }

    async fn load_room_inner(self) {
        let Some(room_id) = self.selected_room.get_untracked() else {
            return;
        };
        if let Ok(detail) =
            crate::api_get_authed::<RoomDetailData>(&format!("{API}/rooms/{room_id}")).await
        {
            if self.selected_room.get_untracked() != Some(room_id) {
                return;
            }
            // 切换房间或成员变动时保持锁表单的成员选择有效。
            let current = self.lock_member.get_untracked();
            if !detail.members.iter().any(|m| m.id.to_string() == current) {
                self.lock_member.set(
                    detail
                        .members
                        .first()
                        .map(|m| m.id.to_string())
                        .unwrap_or_default(),
                );
            }
            self.detail.set(Some(detail));
        }
        let path = format!("{API}/rooms/{room_id}/messages?limit={MESSAGE_PAGE_SIZE}");
        if let Ok(data) = crate::api_get_authed::<MessageListData>(&path).await
            && self.selected_room.get_untracked() == Some(room_id)
        {
            self.messages.set(data.items);
            self.message_total.set(data.total);
        }
    }

    fn poll(self) {
        let st = self;
        if !st.alive.get_untracked()
            || !st.enabled.get_untracked()
            || st.loading.get_untracked()
            || st.busy.get_untracked()
        {
            return;
        }
        // Discovery starts real CLI processes: run it on entry and explicit refresh, not each tick.
        st.loading.set(true);
        spawn(async move {
            st.load_subpage_data().await;
            st.loading.set(false);
        });
    }

    fn toggle_enabled(self, on: bool) {
        let st = self;
        if !st.begin_action() {
            return;
        }
        spawn(async move {
            let res = crate::api_post_authed::<StatusData>(
                &format!("{API}/enabled"),
                &json!({"enabled": on}),
            )
            .await;
            st.busy.set(false);
            match res {
                Ok(status) => {
                    st.enabled.set(status.enabled);
                    st.modal.set(None);
                    st.toast.set(Some(if status.enabled {
                        nsh_core::t!("agents_ui.toast_enabled").to_string()
                    } else {
                        nsh_core::t!("agents_ui.toast_disabled").to_string()
                    }));
                    if status.enabled {
                        st.load_subpage_data().await;
                    }
                }
                Err(err) => st.set_error(err),
            }
            st.loading.set(false);
        });
    }

    fn select_room(self, room_id: i64) {
        let st = self;
        st.selected_room.set(Some(room_id));
        st.detail.set(None);
        st.messages.set(Vec::new());
        spawn(async move {
            st.load_room_inner().await;
        });
    }

    fn send_message(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        let content = st.input.get_untracked();
        if content.trim().is_empty() || st.busy.get_untracked() {
            return;
        }
        st.busy.set(true);
        st.clear_feedback();
        st.input.set(String::new());
        spawn(async move {
            let res = crate::api_post_authed::<MessageRow>(
                &format!("{API}/rooms/{room_id}/messages"),
                &json!({"content": content}),
            )
            .await;
            st.busy.set(false);
            match res {
                Ok(_) => {
                    st.toast.set(Some(t!("platform5_agent_message_sent")));
                    st.load_room_inner().await;
                }
                Err(err) => {
                    // 只在用户没有继续输入时恢复本次草稿，避免覆盖更新的内容。
                    if st.input.get_untracked().is_empty() {
                        st.input.set(content);
                    }
                    st.set_error(err);
                }
            }
        });
    }

    fn load_older_messages(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        let Some(before_id) = st.messages.get_untracked().first().map(|m| m.id) else {
            return;
        };
        if st.busy.get_untracked() {
            return;
        }
        st.busy.set(true);
        st.clear_feedback();
        let path = format!(
            "{API}/rooms/{room_id}/messages?limit={MESSAGE_PAGE_SIZE}&before_id={before_id}"
        );
        spawn(async move {
            let res = crate::api_get_authed::<MessageListData>(&path).await;
            st.busy.set(false);
            match res {
                Ok(data) => {
                    if st.selected_room.get_untracked() == Some(room_id) {
                        let merged =
                            prepend_older_messages(st.messages.get_untracked(), data.items);
                        st.messages.set(merged);
                        st.message_total.set(data.total);
                    }
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn enqueue_merge(self) {
        let Some(room_id) = self.selected_room.get_untracked() else {
            return;
        };
        self.enqueue_merge_room(room_id);
    }

    fn enqueue_merge_target(self) {
        let room_id: i64 = self.merge_target.get_untracked().parse().unwrap_or(0);
        if room_id == 0 {
            return;
        }
        self.enqueue_merge_room(room_id);
    }

    fn enqueue_merge_room(self, room_id: i64) {
        let st = self;
        st.busy.set(true);
        st.clear_feedback();
        spawn(async move {
            let res = crate::api_post_authed::<MergeRow>(
                &format!("{API}/rooms/{room_id}/merge"),
                &json!({}),
            )
            .await;
            st.busy.set(false);
            match res {
                Ok(job) => {
                    st.toast.set(Some(nsh_core::t!(
                        "agents_ui.toast_merge_queued",
                        id = job.id,
                        status = job.status
                    )));
                    st.after_merge_change().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn merge_action(self, job_id: i64, action: &'static str) {
        let st = self;
        let reason = st.review_reason.get_untracked();
        if st.busy.get_untracked() || (action == "reject" && reason.trim().is_empty()) {
            return;
        }
        st.busy.set(true);
        st.clear_feedback();
        spawn(async move {
            let path = format!("{API}/merge/{job_id}/{action}");
            let body = if action == "reject" {
                json!({"reason": reason.trim()})
            } else {
                json!({})
            };
            let result = crate::api_post_authed::<MergeRow>(&path, &body).await;
            st.busy.set(false);
            match result {
                Ok(job) => {
                    st.modal.set(None);
                    st.toast.set(Some(nsh_core::t!(
                        "agents_ui.toast_merge_action",
                        id = job.id,
                        status = job.status
                    )));
                    st.after_merge_change().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    async fn after_merge_change(self) {
        match self.sub {
            AgentSubpage::Rooms => self.load_room_inner().await,
            AgentSubpage::Merges => self.load_merge_jobs_inner().await,
            AgentSubpage::Repos | AgentSubpage::Providers | AgentSubpage::Settings => {}
        }
    }

    fn refresh_merge_job(self, job_id: i64) {
        let st = self;
        st.clear_feedback();
        spawn(async move {
            match crate::api_get_authed::<MergeRow>(&format!("{API}/merge/{job_id}")).await {
                Ok(job) => {
                    let id = job.id;
                    let status = job.status.clone();
                    let mut jobs = st.merge_jobs.get_untracked();
                    if let Some(slot) = jobs.iter_mut().find(|j| j.id == id) {
                        *slot = job;
                    } else {
                        jobs.push(job);
                    }
                    st.merge_jobs.set(jobs);
                    st.toast.set(Some(
                        nsh_core::t!("agents_ui.toast_merge_action", id = id, status = status)
                            .to_string(),
                    ));
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn update_room(self, fields: serde_json::Value) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        if !st.begin_action() {
            return;
        }
        spawn(async move {
            let result =
                crate::api_patch_authed::<Room>(&format!("{API}/rooms/{room_id}"), &fields).await;
            st.busy.set(false);
            match result {
                Ok(_) => {
                    st.toast.set(Some(t!("platform5_agent_room_updated")));
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn confirm_room_action(self, action: RoomAction) {
        let st = self;
        if !st.begin_action() {
            return;
        }
        spawn(async move {
            let (path, notice) = match action {
                RoomAction::DeleteRoom(id) => (
                    format!("{API}/rooms/{id}"),
                    t!("agents_ui.toast_room_deleted"),
                ),
                RoomAction::RemoveMember(room, member) => (
                    format!("{API}/rooms/{room}/members/{member}"),
                    t!("platform5_agent_member_removed"),
                ),
                RoomAction::ReleaseLock(room, lock) => (
                    format!("{API}/rooms/{room}/locks/{lock}"),
                    t!("platform5_agent_lock_released"),
                ),
                RoomAction::Interrupt(room, _) => (
                    format!("{API}/rooms/{room}/interrupt"),
                    t!("agents_ui.toast_interrupted"),
                ),
            };
            let result = if let RoomAction::Interrupt(_, member) = action {
                crate::api_post_authed::<serde_json::Value>(&path, &json!({"member_id": member}))
                    .await
                    .map(|_| ())
            } else {
                crate::api_delete_ok_authed(&path).await
            };
            st.busy.set(false);
            if let Err(err) = result {
                st.set_error(err);
                return;
            }
            st.modal.set(None);
            st.toast.set(Some(notice));
            if let RoomAction::DeleteRoom(id) = action {
                if st.selected_room.get_untracked() == Some(id) {
                    st.selected_room.set(None);
                    st.detail.set(None);
                    st.messages.set(Vec::new());
                }
                st.load_lists_inner().await;
            }
            st.load_room_inner().await;
        });
    }

    fn create_repo(self) {
        let st = self;
        if !st.begin_action() {
            return;
        }
        let body = json!({
            "name": st.repo_name.get_untracked(),
            "root": st.repo_root.get_untracked(),
            "worktree_root": st.repo_worktree_root.get_untracked(),
            "gate_command": st.repo_gate.get_untracked(),
        });
        spawn(async move {
            let res = crate::api_post_authed::<Repo>(&format!("{API}/repos"), &body).await;
            st.busy.set(false);
            match res {
                Ok(repo) => {
                    st.modal.set(None);
                    st.repo_name.set(String::new());
                    st.repo_root.set(String::new());
                    st.repo_worktree_root.set(String::new());
                    st.toast.set(Some(nsh_core::t!(
                        "agents_ui.toast_repo_created",
                        name = repo.name
                    )));
                    st.load_repos_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn create_room(self) {
        let st = self;
        if !st.begin_action() {
            return;
        }
        let repo_id: i64 = st.room_repo.get_untracked().parse().unwrap_or(0);
        let body = json!({
            "repo_id": repo_id,
            "name": st.room_name.get_untracked(),
            "branch": st.room_branch.get_untracked(),
            "base_branch": st.room_base.get_untracked(),
            "mode": st.room_mode.get_untracked(),
            "auto_merge": st.room_auto_merge.get_untracked(),
        });
        spawn(async move {
            let res = crate::api_post_authed::<Room>(&format!("{API}/rooms"), &body).await;
            st.busy.set(false);
            match res {
                Ok(room) => {
                    st.modal.set(None);
                    st.room_name.set(String::new());
                    st.room_branch.set(String::new());
                    st.toast.set(Some(nsh_core::t!(
                        "agents_ui.toast_room_created",
                        name = room.name
                    )));
                    st.load_lists_inner().await;
                    st.select_room(room.id);
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn add_member(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        if !st.begin_action() {
            return;
        }
        let budget: i64 = st.member_budget.get_untracked().parse().unwrap_or(0);
        let body = json!({
            "display_name": st.member_name.get_untracked(),
            "harness": st.member_harness.get_untracked(),
            "model": st.member_model.get_untracked(),
            "role_prompt": st.member_role.get_untracked(),
            "isolated": st.member_isolated.get_untracked(),
            "is_leader": st.member_leader.get_untracked(),
            "budget_tokens": budget,
        });
        spawn(async move {
            let res =
                crate::api_post_authed::<Member>(&format!("{API}/rooms/{room_id}/members"), &body)
                    .await;
            st.busy.set(false);
            match res {
                Ok(member) => {
                    st.modal.set(None);
                    st.member_name.set(String::new());
                    st.member_role.set(String::new());
                    st.member_model.set(String::new());
                    st.toast.set(Some(nsh_core::t!(
                        "agents_ui.toast_member_added",
                        name = member.display_name
                    )));
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn set_member_status(self, member_id: i64, status: &'static str) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        if !st.begin_action() {
            return;
        }
        spawn(async move {
            let result = crate::api_patch_authed::<Member>(
                &format!("{API}/rooms/{room_id}/members/{member_id}"),
                &json!({"status": status}),
            )
            .await;
            st.busy.set(false);
            match result {
                Ok(_) => {
                    st.toast.set(Some(t!("platform5_agent_member_updated")));
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn claim_lock(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        let member_id: i64 = st.lock_member.get_untracked().parse().unwrap_or(0);
        let glob = st.lock_glob.get_untracked();
        if glob.trim().is_empty() || member_id == 0 {
            st.set_error(nsh_core::t!("agents_ui.error_lock_fields").to_string());
            return;
        }
        if !st.begin_action() {
            return;
        }
        spawn(async move {
            let result = crate::api_post_authed::<LockRow>(
                &format!("{API}/rooms/{room_id}/locks"),
                &json!({"member_id": member_id, "path_glob": glob}),
            )
            .await;
            st.busy.set(false);
            match result {
                Ok(_) => {
                    st.toast.set(Some(t!("platform5_agent_lock_claimed")));
                    st.lock_glob.set(String::new());
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn add_memory(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        let content = st.memory_content.get_untracked();
        if content.trim().is_empty() || !st.begin_action() {
            return;
        }
        spawn(async move {
            let result = crate::api_post_authed::<MemoryRow>(
                &format!("{API}/rooms/{room_id}/memory"),
                &json!({"kind": st.memory_kind.get_untracked(), "content": content}),
            )
            .await;
            st.busy.set(false);
            match result {
                Ok(_) => {
                    st.toast.set(Some(t!("platform5_agent_memory_added")));
                    st.memory_content.set(String::new());
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn preview_handoff(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        spawn(async move {
            match crate::api_get_authed::<HandoffData>(&format!("{API}/rooms/{room_id}/handoff"))
                .await
            {
                Ok(data) => {
                    if st.selected_room.get_untracked() != Some(room_id) {
                        return;
                    }
                    st.handoff_text.set(data.context);
                    st.handoff_meta.set(format!(
                        "{} / {}",
                        fmt_bytes(data.bytes as u64),
                        fmt_bytes(data.limit as u64)
                    ));
                    st.modal.set(Some(ModalKind::Handoff));
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn append_input(self, token: &str) {
        let current = self.input.get_untracked();
        let next = if current.is_empty() {
            format!("{token} ")
        } else {
            format!("{current} {token} ")
        };
        self.input.set(next);
    }
}

// ---------------------------------------------------------------------------
// 页面入口
// ---------------------------------------------------------------------------

pub fn agents_subpage(sub: AgentSubpage) -> impl IntoElement {
    let state = AgentsState::new(sub);
    state.refresh_all();
    let st_poll = state;
    set_interval(POLL_INTERVAL, move || st_poll.poll());
    let st_cleanup = state;
    cleanup(move || st_cleanup.stop());

    let enabled = state.enabled;
    let loading = state.loading;
    let error = state.error;
    let toast = state.toast;

    view()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(page_shell(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(12.0))
                .child(subpage_toolbar(state, sub))
                .child(when(
                    move || state.modal.with(Option::is_none) && error.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                            || Tone::Danger,
                        )
                    },
                ))
                .child(when(
                    move || toast.get().is_some(),
                    move || {
                        inline_alert(
                            move || toast.get().map(|e| e.to_string()).unwrap_or_default(),
                            || Tone::Success,
                        )
                    },
                ))
                .child(when(
                    move || loading.get(),
                    || loading_state(t!("platform6_agents_agents_subpage")),
                ))
                .child(when(
                    move || state.busy.get() && state.modal.with(Option::is_none),
                    || status_badge(t!("infra4_processing"), || Tone::Info),
                ))
                .child(when(
                    move || !loading.get() && !enabled.get() && sub != AgentSubpage::Settings,
                    move || disabled_card(state),
                ))
                .child(when(
                    move || !loading.get() && (enabled.get() || sub == AgentSubpage::Settings),
                    move || subpage_body(state, sub),
                )),
        ))
        .child(render_modals(state))
}

fn subpage_summary(state: AgentsState, sub: AgentSubpage) -> AnyElement {
    let rooms = state.rooms;
    let merge_jobs = state.merge_jobs;
    let repos = state.repos;
    let adapters = state.adapters;
    let enabled = state.enabled;
    let loading = state.loading;
    dynamic(move || {
        if loading.get() {
            return view().child(status_badge(t!("platform6_agents_subpage_summary"), || {
                Tone::Info
            }));
        }
        let mut row = view().flex_row().flex_wrap().items_center().gap(px(6.0));
        match sub {
            AgentSubpage::Rooms => {
                let count = rooms.with(Vec::len);
                row = row.child(status_badge(
                    t!("platform6_agents_subpage_summary_2", count = count),
                    || Tone::Info,
                ));
            }
            AgentSubpage::Merges => {
                let jobs = merge_jobs.get();
                let awaiting = jobs
                    .iter()
                    .filter(|job| job.status == "awaiting_approval")
                    .count();
                row = row.child(status_badge(
                    t!("platform6_agents_subpage_summary_3", count = jobs.len()),
                    || Tone::Info,
                ));
                if awaiting > 0 {
                    row = row.child(status_badge(
                        t!("platform6_agents_subpage_summary_4", awaiting = awaiting),
                        || Tone::Warning,
                    ));
                }
            }
            AgentSubpage::Repos => {
                let count = repos.with(Vec::len);
                row = row.child(status_badge(
                    t!("platform6_agents_subpage_summary_5", count = count),
                    || Tone::Info,
                ));
            }
            AgentSubpage::Providers => {
                let probes = adapters.get();
                let available = probes.iter().filter(|probe| probe.available).count();
                row = row.child(status_badge(
                    t!("platform6_agents_subpage_summary_6", count = probes.len()),
                    || Tone::Info,
                ));
                row = row.child(status_badge(
                    t!("platform6_agents_subpage_summary_7", available = available),
                    || Tone::Success,
                ));
            }
            AgentSubpage::Settings => {
                let active = enabled.get();
                row = row.child(status_badge(
                    if active {
                        t!("agents_ui.toast_enabled")
                    } else {
                        t!("platform6_agents_subpage_summary_8")
                    },
                    move || {
                        if active { Tone::Success } else { Tone::Danger }
                    },
                ));
            }
        }
        row
    })
}

fn subpage_toolbar(state: AgentsState, sub: AgentSubpage) -> View {
    let st_refresh = state;
    let st_new_repo = state;
    let st_new_room = state;
    let busy = state.busy;
    let enabled = state.enabled;

    let mut actions = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(button_secondary_state(
            working_label(
                if sub == AgentSubpage::Providers {
                    t!("platform6_agents_refresh_providers")
                } else {
                    t!("agents_ui.refresh")
                },
                move || state.loading.get(),
            ),
            move || busy.get() || state.loading.get(),
            move || st_refresh.refresh_all(),
        ));
    match sub {
        AgentSubpage::Rooms => {
            actions = actions.child(button_primary_state(
                nsh_core::t!("agents_ui.new_room"),
                move || busy.get() || !enabled.get(),
                move || st_new_room.modal.set(Some(ModalKind::NewRoom)),
            ));
        }
        AgentSubpage::Repos => {
            actions = actions.child(button_secondary_state(
                nsh_core::t!("agents_ui.new_repo"),
                move || busy.get() || !enabled.get(),
                move || st_new_repo.modal.set(Some(ModalKind::NewRepo)),
            ));
        }
        AgentSubpage::Merges | AgentSubpage::Providers | AgentSubpage::Settings => {}
    }
    view().child(toolbar(subpage_summary(state, sub), actions))
}

fn subpage_body(state: AgentsState, sub: AgentSubpage) -> View {
    match sub {
        AgentSubpage::Rooms => workbench_grid(state),
        AgentSubpage::Merges => merge_queue_view(state),
        AgentSubpage::Repos => repos_view(state),
        AgentSubpage::Providers => providers_view(state),
        AgentSubpage::Settings => settings_view(state),
    }
}

fn disabled_card(state: AgentsState) -> View {
    let st_enable = state;
    let busy = state.busy;
    let adapters = state.adapters;
    card().child(
        view()
            .w_full()
            .flex_col()
            .gap(px(8.0))
            .child(
                text(nsh_core::t!("agents_ui.disabled_title"))
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().card_foreground),
            )
            .child(
                text(nsh_core::t!("agents_ui.disabled_desc"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(button_primary_state(
                        nsh_core::t!("agents_ui.enable"),
                        move || busy.get(),
                        move || st_enable.toggle_enabled(true),
                    ))
                    .child(adapters_badges(adapters)),
            ),
    )
}

fn adapters_badges(adapters: Signal<Vec<AdapterProbe>>) -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(when(
            move || !adapters.get().is_empty(),
            move || {
                each(
                    adapters,
                    |a: &AdapterProbe| a.id.clone(),
                    move |probe: ReadSignal<AdapterProbe>, _| {
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(status_badge(
                                move || {
                                    let p = probe.get();
                                    if p.available {
                                        format!("{} {}", p.id, p.version)
                                    } else {
                                        nsh_core::t!("agents_ui.adapter_unavailable", name = p.id)
                                            .to_string()
                                    }
                                },
                                move || {
                                    if probe.get().available {
                                        Tone::Success
                                    } else {
                                        Tone::Warning
                                    }
                                },
                            ))
                    },
                )
            },
        ))
}

fn workbench_grid(state: AgentsState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap(px(12.0))
        .child(rooms_column(state))
        .child(message_column(state))
        .child(control_column(state))
}

// ---------------------------------------------------------------------------
// 左栏：Room 列表
// ---------------------------------------------------------------------------

fn rooms_column(state: AgentsState) -> View {
    let rooms = state.rooms;
    let st_click = state;

    view()
        .w(px(230.0))
        .max_w_full()
        .flex_none()
        .flex_col()
        .gap(px(12.0))
        .child(
            card()
                .child(
                    text(nsh_core::t!("agents_ui.rooms_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(when(
                    move || rooms.get().is_empty(),
                    move || {
                        empty_state(
                            nsh_core::t!("agents_ui.rooms_empty"),
                            Some(t!("platform6_agents_rooms_column")),
                            Some(
                                button_primary_state(
                                    nsh_core::t!("agents_ui.new_room"),
                                    move || st_click.busy.get() || !st_click.enabled.get(),
                                    move || st_click.modal.set(Some(ModalKind::NewRoom)),
                                )
                                .into_element(),
                            ),
                        )
                    },
                ))
                .child(when(
                    move || !rooms.get().is_empty(),
                    move || {
                        each(
                            rooms,
                            |r: &Room| r.id,
                            move |room: ReadSignal<Room>, _| {
                                button()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_col()
                                    .items_start()
                                    .gap(px(3.0))
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(move || {
                                        if st_click.selected_room.get() == Some(room.get().id) {
                                            theme().accent
                                        } else {
                                            theme().accent.opacity(0.0)
                                        }
                                    })
                                    .hover(move |s| s.bg(move || theme().accent.opacity(0.6)))
                                    .on_press(move || {
                                        let id = room.get_untracked().id;
                                        st_click.select_room(id);
                                    })
                                    .child(
                                        text(move || room.get().name)
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(
                                        text(move || room.get().branch)
                                            .min_w(px(0.0))
                                            .max_w_full()
                                            .truncate()
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                    )
                                    .child(status_badge(
                                        move || room_status_label(&room.get().status).to_string(),
                                        move || room_tone(&room.get().status),
                                    ))
                            },
                        )
                    },
                )),
        )
}

// ---------------------------------------------------------------------------
// 中栏：房间消息流与输入
// ---------------------------------------------------------------------------

fn message_column(state: AgentsState) -> View {
    let detail = state.detail;
    let messages = state.messages;
    let total = state.message_total;
    let st_input = state;
    let st_older = state;
    let busy = state.busy;

    let col = card()
        .child(when(
            move || detail.get().is_none(),
            move || {
                empty_state(
                    nsh_core::t!("agents_ui.select_room"),
                    Some(t!("platform6_agents_message_column")),
                    None,
                )
            },
        ))
        .child(when(
            move || detail.get().is_some(),
            move || {
                let d = detail;
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(room_controls(state, d))
                    .child(member_strip(state, d))
                    .child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .max_h(px(430.0))
                            .overflow_hidden()
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(move || theme().border)
                            .child(
                                scroll().w_full().max_h(px(430.0)).child(
                                    view()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex_col()
                                        .gap(px(6.0))
                                        .p(px(8.0))
                                        .child(when(
                                            move || messages.get().is_empty(),
                                            move || {
                                                empty_state(
                                                    nsh_core::t!("agents_ui.messages_empty"),
                                                    Some(t!("platform6_agents_message_column_2")),
                                                    None,
                                                )
                                            },
                                        ))
                                        .child(each(
                                            messages,
                                            |m: &MessageRow| m.id,
                                            move |msg: ReadSignal<MessageRow>, _| {
                                                message_bubble(d, msg)
                                            },
                                        )),
                                ),
                            ),
                    )
                    .child(when(
                        move || {
                            let shown = messages.get().len() as i64;
                            shown > 0 && shown < total.get()
                        },
                        move || {
                            button_secondary_state(
                                nsh_core::t!("agents_ui.load_older").to_string(),
                                move || busy.get(),
                                move || st_older.load_older_messages(),
                            )
                        },
                    ))
                    .child(
                        text(move || {
                            nsh_core::t!(
                                "agents_ui.messages_total",
                                shown = messages.get().len(),
                                total = total.get()
                            )
                            .to_string()
                        })
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                    )
                    .child(composer(state, d))
                    .into_element()
            },
        ));
    col.flex_1()
        .min_w(px(320.0))
        .max_w_full()
        .child(when(
            move || detail.get().is_some(),
            move || {
                let st_refresh = st_input;
                view().child(button_secondary_state(
                    nsh_core::t!("agents_ui.refresh_messages"),
                    move || busy.get(),
                    move || st_refresh.poll(),
                ))
            },
        ))
        .child(when(
            move || detail.get().is_some(),
            move || {
                let st_clear = st_input;
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(td_muted(nsh_core::t!("agents_ui.composer_hint")))
                    .child(button_secondary(
                        nsh_core::t!("agents_ui.clear_input").to_string(),
                        move || st_clear.input.set(String::new()),
                    ))
            },
        ))
}

fn message_bubble(detail: Signal<Option<RoomDetailData>>, msg: ReadSignal<MessageRow>) -> View {
    let is_agent = computed(move || msg.with(|row| is_agent_message(&row.role)));
    let markdown = computed(move || msg.with(message_markdown));
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(move || theme().background)
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(status_badge(
                    move || msg.get().role,
                    move || role_tone(&msg.get().role),
                ))
                .child(td_muted(move || {
                    msg.with(|row| {
                        let mut line = format!("#{} · {}", row.id, fmt_time(row.created_at));
                        if let Some(id) = row.member_id {
                            detail.with(|room| {
                                if let Some(member) = room
                                    .as_ref()
                                    .and_then(|r| r.members.iter().find(|m| m.id == id))
                                {
                                    line.push_str(&format!(
                                        " · {} ({})",
                                        member.display_name, member.harness
                                    ));
                                }
                            });
                        }
                        if let Some(parent) = row.parent_message_id {
                            line.push_str(&format!(" · ↳ #{parent}"));
                        }
                        if let Some(task) = &row.parent_task_id {
                            line.push_str(&format!(" · {task}"));
                        }
                        line
                    })
                }))
                .child(when(
                    move || msg.get().silent,
                    move || td_muted(nsh_core::t!("agents_ui.silent_tag")),
                )),
        )
        .child(when(
            move || is_agent.get(),
            move || chat_markdown(markdown),
        ))
        .child(when(
            move || !is_agent.get(),
            move || {
                text(move || truncate_display(&msg.get().content, MAX_RENDER_CHARS))
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px(12.5))
                    .text_color(move || theme().foreground)
            },
        ))
}

fn room_controls(state: AgentsState, detail: Signal<Option<RoomDetailData>>) -> View {
    let st_mode = state;
    let st_auto = state;
    let st_merge = state;
    let st_delete = state;
    let st_handoff = state;
    let st_busy = state;
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            text(move || {
                                detail
                                    .get()
                                    .map(|d| room_title(&d.room))
                                    .unwrap_or_default()
                            })
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().card_foreground),
                        )
                        .child(td_muted(move || {
                            detail
                                .get()
                                .map(|d| {
                                    format!(
                                        "{} → {} · {}",
                                        d.room.worktree_path,
                                        d.room.base_branch,
                                        d.repo.gate_command
                                    )
                                })
                                .unwrap_or_default()
                        })),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(button_secondary_state(
                            nsh_core::t!("agents_ui.handoff_preview"),
                            move || st_busy.busy.get(),
                            move || st_handoff.preview_handoff(),
                        ))
                        .child(button_primary_state(
                            nsh_core::t!("agents_ui.merge_button"),
                            move || st_busy.busy.get(),
                            move || st_merge.enqueue_merge(),
                        ))
                        .child(button_danger_outline(
                            nsh_core::t!("agents_ui.delete_room"),
                            move || st_busy.busy.get() || detail.with(Option::is_none),
                            move || {
                                if let Some(id) = detail
                                    .with_untracked(|data| data.as_ref().map(|data| data.room.id))
                                {
                                    st_delete.open_confirmation(RoomAction::DeleteRoom(id));
                                }
                            },
                        )),
                ),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(when(
                    move || detail.get().is_some(),
                    move || {
                        let st_p2p = st_mode;
                        let st_leader = st_mode;
                        tabs()
                            .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                            .accessibility_label(nsh_core::t!("agents_ui.room_mode"))
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(filter_tab(
                                nsh_core::t!("agents_ui.mode_p2p"),
                                move || detail.get().is_some_and(|d| d.room.mode == "p2p"),
                                move || st_p2p.update_room(json!({"mode": "p2p"})),
                            ))
                            .child(filter_tab(
                                nsh_core::t!("agents_ui.mode_leader"),
                                move || detail.get().is_some_and(|d| d.room.mode == "leader"),
                                move || st_leader.update_room(json!({"mode": "leader"})),
                            ))
                    },
                ))
                .child(switch_field(
                    nsh_core::t!("agents_ui.auto_merge"),
                    move || detail.get().is_some_and(|d| d.room.auto_merge),
                    || false,
                    move |on| st_auto.update_room(json!({"auto_merge": on})),
                )),
        )
}

fn member_strip(state: AgentsState, detail: Signal<Option<RoomDetailData>>) -> View {
    let st = state;
    view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(dynamic(move || {
            let d = detail.get()?;
            if d.members.is_empty() {
                return Some(td_muted(t!("platform6_agents_member_strip")).into_element());
            }
            Some(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .children(d.members.into_iter().map(|m| {
                        let st_ment = st;
                        let st_stop = st;
                        let name = m.display_name.clone();
                        let label = format!(
                            "@{} · {} · {} · {}",
                            m.display_name,
                            m.harness,
                            if m.model.is_empty() { "-" } else { &m.model },
                            member_status_label(&m.status)
                        );
                        let status = m.status.clone();
                        let tone = member_tone(&status);
                        let mid = m.id;
                        let room = m.room_id;
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                button()
                                    .h(px(26.0))
                                    .px(px(8.0))
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .rounded(px(999.0))
                                    .border_1()
                                    .border_color(move || theme().border)
                                    .bg(move || theme().background)
                                    .on_press(move || st_ment.append_input(&format!("@{name}")))
                                    .child(status_badge(move || label.clone(), move || tone)),
                            )
                            .child(when(move || status == "running", {
                                move || {
                                    button_danger_outline(
                                        t!("agents_ui.interrupt"),
                                        move || st_stop.busy.get(),
                                        move || {
                                            st_stop
                                                .open_confirmation(RoomAction::Interrupt(room, mid))
                                        },
                                    )
                                }
                            }))
                            .into_element()
                    }))
                    .into_element(),
            )
        }))
}

fn composer(state: AgentsState, detail: Signal<Option<RoomDetailData>>) -> View {
    let st_send = state;
    let st_input = state;
    let st_mention = state;
    let st_parallel = state;
    let input = state.input;
    let busy = state.busy;

    let mentions = dynamic(move || {
        let names: Vec<String> = detail.with(|d| {
            d.as_ref()
                .map(|r| {
                    r.members
                        .iter()
                        .map(|m| format!("@{}", m.display_name))
                        .collect()
                })
                .unwrap_or_default()
        });
        let mut chips = view().flex_row().flex_wrap().items_center().gap(px(6.0));
        for token in &names {
            let st_m = st_mention;
            let token = token.clone();
            chips = chips.child(button_secondary(token.clone(), move || {
                st_m.append_input(&token)
            }));
        }
        let parallel_names = names.clone();
        let st_par = st_parallel;
        chips.child(button_secondary(
            nsh_core::t!("agents_ui.parallel_chip"),
            move || {
                let prefix = format!("# {}\n", parallel_names.join(", "));
                let cur = st_par.input.get_untracked();
                if cur.starts_with('#') {
                    return;
                }
                st_par.input.set(format!("{prefix}{cur}"));
            },
        ))
    });

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(mentions)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    view().flex_1().min_w(px(120.0)).child(
                        text_field(
                            nsh_core::t!("agents_ui.composer_placeholder").to_string(),
                            input,
                            move |v| {
                                st_input.input.set(v);
                            },
                        )
                        .on_submit(move |_: &str| st_send.send_message()),
                    ),
                )
                .child(button_primary_state(
                    nsh_core::t!("agents_ui.send"),
                    move || busy.get() || input.get().trim().is_empty(),
                    move || st_send.send_message(),
                )),
        )
}

// ---------------------------------------------------------------------------
// 右栏：成员座位 / 锁 / 共享记忆 / 合并队列
// ---------------------------------------------------------------------------

fn control_column(state: AgentsState) -> View {
    view()
        .w(px(320.0))
        .max_w_full()
        .flex_none()
        .flex_col()
        .gap(px(12.0))
        .child(members_card(state))
        .child(locks_card(state))
        .child(memory_card(state))
        .child(merge_card(state))
}

fn members_card(state: AgentsState) -> View {
    let st = state;
    let detail = state.detail;
    card()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("agents_ui.members_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(button_secondary(
                    nsh_core::t!("agents_ui.add_member").to_string(),
                    move || st.modal.set(Some(ModalKind::AddMember)),
                )),
        )
        .child(dynamic(move || {
            let d = detail.get()?;
            if d.members.is_empty() {
                return Some(
                    empty_state(
                        nsh_core::t!("agents_ui.members_empty"),
                        Some(t!("platform6_agents_members_card")),
                        None,
                    )
                    .into_element(),
                );
            }
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(6.0))
                    .children(
                        d.members
                            .into_iter()
                            .map(|m| member_seat(st, m).into_element()),
                    )
                    .into_element(),
            )
        }))
}

fn member_seat(st: AgentsState, m: Member) -> View {
    let st_remove = st;
    let st_disable = st;
    let mid = m.id;
    let room = m.room_id;
    let disabled = m.status == "disabled";
    let next_status: &'static str = if disabled { "idle" } else { "disabled" };
    let leader = m.is_leader;
    let isolated = m.isolated_worktree.is_some();
    let status_label = member_status_label(&m.status);
    let status_tone = member_tone(&m.status);
    let budget = if m.budget_tokens > 0 {
        format!("{}/{}", m.used_tokens, m.budget_tokens)
    } else {
        format!("{}", m.used_tokens)
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(3.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(move || theme().background)
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    text(m.display_name)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(status_label, move || status_tone)),
        )
        .child(td_muted(format!(
            "{} · {} · tokens {}",
            m.harness,
            if m.model.is_empty() { "-" } else { &m.model },
            budget
        )))
        .child({
            let mut tags = view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(4.0));
            if leader {
                tags = tags.child(status_badge(nsh_core::t!("agents_ui.leader_tag"), || {
                    Tone::Info
                }));
            }
            if isolated {
                tags = tags.child(status_badge(nsh_core::t!("agents_ui.isolated_tag"), || {
                    Tone::Info
                }));
            }
            tags
        })
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(button_secondary_state(
                    if disabled {
                        nsh_core::t!("agents_ui.enable_member")
                    } else {
                        nsh_core::t!("agents_ui.disable_member")
                    },
                    move || st_disable.busy.get(),
                    move || st_disable.set_member_status(mid, next_status),
                ))
                .child(button_danger_outline(
                    nsh_core::t!("agents_ui.remove_member"),
                    move || st_remove.busy.get(),
                    move || st_remove.open_confirmation(RoomAction::RemoveMember(room, mid)),
                )),
        )
}

fn locks_card(state: AgentsState) -> View {
    let st = state;
    let detail = state.detail;
    let st_glob = state;
    let lock_glob = state.lock_glob;
    let lock_member = state.lock_member;

    card()
        .child(
            text(nsh_core::t!("agents_ui.locks_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(dynamic(move || {
            let d = detail.get()?;
            if d.locks.is_empty() {
                return Some(
                    empty_state(
                        nsh_core::t!("agents_ui.locks_empty"),
                        Some(t!("platform6_agents_locks_card")),
                        None,
                    )
                    .into_element(),
                );
            }
            let owner = |member_id: i64| {
                d.members
                    .iter()
                    .find(|m| m.id == member_id)
                    .map(|m| m.display_name.clone())
                    .unwrap_or_else(|| format!("#{member_id}"))
            };
            Some(
                view()
                    .flex_col()
                    .gap(px(4.0))
                    .children(d.locks.into_iter().map(|l| {
                        let st_del = st;
                        let owner_name = owner(l.member_id);
                        let lid = l.id;
                        let room = l.room_id;
                        view()
                            .w_full()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                view()
                                    .min_w(px(0.0))
                                    .flex_col()
                                    .child(copyable_value(l.path_glob, &t!("platform5_path")))
                                    .child(td_muted(owner_name)),
                            )
                            .child(button_danger_outline(
                                nsh_core::t!("agents_ui.remove"),
                                move || st_del.busy.get(),
                                move || {
                                    st_del.open_confirmation(RoomAction::ReleaseLock(room, lid))
                                },
                            ))
                            .into_element()
                    }))
                    .into_element(),
            )
        }))
        .child(dynamic(move || {
            let members: Vec<SelectItem> = detail.with(|d| {
                d.as_ref()
                    .map(|r| {
                        r.members
                            .iter()
                            .map(|m| SelectItem::new(m.id.to_string(), m.display_name.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            });
            let st_glob = st_glob;
            let lock_glob = lock_glob;
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .child(choice_field(
                    nsh_core::t!("agents_ui.field_member").to_string(),
                    lock_member,
                    members,
                    || false,
                    |_| {},
                ))
                .child(text_field(
                    nsh_core::t!("agents_ui.field_path_glob").to_string(),
                    lock_glob,
                    move |v| st_glob.lock_glob.set(v),
                ))
                .child(button_secondary_state(
                    working_label(t!("agents_ui.claim_lock"), move || st_glob.busy.get()),
                    move || st_glob.busy.get(),
                    move || st_glob.claim_lock(),
                ))
        }))
}

fn memory_card(state: AgentsState) -> View {
    let detail = state.detail;
    let st_content = state;
    let memory_content = state.memory_content;
    let memory_kind = state.memory_kind;
    card()
        .child(
            text(nsh_core::t!("agents_ui.memory_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(dynamic(move || {
            let d = detail.get()?;
            if d.memory.is_empty() {
                return Some(
                    empty_state(
                        nsh_core::t!("agents_ui.memory_empty"),
                        Some(t!("platform6_agents_memory_card")),
                        None,
                    )
                    .into_element(),
                );
            }
            Some(
                view()
                    .flex_col()
                    .gap(px(4.0))
                    .max_h(px(160.0))
                    .overflow_hidden()
                    .child(
                        scroll().w_full().max_h(px(160.0)).child(
                            view()
                                .flex_col()
                                .gap(px(4.0))
                                .children(d.memory.into_iter().map(|m| {
                                    let (kind_label, kind_tone) = match m.kind.as_str() {
                                        "note" => (
                                            nsh_core::t!("agents_ui.memory_kind_note").to_string(),
                                            Tone::Info,
                                        ),
                                        "decision" => (
                                            nsh_core::t!("agents_ui.memory_kind_decision")
                                                .to_string(),
                                            Tone::Info,
                                        ),
                                        "artifact" => {
                                            (t!("agents_ui.memory_kind_artifact"), Tone::Info)
                                        }
                                        other => (other.to_owned(), Tone::Muted),
                                    };
                                    view()
                                        .w_full()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            view()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(status_badge(kind_label, move || kind_tone))
                                                .child(td_muted(fmt_time(m.created_at))),
                                        )
                                        .child(
                                            text(m.content)
                                                .text_size(px(12.0))
                                                .text_color(move || theme().foreground),
                                        )
                                })),
                        ),
                    )
                    .into_element(),
            )
        }))
        .child(
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .child(choice_field(
                    nsh_core::t!("agents_ui.field_memory_kind").to_string(),
                    memory_kind,
                    vec![
                        SelectItem::new("note", nsh_core::t!("agents_ui.memory_kind_note")),
                        SelectItem::new("decision", nsh_core::t!("agents_ui.memory_kind_decision")),
                        SelectItem::new("artifact", nsh_core::t!("agents_ui.memory_kind_artifact")),
                    ],
                    || false,
                    |v| {
                        let _ = v;
                    },
                ))
                .child(text_field(
                    nsh_core::t!("agents_ui.memory_placeholder").to_string(),
                    memory_content,
                    move |v| st_content.memory_content.set(v),
                ))
                .child(button_secondary_state(
                    working_label(t!("agents_ui.add_memory"), move || st_content.busy.get()),
                    move || {
                        st_content.busy.get()
                            || memory_content.with(|content| content.trim().is_empty())
                    },
                    move || st_content.add_memory(),
                )),
        )
}

fn merge_card(state: AgentsState) -> View {
    let detail = state.detail;
    card()
        .child(
            text(nsh_core::t!("agents_ui.merge_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(dynamic(move || {
            let d = detail.get()?;
            if d.merge_jobs.is_empty() {
                return Some(
                    empty_state(
                        nsh_core::t!("agents_ui.merge_empty"),
                        Some(t!("platform6_agents_merge_card")),
                        None,
                    )
                    .into_element(),
                );
            }
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .children(
                        d.merge_jobs
                            .into_iter()
                            .map(|job| merge_job_view(state, job, None, false).into_element()),
                    )
                    .into_element(),
            )
        }))
}

fn merge_job_view(
    st: AgentsState,
    job: MergeRow,
    room_name: Option<String>,
    show_status_refresh: bool,
) -> View {
    let st_retry = st;
    let st_refresh = st;
    let jid = job.id;
    let status = job.status.clone();
    let tone = merge_tone(&status);
    let mut title = format!("#{} {}", job.id, job.branch);
    if let Some(room) = room_name {
        title = format!("{title} · {room}");
    }
    let has_error = !job.error.is_empty();
    let err_text = job.error.clone();
    let has_gate = !job.gate_output.is_empty();
    let gate_text = truncate_display(&job.gate_output, 600);
    let awaiting = job.status == "awaiting_approval";
    let retryable = job.status == "failed" || job.status == "rolled_back";
    let timing = t!(
        "platform6_agents_merge_job_view",
        time = fmt_time(job.created_at),
        value = job
            .finished_at
            .map(fmt_time)
            .unwrap_or_else(|| "-".to_string())
    );
    let mut row = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(move || theme().background)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    text(title)
                        .min_w(px(0.0))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(
                    move || merge_status_label(&status),
                    move || tone,
                )),
        )
        .child(td_muted(timing));
    if has_error {
        row = row.child(td_muted(err_text));
    }
    if has_gate {
        row = row.child(
            text(gate_text)
                .text_size(px(10.5))
                .text_color(move || theme().muted_foreground),
        );
    }
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(6.0));
    if show_status_refresh {
        actions = actions.child(button_secondary(
            t!("platform6_agents_merge_job_view_2"),
            move || st_refresh.refresh_merge_job(jid),
        ));
    }
    if awaiting || has_gate || has_error {
        actions = actions.child(button_secondary_state(
            nsh_core::t!("agents_ui.review_job"),
            move || st.busy.get(),
            move || {
                st.clear_feedback();
                st.review_reason.set(String::new());
                st.modal.set(Some(ModalKind::Review(jid)));
            },
        ));
    }
    if retryable {
        actions = actions.child(button_secondary(
            nsh_core::t!("agents_ui.retry").to_string(),
            move || st_retry.merge_action(jid, "retry"),
        ));
    }
    row.child(actions)
}

// ---------------------------------------------------------------------------
// 合并队列子页
// ---------------------------------------------------------------------------

fn merge_queue_view(state: AgentsState) -> View {
    let rooms = state.rooms;
    let merge_target = state.merge_target;
    let merge_filter = state.merge_filter;
    let merge_jobs = state.merge_jobs;
    let busy = state.busy;
    let enabled = state.enabled;
    let st_enqueue = state;
    let st_filter = state;

    let enqueue_card = card()
        .child(
            text(t!("platform6_agents_merge_queue_view"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(dynamic(move || {
            let room_items: Vec<SelectItem> = rooms
                .get()
                .iter()
                .map(|r| SelectItem::new(r.id.to_string(), format!("{} · {}", r.name, r.branch)))
                .collect();
            if room_items.is_empty() {
                return Some(
                    empty_state(
                        nsh_core::t!("agents_ui.rooms_empty"),
                        Some(t!("platform6_agents_merge_queue_view_2")),
                        Some(
                            button_secondary(
                                t!("platform6_agents_merge_queue_view_3"),
                                move || crate::navigate("agents/rooms"),
                            )
                            .into_element(),
                        ),
                    )
                    .into_element(),
                );
            }
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .flex_wrap()
                            .items_end()
                            .gap(px(8.0))
                            .child(view().flex_1().min_w(px(200.0)).child(choice_field(
                                t!("platform6_agents_merge_queue_view_4"),
                                merge_target,
                                room_items,
                                move || busy.get() || !enabled.get(),
                                |_| {},
                            )))
                            .child(button_primary_state(
                                nsh_core::t!("agents_ui.merge_button"),
                                move || busy.get() || merge_target.get().is_empty(),
                                move || st_enqueue.enqueue_merge_target(),
                            )),
                    )
                    .child(td_muted(t!("platform6_agents_merge_queue_view_5")))
                    .into_element(),
            )
        }));

    let list_card = card()
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("agents_ui.merge_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(dynamic(move || {
                    let jobs = merge_jobs.get();
                    let mut list = tabs()
                        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                        .accessibility_label(nsh_core::t!("agents_ui.merge_title"))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(filter_tab(
                            t!("platform6_agents_merge_queue_view_6", count = jobs.len()),
                            move || merge_filter.get().is_none(),
                            move || st_filter.merge_filter.set(None),
                        ));
                    for room in rooms.get() {
                        let rid = room.id;
                        let count = jobs.iter().filter(|job| job.room_id == rid).count();
                        let st_chip = st_filter;
                        list = list.child(filter_tab(
                            format!("{} {count}", room.name),
                            move || merge_filter.get() == Some(rid),
                            move || st_chip.merge_filter.set(Some(rid)),
                        ));
                    }
                    list
                })),
        )
        .child(dynamic(move || {
            let filter = merge_filter.get();
            let current_rooms = rooms.get();
            let jobs = filter_merge_jobs(merge_jobs.get(), filter);
            if jobs.is_empty() {
                let action = filter.map(|_| {
                    button_secondary(t!("platform6_agents_merge_queue_view_7"), move || {
                        st_filter.merge_filter.set(None)
                    })
                    .into_element()
                });
                let desc = if filter.is_some() {
                    t!("platform6_agents_merge_queue_view_8")
                } else {
                    t!("platform6_agents_merge_queue_view_9")
                };
                return Some(
                    empty_state(nsh_core::t!("agents_ui.merge_empty"), Some(desc), action)
                        .into_element(),
                );
            }
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .children(jobs.into_iter().map(|job| {
                        let label = room_label(&current_rooms, job.room_id);
                        merge_job_view(state, job, Some(label), true).into_element()
                    }))
                    .into_element(),
            )
        }));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(enqueue_card)
        .child(list_card)
}

fn filter_merge_jobs(jobs: Vec<MergeRow>, filter: Option<i64>) -> Vec<MergeRow> {
    match filter {
        Some(room_id) => jobs.into_iter().filter(|j| j.room_id == room_id).collect(),
        None => jobs,
    }
}

fn room_label(rooms: &[Room], room_id: i64) -> String {
    rooms
        .iter()
        .find(|r| r.id == room_id)
        .map(|r| format!("{} · {}", r.name, r.branch))
        .unwrap_or_else(|| format!("Room #{room_id}"))
}

// ---------------------------------------------------------------------------
// 代码仓库子页
// ---------------------------------------------------------------------------

fn repos_view(state: AgentsState) -> View {
    let repos = state.repos;
    let st_new = state;
    card()
        .child(
            text(nsh_core::t!("agents_ui.repos_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(dynamic(move || {
            let items = repos.get();
            if items.is_empty() {
                return Some(
                    empty_state(
                        nsh_core::t!("agents_ui.repos_empty"),
                        Some(t!("platform6_agents_repos_view")),
                        Some(
                            button_secondary_state(
                                nsh_core::t!("agents_ui.new_repo"),
                                move || st_new.busy.get() || !st_new.enabled.get(),
                                move || st_new.modal.set(Some(ModalKind::NewRepo)),
                            )
                            .into_element(),
                        ),
                    )
                    .into_element(),
                );
            }
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .children(items.into_iter().map(|repo| {
                        let gate = if repo.gate_command.is_empty() {
                            "-".to_string()
                        } else {
                            repo.gate_command.clone()
                        };
                        let gate_hint = gate.clone();
                        let branch = if repo.default_branch.is_empty() {
                            "-".to_string()
                        } else {
                            repo.default_branch.clone()
                        };
                        let branch_hint = branch.clone();
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(2.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .bg(move || theme().background)
                            .child(
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        text(repo.name.clone())
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(td_muted(format!("#{}", repo.id))),
                            )
                            .child(field_group(
                                t!("agents_ui.field_repo_root"),
                                copyable_value(repo.root, &t!("agents_ui.field_repo_root")),
                                None,
                            ))
                            .child(field_group(
                                t!("agents_ui.field_worktree_root"),
                                copyable_value(
                                    repo.worktree_root,
                                    &t!("agents_ui.field_worktree_root"),
                                ),
                                None,
                            ))
                            .child(
                                kv_row(t!("platform6_agents_repos_view_2"), branch)
                                    .tooltip(text(branch_hint)),
                            )
                            .child(
                                kv_row(nsh_core::t!("agents_ui.field_gate").to_string(), gate)
                                    .tooltip(text(gate_hint)),
                            )
                            .into_element()
                    }))
                    .into_element(),
            )
        }))
}

// ---------------------------------------------------------------------------
// 供应商与模型子页
// ---------------------------------------------------------------------------

fn providers_view(state: AgentsState) -> View {
    let adapters = state.adapters;
    card()
        .child(
            text(t!("nav.agent_providers"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(td_muted(t!("platform6_agents_providers_view")))
        .child(dynamic(move || {
            let items = adapters.get();
            if items.is_empty() {
                return Some(
                    empty_state(
                        t!("platform6_agents_providers_view_2"),
                        Some(t!("platform6_agents_providers_view_3")),
                        None,
                    )
                    .into_element(),
                );
            }
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .children(
                        items
                            .into_iter()
                            .map(|probe| adapter_row(probe).into_element()),
                    )
                    .into_element(),
            )
        }))
}

fn adapter_row(probe: AdapterProbe) -> View {
    let available = probe.available;
    let status_label = if available {
        t!("platform6_status_available")
    } else {
        t!("platform6_agents_adapter_row")
    };
    let tone = if available {
        Tone::Success
    } else {
        Tone::Warning
    };
    let models = if probe.models.is_empty() {
        "-".to_string()
    } else {
        probe.models.join(", ")
    };
    let binary = if probe.binary.is_empty() {
        "-".to_string()
    } else {
        probe.binary.clone()
    };
    let version = if probe.version.is_empty() {
        "-".to_string()
    } else {
        probe.version.clone()
    };
    let tags = adapter_capability_tags(&probe.id);

    let mut row = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(move || theme().background)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(probe.id.clone())
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(move || status_label.clone(), move || tone)),
        )
        .child(kv_row(t!("platform6_agents_adapter_row_2"), binary))
        .child(kv_row(t!("platform6_agents_adapter_row_3"), version))
        .child(kv_row(t!("agents_ui.field_model"), models));
    if !tags.is_empty() {
        row = row.child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(td_muted(t!("platform6_agents_adapter_row_4")))
                .children(tags.iter().map(|tag| {
                    status_badge(
                        t!(*tag),
                        move || {
                            if available { Tone::Info } else { Tone::Muted }
                        },
                    )
                })),
        );
    }
    row
}

fn adapter_capability_tags(id: &str) -> &'static [&'static str] {
    match id {
        "agy" => &[
            "platform6_agent_cap_stream",
            "platform6_agent_cap_interrupt",
            "platform6_agent_cap_handoff",
        ],
        "omp" | "codex" => &[
            "platform6_agent_cap_stream",
            "platform6_agent_cap_interrupt",
            "platform6_agent_cap_resume",
            "platform6_agent_cap_handoff",
        ],
        _ => &[],
    }
}

// ---------------------------------------------------------------------------
// Agent 设置子页
// ---------------------------------------------------------------------------

fn settings_view(state: AgentsState) -> View {
    let enabled = state.enabled;
    let adapters = state.adapters;
    let st_toggle = state;

    let toggle_card = card()
        .child(
            text(t!("platform6_agents_settings_view"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(200.0))
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            text(t!("platform6_agents_settings_view_2"))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().foreground),
                        )
                        .child(td_muted(t!("platform6_agents_settings_view_3"))),
                )
                .child(crate::ui_layout::action_group().child(dynamic(move || {
                    let busy = move || st_toggle.busy.get();
                    if enabled.get() {
                        button_danger_outline(
                            t!("platform6_agents_disable_workbench"),
                            busy,
                            move || st_toggle.open_disable_workbench(),
                        )
                    } else {
                        button_primary_state(
                            working_label(t!("agents_ui.enable"), busy),
                            busy,
                            move || st_toggle.toggle_enabled(true),
                        )
                    }
                }))),
        );

    let params_card = card()
        .child(
            text(t!("platform6_agents_settings_view_4"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(td_muted(t!("platform6_agents_settings_view_5")))
        .child(
            view().w_full().min_w(px(0.0)).flex_col().children(
                runtime_params()
                    .into_iter()
                    .map(|(label, value)| kv_row(label, value)),
            ),
        );

    let health_card = card()
        .child(
            text(t!("platform6_agents_settings_view_6"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(td_muted(move || adapter_health_summary(&adapters.get())))
        .child(adapters_badges(adapters));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toggle_card)
        .child(params_card)
        .child(health_card)
}

fn runtime_params() -> Vec<(String, String)> {
    vec![
        (
            t!("platform6_agents_runtime_params"),
            "bash scripts/check.sh".to_string(),
        ),
        (
            t!("platform6_agents_runtime_params_2"),
            t!("platform6_agents_runtime_params_3"),
        ),
        (
            t!("platform6_agents_runtime_params_4"),
            t!("platform6_agents_runtime_params_5"),
        ),
        (t!("platform6_agents_runtime_params_6"), "4".to_string()),
        (t!("platform6_agents_runtime_params_7"), "16".to_string()),
        (
            t!("platform6_agents_runtime_params_8"),
            t!("platform6_agents_runtime_params_9"),
        ),
        (
            t!("platform6_agents_runtime_params_10"),
            t!("platform6_agents_runtime_params_11"),
        ),
        (
            t!("platform6_agents_runtime_params_12"),
            t!("platform6_agents_runtime_params_13"),
        ),
        (
            t!("platform6_agents_runtime_params_14"),
            "4096 MB".to_string(),
        ),
        (
            t!("platform6_agents_runtime_params_15"),
            "512 MB".to_string(),
        ),
        (t!("platform6_agents_runtime_params_16"), "1024".to_string()),
        (t!("platform6_agents_runtime_params_17"), "256".to_string()),
    ]
}

fn adapter_health_summary(adapters: &[AdapterProbe]) -> String {
    if adapters.is_empty() {
        return t!("platform6_agents_adapter_health_summary");
    }
    let available = adapters.iter().filter(|a| a.available).count();
    t!(
        "platform6_agents_adapter_health_summary_2",
        available = available,
        count = adapters.len()
    )
}

// ---------------------------------------------------------------------------
// 弹窗
// ---------------------------------------------------------------------------

fn render_modals(state: AgentsState) -> impl IntoElement {
    let modal = state.modal;
    view().child(when(
        move || modal.get().is_some(),
        move || match modal.get() {
            Some(ModalKind::NewRepo) => new_repo_modal(state).into_element(),
            Some(ModalKind::NewRoom) => new_room_modal(state).into_element(),
            Some(ModalKind::AddMember) => add_member_modal(state).into_element(),
            Some(ModalKind::Handoff) => handoff_modal(state).into_element(),
            Some(ModalKind::Review(id)) => review_modal(state, id).into_element(),
            None => view().into_element(),
        },
    ))
}

fn close_fn(state: AgentsState) -> Rc<dyn Fn()> {
    Rc::new(move || {
        if !state.busy.get_untracked() {
            state.error.set(None);
            state.modal.set(None);
        }
    })
}

fn new_repo_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
    let cancel = on_close.clone();
    let st_save = state;
    let busy = state.busy;
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            state
                .error
                .get()
                .map(|err| inline_alert(SharedString::from(err), || Tone::Danger))
        }))
        .child(form_grid().child(form_cell(field_group(
            nsh_core::t!("agents_ui.field_repo_name").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_repo_name").to_string(),
                state.repo_name,
                move |v| state.repo_name.set(v),
            ),
            None,
        ))))
        .child(field_group(
            nsh_core::t!("agents_ui.field_repo_root").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_repo_root").to_string(),
                state.repo_root,
                move |v| state.repo_root.set(v),
            ),
            Some(nsh_core::t!("agents_ui.hint_repo_root").to_string()),
        ))
        .child(field_group(
            nsh_core::t!("agents_ui.field_worktree_root").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_worktree_root").to_string(),
                state.repo_worktree_root,
                move |v| state.repo_worktree_root.set(v),
            ),
            Some(nsh_core::t!("agents_ui.hint_worktree")),
        ))
        .child(field_group(
            nsh_core::t!("agents_ui.field_gate").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_gate").to_string(),
                state.repo_gate,
                move |v| state.repo_gate.set(v),
            ),
            Some(nsh_core::t!("agents_ui.hint_gate").to_string()),
        ));
    modal_frame(
        ModalFrame::new(nsh_core::t!("agents_ui.new_repo"), 460.0, on_close, body)
            .badge(t!("dlginfra_badge_create"), Tone::Info)
            .subtitle(t!("platform6_agents_new_repo_modal_subtitle"))
            .footer(
                view()
                    .flex_row()
                    .justify_end()
                    .items_center()
                    .gap(px(8.0))
                    .child(button_secondary_state(
                        t!("common.cancel"),
                        move || busy.get(),
                        move || cancel(),
                    ))
                    .child(button_primary_state(
                        working_label(t!("agents_ui.save"), move || busy.get()),
                        move || {
                            busy.get()
                                || state.repo_name.with(|v| v.trim().is_empty())
                                || state.repo_root.with(|v| v.trim().is_empty())
                        },
                        move || st_save.create_repo(),
                    )),
            ),
    )
}

fn new_room_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
    let cancel = on_close.clone();
    let st_save = state;
    let busy = state.busy;
    let repo_ids: Vec<String> = state
        .repos
        .get_untracked()
        .iter()
        .map(|r| r.id.to_string())
        .collect();
    if !repo_ids.contains(&state.room_repo.get_untracked())
        && let Some(first) = repo_ids.first()
    {
        state.room_repo.set(first.clone());
    }
    let no_repo = repo_ids.is_empty();
    let repo_items: Vec<SelectItem> = state
        .repos
        .get_untracked()
        .iter()
        .map(|r| SelectItem::new(r.id.to_string(), format!("{} ({})", r.name, r.root)))
        .collect();
    let st_auto = state;
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            state
                .error
                .get()
                .map(|err| inline_alert(SharedString::from(err), || Tone::Danger))
        }))
        .child(choice_field(
            nsh_core::t!("agents_ui.field_repo").to_string(),
            state.room_repo,
            repo_items,
            move || busy.get(),
            |v| {
                let _ = v;
            },
        ))
        .child(field_group(
            nsh_core::t!("agents_ui.field_room_name").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_room_name").to_string(),
                state.room_name,
                move |v| state.room_name.set(v),
            ),
            None,
        ))
        .child(field_group(
            nsh_core::t!("agents_ui.field_branch").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_branch").to_string(),
                state.room_branch,
                move |v| state.room_branch.set(v),
            ),
            Some(nsh_core::t!("agents_ui.hint_branch").to_string()),
        ))
        .child(field_group(
            nsh_core::t!("agents_ui.field_base_branch").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_base_branch").to_string(),
                state.room_base,
                move |v| state.room_base.set(v),
            ),
            None,
        ))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    tabs()
                        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                        .accessibility_label(nsh_core::t!("agents_ui.room_mode"))
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(filter_tab(
                            nsh_core::t!("agents_ui.mode_p2p"),
                            move || state.room_mode.get() == "p2p",
                            move || state.room_mode.set("p2p".into()),
                        ))
                        .child(filter_tab(
                            nsh_core::t!("agents_ui.mode_leader"),
                            move || state.room_mode.get() == "leader",
                            move || state.room_mode.set("leader".into()),
                        )),
                )
                .child(switch_field(
                    nsh_core::t!("agents_ui.auto_merge"),
                    move || st_auto.room_auto_merge.get(),
                    || false,
                    move |on| st_auto.room_auto_merge.set(on),
                )),
        );
    modal_frame(
        ModalFrame::new(nsh_core::t!("agents_ui.new_room"), 480.0, on_close, body)
            .badge(t!("dlginfra_badge_create"), Tone::Info)
            .subtitle(t!("platform6_agents_new_room_modal_subtitle"))
            .footer(
                view()
                    .flex_row()
                    .justify_end()
                    .items_center()
                    .gap(px(8.0))
                    .child(button_secondary_state(
                        t!("common.cancel"),
                        move || busy.get(),
                        move || cancel(),
                    ))
                    .child(button_primary_state(
                        working_label(t!("agents_ui.save"), move || busy.get()),
                        move || {
                            busy.get() || no_repo || state.room_name.with(|v| v.trim().is_empty())
                        },
                        move || st_save.create_room(),
                    )),
            ),
    )
}

fn add_member_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
    let cancel = on_close.clone();
    let st_save = state;
    let busy = state.busy;
    let adapters: Vec<SelectItem> = state
        .adapters
        .get_untracked()
        .iter()
        .filter(|a| a.available)
        .map(|a| SelectItem::new(a.id.clone(), format!("{} {}", a.id, a.version)))
        .collect();
    let has_provider = !adapters.is_empty();
    let st_iso = state;
    let st_leader = state;
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            state
                .error
                .get()
                .map(|err| inline_alert(SharedString::from(err), || Tone::Danger))
        }))
        .child(field_group(
            nsh_core::t!("agents_ui.field_display_name").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_display_name").to_string(),
                state.member_name,
                move |v| state.member_name.set(v),
            ),
            Some(nsh_core::t!("agents_ui.hint_display_name").to_string()),
        ))
        .child(
            form_grid()
                .child(form_cell(choice_field(
                    nsh_core::t!("agents_ui.field_harness").to_string(),
                    state.member_harness,
                    adapters,
                    move || busy.get() || !has_provider,
                    move |_| state.member_model.set(String::new()),
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("agents_ui.field_model").to_string(),
                    text_field(
                        nsh_core::t!("agents_ui.field_model").to_string(),
                        state.member_model,
                        move |v| state.member_model.set(v),
                    ),
                    Some(nsh_core::t!("agents_ui.hint_model").to_string()),
                ))),
        )
        .child(dynamic(move || {
            let selected = state.member_harness.get();
            state.adapters.with(|probes| {
                let Some(probe) = probes.iter().find(|p| p.available && p.id == selected) else {
                    return inline_alert(nsh_core::t!("agents_ui.no_provider"), || Tone::Warning)
                        .into_element();
                };
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(probe.models.iter().map(|name| {
                        let model = name.clone();
                        button_secondary(name.clone(), move || {
                            state.member_model.set(model.clone())
                        })
                    }))
                    .into_element()
            })
        }))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(
                    [
                        ("agents_ui.role_developer", "agents_ui.prompt_developer"),
                        ("agents_ui.role_reviewer", "agents_ui.prompt_reviewer"),
                        ("agents_ui.role_tester", "agents_ui.prompt_tester"),
                    ]
                    .into_iter()
                    .map(|(title, template)| {
                        button_secondary(nsh_core::t!(title), move || {
                            state.member_role.set(nsh_core::t!(template))
                        })
                    }),
                ),
        )
        .child(field_group(
            nsh_core::t!("agents_ui.field_role_prompt").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_role_prompt").to_string(),
                state.member_role,
                move |v| state.member_role.set(v),
            ),
            Some(nsh_core::t!("agents_ui.hint_role_prompt").to_string()),
        ))
        .child(field_group(
            nsh_core::t!("agents_ui.field_budget").to_string(),
            text_field(
                nsh_core::t!("agents_ui.field_budget").to_string(),
                state.member_budget,
                move |v| state.member_budget.set(v),
            ),
            Some(nsh_core::t!("agents_ui.hint_budget").to_string()),
        ))
        .child(dynamic(move || {
            let raw = state.member_budget.get();
            if !raw.trim().is_empty() && !matches!(raw.parse::<i64>(), Ok(0..)) {
                Some(
                    inline_alert(t!("platform6_agents_add_member_modal"), || Tone::Warning)
                        .into_element(),
                )
            } else {
                None
            }
        }))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(12.0))
                .child(switch_field(
                    nsh_core::t!("agents_ui.field_isolated"),
                    move || st_iso.member_isolated.get(),
                    move || busy.get(),
                    move |on| st_iso.member_isolated.set(on),
                ))
                .child(switch_field(
                    nsh_core::t!("agents_ui.field_leader"),
                    move || st_leader.member_leader.get(),
                    move || busy.get(),
                    move |on| st_leader.member_leader.set(on),
                )),
        );
    modal_frame(
        ModalFrame::new(nsh_core::t!("agents_ui.add_member"), 480.0, on_close, body)
            .subtitle(t!("platform6_agents_add_member_modal_subtitle"))
            .footer(
                view()
                    .flex_row()
                    .justify_end()
                    .items_center()
                    .gap(px(8.0))
                    .child(button_secondary_state(
                        t!("common.cancel"),
                        move || busy.get(),
                        move || cancel(),
                    ))
                    .child(button_primary_state(
                        working_label(t!("agents_ui.save"), move || busy.get()),
                        move || {
                            busy.get()
                                || !has_provider
                                || state.member_name.get().trim().is_empty()
                                || !matches!(state.member_budget.get().parse::<i64>(), Ok(0..))
                        },
                        move || st_save.add_member(),
                    )),
            ),
    )
}

fn review_modal(state: AgentsState, id: i64) -> impl IntoElement {
    let job = move || match state.sub {
        AgentSubpage::Rooms => state
            .detail
            .with(|d| d.as_ref()?.merge_jobs.iter().find(|j| j.id == id).cloned()),
        _ => state
            .merge_jobs
            .with(|rows| rows.iter().find(|j| j.id == id).cloned()),
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(dynamic(move || {
            let Some(row) = job() else {
                return td_muted(nsh_core::t!("agents_ui.merge_empty")).into_element();
            };
            let status_label = merge_status_label(&row.status);
            let status_tone = merge_tone(&row.status);
            let mut body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(6.0))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(td_muted(format!("#{} · {}", id, row.branch)))
                        .child(status_badge(status_label, move || status_tone)),
                )
                .child(td_muted(fmt_time(row.created_at)));
            if row.status == "awaiting_approval" {
                body = body.child(inline_alert(
                    nsh_core::t!("agents_ui.approval_hint"),
                    || Tone::Info,
                ));
            }
            for content in [row.error, row.gate_output] {
                if !content.is_empty() {
                    body = body.child(
                        text(content)
                            .w_full()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                    );
                }
            }
            body.into_element()
        }))
        .child(when(
            move || job().is_some_and(|j| j.status == "awaiting_approval"),
            move || {
                field_group(
                    nsh_core::t!("agents_ui.reject_reason"),
                    text_field(
                        nsh_core::t!("agents_ui.reject_reason"),
                        state.review_reason,
                        move |v| state.review_reason.set(v),
                    ),
                    None,
                )
            },
        ))
        .child(dynamic(move || {
            state
                .error
                .get()
                .map(|err| inline_alert(err, || Tone::Danger))
        }));
    let close = close_fn(state);
    let cancel = close.clone();
    let footer = crate::ui_layout::action_group()
        .child(button_secondary_state(
            t!("common.cancel"),
            move || state.busy.get(),
            move || cancel(),
        ))
        .child(when(
            move || job().is_some_and(|j| j.status == "awaiting_approval"),
            move || {
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .child(button_danger_outline(
                        nsh_core::t!("agents_ui.reject"),
                        move || state.busy.get() || state.review_reason.get().trim().is_empty(),
                        move || state.merge_action(id, "reject"),
                    ))
                    .child(danger_confirmation(
                        t!("agents_ui.approve"),
                        move || state.busy.get(),
                        move || state.merge_action(id, "approve"),
                    ))
            },
        ));
    modal_frame(
        ModalFrame::new(nsh_core::t!("agents_ui.review_job"), 640.0, close, body)
            .subtitle(t!("platform6_agents_review_modal_subtitle"))
            .footer(footer),
    )
}

fn handoff_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(td_muted(move || state.handoff_meta.get()))
        .child(
            view()
                .w_full()
                .max_h(px(360.0))
                .overflow_hidden()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .child(
                    scroll().w_full().max_h(px(360.0)).child(
                        view().p(px(8.0)).child(
                            text(move || state.handoff_text.get())
                                .text_size(px(11.5))
                                .text_color(move || theme().foreground),
                        ),
                    ),
                ),
        );
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("agents_ui.handoff_preview"),
            640.0,
            on_close,
            body,
        )
        .subtitle(t!("platform6_agents_handoff_modal_subtitle"))
        .footer(
            view().flex_row().flex_wrap().gap(px(8.0)).children(
                state
                    .detail
                    .get_untracked()
                    .into_iter()
                    .flat_map(|d| d.members)
                    .filter(|m| m.status != "disabled")
                    .map(move |m| {
                        let token = format!("@{}", m.display_name);
                        button_secondary(
                            nsh_core::t!("agents_ui.handoff_to", member = token.clone()),
                            move || {
                                let draft = state.input.get_untracked();
                                state.input.set(format!("{token} {draft}"));
                                state.modal.set(None);
                            },
                        )
                    }),
            ),
        ),
    )
}

// ---------------------------------------------------------------------------
// 纯函数单测（fmt/文案/状态映射）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_unicode_text_safely() {
        assert_eq!(truncate_display("abc", 10), "abc");
        let long = "中".repeat(20);
        let cut = truncate_display(&long, 5);
        assert_eq!(cut.chars().count(), 6);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn tones_map_all_statuses() {
        assert!(room_tone("active") == Tone::Success);
        assert!(room_tone("paused") == Tone::Warning);
        assert!(member_tone("error") == Tone::Danger);
        assert!(member_tone("running") == Tone::Success);
        assert!(member_tone("disabled") == Tone::Danger);
        assert!(merge_tone("rolled_back") == Tone::Danger);
        assert!(merge_tone("merged") == Tone::Success);
        assert!(role_tone("user") == Tone::Info);
    }

    #[test]
    fn formats_timestamp_and_room_title() {
        assert_eq!(fmt_time(0), "--:--");
        let ts = 2 * 86400 + 3600 * 3 + 60 * 5;
        assert_eq!(fmt_time(ts), "1970-01-03 11:05:00");
        let room = Room {
            id: 1,
            name: "demo".into(),
            branch: "feat/demo".into(),
            ..Default::default()
        };
        assert_eq!(room_title(&room), "demo · feat/demo");
    }

    #[test]
    fn adapter_capabilities_and_health_summary() {
        assert!(adapter_capability_tags("omp").contains(&"platform6_agent_cap_resume"));
        assert!(!adapter_capability_tags("agy").contains(&"platform6_agent_cap_resume"));
        assert!(adapter_capability_tags("unknown").is_empty());

        fn probes_for_summary() -> [AdapterProbe; 2] {
            [
                AdapterProbe {
                    id: "omp".into(),
                    available: true,
                    ..Default::default()
                },
                AdapterProbe {
                    id: "agy".into(),
                    available: false,
                    ..Default::default()
                },
            ]
        }
        crate::hub_ui::test_locale::run(|| {
            assert_eq!(
                adapter_health_summary(&probes_for_summary()),
                "可用 1 / 共 2 个适配器"
            );
            assert_eq!(adapter_health_summary(&[]), "尚未探测到供应商");
        });
    }

    #[test]
    fn merge_queue_filters_by_room_and_labels_room() {
        let jobs = vec![
            MergeRow {
                id: 1,
                room_id: 10,
                branch: "a".into(),
                ..Default::default()
            },
            MergeRow {
                id: 2,
                room_id: 20,
                branch: "b".into(),
                ..Default::default()
            },
        ];
        assert_eq!(filter_merge_jobs(jobs.clone(), None).len(), 2);
        let filtered = filter_merge_jobs(jobs, Some(20));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, 2);

        let rooms = vec![Room {
            id: 20,
            name: "demo".into(),
            branch: "feat/x".into(),
            ..Default::default()
        }];
        assert_eq!(room_label(&rooms, 20), "demo · feat/x");
        assert_eq!(room_label(&rooms, 99), "Room #99");
    }

    #[test]
    fn runtime_params_cover_collaboration_limits() {
        crate::hub_ui::test_locale::run(|| {
            let params = runtime_params();
            let get = |key: &str| {
                params
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(get("最大接力跳数"), Some("4"));
            assert_eq!(get("单次 Agent 运行超时"), Some("600 秒"));
            assert!(get("默认门禁命令").is_some_and(|v| v.contains("scripts/check.sh")));
            assert!(get("默认成员 Token 预算").is_some_and(|v| v.contains('0')));
        });
    }

    #[test]
    fn prepend_older_messages_keeps_chronological_order_without_duplicates() {
        let existing = vec![
            MessageRow {
                id: 3,
                content: "c".into(),
                ..Default::default()
            },
            MessageRow {
                id: 5,
                content: "e".into(),
                ..Default::default()
            },
        ];
        let older = vec![
            MessageRow {
                id: 2,
                content: "b".into(),
                ..Default::default()
            },
            MessageRow {
                id: 3,
                content: "stale".into(),
                ..Default::default()
            },
            MessageRow {
                id: 1,
                content: "a".into(),
                ..Default::default()
            },
        ];
        let merged = prepend_older_messages(existing, older);
        assert_eq!(
            merged.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![1, 2, 3, 5]
        );
        assert_eq!(merged[2].content, "c");
        assert_eq!(prepend_older_messages(Vec::new(), Vec::new()).len(), 0);
    }

    #[test]
    fn humanize_agent_error_maps_backend_validation_and_keeps_localized_text() {
        crate::with_page_owner(|| {
            assert_eq!(
                humanize_agent_error("room not found"),
                nsh_core::t!("agents_ui.err_room_not_found").to_string()
            );
            assert_eq!(
                humanize_agent_error("invalid display_name"),
                nsh_core::t!("agents_ui.err_invalid_display_name").to_string()
            );
            assert_eq!(
                humanize_agent_error("invalid path_glob"),
                nsh_core::t!("agents_ui.err_invalid_path_glob").to_string()
            );
            assert_eq!(
                humanize_agent_error("cannot delete room while a merge is in progress"),
                nsh_core::t!("agents_ui.err_delete_during_merge").to_string()
            );
            assert_eq!(
                humanize_agent_error("当前账号无权执行该操作"),
                "当前账号无权执行该操作"
            );
            assert_eq!(
                humanize_agent_error("  "),
                nsh_core::t!("agents_ui.error_generic").to_string()
            );
        });
    }

    use nsh_core::{
        ApproxTextEngine, Core, MountItem,
        element::Root,
        geometry::{Points, Size},
        platform::Os,
    };

    #[component]
    fn ReactiveAgentsFormSurface() -> impl IntoElement {
        let state = AgentsState::new(AgentSubpage::Rooms);
        let st_load = state;
        view().flex_1().child(
            locks_card(state)
                .child(composer(state, state.detail))
                .child(
                    button()
                        .on_press(move || {
                            st_load.detail.set(Some(RoomDetailData {
                                members: vec![Member {
                                    id: 7,
                                    display_name: "Alice".into(),
                                    ..Default::default()
                                }],
                                ..Default::default()
                            }));
                            st_load.lock_member.set("7".into());
                        })
                        .child(text("TEST_LOAD_MEMBERS")),
                ),
        )
    }

    fn press_label(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<MountItem> {
        let mut target = items
            .iter()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.contains(label) => Some(*id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"));
        while !core.listens(target, EventKind::Press) {
            target = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == target => Some(*parent),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing press target: {label}"));
        }
        core.component_event(target, EventKind::Press, &EventPayload::None);
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    #[test]
    fn lock_member_and_mention_options_react_to_room_detail() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<ReactiveAgentsFormSurface>(|| ()));
        let has_text = |items: &[MountItem], key: &str| {
            items
                .iter()
                .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)))
        };
        let initial = core.commit().unwrap().items;
        assert!(!has_text(&initial, "@Alice"));

        let updated = press_label(&mut core, &initial, "TEST_LOAD_MEMBERS");
        assert!(
            has_text(&updated, "@Alice"),
            "mention chip must appear once room members load"
        );
        assert!(
            has_text(&updated, "Alice"),
            "lock form member title must appear once room members load"
        );
    }

    #[test]
    fn message_markdown_only_formats_agents_and_preserves_truncation() {
        let user = MessageRow {
            id: 1,
            role: "user".into(),
            content: "**保留**".into(),
            ..Default::default()
        };
        assert!(message_markdown(&user).is_none());
        let long = "中".repeat(MAX_RENDER_CHARS + 20);
        let agent = MessageRow {
            id: 2,
            role: "agent".into(),
            content: long,
            ..Default::default()
        };
        let markdown = message_markdown(&agent).expect("agent markdown");
        assert_eq!(markdown.chars().count(), MAX_RENDER_CHARS + 1);
        assert!(markdown.ends_with('…'));
        let approval = MessageRow {
            id: 3,
            role: "approval".into(),
            content: "**系统**".into(),
            ..Default::default()
        };
        assert!(message_markdown(&approval).is_none());
    }

    #[component]
    fn ChatMessageBubbleSurface() -> impl IntoElement {
        let detail = signal(None);
        let user = signal(MessageRow {
            id: 1,
            role: "user".into(),
            content: "保留 **字面量** 与 `代码`".into(),
            ..Default::default()
        });
        let agent = signal(MessageRow {
            id: 2,
            role: "agent".into(),
            content: "**加粗回复** 与 `行内`\n\n```rust\nfn main() {}\n```\n\n![远端图](https://example.invalid/tracker.png)\n\n[链接](https://example.invalid/go)".into(),
            ..Default::default()
        });
        view().w_full().flex_col().children([
            message_bubble(detail, user.read_only()).into_element(),
            message_bubble(detail, agent.read_only()).into_element(),
        ])
    }

    #[test]
    fn agent_markdown_renders_content_and_keeps_untrusted_text_passive() {
        let size = Size::new(Points(900.0), Points(700.0));
        let mut core = crate::hub_ui::test_locale::core(size);
        core.mount_root(&Root::new::<ChatMessageBubbleSurface>(|| ()));
        let items = core.commit().unwrap().items;
        let all_text = items
            .iter()
            .filter_map(|item| match item {
                MountItem::Text { text, .. } => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert!(all_text.contains("保留 **字面量** 与 `代码`"));
        assert!(!all_text.contains("**加粗回复**"));
        assert!(all_text.contains("加粗回复"));
        assert!(all_text.contains("行内"));
        assert!(all_text.contains("fn main"));
        assert!(all_text.contains("远端图"));
        assert!(!all_text.contains("example.invalid/tracker.png"));
        assert!(all_text.contains("链接"));
        assert!(!all_text.contains("example.invalid/go"));
        assert!(
            !items
                .iter()
                .any(|item| matches!(item, MountItem::Image { .. }))
        );
    }
}
