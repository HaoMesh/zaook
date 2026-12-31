//! 审批中心：模型分享与工具调用授权都在这里逐次确认。

use std::time::Duration;

use nsh_base::theme;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    api_get_authed, api_post_authed,
    hub_ui::{approval_status, classification_view, clip, run_status, stamp},
    icons::Icon,
    ui::{
        Tone, button_danger_outline, button_primary_state, button_secondary_state, card,
        icon_button, inline_alert, mono_font, status_badge,
    },
    ui_layout::{
        SECTION_GAP, action_group, empty_state, error_state, loading_state, page_shell, td_muted,
        toolbar,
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

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    items: Signal<Vec<Approval>>,
    pending_count: Signal<i64>,
    loading: Signal<bool>,
    loaded: Signal<bool>,
    deciding: Signal<Option<i64>>,
    confirm: Signal<Option<i64>>,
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
            error: signal(None),
            outcome: signal(None),
            request_id: signal(0),
            tick: signal(now_secs()),
        }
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
            self.loaded.set(true);
            self.loading.set(false);
        });
    }

    fn poll(self) {
        if self.loading.get_untracked() || self.deciding.get_untracked().is_some() {
            return;
        }
        let has_pending = self.pending_count.get_untracked() > 0
            || self
                .items
                .with_untracked(|items| items.iter().any(|item| item.status == "pending"));
        if !has_pending {
            return;
        }
        self.tick.set(now_secs());
        let request = self.request_id.get_untracked() + 1;
        self.request_id.set(request);
        crate::spawn_root(self.owner, async move {
            let result = api_get_authed::<ApprovalList>(&format!("{API}?status=all")).await;
            if self.request_id.get_untracked() != request {
                return;
            }
            if let Ok(list) = result {
                self.items.set(list.items);
                self.pending_count.set(list.pending_count);
                self.error.set(None);
            }
        });
    }

    fn decide(self, id: i64, approve: bool) {
        if self.deciding.get_untracked().is_some() {
            return;
        }
        self.deciding.set(Some(id));
        self.confirm.set(None);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            let action = if approve { "approve" } else { "deny" };
            let path = format!("{API}/{id}/{action}");
            let result = api_post_authed::<RunAck>(&path, &json!({})).await;
            self.deciding.set(None);
            match result {
                Ok(run) => {
                    let action_label = if approve { "已批准" } else { "已拒绝" };
                    let status = run_status(&run.status).0;
                    let snippet = clip(run.output.trim(), 180);
                    let message = if snippet.is_empty() {
                        format!("{action_label}审批 #{id}：{status}")
                    } else {
                        format!("{action_label}审批 #{id}：{status} · {snippet}")
                    };
                    self.outcome.set(Some(Outcome {
                        message: SharedString::from(message),
                        tone: if approve { Tone::Success } else { Tone::Info },
                    }));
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

fn now_secs() -> i64 {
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

fn pending_expiry(expires_at: i64, now: i64) -> String {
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

fn detail_line(label: &'static str, value: String) -> View {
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

fn preview_block(content: String) -> View {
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
                .child(td_muted(format!(
                    "#{} · 运行 #{}",
                    approval.id, approval.run_id
                ))),
        )
        .child(
            text(bot_name(&approval))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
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
        let pretty = approval
            .params
            .as_ref()
            .filter(|value| !value.is_null())
            .map(|value| serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()))
            .unwrap_or_else(|| "{}".into());
        body = body.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(4.0))
                .child(
                    text("调用参数")
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(code_block(pretty)),
        );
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
    let sensitive_note = dynamic(move || {
        if sensitive && st.confirm.get() == Some(id) {
            Some(
                inline_alert(
                    "敏感写入会直接影响系统服务或数据，确认后将立即执行。",
                    || Tone::Danger,
                )
                .into_element(),
            )
        } else {
            None
        }
    });
    let actions = dynamic(move || {
        let busy = move || st.deciding.with(Option::is_some);
        let mut row = action_group().max_w_full();
        if sensitive {
            if st.confirm.get() == Some(id) {
                row = row
                    .child(
                        text("确认执行敏感写入？")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().destructive),
                    )
                    .child(button_secondary_state(
                        "取消",
                        move || st.deciding.with(Option::is_some),
                        move || {
                            if !busy() {
                                st.confirm.set(None);
                            }
                        },
                    ))
                    .child(button_danger_outline(
                        "确认批准敏感操作",
                        move || st.deciding.with(Option::is_some),
                        move || st.decide(id, true),
                    ));
            } else {
                row = row
                    .child(button_danger_outline(
                        "批准敏感操作",
                        move || st.deciding.with(Option::is_some),
                        move || st.confirm.set(Some(id)),
                    ))
                    .child(button_secondary_state(
                        "拒绝",
                        move || st.deciding.with(Option::is_some),
                        move || st.decide(id, false),
                    ));
            }
        } else {
            row = row
                .child(button_secondary_state(
                    "拒绝",
                    move || st.deciding.with(Option::is_some),
                    move || st.decide(id, false),
                ))
                .child(button_primary_state(
                    "批准",
                    move || st.deciding.with(Option::is_some),
                    move || st.decide(id, true),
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

fn history_card(approval: Approval) -> View {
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
    card()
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
        )
        .child(td_muted(history_time(&approval)))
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

fn summary_text(st: State) -> String {
    if !st.loaded.get() {
        return "正在读取审批记录…".into();
    }
    let pending = st.pending_count.get();
    let history = st
        .items
        .with(|items| items.iter().filter(|item| item.status != "pending").count());
    format!("待处理 {pending} 项 · 历史记录 {history} 项")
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
    let history_cards: Vec<View> = history.into_iter().map(history_card).collect();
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
            body = body.child(section_heading("历史记录".into())).child(
                text("暂无历史记录。")
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            );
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

pub(crate) fn page(wide: Memo<bool>) -> impl IntoElement {
    let st = State::new();
    st.refresh();
    set_interval(Duration::from_secs(5), move || st.poll());
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            text(move || summary_text(st))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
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
        .child(dynamic(move || content(st, wide)));
    page_shell(body)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
