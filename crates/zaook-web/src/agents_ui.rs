//! 多 Agent 协作工作台页面（`Page::Agents`）：仓库/Room 列表、消息流与 @mention/# 输入、
//! 成员座位、审批与合并队列、文件所有权与共享记忆、交接预览与新建弹窗。

use std::rc::Rc;
use std::time::Duration;

use nsh_base::{SelectItem, button, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary, button_primary_state,
    button_secondary, button_secondary_state, card, choice_field, field_group, filter_chip,
    inline_alert, modal_frame, status_badge, text_field,
};
use crate::ui_layout::{
    SECTION_GAP, empty_state, form_cell, form_grid, page_shell, td_muted, toolbar,
};

const API: &str = "/api/v1/agents";
const POLL_INTERVAL: Duration = Duration::from_secs(3);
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
}

// ---------------------------------------------------------------------------
// 格式化辅助
// ---------------------------------------------------------------------------

fn fmt_time(ts: i64) -> String {
    if ts <= 0 {
        return "--:--".to_string();
    }
    // 仅展示月-日 时:分，避免依赖本地时区库。
    let secs = ts % 86400;
    let days = ts / 86400;
    let month_day = ((days % 365) + 1) as u32;
    format!("D{month_day} {:02}:{:02}", secs / 3600, (secs % 3600) / 60)
}

fn truncate_display(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}…")
}

