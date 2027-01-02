//! Bot 巡检工作台：Bot 配置、会话与运行时间线、记忆与触发器。
//! 工具在本机执行；写操作与模型分享均需逐次批准。

mod webhooks;

use std::rc::Rc;
use std::time::Duration;

use nsh_base::{
    AlertDialogResult, SelectItem, alert_dialog, checkbox, number_input, tab, table_row, tabs,
    theme, toggle, toggle_group,
};
use nsh_core::{prelude::*, t};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agents_ui::chat_markdown;
use crate::approvals_ui::{
    ApprovalAvailability, availability_message, detail_line, now_secs, parse_approval_params,
    pending_expiry, preview_block, render_approval_params, reviewable_write,
};
use crate::hub_ui::{
    ConnectionChoice, Connector, Skill, Tool, classification_view, copyable_value,
    danger_confirmation, is_write, muted_text, paragraph, pre_text, run_status, stamp,
    working_label,
};
use crate::icons::{Icon, ui_icon};
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
    choice_field, field_group, icon_button, icon_button_danger, inline_alert, modal_frame,
    status_badge, text_field,
};
use crate::ui_layout::{
    PAGE_GAP, SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid,
    loading_state, page_shell, section, table_panel, td, td_muted, text_tooltip, toolbar,
};

const BOTS: &str = "/api/v1/bots";
const SESSIONS: &str = "/api/v1/bot-sessions";
const RUNS: &str = "/api/v1/bot-runs";
const MEMORY: &str = "/api/v1/bot-memory";
const TRIGGERS: &str = "/api/v1/triggers";
const APPROVALS: &str = "/api/v1/approvals";
const CONNECTIONS_TOOL: &str = "connections.list";
const HEALTH_CHECKS: [&str; 8] = [
    "system.health.read",
    "metrics.read",
    "disk.usage.read",
    "disk.inodes.read",
    "services.list",
    "backup.status.read",
    "certificates.expiry.read",
    "apps.status.read",
];

fn default_true() -> bool {
    true
}

fn default_local() -> String {
    "local".into()
}

fn default_max_tool_calls() -> i64 {
    20
}

/// A numeric draft that is a whole number inside the inclusive range.
fn whole_number(value: Option<f64>, min: i64, max: i64) -> Option<i64> {
    value
        .filter(|n| n.fract() == 0.0)
        .map(|n| n as i64)
        .filter(|n| (min..=max).contains(n))
}

fn max_tool_calls(value: Option<f64>) -> Option<i64> {
    whole_number(value, 1, 100)
}

#[derive(Clone, Deserialize, PartialEq)]
struct Bot {
    id: i64,
    #[serde(flatten)]
    config: Config,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
struct Config {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_local")]
    runtime: String,
    #[serde(default)]
    connection_id: Option<i64>,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    connection_ids: Vec<i64>,
    #[serde(default)]
    instructions: String,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default = "default_true")]
    memory_enabled: bool,
    #[serde(default = "default_max_tool_calls")]
    max_tool_calls: i64,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Runbook {
    id: String,
    title: String,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
struct Catalog {
    #[serde(default)]
    items: Vec<Bot>,
    #[serde(default)]
    tools: Vec<Tool>,
    #[serde(default)]
    runtimes: Vec<String>,
    #[serde(default)]
    connections: Vec<ConnectionChoice>,
    #[serde(default)]
    skills: Vec<Skill>,
    #[serde(default)]
    runbooks: Vec<Runbook>,
    #[serde(default)]
    connectors: Vec<Connector>,
}

impl Catalog {
    fn preset(&self) -> Config {
        let mut tools: Vec<_> = self
            .tools
            .iter()
            .filter(|tool| {
                matches!(
                    tool.id.as_str(),
                    "system.health.read" | "metrics.read" | "disk.usage.read"
                )
            })
            .map(|tool| tool.id.clone())
            .collect();
        if tools.is_empty()
            && let Some(tool) = self.tools.iter().find(|t| t.id != CONNECTIONS_TOOL)
        {
            tools.push(tool.id.clone());
        }
        let runtime = if self.runtimes.iter().any(|r| r == "local") {
            "local".into()
        } else {
            self.runtimes
                .first()
                .cloned()
                .unwrap_or_else(|| "local".into())
        };
        Config {
            name: t!("platform6_bot_preset"),
            description: String::new(),
            enabled: true,
            runtime,
            connection_id: None,
            tools,
            connection_ids: Vec::new(),
            instructions: String::new(),
            skills: Vec::new(),
            memory_enabled: true,
            max_tool_calls: default_max_tool_calls(),
        }
    }

    fn available(&self, config: &Config) -> bool {
        !config.tools.is_empty()
            && self.runtimes.contains(&config.runtime)
            && (config.runtime != "llm"
                || self
                    .connections
                    .iter()
                    .any(|c| c.kind == "llm" && Some(c.id) == config.connection_id))
            && config
                .tools
                .iter()
                .all(|id| self.tools.iter().any(|t| &t.id == id))
            && config
                .skills
                .iter()
                .all(|id| self.skills.iter().any(|s| &s.id == id))
            && (!has_connections(&config.tools)
                || (!config.connection_ids.is_empty()
                    && config.connection_ids.iter().all(|id| {
                        self.connections
                            .iter()
                            .any(|c| c.kind != "llm" && c.id == *id)
                    })))
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct Session {
    id: i64,
    bot_id: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    run_count: i64,
    #[serde(default)]
    last_run_status: Option<String>,
}

#[derive(Deserialize)]
struct SessionList {
    items: Vec<Session>,
}

#[derive(Deserialize)]
struct History {
    session: Session,
    runs: Vec<Run>,
}

#[derive(Deserialize, PartialEq)]
struct Event {
    kind: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    at: i64,
    #[serde(default)]
    tool_id: String,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize, PartialEq)]
struct ToolCall {
    tool_id: String,
    #[serde(default)]
    classification: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    alert: String,
    #[serde(default)]
    evidence: Vec<String>,
    #[serde(default)]
    started_at: i64,
    #[serde(default)]
    finished_at: Option<i64>,
}

#[derive(Deserialize, PartialEq)]
struct Disclosure {
    kind: String,
    tool_id: String,
    prompt: String,
    params: String,
    connection_id: Option<i64>,
    expires_at: i64,
}

#[derive(Deserialize, PartialEq)]
struct Run {
    id: i64,
    session_id: i64,
    bot_id: i64,
    status: String,
    content: String,
    #[serde(default)]
    output: String,
    #[serde(default)]
    destination: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    finished_at: Option<i64>,
    #[serde(default)]
    trigger: String,
    #[serde(default)]
    trigger_id: Option<i64>,
    #[serde(default)]
    retry_of: Option<i64>,
    #[serde(default)]
    skill_id: String,
    #[serde(default)]
    approval_id: Option<i64>,
    #[serde(default)]
    events: Vec<Event>,
    #[serde(default)]
    tool_calls: Vec<ToolCall>,
    #[serde(default)]
    tools: Vec<String>,
    approval: Option<Disclosure>,
}

impl Run {
    fn pending(&self) -> bool {
        matches!(self.status.as_str(), "running" | "queued")
    }

    fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "running" | "queued" | "waiting_approval"
        )
    }

    fn retryable(&self) -> bool {
        !self.webhook()
            && matches!(
                self.status.as_str(),
                "failed" | "cancelled" | "needs_attention" | "succeeded"
            )
    }

    fn webhook(&self) -> bool {
        self.events.iter().any(|e| e.kind == "webhook")
    }

    fn belongs_to(&self, bot: Option<i64>, session: Option<&Session>) -> bool {
        bot == Some(self.bot_id)
            && session.is_some_and(|s| s.bot_id == self.bot_id && s.id == self.session_id)
    }

    fn can_share(&self) -> bool {
        self.status == "waiting_approval"
            && self.approval_id.is_some()
            && self
                .approval
                .as_ref()
                .is_some_and(|a| a.kind == "model_share" && !a.prompt.trim().is_empty())
            && !self.content.trim().is_empty()
            && !self.output.trim().is_empty()
            && !self.destination.trim().is_empty()
    }

    fn pending_tool_call(&self) -> Option<&ToolCall> {
        self.tool_calls
            .last()
            .filter(|call| call.status == "needs_approval")
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct Memory {
    id: i64,
    bot_id: i64,
    #[serde(default)]
    session_id: Option<i64>,
    #[serde(default)]
    kind: String,
    content: String,
    #[serde(default)]
    source_run_id: Option<i64>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Deserialize)]
struct MemoryList {
    items: Vec<Memory>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Trigger {
    id: i64,
    bot_id: i64,
    name: String,
    kind: String,
    enabled: bool,
    interval_secs: Option<i64>,
    #[serde(default)]
    check_ids: Vec<String>,
    condition: String,
    cooldown_secs: i64,
    #[serde(default)]
    task: String,
    last_fired_at: Option<i64>,
    next_run_at: Option<i64>,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Deserialize)]
struct TriggerList {
    items: Vec<Trigger>,
}

#[derive(Deserialize)]
struct TriggerRun {
    run_id: Option<i64>,
    skipped: Option<String>,
}

#[derive(Clone, PartialEq)]
enum Dialog {
    BotEditor(Option<Bot>),
    SessionCreate(i64),
    SessionRename(Session),
    MemoryEdit(Memory),
    TriggerEdit(Option<Trigger>),
}

/// A pure confirmation: the native alert dialog asks, and only an explicit
/// approval reaches the action it guards.
#[derive(Clone, PartialEq)]
enum ConfirmAction {
    DeleteBot(i64, String),
    DisableBot(i64, Config),
    CancelRun(i64),
    DeleteSession(Session),
    DeleteMemory(Memory),
    DeleteTrigger(Trigger),
}

#[derive(Clone)]
struct Confirmation {
    seq: u64,
    action: ConfirmAction,
    closer: DialogCloser,
}

impl PartialEq for Confirmation {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
    }
}

#[derive(Clone, Copy)]
struct Console {
    owner: Owner,
    catalog: Signal<Catalog>,
    loaded: Signal<bool>,
    bot: Signal<Option<i64>>,
    tab: Signal<&'static str>,
    sessions: Signal<Vec<Session>>,
    current: Signal<Option<Session>>,
    ready: Signal<bool>,
    runs: Signal<Vec<Rc<Run>>>,
    memories: Signal<Vec<Memory>>,
    triggers: Signal<Vec<Trigger>>,
    trigger_note: Signal<Option<(i64, String, bool)>>,
    hooks: webhooks::Panel,
    tools: Signal<Vec<String>>,
    skill: Signal<String>,
    runbook: Signal<String>,
    history_count: Signal<String>,
    share_history: Signal<bool>,
    show_history: Signal<bool>,
    session_target: Signal<Option<i64>>,
    task: Signal<String>,
    mem_content: Signal<String>,
    mem_kind: Signal<String>,
    mem_pinned: Signal<bool>,
    param_fields: Stored<Vec<(String, Signal<String>)>>,
    dialog: Signal<Option<Dialog>>,
    error: Signal<Option<String>>,
    notice: Signal<Option<String>>,
    busy: Signal<bool>,
    polling: Signal<bool>,
    revision: Signal<u64>,
    confirm_approval: Signal<Option<i64>>,
    confirm: Signal<Option<Confirmation>>,
    confirm_seq: Signal<u64>,
    tick: Signal<i64>,
}

impl Console {
    fn new() -> Self {
        let st = Self {
            owner: Owner::current(),
            catalog: signal(Catalog::default()),
            loaded: signal(false),
            bot: signal(None),
            tab: signal("work"),
            sessions: signal(Vec::new()),
            current: signal(None),
            ready: signal(false),
            runs: signal(Vec::new()),
            memories: signal(Vec::new()),
            triggers: signal(Vec::new()),
            trigger_note: signal(None),
            hooks: webhooks::Panel::new(),
            tools: signal(Vec::new()),
            skill: signal(String::new()),
            runbook: signal(String::new()),
            history_count: signal("0".into()),
            share_history: signal(false),
            show_history: signal(false),
            session_target: signal(None),
            task: signal(String::new()),
            mem_content: signal(String::new()),
            mem_kind: signal("fact".into()),
            mem_pinned: signal(false),
            param_fields: stored(Vec::new()),
            dialog: signal(None),
            error: signal(None),
            notice: signal(None),
            busy: signal(false),
            polling: signal(false),
            revision: signal(0),
            confirm_approval: signal(None),
            confirm: signal(None),
            confirm_seq: signal(0),
            tick: signal(now_secs()),
        };
        crate::command_ui::bridge_plain(st.notice, Tone::Success);
        // Leaving the page takes its native confirmation with it.
        st.owner.run(|| {
            cleanup(move || st.drop_confirm());
        });
        st
    }

    // Keep requests alive when a selector or dialog is replaced, scoped to this page.
    fn request(self, action: impl Future<Output = Result<(), String>> + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        self.revision.update(|r| *r = r.wrapping_add(1));
        crate::spawn_root(self.owner, async move {
            if let Err(error) = action.await {
                self.error.set(Some(error));
            }
            self.busy.set(false);
        });
    }

    fn refresh(self) {
        self.drop_confirm();
        self.request(async move {
            let catalog: Catalog = crate::api_get_authed(BOTS).await?;
            let id = self.bot.get_untracked();
            let selected = catalog
                .items
                .iter()
                .find(|b| Some(b.id) == id)
                .or_else(|| catalog.items.first())
                .map(|b| b.id);
            self.catalog.set(catalog);
            self.loaded.set(true);
            self.load_bot(selected).await
        });
    }

    fn reset_draft(self) {
        self.task.set(String::new());
        self.skill.set(String::new());
        self.runbook.set(String::new());
        self.history_count.set("0".into());
        self.share_history.set(false);
        self.show_history.set(false);
        self.param_fields.with(|fields| {
            for (key, value) in fields.iter() {
                if let Some((tool, name)) = key.split_once('\u{1f}') {
                    value.set(param_default(tool, name).to_owned());
                }
            }
        });
        self.select_reads();
    }

    fn select_reads(self) {
        let bot_id = self.bot.get_untracked();
        let reads = self.catalog.with_untracked(|catalog| {
            let Some(bot) = catalog.items.iter().find(|bot| Some(bot.id) == bot_id) else {
                return Vec::new();
            };
            catalog
                .tools
                .iter()
                .filter(|t| t.classification == "read" && bot.config.tools.contains(&t.id))
                .map(|t| t.id.clone())
                .collect()
        });
        self.tools.set(reads);
    }

    async fn load_bot(self, id: Option<i64>) -> Result<(), String> {
        let changed = self.bot.get_untracked() != id;
        let previous = self.current.with_untracked(|s| s.as_ref().map(|s| s.id));
        self.ready.set(false);
        self.confirm_approval.set(None);
        self.tick.set(now_secs());
        self.bot.set(id);
        self.session_target.set(None);
        self.runs.set(Vec::new());
        self.sessions.set(Vec::new());
        self.current.set(None);
        self.memories.set(Vec::new());
        self.triggers.set(Vec::new());
        self.trigger_note.set(None);
        self.hooks.switch_bot(id.unwrap_or(0));
        if id.is_some() {
            self.hooks.refresh();
        }
        if changed {
            self.mem_content.set(String::new());
            self.mem_kind.set("fact".into());
            self.mem_pinned.set(false);
        }
        self.reset_draft();
        let Some(id) = id else {
            return Ok(());
        };
        let list: SessionList = crate::api_get_authed(&format!("{BOTS}/{id}/sessions")).await?;
        let target = list
            .items
            .iter()
            .find(|s| Some(s.id) == previous)
            .or_else(|| list.items.first())
            .map(|s| s.id);
        self.sessions.set(list.items);
        if let Some(session) = target {
            self.load_session(session).await?;
        } else {
            self.runs.set(Vec::new());
            self.ready.set(true);
        }
        self.load_memory(id).await?;
        self.load_triggers(id).await?;
        Ok(())
    }

    async fn load_session(self, id: i64) -> Result<(), String> {
        let revision = self.revision.get_untracked();
        self.session_target.set(Some(id));
        self.ready.set(false);
        self.confirm_approval.set(None);
        self.tick.set(now_secs());
        self.current.set(None);
        self.runs.set(Vec::new());
        let history: History = crate::api_get_authed(&format!("{SESSIONS}/{id}")).await?;
        if revision != self.revision.get_untracked()
            || self.session_target.get_untracked() != Some(id)
        {
            return Ok(());
        }
        self.validate_history(id, &history)?;
        self.current.set(Some(history.session));
        self.runs
            .set(history.runs.into_iter().map(Rc::new).collect());
        self.ready.set(true);
        Ok(())
    }

    fn validate_history(self, id: i64, history: &History) -> Result<(), String> {
        let bot = self.bot.get_untracked();
        if history.session.id != id
            || Some(history.session.bot_id) != bot
            || !history
                .runs
                .iter()
                .all(|r| r.belongs_to(bot, Some(&history.session)))
        {
            return Err(t!("platform6_bot_validate_history"));
        }
        Ok(())
    }

    async fn load_memory(self, bot: i64) -> Result<(), String> {
        let list: MemoryList = crate::api_get_authed(&format!("{BOTS}/{bot}/memory")).await?;
        if self.bot.get_untracked() == Some(bot) {
            self.memories.set(list.items);
        }
        Ok(())
    }

    async fn load_triggers(self, bot: i64) -> Result<(), String> {
        let list: TriggerList = crate::api_get_authed(&format!("{BOTS}/{bot}/triggers")).await?;
        if self.bot.get_untracked() == Some(bot) {
            self.triggers.set(list.items);
        }
        Ok(())
    }

