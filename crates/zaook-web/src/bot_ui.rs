//! Bot 巡检工作台：Bot 配置、会话与运行时间线、记忆与触发器。
//! 工具在本机执行；写操作与模型分享均需逐次批准。

mod webhooks;

use std::rc::Rc;
use std::time::Duration;

use nsh_base::{SelectItem, checkbox, theme};
use nsh_core::{prelude::*, t};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::approvals_ui::{
    ApprovalAvailability, availability_message, detail_line, now_secs, parse_approval_params,
    pending_expiry, preview_block, render_approval_params, reviewable_write,
};
use crate::hub_ui::{
    ConnectionChoice, Connector, Skill, Tool, classification_label, classification_tone,
    copyable_value, danger_confirmation, is_write, muted_text, paragraph, pre_text, run_status,
    stamp, working_label,
};
use crate::icons::{Icon, ui_icon};
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
    choice_field, field_group, filter_chip, icon_button, icon_button_danger, inline_alert,
    modal_frame, status_badge, text_field,
};
use crate::ui_layout::{
    PAGE_GAP, SECTION_GAP, action_group, chip_group, empty_state, error_state, form_cell,
    form_grid, loading_state, page_shell, section, table_panel, table_row, td_muted, text_tooltip,
    toolbar,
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

fn parse_max_tool_calls(input: &str) -> Option<i64> {
    input.trim().parse().ok().filter(|n| (1..=100).contains(n))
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
            name: "日常巡检".into(),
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
    BotDelete(i64, String),
    SessionCreate(i64),
    SessionRename(Session),
    SessionDelete(Session),
    RunCancel(i64),
    MemoryEdit(Memory),
    MemoryDelete(Memory),
    TriggerEdit(Option<Trigger>),
    TriggerDelete(Trigger),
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
    tick: Signal<i64>,
}

impl Console {
    fn new() -> Self {
        Self {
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
            tick: signal(now_secs()),
        }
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
            return Err("会话已变化，请重新载入。".into());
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
                        return Err(format!("请填写「{}」的必填参数：{label}", tool.title));
                    }
                    continue;
                }
                if param.kind == "enum"
                    && !param.options.is_empty()
                    && !param.options.iter().any(|o| o == value)
                {
                    return Err(format!("参数「{label}」的取值无效"));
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
            "巡检所选项目".to_string()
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
                None => self.create_session(bot, "日常巡检").await?,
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
                return Some("请在「编辑 Bot」启用此技能，并授权全部步骤。".into());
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
                    format!(
                        "缺少工具授权：{}。请编辑 Bot 后再运行。",
                        missing.join("、")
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
                        .unwrap_or("审批已过期或失效，请刷新后重新申请。")
                        .into(),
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
            self.error.set(Some("请填写记忆内容。".into()));
            return;
        }
        if content.chars().count() > 2000 {
            self.error.set(Some("记忆内容不能超过 2000 字。".into()));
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
                (Some(run_id), _) => (
                    format!("已发起运行 #{run_id}，可在工作台对应会话查看。"),
                    true,
                ),
                (None, Some(reason)) => (format!("未发起运行：{reason}"), false),
                (None, None) => ("未发起运行".into(), false),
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
        "local" => "本地巡检".into(),
        "llm" => "AI 摘要 · 模型连接".into(),
        other => format!("隔离 CLI · {other}"),
    }
}

fn memory_kind_label(kind: &str) -> &'static str {
    match kind {
        "fact" => "事实",
        "preference" => "偏好",
        "summary" => "摘要",
        "instruction" => "指令",
        _ => "记忆",
    }
}

fn memory_kind_tone(kind: &str) -> Tone {
    match kind {
        "fact" | "preference" | "summary" | "instruction" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn trigger_kind_label(kind: &str) -> &'static str {
    match kind {
        "interval" => "定时",
        "health" => "健康检查",
        _ => "未知",
    }
}

fn condition_label(condition: &str) -> &'static str {
    match condition {
        "any_critical" => "仅严重",
        _ => "任意警告或严重",
    }
}

fn duration_label(secs: i64) -> String {
    if secs >= 3600 && secs % 3600 == 0 {
        format!("{} 小时", secs / 3600)
    } else if secs >= 60 && secs % 60 == 0 {
        format!("{} 分钟", secs / 60)
    } else {
        format!("{secs} 秒")
    }
}

fn call_status(status: &str) -> (&'static str, Tone) {
    match status {
        "succeeded" => ("成功", Tone::Success),
        "failed" => ("失败", Tone::Danger),
        "unknown" => ("未知", Tone::Muted),
        "needs_approval" => ("待审批", Tone::Warning),
        "denied" => ("已拒绝", Tone::Danger),
        "cancelled" => ("已取消", Tone::Muted),
        "running" => ("运行中", Tone::Info),
        _ => ("未知", Tone::Muted),
    }
}

fn event_label(kind: &str) -> String {
    match kind {
        "step" => "步骤".into(),
        "tool_result" => "步骤结果".into(),
        "runbook" => "固定 Runbook".into(),
        "share_history" => "历史授权范围".into(),
        "summary" => "模型摘要".into(),
        "webhook" => "Webhook".into(),
        "cancelled" => "取消".into(),
        "approval_invalid" => "审批失效".into(),
        "denied" => "拒绝".into(),
        "approval" => "审批".into(),
        "approval_decision" => "审批决定".into(),
        "tool" => "工具".into(),
        "memory" => "记忆".into(),
        "error" => "错误".into(),
        "info" => "信息".into(),
        "" => "事件".into(),
        other => other.to_string(),
    }
}

