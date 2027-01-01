//! 审批中心：模型分享与工具调用授权都在这里逐次确认。

mod intercept;

use std::time::Duration;

use nsh_base::{AlertDialogResult, alert_dialog, tab, tabs, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use crate::{
    api_get_authed, api_post_authed,
    hub_ui::{approval_status, classification_view, clip, copyable_value, run_status, stamp},
    icons::Icon,
    ui::{
        Tone, button_danger_outline, button_primary_state, button_secondary_state, card,
        icon_button, inline_alert, mono_font, status_badge,
    },
    ui_layout::{
        SECTION_GAP, action_group, empty_state, error_state, loading_state, page_shell,
        table_panel, td_muted, toolbar,
    },
};

const API: &str = "/api/v1/approvals";

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Approval {
    id: i64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    bot_name: String,
    #[serde(default)]
    run_id: i64,
    #[serde(default)]
    tool_id: String,
    #[serde(default)]
    classification: String,
    #[serde(default)]
    destination: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    params: Option<serde_json::Value>,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    expires_at: i64,
    #[serde(default)]
    decided_at: Option<i64>,
}

#[derive(Deserialize)]
struct ApprovalList {
    #[serde(default)]
    items: Vec<Approval>,
    #[serde(default)]
    pending_count: i64,
}

#[derive(Deserialize)]
struct RunAck {
    #[serde(default)]
    status: String,
    #[serde(default)]
    output: String,
}

#[derive(Clone, PartialEq)]
struct Outcome {
    message: SharedString,
    tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalAvailability {
    Active,
    Expired,
    Invalid,
}

pub(crate) fn availability_message(availability: ApprovalAvailability) -> Option<String> {
    match availability {
        ApprovalAvailability::Active => None,
        ApprovalAvailability::Expired => Some(t!("platform6_approval_availability_message")),
        ApprovalAvailability::Invalid => Some(t!("platform6_approval_availability_message_2")),
    }
}

fn approval_availability(approval: &Approval, now: i64) -> ApprovalAvailability {
    if approval.status != "pending" {
        return ApprovalAvailability::Invalid;
    }
    if approval.expires_at <= now {
        return ApprovalAvailability::Expired;
    }
    let complete = match approval.kind.as_str() {
        "model_share" => !approval.preview.trim().is_empty(),
        "tool_call" => reviewable_write(
            &approval.tool_id,
            &approval.classification,
            approval.params.as_ref(),
        ),
        _ => false,
    };
    if complete && !approval.destination.trim().is_empty() {
        ApprovalAvailability::Active
    } else {
        ApprovalAvailability::Invalid
    }
}

pub(crate) fn reviewable_write(
    tool_id: &str,
    classification: &str,
    params: Option<&serde_json::Value>,
) -> bool {
    !tool_id.trim().is_empty()
        && matches!(classification, "write" | "sensitive_write")
        && params
            .and_then(serde_json::Value::as_object)
            .is_some_and(|p| p.keys().any(|key| key != "_binding"))
}

pub(crate) fn parse_approval_params(raw: &str) -> Option<serde_json::Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

// Public arguments in ToolSpec order, shared by approval previews and prefix rules.
const WRITE_TOOL_PARAMS: &[(&str, &[&str])] = &[
    ("service.restart", &["unit"]),
    ("backup.create", &["kind", "target_id", "name"]),
    (
        "mail.send",
        &[
            "account_id",
            "to_addrs",
            "cc_addrs",
            "bcc_addrs",
            "subject",
            "body_text",
        ],
    ),
    ("room.handoff", &["room_id", "member_id", "content"]),
    ("room.message.send", &["room_id", "content"]),
    ("room.merge.approve", &["room_id", "job_id"]),
    ("certificate.renew", &["certificate_id"]),
    ("app.restart", &["app_id", "variant_id"]),
];

fn param_order(tool_id: &str) -> &'static [&'static str] {
    WRITE_TOOL_PARAMS
        .iter()
        .find(|(id, _)| *id == tool_id)
        .map_or(&[], |(_, params)| *params)
}

fn param_label(name: &str) -> String {
    match name {
        "account_id" => t!("platform6_approval_param_label_account_id"),
        "to_addrs" => t!("mailagg_ui.to"),
        "cc_addrs" => t!("mailagg_ui.cc"),
        "bcc_addrs" => t!("platform6_approval_param_label_bcc_addrs"),
        "subject" => t!("platform6_approval_param_label_subject"),
        "body_text" => t!("platform6_approval_param_label_body_text"),
        "room_id" => t!("platform6_approval_param_label_room_id"),
        "member_id" => t!("platform6_approval_param_label_member_id"),
        "job_id" => t!("platform6_approval_param_label_job_id"),
        "content" => t!("platform6_approval_param_label_content"),
        "certificate_id" => t!("platform6_approval_param_label_certificate_id"),
        "app_id" => t!("platform6_approval_param_label_app_id"),
        "variant_id" => t!("platform6_approval_param_label_variant_id"),
        other => other.to_owned(),
    }
}

fn is_multiline_param(name: &str, value: &str) -> bool {
    matches!(name, "body_text" | "content") || value.contains('\n')
}

fn format_binding_detail(tool_id: &str, binding: &str) -> String {
    if tool_id == "room.merge.approve"
        && let Some((digest, detail)) = binding.split_once(':')
        && let Some((head, tail)) = detail.split_once(':')
        && let Some((base, gate)) = tail.split_once(':')
    {
        return t!(
            "platform6_approval_format_binding_detail",
            digest = digest,
            head = head,
            base = base,
            gate = gate
        );
    }
    binding.to_string()
}

fn param_value_block(name: &str, value: &serde_json::Value) -> View {
    let raw = match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => t!("platform6_approval_param_value_block"),
        other => other.to_string(),
    };
    let mut col = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(
            text(param_label(name).to_string())
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    if raw.is_empty() {
        col = col.child(
            text(t!("platform6_approval_param_value_block_2"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );
    } else if is_multiline_param(name, &raw) {
        col = col.child(preview_block(raw));
    } else {
        col = col.child(
            text(raw)
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().foreground),
        );
    }
    col
}

pub(crate) fn render_approval_params(tool_id: &str, params: Option<&serde_json::Value>) -> View {
    let mut col = view().w_full().min_w(px(0.0)).flex_col().gap(px(8.0));
    let Some(serde_json::Value::Object(map)) = params else {
        return col.child(
            text(t!("platform6_approval_render_approval_params"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );
    };
    let mut keys: Vec<String> = Vec::new();
    for &key in param_order(tool_id) {
        if map.contains_key(key) && key != "_binding" {
            keys.push(key.to_string());
        }
    }
    let mut rest: Vec<String> = map
        .keys()
        .filter(|key| key.as_str() != "_binding" && !keys.iter().any(|k| k == *key))
        .cloned()
        .collect();
    rest.sort();
    keys.extend(rest);

    if keys.is_empty() {
        col = col.child(
            text(t!("platform6_approval_render_approval_params_2"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );
    } else {
        let mut fields = view().w_full().min_w(px(0.0)).flex_col().gap(px(6.0));
        for key in keys {
            if let Some(value) = map.get(&key) {
                fields = fields.child(param_value_block(&key, value));
            }
        }
        col = col.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(t!("platform6_approval_render_approval_params_3"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(fields),
        );
    }

    if let Some(binding) = map.get("_binding").and_then(serde_json::Value::as_str) {
        let detail = format_binding_detail(tool_id, binding);
        col = col.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(t!("platform6_approval_render_approval_params_4"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(code_block(detail)),
        );
    }
    col
}

fn decide_outcome(
    id: i64,
    approve: bool,
    classification: &str,
    tool_id: &str,
    run: &RunAck,
) -> Outcome {
    let snippet = clip(run.output.trim(), 180);
    if !approve {
        let status = run_status(&run.status).0;
        let message = if run.status == "cancelled" {
            t!("platform6_approval_decide_outcome", id = id)
        } else if snippet.is_empty() {
            t!(
                "platform6_approval_decide_outcome_2",
                id = id,
                status = status
            )
        } else {
            t!(
                "platform6_approval_decide_outcome_3",
                id = id,
                status = status,
                snippet = snippet
            )
        };
        return Outcome {
            message: SharedString::from(message),
            tone: Tone::Info,
        };
    }
    if run.status == "needs_attention" {
        let detail = if snippet.is_empty() {
            t!("platform6_approval_decide_outcome_4")
        } else {
            t!("platform6_approval_decide_outcome_5", snippet = snippet)
        };
        return Outcome {
            message: SharedString::from(t!(
                "platform6_approval_decide_outcome_6",
                id = id,
                detail = detail
            )),
            tone: Tone::Warning,
        };
    }
    if run.status == "running" || run.status == "queued" || run.status == "waiting_approval" {
        let status = run_status(&run.status).0;
        let detail = if tool_id == "mail.send" || classification == "sensitive_write" {
            t!("platform6_approval_decide_outcome_7")
        } else {
            t!("platform6_approval_decide_outcome_8")
        };
        let message = if snippet.is_empty() {
            t!(
                "platform6_approval_decide_outcome_9",
                id = id,
                status = status,
                detail = detail
            )
        } else {
            t!(
                "platform6_approval_decide_outcome_10",
                id = id,
                status = status,
                detail = detail,
                snippet = snippet
            )
        };
        return Outcome {
            message: SharedString::from(message),
            tone: Tone::Info,
        };
    }
    if tool_id == "mail.send" && run.status == "succeeded" {
        let message = if snippet.is_empty() {
            t!("platform6_approval_decide_outcome_11", id = id)
        } else {
            t!(
                "platform6_approval_decide_outcome_12",
                id = id,
                snippet = snippet
            )
        };
        return Outcome {
            message: SharedString::from(message),
            tone: Tone::Info,
        };
    }
    let status = run_status(&run.status).0;
    let message = if snippet.is_empty() {
        t!(
            "platform6_approval_decide_outcome_13",
            id = id,
            status = status
        )
    } else {
        t!(
            "platform6_approval_decide_outcome_14",
            id = id,
            status = status,
            snippet = snippet
        )
    };
    Outcome {
        message: SharedString::from(message),
        tone: if run.status == "failed" {
            Tone::Danger
        } else {
            Tone::Success
        },
    }
}

/// The one native confirmation on screen, with the approval snapshot it was
/// issued for (id, expiry and risk content) and its closing handle.
#[derive(Clone)]
struct Confirmation {
    seq: u64,
    approval: Approval,
    closer: DialogCloser,
}

impl PartialEq for Confirmation {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
    }
}

impl Confirmation {
    /// Whether the current approval still is the exact one the dialog asked
    /// about, and is still active.
    fn matches(&self, current: &Approval, now: i64) -> bool {
        self.approval == *current
            && approval_availability(current, now) == ApprovalAvailability::Active
    }
}

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    items: Signal<Vec<Approval>>,
    pending_count: Signal<i64>,
    loading: Signal<bool>,
    loaded: Signal<bool>,
    deciding: Signal<Option<i64>>,
    confirm: Signal<Option<Confirmation>>,
    confirm_seq: Signal<u64>,
    expanded: Signal<Vec<i64>>,
    error: Signal<Option<SharedString>>,
    outcome: Signal<Option<Outcome>>,
    request_id: Signal<u64>,
    tick: Signal<i64>,
}

impl State {
    fn new() -> Self {
        let st = Self {
            owner: Owner::current(),
            items: signal(Vec::new()),
            pending_count: signal(0),
            loading: signal(true),
            loaded: signal(false),
            deciding: signal(None),
            confirm: signal(None),
            confirm_seq: signal(0),
            expanded: signal(Vec::new()),
            error: signal(None),
            outcome: signal(None),
            request_id: signal(0),
            tick: signal(now_secs()),
        };
        // Leaving the approvals page takes its native confirmation with it.
        st.owner.run(|| {
            cleanup(move || st.drop_confirm());
        });
        st
    }

    /// Takes down the one active confirmation: cancels the dialog and clears
    /// the signal so any answer arriving later is ignored.
    fn drop_confirm(self) {
        let current = self.confirm.get_untracked();
        if current.is_some() {
            self.confirm.set(None);
            if let Some(confirm) = current {
                confirm.closer.close();
            }
        }
    }

    fn reconcile_confirm(self) {
        let now = now_secs();
        let current = self.confirm.get_untracked();
        let valid = current.as_ref().is_some_and(|confirm| {
            self.items.with_untracked(|items| {
                items
                    .iter()
                    .find(|item| item.id == confirm.approval.id)
                    .is_some_and(|item| confirm.matches(item, now))
            })
        });
        if !valid {
            self.drop_confirm();
        }
    }

    fn request_confirm(self, id: i64) {
        if self.deciding.get_untracked().is_some() {
            return;
        }
        self.reconcile_confirm();
        if self.confirm.get_untracked().is_some() {
            return;
        }
        let now = now_secs();
        self.tick.set(now);
        let Some(approval) = self.items.with_untracked(|items| {
            items
                .iter()
                .find(|item| item.id == id)
                .filter(|item| {
                    item.classification == "sensitive_write"
                        && approval_availability(item, now) == ApprovalAvailability::Active
                })
                .cloned()
        }) else {
            return;
        };
        let shown = alert_dialog()
            .title(t!("platform6_approval_sensitive_prompt"))
            .description(t!(
                "platform6_approval_sensitive_target",
                target = approval.destination.as_str()
            ))
            .cancel("cancel", t!("common.cancel"))
            .destructive("approve", t!("platform6_approval_confirm_sensitive"))
            .close_on_escape(true)
            .show();
        let Some(closer) = shown.closer() else {
            return;
        };
        let seq = self.confirm_seq.get_untracked() + 1;
        self.confirm_seq.set(seq);
        self.confirm.set(Some(Confirmation {
            seq,
            approval,
            closer,
        }));
        crate::spawn_root(self.owner, async move {
            self.answer_confirm(seq, shown.await);
        });
    }

    /// Only an explicit "approve" answer for the still-active dialog may reach
    /// `decide`, which re-checks the latest approval before any POST.
    fn answer_confirm(self, seq: u64, reply: Result<AlertDialogResult, String>) {
        let approved = reply
            .as_ref()
            .is_ok_and(|result| result.action.as_deref() == Some("approve"));
        let current = self.confirm.get_untracked();
        if !current.as_ref().is_some_and(|confirm| confirm.seq == seq) {
            return;
        }
        if !approved {
            self.drop_confirm();
            return;
        }
        let id = current.expect("checked above").approval.id;
        self.decide(id, true);
    }

    fn toggle_expanded(self, id: i64) {
        self.tick.set(now_secs());
        self.reconcile_confirm();
        self.expanded.update(|list| {
            if let Some(pos) = list.iter().position(|item| *item == id) {
                list.remove(pos);
            } else {
                list.push(id);
            }
        });
    }

    fn refresh(self) {
        let request = self.request_id.get_untracked() + 1;
        self.request_id.set(request);
        self.tick.set(now_secs());
        self.loading.set(true);
        self.drop_confirm();
        crate::spawn_root(self.owner, async move {
            let result = api_get_authed::<ApprovalList>(&format!("{API}?status=all")).await;
            if self.request_id.get_untracked() != request {
                return;
            }
            match result {
                Ok(list) => {
                    self.items.set(list.items);
                    self.pending_count.set(list.pending_count);
                    self.error.set(None);
                }
                Err(message) => self.error.set(Some(SharedString::from(message))),
            }
            self.tick.set(now_secs());
            self.reconcile_confirm();
            self.loaded.set(true);
            self.loading.set(false);
        });
    }

    fn poll(self) {
        if self.loading.get_untracked() || self.deciding.get_untracked().is_some() {
            return;
        }
        self.tick.set(now_secs());
        self.reconcile_confirm();
        let has_pending = self.pending_count.get_untracked() > 0
            || self
                .items
                .with_untracked(|items| items.iter().any(|item| item.status == "pending"));
        if !has_pending {
            return;
        }
        let request = self.request_id.get_untracked() + 1;
        self.request_id.set(request);
        crate::spawn_root(self.owner, async move {
            let result = api_get_authed::<ApprovalList>(&format!("{API}?status=all")).await;
            self.apply_poll(request, result);
        });
    }

    fn apply_poll(self, request: u64, result: Result<ApprovalList, String>) {
        if self.request_id.get_untracked() != request {
            return;
        }
        match result {
            Ok(list) => {
                self.items.set(list.items);
                self.pending_count.set(list.pending_count);
                self.error.set(None);
            }
            Err(message) => self.error.set(Some(SharedString::from(message))),
        }
        self.tick.set(now_secs());
        self.reconcile_confirm();
    }

    fn decide(self, id: i64, approve: bool) {
        if self.deciding.get_untracked().is_some() {
            return;
        }
        let now = now_secs();
        self.tick.set(now);
        let target = self
            .items
            .with_untracked(|items| items.iter().find(|item| item.id == id).cloned());
        let Some(approval) = target else {
            self.drop_confirm();
            return;
        };
        let availability = approval_availability(&approval, now);
        if availability != ApprovalAvailability::Active {
            self.drop_confirm();
            self.outcome.set(Some(Outcome {
                message: SharedString::from(t!(
                    "platform6_approval_decide",
                    id = id,
                    value = availability_message(availability)
                        .unwrap_or_else(|| t!("platform6_approval_unavailable"))
                )),
                tone: Tone::Danger,
            }));
            self.refresh();
            return;
        }
        if approve && approval.classification == "sensitive_write" {
            let Some(confirm) = self.confirm.get_untracked() else {
                return;
            };
            if !confirm.matches(&approval, now) {
                self.drop_confirm();
                return;
            }
            // One-shot consumption: the native confirmation is now spent.
            self.confirm.set(None);
        } else {
            self.drop_confirm();
        }
        self.deciding.set(Some(id));
        self.error.set(None);
        self.outcome.set(None);
        let classification = approval.classification;
        let tool_id = approval.tool_id;
        crate::spawn_root(self.owner, async move {
            let action = if approve { "approve" } else { "deny" };
            let path = format!("{API}/{id}/{action}");
            let result = api_post_authed::<RunAck>(&path, &json!({})).await;
            self.deciding.set(None);
            match result {
                Ok(run) => {
                    self.outcome.set(Some(decide_outcome(
                        id,
                        approve,
                        &classification,
                        &tool_id,
                        &run,
                    )));
                    self.refresh();
                }
                Err(message) => {
                    self.outcome.set(Some(Outcome {
                        message: SharedString::from(t!(
                            "platform6_approval_decide_2",
                            id = id,
                            message = message
                        )),
                        tone: Tone::Danger,
                    }));
                    self.refresh();
                }
            }
        });
    }
}

pub(crate) fn now_secs() -> i64 {
    (nsh_core::time::unix_ms() / 1000.0) as i64
}

fn kind_label(kind: &str) -> String {
    match kind {
        "model_share" => t!("platform6_approval_kind_label_model_share"),
        "tool_call" => t!("platform6_approval_kind_label_tool_call"),
        _ => t!("platform6_approval_kind_label"),
    }
}

fn kind_tone(kind: &str) -> Tone {
    match kind {
        "model_share" | "tool_call" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn expiry_text(approval: &Approval, now: i64) -> String {
    if approval.status != "pending" || approval.expires_at <= 0 {
        return String::new();
    }
    pending_expiry(approval.expires_at, now)
}

pub(crate) fn pending_expiry(expires_at: i64, now: i64) -> String {
    let remaining = expires_at - now;
    let when = stamp(expires_at);
    if remaining <= 0 {
        return t!("platform6_approval_expiry_elapsed", when = when);
    }
    let minutes = (remaining + 59) / 60;
    t!(
        "platform6_approval_expiry_remaining",
        when = when,
        minutes = minutes
    )
}

fn history_time(approval: &Approval) -> String {
    if let Some(decided) = approval.decided_at.filter(|value| *value > 0) {
        t!("platform6_approval_history_time", time = stamp(decided))
    } else if approval.expires_at > 0 {
        t!(
            "platform6_approval_history_time_2",
            time = stamp(approval.expires_at)
        )
    } else {
        t!(
            "platform6_approval_history_time_3",
            time = stamp(approval.created_at)
        )
    }
}

fn outcome_alert(outcome: Outcome) -> View {
    let tone = outcome.tone;
    inline_alert(outcome.message, move || tone)
}

pub(crate) fn detail_line(label: impl Into<SharedString>, value: String) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .child(
            text(label.into())
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().foreground),
        )
}

pub(crate) fn preview_block(content: String) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(move || theme().muted)
        .child(crate::hub_ui::pre_text(content))
}

fn code_block(content: String) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(move || theme().muted)
        .child(
            text(content)
                .w_full()
                .min_w(px(0.0))
                .font_family(mono_font)
                .text_size(px(11.0))
                .line_height(px(17.0))
                .text_color(move || theme().foreground),
        )
}

fn bot_name(approval: &Approval) -> String {
    if approval.bot_name.trim().is_empty() {
        t!("platform6_approval_bot_name")
    } else {
        approval.bot_name.clone()
    }
}

fn pending_card(st: State, approval: Approval, now: i64) -> View {
    let id = approval.id;
    let (status_label, status_tone) = approval_status(&approval.status);
    let kind_tone_value = kind_tone(&approval.kind);
    let mut badges = action_group()
        .child(status_badge(kind_label(&approval.kind), move || {
            kind_tone_value
        }))
        .child(status_badge(status_label, move || status_tone));
    if approval.kind == "tool_call" && !approval.classification.is_empty() {
        let (risk_label, risk_tone) = classification_view(&approval.classification);
        badges = badges.child(status_badge(risk_label, move || risk_tone));
    }

    let mut body = view()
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
                .justify_between()
                .gap(px(8.0))
                .child(badges)
                .child(td_muted(t!(
                    "platform6_approval_pending_card",
                    run_id = approval.run_id
                )))
                .child(copyable_value(id.to_string(), &t!("platform5_id"))),
        )
        .child(
            text(bot_name(&approval))
                .max_w_full()
                .truncate()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground)
                .tooltip(text(bot_name(&approval))),
        );

    if approval.kind == "model_share" {
        body = body.child(detail_line(
            t!("platform6_approval_share_target"),
            if approval.destination.trim().is_empty() {
                t!("platform6_approval_pending_card_2")
            } else {
                approval.destination.clone()
            },
        ));
        let mut preview = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(4.0))
            .child(
                text(t!("platform6_approval_pending_card_3"))
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            );
        if approval.preview.trim().is_empty() {
            preview = preview.child(
                text(t!("platform6_approval_pending_card_4"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            );
        } else {
            preview = preview.child(preview_block(approval.preview.clone()));
        }
        body = body.child(preview);
    } else {
        let summary = if approval.summary.trim().is_empty() {
            if approval.tool_id.trim().is_empty() {
                t!("platform6_approval_pending_card_5")
            } else {
                t!(
                    "platform6_approval_pending_card_6",
                    tool_id = approval.tool_id
                )
            }
        } else {
            approval.summary.clone()
        };
        body = body.child(detail_line(
            t!("platform6_approval_pending_card_7"),
            summary,
        ));
        if !approval.tool_id.trim().is_empty() {
            body = body.child(detail_line(
                t!("platform6_approval_pending_card_8"),
                approval.tool_id.clone(),
            ));
        }
        if !approval.destination.trim().is_empty() {
            body = body.child(detail_line(
                t!("platform6_approval_action_target"),
                approval.destination.clone(),
            ));
        }
        body = body.child(render_approval_params(
            &approval.tool_id,
            approval.params.as_ref(),
        ));
    }

    let expiry = expiry_text(&approval, now);
    if !expiry.is_empty() {
        let tone = if approval.expires_at <= now {
            Tone::Danger
        } else {
            Tone::Warning
        };
        body = body.child(
            action_group()
                .max_w_full()
                .child(status_badge(expiry, move || tone)),
        );
    }
    body = body.child(td_muted(t!(
        "platform6_approval_pending_card_9",
        time = stamp(approval.created_at)
    )));

    let sensitive = approval.classification == "sensitive_write";
    let availability = approval_availability(&approval, now);
    let blocked = availability != ApprovalAvailability::Active;
    let blocked_note = availability_message(availability);
    let sensitive_note = dynamic(move || {
        if let Some(message) = &blocked_note {
            return Some(inline_alert(message.clone(), || Tone::Danger).into_element());
        }
        if sensitive
            && st
                .confirm
                .get()
                .is_some_and(|confirm| confirm.approval.id == id)
        {
            Some(
                inline_alert(
                    t!(
                        "platform5_approval_scope",
                        tool = approval.tool_id.as_str(),
                        target = approval.destination.as_str()
                    ),
                    || Tone::Danger,
                )
                .into_element(),
            )
        } else {
            None
        }
    });
    let actions = dynamic(move || {
        let disabled = move || st.deciding.with(Option::is_some) || blocked;
        let mut row = action_group().max_w_full();
        if st.deciding.get() == Some(id) {
            return row
                .child(status_badge(t!("infra4_processing"), || Tone::Info))
                .into_element();
        }
        if blocked {
            return row
                .child(status_badge(
                    t!("platform6_approval_expired_or_invalid"),
                    || Tone::Danger,
                ))
                .child(td_muted(t!("platform6_approval_actions_disabled")))
                .into_element();
        }
        if sensitive {
            row = row
                .child(button_danger_outline(
                    t!("platform6_approval_review_sensitive"),
                    disabled,
                    move || {
                        if !disabled() {
                            st.request_confirm(id);
                        }
                    },
                ))
                .child(button_secondary_state(
                    t!("intercept.deny"),
                    disabled,
                    move || {
                        if !disabled() {
                            st.decide(id, false);
                        }
                    },
                ));
        } else {
            row = row
                .child(button_secondary_state(
                    t!("intercept.deny"),
                    disabled,
                    move || {
                        if !disabled() {
                            st.decide(id, false);
                        }
                    },
                ))
                .child(button_primary_state(
                    t!("platform6_approval_pending_card_10"),
                    disabled,
                    move || {
                        if !disabled() {
                            st.decide(id, true);
                        }
                    },
                ));
        }
        row.into_element()
    });

    card()
        .overflow_hidden()
        .child(body)
        .child(sensitive_note)
        .child(actions)
}

fn history_meta(approval: &Approval) -> String {
    if approval.kind == "tool_call" {
        if !approval.summary.trim().is_empty() {
            return approval.summary.clone();
        }
        if !approval.tool_id.trim().is_empty() {
            return t!(
                "platform6_approval_history_meta",
                tool_id = approval.tool_id
            );
        }
        if !approval.destination.trim().is_empty() {
            return t!(
                "platform6_approval_history_meta_2",
                destination = approval.destination
            );
        }
        t!("platform6_approval_kind_label_tool_call")
    } else if !approval.preview.trim().is_empty() {
        clip(&approval.preview, 160)
    } else if !approval.destination.trim().is_empty() {
        t!(
            "platform6_approval_history_meta_3",
            destination = approval.destination
        )
    } else {
        t!("platform6_approval_kind_label_model_share")
    }
}

fn history_card(st: State, approval: Approval) -> View {
    let id = approval.id;
    let (status_label, status_tone) = approval_status(&approval.status);
    let kind_tone_value = kind_tone(&approval.kind);
    let mut badges = action_group()
        .child(status_badge(kind_label(&approval.kind), move || {
            kind_tone_value
        }))
        .child(status_badge(status_label, move || status_tone));
    if approval.kind == "tool_call" && !approval.classification.is_empty() {
        let (risk_label, risk_tone) = classification_view(&approval.classification);
        badges = badges.child(status_badge(risk_label, move || risk_tone));
    }
    let expanded = st.expanded.with(|list| list.contains(&id));
    let mut card_view = card()
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(badges)
                .child(td_muted(t!(
                    "platform6_approval_history_card",
                    id = approval.id,
                    value = bot_name(&approval),
                    run_id = approval.run_id
                ))),
        )
        .child(
            text(history_meta(&approval))
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().foreground),
        );
    if expanded {
        if approval.kind == "model_share" {
            if !approval.destination.trim().is_empty() {
                card_view = card_view.child(detail_line(
                    t!("platform6_approval_share_target"),
                    approval.destination.clone(),
                ));
            }
            if !approval.preview.trim().is_empty() {
                card_view = card_view.child(preview_block(approval.preview.clone()));
            }
        } else {
            if !approval.destination.trim().is_empty() {
                card_view = card_view.child(detail_line(
                    t!("platform6_approval_action_target"),
                    approval.destination.clone(),
                ));
            }
            card_view = card_view.child(render_approval_params(
                &approval.tool_id,
                approval.params.as_ref(),
            ));
        }
    }
    card_view
        .child(td_muted(history_time(&approval)))
        .child(action_group().max_w_full().child(button_secondary_state(
            if expanded {
                t!("platform6_approval_history_card_2")
            } else {
                t!("platform6_approval_history_card_3")
            },
            || false,
            move || st.toggle_expanded(id),
        )))
}

fn card_grid(cards: Vec<View>, wide: Memo<bool>) -> View {
    if !wide.get() {
        return view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .children(cards);
    }
    let mut columns: Vec<Vec<View>> = vec![Vec::new(), Vec::new()];
    for (index, card_view) in cards.into_iter().enumerate() {
        columns[index % 2].push(card_view);
    }
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap(px(10.0))
        .children(columns.into_iter().map(|column| {
            view()
                .flex_1()
                .min_w(px(320.0))
                .flex_col()
                .gap(px(10.0))
                .children(column)
        }))
}

fn section_heading(title: String) -> impl IntoElement {
    text(title)
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground)
}