    async fn load_sessions_quiet(self, bot: i64) -> Result<(), String> {
        let list: SessionList = crate::api_get_authed(&format!("{BOTS}/{bot}/sessions")).await?;
        if self.bot.get_untracked() == Some(bot) {
            let current_id = self.current.with_untracked(|s| s.as_ref().map(|s| s.id));
            let current = list
                .items
                .iter()
                .find(|s| Some(s.id) == current_id)
                .cloned();
            self.sessions.set(list.items);
            if let Some(current) = current {
                self.current.set(Some(current));
            }
        }
        Ok(())
    }

    async fn sync_session(self) -> Result<(), String> {
        let revision = self.revision.get_untracked();
        let Some(id) = self.current.with_untracked(|s| s.as_ref().map(|s| s.id)) else {
            return Ok(());
        };
        let history: History = crate::api_get_authed(&format!("{SESSIONS}/{id}")).await?;
        if revision != self.revision.get_untracked()
            || self.current.with_untracked(|s| s.as_ref().map(|s| s.id)) != Some(id)
        {
            return Ok(());
        }
        self.validate_history(id, &history)?;
        self.current.set(Some(history.session));
        self.runs
            .set(history.runs.into_iter().map(Rc::new).collect());
        self.tick.set(now_secs());
        self.reconcile_confirm();
        if let Some(bot) = self.bot.get_untracked() {
            let list: SessionList =
                crate::api_get_authed(&format!("{BOTS}/{bot}/sessions")).await?;
            if revision == self.revision.get_untracked() && self.bot.get_untracked() == Some(bot) {
                let current_id = self.current.with_untracked(|s| s.as_ref().map(|s| s.id));
                let current = list
                    .items
                    .iter()
                    .find(|s| Some(s.id) == current_id)
                    .cloned();
                self.sessions.set(list.items);
                if let Some(current) = current {
                    self.current.set(Some(current));
                }
            }
        }
        Ok(())
    }

    fn refresh_session(self) {
        self.confirm_approval.set(None);
        self.tick.set(now_secs());
        self.request(async move {
            if !self.ready.get_untracked() {
                if let Some(id) = self.session_target.get_untracked() {
                    return self.load_session(id).await;
                }
                return self.load_bot(self.bot.get_untracked()).await;
            }
            self.sync_session().await
        });
    }

    fn refresh_memory(self) {
        let Some(bot) = self.bot.get_untracked() else {
            return;
        };
        self.request(async move { self.load_memory(bot).await });
    }

    fn refresh_triggers(self) {
        let Some(bot) = self.bot.get_untracked() else {
            return;
        };
        self.hooks.refresh();
        self.request(async move { self.load_triggers(bot).await });
    }

    fn set_tab(self, tab: &'static str) {
        if self.tab.get_untracked() == tab || self.busy.get_untracked() {
            return;
        }
        self.tab.set(tab);
        self.error.set(None);
        self.trigger_note.set(None);
        self.confirm_approval.set(None);
        let Some(bot) = self.bot.get_untracked() else {
            return;
        };
        self.request(async move {
            match tab {
                "memory" => self.load_memory(bot).await,
                "triggers" => {
                    self.hooks.refresh();
                    self.load_triggers(bot).await
                }
                _ => Ok(()),
            }
        });
    }

    fn save(self, id: Option<i64>, config: Config) {
        self.request(async move {
            let body = json!(config);
            let saved: Bot = match id {
                Some(id) => crate::api_put_authed(&format!("{BOTS}/{id}"), &body).await?,
                None => crate::api_post_authed(BOTS, &body).await?,
            };
            let selected = saved.id;
            self.dialog.set(None);
            self.notice.set(Some(t!("platform5_bot_saved")));
            self.catalog.update(move |catalog| {
                if let Some(bot) = catalog.items.iter_mut().find(|b| b.id == selected) {
                    *bot = saved;
                } else {
                    catalog.items.insert(0, saved);
                }
            });
            self.load_bot(Some(selected)).await
        });
    }

    fn delete_bot(self, id: i64) {
        self.request(async move {
            crate::api_delete_ok_authed(&format!("{BOTS}/{id}")).await?;
            self.dialog.set(None);
            self.notice.set(Some(t!("platform5_bot_deleted")));
            self.catalog.update(|c| c.items.retain(|b| b.id != id));
            let selected = self
                .catalog
                .with_untracked(|c| c.items.first().map(|b| b.id));
            self.load_bot(selected).await
        });
    }

    async fn create_session(self, bot: i64, title: &str) -> Result<i64, String> {
        let session: Session =
            crate::api_post_authed(&format!("{BOTS}/{bot}/sessions"), &json!({"title": title}))
                .await?;
        let id = session.id;
        self.sessions.update(|sessions| {
            if !sessions.iter().any(|s| s.id == session.id) {
                sessions.insert(0, session.clone());
            }
        });
        self.session_target.set(Some(id));
        self.current.set(Some(session));
        self.runs.set(Vec::new());
        self.ready.set(true);
        Ok(id)
    }

    fn toggle_tool(self, id: String) {
        if self.busy.get_untracked() || self.runbook.with_untracked(|v| !v.is_empty()) {
            return;
        }
        self.tools.update(move |tools| {
            if let Some(pos) = tools.iter().position(|t| t == &id) {
                tools.remove(pos);
            } else {
                tools.push(id);
            }
        });
        self.skill.set(String::new());
        self.error.set(None);
    }

    fn select_preset(self, id: String, fixed: bool) {
        self.skill
            .set(if fixed { String::new() } else { id.clone() });
        self.runbook
            .set(if fixed { id.clone() } else { String::new() });
        self.error.set(None);
        if id.is_empty() {
            self.select_reads();
        } else {
            self.tools.set(self.catalog.with_untracked(|catalog| {
                catalog
                    .skills
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.default_tools.clone())
                    .unwrap_or_default()
            }));
        }
    }

    fn param_signal(self, tool: &str, name: &str) -> Signal<String> {
        let key = format!("{tool}\u{1f}{name}");
        self.param_fields.with(|fields| {
            if let Some((_, sig)) = fields.iter().find(|(k, _)| k == &key) {
                return *sig;
            }
            // Owned by the page so the value survives tab switches and re-renders.
            let sig = self
                .owner
                .run(|| signal(param_default(tool, name).to_string()));
            fields.push((key, sig));
            sig
        })
    }

    fn param_value(&self, tool: &str, name: &str) -> String {
        let key = format!("{tool}\u{1f}{name}");
        self.param_fields.with(|fields| {
            fields
                .iter()
                .find(|(k, _)| k == &key)
                .map(|(_, sig)| sig.get_untracked())
                .unwrap_or_default()
        })
    }

    fn collect_tool_params(
        &self,
        tools: &[Tool],
        selected: &[String],
    ) -> Result<serde_json::Value, String> {
        let mut out = serde_json::Map::new();
        for tool in tools {
            if !selected.contains(&tool.id) || tool.parameters.is_empty() {
                continue;
            }
            let mut values = serde_json::Map::new();
            for param in &tool.parameters {
                let raw = self.param_value(&tool.id, &param.name);
                let trimmed = raw.trim();
                let value = if trimmed.is_empty() {
                    param_default(&tool.id, &param.name)
                } else if multiline_parameter(&param.kind, &param.name) || param.name == "subject" {
                    raw.as_str()
                } else {
                    trimmed
                };
                let label = if param.description.trim().is_empty() {
                    param.name.clone()
                } else {
                    param.description.clone()
                };
                if value.is_empty() {
                    if param.required {
                        return Err(t!(
                            "platform6_bot_collect_tool_params",
                            title = tool.title,
                            label = label
                        ));
                    }
                    continue;
                }
                if param.kind == "enum"
                    && !param.options.is_empty()
                    && !param.options.iter().any(|o| o == value)
                {
                    return Err(t!("platform6_bot_collect_tool_params_2", label = label));
                }
                values.insert(
                    param.name.clone(),
                    serde_json::Value::String(value.to_string()),
                );
            }
            if !values.is_empty() {
                out.insert(tool.id.clone(), serde_json::Value::Object(values));
            }
        }
        Ok(serde_json::Value::Object(out))
    }

    fn inspect(self, bot: i64) {
        if self.busy.get_untracked()
            || !self.ready.get_untracked()
            || self.tools.with_untracked(Vec::is_empty)
        {
            return;
        }
        if self
            .runs
            .with_untracked(|runs| runs.iter().any(|r| r.pending()))
        {
            return;
        }
        let task = self.task.get_untracked();
        let content = if task.trim().is_empty() {
            t!("platform6_bot_inspect")
        } else {
            task.trim().to_string()
        };
        if self.bot.get_untracked() != Some(bot) {
            return;
        }
        let selected = self.tools.get_untracked();
        if let Some(message) = self.selection_error() {
            self.error.set(Some(message));
            return;
        }
        let params = match self
            .catalog
            .with_untracked(|catalog| self.collect_tool_params(&catalog.tools, &selected))
        {
            Ok(params) => params,
            Err(error) => {
                self.error.set(Some(error));
                return;
            }
        };
        let runbook = self.runbook.get_untracked();
        let fixed = !runbook.is_empty();
        let skill = if fixed {
            runbook
        } else {
            self.skill.get_untracked()
        };
        let history_count = self
            .history_count
            .get_untracked()
            .parse::<u8>()
            .unwrap_or(0);
        let mut body = json!({"content": content, "tools": selected, "runbook": fixed,
            "history_count": history_count, "share_history": history_count > 0 && self.share_history.get_untracked(),
            "tool_params": params});
        if !skill.is_empty() {
            body["skill"] = json!(skill);
        }
        self.request(async move {
            let id = match self.current.with_untracked(|s| s.as_ref().map(|s| s.id)) {
                Some(id) => id,
                None => {
                    let title = t!("platform6_bot_preset");
                    self.create_session(bot, &title).await?
                }
            };
            let run: Run =
                crate::api_post_authed(&format!("{SESSIONS}/{id}/messages"), &body).await?;
            self.upsert_run(run);
            self.share_history.set(false);
            if self.task.with_untracked(|v| *v == task) {
                self.task.set(String::new());
            }
            Ok(())
        });
    }

    fn selection_error(self) -> Option<String> {
        self.catalog.with(|catalog| {
            let bot = catalog
                .items
                .iter()
                .find(|bot| Some(bot.id) == self.bot.get())?;
            let fixed = self.runbook.get();
            if !fixed.is_empty() && !bot.config.skills.contains(&fixed) {
                return Some(t!("platform6_bot_selection_error"));
            }
            self.tools.with(|tools| {
                let missing: Vec<_> = tools
                    .iter()
                    .filter(|id| !bot.config.tools.contains(id))
                    .map(|id| {
                        catalog
                            .tools
                            .iter()
                            .find(|t| t.id == *id)
                            .map_or(id.as_str(), |t| t.title.as_str())
                    })
                    .collect();
                (!missing.is_empty()).then(|| {
                    t!(
                        "platform6_bot_selection_error_2",
                        values = missing.join("、")
                    )
                })
            })
        })
    }

    fn upsert_run(self, run: Run) {
        if !self
            .current
            .with_untracked(|s| run.belongs_to(self.bot.get_untracked(), s.as_ref()))
        {
            return;
        }
        let existing = self
            .runs
            .with_untracked(|runs| runs.iter().position(|r| r.id == run.id));
        if let Some(pos) = existing {
            self.runs.update(move |runs| {
                if let Some(row) = runs.get_mut(pos) {
                    *row = Rc::new(run);
                }
            });
        } else {
            self.runs.update(move |runs| {
                let pos = runs.partition_point(|r| r.id > run.id);
                runs.insert(pos, Rc::new(run));
            });
        }
        self.tick.set(now_secs());
        self.reconcile_confirm();
    }

    fn reconcile_confirm(self) {
        let now = now_secs();
        let current = self.confirm_approval.get_untracked();
        let next = current.filter(|id| {
            self.runs.with_untracked(|runs| {
                runs.iter().any(|run| {
                    run.status == "waiting_approval"
                        && run.approval_id == Some(*id)
                        && run_approval_availability(run, now) == ApprovalAvailability::Active
                })
            })
        });
        if next != current {
            self.confirm_approval.set(next);
        }
    }

    fn request_approval_confirm(self, run_id: i64, approval_id: i64) {
        if self.busy.get_untracked() {
            return;
        }
        let now = now_secs();
        self.tick.set(now);
        let active = self.runs.with_untracked(|runs| {
            runs.iter().any(|run| {
                run.id == run_id
                    && run.approval_id == Some(approval_id)
                    && run_approval_availability(run, now) == ApprovalAvailability::Active
            })
        });
        self.confirm_approval.set(active.then_some(approval_id));
    }

    /// Takes down the one native confirmation: closes the dialog and clears
    /// the signal so any answer arriving later is ignored.
    fn drop_confirm(self) {
        let current = self.confirm.get_untracked();
        if let Some(confirm) = current {
            self.confirm.set(None);
            confirm.closer.close();
        }
    }

    /// Asks for an explicit approval of a destructive action in the
    /// platform's own alert dialog before anything is sent.
    fn request_confirm(self, action: ConfirmAction) {
        if self.busy.get_untracked() || self.confirm.get_untracked().is_some() {
            return;
        }
        let (title, description, approve) = match &action {
            ConfirmAction::DeleteBot(_, name) => (
                t!("platform6_bot_workspace_2"),
                t!("platform6_bot_bot_delete_dialog_2", name = name.as_str()),
                t!("platform6_bot_bot_delete_dialog_3"),
            ),
            ConfirmAction::DisableBot(_, config) => (
                t!("platform6_bot_disable_title"),
                t!("platform6_bot_disable_scope", name = config.name.as_str()),
                t!("platform6_bot_disable_title"),
            ),
            ConfirmAction::CancelRun(id) => (
                t!("platform6_bot_run_cancel_dialog"),
                t!("platform5_bot_cancel_run_scope", id = id),
                t!("platform5_bot_cancel_run"),
            ),
            ConfirmAction::DeleteSession(session) => (
                t!("platform6_bot_session_bar_5"),
                t!(
                    "platform6_bot_session_delete_dialog_2",
                    title = session.title.as_str()
                ),
                t!("platform6_bot_session_delete_dialog_3"),
            ),
            ConfirmAction::DeleteMemory(_) => (
                t!("platform6_bot_memory_row_8"),
                t!("platform6_bot_memory_delete_dialog_2"),
                t!("intercept.delete_confirm"),
            ),
            ConfirmAction::DeleteTrigger(trigger) => (
                t!("platform6_bot_trigger_row_5"),
                t!(
                    "platform6_bot_trigger_delete_dialog_2",
                    name = trigger.name.as_str()
                ),
                t!("intercept.delete_confirm"),
            ),
        };
        let shown = alert_dialog()
            .title(title)
            .description(description)
            .cancel("cancel", t!("common.cancel"))
            .destructive("confirm", approve)
            .close_on_escape(true)
            .show();
        let Some(closer) = shown.closer() else {
            return;
        };
        let seq = self.confirm_seq.get_untracked() + 1;
        self.confirm_seq.set(seq);
        self.confirm.set(Some(Confirmation {
            seq,
            action,
            closer,
        }));
        crate::spawn_root(self.owner, async move {
            self.answer_confirm(seq, shown.await);
        });
    }

    /// Only an explicit "confirm" answer for the still-current dialog may
    /// reach the action, which re-checks the revision before any request.
    fn answer_confirm(self, seq: u64, reply: Result<AlertDialogResult, String>) {
        let approved = reply
            .as_ref()
            .is_ok_and(|result| result.action.as_deref() == Some("confirm"));
        let current = self.confirm.get_untracked();
        if !current.as_ref().is_some_and(|confirm| confirm.seq == seq) {
            return;
        }
        self.confirm.set(None);
        if !approved {
            return;
        }
        let Some(current) = current else {
            return;
        };
        match current.action {
            ConfirmAction::DeleteBot(id, _) => self.delete_bot(id),
            ConfirmAction::DisableBot(id, config) => self.save(Some(id), config),
            ConfirmAction::CancelRun(id) => self.change_run(id, true),
            ConfirmAction::DeleteSession(session) => self.delete_session(session),
            ConfirmAction::DeleteMemory(memory) => self.delete_memory(memory),
            ConfirmAction::DeleteTrigger(trigger) => self.delete_trigger(trigger),
        }
    }

    fn delete_session(self, session: Session) {
        let id = session.id;
        self.request(async move {
            crate::api_delete_ok_authed(&format!("{SESSIONS}/{id}")).await?;
            self.dialog.set(None);
            self.notice.set(Some(t!("platform5_bot_session_deleted")));
            let was_current = self
                .current
                .with_untracked(|s| s.as_ref().is_some_and(|s| s.id == id));
            self.sessions.update(|list| list.retain(|s| s.id != id));
            if was_current {
                let next = self
                    .sessions
                    .with_untracked(|list| list.first().map(|s| s.id));
                self.reset_draft();
                self.session_target.set(None);
                self.current.set(None);
                self.runs.set(Vec::new());
                if let Some(next) = next {
                    self.load_session(next).await?;
                }
            }
            Ok(())
        });
    }

    fn delete_memory(self, memory: Memory) {
        let id = memory.id;
        self.request(async move {
            crate::api_delete_ok_authed(&format!("{MEMORY}/{id}")).await?;
            self.dialog.set(None);
            self.memories.update(|list| list.retain(|m| m.id != id));
            self.notice.set(Some(t!("platform5_bot_memory_deleted")));
            Ok(())
        });
    }

    fn delete_trigger(self, trigger: Trigger) {
        let id = trigger.id;
        self.request(async move {
            crate::api_delete_ok_authed(&format!("{TRIGGERS}/{id}")).await?;
            self.dialog.set(None);
            self.trigger_note.set(None);
            self.triggers.update(|list| list.retain(|t| t.id != id));
            self.notice.set(Some(t!("platform5_bot_trigger_deleted")));
            Ok(())
        });
    }

    fn decide_approval(self, run_id: i64, approval_id: i64, approve: bool) {
        if self.busy.get_untracked() {
            return;
        }
        let now = now_secs();
        self.tick.set(now);
        let gate = self.runs.with_untracked(|runs| {
            runs.iter()
                .find(|run| run.id == run_id && run.approval_id == Some(approval_id))
                .map(|run| {
                    check_bot_decision_gate(
                        run,
                        approval_id,
                        approve,
                        self.confirm_approval.get_untracked(),
                        now,
                    )
                })
        });
        match gate {
            Some(BotDecisionGate::Allowed) => {}
            Some(BotDecisionGate::NeedsConfirm) => {
                self.confirm_approval.set(Some(approval_id));
                return;
            }
            Some(BotDecisionGate::Blocked(availability)) => {
                self.confirm_approval.set(None);
                self.error.set(Some(
                    availability_message(availability)
                        .unwrap_or_else(|| t!("platform6_bot_decide_approval")),
                ));
                return;
            }
            None => {
                self.confirm_approval.set(None);
                return;
            }
        }
        self.confirm_approval.set(None);
        let path = if approve {
            format!("{APPROVALS}/{approval_id}/approve")
        } else {
            format!("{APPROVALS}/{approval_id}/deny")
        };
        self.request(async move {
            let run: Run = crate::api_post_authed(&path, &json!({})).await?;
            self.upsert_run(run);
            self.notice.set(Some(t!("platform5_bot_approval_updated")));
            Ok(())
        });
    }

    fn change_run(self, id: i64, cancel: bool) {
        self.request(async move {
            let action = if cancel { "cancel" } else { "retry" };
            let run: Run =
                crate::api_post_authed(&format!("{RUNS}/{id}/{action}"), &json!({})).await?;
            self.upsert_run(run);
            if cancel {
                self.dialog.set(None);
                self.notice.set(Some(t!("platform5_bot_run_canceled")));
            } else {
                self.notice.set(Some(t!("platform5_bot_run_restarted")));
            }
            Ok(())
        });
    }

    fn poll(self) {
        let has_approval = self
            .runs
            .with_untracked(|runs| runs.iter().any(|run| run.status == "waiting_approval"))
            || self.confirm_approval.get_untracked().is_some();
        if has_approval {
            self.tick.set(now_secs());
            self.reconcile_confirm();
        }
        if !self.ready.get_untracked()
            || self.busy.get_untracked()
            || self.polling.get_untracked()
            || self.dialog.with_untracked(Option::is_some)
            || self.error.with_untracked(Option::is_some)
        {
            return;
        }
        let pending = self.runs.with_untracked(|runs| poll_targets(runs));
        if pending.is_empty() {
            return;
        }
        self.polling.set(true);
        let revision = self.revision.get_untracked();
        let owner = self.owner;
        crate::spawn_root(owner, async move {
            let mut finished = false;
            for id in pending {
                let result = crate::api_get_authed::<Run>(&format!("{RUNS}/{id}")).await;
                // A user action (including switching away and back) supersedes this poll.
                if revision != self.revision.get_untracked() {
                    break;
                }
                match result {
                    Ok(run) => {
                        if !run.active() {
                            finished = true;
                        }
                        self.upsert_run(run);
                    }
                    Err(error) => {
                        self.error.set(Some(error));
                        break;
                    }
                }
            }
            if finished
                && revision == self.revision.get_untracked()
                && let Err(error) = self.sync_session().await
                && revision == self.revision.get_untracked()
            {
                self.error.set(Some(error));
            }
            self.polling.set(false);
        });
    }

    fn upsert_memory(self, memory: Memory) {
        self.memories.update(move |list| {
            if let Some(pos) = list.iter().position(|m| m.id == memory.id) {
                list[pos] = memory;
            } else {
                list.push(memory);
            }
            list.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| b.id.cmp(&a.id)));
        });
    }

    fn add_memory(self) {
        let content = self.mem_content.get_untracked().trim().to_string();
        if content.is_empty() {
            self.error.set(Some(t!("platform6_bot_add_memory_error")));
            return;
        }
        if content.chars().count() > 2000 {
            self.error.set(Some(t!("platform6_bot_add_memory_error_2")));
            return;
        }
        let Some(bot) = self.bot.get_untracked() else {
            return;
        };
        let kind = self.mem_kind.get_untracked();
        let pinned = self.mem_pinned.get_untracked();
        self.request(async move {
            let saved: Memory = crate::api_post_authed(
                &format!("{BOTS}/{bot}/memory"),
                &json!({"content": content, "kind": kind, "pinned": pinned}),
            )
            .await?;
            self.upsert_memory(saved);
            self.mem_content.set(String::new());
            self.mem_pinned.set(false);
            self.notice.set(Some(t!("platform5_bot_memory_saved")));
            Ok(())
        });
    }

    fn toggle_memory(self, id: i64, pinned: bool) {
        self.request(async move {
            let saved: Memory =
                crate::api_put_authed(&format!("{MEMORY}/{id}"), &json!({"pinned": !pinned}))
                    .await?;
            self.upsert_memory(saved);
            self.notice.set(Some(t!("platform5_bot_memory_saved")));
            Ok(())
        });
    }

    fn upsert_trigger(self, trigger: Trigger) {
        self.triggers.update(move |list| {
            if let Some(pos) = list.iter().position(|t| t.id == trigger.id) {
                list[pos] = trigger;
            } else {
                list.push(trigger);
            }
            list.sort_by_key(|t| t.id);
        });
    }

    fn toggle_trigger(self, trigger: Trigger) {
        let body = trigger_payload(
            &trigger.name,
            &trigger.kind,
            !trigger.enabled,
            trigger.interval_secs,
            &trigger.check_ids,
            &trigger.condition,
            trigger.cooldown_secs,
            &trigger.task,
        );
        let id = trigger.id;
        self.request(async move {
            let saved: Trigger = crate::api_put_authed(&format!("{TRIGGERS}/{id}"), &body).await?;
            self.upsert_trigger(saved);
            self.trigger_note.set(None);
            self.notice.set(Some(t!("platform5_bot_trigger_saved")));
            Ok(())
        });
    }

    fn run_trigger(self, id: i64) {
        self.request(async move {
            let result: TriggerRun =
                crate::api_post_authed(&format!("{TRIGGERS}/{id}/run"), &json!({})).await?;
            let (message, ok) = match (result.run_id, result.skipped) {
                (Some(run_id), _) => (t!("platform6_bot_run_trigger", run_id = run_id), true),
                (None, Some(reason)) => (t!("platform6_bot_run_trigger_2", reason = reason), false),
                (None, None) => (t!("platform6_bot_run_trigger_3"), false),
            };
            self.trigger_note.set(Some((id, message, ok)));
            if let Some(bot) = self.bot.get_untracked() {
                self.load_triggers(bot).await?;
                self.load_sessions_quiet(bot).await?;
            }
            Ok(())
        });
    }

    fn show(self, dialog: Dialog) {
        if !self.busy.get_untracked() {
            self.error.set(None);
            self.notice.set(None);
            self.dialog.set(Some(dialog));
        }
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.dialog.set(None);
            self.error.set(None);
        }
    }
}