fn trigger_label(run: &Run) -> String {
    if run.webhook() {
        return "Webhook 触发".into();
    }
    if let Some(old) = run.retry_of {
        return format!("重试 #{old}");
    }
    match run.trigger.as_str() {
        "schedule" => "定时触发".into(),
        "health" => "健康触发".into(),
        "manual" | "" => "手动".into(),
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
        "interval" => format!(
            "每 {} 运行一次",
            duration_label(trigger.interval_secs.unwrap_or(0))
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
            format!(
                "检查 {} 项（{}）· {}时触发",
                trigger.check_ids.len(),
                names.join("、"),
                condition_label(&trigger.condition)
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
                "其他".to_string()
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
                    .child(status_badge(format!("已启用 {enabled}"), || {
                        Tone::Success
                    }))
                    .child(status_badge(
                        format!("已停用 {}", count.saturating_sub(enabled)),
                        || Tone::Danger,
                    ))
                    .into_element(),
            )
        })),
        action_group()
            .child(button_secondary_state(
                "连接中心",
                move || st.busy.get(),
                move || crate::navigate("connections"),
            ))
            .child(
                icon_button(
                    Icon::Refresh,
                    "刷新 Bot 和会话".into(),
                    || false,
                    move || st.busy.get(),
                    move || st.refresh(),
                )
                .disabled(move || st.busy.get())
                .tooltip(text_tooltip("刷新 Bot 和会话")),
            )
            .child(button_primary_state(
                "新建 Bot",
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
                        "重新加载状态",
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
                return when(move || st.busy.get(), || loading_state("正在加载 Bot…"))
                    .into_element();
            }
            st.catalog.with(|catalog| {
                let selected = st.bot.get();
                let Some(bot) = catalog.items.iter().find(|b| Some(b.id) == selected) else {
                    return empty_state(
                        "创建第一个巡检 Bot",
                        Some("选好工具即可开始。默认在本机生成报告，无需模型账号。".into()),
                        Some(
                            button_primary_state(
                                "创建巡检 Bot",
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
            Dialog::BotDelete(id, name) => bot_delete_dialog(st, id, name).into_element(),
            Dialog::SessionCreate(bot) => session_create_dialog(st, bot).into_element(),
            Dialog::SessionRename(session) => session_rename_dialog(st, session).into_element(),
            Dialog::SessionDelete(session) => session_delete_dialog(st, session).into_element(),
            Dialog::RunCancel(id) => run_cancel_dialog(st, id).into_element(),
            Dialog::MemoryEdit(memory) => memory_editor(st, memory).into_element(),
            Dialog::MemoryDelete(memory) => memory_delete_dialog(st, memory).into_element(),
            Dialog::TriggerEdit(trigger) => {
                let checks = st.catalog.with_untracked(health_checks);
                trigger_editor(st, trigger, checks).into_element()
            }
            Dialog::TriggerDelete(trigger) => trigger_delete_dialog(st, trigger).into_element(),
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
    let actions = action_group()
        .max_w_full()
        .child(button_secondary_state(
            if enabled { "停用" } else { "启用" },
            busy,
            move || st.save(Some(id), toggled.clone()),
        ))
        .child(button_secondary_state("编辑 Bot", busy, move || {
            st.show(Dialog::BotEditor(Some(edit_bot.clone())))
        }))
        .child(button_danger_outline("删除 Bot", busy, move || {
            st.show(Dialog::BotDelete(id, name.clone()))
        }));
    let tone = if enabled { Tone::Success } else { Tone::Danger };
    let mut body = column().gap(px(SECTION_GAP));
    body = body.child(
        form_grid().child(form_cell(choice_field(
            "当前 Bot".into(),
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
                        if enabled { "已启用" } else { "已停用" },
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
                .child(status_badge("记忆已关闭", || Tone::Muted))
                .child(td_muted("可在编辑 Bot 中开启")),
        );
    }
    let tabs = chip_group().children(
        [
            ("work", "工作台"),
            ("memory", "记忆"),
            ("triggers", "触发器"),
        ]
        .into_iter()
        .map(|(key, label)| {
            filter_chip(
                label.into(),
                move || st.tab.get() == key,
                move || st.set_tab(key),
            )
        }),
    );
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
        body = body.child(inline_alert(
            "启用 Bot 后即可发起运行，历史记录仍可查看。",
            || Tone::Muted,
        ));
    } else if !valid {
        body = body.child(inline_alert(
            "部分工具、连接或运行方式不可用，请编辑 Bot 更新配置。",
            || Tone::Warning,
        ));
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
            || loading_state("正在读取会话…"),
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
                    .child(td_muted("当前 Bot 尚无会话，点击右侧「新建会话」开始。")),
            );
        }
        let selected = st.session_target.get().unwrap_or(sessions[0].id);
        Some(form_cell(choice_field(
            "当前会话".into(),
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
            "新建会话",
            move || busy() || !enabled,
            move || st.show(Dialog::SessionCreate(bot_id)),
        ))
        .child(button_secondary_state(
            "重命名",
            move || busy() || st.current.with(Option::is_none),
            move || {
                if let Some(session) = st.current.get_untracked() {
                    st.show(Dialog::SessionRename(session));
                }
            },
        ))
        .child(button_danger_outline(
            "删除会话",
            move || busy() || st.current.with(Option::is_none),
            move || {
                if let Some(session) = st.current.get_untracked() {
                    st.show(Dialog::SessionDelete(session));
                }
            },
        ))
        .child(icon_button(
            Icon::Refresh,
            "刷新会话和运行".into(),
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
                format!("{} 次运行", session.run_count),
                || Tone::Info,
            ));
        if let Some(status) = &session.last_run_status {
            let (label, tone) = run_status(status);
            info = info.child(status_badge(format!("最近：{label}"), move || tone));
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
            let mut chips = chip_group();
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
                        classification_label(&tool.classification)
                    )
                } else {
                    tool.title.clone()
                };
                chips = chips.child(filter_chip(
                    label,
                    move || key.with(|id| st.tools.with(|tools| tools.contains(id))),
                    move || st.toggle_tool(key.get_untracked()),
                ));
            }
            if any {
                groups = groups.child(column().gap(px(4.0)).child(td_muted(name)).child(chips));
            }
        }
        groups
    })
}

fn composer(st: Console, wide: Memo<bool>, catalog: &Catalog, bot: &Bot) -> View {
    let id = bot.id;
    let local = bot.config.runtime == "local";
    let mut body = column().gap(px(8.0));
    let mut books = vec![SelectItem::new("", "自选工具 / 技能")];
    books.extend(catalog.runbooks.iter().map(|book| {
        SelectItem::new(
            book.id.clone(),
            if book.id == "full_inspection" {
                "日常巡检 · 全面巡检".to_string()
            } else {
                book.title.clone()
            },
        )
    }));
    let mut presets = form_grid().child(form_cell(choice_field(
        "固定 Runbook（可选）".into(),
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
        let mut items = vec![SelectItem::new("", "不使用技能")];
        items.extend(skill_items);
        presets = presets.child(form_cell(choice_field(
            "技能（可调整工具）".into(),
            st.skill,
            items,
            move || st.busy.get() || st.runbook.with(|v| !v.is_empty()),
            move |id| st.select_preset(id, false),
        )));
    }
    body = body.child(presets).child(when(
        move || st.runbook.with(|v| !v.is_empty()),
        || paragraph("固定顺序，仅做只读检查。全部步骤授权后才能开始；执行失败、状态未知或严重告警即停止。"),
    ));
    body = body
        .child(when(
            move || st.runbook.with(String::is_empty),
            move || {
                field_group(
                    "自选工具（按选择顺序执行）".into(),
                    tool_picker(st, id),
                    None,
                )
            },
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
                let class_label = classification_label(&tool.classification);
                let class_tone = classification_tone(&tool.classification);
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
                                    "执行参数 · 批准后按此执行"
                                } else {
                                    "执行参数 · 只读工具按此执行"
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
            "同会话上下文（任务和结果摘录）".into(),
            st.history_count,
            vec![
                SelectItem::new("0", "仅本轮"),
                SelectItem::new("1", "最近 1 轮"),
                SelectItem::new("2", "最近 2 轮"),
                SelectItem::new("3", "最近 3 轮"),
            ],
            move || st.busy.get(),
            move |_| st.share_history.set(false),
        ))))
        .child(when(
            move || st.history_count.with(|v| v != "0"),
            move || {
                let mut info = column().gap(px(4.0)).child(muted_text(
                    "参考本会话已完成或需处理的历史，单独列在本轮证据下方，不改变执行步骤。",
                ));
                if !local {
                    info = info.child(check_row(
                        "仅本轮将以上历史摘录列入模型 / CLI 分享预览（默认不发送，仍需审批）",
                        move || st.share_history.get(),
                        move || st.busy.get(),
                        move |on| st.share_history.set(on),
                    ));
                }
                info
            },
        ));
    let input = text_field("任务说明（可选）".into(), st.task, move |s| {
        st.task.set(s)
    })
    .on_submit(move |_: &str| st.inspect(id));
    let launch = button_primary_state(
        "开始运行",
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
            || paragraph("首次运行会自动新建“日常巡检”会话。"),
        ));
    let desc = if local {
        if wide.get() {
            "按所选工具生成本地报告。写操作需逐次审批；任务说明仅作记录，不执行命令。"
        } else {
            "按所选工具生成报告，写操作需审批。"
        }
    } else if wide.get() {
        "先在本机执行工具；你审核并同意分享后，才会交给模型或隔离 CLI 处理。"
    } else {
        "先执行工具，批准分享后才会发送给模型或 CLI。"
    };
    section(
        move || st.tools.with(|v| format!("本次运行 · 已选 {} 项", v.len())),
        Some(desc.into()),
        body,
    )
}

fn history(st: Console, wide: Memo<bool>) -> View {
    column()
        .child(when(
            move || st.current.with(Option::is_none),
            || {
                empty_state(
                    "开始第一次运行",
                    Some("选择工具并点击“开始运行”，会自动创建会话。".into()),
                    None,
                )
            },
        ))
        .child(when(
            move || st.current.with(Option::is_some) && st.runs.with(Vec::is_empty),
            || {
                empty_state(
                    "会话中还没有运行记录",
                    Some("完成运行后，可在这里查看报告、事件和工具证据。".into()),
                    None,
                )
            },
        ))
        .child(dynamic(move || {
            let latest = st.runs.with(|runs| runs.first().cloned())?;
            Some(section(
                "最新一轮",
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
                "收起历史"
            } else {
                "展开历史"
            };
            Some(
                action_group()
                    .child(button_secondary_state(
                        label,
                        || false,
                        move || st.show_history.update(|show| *show = !*show),
                    ))
                    .child(td_muted(format!(
                        "已载入 {older} 轮历史 · {active} 轮仍在运行或待审批"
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
                    "历史运行",
                    Some("以下均为旧轮次，不是最新结果。".into()),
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

fn run_row(st: Console, wide: Memo<bool>, run: &Run) -> View {
    let id = run.id;
    let (status, tone) = run_display_status(run);
    let time = stamp(run.created_at);
    let trigger = trigger_label(run);
    let busy = move || st.busy.get();
    let mut actions = action_group().child(
        icon_button(
            Icon::Refresh,
            "刷新本次运行".into(),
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
        .tooltip(text_tooltip("刷新本次运行")),
    );
    if run.active() {
        actions = actions.child(button_danger_outline("取消运行", busy, move || {
            st.show(Dialog::RunCancel(id));
        }));
    }
    if run.retryable() {
        let label = if run.status == "succeeded" {
            "再运行一次"
        } else {
            "重试"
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
            format!("技能 · {title}")
        });
        badges = badges.child(td_muted(label));
    }
    badges = badges
        .child(copyable_value(id.to_string(), &t!("platform5_run_id")))
        .child(td_muted(time));
    let header = if wide.get() {
        toolbar(badges, actions)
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
                            "执行中"
                        }
                        Some(call) => tool_call_display_status(run, call).0,
                        None if !run.active() => "未执行",
                        None if run.pending() && index == run.tool_calls.len() => "执行中",
                        None => "待执行",
                    };
                    format!("{}. {name}（{state}）", index + 1)
                })
                .collect::<Vec<_>>()
                .join(" → ")
        });
        content = content.child(muted_text(steps));
    }
    if run.retryable() {
        content = content.child(muted_text(
            "再次运行将从第一步开始，不引用历史，写入均需重新审批；请先核实已执行的操作。",
        ));
    }
    if matches!(run.status.as_str(), "failed" | "needs_attention") {
        let reason = run
            .events
            .iter()
            .rev()
            .find(|e| matches!(e.kind.as_str(), "error" | "approval_invalid"))
            .map_or(
                "请查看本轮工具证据，确认异常已处理后再运行。",
                |e| e.detail.as_str(),
            );
        content = content.child(inline_alert(reason.to_string(), || Tone::Warning));
    }
    if !run.output.is_empty() {
        content = content.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(|| theme().background)
                .border_1()
                .border_color(|| theme().border)
                .child(pre_text(run.output.clone())),
        );
    } else if !run.active() {
        content = content.child(td_muted("本次运行未生成报告"));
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
            "已选入分享范围 · 以本轮审批为准"
        } else {
            "仅本机对照"
        };
        let mut references = column()
            .gap(px(6.0))
            .child(td_muted(format!("同会话历史摘录 · 非本轮证据 · {label}")));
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
    let mut list = column().gap(px(6.0)).child(td_muted(format!(
        "本轮工具证据 · {} 项",
        run.tool_calls.len()
    )));
    for (index, call) in run.tool_calls.iter().enumerate() {
        let (label, tone) = tool_call_display_status(run, call);
        let class_label = classification_label(&call.classification);
        let class_tone = classification_tone(&call.classification);
        let mut header = view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                text(format!("第 {} 步 · {}", index + 1, call.tool_id))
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
                "critical" => ("严重", Tone::Danger),
                "warning" => ("警告", Tone::Warning),
                _ => ("未知", Tone::Muted),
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
    let mut list = column().gap(px(3.0)).child(td_muted("本轮时间线"));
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

fn tool_call_display_status(run: &Run, call: &ToolCall) -> (&'static str, Tone) {
    if call.status == "unknown" && call.finished_at.is_none() && run.pending() {
        return ("已批准 · 执行中", Tone::Success);
    }
    if call.status == "succeeded" && call.tool_id == "mail.send" {
        return ("已入队 · 未确认送达", Tone::Warning);
    }
    if call.status == "unknown" {
        return ("未核实", Tone::Warning);
    }
    call_status(&call.status)
}

fn run_display_status(run: &Run) -> (&'static str, Tone) {
    if run.status == "needs_attention" {
        if run.tool_calls.iter().any(|call| call.status == "unknown") {
            return ("未核实 · 需关注", Tone::Warning);
        }
        if run
            .events
            .iter()
            .any(|event| event.kind == "approval_invalid")
        {
            return ("审批失效 · 需关注", Tone::Warning);
        }
    }
    run_status(&run.status)
}

fn approval(st: Console, run: &Run) -> View {
    let run_id = run.id;
    let mut panel = column().gap(px(8.0));
    let Some(approval_id) = run.approval_id else {
        return panel.child(error_state("缺少授权信息，请刷新本次运行。"));
    };
    let Some(disclosure) = &run.approval else {
        return panel.child(error_state(
            "无法读取完整审批内容，未开放批准。请刷新本次运行。",
        ));
    };
    let write = disclosure.kind == "tool_call";
    let now = st.tick.get();
    let availability = run_approval_availability(run, now);
    if availability == ApprovalAvailability::Invalid {
        return panel.child(error_state(
            "审批内容或目标不完整，无法授权。请刷新本次运行。",
        ));
    }
    let blocked = availability != ApprovalAvailability::Active;
    let sensitive = is_sensitive_approval(run, approval_id);
    let (message, approve) = if write {
        (
            format!(
                "仅批准执行 {} · 目标 {}。请核对完整参数；下一项写入需另行审批，拒绝即停止后续步骤。",
                disclosure.tool_id, run.destination
            ),
            "批准本次执行",
        )
    } else {
        (model_share_consent(&run.destination), "同意本次分享")
    };
    if let Some(id) = disclosure.connection_id {
        panel = panel.child(td_muted(format!("模型连接 #{id}")));
    }
    panel = panel.child(inline_alert(message, || Tone::Warning));
    if write {
        panel = panel
            .child(detail_line("作用目标", run.destination.clone()))
            .child(detail_line("工具", disclosure.tool_id.clone()))
            .child(render_approval_params(
                &disclosure.tool_id,
                parse_approval_params(&disclosure.params).as_ref(),
            ));
    } else {
        panel = panel
            .child(detail_line("分享目标", run.destination.clone()))
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        text("完整分享内容")
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(preview_block(disclosure.prompt.clone())),
            );
    }
    let expiry = if disclosure.expires_at > 0 {
        pending_expiry(disclosure.expires_at, now)
    } else {
        "到期时间 未知".into()
    };
    panel = panel.child(td_muted(format!("审批 #{approval_id} · {expiry}")));
    if blocked {
        panel = panel.child(inline_alert(
            availability_message(availability).unwrap_or("审批已过期或失效，操作已禁用。"),
            || Tone::Warning,
        ));
        return panel.child(
            action_group()
                .max_w_full()
                .child(status_badge("已过期或失效", || Tone::Danger))
                .child(td_muted("操作已禁用")),
        );
    }
    if sensitive {
        if st.confirm_approval.get() == Some(approval_id) {
            panel = panel.child(inline_alert(
                "敏感写入会直接影响系统服务、数据或外部系统，确认后将立即执行。",
                || Tone::Danger,
            ));
            panel = panel.child(
                action_group()
                    .max_w_full()
                    .child(
                        text("确认执行敏感写入？")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().destructive),
                    )
                    .child(button_secondary_state(
                        "取消",
                        move || st.busy.get(),
                        move || {
                            if !st.busy.get() {
                                st.confirm_approval.set(None);
                            }
                        },
                    ))
                    .child(danger_confirmation(
                        "确认批准敏感操作",
                        move || st.busy.get(),
                        move || st.decide_approval(run_id, approval_id, true),
                    )),
            );
        } else {
            panel = panel.child(
                action_group()
                    .max_w_full()
                    .child(button_danger_outline(
                        "批准敏感操作",
                        move || st.busy.get(),
                        move || st.request_approval_confirm(run_id, approval_id),
                    ))
                    .child(button_secondary_state(
                        "拒绝",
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
                    "拒绝",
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
    format!(
        "将以下完整内容发送给 {destination} 生成摘要？请核对会话标题、任务说明、巡检报告、角色与指令、最多 8 条手动记忆及本轮明确选择的历史摘录。若包含敏感信息请拒绝。审批有效期 15 分钟。"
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
                .child(status_badge(format!("记忆 {}", list.len()), || {
                    Tone::Info
                }))
                .child(status_badge(format!("已固定 {pinned}"), || Tone::Info))
        })),
        action_group().child(icon_button(
            Icon::Refresh,
            "刷新记忆".into(),
            || false,
            busy,
            move || st.refresh_memory(),
        )),
    ));
    body = body.child(when(
        move || st.memories.with(Vec::is_empty),
        || {
            empty_state(
                "尚无记忆",
                Some(
                    "完成运行且启用记忆时，会自动保存摘要；也可以手动添加事实、偏好或指令。".into(),
                ),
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
        "添加记忆",
        Some("手动记录后，运行时会按需参考固定与相关记忆。".into()),
        memory_form(st),
    ));
    body
}

fn memory_row(st: Console, memory: &Memory) -> View {
    let id = memory.id;
    let pinned = memory.pinned;
    let kind_label = memory_kind_label(&memory.kind);
    let kind_tone = memory_kind_tone(&memory.kind);
    let busy = move || st.busy.get();
    let edit = memory.clone();
    let remove = memory.clone();
    let mut meta = format!("#{id}");
    if let Some(run) = memory.source_run_id {
        meta.push_str(&format!(" · 来源运行 #{run}"));
    }
    if let Some(session) = memory.session_id {
        meta.push_str(&format!(" · 会话 #{session}"));
    }
    if memory.updated_at > 0 {
        meta.push_str(&format!(" · 更新 {}", stamp(memory.updated_at)));
    }
    let header = toolbar(
        action_group()
            .max_w_full()
            .child(status_badge(kind_label, move || kind_tone))
            .child(when(
                move || pinned,
                || status_badge("已固定", || Tone::Info),
            ))
            .child(td_muted(format!("#{id}"))),
        action_group()
            .child(
                icon_button(
                    Icon::Bookmark,
                    if pinned {
                        "取消固定".to_string()
                    } else {
                        "固定".to_string()
                    },
                    move || pinned,
                    busy,
                    move || st.toggle_memory(id, pinned),
                )
                .disabled(busy)
                .tooltip(text_tooltip(if pinned {
                    "取消固定"
                } else {
                    "固定"
                })),
            )
            .child(
                icon_button(
                    Icon::Pencil,
                    "编辑记忆".into(),
                    || false,
                    busy,
                    move || st.show(Dialog::MemoryEdit(edit.clone())),
                )
                .disabled(busy)
                .tooltip(text_tooltip("编辑记忆")),
            )
            .child(
                icon_button_danger(Icon::Trash2, "删除记忆".into(), busy, move || {
                    st.show(Dialog::MemoryDelete(remove.clone()))
                })
                .disabled(busy)
                .tooltip(text_tooltip("删除记忆")),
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
        ("fact", "事实"),
        ("preference", "偏好"),
        ("summary", "摘要"),
        ("instruction", "指令"),
    ]
    .into_iter()
    .map(|(k, v)| SelectItem::new(k, v))
    .collect();
    column()
        .gap(px(8.0))
        .child(field_group(
            "记忆内容".into(),
            text_field(
                "例如：服务器只允许在周日凌晨重启".into(),
                st.mem_content,
                move |value| st.mem_content.set(value),
            )
            .multiline(true)
            .h(px(72.0)),
            Some("最多 2000 字。".into()),
        ))
        .child(
            form_grid()
                .child(form_cell(choice_field(
                    "记忆类型".into(),
                    st.mem_kind,
                    kinds,
                    move || st.busy.get(),
                    |_| {},
                )))
                .child(form_cell(check_row(
                    "添加后固定",
                    move || st.mem_pinned.get(),
                    move || st.busy.get(),
                    move |on| st.mem_pinned.set(on),
                )))
                .child(form_cell(button_primary_state(
                    "添加记忆",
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
                    format!("触发器 {} / 10", list.len()),
                    || Tone::Info,
                ))
                .child(status_badge(format!("已启用 {enabled}"), || {
                    Tone::Success
                }))
        })),
        action_group()
            .child(icon_button(
                Icon::Refresh,
                "刷新触发器".into(),
                || false,
                busy,
                move || st.refresh_triggers(),
            ))
            .child(button_primary_state(
                "新建触发器",
                move || st.busy.get() || st.triggers.with(|list| list.len() >= 10),
                move || st.show(Dialog::TriggerEdit(None)),
            )),
    ));
    body = body.child(when(
        move || st.triggers.with(Vec::is_empty),
        move || {
            empty_state(
                "尚无触发器",
                Some("创建定时巡检或健康检查触发，Bot 会按条件自动运行。".into()),
                Some(
                    button_primary_state(
                        "新建触发器",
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

fn trigger_row(st: Console, wide: Memo<bool>, trigger: &Trigger, catalog: &Catalog) -> View {
    let id = trigger.id;
    let enabled = trigger.enabled;
    let kind_label = trigger_kind_label(&trigger.kind);
    let kind_tone = Tone::Info;
    let busy = move || st.busy.get();
    let summary = trigger_summary(trigger, catalog);
    let last = trigger
        .last_fired_at
        .map(stamp)
        .unwrap_or_else(|| "尚未触发".into());
    let next = trigger
        .next_run_at
        .map(stamp)
        .unwrap_or_else(|| "未计划".into());
    let toggle_source = trigger.clone();
    let edit_source = trigger.clone();
    let delete_source = trigger.clone();
    let actions = action_group()
        .max_w_full()
        .child(button_secondary_state("立即运行", busy, move || {
            st.run_trigger(id)
        }))
        .child(button_secondary_state(
            if enabled { "停用" } else { "启用" },
            busy,
            move || st.toggle_trigger(toggle_source.clone()),
        ))
        .child(
            icon_button(
                Icon::Pencil,
                "编辑触发器".into(),
                || false,
                busy,
                move || st.show(Dialog::TriggerEdit(Some(edit_source.clone()))),
            )
            .disabled(busy)
            .tooltip(text_tooltip("编辑触发器")),
        )
        .child(
            icon_button_danger(Icon::Trash2, "删除触发器".into(), busy, move || {
                st.show(Dialog::TriggerDelete(delete_source.clone()))
            })
            .disabled(busy)
            .tooltip(text_tooltip("删除触发器")),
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
                    if enabled { "已启用" } else { "已停用" },
                    move || if enabled { Tone::Success } else { Tone::Danger },
                )),
        )
        .child(paragraph(summary))
        .child(td_muted(format!(
            "冷却 {} · 上次触发 {last} · 下次运行 {next}",
            duration_label(trigger.cooldown_secs)
        )));
    if !trigger.task.trim().is_empty() {
        info = info.child(td_muted(format!("任务：{}", trigger.task)));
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
    title: &str,
    subtitle: Option<&'static str>,
    width: f32,
    body: View,
    submit: impl IntoElement,
) -> impl IntoElement {
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            "取消",
            move || st.busy.get(),
            move || st.close(),
        ))
        .child(submit);
    let content = column()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || st.error.get().map(error_state)))
        .child(body);
    let mut modal = ModalFrame::new(
        title.to_owned(),
        width,
        Rc::new(move || st.close()),
        content,
    )
    .footer(footer);
    if let Some(subtitle) = subtitle {
        modal = modal.subtitle(subtitle);
    }
    modal_frame(modal)
}

fn bot_delete_dialog(st: Console, id: i64, name: String) -> impl IntoElement {
    dialog_frame(
        st,
        "删除 Bot",
        Some("删除后会话、运行记录、记忆与触发器将一并移除，无法恢复。"),
        420.0,
        column().child(paragraph(format!(
            "删除“{name}”及其所有会话、运行记录、记忆和触发器？此操作无法撤销。"
        ))),
        danger_confirmation(
            "确认删除 Bot",
            move || st.busy.get(),
            move || st.delete_bot(id),
        ),
    )
}

fn run_cancel_dialog(st: Console, id: i64) -> impl IntoElement {
    dialog_frame(
        st,
        "确认取消运行",
        None,
        440.0,
        column().child(inline_alert(
            t!("platform5_bot_cancel_run_scope", id = id),
            || Tone::Danger,
        )),
        danger_confirmation(
            t!("platform5_bot_cancel_run"),
            move || st.busy.get(),
            move || st.change_run(id, true),
        ),
    )
}

fn session_create_dialog(st: Console, bot: i64) -> impl IntoElement {
    let title = signal(String::new());
    let save = move || {
        let value = title.get_untracked().trim().to_string();
        if value.is_empty() {
            st.error.set(Some("请填写会话名称。".into()));
            return;
        }
        if value.chars().count() > 120 {
            st.error.set(Some("会话名称不能超过 120 字。".into()));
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
        "新建会话",
        Some("新会话会保存该 Bot 的后续运行记录。"),
        420.0,
        column().child(field_group(
            "会话名称".into(),
            text_field("例如，周末维护".into(), title, move |s| title.set(s))
                .on_submit(move |_: &str| save()),
            None,
        )),
        button_primary_state(
            working_label("创建会话", move || st.busy.get()),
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
            st.error.set(Some("请填写会话名称。".into()));
            return;
        }
        if value.chars().count() > 120 {
            st.error.set(Some("会话名称不能超过 120 字。".into()));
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
        "重命名会话",
        Some("仅修改显示名称，不影响历史运行记录。"),
        420.0,
        column().child(field_group(
            "会话名称".into(),
            text_field("会话名称".into(), title, move |s| title.set(s))
                .on_submit(move |_: &str| save()),
            None,
        )),
        button_primary_state(
            working_label("保存名称", move || st.busy.get()),
            move || st.busy.get() || title.with(|v| v.trim().is_empty()),
            save,
        ),
    )
}

fn session_delete_dialog(st: Console, session: Session) -> impl IntoElement {
    let id = session.id;
    let title = session.title;
    dialog_frame(
        st,
        "删除会话",
        Some("删除后该会话的运行记录将无法恢复。"),
        420.0,
        column().child(paragraph(format!(
            "删除会话“{title}”及其全部运行记录？此操作无法撤销。"
        ))),
        danger_confirmation(
            "确认删除会话",
            move || st.busy.get(),
            move || {
                st.request(async move {
                    crate::api_delete_ok_authed(&format!("{SESSIONS}/{id}")).await?;
                    st.dialog.set(None);
                    st.notice.set(Some(t!("platform5_bot_session_deleted")));
                    let was_current = st
                        .current
                        .with_untracked(|s| s.as_ref().is_some_and(|s| s.id == id));
                    st.sessions.update(|list| list.retain(|s| s.id != id));
                    if was_current {
                        let next = st
                            .sessions
                            .with_untracked(|list| list.first().map(|s| s.id));
                        st.reset_draft();
                        st.session_target.set(None);
                        st.current.set(None);
                        st.runs.set(Vec::new());
                        if let Some(next) = next {
                            st.load_session(next).await?;
                        }
                    }
                    Ok(())
                });
            },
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
            st.error.set(Some("请填写记忆内容。".into()));
            return;
        }
        if content.chars().count() > 2000 {
            st.error.set(Some("记忆内容不能超过 2000 字。".into()));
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
        "编辑记忆",
        Some("修改后的记忆会在后续运行中生效。"),
        520.0,
        column()
            .gap(px(8.0))
            .child(field_group(
                "记忆内容".into(),
                text_field("记忆内容".into(), form.content, move |value| {
                    form.content.set(value)
                })
                .multiline(true)
                .h(px(110.0)),
                Some("最多 2000 字。".into()),
            ))
            .child(check_row(
                "固定此记忆",
                move || form.pinned.get(),
                move || st.busy.get(),
                move |on| form.pinned.set(on),
            )),
        button_primary_state(
            working_label("保存修改", move || st.busy.get()),
            move || st.busy.get(),
            save,
        ),
    )
}

fn memory_delete_dialog(st: Console, memory: Memory) -> impl IntoElement {
    let id = memory.id;
    let content = memory.content;
    dialog_frame(
        st,
        "删除记忆",
        Some("删除后该记忆无法恢复。"),
        420.0,
        column()
            .child(paragraph("删除这条记忆？此操作无法撤销。"))
            .child(muted_text(content)),
        danger_confirmation(
            "确认删除",
            move || st.busy.get(),
            move || {
                st.request(async move {
                    crate::api_delete_ok_authed(&format!("{MEMORY}/{id}")).await?;
                    st.dialog.set(None);
                    st.memories.update(|list| list.retain(|m| m.id != id));
                    st.notice.set(Some(t!("platform5_bot_memory_deleted")));
                    Ok(())
                });
            },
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
    max_tool_calls: Signal<String>,
}

impl Editor {
    fn submit(self, st: Console) {
        let Some(max_tool_calls) = self
            .max_tool_calls
            .with_untracked(|s| parse_max_tool_calls(s))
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
            "请填写 Bot 名称。"
        } else if config.name.chars().count() > 64 {
            "Bot 名称不能超过 64 字。"
        } else if config.description.chars().count() > 300 {
            "描述不能超过 300 字。"
        } else if config.instructions.chars().count() > 4000 {
            "角色与指令不能超过 4000 字。"
        } else if config.tools.is_empty() {
            "请至少授权一个工具。"
        } else if has_connections(&config.tools) && config.connection_ids.is_empty() {
            "请选择允许检查的连接，或取消连接检查。"
        } else if config.runtime == "llm" && config.connection_id.is_none() {
            "请选择模型连接，或改用其他运行方式。"
        } else if !st
            .catalog
            .with_untracked(|catalog| catalog.available(&config))
        {
            "部分运行方式、工具、技能或连接已不可用，请重新选择。"
        } else {
            st.save(self.id, config);
            return;
        };
        st.error.set(Some(error.into()));
    }
}

fn tool_grants(catalog: &Catalog, selected: Signal<Vec<String>>, busy: Signal<bool>) -> View {
    let mut groups = column().gap(px(8.0));
    for (_, name, tools) in grouped_tools(catalog) {
        let mut rows = column().gap(px(4.0));
        for tool in tools {
            let key = signal(tool.id.clone());
            let id = tool.id.clone();
            let class_label = classification_label(&tool.classification);
            let class_tone = classification_tone(&tool.classification);
            let write = is_write(tool);
            let permission = if tool.permission.trim().is_empty() {
                String::new()
            } else {
                format!(" · 权限 {}", tool.permission)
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
                            || status_badge("需逐次审批", || Tone::Warning),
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
        "编辑 Bot"
    } else {
        "新建 Bot"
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
            max_tool_calls: signal(config.max_tool_calls.to_string()),
        };
        let mut body = column()
            .gap(px(SECTION_GAP))
            .child(
                form_grid()
                    .child(form_cell(field_group(
                        "Bot 名称".into(),
                        text_field("例如，日常巡检".into(), ed.name, move |s| {
                            ed.name.set(s)
                        })
                        .on_submit(move |_: &str| ed.submit(st)),
                        Some("最多 64 字。".into()),
                    )))
                    .child(form_cell(choice_field(
                        "运行方式".into(),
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
                "描述".into(),
                text_field(
                    "这个 Bot 负责什么（可选）".into(),
                    ed.description,
                    move |s| ed.description.set(s),
                )
                .multiline(true)
                .h(px(60.0)),
                Some("最多 300 字。".into()),
            ))
            .child(field_group(
                "角色与指令".into(),
                text_field(
                    "描述角色、边界和输出偏好（可选）".into(),
                    ed.instructions,
                    move |s| ed.instructions.set(s),
                )
                .multiline(true)
                .h(px(110.0)),
                Some("最多 4000 字；仅用于生成摘要与判断，不直接执行命令。".into()),
            ));
        if outdated {
            body = body.child(inline_alert(
                "原配置有不可用的选项。保存前请核对运行方式、工具、技能和连接。",
                || Tone::Warning,
            ));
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
                        return inline_alert(
                            "请先在连接中心启用模型连接，或改用其他运行方式。",
                            || Tone::Warning,
                        );
                    }
                    choice_field(
                        "选择模型连接".into(),
                        ed.model,
                        model_items.clone(),
                        busy,
                        move |_| st.error.set(None),
                    )
                },
            ))
            .child(dynamic(move || {
                let text = if ed.runtime.with(|v| v == "local") {
                    "在本机执行工具并生成报告，无需模型账号。"
                } else if ed.runtime.with(|v| v == "llm") {
                    "每次单独同意后，才会向模型发送会话标题、任务说明、巡检报告、角色与指令、最多 8 条手动记忆及本轮主动选择的历史摘录。"
                } else {
                    "在本机执行工具；批准后将会话标题、任务说明、巡检报告、角色与指令、最多 8 条手动记忆及本轮主动选择的历史摘录交给隔离 CLI 处理。"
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
                    format!("默认工具：{}", defaults.join("、"))
                } else {
                    format!("{} · 默认工具：{}", skill.description, defaults.join("、"))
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
                "技能".into(),
                grid,
                Some("技能可作自选工具的起点。全面巡检（日常巡检）、服务诊断、备份检查还可作为固定 Runbook；请同时授权列出的全部工具。".into()),
            ));
        }
        body = body
            .child(field_group(
                nsh_core::t!("pages.bots.max_tool_calls"),
                text_field(default_max_tool_calls().to_string(), ed.max_tool_calls, move |v| {
                    ed.max_tool_calls.set(v);
                    st.error.set(None);
                })
                .on_submit(move |_: &str| ed.submit(st)),
                Some(nsh_core::t!("pages.bots.budget_hint")),
            ))
            .child(field_group(
                "工具授权".into(),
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
                    return inline_alert(
                        "暂无可检查的连接，请在连接中心启用账号或取消连接检查。",
                        || Tone::Warning,
                    );
                }
                field_group(
                    "账号范围".into(),
                    form_grid().children(accounts.iter().map(|(id, title)| {
                        account_choice(*id, title.clone(), ed.accounts, st.busy)
                    })),
                    Some("仅查看已选连接的状态，不读取账号名称或备注。".into()),
                )
            },
        ));
        body = body
            .child(check_row(
                "启用记忆",
                move || ed.memory.get(),
                move || st.busy.get(),
                move |on| ed.memory.set(on),
            ))
            .child(td_muted(
                "开启后自动保存本地摘要；仅手动记忆会进入分享预览，历史运行需另行选择。",
            ));
        (ed, body)
    });
    dialog_frame(
        st,
        title,
        Some("配置运行方式、工具授权与上下文边界；写操作仍需逐次审批。"),
        620.0,
        body,
        button_primary_state(
            working_label(
                if id.is_some() {
                    "保存修改"
                } else {
                    "创建 Bot"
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
    interval: Signal<String>,
    unit: Signal<String>,
    checks: Signal<Vec<String>>,
    condition: Signal<String>,
    cooldown: Signal<String>,
    task: Signal<String>,
    enabled: Signal<bool>,
}

impl TriggerForm {
    fn new(trigger: Option<&Trigger>) -> Self {
        let (interval, unit) = match trigger.and_then(|t| t.interval_secs) {
            Some(secs) if secs >= 3600 && secs % 3600 == 0 => {
                ((secs / 3600).to_string(), "3600".to_string())
            }
            Some(secs) => (((secs + 59) / 60).max(1).to_string(), "60".to_string()),
            None => ("60".to_string(), "60".to_string()),
        };
        let cooldown = trigger
            .map(|t| ((t.cooldown_secs + 59) / 60).max(1).to_string())
            .unwrap_or_else(|| "30".to_string());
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
            st.error
                .set(Some("触发器名称不能为空且不超过 64 字。".into()));
            return;
        }
        let kind = self.kind.get_untracked();
        let condition = self.condition.get_untracked();
        let cooldown_min: i64 = match self.cooldown.get_untracked().trim().parse() {
            Ok(value) if (1..=1440).contains(&value) => value,
            _ => {
                st.error.set(Some("冷却时间请输入 1–1440 分钟。".into()));
                return;
            }
        };
        let cooldown_secs = cooldown_min * 60;
        let task = self.task.get_untracked().trim().to_string();
        if task.chars().count() > 500 {
            st.error.set(Some("任务说明不能超过 500 字。".into()));
            return;
        }
        let (interval_secs, check_ids) = if kind == "interval" {
            let count: i64 = match self.interval.get_untracked().trim().parse() {
                Ok(value) if value > 0 => value,
                _ => {
                    st.error.set(Some("触发间隔请输入正整数。".into()));
                    return;
                }
            };
            let unit: i64 = self.unit.get_untracked().parse().unwrap_or(60);
            let secs = count.saturating_mul(unit);
            if !(300..=2_592_000).contains(&secs) {
                st.error
                    .set(Some("触发间隔需在 5 分钟到 30 天之间。".into()));
                return;
            }
            (Some(secs), Vec::new())
        } else {
            let checks = self.checks.get_untracked();
            if checks.is_empty() {
                st.error.set(Some("请至少选择一项健康检查。".into()));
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
                    .child(form_cell(field_group(
                        "触发间隔".into(),
                        text_field("例如，60".into(), form.interval, move |v| {
                            form.interval.set(v)
                        }),
                        Some("5 分钟 – 30 天。".into()),
                    )))
                    .child(form_cell(choice_field(
                        "间隔单位".into(),
                        form.unit,
                        vec![
                            SelectItem::new("60", "分钟"),
                            SelectItem::new("3600", "小时"),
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
                        "触发条件".into(),
                        form.condition,
                        vec![
                            SelectItem::new("any_alert", "任意警告或严重"),
                            SelectItem::new("any_critical", "仅严重"),
                        ],
                        busy,
                        |_| {},
                    ))
                    .child(field_group(
                        "健康检查项".into(),
                        form_grid().children(rows),
                        Some("至少选择一项；需要当前账号具有对应检查权限。".into()),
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
                    "触发器名称".into(),
                    text_field("例如，每日磁盘巡检".into(), form.name, move |v| {
                        form.name.set(v)
                    }),
                    Some("最多 64 字。".into()),
                )))
                .child(form_cell(choice_field(
                    "触发类型".into(),
                    form.kind,
                    vec![
                        SelectItem::new("interval", "定时"),
                        SelectItem::new("health", "健康检查"),
                    ],
                    busy,
                    move |_| st.error.set(None),
                ))),
        )
        .child(kind_fields)
        .child(field_group(
            "冷却时间（分钟）".into(),
            text_field("例如，30".into(), form.cooldown, move |v| {
                form.cooldown.set(v)
            }),
            Some("两次自动触发之间的最短间隔，1–1440 分钟。".into()),
        ))
        .child(field_group(
            "任务说明（可选）".into(),
            text_field(
                "留空使用默认任务：自动巡检：触发器名称".into(),
                form.task,
                move |v| form.task.set(v),
            )
            .multiline(true)
            .h(px(72.0)),
            Some("最多 500 字。".into()),
        ))
        .child(check_row(
            "启用此触发器",
            move || form.enabled.get(),
            move || st.busy.get(),
            move |on| form.enabled.set(on),
        ));
    dialog_frame(
        st,
        if editing {
            "编辑触发器"
        } else {
            "新建触发器"
        },
        Some("按固定间隔或健康检查结果自动发起巡检运行。"),
        620.0,
        body,
        button_primary_state(
            working_label(
                if editing {
                    "保存修改"
                } else {
                    "创建触发器"
                },
                busy,
            ),
            busy,
            move || form.submit(st, bot),
        ),
    )
}

fn trigger_delete_dialog(st: Console, trigger: Trigger) -> impl IntoElement {
    let id = trigger.id;
    let name = trigger.name;
    dialog_frame(
        st,
        "删除触发器",
        Some("删除后该触发器不再自动运行，已发起的运行不受影响。"),
        420.0,
        column().child(paragraph(format!(
            "删除触发器“{name}”？此操作无法撤销，已发起的运行不受影响。"
        ))),
        danger_confirmation(
            "确认删除",
            move || st.busy.get(),
            move || {
                st.request(async move {
                    crate::api_delete_ok_authed(&format!("{TRIGGERS}/{id}")).await?;
                    st.dialog.set(None);
                    st.trigger_note.set(None);
                    st.triggers.update(|list| list.retain(|t| t.id != id));
                    st.notice.set(Some(t!("platform5_bot_trigger_deleted")));
                    Ok(())
                });
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_budget_requires_an_integer_in_the_inclusive_range() {
        assert_eq!(parse_max_tool_calls(" 1 "), Some(1));
        assert_eq!(parse_max_tool_calls("100"), Some(100));
        for value in [
            "",
            " ",
            "0",
            "-1",
            "101",
            "1.5",
            "2e1",
            "20次",
            "18446744073709551616",
        ] {
            assert_eq!(parse_max_tool_calls(value), None, "{value:?}");
        }
    }

    #[test]
    fn bot_updates_preserve_custom_limits_and_old_configs_use_the_creation_budget() {
        let old: Bot = serde_json::from_value(json!({"id": 4, "name": "巡检"})).unwrap();
        assert_eq!(old.config.max_tool_calls, 20);
        assert_eq!(json!(Catalog::default().preset())["max_tool_calls"], 20);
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
        assert!(pending_expiry(1_000, 500).contains("剩余约 9 分钟"));
        assert!(pending_expiry(1_000, 1_000).contains("已到到期时间"));
    }

    #[test]
    fn bot_queued_and_unverified_statuses_do_not_claim_completed() {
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
    }

    #[test]
    fn param_default_only_prefills_backup_kind() {
        assert_eq!(param_default("backup.create", "kind"), "system");
        assert_eq!(param_default("backup.create", "name"), "");
        assert_eq!(param_default("service.restart", "unit"), "");
    }

    #[test]
    fn model_share_consent_discloses_server_payload() {
        let text = model_share_consent("模型 A");
        assert!(text.contains("会话标题"));
        assert!(text.contains("任务说明"));
        assert!(text.contains("巡检报告"));
        assert!(text.contains("角色与指令"));
        assert!(text.contains("手动记忆"));
        assert!(text.contains("明确选择的历史摘录"));
        assert!(text.contains("模型 A"));
        assert!(text.contains("15 分钟"));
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
        assert_eq!(trigger_label(&run), "Webhook 触发");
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
        use nsh_core::{
            ApproxTextEngine, Core, MountItem, Points, Size,
            element::{Environment, Root},
            platform::Os,
        };
        let size = Size::new(Points(720.), Points(560.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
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
}