fn summary_badges(st: State) -> AnyElement {
    dynamic(move || {
        if !st.loaded.get() {
            return view().child(
                text(t!("platform6_approval_summary_badges"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            );
        }
        let pending = st.pending_count.get();
        let history = st
            .items
            .with(|items| items.iter().filter(|item| item.status != "pending").count());
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(
                t!("platform6_approval_summary_badges_2", pending = pending),
                || Tone::Warning,
            ))
            .child(status_badge(
                t!("platform6_approval_summary_badges_3", history = history),
                || Tone::Info,
            ))
    })
}

fn content(st: State, wide: Memo<bool>) -> AnyElement {
    if !st.loaded.get() {
        return loading_state(t!("platform6_approval_summary_badges")).into_element();
    }
    let now = st.tick.get();
    let items = st.items.get();
    if items.is_empty() && st.error.get().is_some() {
        return view().into_element();
    }
    let pending: Vec<Approval> = items
        .iter()
        .filter(|item| item.status == "pending")
        .cloned()
        .collect();
    let history: Vec<Approval> = items
        .iter()
        .filter(|item| item.status != "pending")
        .cloned()
        .collect();
    let pending_cards: Vec<View> = pending
        .into_iter()
        .map(|item| pending_card(st, item, now))
        .collect();
    let history_cards: Vec<View> = history
        .into_iter()
        .map(|item| history_card(st, item))
        .collect();
    let empty = items.is_empty();

    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            text(t!("platform6_approval_content"))
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );

    if pending_cards.is_empty() {
        body = body.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().card)
                .child(empty_state(
                    t!("platform6_approval_content_2"),
                    Some(t!("platform6_approval_content_3")),
                    None,
                )),
        );
    } else {
        let heading = t!("platform6_approval_content_4", count = pending_cards.len());
        body = body
            .child(section_heading(heading))
            .child(card_grid(pending_cards, wide));
    }

    if history_cards.is_empty() {
        if !empty {
            body = body
                .child(section_heading(t!("platform6_approval_content_5")))
                .child(table_panel().child(empty_state(
                    t!("platform6_approval_content_6"),
                    Some(t!("platform6_approval_content_7")),
                    None,
                )));
        }
    } else {
        let heading = t!("platform6_approval_content_8", count = history_cards.len());
        body = body.child(section_heading(heading)).child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .children(history_cards),
        );
    }
    body.into_element()
}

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