fn poll_targets(runs: &[Rc<Run>]) -> Vec<i64> {
    runs.iter()
        .filter(|run| run.active())
        .map(|run| run.id)
        .collect()
}

fn has_connections(tools: &[String]) -> bool {
    tools.iter().any(|id| id == CONNECTIONS_TOOL)
}

fn multiline_parameter(kind: &str, name: &str) -> bool {
    matches!(kind, "text" | "multiline")
        || matches!(
            name,
            "body" | "body_text" | "message" | "content" | "prompt" | "task"
        )
}

fn param_default(tool: &str, name: &str) -> &'static str {
    if tool == "backup.create" && name == "kind" {
        "system"
    } else {
        ""
    }
}

fn runtime_label(runtime: &str) -> String {
    match runtime {
        "local" => t!("platform6_bot_runtime_label_local"),
        "llm" => t!("platform6_bot_runtime_label_llm"),
        other => t!("platform6_bot_runtime_label", other = other),
    }
}

fn memory_kind_label(kind: &str) -> String {
    match kind {
        "fact" => t!("platform6_bot_memory_kind_label_fact"),
        "preference" => t!("platform6_bot_memory_kind_label_preference"),
        "summary" => t!("platform6_bot_memory_kind_label_summary"),
        "instruction" => t!("platform6_bot_memory_kind_label_instruction"),
        _ => t!("platform6_bot_memory_kind_label"),
    }
}