fn room_tone(status: &str) -> Tone {
    match status {
        "active" => Tone::Success,
        "paused" => Tone::Warning,
        "merging" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn member_tone(status: &str) -> Tone {
    match status {
        "idle" => Tone::Success,
        "running" => Tone::Info,
        "error" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn merge_tone(status: &str) -> Tone {
    match status {
        "merged" => Tone::Success,
        "failed" | "rolled_back" => Tone::Danger,
        "gating" | "merging" => Tone::Info,
        "awaiting_approval" => Tone::Warning,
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

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct AgentsState {
    enabled: Signal<bool>,
    adapters: Signal<Vec<AdapterProbe>>,
    repos: Signal<Vec<Repo>>,
    rooms: Signal<Vec<Room>>,
    selected_room: Signal<Option<i64>>,
    detail: Signal<Option<RoomDetailData>>,
    messages: Signal<Vec<MessageRow>>,
    message_total: Signal<i64>,
    input: Signal<String>,
    error: Signal<Option<String>>,
    toast: Signal<Option<String>>,
    busy: Signal<bool>,
    loading: Signal<bool>,
    alive: Signal<bool>,
    modal: Signal<Option<ModalKind>>,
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
}

impl AgentsState {
    fn new() -> Self {
        Self {
            enabled: signal(false),
            adapters: signal(Vec::new()),
            repos: signal(Vec::new()),
            rooms: signal(Vec::new()),
            selected_room: signal(None),
            detail: signal(None),
            messages: signal(Vec::new()),
            message_total: signal(0),
            input: signal(String::new()),
            error: signal(None),
            toast: signal(None),
            busy: signal(false),
            loading: signal(true),
            alive: signal(true),
            modal: signal(None),
            repo_name: signal("zaook".to_string()),
            repo_root: signal("/root/zaook".to_string()),
            repo_worktree_root: signal("/root/zaook-worktrees".to_string()),
            repo_gate: signal("bash scripts/check.sh".to_string()),
            room_name: signal(String::new()),
            room_branch: signal(String::new()),
            room_base: signal("main".to_string()),
            room_repo: signal(String::new()),
            room_mode: signal("p2p".to_string()),
            room_auto_merge: signal(true),
            member_name: signal(String::new()),
            member_harness: signal("omp".to_string()),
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
        }
    }

    fn stop(self) {
        self.alive.set(false);
    }

    fn set_error(self, message: impl Into<String>) {
        self.error.set(Some(message.into()));
    }

    fn clear_feedback(self) {
        self.error.set(None);
        self.toast.set(None);
    }

    fn refresh_all(self) {
        let st = self;
        spawn(async move {
            st.load_status_inner().await;
            if st.enabled.get_untracked() {
                st.load_lists_inner().await;
                st.load_room_inner().await;
            }
            st.loading.set(false);
        });
    }

    async fn load_status_inner(self) {
        match crate::api_get_authed::<StatusData>(&format!("{API}/status")).await {
            Ok(status) => {
                let was_enabled = self.enabled.get_untracked();
                self.enabled.set(status.enabled);
                self.adapters.set(status.adapters);
                if !was_enabled && status.enabled {
                    self.load_lists_inner().await;
                }
            }
            Err(err) => self.set_error(format!("status: {err}")),
        }
    }

    async fn load_lists_inner(self) {
        if let Ok(data) = crate::api_get_authed::<RepoListData>(&format!("{API}/repos")).await {
            if self.room_repo.get_untracked().is_empty()
                && let Some(first) = data.items.first()
            {
                self.room_repo.set(first.id.to_string());
            }
            self.repos.set(data.items);
        }
        if let Ok(data) = crate::api_get_authed::<RoomListData>(&format!("{API}/rooms")).await {
            let selected = self.selected_room.get_untracked();
            let needs_select =
                selected.is_none() || !data.items.iter().any(|r| Some(r.id) == selected);
            self.rooms.set(data.items);
            if needs_select && let Some(first) = self.rooms.get_untracked().first() {
                self.selected_room.set(Some(first.id));
            }
        }
    }

    async fn load_room_inner(self) {
        let Some(room_id) = self.selected_room.get_untracked() else {
            return;
        };
        if let Ok(detail) =
            crate::api_get_authed::<RoomDetailData>(&format!("{API}/rooms/{room_id}")).await
        {
            // 切换房间时重置锁/成员表单选择。
            if self.detail.get_untracked().map(|d| d.room.id) != Some(room_id) {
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
        let path = format!("{API}/rooms/{room_id}/messages?limit=100");
        if let Ok(data) = crate::api_get_authed::<MessageListData>(&path).await {
            self.messages.set(data.items);
            self.message_total.set(data.total);
        }
    }

    fn poll(self) {
        let st = self;
        if !st.alive.get_untracked() {
            return;
        }
        spawn(async move {
            st.load_status_inner().await;
            if st.enabled.get_untracked() {
                st.load_lists_inner().await;
                st.load_room_inner().await;
            }
        });
    }

    fn toggle_enabled(self, on: bool) {
        let st = self;
        st.busy.set(true);
        st.clear_feedback();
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
                    st.toast.set(Some(if on {
                        nsh_core::t!("agents_ui.toast_enabled").to_string()
                    } else {
                        nsh_core::t!("agents_ui.toast_disabled").to_string()
                    }));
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
                    st.load_room_inner().await;
                }
                Err(err) => {
                    st.input.set(content);
                    st.set_error(err);
                }
            }
        });
    }

    fn interrupt(self, member_id: i64) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        spawn(async move {
            match crate::api_post_authed::<serde_json::Value>(
                &format!("{API}/rooms/{room_id}/interrupt"),
                &json!({"member_id": member_id}),
            )
            .await
            {
                Ok(_) => {
                    st.toast.set(Some(
                        nsh_core::t!("agents_ui.toast_interrupted").to_string(),
                    ));
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn enqueue_merge(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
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
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn merge_action(self, job_id: i64, action: &'static str) {
        let st = self;
        st.clear_feedback();
        spawn(async move {
            let path = format!("{API}/merge/{job_id}/{action}");
            let body = if action == "reject" {
                json!({"reason": "rejected from workbench"})
            } else {
                json!({})
            };
            match crate::api_post_authed::<MergeRow>(&path, &body).await {
                Ok(job) => {
                    st.toast.set(Some(nsh_core::t!(
                        "agents_ui.toast_merge_action",
                        id = job.id,
                        status = job.status
                    )));
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn update_room_mode(self, mode: String) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        spawn(async move {
            match crate::api_request::<Room>(
                "PATCH",
                &format!("{API}/rooms/{room_id}"),
                Some(&json!({"mode": mode})),
                crate::session_token().as_deref(),
                crate::session_csrf().as_deref(),
            )
            .await
            {
                Ok(_) => st.load_room_inner().await,
                Err(err) => st.set_error(err),
            }
        });
    }

    fn update_room_auto_merge(self, value: bool) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        spawn(async move {
            match crate::api_request::<Room>(
                "PATCH",
                &format!("{API}/rooms/{room_id}"),
                Some(&json!({"auto_merge": value})),
                crate::session_token().as_deref(),
                crate::session_csrf().as_deref(),
            )
            .await
            {
                Ok(_) => st.load_room_inner().await,
                Err(err) => st.set_error(err),
            }
        });
    }

    fn delete_room(self) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        st.clear_feedback();
        spawn(async move {
            match crate::api_delete_ok_authed(&format!("{API}/rooms/{room_id}")).await {
                Ok(()) => {
                    st.selected_room.set(None);
                    st.detail.set(None);
                    st.messages.set(Vec::new());
                    st.toast.set(Some(
                        nsh_core::t!("agents_ui.toast_room_deleted").to_string(),
                    ));
                    st.load_lists_inner().await;
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn create_repo(self) {
        let st = self;
        let body = json!({
            "name": st.repo_name.get_untracked(),
            "root": st.repo_root.get_untracked(),
            "worktree_root": st.repo_worktree_root.get_untracked(),
            "gate_command": st.repo_gate.get_untracked(),
        });
        st.busy.set(true);
        st.clear_feedback();
        spawn(async move {
            let res = crate::api_post_authed::<Repo>(&format!("{API}/repos"), &body).await;
            st.busy.set(false);
            match res {
                Ok(repo) => {
                    st.modal.set(None);
                    st.toast.set(Some(nsh_core::t!(
                        "agents_ui.toast_repo_created",
                        name = repo.name
                    )));
                    st.load_lists_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn create_room(self) {
        let st = self;
        let repo_id: i64 = st.room_repo.get_untracked().parse().unwrap_or(0);
        let body = json!({
            "repo_id": repo_id,
            "name": st.room_name.get_untracked(),
            "branch": st.room_branch.get_untracked(),
            "base_branch": st.room_base.get_untracked(),
            "mode": st.room_mode.get_untracked(),
            "auto_merge": st.room_auto_merge.get_untracked(),
        });
        st.busy.set(true);
        st.clear_feedback();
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
        st.busy.set(true);
        st.clear_feedback();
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
        spawn(async move {
            match crate::api_request::<Member>(
                "PATCH",
                &format!("{API}/rooms/{room_id}/members/{member_id}"),
                Some(&json!({"status": status})),
                crate::session_token().as_deref(),
                crate::session_csrf().as_deref(),
            )
            .await
            {
                Ok(_) => st.load_room_inner().await,
                Err(err) => st.set_error(err),
            }
        });
    }

    fn remove_member(self, member_id: i64) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        spawn(async move {
            match crate::api_delete_ok_authed(&format!("{API}/rooms/{room_id}/members/{member_id}"))
                .await
            {
                Ok(()) => {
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
        spawn(async move {
            match crate::api_post_authed::<LockRow>(
                &format!("{API}/rooms/{room_id}/locks"),
                &json!({"member_id": member_id, "path_glob": glob}),
            )
            .await
            {
                Ok(_) => {
                    st.lock_glob.set(String::new());
                    st.load_room_inner().await;
                }
                Err(err) => st.set_error(err),
            }
        });
    }

    fn delete_lock(self, lock_id: i64) {
        let st = self;
        let Some(room_id) = st.selected_room.get_untracked() else {
            return;
        };
        spawn(async move {
            match crate::api_delete_ok_authed(&format!("{API}/rooms/{room_id}/locks/{lock_id}"))
                .await
            {
                Ok(()) => st.load_room_inner().await,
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
        if content.trim().is_empty() {
            return;
        }
        spawn(async move {
            match crate::api_post_authed::<MemoryRow>(
                &format!("{API}/rooms/{room_id}/memory"),
                &json!({"kind": st.memory_kind.get_untracked(), "content": content}),
            )
            .await
            {
                Ok(_) => {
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
                    st.handoff_text.set(data.context);
                    st.handoff_meta
                        .set(format!("{} / {} bytes", data.bytes, data.limit));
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

pub fn agents_page() -> impl IntoElement {
    let state = AgentsState::new();
    state.refresh_all();
    let st_poll = state;
    set_interval(POLL_INTERVAL, move || st_poll.poll());
    let st_cleanup = state;
    cleanup(move || st_cleanup.stop());

    let st_header = state;
    let st_enable = state;
    let st_repo = state;
    let st_room = state;
    let enabled = state.enabled;
    let busy = state.busy;
    let error = state.error;
    let toast = state.toast;
    let adapters = state.adapters;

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
                .child(toolbar(
                    view(),
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(button_secondary_state(
                            nsh_core::t!("agents_ui.refresh"),
                            move || busy.get(),
                            move || st_header.refresh_all(),
                        ))
                        .child(button_secondary_state(
                            nsh_core::t!("agents_ui.new_repo"),
                            move || busy.get() || !enabled.get(),
                            move || st_repo.modal.set(Some(ModalKind::NewRepo)),
                        ))
                        .child(button_primary_state(
                            nsh_core::t!("agents_ui.new_room"),
                            move || busy.get() || !enabled.get(),
                            move || st_room.modal.set(Some(ModalKind::NewRoom)),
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
                    move || !enabled.get(),
                    move || {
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
                    },
                ))
                .child(when(move || enabled.get(), move || workbench_grid(state))),
        ))
        .child(render_modals(state))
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
                                        Tone::Muted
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
        .child(repo_room_column(state))
        .child(message_column(state))
        .child(control_column(state))
}

// ---------------------------------------------------------------------------
// 左栏：仓库与 Room
// ---------------------------------------------------------------------------

fn repo_room_column(state: AgentsState) -> View {
    let repos = state.repos;
    let rooms = state.rooms;
    let st_repo = state;

    view()
        .w(px(230.0))
        .flex_none()
        .flex_col()
        .gap(px(12.0))
        .child(
            card()
                .child(
                    text(nsh_core::t!("agents_ui.repos_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(when(
                    move || repos.get().is_empty(),
                    move || td_muted(nsh_core::t!("agents_ui.repos_empty")),
                ))
                .child(when(
                    move || !repos.get().is_empty(),
                    move || {
                        each(
                            repos,
                            |r: &Repo| r.id,
                            move |repo: ReadSignal<Repo>, _| {
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_col()
                                    .gap(px(2.0))
                                    .py(px(4.0))
                                    .child(
                                        text(move || repo.get().name)
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(
                                        text(move || repo.get().root)
                                            .min_w(px(0.0))
                                            .max_w_full()
                                            .truncate()
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                    )
                            },
                        )
                    },
                )),
        )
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
                    move || td_muted(nsh_core::t!("agents_ui.rooms_empty")),
                ))
                .child(when(
                    move || !rooms.get().is_empty(),
                    move || {
                        each(
                            rooms,
                            |r: &Room| r.id,
                            move |room: ReadSignal<Room>, _| {
                                let st_click = st_repo;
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
                                        move || room.get().status,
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
    let busy = state.busy;

    let col = card()
        .child(when(
            move || detail.get().is_none(),
            move || empty_state(nsh_core::t!("agents_ui.select_room"), None, None),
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
                                                td_muted(nsh_core::t!("agents_ui.messages_empty"))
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

fn message_bubble(_detail: Signal<Option<RoomDetailData>>, msg: ReadSignal<MessageRow>) -> View {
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
                .child(td_muted(move || fmt_time(msg.get().created_at)))
                .child(when(
                    move || msg.get().silent,
                    move || td_muted(nsh_core::t!("agents_ui.silent_tag")),
                )),
        )
        .child(
            text(move || truncate_display(&msg.get().content, MAX_RENDER_CHARS))
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.5))
                .text_color(move || theme().foreground),
        )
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
                            || false,
                            move || st_delete.delete_room(),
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
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(filter_chip(
                                nsh_core::t!("agents_ui.mode_p2p").to_string(),
                                move || detail.get().is_some_and(|d| d.room.mode == "p2p"),
                                move || st_p2p.update_room_mode("p2p".to_string()),
                            ))
                            .child(filter_chip(
                                nsh_core::t!("agents_ui.mode_leader").to_string(),
                                move || detail.get().is_some_and(|d| d.room.mode == "leader"),
                                move || st_leader.update_room_mode("leader".to_string()),
                            ))
                    },
                ))
                .child(filter_chip(
                    nsh_core::t!("agents_ui.auto_merge").to_string(),
                    move || detail.get().is_some_and(|d| d.room.auto_merge),
                    move || {
                        let next = !detail
                            .get_untracked()
                            .map(|d| d.room.auto_merge)
                            .unwrap_or(true);
                        st_auto.update_room_auto_merge(next);
                    },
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
                return Some(td_muted(nsh_core::t!("agents_ui.members_empty")).into_element());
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
                            "@{} · {} · {}",
                            m.display_name,
                            m.harness,
                            if m.model.is_empty() { "-" } else { &m.model }
                        );
                        let status = m.status.clone();
                        let tone = member_tone(&status);
                        let mid = m.id;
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
                            .child(status_badge(move || label.clone(), move || tone))
                            .child(when(move || status == "running", {
                                move || {
                                    button()
                                        .h(px(20.0))
                                        .px(px(6.0))
                                        .rounded(px(4.0))
                                        .bg(move || theme().destructive)
                                        .on_press(move || st_stop.interrupt(mid))
                                        .child(
                                            text(nsh_core::t!("agents_ui.interrupt"))
                                                .text_size(px(10.0))
                                                .text_color(move || theme().primary_foreground),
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
    let input = state.input;
    let busy = state.busy;
    let names: Vec<(i64, String)> = detail
        .get_untracked()
        .map(|d| {
            d.members
                .iter()
                .map(|m| (m.id, m.display_name.clone()))
                .collect()
        })
        .unwrap_or_default();

    let mut mentions = view().flex_row().flex_wrap().items_center().gap(px(6.0));
    for (_, name) in &names {
        let st_m = st_input;
        let token = format!("@{name}");
        mentions = mentions.child(filter_chip(
            token.clone(),
            || false,
            move || st_m.append_input(&token),
        ));
    }
    let st_parallel = st_input;
    let parallel_names: Vec<String> = names.iter().map(|(_, n)| format!("@{n}")).collect();
    mentions = mentions.child(filter_chip(
        nsh_core::t!("agents_ui.parallel_chip").to_string(),
        || false,
        move || {
            let prefix = format!("# {}\n", parallel_names.join(", "));
            let cur = st_parallel.input.get_untracked();
            if cur.starts_with('#') {
                return;
            }
            st_parallel.input.set(format!("{prefix}{cur}"));
        },
    ));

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
                .child(view().flex_1().min_w(px(120.0)).child(text_field(
                    nsh_core::t!("agents_ui.composer_placeholder").to_string(),
                    input,
                    move |v| {
                        st_input.input.set(v);
                    },
                )))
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
                return Some(td_muted(nsh_core::t!("agents_ui.members_empty")).into_element());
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
    let disabled = m.status == "disabled";
    let next_status: &'static str = if disabled { "idle" } else { "disabled" };
    let isolated = m.isolated_worktree.is_some();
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
                .child({
                    let status_text = m.status.clone();
                    let tone = member_tone(&m.status);
                    status_badge(move || status_text.clone(), move || tone)
                }),
        )
        .child(td_muted(format!(
            "{} · {} · tokens {}",
            m.harness,
            if m.model.is_empty() { "-" } else { &m.model },
            budget
        )))
        .child(td_muted(format!(
            "{}{}",
            if m.is_leader {
                nsh_core::t!("agents_ui.leader_tag").to_string()
            } else {
                String::new()
            },
            if isolated {
                format!(" {}", nsh_core::t!("agents_ui.isolated_tag"))
            } else {
                String::new()
            }
        )))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(button_secondary_state(
                    if disabled {
                        nsh_core::t!("agents_ui.enable_member")
                    } else {
                        nsh_core::t!("agents_ui.disable_member")
                    },
                    || false,
                    move || st_disable.set_member_status(mid, next_status),
                ))
                .child(button_danger_outline(
                    nsh_core::t!("agents_ui.remove_member"),
                    || false,
                    move || st_remove.remove_member(mid),
                )),
        )
}

fn locks_card(state: AgentsState) -> View {
    let st = state;
    let detail = state.detail;
    let st_glob = state;
    let lock_glob = state.lock_glob;
    let lock_member = state.lock_member;
    let members: Vec<(String, String)> = detail
        .get_untracked()
        .map(|d| {
            d.members
                .iter()
                .map(|m| (m.id.to_string(), m.display_name.clone()))
                .collect()
        })
        .unwrap_or_default();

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
                return Some(td_muted(nsh_core::t!("agents_ui.locks_empty")).into_element());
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
                        view()
                            .w_full()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(td_muted(format!("{} · {}", l.path_glob, owner_name)))
                            .child(button_danger_outline(
                                nsh_core::t!("agents_ui.remove"),
                                || false,
                                move || st_del.delete_lock(lid),
                            ))
                            .into_element()
                    }))
                    .into_element(),
            )
        }))
        .child(
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .child(choice_field(
                    nsh_core::t!("agents_ui.field_member").to_string(),
                    lock_member,
                    members
                        .into_iter()
                        .map(|(value, title)| SelectItem::new(value, title))
                        .collect(),
                    || false,
                    |v| {
                        let _ = v;
                    },
                ))
                .child(text_field(
                    nsh_core::t!("agents_ui.field_path_glob").to_string(),
                    lock_glob,
                    move |v| st_glob.lock_glob.set(v),
                ))
                .child(button_secondary(
                    nsh_core::t!("agents_ui.claim_lock").to_string(),
                    move || st_glob.claim_lock(),
                )),
        )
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
                return Some(td_muted(nsh_core::t!("agents_ui.memory_empty")).into_element());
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
                                    view()
                                        .w_full()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(td_muted(format!(
                                            "{} · {}",
                                            m.kind,
                                            fmt_time(m.created_at)
                                        )))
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
                .child(button_secondary(
                    nsh_core::t!("agents_ui.add_memory").to_string(),
                    move || st_content.add_memory(),
                )),
        )
}

fn merge_card(state: AgentsState) -> View {
    let st = state;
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
                return Some(td_muted(nsh_core::t!("agents_ui.merge_empty")).into_element());
            }
            Some(
                view()
                    .flex_col()
                    .gap(px(8.0))
                    .children(d.merge_jobs.into_iter().map(|job| {
                        let st_approve = st;
                        let st_reject = st;
                        let st_retry = st;
                        let jid = job.id;
                        let status = job.status.clone();
                        let tone = merge_tone(&status);
                        let title = format!("#{} {}", job.id, job.branch);
                        let has_error = !job.error.is_empty();
                        let err_text = job.error.clone();
                        let has_gate = !job.gate_output.is_empty();
                        let gate_text = truncate_display(&job.gate_output, 600);
                        let awaiting = job.status == "awaiting_approval";
                        let retryable = job.status == "failed" || job.status == "rolled_back";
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
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(td_muted(title))
                                    .child(status_badge(move || status.clone(), move || tone)),
                            );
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
                        if awaiting {
                            actions = actions
                                .child(button_primary(
                                    nsh_core::t!("agents_ui.approve").to_string(),
                                    move || st_approve.merge_action(jid, "approve"),
                                ))
                                .child(button_danger_outline(
                                    nsh_core::t!("agents_ui.reject"),
                                    || false,
                                    move || st_reject.merge_action(jid, "reject"),
                                ));
                        }
                        if retryable {
                            actions = actions.child(button_secondary(
                                nsh_core::t!("agents_ui.retry").to_string(),
                                move || st_retry.merge_action(jid, "retry"),
                            ));
                        }
                        row.child(actions).into_element()
                    }))
                    .into_element(),
            )
        }))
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
            None => view().into_element(),
        },
    ))
}

fn close_fn(state: AgentsState) -> Rc<dyn Fn()> {
    Rc::new(move || {
        if !state.busy.get_untracked() {
            state.modal.set(None);
        }
    })
}

fn new_repo_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
    let st_save = state;
    let busy = state.busy;
    let body = view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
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
            None,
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
        ModalFrame::new(nsh_core::t!("agents_ui.new_repo"), 460.0, on_close, body).footer(
            view()
                .flex_row()
                .justify_end()
                .items_center()
                .gap(px(8.0))
                .child(button_secondary(
                    nsh_core::t!("common.cancel").to_string(),
                    move || st_save.modal.set(None),
                ))
                .child(button_primary_state(
                    nsh_core::t!("agents_ui.save"),
                    move || busy.get(),
                    move || st_save.create_repo(),
                )),
        ),
    )
}

fn new_room_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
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
    let repo_items: Vec<SelectItem> = state
        .repos
        .get_untracked()
        .iter()
        .map(|r| SelectItem::new(r.id.to_string(), format!("{} ({})", r.name, r.root)))
        .collect();
    let st_auto = state;
    let body = view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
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
                .child(filter_chip(
                    nsh_core::t!("agents_ui.mode_p2p").to_string(),
                    move || state.room_mode.get() == "p2p",
                    move || state.room_mode.set("p2p".into()),
                ))
                .child(filter_chip(
                    nsh_core::t!("agents_ui.mode_leader").to_string(),
                    move || state.room_mode.get() == "leader",
                    move || state.room_mode.set("leader".into()),
                ))
                .child(filter_chip(
                    nsh_core::t!("agents_ui.auto_merge").to_string(),
                    move || st_auto.room_auto_merge.get(),
                    move || {
                        let cur = st_auto.room_auto_merge.get_untracked();
                        st_auto.room_auto_merge.set(!cur);
                    },
                )),
        );
    modal_frame(
        ModalFrame::new(nsh_core::t!("agents_ui.new_room"), 480.0, on_close, body).footer(
            view()
                .flex_row()
                .justify_end()
                .items_center()
                .gap(px(8.0))
                .child(button_secondary(
                    nsh_core::t!("common.cancel").to_string(),
                    move || st_save.modal.set(None),
                ))
                .child(button_primary_state(
                    nsh_core::t!("agents_ui.save"),
                    move || busy.get(),
                    move || st_save.create_room(),
                )),
        ),
    )
}

fn add_member_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
    let st_save = state;
    let busy = state.busy;
    let adapters: Vec<SelectItem> = state
        .adapters
        .get_untracked()
        .iter()
        .map(|a| {
            let label = if a.available {
                format!("{} {}", a.id, a.version)
            } else {
                format!("{} (unavailable)", a.id)
            };
            SelectItem::new(a.id.clone(), label)
        })
        .collect();
    let st_iso = state;
    let st_leader = state;
    let body = view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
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
                    move || busy.get(),
                    |v| {
                        let _ = v;
                    },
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
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(filter_chip(
                    nsh_core::t!("agents_ui.field_isolated").to_string(),
                    move || st_iso.member_isolated.get(),
                    move || {
                        let cur = st_iso.member_isolated.get_untracked();
                        st_iso.member_isolated.set(!cur);
                    },
                ))
                .child(filter_chip(
                    nsh_core::t!("agents_ui.field_leader").to_string(),
                    move || st_leader.member_leader.get(),
                    move || {
                        let cur = st_leader.member_leader.get_untracked();
                        st_leader.member_leader.set(!cur);
                    },
                )),
        );
    modal_frame(
        ModalFrame::new(nsh_core::t!("agents_ui.add_member"), 480.0, on_close, body).footer(
            view()
                .flex_row()
                .justify_end()
                .items_center()
                .gap(px(8.0))
                .child(button_secondary(
                    nsh_core::t!("common.cancel").to_string(),
                    move || st_save.modal.set(None),
                ))
                .child(button_primary_state(
                    nsh_core::t!("agents_ui.save"),
                    move || busy.get(),
                    move || st_save.add_member(),
                )),
        ),
    )
}

fn handoff_modal(state: AgentsState) -> impl IntoElement {
    let on_close = close_fn(state);
    let st_close = state;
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
        .footer(view().flex_row().justify_end().child(button_secondary(
            nsh_core::t!("common.close").to_string(),
            move || st_close.modal.set(None),
        ))),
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
        assert!(merge_tone("rolled_back") == Tone::Danger);
        assert!(merge_tone("merged") == Tone::Success);
        assert!(role_tone("user") == Tone::Info);
    }

    #[test]
    fn formats_timestamp_and_room_title() {
        assert_eq!(fmt_time(0), "--:--");
        let ts = 2 * 86400 + 3600 * 3 + 60 * 5;
        assert_eq!(fmt_time(ts), "D3 03:05");
        let room = Room {
            id: 1,
            name: "demo".into(),
            branch: "feat/demo".into(),
            ..Default::default()
        };
        assert_eq!(room_title(&room), "demo · feat/demo");
    }
}
