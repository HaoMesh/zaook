//! 审批中心：模型分享与工具调用授权都在这里逐次确认。

mod intercept;

use std::time::Duration;

use nsh_base::theme;
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use crate::{
    api_get_authed, api_post_authed,
    hub_ui::{
        approval_status, classification_view, clip, copyable_value, danger_confirmation,
        run_status, stamp,
    },
    icons::Icon,
    ui::{
        Tone, button_danger_outline, button_primary_state, button_secondary_state, card,
        filter_chip, icon_button, inline_alert, mono_font, status_badge,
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

pub(crate) fn availability_message(availability: ApprovalAvailability) -> Option<&'static str> {
    match availability {
        ApprovalAvailability::Active => None,
        ApprovalAvailability::Expired => {
            Some("审批已过期，无法再批准或拒绝。请刷新列表并重新发起请求。")
        }
        ApprovalAvailability::Invalid => {
            Some("审批状态或内容已失效，无法再操作。请刷新列表查看最新状态。")
        }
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

fn param_label(name: &str) -> &str {
    match name {
        "account_id" => "发件账号 ID",
        "to_addrs" => "收件人",
        "cc_addrs" => "抄送",
        "bcc_addrs" => "密送",
        "subject" => "邮件主题",
        "body_text" => "邮件正文（完整）",
        "room_id" => "房间 ID",
        "member_id" => "接收成员 ID",
        "job_id" => "合并任务 ID",
        "content" => "正文（完整）",
        "certificate_id" => "证书库存 ID",
        "app_id" => "应用目录 ID",
        "variant_id" => "部署方案",
        other => other,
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
        return format!("摘要：{digest}\n源提交：{head}\n目标提交：{base}\n门禁命令：{gate}");
    }
    binding.to_string()
}

fn param_value_block(name: &str, value: &serde_json::Value) -> View {
    let raw = match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => "（空）".into(),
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
            text("（未填写）")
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
            text("无调用参数")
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
            text("无业务参数")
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
                    text("调用参数（完整业务参数）")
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
                    text("审批锁定快照（_binding，非业务参数）")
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
            format!("已拒绝审批 #{id}：运行已取消")
        } else if snippet.is_empty() {
            format!("已拒绝审批 #{id}：{status}")
        } else {
            format!("已拒绝审批 #{id}：{status} · {snippet}")
        };
        return Outcome {
            message: SharedString::from(message),
            tone: Tone::Info,
        };
    }
    if run.status == "needs_attention" {
        let detail = if snippet.is_empty() {
            "审批已失效，未执行操作，请重新发起请求。".to_string()
        } else {
            format!("审批已失效，未执行操作：{snippet}")
        };
        return Outcome {
            message: SharedString::from(format!("审批 #{id} 未执行：{detail}")),
            tone: Tone::Warning,
        };
    }
    if run.status == "running" || run.status == "queued" || run.status == "waiting_approval" {
        let status = run_status(&run.status).0;
        let detail = if tool_id == "mail.send" || classification == "sensitive_write" {
            "已开始执行，尚未确认完成或送达，请核实结果"
        } else {
            "尚未确认完成"
        };
        let message = if snippet.is_empty() {
            format!("已批准审批 #{id}：{status} · {detail}")
        } else {
            format!("已批准审批 #{id}：{status} · {detail} · {snippet}")
        };
        return Outcome {
            message: SharedString::from(message),
            tone: Tone::Info,
        };
    }
    if tool_id == "mail.send" && run.status == "succeeded" {
        let message = if snippet.is_empty() {
            format!("已批准审批 #{id}：邮件已入队，尚未确认送达，请查看发件队列")
        } else {
            format!("已批准审批 #{id}：邮件已入队，尚未确认送达 · {snippet}")
        };
        return Outcome {
            message: SharedString::from(message),
            tone: Tone::Info,
        };
    }
    let status = run_status(&run.status).0;
    let message = if snippet.is_empty() {
        format!("已批准审批 #{id}：{status}")
    } else {
        format!("已批准审批 #{id}：{status} · {snippet}")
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

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    items: Signal<Vec<Approval>>,
    pending_count: Signal<i64>,
    loading: Signal<bool>,
    loaded: Signal<bool>,
    deciding: Signal<Option<i64>>,
    confirm: Signal<Option<i64>>,
    expanded: Signal<Vec<i64>>,
    error: Signal<Option<SharedString>>,
    outcome: Signal<Option<Outcome>>,
    request_id: Signal<u64>,
    tick: Signal<i64>,
}

impl State {
    fn new() -> Self {
        Self {
            owner: Owner::current(),
            items: signal(Vec::new()),
            pending_count: signal(0),
            loading: signal(true),
            loaded: signal(false),
            deciding: signal(None),
            confirm: signal(None),
            expanded: signal(Vec::new()),
            error: signal(None),
            outcome: signal(None),
            request_id: signal(0),
            tick: signal(now_secs()),
        }
    }

    fn reconcile_confirm(self) {
        let now = now_secs();
        let current = self.confirm.get_untracked();
        let next = current.filter(|id| {
            self.items.with_untracked(|items| {
                items
                    .iter()
                    .find(|item| item.id == *id)
                    .is_some_and(|item| {
                        approval_availability(item, now) == ApprovalAvailability::Active
                    })
            })
        });
        if next != current {
            self.confirm.set(next);
        }
    }

    fn request_confirm(self, id: i64) {
        if self.deciding.get_untracked().is_some() {
            return;
        }
        let now = now_secs();
        self.tick.set(now);
        let active = self.items.with_untracked(|items| {
            items.iter().find(|item| item.id == id).is_some_and(|item| {
                approval_availability(item, now) == ApprovalAvailability::Active
            })
        });
        self.confirm.set(active.then_some(id));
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
        self.confirm.set(None);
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
            self.confirm.set(None);
            return;
        };
        let availability = approval_availability(&approval, now);
        if availability != ApprovalAvailability::Active {
            self.confirm.set(None);
            self.outcome.set(Some(Outcome {
                message: SharedString::from(format!(
                    "审批 #{id} 无法处理：{}",
                    availability_message(availability).unwrap_or("审批已失效")
                )),
                tone: Tone::Warning,
            }));
            self.refresh();
            return;
        }
        if approve
            && approval.classification == "sensitive_write"
            && self.confirm.get_untracked() != Some(id)
        {
            self.request_confirm(id);
            return;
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
            self.confirm.set(None);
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
                        message: SharedString::from(format!("审批 #{id} 处理失败：{message}")),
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

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "model_share" => "模型分享",
        "tool_call" => "工具调用",
        _ => "未知类型",
    }
}

fn kind_tone(kind: &str) -> Tone {
    match kind {
        "model_share" => Tone::Info,
        "tool_call" => Tone::Warning,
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
        return format!("到期时间 {when} · 已到到期时间，刷新后状态可能更新");
    }
    let minutes = (remaining + 59) / 60;
    format!("到期时间 {when} · 剩余约 {minutes} 分钟")
}

fn history_time(approval: &Approval) -> String {
    if let Some(decided) = approval.decided_at.filter(|value| *value > 0) {
        format!("决定时间 {}", stamp(decided))
    } else if approval.expires_at > 0 {
        format!("到期时间 {}", stamp(approval.expires_at))
    } else {
        format!("创建时间 {}", stamp(approval.created_at))
    }
}

fn outcome_alert(outcome: Outcome) -> View {
    let tone = outcome.tone;
    inline_alert(outcome.message, move || tone)
}

pub(crate) fn detail_line(label: &'static str, value: String) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .child(
            text(label)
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
        "未知 Bot".into()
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
                .child(td_muted(format!("运行 #{}", approval.run_id)))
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
            "分享目标",
            if approval.destination.trim().is_empty() {
                "未指定".into()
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
                text("分享内容预览")
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            );
        if approval.preview.trim().is_empty() {
            preview = preview.child(
                text("无预览内容")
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
                "未提供操作摘要".to_string()
            } else {
                format!("调用工具 {}", approval.tool_id)
            }
        } else {
            approval.summary.clone()
        };
        body = body.child(detail_line("操作摘要", summary));
        if !approval.tool_id.trim().is_empty() {
            body = body.child(detail_line("工具", approval.tool_id.clone()));
        }
        if !approval.destination.trim().is_empty() {
            body = body.child(detail_line("作用目标", approval.destination.clone()));
        }
        body = body.child(render_approval_params(
            &approval.tool_id,
            approval.params.as_ref(),
        ));
    }

    let expiry = expiry_text(&approval, now);
    if !expiry.is_empty() {
        body = body.child(
            text(expiry)
                .w_full()
                .min_w(px(0.0))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    body = body.child(td_muted(format!("创建于 {}", stamp(approval.created_at))));

    let sensitive = approval.classification == "sensitive_write";
    let availability = approval_availability(&approval, now);
    let blocked = availability != ApprovalAvailability::Active;
    let blocked_note = availability_message(availability);
    let sensitive_note = dynamic(move || {
        if blocked {
            return blocked_note.map(|msg| inline_alert(msg, || Tone::Warning).into_element());
        }
        if sensitive && st.confirm.get() == Some(id) {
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
                .child(status_badge("已过期或失效", || Tone::Danger))
                .child(td_muted("操作已禁用"))
                .into_element();
        }
        if sensitive {
            if st.confirm.get() == Some(id) {
                row = row
                    .child(
                        text("确认执行敏感写入？")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().destructive),
                    )
                    .child(button_secondary_state("取消", disabled, move || {
                        if !disabled() {
                            st.confirm.set(None);
                        }
                    }))
                    .child(danger_confirmation(
                        "确认批准敏感操作",
                        disabled,
                        move || {
                            if !disabled() {
                                st.decide(id, true);
                            }
                        },
                    ));
            } else {
                row = row
                    .child(button_danger_outline(
                        "批准敏感操作",
                        disabled,
                        move || {
                            if !disabled() {
                                st.request_confirm(id);
                            }
                        },
                    ))
                    .child(button_secondary_state("拒绝", disabled, move || {
                        if !disabled() {
                            st.decide(id, false);
                        }
                    }));
            }
        } else {
            row = row
                .child(button_secondary_state("拒绝", disabled, move || {
                    if !disabled() {
                        st.decide(id, false);
                    }
                }))
                .child(button_primary_state("批准", disabled, move || {
                    if !disabled() {
                        st.decide(id, true);
                    }
                }));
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
            return format!("工具 {}", approval.tool_id);
        }
        if !approval.destination.trim().is_empty() {
            return format!("目标 {}", approval.destination);
        }
        "工具调用".into()
    } else if !approval.preview.trim().is_empty() {
        clip(&approval.preview, 160)
    } else if !approval.destination.trim().is_empty() {
        format!("分享目标 {}", approval.destination)
    } else {
        "模型分享".into()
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
                .child(td_muted(format!(
                    "#{} · {} · 运行 #{}",
                    approval.id,
                    bot_name(&approval),
                    approval.run_id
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
                card_view = card_view.child(detail_line("分享目标", approval.destination.clone()));
            }
            if !approval.preview.trim().is_empty() {
                card_view = card_view.child(preview_block(approval.preview.clone()));
            }
        } else {
            if !approval.destination.trim().is_empty() {
                card_view = card_view.child(detail_line("作用目标", approval.destination.clone()));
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
                "收起详情"
            } else {
                "查看完整详情"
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
                text("正在读取审批记录…")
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
            .child(status_badge(format!("待审批 {pending}"), || {
                Tone::Warning
            }))
            .child(status_badge(format!("历史记录 {history}"), || {
                Tone::Info
            }))
    })
}

fn content(st: State, wide: Memo<bool>) -> AnyElement {
    if !st.loaded.get() {
        return loading_state("正在读取审批记录…").into_element();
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
            text("工具调用按风险逐次确认；敏感写入需要再次确认，批准后 Bot 才会继续执行。")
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
                    "没有待处理的审批",
                    Some("当 Bot 请求分享报告或执行写入操作时，会出现在这里等待确认。".into()),
                    None,
                )),
        );
    } else {
        let heading = format!("待处理（{}）", pending_cards.len());
        body = body
            .child(section_heading(heading))
            .child(card_grid(pending_cards, wide));
    }

    if history_cards.is_empty() {
        if !empty {
            body = body
                .child(section_heading("历史记录".into()))
                .child(table_panel().child(empty_state(
                    "暂无历史记录",
                    Some("批准或拒绝后的审批会保留在这里，便于追溯决定与结果。".into()),
                    None,
                )));
        }
    } else {
        let heading = format!("历史记录（{}）", history_cards.len());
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

fn approval_list(st: State, wide: Memo<bool>) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            summary_badges(st),
            action_group().child(icon_button(
                Icon::Refresh,
                "刷新审批列表".into(),
                || false,
                move || st.loading.get() || st.deciding.with(Option::is_some),
                move || st.refresh(),
            )),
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
    let tabs = crate::ui_layout::chip_group()
        .child(filter_chip(
            nsh_core::t!("pages.approvals.requests"),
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
        .child(filter_chip(
            nsh_core::t!("pages.approvals.rules"),
            move || show_rules.get(),
            move || {
                if !show_rules.get_untracked() {
                    st.confirm.set(None);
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
        ApproxTextEngine, Core, EventKind, EventPayload, MountItem, NodeId,
        element::{Environment, Root},
        geometry::{Points, Size},
        platform::Os,
    };

    #[test]
    fn pending_expiry_uses_server_expires_at() {
        let text = pending_expiry(10_000, 5_400);
        assert!(text.starts_with("到期时间 "));
        assert!(text.contains("剩余约 77 分钟"));
        let expired = pending_expiry(10_000, 10_000);
        assert!(expired.contains("已到到期时间"));
    }

    #[test]
    fn non_pending_approval_has_no_expiry_note() {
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
    }

    #[test]
    fn long_mail_and_room_handoff_params_preserve_full_content_and_separate_binding() {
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
    }

    #[test]
    fn queued_and_unverified_outcomes_do_not_claim_completion_or_delivery() {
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

    #[component]
    fn SensitiveConfirmSurface() -> impl IntoElement {
        let st = State::new();
        let approval = live_approval();
        let now = now_secs();
        st.items.set(vec![approval.clone()]);
        st.loaded.set(true);
        st.tick.set(now);
        view()
            .child(text(move || format!("confirm:{:?}", st.confirm.get())))
            .child(text(move || format!("deciding:{:?}", st.deciding.get())))
            .child(pending_card(st, approval, now))
    }

    #[test]
    fn sensitive_approval_requires_explicit_confirmation_before_request() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<SensitiveConfirmSurface>(|| ()));
        let mut items = core.commit().unwrap().items;
        assert!(items.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text == "confirm:None")));
        node_for(&items, "批准敏感操作");

        items.extend(press(&mut core, &items, "批准敏感操作"));
        assert!(items.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text == "confirm:Some(7)")));
        assert!(items.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text == "deciding:None")));
        node_for(&items, "确认执行敏感写入？");
        node_for(&items, "确认批准敏感操作");

        items.extend(press(&mut core, &items, "取消"));
        assert!(items.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text == "confirm:None")));
        node_for(&items, "批准敏感操作");
    }
}