fn memory_kind_tone(kind: &str) -> Tone {
    match kind {
        "fact" | "preference" | "summary" | "instruction" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn trigger_kind_label(kind: &str) -> String {
    match kind {
        "interval" => t!("platform6_bot_trigger_kind_label_interval"),
        "health" => t!("platform6_bot_trigger_kind_label_health"),
        _ => t!("platform6_unknown"),
    }
}

fn condition_label(condition: &str) -> String {
    match condition {
        "any_critical" => t!("platform6_bot_condition_label_any_critical"),
        _ => t!("platform6_bot_condition_label"),
    }
}

fn duration_label(secs: i64) -> String {
    if secs >= 3600 && secs % 3600 == 0 {
        t!("platform6_bot_duration_label", value = secs / 3600)
    } else if secs >= 60 && secs % 60 == 0 {
        t!("platform6_bot_duration_label_2", value = secs / 60)
    } else {
        t!("platform6_bot_duration_label_3", secs = secs)
    }
}

fn call_status(status: &str) -> (String, Tone) {
    match status {
        "succeeded" => (t!("rbac.login_result_success"), Tone::Success),
        "failed" => (t!("platform6_status_failed"), Tone::Danger),
        "unknown" => (t!("platform6_unknown"), Tone::Muted),
        "needs_approval" => (
            t!("platform6_agents_merge_status_label_awaiting_approval"),
            Tone::Warning,
        ),
        "denied" => (t!("platform6_status_denied"), Tone::Danger),
        "cancelled" => (t!("platform6_status_canceled"), Tone::Muted),
        "running" => (t!("platform6_status_running"), Tone::Success),
        _ => (t!("platform6_unknown"), Tone::Muted),
    }
}

fn event_label(kind: &str) -> String {
    match kind {
        "step" => t!("platform6_bot_event_label_step"),
        "tool_result" => t!("platform6_bot_event_label_tool_result"),
        "runbook" => t!("platform6_bot_event_label_runbook"),
        "share_history" => t!("platform6_bot_event_label_share_history"),
        "summary" => t!("platform6_bot_event_label_summary"),
        "webhook" => "Webhook".into(),
        "cancelled" => t!("common.cancel"),
        "approval_invalid" => t!("platform6_bot_event_label_approval_invalid"),
        "denied" => t!("intercept.deny"),
        "approval" => t!("platform6_bot_event_label_approval"),
        "approval_decision" => t!("platform6_bot_event_label_approval_decision"),
        "tool" => t!("platform6_approval_pending_card_8"),
        "memory" => t!("platform6_bot_memory_kind_label"),
        "error" => t!("platform6_bot_event_label_error"),
        "info" => t!("platform6_bot_event_label_info"),
        "" => t!("platform6_bot_event_label"),
        other => other.to_string(),
    }
}

fn trigger_label(run: &Run) -> String {
    if run.webhook() {
        return t!("platform6_bot_trigger_label");
    }
    if let Some(old) = run.retry_of {
        return t!("platform6_bot_trigger_label_2", old = old);
    }
    match run.trigger.as_str() {
        "schedule" => t!("platform6_bot_trigger_label_schedule"),
        "health" => t!("platform6_bot_trigger_label_health"),
        "manual" | "" => t!("platform6_bot_trigger_label_3"),
        other => other.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn trigger_payload(
    name: &str,
    kind: &str,
    enabled: bool,
    interval_secs: Option<i64>,
    check_ids: &[String],
    condition: &str,
    cooldown_secs: i64,
    task: &str,
) -> serde_json::Value {
    json!({
        "name": name,
        "kind": kind,
        "enabled": enabled,
        "interval_secs": interval_secs,
        "check_ids": check_ids,
        "condition": condition,
        "cooldown_secs": cooldown_secs,
        "task": task,
    })
}

fn trigger_summary(trigger: &Trigger, catalog: &Catalog) -> String {
    match trigger.kind.as_str() {
        "interval" => t!(
            "platform6_bot_trigger_summary_interval",
            value = duration_label(trigger.interval_secs.unwrap_or(0))
        ),
        "health" => {
            let names: Vec<String> = trigger
                .check_ids
                .iter()
                .map(|id| {
                    catalog
                        .tools
                        .iter()
                        .find(|tool| &tool.id == id)
                        .map(|tool| tool.title.clone())
                        .unwrap_or_else(|| id.clone())
                })
                .collect();
            t!(
                "platform6_bot_trigger_summary",
                count = trigger.check_ids.len(),
                values = names.join("、"),
                value = condition_label(&trigger.condition)
            )
        }
        _ => String::new(),
    }
}

fn grouped_tools(catalog: &Catalog) -> Vec<(String, String, Vec<&Tool>)> {
    let mut order: Vec<(String, String)> = catalog
        .connectors
        .iter()
        .map(|c| (c.id.clone(), c.name.clone()))
        .collect();
    for tool in &catalog.tools {
        if !order.iter().any(|(id, _)| id == &tool.connector) {
            let name = if tool.connector.is_empty() {
                t!("platform6_bot_grouped_tools")
            } else {
                tool.connector.clone()
            };
            order.push((tool.connector.clone(), name));
        }
    }
    order
        .into_iter()
        .filter_map(|(id, name)| {
            let tools: Vec<&Tool> = catalog.tools.iter().filter(|t| t.connector == id).collect();
            (!tools.is_empty()).then_some((id, name, tools))
        })
        .collect()
}

fn health_checks(catalog: &Catalog) -> Vec<(String, String)> {
    catalog
        .tools
        .iter()
        .filter(|tool| HEALTH_CHECKS.contains(&tool.id.as_str()) && !is_write(tool))
        .map(|tool| (tool.id.clone(), tool.title.clone()))
        .collect()
}

/// One tab of a native tab list, styled from theme tokens only.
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

/// One chip of a native toggle group: pressed state and label from the app,
/// no look beyond theme tokens.
fn toggle_chip(
    label: String,
    pressed: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    toggle()
        .pressed(pressed)
        .h(px(24.0))
        .px(px(9.0))
        .flex_row()
        .items_center()
        .rounded(px(12.0))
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
        .on_change(move |_pressed: &bool| on_press())
        .child(
            text(label)
                .text_size(px(11.0))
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

/// Native numeric field with a 1-unit step; range checks stay in app
/// validation so an out-of-range draft is reported instead of clamped.
fn number_field(
    label: String,
    value: Signal<Option<f64>>,
    disabled: impl Fn() -> bool + Copy + 'static,
    hint: Option<String>,
) -> View {
    field_group(
        label.clone(),
        number_input()
            .w_full()
            .h(px(32.0))
            .app_class("flex-row items-center rounded-md border border-input bg-background disabled:opacity-50")
            .input_class("flex-1 text-center text-foreground text-sm")
            .input_style(|s| s.h(px(30.0)))
            .accessibility_label(label)
            .step(1.0)
            .decrement_button(td("−"))
            .increment_button(td("+"))
            .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .disabled(disabled)
            .value(move || value.get())
            .on_change(move |v: &Option<f64>| value.set(*v)),
        hint,
    )
}
fn column() -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
}

fn check_indicator(checked: impl Fn() -> bool + Copy + 'static) -> View {
    view()
        .w(px(16.0))
        .h(px(16.0))
        .flex_none()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(move || theme().input)
        .rounded(px(4.0))
        .bg(move || {
            if checked() {
                theme().primary
            } else {
                theme().background
            }
        })
        .child(when(checked, || {
            ui_icon(Icon::Check, 13.0).text_color(move || theme().primary_foreground)
        }))
}

fn check_row_with(
    checked: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(bool) + 'static,
    label: View,
) -> View {
    view().w_full().min_w(px(0.0)).child(
        checkbox()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .checked(checked)
            .disabled(disabled)
            .on_change(move |value: &bool| on_change(*value))
            .child(check_indicator(checked))
            .child(view().flex_1().min_w(px(0.0)).child(label)),
    )
}

fn check_row(
    label: impl IntoReactive<SharedString> + 'static,
    checked: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(bool) + 'static,
) -> View {
    check_row_with(checked, disabled, on_change, paragraph(label))
}

fn toggle_string(selected: Signal<Vec<String>>, key: Signal<String>, on: bool) {
    key.with_untracked(|id| {
        selected.update(|items| {
            if on {
                if !items.iter().any(|v| v == id) {
                    items.push(id.clone());
                }
            } else {
                items.retain(|v| v != id);
            }
        });
    });
}

fn account_choice(id: i64, title: String, selected: Signal<Vec<i64>>, busy: Signal<bool>) -> View {
    form_cell(check_row(
        title,
        move || selected.with(|ids| ids.contains(&id)),
        move || busy.get(),
        move |on| {
            selected.update(|ids| {
                if on {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                } else {
                    ids.retain(|v| *v != id);
                }
            });
        },
    ))
}

pub(crate) fn page(wide: Memo<bool>) -> impl IntoElement {
    let st = Console::new();
    st.refresh();
    set_interval(Duration::from_millis(1200), move || st.poll());
    let controls = toolbar(
        action_group().child(dynamic(move || {
            if !st.loaded.get() {
                return None;
            }
            let count = st.catalog.with(|c| c.items.len());
            let enabled = st
                .catalog
                .with(|c| c.items.iter().filter(|b| b.config.enabled).count());
            Some(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(status_badge(format!("Bot {count}"), || Tone::Info))
                    .child(status_badge(
                        t!("platform6_bot_page", enabled = enabled),
                        || Tone::Success,
                    ))
                    .child(status_badge(
                        t!(
                            "platform6_bot_page_2",
                            count = count.saturating_sub(enabled)
                        ),
                        || Tone::Danger,
                    ))
                    .into_element(),
            )
        })),
        action_group()
            .child(button_secondary_state(
                t!("platform6_bot_page_3"),
                move || st.busy.get(),
                move || crate::navigate("connections"),
            ))
            .child(
                icon_button(
                    Icon::Refresh,
                    t!("platform6_bot_page_4"),
                    || false,
                    move || st.busy.get(),
                    move || st.refresh(),
                )
                .disabled(move || st.busy.get())
                .tooltip(text_tooltip(t!("platform6_bot_page_4"))),
            )
            .child(button_primary_state(
                t!("platform6_bot_page_5"),
                move || st.busy.get(),
                move || st.show(Dialog::BotEditor(None)),
            )),
    );
    let body = column()
        .gap(px(PAGE_GAP))
        .child(controls)
        .child(dynamic(move || {
            st.notice
                .get()
                .map(|notice| inline_alert(notice, || Tone::Success))
        }))
        .child(when(
            move || st.loaded.get() && st.busy.get() && st.dialog.with(Option::is_none),
            || status_badge(t!("infra4_processing"), || Tone::Info),
        ))
        .child(dynamic(move || {
            if st.dialog.get().is_some() {
                return None;
            }
            st.error.get().map(|message| {
                column()
                    .gap(px(6.0))
                    .child(error_state(message))
                    .child(action_group().child(button_secondary_state(
                        t!("platform6_bot_page_6"),
                        move || st.busy.get(),
                        move || {
                            if st.loaded.get_untracked() && st.bot.get_untracked().is_some() {
                                match st.tab.get_untracked() {
                                    "work" => st.refresh_session(),
                                    "memory" => st.refresh_memory(),
                                    "triggers" => st.refresh_triggers(),
                                    _ => st.refresh(),
                                }
                            } else {
                                st.refresh();
                            }
                        },
                    )))
            })
        }))
        .child(dynamic(move || {
            if !st.loaded.get() {
                return when(
                    move || st.busy.get(),
                    || loading_state(t!("platform6_bot_page_7")),
                )
                .into_element();
            }
            st.catalog.with(|catalog| {
                let selected = st.bot.get();
                let Some(bot) = catalog.items.iter().find(|b| Some(b.id) == selected) else {
                    return empty_state(
                        t!("platform6_bot_page_8"),
                        Some(t!("platform6_bot_page_9")),
                        Some(
                            button_primary_state(
                                t!("platform6_bot_page_10"),
                                move || st.busy.get(),
                                move || st.show(Dialog::BotEditor(None)),
                            )
                            .into_element(),
                        ),
                    )
                    .into_element();
                };
                workspace(st, wide, catalog, bot).into_element()
            })
        }));
    page_shell(body).child(dynamic(move || {
        st.dialog.get().map(|dialog| match dialog {
            Dialog::BotEditor(bot) => bot_editor(st, bot).into_element(),
            Dialog::SessionCreate(bot) => session_create_dialog(st, bot).into_element(),
            Dialog::SessionRename(session) => session_rename_dialog(st, session).into_element(),
            Dialog::MemoryEdit(memory) => memory_editor(st, memory).into_element(),
            Dialog::TriggerEdit(trigger) => {
                let checks = st.catalog.with_untracked(health_checks);
                trigger_editor(st, trigger, checks).into_element()
            }
        })
    }))
}

fn workspace(st: Console, wide: Memo<bool>, catalog: &Catalog, bot: &Bot) -> View {
    let id = bot.id;
    let enabled = bot.config.enabled;
    let busy = move || st.busy.get();
    let edit_bot = bot.clone();
    let name = bot.config.name.clone();
    let mut toggled = bot.config.clone();
    toggled.enabled = !enabled;
    let toggle = if enabled {
        button_danger_outline(t!("mail.disabled"), busy, move || {
            st.request_confirm(ConfirmAction::DisableBot(id, toggled.clone()))
        })
    } else {
        button_secondary_state(t!("mail.enabled"), busy, move || {
            st.save(Some(id), toggled.clone())
        })
    };
    let actions = action_group()
        .max_w_full()
        .child(toggle)
        .child(button_secondary_state(
            t!("platform6_bot_workspace"),
            busy,
            move || st.show(Dialog::BotEditor(Some(edit_bot.clone()))),
        ))
        .child(button_danger_outline(
            t!("platform6_bot_workspace_2"),
            busy,
            move || st.request_confirm(ConfirmAction::DeleteBot(id, name.clone())),
        ));
    let tone = if enabled { Tone::Success } else { Tone::Danger };
    let mut body = column().gap(px(SECTION_GAP));
    body = body.child(
        form_grid().child(form_cell(choice_field(
            t!("platform6_bot_workspace_3"),
            signal(id.to_string()),
            catalog
                .items
                .iter()
                .map(|b| {
                    SelectItem::new(b.id.to_string(), format!("{} · #{}", b.config.name, b.id))
                })
                .collect(),
            busy,
            move |value| {
                if let Ok(next) = value.parse()
                    && st.bot.with_untracked(|b| *b) != Some(next)
                {
                    st.request(async move { st.load_bot(Some(next)).await });
                }
            },
        ))),
    );
    body = body.child(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(4.0))
            .child(toolbar(
                action_group()
                    .max_w_full()
                    .child(status_badge(
                        if enabled {
                            t!("intercept.enabled")
                        } else {
                            t!("intercept.disabled")
                        },
                        move || tone,
                    ))
                    .child(status_badge(runtime_label(&bot.config.runtime), || {
                        Tone::Info
                    }))
                    .child(td_muted(nsh_core::t!(
                        "pages.bots.budget_summary",
                        count = bot.config.max_tool_calls
                    ))),
                actions,
            )),
    );
    if !bot.config.description.trim().is_empty() {
        body = body.child(muted_text(bot.config.description.clone()));
    }
    if !bot.config.memory_enabled {
        body = body.child(
            action_group()
                .child(status_badge(t!("platform6_bot_workspace_4"), || {
                    Tone::Danger
                }))
                .child(td_muted(t!("platform6_bot_workspace_5"))),
        );
    }
    let tabs = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(t!("pages.bots.views_label"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(view_tab(
            t!("platform6_bot_workspace_6"),
            move || st.tab.get() == "work",
            move || st.set_tab("work"),
        ))
        .child(view_tab(
            t!("platform6_bot_memory_kind_label"),
            move || st.tab.get() == "memory",
            move || st.set_tab("memory"),
        ))
        .child(view_tab(
            t!("platform6_bot_workspace_7"),
            move || st.tab.get() == "triggers",
            move || st.set_tab("triggers"),
        ));
    let work_catalog = catalog.clone();
    let work_bot = bot.clone();
    let content = dynamic(move || match st.tab.get() {
        "memory" => memory_view(st).into_element(),
        "triggers" => triggers_view(st, wide, &work_catalog).into_element(),
        _ => work_view(st, wide, &work_catalog, &work_bot).into_element(),
    });
    body.child(tabs).child(content)
}

fn work_view(st: Console, wide: Memo<bool>, catalog: &Catalog, bot: &Bot) -> View {
    let enabled = bot.config.enabled;
    let valid = catalog.available(&bot.config);
    let mut body = column().gap(px(SECTION_GAP)).child(session_bar(st, bot));
    if !enabled {
        body = body.child(inline_alert(t!("platform6_bot_work_view"), || Tone::Muted));
    } else if !valid {
        body = body.child(inline_alert(t!("platform6_bot_work_view_2"), || {
            Tone::Warning
        }));
    } else {
        let work_catalog = catalog.clone();
        let work_bot = bot.clone();
        body = body.child(when(
            move || {
                st.ready.get()
                    && !st
                        .runs
                        .with(|runs| runs.first().is_some_and(|r| r.webhook()))
            },
            move || composer(st, wide, &work_catalog, &work_bot),
        ));
    }
    body = body
        .child(when(
            move || !st.ready.get() && st.busy.get(),
            || loading_state(t!("platform6_bot_work_view_3")),
        ))
        .child(when(move || st.ready.get(), move || history(st, wide)));
    body
}

fn session_bar(st: Console, bot: &Bot) -> View {
    let bot_id = bot.id;
    let enabled = bot.config.enabled;
    let busy = move || st.busy.get();
    let selector = dynamic(move || {
        let sessions = st.sessions.get();
        if sessions.is_empty() {
            return Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .child(td_muted(t!("platform6_bot_session_bar"))),
            );
        }
        let selected = st.session_target.get().unwrap_or(sessions[0].id);
        Some(form_cell(choice_field(
            t!("platform6_bot_session_bar_2"),
            signal(selected.to_string()),
            sessions
                .iter()
                .map(|s| SelectItem::new(s.id.to_string(), format!("{} · #{}", s.title, s.id)))
                .collect(),
            move || st.busy.get(),
            move |value| {
                if let Ok(next) = value.parse()
                    && st.current.with_untracked(|s| s.as_ref().map(|s| s.id)) != Some(next)
                {
                    st.request(async move {
                        st.reset_draft();
                        st.load_session(next).await
                    });
                }
            },
        )))
    });
    let actions = action_group()
        .max_w_full()
        .child(button_secondary_state(
            t!("platform6_bot_session_bar_3"),
            move || busy() || !enabled,
            move || st.show(Dialog::SessionCreate(bot_id)),
        ))
        .child(button_secondary_state(
            t!("platform6_bot_session_bar_4"),
            move || busy() || st.current.with(Option::is_none),
            move || {
                if let Some(session) = st.current.get_untracked() {
                    st.show(Dialog::SessionRename(session));
                }
            },
        ))
        .child(button_danger_outline(
            t!("platform6_bot_session_bar_5"),
            move || busy() || st.current.with(Option::is_none),
            move || {
                if let Some(session) = st.current.get_untracked() {
                    st.request_confirm(ConfirmAction::DeleteSession(session));
                }
            },
        ))
        .child(icon_button(
            Icon::Refresh,
            t!("platform6_bot_session_bar_6"),
            || false,
            busy,
            move || st.refresh_session(),
        ));
    let meta = dynamic(move || {
        let session = st.current.get()?;
        let mut row = view().w_full().min_w(px(0.0)).flex_col().gap(px(2.0));
        if !session.summary.trim().is_empty() {
            row = row.child(muted_text(session.summary.clone()));
        }
        let mut info = action_group()
            .max_w_full()
            .child(status_badge(format!("#{}", session.id), || Tone::Muted))
            .child(status_badge(
                t!("platform6_bot_session_bar_7", run_count = session.run_count),
                || Tone::Info,
            ));
        if let Some(status) = &session.last_run_status {
            let (label, tone) = run_status(status);
            info = info.child(status_badge(
                t!("platform6_bot_session_bar_8", label = label),
                move || tone,
            ));
        }
        Some(row.child(info).into_element())
    });
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(toolbar(form_grid().w_full().child(selector), actions))
        .child(meta)
}

fn tool_picker(st: Console, bot_id: i64) -> View {
    st.catalog.with_untracked(|catalog| {
        let mut groups = column().gap(px(6.0));
        let Some(bot) = catalog.items.iter().find(|b| b.id == bot_id) else {
            return groups;
        };
        for (_, name, tools) in grouped_tools(catalog) {
            let mut chips: Vec<AnyElement> = Vec::new();
            let mut any = false;
            for tool in tools
                .into_iter()
                .filter(|t| bot.config.tools.contains(&t.id))
            {
                any = true;
                let key = signal(tool.id.clone());
                let label = if is_write(tool) {
                    format!(
                        "{} · {}",
                        tool.title,
                        classification_view(&tool.classification).0
                    )
                } else {
                    tool.title.clone()
                };
                chips.push(
                    toggle_chip(
                        label,
                        move || key.with(|id| st.tools.with(|tools| tools.contains(id))),
                        move || st.toggle_tool(key.get_untracked()),
                    )
                    .into_element(),
                );
            }
            if any {
                groups = groups.child(
                    column().gap(px(4.0)).child(td_muted(name)).child(
                        toggle_group()
                            .axis(Some(nsh_core::geometry::Axis::Horizontal))
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(chips),
                    ),
                );
            }
        }
        groups
    })
}

fn composer(st: Console, wide: Memo<bool>, catalog: &Catalog, bot: &Bot) -> View {
    let id = bot.id;
    let local = bot.config.runtime == "local";
    let mut body = column().gap(px(8.0));
    let mut books = vec![SelectItem::new("", t!("platform6_bot_composer"))];
    books.extend(catalog.runbooks.iter().map(|book| {
        SelectItem::new(
            book.id.clone(),
            if book.id == "full_inspection" {
                t!("platform6_bot_composer_2")
            } else {
                book.title.clone()
            },
        )
    }));
    let mut presets = form_grid().child(form_cell(choice_field(
        t!("platform6_bot_composer_3"),
        st.runbook,
        books,
        move || st.busy.get(),
        move |id| st.select_preset(id, true),
    )));
    let skill_items: Vec<SelectItem> = bot
        .config
        .skills
        .iter()
        .filter_map(|id| catalog.skills.iter().find(|s| &s.id == id))
        .map(|s| {
            let desc = if s.description.trim().is_empty() {
                s.title.clone()
            } else {
                format!("{} · {}", s.title, s.description)
            };
            SelectItem::new(s.id.clone(), desc)
        })
        .collect();
    if !skill_items.is_empty() {
        let mut items = vec![SelectItem::new("", t!("platform6_bot_composer_4"))];
        items.extend(skill_items);
        presets = presets.child(form_cell(choice_field(
            t!("platform6_bot_composer_5"),
            st.skill,
            items,
            move || st.busy.get() || st.runbook.with(|v| !v.is_empty()),
            move |id| st.select_preset(id, false),
        )));
    }
    body = body.child(presets).child(when(
        move || st.runbook.with(|v| !v.is_empty()),
        || paragraph(t!("platform6_bot_composer_6")),
    ));
    body = body
        .child(when(
            move || st.runbook.with(String::is_empty),
            move || field_group(t!("platform6_bot_composer_7"), tool_picker(st, id), None),
        ))
        .child(dynamic(move || {
            let mut plan = column().gap(px(4.0));
            let steps = st.tools.with(|tools| {
                st.catalog.with(|catalog| {
                    tools
                        .iter()
                        .enumerate()
                        .map(|(i, id)| {
                            let title = catalog
                                .tools
                                .iter()
                                .find(|t| &t.id == id)
                                .map_or(id.as_str(), |t| t.title.as_str());
                            format!("{}. {title}", i + 1)
                        })
                        .collect::<Vec<_>>()
                        .join(" → ")
                })
            });
            if !steps.is_empty() {
                plan = plan.child(paragraph(steps));
            }
            if let Some(message) = st.selection_error() {
                plan = plan.child(inline_alert(message, || Tone::Warning));
            }
            plan
        }));
    let param_tools: Vec<Tool> = bot
        .config
        .tools
        .iter()
        .filter_map(|id| catalog.tools.iter().find(|t| &t.id == id))
        .filter(|t| !t.parameters.is_empty())
        .cloned()
        .collect();
    if !param_tools.is_empty() {
        body = body.child(dynamic(move || {
            let selected = st.tools.get();
            let mut panel = view().w_full().min_w(px(0.0)).flex_col().gap(px(8.0));
            let mut any = false;
            for tool in param_tools.iter().filter(|t| selected.contains(&t.id)) {
                any = true;
                let (class_label, class_tone) = classification_view(&tool.classification);
                let mut grid = form_grid();
                for param in &tool.parameters {
                    let sig = st.param_signal(&tool.id, &param.name);
                    let base = if param.description.trim().is_empty() {
                        param.name.clone()
                    } else {
                        param.description.clone()
                    };
                    let label = if param.required {
                        format!("{base} *")
                    } else {
                        base
                    };
                    let control: View = if param.kind == "enum" && !param.options.is_empty() {
                        choice_field(
                            label,
                            sig,
                            param
                                .options
                                .iter()
                                .map(|o| SelectItem::new(o.clone(), o.clone()))
                                .collect(),
                            move || st.busy.get(),
                            move |value| sig.set(value),
                        )
                    } else {
                        field_group(
                            label,
                            {
                                let input =
                                    text_field(param.description.clone(), sig, move |value| {
                                        sig.set(value)
                                    });
                                if multiline_parameter(&param.kind, &param.name) {
                                    input.multiline(true).h(px(84.0))
                                } else {
                                    input
                                }
                            },
                            None,
                        )
                    };
                    grid = grid.child(form_cell(control));
                }
                panel = panel.child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(|| theme().border)
                        .bg(|| theme().background)
                        .child(
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text(tool.title.clone())
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().foreground),
                                )
                                .child(status_badge(class_label, move || class_tone))
                                .child(td_muted(if is_write(tool) {
                                    t!("platform6_bot_composer_8")
                                } else {
                                    t!("platform6_bot_composer_9")
                                })),
                        )
                        .child(grid),
                );
            }
            any.then(|| panel.into_element())
        }));
    }
    body = body
        .child(form_grid().child(form_cell(choice_field(
            t!("platform6_bot_composer_10"),
            st.history_count,
            vec![
                SelectItem::new("0", t!("platform6_bot_composer_11")),
                SelectItem::new("1", t!("platform6_bot_composer_12")),
                SelectItem::new("2", t!("platform6_bot_composer_13")),
                SelectItem::new("3", t!("platform6_bot_composer_14")),
            ],
            move || st.busy.get(),
            move |_| st.share_history.set(false),
        ))))
        .child(when(
            move || st.history_count.with(|v| v != "0"),
            move || {
                let mut info = column()
                    .gap(px(4.0))
                    .child(muted_text(t!("platform6_bot_composer_15")));
                if !local {
                    info = info.child(check_row(
                        t!("platform6_bot_composer_16"),
                        move || st.share_history.get(),
                        move || st.busy.get(),
                        move |on| st.share_history.set(on),
                    ));
                }
                info
            },
        ));
    let input = text_field(t!("platform6_bot_composer_17"), st.task, move |s| {
        st.task.set(s)
    })
    .on_submit(move |_: &str| st.inspect(id));
    let launch = button_primary_state(
        t!("platform6_bot_composer_18"),
        move || {
            st.busy.get()
                || !st.ready.get()
                || st.tools.with(Vec::is_empty)
                || st.selection_error().is_some()
                || st.runs.with(|rows| rows.iter().any(|r| r.pending()))
        },
        move || st.inspect(id),
    );
    body = body
        .child(
            form_grid()
                .items_center()
                .child(form_cell(input))
                .child(launch),
        )
        .child(when(
            move || st.ready.get() && st.current.with(Option::is_none),
            || paragraph(t!("platform6_bot_composer_19")),
        ));
    let desc = if local {
        if wide.get() {
            t!("platform6_bot_composer_20")
        } else {
            t!("platform6_bot_composer_21")
        }
    } else if wide.get() {
        t!("platform6_bot_composer_22")
    } else {
        t!("platform6_bot_composer_23")
    };
    section(
        move || {
            st.tools
                .with(|v| t!("platform6_bot_composer_24", count = v.len()))
        },
        Some(desc),
        body,
    )
}

fn history(st: Console, wide: Memo<bool>) -> View {
    column()
        .child(when(
            move || st.current.with(Option::is_none),
            || {
                empty_state(
                    t!("platform6_bot_history"),
                    Some(t!("platform6_bot_history_2")),
                    None,
                )
            },
        ))
        .child(when(
            move || st.current.with(Option::is_some) && st.runs.with(Vec::is_empty),
            || {
                empty_state(
                    t!("platform6_bot_history_3"),
                    Some(t!("platform6_bot_history_4")),
                    None,
                )
            },
        ))
        .child(dynamic(move || {
            let latest = st.runs.with(|runs| runs.first().cloned())?;
            Some(section(
                t!("platform6_bot_history_5"),
                None,
                table_panel().child(run_row(st, wide, &latest)),
            ))
        }))
        .child(dynamic(move || {
            let (older, active) = st.runs.with(|runs| {
                (
                    runs.len().saturating_sub(1),
                    runs.iter().skip(1).filter(|r| r.active()).count(),
                )
            });
            if older == 0 {
                return None;
            }
            let label = if st.show_history.get() {
                t!("platform6_bot_history_6")
            } else {
                t!("platform6_bot_history_7")
            };
            Some(
                action_group()
                    .child(button_secondary_state(
                        label,
                        || false,
                        move || st.show_history.update(|show| *show = !*show),
                    ))
                    .child(td_muted(t!(
                        "platform6_bot_history_8",
                        older = older,
                        active = active
                    ))),
            )
        }))
        .child(when(
            move || st.show_history.get(),
            move || {
                let previous = move || {
                    st.runs
                        .with(|runs| runs.iter().skip(1).cloned().collect::<Vec<_>>())
                };
                section(
                    t!("platform6_bot_history_9"),
                    Some(t!("platform6_bot_history_10")),
                    table_panel().child(each(
                        previous,
                        |run: &Rc<Run>| run.id,
                        move |row: ReadSignal<Rc<Run>>, _| {
                            dynamic(move || run_row(st, wide, &row.get()))
                        },
                    )),
                )
            },
        ))
}

fn run_row(st: Console, wide: Memo<bool>, run: &Run) -> nsh_base::TableRowElement {
    let id = run.id;
    let (status, tone) = run_display_status(run);
    let time = stamp(run.created_at);
    let trigger = trigger_label(run);
    let busy = move || st.busy.get();
    let mut actions = action_group().child(
        icon_button(
            Icon::Refresh,
            t!("platform6_bot_run_row"),
            || false,
            busy,
            move || {
                st.confirm_approval.set(None);
                st.tick.set(now_secs());
                st.request(async move {
                    let updated: Run = crate::api_get_authed(&format!("{RUNS}/{id}")).await?;
                    st.upsert_run(updated);
                    Ok(())
                })
            },
        )
        .disabled(busy)
        .tooltip(text_tooltip(t!("platform6_bot_run_row"))),
    );
    if run.active() {
        actions = actions.child(button_danger_outline(
            t!("platform6_bot_run_row_2"),
            busy,
            move || st.request_confirm(ConfirmAction::CancelRun(id)),
        ));
    }
    if run.retryable() {
        let label = if run.status == "succeeded" {
            t!("platform6_bot_run_row_3")
        } else {
            t!("common.retry")
        };
        actions = actions.child(button_secondary_state(
            label,
            move || busy() || st.runs.with(|runs| runs.iter().any(|r| r.pending())),
            move || st.change_run(id, false),
        ));
    }
    let mut badges = action_group()
        .max_w_full()
        .child(status_badge(status, move || tone))
        .child(status_badge(trigger, || Tone::Info));
    if !run.skill_id.is_empty() {
        let label = st.catalog.with_untracked(|catalog| {
            if run.events.iter().any(|e| e.kind == "runbook")
                && let Some(book) = catalog.runbooks.iter().find(|b| b.id == run.skill_id)
            {
                return format!("Runbook · {}", book.title);
            }
            let title = catalog
                .skills
                .iter()
                .find(|s| s.id == run.skill_id)
                .map_or(run.skill_id.as_str(), |s| s.title.as_str());
            t!("platform6_bot_run_row_4", title = title)
        });
        badges = badges.child(status_badge(label, || Tone::Info));
    }
    badges = badges
        .child(copyable_value(id.to_string(), &t!("platform5_run_id")))
        .child(td_muted(time));
    let header = if wide.get() {
        view().child(toolbar(badges, actions))
    } else {
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(6.0))
            .child(badges)
            .child(actions)
    };
    let mut content = column()
        .gap(px(8.0))
        .child(header)
        .child(paragraph(run.content.clone()));
    if !run.tools.is_empty() {
        let steps = st.catalog.with_untracked(|catalog| {
            run.tools
                .iter()
                .enumerate()
                .map(|(index, tool)| {
                    let name = catalog
                        .tools
                        .iter()
                        .find(|t| &t.id == tool)
                        .map_or(tool.as_str(), |t| t.title.as_str());
                    let state = match run.tool_calls.get(index) {
                        Some(call)
                            if call.status == "unknown"
                                && call.finished_at.is_none()
                                && run.pending() =>
                        {
                            t!("platform6_bot_run_row_5")
                        }
                        Some(call) => tool_call_display_status(run, call).0,
                        None if !run.active() => t!("platform6_bot_run_row_6"),
                        None if run.pending() && index == run.tool_calls.len() => {
                            t!("platform6_bot_run_row_5")
                        }
                        None => t!("platform6_bot_run_row_7"),
                    };
                    format!("{}. {name}（{state}）", index + 1)
                })
                .collect::<Vec<_>>()
                .join(" → ")
        });
        content = content.child(muted_text(steps));
    }
    if run.retryable() {
        content = content.child(muted_text(t!("platform6_bot_run_row_8")));
    }
    if matches!(run.status.as_str(), "failed" | "needs_attention") {
        let reason = run
            .events
            .iter()
            .rev()
            .find(|e| matches!(e.kind.as_str(), "error" | "approval_invalid"))
            .map_or_else(
                || t!("platform6_bot_review_run_evidence"),
                |e| e.detail.clone(),
            );
        content = content.child(inline_alert(reason, move || tone));
    }
    if !run.output.is_empty() {
        let output = SharedString::from(run.output.clone());
        let markdown = computed(move || Some(output.clone()));
        content = content.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(|| theme().background)
                .border_1()
                .border_color(|| theme().border)
                .child(chat_markdown(markdown)),
        );
    } else if !run.active() {
        content = content.child(td_muted(t!("platform6_bot_run_row_9")));
    }
    if run.status == "waiting_approval" {
        content = content.child(approval(st, run));
    }
    if !run.tool_calls.is_empty() {
        content = content.child(tool_calls_view(run));
    }
    let mut context = run
        .events
        .iter()
        .filter(|e| e.kind == "session_context")
        .peekable();
    if context.peek().is_some() {
        let label = if run.events.iter().any(|e| e.kind == "share_history") {
            t!("platform6_bot_run_row_10")
        } else {
            t!("platform6_bot_run_row_11")
        };
        let mut references = column()
            .gap(px(6.0))
            .child(td_muted(t!("platform6_bot_run_row_12", label = label)));
        for event in context {
            references = references.child(pre_text(event.detail.clone()));
        }
        content = content.child(references);
    }
    if !run.events.is_empty() {
        content = content.child(events_view(run));
    }
    table_row().child(content)
}