fn approval_list(st: State, wide: Memo<bool>) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            summary_badges(st),
            action_group().child(
                icon_button(
                    Icon::Refresh,
                    t!("platform6_approval_approval_list"),
                    || false,
                    move || st.loading.get() || st.deciding.with(Option::is_some),
                    move || st.refresh(),
                )
                .disabled(move || st.loading.get() || st.deciding.with(Option::is_some)),
            ),
        ))
        .child(when(
            move || st.loaded.get() && st.loading.get(),
            || loading_state(t!("platform6_approval_summary_badges")),
        ))
        .child(dynamic(move || st.error.get().map(error_state)))
        .child(dynamic(move || st.outcome.get().map(outcome_alert)))
        .child(dynamic(move || content(st, wide)))
}

pub(crate) fn page(wide: Memo<bool>) -> impl IntoElement {
    let st = State::new();
    let rules = intercept::State::new();
    let show_rules = signal(false);
    st.refresh();
    set_interval(Duration::from_secs(5), move || {
        if !show_rules.get_untracked() {
            st.poll();
        }
    });
    let tabs = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(t!("pages.approvals.views_label"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(view_tab(
            t!("pages.approvals.requests"),
            move || !show_rules.get(),
            move || {
                if show_rules.get_untracked() {
                    show_rules.set(false);
                    if !st.loading.get_untracked() && st.deciding.get_untracked().is_none() {
                        st.refresh();
                    }
                }
            },
        ))
        .child(view_tab(
            t!("pages.approvals.rules"),
            move || show_rules.get(),
            move || {
                if !show_rules.get_untracked() {
                    st.drop_confirm();
                    show_rules.set(true);
                    rules.refresh();
                }
            },
        ));
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(tabs)
        .child(dynamic(move || {
            if show_rules.get() {
                rules.content(wide)
            } else {
                approval_list(st, wide)
            }
        }));
    page_shell(body).child(rules.dialogs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Command, Core, EventKind, EventPayload, MountItem, NodeId, PayloadValue,
        ROOT_ID,
        element::Root,
        geometry::{Points, Size},
    };

    #[test]
    fn pending_expiry_uses_server_expires_at() {
        crate::hub_ui::test_locale::run(|| {
            let live = pending_expiry(10_000, 5_400);
            assert!(live.starts_with("到期时间 "));
            assert!(live.contains("剩余约 77 分钟"));
            let expired = pending_expiry(10_000, 10_000);
            assert!(expired.contains("已到到期时间"));
        });
    }

    #[test]
    fn non_pending_approval_has_no_expiry_note() {
        crate::hub_ui::test_locale::run(|| {
            let mut approval = Approval {
                id: 1,
                kind: "model_share".into(),
                status: "approved".into(),
                bot_name: String::new(),
                run_id: 2,
                tool_id: String::new(),
                classification: String::new(),
                destination: String::new(),
                summary: String::new(),
                preview: String::new(),
                params: None,
                created_at: 0,
                expires_at: 10_000,
                decided_at: None,
            };
            assert_eq!(expiry_text(&approval, 0), "");
            approval.status = "pending".into();
            assert!(expiry_text(&approval, 9_600).contains("剩余约 7 分钟"));
        });
    }

    fn sample_approval() -> Approval {
        Approval {
            id: 7,
            kind: "tool_call".into(),
            status: "pending".into(),
            bot_name: "巡检".into(),
            run_id: 9,
            tool_id: "mail.send".into(),
            classification: "sensitive_write".into(),
            destination: "mail:account:3".into(),
            summary: "发送邮件".into(),
            preview: String::new(),
            params: Some(json!({"account_id":"3", "to_addrs":"a@example.com", "body_text":"报告"})),
            created_at: 100,
            expires_at: 1_000,
            decided_at: None,
        }
    }

    #[test]
    fn approval_availability_blocks_expired_and_non_pending() {
        crate::hub_ui::test_locale::run(|| {
            let mut approval = sample_approval();
            assert_eq!(
                approval_availability(&approval, 500),
                ApprovalAvailability::Active
            );
            assert_eq!(
                approval_availability(&approval, 1_000),
                ApprovalAvailability::Expired
            );
            assert!(availability_message(ApprovalAvailability::Expired).is_some());
            for params in [None, Some(json!({})), Some(json!({"_binding":"digest"}))] {
                let mut incomplete = sample_approval();
                incomplete.params = params;
                assert_eq!(
                    approval_availability(&incomplete, 500),
                    ApprovalAvailability::Invalid
                );
            }
            approval.status = "approved".into();
            assert_eq!(
                approval_availability(&approval, 500),
                ApprovalAvailability::Invalid
            );
            assert!(availability_message(ApprovalAvailability::Invalid).is_some());
        });
    }

    #[test]
    fn long_mail_and_room_handoff_params_preserve_full_content_and_separate_binding() {
        crate::hub_ui::test_locale::run(|| {
            let long_body = format!("首行\n{}", "完整邮件正文-".repeat(400));
            let mail = json!({
                "account_id": "3",
                "to_addrs": "a@example.com,b@example.com",
                "cc_addrs": "",
                "bcc_addrs": "",
                "subject": "季度报告",
                "body_text": long_body,
                "_binding": "a".repeat(64),
            });
            let parsed = parse_approval_params(&mail.to_string()).unwrap();
            assert_eq!(
                parsed.get("body_text").and_then(serde_json::Value::as_str),
                Some(long_body.as_str())
            );
            assert!(parsed.get("_binding").is_some());
            let keys: Vec<_> = parsed.as_object().unwrap().keys().cloned().collect();
            assert!(keys.iter().any(|k| k == "_binding"));

            let long_handoff = "交接正文\n".repeat(500);
            let room = json!({
                "room_id": "12",
                "member_id": "34",
                "content": long_handoff,
                "_binding": format!("{}:{}:{}:bash scripts/check.sh", "b".repeat(64), "c".repeat(40), "d".repeat(40)),
            });
            let parsed_room = parse_approval_params(&room.to_string()).unwrap();
            assert_eq!(
                parsed_room
                    .get("content")
                    .and_then(serde_json::Value::as_str),
                Some(long_handoff.as_str())
            );
            let binding = parsed_room
                .get("_binding")
                .and_then(serde_json::Value::as_str)
                .unwrap();
            let detail = format_binding_detail("room.merge.approve", binding);
            assert!(detail.contains("门禁命令：bash scripts/check.sh"));
            assert!(detail.contains("源提交："));
            assert!(detail.contains("目标提交："));
        });
    }

    #[test]
    fn queued_and_unverified_outcomes_do_not_claim_completion_or_delivery() {
        crate::hub_ui::test_locale::run(|| {
            let queued = RunAck {
                status: "running".into(),
                output: String::new(),
            };
            let outcome = decide_outcome(7, true, "sensitive_write", "mail.send", &queued);
            assert!(outcome.message.contains("尚未确认完成或送达"));
            assert!(!outcome.message.contains("已完成"));
            assert!(!outcome.message.contains("已送达"));

            let succeeded = RunAck {
                status: "succeeded".into(),
                output: "邮件已加入发送队列 #12，尚未确认送达".into(),
            };
            let outcome = decide_outcome(7, true, "sensitive_write", "mail.send", &succeeded);
            assert!(outcome.message.contains("邮件已入队，尚未确认送达"));
            assert!(!outcome.message.contains("已完成"));

            let invalid = RunAck {
                status: "needs_attention".into(),
                output: "账号凭据或权限已变更，本次审批已失效".into(),
            };
            let outcome = decide_outcome(7, true, "sensitive_write", "mail.send", &invalid);
            assert!(outcome.message.contains("未执行"));
            assert!(!outcome.message.contains("已批准"));
            assert!(outcome.tone == Tone::Warning);

            let denied = RunAck {
                status: "cancelled".into(),
                output: String::new(),
            };
            let outcome = decide_outcome(7, false, "sensitive_write", "mail.send", &denied);
            assert!(outcome.message.contains("运行已取消"));
        });
    }

    #[test]
    fn poll_surfaces_errors_and_recovers_on_next_success() {
        crate::with_page_owner(|| {
            let st = State::new();
            st.loaded.set(true);
            let request = st.request_id.get_untracked() + 1;
            st.request_id.set(request);
            st.apply_poll(request, Err("后端未连接".into()));
            assert_eq!(
                st.error.get().map(|msg| msg.to_string()),
                Some("后端未连接".to_string())
            );

            // A superseded poll response must not clear the error or stale data.
            st.apply_poll(
                request - 1,
                Ok(ApprovalList {
                    items: Vec::new(),
                    pending_count: 0,
                }),
            );
            assert!(st.error.get().is_some());

            st.apply_poll(
                request,
                Ok(ApprovalList {
                    items: vec![sample_approval()],
                    pending_count: 1,
                }),
            );
            assert!(st.error.get().is_none());
            assert_eq!(st.items.get_untracked().len(), 1);
            assert_eq!(st.pending_count.get_untracked(), 1);
        });
    }

    fn node_for(items: &[MountItem], label: &str) -> NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. }
                    if text.text == label
                        || text
                            .text
                            .split_once('.')
                            .is_some_and(|(_, key)| key == label) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"))
    }

    fn press(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<MountItem> {
        let mut target = node_for(items, label);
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
        core.commit().map(|b| b.items).unwrap_or_default()
    }

    fn live_approval() -> Approval {
        let now = now_secs();
        let mut approval = sample_approval();
        approval.created_at = now - 60;
        approval.expires_at = now + 3600;
        approval
    }

    fn dialog_command(items: &[MountItem]) -> Option<(u32, nsh_core::AlertDialogRequest)> {
        items.iter().rev().find_map(|item| match item {
            MountItem::Command {
                command: Command::Dialog(request),
                ..
            } => Some((request.id, (**request).clone())),
            _ => None,
        })
    }

    fn close_dialog_command(items: &[MountItem]) -> Option<u32> {
        items.iter().rev().find_map(|item| match item {
            MountItem::Command {
                command: Command::CloseDialog(id),
                ..
            } => Some(*id),
            _ => None,
        })
    }

    fn answer_dialog(
        core: &mut Core<ApproxTextEngine>,
        dialog_id: u32,
        index: i32,
    ) -> Vec<MountItem> {
        core.component_event(
            ROOT_ID,
            EventKind::Dialog,
            &EventPayload::Map(vec![
                ("id", PayloadValue::Number(f64::from(dialog_id))),
                ("index", PayloadValue::Number(f64::from(index))),
            ]),
        );
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    fn collect_posts(core: &mut Core<ApproxTextEngine>, log: &mut Vec<(u32, String)>) {
        let mut started = Vec::new();
        let mut abandoned = Vec::new();
        core.take_fetches(&mut started, &mut abandoned);
        for (id, request) in started {
            if request.method == "POST" {
                log.push((id, request.url));
            }
        }
    }

    fn finish_fetch(core: &mut Core<ApproxTextEngine>, id: u32) -> Vec<MountItem> {
        use nsh_core::platform::{FetchEvent, HttpHead};
        core.fetch_event(
            id,
            FetchEvent::Head(HttpHead {
                status: 200,
                status_text: "OK".into(),
                url: String::new(),
                redirected: false,
                headers: Vec::new(),
            }),
        );
        core.fetch_event(
            id,
            FetchEvent::Data(br#"{"data":{"status":"succeeded","output":"ok"}}"#.to_vec()),
        );
        core.fetch_event(id, FetchEvent::End);
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    /// The current text of every mounted text node in the accumulated commits.
    fn shown_texts(items: &[MountItem]) -> std::collections::HashMap<NodeId, String> {
        let mut current = std::collections::HashMap::new();
        for item in items {
            match item {
                MountItem::Text { id, text, .. } => {
                    current.insert(*id, text.text.to_string());
                }
                MountItem::Delete { id } | MountItem::Remove { id } => {
                    current.remove(id);
                }
                _ => {}
            }
        }
        current
    }

    fn shows(items: &[MountItem], expected: &str) -> bool {
        shown_texts(items).values().any(|value| value == expected)
    }

    /// Drives one mounted surface: `history` for finding press targets,
    /// `last` for the commands of the most recent commit only.
    struct Harness {
        core: Core<ApproxTextEngine>,
        history: Vec<MountItem>,
        last: Vec<MountItem>,
        posts: Vec<(u32, String)>,
    }

    impl Harness {
        fn new() -> Self {
            let size = Size::new(Points(360.0), Points(700.0));
            let mut core = crate::hub_ui::test_locale::core(size);
            core.mount_root(&Root::new::<SensitiveConfirmSurface>(|| ()));
            let initial = core_commit(&mut core);
            let mut harness = Self {
                core,
                history: Vec::new(),
                last: Vec::new(),
                posts: Vec::new(),
            };
            harness.apply(initial);
            harness
        }

        fn apply(&mut self, batch: Vec<MountItem>) {
            let mut items = batch;
            collect_posts(&mut self.core, &mut self.posts);
            // NSH 0.12.0 runs spawned component tasks only when the host
            // pumps them: dialog answers and completed fetches resume here.
            loop {
                self.core.run_component_tasks();
                collect_posts(&mut self.core, &mut self.posts);
                let Some(next) = self.core.commit() else {
                    break;
                };
                collect_posts(&mut self.core, &mut self.posts);
                if next.items.is_empty() {
                    break;
                }
                items.extend(next.items);
            }
            self.last = items.clone();
            self.history.extend(items);
        }

        fn press(&mut self, label: &str) {
            let batch = press(&mut self.core, &self.history, label);
            self.apply(batch);
        }

        fn answer(&mut self, dialog_id: u32, index: i32) {
            let batch = answer_dialog(&mut self.core, dialog_id, index);
            self.apply(batch);
        }

        fn dialog(&self) -> Option<(u32, nsh_core::AlertDialogRequest)> {
            dialog_command(&self.last)
        }

        fn closed(&self) -> Option<u32> {
            close_dialog_command(&self.last)
        }

        fn shows(&self, expected: &str) -> bool {
            shows(&self.history, expected)
        }
    }

    fn core_commit(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    fn open_confirm(h: &mut Harness) -> u32 {
        assert!(h.shows("confirm:None"));
        assert!(h.posts.is_empty(), "no request before confirmation");
        assert!(h.dialog().is_none(), "no dialog before confirmation");
        node_for(&h.history, "批准敏感操作");
        assert!(!h.shows("确认执行敏感写入？"), "no inline confirm text");
        assert!(!h.shows("确认批准敏感操作"), "no inline final button");

        h.press("批准敏感操作");
        assert!(h.shows("confirm:Some(7)"));
        assert!(h.shows("deciding:None"));
        let (dialog_id, dialog) = h.dialog().expect("native alert dialog");
        assert_eq!(dialog.title.as_deref(), Some("确认执行敏感写入？"));
        let description = dialog.message.as_deref().unwrap_or_default();
        assert!(
            description.contains("mail:account:3")
                || description == "zh-CN.platform6_approval_sensitive_target",
            "description: {description}"
        );
        assert_eq!(dialog.buttons.len(), 2);
        assert_eq!(dialog.buttons[0].text, "取消");
        assert_eq!(dialog.buttons[1].text, "确认批准敏感操作");
        assert!(dialog.cancelable, "Escape cancels the alert");
        assert!(!dialog.sheet);
        dialog_id
    }

    #[component]
    fn SensitiveConfirmSurface() -> impl IntoElement {
        use nsh_base::button;

        let st = State::new();
        let handle = stored(st);
        st.items.set(vec![live_approval()]);
        st.loaded.set(true);
        st.tick.set(now_secs());
        view()
            .child(text(move || {
                format!(
                    "confirm:{:?}",
                    st.confirm
                        .with(|confirm| confirm.as_ref().map(|c| c.approval.id))
                )
            }))
            .child(text(move || format!("deciding:{:?}", st.deciding.get())))
            .child(dynamic(move || {
                let now = st.tick.get();
                view().children(
                    st.items
                        .get()
                        .into_iter()
                        .map(|item| pending_card(st, item, now)),
                )
            }))
            .child(button().child(text("CloseDialog")).on_press(move |_: &()| {
                handle.get().confirm.with(|confirm| {
                    if let Some(confirm) = confirm.as_ref() {
                        confirm.closer.close();
                    }
                });
            }))
            .child(
                button()
                    .child(text("ChangeParams"))
                    .on_press(move |_: &()| {
                        let state = handle.get();
                        let mut approval = live_approval();
                        approval.params = Some(json!({
                            "account_id": "3",
                            "to_addrs": "other@example.com",
                            "body_text": "不同正文",
                        }));
                        state.items.set(vec![approval]);
                        state.reconcile_confirm();
                    }),
            )
            .child(button().child(text("Expire")).on_press(move |_: &()| {
                let state = handle.get();
                let mut approval = live_approval();
                approval.expires_at = now_secs() - 1;
                state.items.set(vec![approval]);
                state.reconcile_confirm();
            }))
    }

    #[test]
    fn sensitive_approval_requires_explicit_confirmation_before_request() {
        let mut h = Harness::new();
        let dialog_id = open_confirm(&mut h);

        // A repeated entry click cannot open a second dialog or send a POST.
        h.press("批准敏感操作");
        assert!(h.dialog().is_none());
        assert!(h.shows("confirm:Some(7)"));
        assert!(h.posts.is_empty());

        // Cancel (index 0) returns to the trigger with no POST.
        h.answer(dialog_id, 0);
        assert!(h.shows("confirm:None"));
        assert!(h.dialog().is_none());
        node_for(&h.history, "批准敏感操作");
        assert!(h.posts.is_empty());

        // Escape / dismissal (index -1) behaves like cancel.
        let dialog_id = open_confirm(&mut h);
        h.answer(dialog_id, -1);
        assert!(h.shows("confirm:None"));
        assert!(h.posts.is_empty());

        // Explicit approval POSTs once and consumes the confirmation.
        let dialog_id = open_confirm(&mut h);
        h.answer(dialog_id, 1);
        assert!(h.shows("confirm:None"));
        assert!(h.shows("deciding:Some(7)"));
        assert_eq!(h.posts.len(), 1, "one POST for one approval");
        assert!(h.posts[0].1.contains("/api/v1/approvals/7/approve"));

        // A late duplicate answer cannot trigger a second POST.
        h.answer(dialog_id, 1);
        assert_eq!(h.posts.len(), 1);
    }

    #[test]
    fn native_confirm_is_closed_and_late_answers_ignored_on_closer_change_and_expiry() {
        let mut h = Harness::new();

        // DialogCloser::close() (tab switch, refresh or unmount) cancels the
        // awaiting answer; a late approval answer does no POST.
        let dialog_id = open_confirm(&mut h);
        h.press("CloseDialog");
        assert_eq!(h.closed(), Some(dialog_id));
        assert!(h.shows("confirm:None"));
        h.answer(dialog_id, 1);
        assert!(h.shows("confirm:None"));
        assert!(h.posts.is_empty());

        // Polled content with different parameters closes the old dialog.
        let dialog_id = open_confirm(&mut h);
        h.press("ChangeParams");
        assert_eq!(h.closed(), Some(dialog_id));
        assert!(h.shows("confirm:None"));
        h.answer(dialog_id, 1);
        assert!(h.posts.is_empty());

        // Expiry closes the dialog too.
        let dialog_id = open_confirm(&mut h);
        h.press("Expire");
        assert_eq!(h.closed(), Some(dialog_id));
        assert!(h.shows("confirm:None"));
        h.answer(dialog_id, 1);
        assert!(h.posts.is_empty());
    }

    #[test]
    fn approved_confirmation_finishes_request_and_clears_deciding() {
        let mut h = Harness::new();
        let dialog_id = open_confirm(&mut h);
        h.answer(dialog_id, 1);
        assert_eq!(h.posts.len(), 1);
        let post_id = h.posts[0].0;
        let batch = finish_fetch(&mut h.core, post_id);
        h.apply(batch);
        assert!(h.shows("deciding:None"));
        assert!(h.shows("confirm:None"));
    }
}