fn tool_calls_view(run: &Run) -> View {
    let mut list = column().gap(px(6.0)).child(td_muted(t!(
        "platform6_bot_tool_calls_view",
        count = run.tool_calls.len()
    )));
    for (index, call) in run.tool_calls.iter().enumerate() {
        let (label, tone) = tool_call_display_status(run, call);
        let (class_label, class_tone) = classification_view(&call.classification);
        let mut header = view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                text(t!(
                    "platform6_bot_tool_calls_view_2",
                    value = index + 1,
                    tool_id = call.tool_id
                ))
                .max_w_full()
                .truncate()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground)
                .tooltip(text(call.tool_id.clone())),
            )
            .child(status_badge(class_label, move || class_tone))
            .child(status_badge(label, move || tone));
        if matches!(call.alert.as_str(), "warning" | "critical" | "unknown") {
            let (alert, tone) = match call.alert.as_str() {
                "critical" => (
                    t!("platform6_connections_health_badge_critical"),
                    Tone::Danger,
                ),
                "warning" => (
                    t!("platform6_connections_health_badge_warning"),
                    Tone::Warning,
                ),
                _ => (t!("platform6_unknown"), Tone::Muted),
            };
            header = header.child(status_badge(alert, move || tone));
        }
        let mut card = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(3.0))
            .p(px(8.0))
            .rounded(px(6.0))
            .bg(|| theme().background)
            .border_1()
            .border_color(|| theme().border)
            .child(header);
        if !call.summary.trim().is_empty() {
            card = card.child(paragraph(call.summary.clone()));
        }
        if !call.evidence.is_empty() {
            let mut ev = view().w_full().min_w(px(0.0)).flex_col().gap(px(2.0));
            for line in &call.evidence {
                ev = ev.child(
                    text(format!("· {line}"))
                        .w_full()
                        .min_w(px(0.0))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                );
            }
            card = card.child(ev);
        }
        list = list.child(card);
    }
    list
}

fn events_view(run: &Run) -> View {
    let mut list = column()
        .gap(px(3.0))
        .child(td_muted(t!("platform6_bot_events_view")));
    for event in run.events.iter().filter(|e| e.kind != "session_context") {
        let mut line = String::new();
        if event.at > 0 {
            line.push_str(&stamp(event.at));
            line.push_str(" · ");
        }
        line.push_str(&event_label(&event.kind));
        let detail = if event.detail.trim().is_empty() {
            &event.kind
        } else {
            event.detail.trim()
        };
        line.push_str(" · ");
        line.push_str(detail);
        if !event.tool_id.is_empty() {
            line.push_str(&format!(" · {}", event.tool_id));
        }
        if let Some(status) = &event.status {
            line.push_str(&format!("（{status}）"));
        }
        list = list.child(
            text(line)
                .w_full()
                .min_w(px(0.0))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    list
}

fn is_sensitive_approval(run: &Run, approval_id: i64) -> bool {
    if run.status != "waiting_approval" || run.approval_id != Some(approval_id) {
        return false;
    }
    let Some(disclosure) = &run.approval else {
        return false;
    };
    if disclosure.kind != "tool_call" {
        return false;
    }
    run.pending_tool_call().is_some_and(|call| {
        call.tool_id == disclosure.tool_id && call.classification == "sensitive_write"
    })
}

fn run_approval_availability(run: &Run, now: i64) -> ApprovalAvailability {
    if run.status != "waiting_approval" || run.approval_id.is_none() {
        return ApprovalAvailability::Invalid;
    }
    let Some(disclosure) = &run.approval else {
        return ApprovalAvailability::Invalid;
    };
    if disclosure.expires_at <= now {
        return ApprovalAvailability::Expired;
    }
    let allow = if disclosure.kind == "tool_call" {
        !run.destination.trim().is_empty()
            && run.pending_tool_call().is_some_and(|call| {
                call.tool_id == disclosure.tool_id
                    && reviewable_write(
                        &call.tool_id,
                        &call.classification,
                        parse_approval_params(&disclosure.params).as_ref(),
                    )
            })
    } else {
        run.can_share()
    };
    if allow {
        ApprovalAvailability::Active
    } else {
        ApprovalAvailability::Invalid
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BotDecisionGate {
    Allowed,
    NeedsConfirm,
    Blocked(ApprovalAvailability),
}

fn check_bot_decision_gate(
    run: &Run,
    approval_id: i64,
    approve: bool,
    confirm: Option<i64>,
    now: i64,
) -> BotDecisionGate {
    if run.status != "waiting_approval" || run.approval_id != Some(approval_id) {
        return BotDecisionGate::Blocked(ApprovalAvailability::Invalid);
    }
    let availability = run_approval_availability(run, now);
    if availability != ApprovalAvailability::Active {
        return BotDecisionGate::Blocked(availability);
    }
    if approve && is_sensitive_approval(run, approval_id) && confirm != Some(approval_id) {
        return BotDecisionGate::NeedsConfirm;
    }
    BotDecisionGate::Allowed
}

fn tool_call_display_status(run: &Run, call: &ToolCall) -> (String, Tone) {
    if call.status == "unknown" && call.finished_at.is_none() && run.pending() {
        return (t!("platform6_bot_tool_call_display_status"), Tone::Success);
    }
    if call.status == "succeeded" && call.tool_id == "mail.send" {
        return (t!("platform6_bot_call_mail_queued"), Tone::Warning);
    }
    if call.status == "unknown" {
        return (t!("platform6_bot_call_unverified"), Tone::Warning);
    }
    call_status(&call.status)
}

fn run_display_status(run: &Run) -> (String, Tone) {
    if run.status == "needs_attention" {
        if run.tool_calls.iter().any(|call| call.status == "unknown") {
            return (t!("platform6_bot_run_unverified"), Tone::Warning);
        }
        if run
            .events
            .iter()
            .any(|event| event.kind == "approval_invalid")
        {
            return (t!("platform6_bot_run_approval_invalid"), Tone::Warning);
        }
    }
    run_status(&run.status)
}

fn approval(st: Console, run: &Run) -> View {
    let run_id = run.id;
    let mut panel = column().gap(px(8.0));
    let Some(approval_id) = run.approval_id else {
        return panel.child(error_state(t!("platform6_bot_approval")));
    };
    let Some(disclosure) = &run.approval else {
        return panel.child(error_state(t!("platform6_bot_approval_2")));
    };
    let write = disclosure.kind == "tool_call";
    let now = st.tick.get();
    let availability = run_approval_availability(run, now);
    if availability == ApprovalAvailability::Invalid {
        return panel.child(error_state(t!("platform6_bot_approval_3")));
    }
    let blocked = availability != ApprovalAvailability::Active;
    let sensitive = is_sensitive_approval(run, approval_id);
    let (message, approve) = if write {
        (
            t!(
                "platform6_bot_approval_4",
                tool_id = disclosure.tool_id,
                destination = run.destination
            ),
            t!("platform6_bot_approval_5"),
        )
    } else {
        (
            model_share_consent(&run.destination),
            t!("platform6_bot_approval_6"),
        )
    };
    if let Some(id) = disclosure.connection_id {
        panel = panel.child(td_muted(t!("platform6_bot_approval_7", id = id)));
    }
    panel = panel.child(inline_alert(message, || Tone::Warning));
    if write {
        panel = panel
            .child(detail_line(
                t!("platform6_approval_action_target"),
                run.destination.clone(),
            ))
            .child(detail_line(
                t!("platform6_approval_pending_card_8"),
                disclosure.tool_id.clone(),
            ))
            .child(render_approval_params(
                &disclosure.tool_id,
                parse_approval_params(&disclosure.params).as_ref(),
            ));
    } else {
        panel = panel
            .child(detail_line(
                t!("platform6_approval_share_target"),
                run.destination.clone(),
            ))
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        text(t!("platform6_bot_approval_8"))
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(preview_block(disclosure.prompt.clone())),
            );
    }
    let expiry = if disclosure.expires_at > 0 {
        pending_expiry(disclosure.expires_at, now)
    } else {
        t!("platform6_bot_approval_9")
    };
    panel = panel.child(td_muted(t!(
        "platform6_bot_approval_10",
        approval_id = approval_id,
        expiry = expiry
    )));
    if blocked {
        panel = panel.child(inline_alert(
            availability_message(availability)
                .unwrap_or_else(|| t!("platform6_approval_unavailable")),
            || Tone::Danger,
        ));
        return panel.child(
            action_group()
                .max_w_full()
                .child(status_badge(
                    t!("platform6_approval_expired_or_invalid"),
                    || Tone::Danger,
                ))
                .child(td_muted(t!("platform6_approval_actions_disabled"))),
        );
    }
    if sensitive {
        if st.confirm_approval.get() == Some(approval_id) {
            panel = panel.child(inline_alert(t!("platform6_bot_approval_11"), || {
                Tone::Danger
            }));
            panel = panel.child(
                action_group()
                    .max_w_full()
                    .child(
                        text(t!("platform6_approval_sensitive_prompt"))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().destructive),
                    )
                    .child(button_secondary_state(
                        t!("common.cancel"),
                        move || st.busy.get(),
                        move || {
                            if !st.busy.get() {
                                st.confirm_approval.set(None);
                            }
                        },
                    ))
                    .child(danger_confirmation(
                        t!("platform6_approval_confirm_sensitive"),
                        move || st.busy.get(),
                        move || st.decide_approval(run_id, approval_id, true),
                    )),
            );
        } else {
            panel = panel.child(
                action_group()
                    .max_w_full()
                    .child(button_danger_outline(
                        t!("platform6_approval_review_sensitive"),
                        move || st.busy.get(),
                        move || st.request_approval_confirm(run_id, approval_id),
                    ))
                    .child(button_secondary_state(
                        t!("intercept.deny"),
                        move || st.busy.get(),
                        move || st.decide_approval(run_id, approval_id, false),
                    )),
            );
        }
    } else {
        panel = panel.child(
            action_group()
                .max_w_full()
                .child(button_secondary_state(
                    t!("intercept.deny"),
                    move || st.busy.get(),
                    move || st.decide_approval(run_id, approval_id, false),
                ))
                .child(button_primary_state(
                    approve,
                    move || st.busy.get(),
                    move || st.decide_approval(run_id, approval_id, true),
                )),
        );
    }
    panel
}

fn model_share_consent(destination: &str) -> String {
    t!(
        "platform6_bot_model_share_consent",
        destination = destination
    )
}

fn memory_view(st: Console) -> View {
    let busy = move || st.busy.get();
    let mut body = column().gap(px(SECTION_GAP));
    body = body.child(toolbar(
        action_group().max_w_full().child(dynamic(move || {
            let list = st.memories.get();
            let pinned = list.iter().filter(|m| m.pinned).count();
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(
                    t!("platform6_bot_memory_view", count = list.len()),
                    || Tone::Info,
                ))
                .child(status_badge(
                    t!("platform6_bot_memory_view_2", pinned = pinned),
                    || Tone::Info,
                ))
        })),
        action_group().child(icon_button(
            Icon::Refresh,
            t!("platform6_bot_memory_view_3"),
            || false,
            busy,
            move || st.refresh_memory(),
        )),
    ));
    body = body.child(when(
        move || st.memories.with(Vec::is_empty),
        || {
            empty_state(
                t!("platform6_bot_memory_view_4"),
                Some(t!("platform6_bot_memory_view_5")),
                None,
            )
        },
    ));
    body = body.child(when(
        move || st.memories.with(|list| !list.is_empty()),
        move || {
            table_panel().child(each(
                st.memories,
                |memory: &Memory| memory.id,
                move |row: ReadSignal<Memory>, _| dynamic(move || memory_row(st, &row.get())),
            ))
        },
    ));
    body = body.child(section(
        t!("platform6_bot_memory_view_6"),
        Some(t!("platform6_bot_memory_view_7")),
        memory_form(st),
    ));
    body
}

fn memory_row(st: Console, memory: &Memory) -> nsh_base::TableRowElement {
    let id = memory.id;
    let pinned = memory.pinned;
    let kind_label = memory_kind_label(&memory.kind);
    let kind_tone = memory_kind_tone(&memory.kind);
    let busy = move || st.busy.get();
    let edit = memory.clone();
    let remove = memory.clone();
    let mut meta = format!("#{id}");
    if let Some(run) = memory.source_run_id {
        meta.push_str(&t!("platform6_bot_memory_row", run = run));
    }
    if let Some(session) = memory.session_id {
        meta.push_str(&t!("platform6_bot_memory_row_2", session = session));
    }
    if memory.updated_at > 0 {
        meta.push_str(&t!(
            "platform6_bot_memory_row_3",
            time = stamp(memory.updated_at)
        ));
    }
    let header = toolbar(
        action_group()
            .max_w_full()
            .child(status_badge(kind_label, move || kind_tone))
            .child(when(
                move || pinned,
                || status_badge(t!("platform6_bot_memory_row_4"), || Tone::Info),
            ))
            .child(td_muted(format!("#{id}"))),
        action_group()
            .child(
                icon_button(
                    Icon::Bookmark,
                    if pinned {
                        t!("platform6_bot_memory_row_5")
                    } else {
                        t!("platform6_bot_memory_row_6")
                    },
                    move || pinned,
                    busy,
                    move || st.toggle_memory(id, pinned),
                )
                .disabled(busy)
                .tooltip(text_tooltip(if pinned {
                    t!("platform6_bot_memory_row_5")
                } else {
                    t!("platform6_bot_memory_row_6")
                })),
            )
            .child(
                icon_button(
                    Icon::Pencil,
                    t!("platform6_bot_memory_row_7"),
                    || false,
                    busy,
                    move || st.show(Dialog::MemoryEdit(edit.clone())),
                )
                .disabled(busy)
                .tooltip(text_tooltip(t!("platform6_bot_memory_row_7"))),
            )
            .child(
                icon_button_danger(
                    Icon::Trash2,
                    t!("platform6_bot_memory_row_8"),
                    busy,
                    move || st.request_confirm(ConfirmAction::DeleteMemory(remove.clone())),
                )
                .disabled(busy)
                .tooltip(text_tooltip(t!("platform6_bot_memory_row_8"))),
            ),
    );
    table_row().child(
        column()
            .gap(px(4.0))
            .child(header)
            .child(paragraph(memory.content.clone()))
            .child(td_muted(meta)),
    )
}

fn memory_form(st: Console) -> View {
    let kinds: Vec<SelectItem> = [
        ("fact", t!("platform6_bot_memory_kind_label_fact")),
        (
            "preference",
            t!("platform6_bot_memory_kind_label_preference"),
        ),
        ("summary", t!("platform6_bot_memory_kind_label_summary")),
        (
            "instruction",
            t!("platform6_bot_memory_kind_label_instruction"),
        ),
    ]
    .into_iter()
    .map(|(k, v)| SelectItem::new(k, v))
    .collect();
    column()
        .gap(px(8.0))
        .child(field_group(
            t!("platform6_bot_memory_form"),
            text_field(
                t!("platform6_bot_memory_form_2"),
                st.mem_content,
                move |value| st.mem_content.set(value),
            )
            .multiline(true)
            .h(px(72.0)),
            Some(t!("platform6_bot_memory_form_3")),
        ))
        .child(
            form_grid()
                .child(form_cell(choice_field(
                    t!("platform6_bot_memory_form_4"),
                    st.mem_kind,
                    kinds,
                    move || st.busy.get(),
                    |_| {},
                )))
                .child(form_cell(check_row(
                    t!("platform6_bot_memory_form_5"),
                    move || st.mem_pinned.get(),
                    move || st.busy.get(),
                    move |on| st.mem_pinned.set(on),
                )))
                .child(form_cell(button_primary_state(
                    t!("platform6_bot_memory_view_6"),
                    move || st.busy.get() || st.mem_content.with(|v| v.trim().is_empty()),
                    move || st.add_memory(),
                ))),
        )
}

fn triggers_view(st: Console, wide: Memo<bool>, catalog: &Catalog) -> View {
    let busy = move || st.busy.get();
    let mut body = column()
        .gap(px(SECTION_GAP))
        .child(webhooks::panel(st.hooks, wide));
    body = body.child(toolbar(
        action_group().max_w_full().child(dynamic(move || {
            let list = st.triggers.get();
            let enabled = list.iter().filter(|trigger| trigger.enabled).count();
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(
                    t!("platform6_bot_triggers_view", count = list.len()),
                    || Tone::Info,
                ))
                .child(status_badge(
                    t!("platform6_bot_page", enabled = enabled),
                    || Tone::Success,
                ))
        })),
        action_group()
            .child(icon_button(
                Icon::Refresh,
                t!("platform6_bot_triggers_view_2"),
                || false,
                busy,
                move || st.refresh_triggers(),
            ))
            .child(button_primary_state(
                t!("platform6_bot_triggers_view_3"),
                move || st.busy.get() || st.triggers.with(|list| list.len() >= 10),
                move || st.show(Dialog::TriggerEdit(None)),
            )),
    ));
    body = body.child(when(
        move || st.triggers.with(Vec::is_empty),
        move || {
            empty_state(
                t!("platform6_bot_triggers_view_4"),
                Some(t!("platform6_bot_triggers_view_5")),
                Some(
                    button_primary_state(
                        t!("platform6_bot_triggers_view_3"),
                        move || st.busy.get() || st.triggers.with(|list| list.len() >= 10),
                        move || st.show(Dialog::TriggerEdit(None)),
                    )
                    .into_element(),
                ),
            )
        },
    ));
    let catalog_owned = catalog.clone();
    body = body.child(when(
        move || st.triggers.with(|list| !list.is_empty()),
        move || {
            let catalog = catalog_owned.clone();
            table_panel().child(each(
                st.triggers,
                |trigger: &Trigger| trigger.id,
                move |row: ReadSignal<Trigger>, _| {
                    let catalog = catalog.clone();
                    dynamic(move || trigger_row(st, wide, &row.get(), &catalog))
                },
            ))
        },
    ));
    body
}

fn trigger_row(
    st: Console,
    wide: Memo<bool>,
    trigger: &Trigger,
    catalog: &Catalog,
) -> nsh_base::TableRowElement {
    let id = trigger.id;
    let enabled = trigger.enabled;
    let kind_label = trigger_kind_label(&trigger.kind);
    let kind_tone = Tone::Info;
    let busy = move || st.busy.get();
    let summary = trigger_summary(trigger, catalog);
    let last = trigger
        .last_fired_at
        .map(stamp)
        .unwrap_or_else(|| t!("platform6_bot_trigger_row"));
    let next = trigger
        .next_run_at
        .map(stamp)
        .unwrap_or_else(|| t!("platform6_bot_trigger_row_2"));
    let toggle_source = trigger.clone();
    let edit_source = trigger.clone();
    let delete_source = trigger.clone();
    let actions = action_group()
        .max_w_full()
        .child(button_secondary_state(
            t!("platform6_bot_trigger_row_3"),
            busy,
            move || st.run_trigger(id),
        ))
        .child(button_secondary_state(
            if enabled {
                t!("mail.disabled")
            } else {
                t!("mail.enabled")
            },
            busy,
            move || st.toggle_trigger(toggle_source.clone()),
        ))
        .child(
            icon_button(
                Icon::Pencil,
                t!("platform6_bot_trigger_row_4"),
                || false,
                busy,
                move || st.show(Dialog::TriggerEdit(Some(edit_source.clone()))),
            )
            .disabled(busy)
            .tooltip(text_tooltip(t!("platform6_bot_trigger_row_4"))),
        )
        .child(
            icon_button_danger(
                Icon::Trash2,
                t!("platform6_bot_trigger_row_5"),
                busy,
                move || st.request_confirm(ConfirmAction::DeleteTrigger(delete_source.clone())),
            )
            .disabled(busy)
            .tooltip(text_tooltip(t!("platform6_bot_trigger_row_5"))),
        );
    let note = st.trigger_note;
    let mut info = column()
        .gap(px(3.0))
        .child(
            action_group()
                .max_w_full()
                .child(
                    text(trigger.name.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text(trigger.name.clone())),
                )
                .child(status_badge(kind_label, move || kind_tone))
                .child(status_badge(
                    if enabled {
                        t!("intercept.enabled")
                    } else {
                        t!("intercept.disabled")
                    },
                    move || if enabled { Tone::Success } else { Tone::Danger },
                )),
        )
        .child(paragraph(summary))
        .child(td_muted(t!(
            "platform6_bot_trigger_row_6",
            value = duration_label(trigger.cooldown_secs),
            last = last,
            next = next
        )));
    if !trigger.task.trim().is_empty() {
        info = info.child(td_muted(t!(
            "platform6_bot_trigger_row_7",
            task = trigger.task
        )));
    }
    info = info.child(dynamic(move || {
        let (tid, message, ok) = note.get()?;
        if tid != id {
            return None;
        }
        Some(
            inline_alert(
                message,
                move || {
                    if ok { Tone::Success } else { Tone::Warning }
                },
            )
            .into_element(),
        )
    }));
    if !enabled {
        info = info.opacity(0.65);
    }
    if wide.get() {
        table_row().child(toolbar(info, actions))
    } else {
        table_row().child(column().gap(px(6.0)).child(info).child(actions))
    }
}

fn dialog_frame(
    st: Console,
    title: impl Into<SharedString>,
    subtitle: Option<String>,
    badge: Option<(String, Tone)>,
    width: f32,
    body: View,
    submit: impl IntoElement,
) -> impl IntoElement {
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            t!("common.cancel"),
            move || st.busy.get(),
            move || st.close(),
        ))
        .child(submit);
    let content = column()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || st.error.get().map(error_state)))
        .child(body);
    let mut modal =
        ModalFrame::new(title, width, Rc::new(move || st.close()), content).footer(footer);
    if let Some((label, tone)) = badge {
        modal = modal.badge(label, tone);
    }
    if let Some(subtitle) = subtitle {
        modal = modal.subtitle(subtitle);
    }
    modal_frame(modal)
}

fn session_create_dialog(st: Console, bot: i64) -> impl IntoElement {
    let title = signal(String::new());
    let save = move || {
        let value = title.get_untracked().trim().to_string();
        if value.is_empty() {
            st.error
                .set(Some(t!("platform6_bot_session_create_dialog_error")));
            return;
        }
        if value.chars().count() > 120 {
            st.error
                .set(Some(t!("platform6_bot_session_create_dialog_error_2")));
            return;
        }
        st.request(async move {
            st.create_session(bot, &value).await?;
            st.reset_draft();
            st.dialog.set(None);
            st.notice.set(Some(t!("platform5_bot_session_created")));
            Ok(())
        });
    };
    dialog_frame(
        st,
        t!("platform6_bot_session_bar_3"),
        Some(t!("platform6_bot_session_create_dialog")),
        Some((t!("dlginfra_badge_create"), Tone::Info)),
        420.0,
        column().child(field_group(
            t!("platform6_bot_session_create_dialog_2"),
            text_field(
                t!("platform6_bot_session_create_dialog_3"),
                title,
                move |s| title.set(s),
            )
            .on_submit(move |_: &str| save()),
            None,
        )),
        button_primary_state(
            working_label(t!("platform6_bot_session_create_dialog_4"), move || {
                st.busy.get()
            }),
            move || st.busy.get() || title.with(|v| v.trim().is_empty()),
            save,
        ),
    )
}

fn session_rename_dialog(st: Console, session: Session) -> impl IntoElement {
    let id = session.id;
    let title = signal(session.title);
    let save = move || {
        let value = title.get_untracked().trim().to_string();
        if value.is_empty() {
            st.error
                .set(Some(t!("platform6_bot_session_create_dialog_error")));
            return;
        }
        if value.chars().count() > 120 {
            st.error
                .set(Some(t!("platform6_bot_session_create_dialog_error_2")));
            return;
        }
        st.request(async move {
            let saved: Session =
                crate::api_put_authed(&format!("{SESSIONS}/{id}"), &json!({"title": value}))
                    .await?;
            st.dialog.set(None);
            st.notice.set(Some(t!("platform5_bot_session_renamed")));
            st.sessions.update(|list| {
                list.retain(|s| s.id != id);
                list.insert(0, saved.clone());
            });
            st.current.update(move |cur| {
                if cur.as_ref().is_some_and(|s| s.id == id) {
                    *cur = Some(saved);
                }
            });
            Ok(())
        });
    };
    dialog_frame(
        st,
        t!("platform6_bot_session_rename_dialog"),
        Some(t!("platform6_bot_session_rename_dialog_2")),
        None,
        420.0,
        column().child(field_group(
            t!("platform6_bot_session_create_dialog_2"),
            text_field(
                t!("platform6_bot_session_create_dialog_2"),
                title,
                move |s| title.set(s),
            )
            .on_submit(move |_: &str| save()),
            None,
        )),
        button_primary_state(
            working_label(t!("platform6_bot_session_rename_dialog_3"), move || {
                st.busy.get()
            }),
            move || st.busy.get() || title.with(|v| v.trim().is_empty()),
            save,
        ),
    )
}

struct MemoryForm {
    id: i64,
    content: Signal<String>,
    pinned: Signal<bool>,
}

fn memory_editor(st: Console, memory: Memory) -> impl IntoElement {
    let form = MemoryForm {
        id: memory.id,
        content: signal(memory.content),
        pinned: signal(memory.pinned),
    };
    let save = move || {
        let content = form.content.get_untracked().trim().to_string();
        if content.is_empty() {
            st.error.set(Some(t!("platform6_bot_add_memory_error")));
            return;
        }
        if content.chars().count() > 2000 {
            st.error.set(Some(t!("platform6_bot_add_memory_error_2")));
            return;
        }
        let pinned = form.pinned.get_untracked();
        let id = form.id;
        st.request(async move {
            let saved: Memory = crate::api_put_authed(
                &format!("{MEMORY}/{id}"),
                &json!({"content": content, "pinned": pinned}),
            )
            .await?;
            st.dialog.set(None);
            st.upsert_memory(saved);
            st.notice.set(Some(t!("platform5_bot_memory_saved")));
            Ok(())
        });
    };
    dialog_frame(
        st,
        t!("platform6_bot_memory_row_7"),
        Some(t!("platform6_bot_memory_editor")),
        None,
        520.0,
        column()
            .gap(px(8.0))
            .child(field_group(
                t!("platform6_bot_memory_form"),
                text_field(
                    t!("platform6_bot_memory_form"),
                    form.content,
                    move |value| form.content.set(value),
                )
                .multiline(true)
                .h(px(110.0)),
                Some(t!("platform6_bot_memory_form_3")),
            ))
            .child(check_row(
                t!("platform6_bot_memory_editor_2"),
                move || form.pinned.get(),
                move || st.busy.get(),
                move |on| form.pinned.set(on),
            )),
        button_primary_state(
            working_label(t!("platform6_bot_memory_editor_3"), move || st.busy.get()),
            move || st.busy.get(),
            save,
        ),
    )
}

#[derive(Clone, Copy)]
struct Editor {
    id: Option<i64>,
    enabled: bool,
    name: Signal<String>,
    description: Signal<String>,
    instructions: Signal<String>,
    runtime: Signal<String>,
    model: Signal<String>,
    skills: Signal<Vec<String>>,
    tools: Signal<Vec<String>>,
    accounts: Signal<Vec<i64>>,
    memory: Signal<bool>,
    max_tool_calls: Signal<Option<f64>>,
}

impl Editor {
    fn submit(self, st: Console) {
        let Some(max_tool_calls) = self
            .max_tool_calls
            .with_untracked(|value| max_tool_calls(*value))
        else {
            st.error
                .set(Some(nsh_core::t!("pages.bots.budget_invalid")));
            return;
        };
        let runtime = self.runtime.get_untracked();
        let tools = self.tools.get_untracked();
        let mut skills = self.skills.get_untracked();
        skills.retain(|id| {
            st.catalog
                .with_untracked(|catalog| catalog.skills.iter().any(|s| &s.id == id))
        });
        let config = Config {
            name: self.name.get_untracked().trim().to_owned(),
            description: self.description.get_untracked().trim().to_owned(),
            enabled: self.enabled,
            connection_id: if runtime == "llm" {
                self.model.get_untracked().parse().ok()
            } else {
                None
            },
            runtime,
            connection_ids: if has_connections(&tools) {
                self.accounts.get_untracked()
            } else {
                Vec::new()
            },
            tools,
            instructions: self.instructions.get_untracked().trim().to_owned(),
            skills,
            memory_enabled: self.memory.get_untracked(),
            max_tool_calls,
        };
        let error = if config.name.is_empty() {
            t!("platform6_bot_submit")
        } else if config.name.chars().count() > 64 {
            t!("platform6_bot_submit_2")
        } else if config.description.chars().count() > 300 {
            t!("platform6_bot_submit_3")
        } else if config.instructions.chars().count() > 4000 {
            t!("platform6_bot_submit_4")
        } else if config.tools.is_empty() {
            t!("platform6_bot_submit_5")
        } else if has_connections(&config.tools) && config.connection_ids.is_empty() {
            t!("platform6_bot_submit_6")
        } else if config.runtime == "llm" && config.connection_id.is_none() {
            t!("platform6_bot_submit_7")
        } else if !st
            .catalog
            .with_untracked(|catalog| catalog.available(&config))
        {
            t!("platform6_bot_submit_8")
        } else {
            st.save(self.id, config);
            return;
        };
        st.error.set(Some(error));
    }
}

fn tool_grants(catalog: &Catalog, selected: Signal<Vec<String>>, busy: Signal<bool>) -> View {
    let mut groups = column().gap(px(8.0));
    for (_, name, tools) in grouped_tools(catalog) {
        let mut rows = column().gap(px(4.0));
        for tool in tools {
            let key = signal(tool.id.clone());
            let id = tool.id.clone();
            let (class_label, class_tone) = classification_view(&tool.classification);
            let write = is_write(tool);
            let permission = if tool.permission.trim().is_empty() {
                String::new()
            } else {
                t!("platform6_bot_tool_grants", permission = tool.permission)
            };
            let label = view()
                .w_full()
                .min_w(px(0.0))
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
                        .child(
                            text(tool.title.clone())
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(status_badge(class_label, move || class_tone))
                        .child(when(
                            move || write,
                            || status_badge(t!("platform6_bot_tool_grants_2"), || Tone::Warning),
                        )),
                )
                .child(td_muted(format!("{id}{permission}")));
            rows = rows.child(check_row_with(
                move || key.with(|id| selected.with(|list| list.contains(id))),
                move || busy.get(),
                move |on| toggle_string(selected, key, on),
                label,
            ));
        }
        groups = groups.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(4.0))
                .child(td_muted(name))
                .child(rows),
        );
    }
    groups
}

fn bot_editor(st: Console, bot: Option<Bot>) -> impl IntoElement {
    let id = bot.as_ref().map(|b| b.id);
    let title = if id.is_some() {
        t!("platform6_bot_workspace")
    } else {
        t!("platform6_bot_page_5")
    };
    let busy = move || st.busy.get();
    let (ed, body) = st.catalog.with_untracked(|catalog| {
        let mut config = bot.map(|b| b.config).unwrap_or_else(|| catalog.preset());
        let outdated = id.is_some() && !catalog.available(&config);
        config
            .tools
            .retain(|tool_id| catalog.tools.iter().any(|t| &t.id == tool_id));
        config
            .skills
            .retain(|skill_id| catalog.skills.iter().any(|s| &s.id == skill_id));
        config.connection_ids.retain(|cid| {
            catalog
                .connections
                .iter()
                .any(|c| c.kind != "llm" && c.id == *cid)
        });
        let models: Vec<_> = catalog
            .connections
            .iter()
            .filter(|c| c.kind == "llm")
            .collect();
        let model = models
            .iter()
            .find(|c| Some(c.id) == config.connection_id)
            .map(|c| c.id.to_string())
            .unwrap_or_default();
        let ed = Editor {
            id,
            enabled: config.enabled,
            name: signal(config.name),
            description: signal(config.description),
            instructions: signal(config.instructions),
            runtime: signal(config.runtime),
            model: signal(model),
            skills: signal(config.skills),
            tools: signal(config.tools),
            accounts: signal(config.connection_ids),
            memory: signal(config.memory_enabled),
            max_tool_calls: signal(Some(config.max_tool_calls as f64)),
        };
        let mut body = column()
            .gap(px(SECTION_GAP))
            .child(
                form_grid()
                    .child(form_cell(field_group(
                        t!("platform6_bot_bot_editor"),
                        text_field(t!("platform6_bot_bot_editor_2"), ed.name, move |s| {
                            ed.name.set(s)
                        })
                        .on_submit(move |_: &str| ed.submit(st)),
                        Some(t!("platform6_bot_bot_editor_3")),
                    )))
                    .child(form_cell(choice_field(
                        t!("platform6_bot_bot_editor_4"),
                        ed.runtime,
                        catalog
                            .runtimes
                            .iter()
                            .map(|r| SelectItem::new(r.clone(), runtime_label(r)))
                            .collect(),
                        busy,
                        move |_| st.error.set(None),
                    ))),
            )
            .child(field_group(
                t!("platform6_bot_bot_editor_5"),
                text_field(t!("platform6_bot_bot_editor_6"), ed.description, move |s| {
                    ed.description.set(s)
                })
                .multiline(true)
                .h(px(60.0)),
                Some(t!("platform6_bot_bot_editor_7")),
            ))
            .child(field_group(
                t!("platform6_bot_bot_editor_8"),
                text_field(
                    t!("platform6_bot_bot_editor_9"),
                    ed.instructions,
                    move |s| ed.instructions.set(s),
                )
                .multiline(true)
                .h(px(110.0)),
                Some(t!("platform6_bot_bot_editor_10")),
            ));
        if outdated {
            body = body.child(inline_alert(t!("platform6_bot_bot_editor_11"), || {
                Tone::Warning
            }));
        }
        let model_items: Vec<_> = models
            .into_iter()
            .map(|c| SelectItem::new(c.id.to_string(), format!("{} · #{}", c.name, c.id)))
            .collect();
        body = body
            .child(when(
                move || ed.runtime.with(|v| v == "llm"),
                move || {
                    if model_items.is_empty() {
                        return inline_alert(t!("platform6_bot_bot_editor_12"), || Tone::Warning);
                    }
                    choice_field(
                        t!("platform6_bot_bot_editor_13"),
                        ed.model,
                        model_items.clone(),
                        busy,
                        move |_| st.error.set(None),
                    )
                },
            ))
            .child(dynamic(move || {
                let text = if ed.runtime.with(|v| v == "local") {
                    t!("platform6_bot_bot_editor_14")
                } else if ed.runtime.with(|v| v == "llm") {
                    t!("platform6_bot_bot_editor_15")
                } else {
                    t!("platform6_bot_bot_editor_16")
                };
                Some(paragraph(text).into_element())
            }));
        if !catalog.skills.is_empty() {
            let mut grid = form_grid();
            for skill in &catalog.skills {
                let key = signal(skill.id.clone());
                let defaults: Vec<String> = skill
                    .default_tools
                    .iter()
                    .map(|tool_id| {
                        catalog
                            .tools
                            .iter()
                            .find(|t| &t.id == tool_id)
                            .map(|t| t.title.clone())
                            .unwrap_or_else(|| tool_id.clone())
                    })
                    .collect();
                let detail = if skill.description.trim().is_empty() {
                    t!("platform6_bot_bot_editor_17", values = defaults.join("、"))
                } else {
                    t!(
                        "platform6_bot_bot_editor_18",
                        description = skill.description,
                        values = defaults.join("、")
                    )
                };
                let label = view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        text(skill.title.clone())
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                    )
                    .child(td_muted(detail));
                grid = grid.child(form_cell(check_row_with(
                    move || key.with(|id| ed.skills.with(|list| list.contains(id))),
                    busy,
                    move |on| toggle_string(ed.skills, key, on),
                    label,
                )));
            }
            body = body.child(field_group(
                t!("platform6_bot_bot_editor_19"),
                grid,
                Some(t!("platform6_bot_bot_editor_20")),
            ));
        }
        body = body
            .child(number_field(
                nsh_core::t!("pages.bots.max_tool_calls"),
                ed.max_tool_calls,
                busy,
                Some(nsh_core::t!("pages.bots.budget_hint")),
            ))
            .child(field_group(
                t!("platform6_bot_bot_editor_21"),
                tool_grants(catalog, ed.tools, st.busy),
                Some(nsh_core::t!("pages.bots.grants_hint")),
            ));
        let accounts: Vec<_> = catalog
            .connections
            .iter()
            .filter(|c| c.kind != "llm")
            .map(|c| (c.id, format!("{} · {} · #{}", c.name, c.kind, c.id)))
            .collect();
        body = body.child(when(
            move || ed.tools.with(|v| has_connections(v)),
            move || {
                if accounts.is_empty() {
                    return inline_alert(t!("platform6_bot_bot_editor_22"), || Tone::Warning);
                }
                field_group(
                    t!("platform6_bot_bot_editor_23"),
                    form_grid().children(accounts.iter().map(|(id, title)| {
                        account_choice(*id, title.clone(), ed.accounts, st.busy)
                    })),
                    Some(t!("platform6_bot_bot_editor_24")),
                )
            },
        ));
        body = body
            .child(check_row(
                t!("platform6_bot_bot_editor_25"),
                move || ed.memory.get(),
                move || st.busy.get(),
                move |on| ed.memory.set(on),
            ))
            .child(td_muted(t!("platform6_bot_bot_editor_26")));
        (ed, body)
    });
    dialog_frame(
        st,
        title,
        Some(t!("platform6_bot_bot_editor_27")),
        Some((
            if id.is_some() {
                t!("dlginfra_badge_edit")
            } else {
                t!("dlginfra_badge_create")
            },
            Tone::Info,
        )),
        620.0,
        body,
        button_primary_state(
            working_label(
                if id.is_some() {
                    t!("platform6_bot_memory_editor_3")
                } else {
                    t!("platform6_bot_bot_editor_28")
                },
                busy,
            ),
            busy,
            move || ed.submit(st),
        ),
    )
}

#[derive(Clone, Copy)]
struct TriggerForm {
    id: Option<i64>,
    name: Signal<String>,
    kind: Signal<String>,
    interval: Signal<Option<f64>>,
    unit: Signal<String>,
    checks: Signal<Vec<String>>,
    condition: Signal<String>,
    cooldown: Signal<Option<f64>>,
    task: Signal<String>,
    enabled: Signal<bool>,
}

impl TriggerForm {
    fn new(trigger: Option<&Trigger>) -> Self {
        let (interval, unit) = match trigger.and_then(|t| t.interval_secs) {
            Some(secs) if secs >= 3600 && secs % 3600 == 0 => {
                (Some((secs / 3600) as f64), "3600".to_string())
            }
            Some(secs) => (Some(((secs + 59) / 60).max(1) as f64), "60".to_string()),
            None => (Some(60.0), "60".to_string()),
        };
        let cooldown = Some(
            trigger
                .map(|t| ((t.cooldown_secs + 59) / 60).max(1) as f64)
                .unwrap_or(30.0),
        );
        Self {
            id: trigger.map(|t| t.id),
            name: signal(trigger.map(|t| t.name.clone()).unwrap_or_default()),
            kind: signal(
                trigger
                    .map(|t| t.kind.clone())
                    .unwrap_or_else(|| "interval".into()),
            ),
            interval: signal(interval),
            unit: signal(unit),
            checks: signal(trigger.map(|t| t.check_ids.clone()).unwrap_or_default()),
            condition: signal(
                trigger
                    .map(|t| t.condition.clone())
                    .unwrap_or_else(|| "any_alert".into()),
            ),
            cooldown: signal(cooldown),
            task: signal(trigger.map(|t| t.task.clone()).unwrap_or_default()),
            enabled: signal(trigger.map(|t| t.enabled).unwrap_or(true)),
        }
    }

    fn submit(self, st: Console, bot: i64) {
        let name = self.name.get_untracked().trim().to_string();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            st.error.set(Some(t!("bot_ui.hook_name_invalid")));
            return;
        }
        let kind = self.kind.get_untracked();
        let condition = self.condition.get_untracked();
        let cooldown_min: i64 = match whole_number(self.cooldown.get_untracked(), 1, 1440) {
            Some(value) => value,
            None => {
                st.error.set(Some(t!("platform6_bot_submit_error")));
                return;
            }
        };
        let cooldown_secs = cooldown_min * 60;
        let task = self.task.get_untracked().trim().to_string();
        if task.chars().count() > 500 {
            st.error.set(Some(t!("bot_ui.hook_task_invalid")));
            return;
        }
        let (interval_secs, check_ids) = if kind == "interval" {
            let count = match whole_number(self.interval.get_untracked(), 1, i64::MAX) {
                Some(value) => value,
                None => {
                    st.error.set(Some(t!("platform6_bot_submit_error_2")));
                    return;
                }
            };
            let unit: i64 = self.unit.get_untracked().parse().unwrap_or(60);
            let secs = count.saturating_mul(unit);
            if !(300..=2_592_000).contains(&secs) {
                st.error.set(Some(t!("platform6_bot_submit_9")));
                return;
            }
            (Some(secs), Vec::new())
        } else {
            let checks = self.checks.get_untracked();
            if checks.is_empty() {
                st.error.set(Some(t!("platform6_bot_submit_error_3")));
                return;
            }
            (None, checks)
        };
        let enabled = self.enabled.get_untracked();
        let body = trigger_payload(
            &name,
            &kind,
            enabled,
            interval_secs,
            &check_ids,
            &condition,
            cooldown_secs,
            &task,
        );
        let id = self.id;
        st.request(async move {
            let saved: Trigger = match id {
                Some(id) => crate::api_put_authed(&format!("{TRIGGERS}/{id}"), &body).await?,
                None => crate::api_post_authed(&format!("{BOTS}/{bot}/triggers"), &body).await?,
            };
            st.dialog.set(None);
            st.trigger_note.set(None);
            st.upsert_trigger(saved);
            st.notice.set(Some(t!("platform5_bot_trigger_saved")));
            Ok(())
        });
    }
}

fn trigger_editor(
    st: Console,
    trigger: Option<Trigger>,
    checks: Vec<(String, String)>,
) -> impl IntoElement {
    let bot = trigger
        .as_ref()
        .map(|t| t.bot_id)
        .or_else(|| st.bot.get_untracked())
        .unwrap_or(0);
    let editing = trigger.is_some();
    let mut all_checks = checks;
    if let Some(trigger) = &trigger {
        for id in &trigger.check_ids {
            if !all_checks.iter().any(|(cid, _)| cid == id) {
                all_checks.push((id.clone(), id.clone()));
            }
        }
    }
    let form = TriggerForm::new(trigger.as_ref());
    let busy = move || st.busy.get();
    let kind_fields = dynamic(move || {
        if form.kind.get() == "interval" {
            Some(
                form_grid()
                    .child(form_cell(number_field(
                        t!("platform6_bot_trigger_editor"),
                        form.interval,
                        busy,
                        Some(t!("platform6_bot_trigger_editor_3")),
                    )))
                    .child(form_cell(choice_field(
                        t!("platform6_bot_trigger_editor_4"),
                        form.unit,
                        vec![
                            SelectItem::new("60", t!("platform6_unit_minutes")),
                            SelectItem::new("3600", t!("platform6_bot_trigger_editor_5")),
                        ],
                        busy,
                        |_| {},
                    )))
                    .into_element(),
            )
        } else {
            let checks = all_checks.clone();
            let rows = checks
                .into_iter()
                .map(|(id, title)| {
                    let key = signal(id);
                    form_cell(check_row(
                        title,
                        move || key.with(|id| form.checks.with(|list| list.contains(id))),
                        move || st.busy.get(),
                        move |on| toggle_string(form.checks, key, on),
                    ))
                })
                .collect::<Vec<_>>();
            Some(
                column()
                    .gap(px(8.0))
                    .child(choice_field(
                        t!("platform6_bot_trigger_editor_6"),
                        form.condition,
                        vec![
                            SelectItem::new("any_alert", t!("platform6_bot_condition_label")),
                            SelectItem::new(
                                "any_critical",
                                t!("platform6_bot_condition_label_any_critical"),
                            ),
                        ],
                        busy,
                        |_| {},
                    ))
                    .child(field_group(
                        t!("platform6_bot_trigger_editor_7"),
                        form_grid().children(rows),
                        Some(t!("platform6_bot_trigger_editor_8")),
                    ))
                    .into_element(),
            )
        }
    });
    let body = column()
        .gap(px(SECTION_GAP))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("platform6_bot_trigger_editor_9"),
                    text_field(t!("platform6_bot_trigger_editor_10"), form.name, move |v| {
                        form.name.set(v)
                    }),
                    Some(t!("platform6_bot_bot_editor_3")),
                )))
                .child(form_cell(choice_field(
                    t!("platform6_bot_trigger_editor_11"),
                    form.kind,
                    vec![
                        SelectItem::new(
                            "interval",
                            t!("platform6_bot_trigger_kind_label_interval"),
                        ),
                        SelectItem::new("health", t!("platform6_bot_trigger_kind_label_health")),
                    ],
                    busy,
                    move |_| st.error.set(None),
                ))),
        )
        .child(kind_fields)
        .child(number_field(
            t!("platform6_bot_trigger_editor_12"),
            form.cooldown,
            busy,
            Some(t!("platform6_bot_trigger_editor_14")),
        ))
        .child(field_group(
            t!("platform6_bot_composer_17"),
            text_field(t!("platform6_bot_trigger_editor_15"), form.task, move |v| {
                form.task.set(v)
            })
            .multiline(true)
            .h(px(72.0)),
            Some(t!("platform6_bot_trigger_editor_16")),
        ))
        .child(check_row(
            t!("platform6_bot_trigger_editor_17"),
            move || form.enabled.get(),
            move || st.busy.get(),
            move |on| form.enabled.set(on),
        ));
    dialog_frame(
        st,
        if editing {
            t!("platform6_bot_trigger_row_4")
        } else {
            t!("platform6_bot_triggers_view_3")
        },
        Some(t!("platform6_bot_trigger_editor_18")),
        Some((
            if editing {
                t!("dlginfra_badge_edit")
            } else {
                t!("dlginfra_badge_create")
            },
            Tone::Info,
        )),
        620.0,
        body,
        button_primary_state(
            working_label(
                if editing {
                    t!("platform6_bot_memory_editor_3")
                } else {
                    t!("platform6_bot_trigger_editor_19")
                },
                busy,
            ),
            busy,
            move || form.submit(st, bot),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_budget_requires_an_integer_in_the_inclusive_range() {
        assert_eq!(max_tool_calls(Some(1.0)), Some(1));
        assert_eq!(max_tool_calls(Some(100.0)), Some(100));
        for value in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(101.0),
            Some(1.5),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ] {
            assert_eq!(max_tool_calls(value), None, "{value:?}");
        }
    }

    #[test]
    fn bot_updates_preserve_custom_limits_and_old_configs_use_the_creation_budget() {
        let old: Bot = serde_json::from_value(json!({"id": 4, "name": "巡检"})).unwrap();
        assert_eq!(old.config.max_tool_calls, 20);
        crate::hub_ui::test_locale::run(|| {
            assert_eq!(json!(Catalog::default().preset())["max_tool_calls"], 20);
        });
        let mut bot: Bot = serde_json::from_value(json!({"id": 4, "max_tool_calls": 7})).unwrap();
        bot.config.enabled = false;
        assert_eq!(json!(bot.config)["max_tool_calls"], 7);
    }

    fn sample_run() -> Run {
        Run {
            id: 3,
            session_id: 1,
            bot_id: 1,
            status: "waiting_approval".into(),
            content: "检查磁盘".into(),
            output: "  \n".into(),
            destination: "模型 A".into(),
            created_at: 0,
            finished_at: None,
            trigger: "manual".into(),
            trigger_id: None,
            retry_of: None,
            skill_id: String::new(),
            approval_id: Some(5),
            tools: Vec::new(),
            approval: None,
            events: Vec::new(),
            tool_calls: Vec::new(),
        }
    }

    #[test]
    fn approval_requires_reviewable_evidence_and_destination() {
        let mut run = sample_run();
        assert!(!run.can_share());
        assert!(!run.pending());
        assert!(run.active());
        run.output = "磁盘使用率 40%".into();
        assert!(!run.can_share());
        run.approval = Some(Disclosure {
            kind: "model_share".into(),
            tool_id: String::new(),
            prompt: "完整报告".into(),
            params: String::new(),
            connection_id: Some(1),
            expires_at: 1000,
        });
        assert!(run.can_share());
        run.destination.clear();
        assert!(!run.can_share());
        run.destination = "模型 A".into();
        run.status = "cancelled".into();
        assert!(!run.can_share());
        assert!(run.retryable());
        assert!(!run.active());
    }

    #[test]
    fn tool_approval_uses_pending_tool_call() {
        let mut run = sample_run();
        assert!(run.pending_tool_call().is_none());
        run.tool_calls.push(ToolCall {
            tool_id: "service.restart".into(),
            classification: "sensitive_write".into(),
            status: "needs_approval".into(),
            summary: "重启服务 nginx.service".into(),
            alert: String::new(),
            evidence: Vec::new(),
            started_at: 0,
            finished_at: None,
        });
        assert_eq!(run.pending_tool_call().unwrap().tool_id, "service.restart");
        assert!(run.active());
        assert!(!run.retryable());
        run.tool_calls[0].status = "succeeded".into();
        assert!(run.pending_tool_call().is_none());
    }

    fn sample_sensitive_run() -> Run {
        let mut run = sample_run();
        run.destination = "mail:account:3".into();
        run.tool_calls.push(ToolCall {
            tool_id: "mail.send".into(),
            classification: "sensitive_write".into(),
            status: "needs_approval".into(),
            summary: "发送邮件".into(),
            alert: String::new(),
            evidence: Vec::new(),
            started_at: 0,
            finished_at: None,
        });
        run.approval = Some(Disclosure {
            kind: "tool_call".into(),
            tool_id: "mail.send".into(),
            prompt: String::new(),
            params: json!({
                "account_id": "3",
                "to_addrs": "a@example.com",
                "subject": "报告",
                "body_text": "正文",
                "_binding": "a".repeat(64),
            })
            .to_string(),
            connection_id: None,
            expires_at: 1_000,
        });
        run
    }

    #[test]
    fn bot_sensitive_approval_requires_explicit_confirmation() {
        let run = sample_sensitive_run();
        assert_eq!(
            run_approval_availability(&run, 500),
            ApprovalAvailability::Active
        );
        assert!(is_sensitive_approval(&run, 5));
        assert_eq!(
            check_bot_decision_gate(&run, 5, true, None, 500),
            BotDecisionGate::NeedsConfirm
        );
        assert_eq!(
            check_bot_decision_gate(&run, 5, true, Some(5), 500),
            BotDecisionGate::Allowed
        );
        assert_eq!(
            check_bot_decision_gate(&run, 5, false, None, 500),
            BotDecisionGate::Allowed
        );
        let mut normal = sample_sensitive_run();
        normal.tool_calls[0].classification = "write".into();
        assert!(!is_sensitive_approval(&normal, 5));
        assert_eq!(
            check_bot_decision_gate(&normal, 5, true, None, 500),
            BotDecisionGate::Allowed
        );
    }

    #[test]
    fn bot_expired_or_invalid_approval_blocks_even_with_stale_confirm() {
        let run = sample_sensitive_run();
        assert_eq!(
            check_bot_decision_gate(&run, 5, true, Some(5), 1_000),
            BotDecisionGate::Blocked(ApprovalAvailability::Expired)
        );
        assert_eq!(
            check_bot_decision_gate(&run, 5, false, Some(5), 1_000),
            BotDecisionGate::Blocked(ApprovalAvailability::Expired)
        );
        let mut invalid = sample_sensitive_run();
        invalid.status = "succeeded".into();
        assert_eq!(
            check_bot_decision_gate(&invalid, 5, true, Some(5), 500),
            BotDecisionGate::Blocked(ApprovalAvailability::Invalid)
        );
        let mut missing = sample_sensitive_run();
        missing.approval.as_mut().unwrap().params = "{invalid".into();
        assert_eq!(
            check_bot_decision_gate(&missing, 5, true, Some(5), 500),
            BotDecisionGate::Blocked(ApprovalAvailability::Invalid)
        );
        missing.approval = None;
        assert_eq!(
            check_bot_decision_gate(&missing, 5, true, Some(5), 500),
            BotDecisionGate::Blocked(ApprovalAvailability::Invalid)
        );
    }

    #[test]
    fn bot_long_params_preserve_full_content_and_separate_binding() {
        let long_body = format!("首行\n{}", "完整邮件正文-".repeat(400));
        let mail = json!({
            "account_id": "3",
            "to_addrs": "a@example.com",
            "subject": "报告",
            "body_text": long_body,
            "_binding": "a".repeat(64),
        });
        let parsed = parse_approval_params(&mail.to_string()).unwrap();
        assert_eq!(
            parsed.get("body_text").and_then(serde_json::Value::as_str),
            Some(long_body.as_str())
        );
        assert!(parsed.get("_binding").is_some());

        let long_handoff = "交接正文\n".repeat(500);
        let room = json!({
            "room_id": "12",
            "member_id": "34",
            "content": long_handoff,
            "_binding": "b".repeat(64),
        });
        let parsed_room = parse_approval_params(&room.to_string()).unwrap();
        assert_eq!(
            parsed_room
                .get("content")
                .and_then(serde_json::Value::as_str),
            Some(long_handoff.as_str())
        );
        assert!(parsed_room.get("_binding").is_some());
        crate::hub_ui::test_locale::run(|| {
            assert!(pending_expiry(1_000, 500).contains("剩余约 9 分钟"));
            assert!(pending_expiry(1_000, 1_000).contains("已到到期时间"));
        });
    }

    #[test]
    fn bot_queued_and_unverified_statuses_do_not_claim_completed() {
        crate::hub_ui::test_locale::run(|| {
            let mut run = sample_sensitive_run();
            run.status = "running".into();
            run.tool_calls[0].status = "succeeded".into();
            run.tool_calls[0].finished_at = Some(900);
            let (queued_label, queued_tone) = tool_call_display_status(&run, &run.tool_calls[0]);
            assert_eq!(queued_label, "已入队 · 未确认送达");
            assert!(queued_tone == Tone::Warning);

            let mut unverified = sample_sensitive_run();
            unverified.status = "needs_attention".into();
            unverified.tool_calls[0].status = "unknown".into();
            unverified.tool_calls[0].finished_at = Some(900);
            let (unknown_label, unknown_tone) =
                tool_call_display_status(&unverified, &unverified.tool_calls[0]);
            assert_eq!(unknown_label, "未核实");
            assert!(unknown_tone == Tone::Warning);
            let (run_label, run_tone) = run_display_status(&unverified);
            assert_eq!(run_label, "未核实 · 需关注");
            assert!(run_tone == Tone::Warning);

            let mut invalid = sample_run();
            invalid.status = "needs_attention".into();
            invalid
                .events
                .push(serde_json::from_value(json!({"kind":"approval_invalid"})).unwrap());
            let (invalid_label, invalid_tone) = run_display_status(&invalid);
            assert_eq!(invalid_label, "审批失效 · 需关注");
            assert!(invalid_tone == Tone::Warning);
        });
    }

    #[test]
    fn param_default_only_prefills_backup_kind() {
        assert_eq!(param_default("backup.create", "kind"), "system");
        assert_eq!(param_default("backup.create", "name"), "");
        assert_eq!(param_default("service.restart", "unit"), "");
    }

    #[test]
    fn model_share_consent_discloses_server_payload() {
        crate::hub_ui::test_locale::run(|| {
            let text = model_share_consent("模型 A");
            assert!(text.contains("会话标题"));
            assert!(text.contains("任务说明"));
            assert!(text.contains("巡检报告"));
            assert!(text.contains("角色与指令"));
            assert!(text.contains("手动记忆"));
            assert!(text.contains("明确选择的历史摘录"));
            assert!(text.contains("模型 A"));
            assert!(text.contains("15 分钟"));
        });
    }

    #[test]
    fn switched_session_rejects_old_run_even_with_matching_bot() {
        let run = sample_run();
        let mut session: Session = serde_json::from_value(json!({"id":1, "bot_id":1})).unwrap();
        assert!(run.belongs_to(Some(1), Some(&session)));
        assert!(!run.belongs_to(Some(2), Some(&session)));
        assert!(!run.belongs_to(Some(1), None));
        session.id = 2;
        assert!(!run.belongs_to(Some(1), Some(&session)));
    }

    #[test]
    fn webhook_runs_are_visibly_automatic_and_not_replayed_as_manual_tasks() {
        let mut run = sample_run();
        run.status = "failed".into();
        run.events
            .push(serde_json::from_value(json!({"kind":"webhook"})).unwrap());
        crate::hub_ui::test_locale::run(|| {
            let mut run = sample_run();
            run.trigger = "webhook".into();
            assert_eq!(trigger_label(&run), "Webhook 触发");
        });
        assert!(!run.retryable());
    }
    #[test]
    fn triggers_view_does_not_issue_requests_or_mutate_state_during_render() {
        crate::with_page_owner(|| {
            let st = Console::new();
            st.hooks.switch_bot(7);
            assert!(!st.hooks.busy.get_untracked());
            assert!(!st.hooks.loaded.get_untracked());
            let _view = triggers_view(st, computed(|| false), &Catalog::default());
            assert!(
                !st.hooks.busy.get_untracked(),
                "rendering the triggers tab must not start a webhook request"
            );
            assert!(!st.hooks.loaded.get_untracked());
            assert_eq!(st.hooks.bot_id.get_untracked(), 7);
        });
    }

    fn live_sensitive_run() -> Run {
        let mut run = sample_sensitive_run();
        run.approval.as_mut().unwrap().expires_at = now_secs() + 900;
        run
    }

    #[component]
    fn SensitiveApprovalSurface() -> impl IntoElement {
        let st = Console::new();
        let run = Rc::new(live_sensitive_run());
        st.runs.set(vec![run.clone()]);
        view()
            .flex_1()
            .flex_col()
            .child(dynamic(move || approval(st, &run)))
    }

    fn rendered_text(items: &[nsh_core::MountItem], label: &str) -> nsh_core::NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                nsh_core::MountItem::Text { id, text, .. } if text.text == label => Some(*id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"))
    }

    fn press_label(
        core: &mut nsh_core::Core<nsh_core::ApproxTextEngine>,
        items: &[nsh_core::MountItem],
        label: &str,
    ) -> Vec<nsh_core::MountItem> {
        let mut target = rendered_text(items, label);
        while !core.listens(target, nsh_core::EventKind::Press) {
            target = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    nsh_core::MountItem::Insert { parent, child, .. } if *child == target => {
                        Some(*parent)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing press target: {label}"));
        }
        core.component_event(
            target,
            nsh_core::EventKind::Press,
            &nsh_core::EventPayload::None,
        );
        core.commit().map(|b| b.items).unwrap_or_default()
    }

    #[test]
    fn sensitive_approval_requires_explicit_confirmation_in_rendered_ui() {
        use nsh_core::{MountItem, Points, Size, element::Root};
        let size = Size::new(Points(720.), Points(560.));
        let mut core = crate::hub_ui::test_locale::core(size);
        core.mount_root(&Root::new::<SensitiveApprovalSurface>(|| ()));
        let initial = core.commit().unwrap().items;
        assert!(initial.iter().any(|item| matches!(
            item,
            MountItem::Text { text, .. } if text.text == "批准敏感操作"
        )));
        let confirmed = press_label(&mut core, &initial, "批准敏感操作");
        assert!(confirmed.iter().any(|item| matches!(
            item,
            MountItem::Text { text, .. } if text.text == "确认批准敏感操作"
        )));
        assert!(confirmed.iter().any(|item| matches!(
            item,
            MountItem::Text { text, .. }
                if text.text.contains("敏感写入会直接影响系统服务")
        )));
    }

    #[test]
    fn polling_includes_waiting_approval_runs() {
        let waiting = sample_run();
        let mut running = sample_run();
        running.id = 4;
        running.status = "running".into();
        let mut done = sample_run();
        done.id = 5;
        done.status = "succeeded".into();
        let targets = poll_targets(&[Rc::new(waiting), Rc::new(running), Rc::new(done)]);
        assert_eq!(targets, vec![3, 4]);
    }

    #[component]
    fn BotRunMarkdownSurface() -> impl IntoElement {
        let st = Console::new();
        let mut run = sample_run();
        run.status = "succeeded".into();
        run.approval_id = None;
        run.content = "**用户任务**".into();
        run.output =
            "**巡检完成**\n\n```sh\necho ok\n```\n\n![远端图](https://example.invalid/p.png)"
                .into();
        view().flex_1().child(run_row(st, computed(|| false), &run))
    }

    #[test]
    fn bot_run_markdown_keeps_task_literal_and_blocks_remote_content() {
        use nsh_core::{MountItem, Points, Size, element::Root};
        let size = Size::new(Points(900.0), Points(700.0));
        let mut core = crate::hub_ui::test_locale::core(size);
        core.mount_root(&Root::new::<BotRunMarkdownSurface>(|| ()));
        let items = core.commit().unwrap().items;
        let all_text = items
            .iter()
            .filter_map(|item| match item {
                MountItem::Text { text, .. } => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert!(all_text.contains("**用户任务**"));
        assert!(!all_text.contains("**巡检完成**"));
        assert!(all_text.contains("巡检完成"));
        assert!(all_text.contains("echo"));
        assert!(all_text.contains("远端图"));
        assert!(!all_text.contains("example.invalid/p.png"));
        assert!(
            !items
                .iter()
                .any(|item| matches!(item, MountItem::Image { .. }))
        );
    }
}
