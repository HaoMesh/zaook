use std::rc::Rc;

use nsh_base::{
    SelectItem, alert_dialog, collapsible, number_input, switch, tab, table, table_body,
    table_cell, table_head, table_header, tabs, theme,
};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api_delete_ok_authed, api_get_authed, api_post_ok_authed, api_put_authed,
    hub_ui::{copyable_value, danger_confirmation, muted_text, stamp, working_label},
    icons::Icon,
    ui::{
        ModalFrame, Tone, button_primary_state, button_secondary, button_secondary_state,
        choice_field, field_group, icon_button, icon_button_danger, inline_alert, modal_frame,
        password_field, status_badge, text_field,
    },
    ui_layout::{
        PAGE_GAP, SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid,
        loading_state, page_shell, table_panel, td, td_muted, text_tooltip, th, toolbar,
    },
    website_ui::feedback::{data_row, head_row},
};

const API: &str = "/api/v1/connections";
const KINDS: [(&str, &str); 4] = [
    ("cloudflare", "platform6_connection_cloudflare"),
    ("muse", "platform6_connection_muse"),
    ("bot", "platform6_connection_bot"),
    ("llm", "platform6_connection_llm"),
];
// Preserve saved unit values while translating the display labels.
const UNITS: [(&str, Option<&str>); 8] = [
    ("次", Some("platform6_unit_count")),
    ("积分", Some("platform6_unit_credits")),
    ("Token", None),
    ("MB", None),
    ("GB", None),
    ("分钟", Some("platform6_unit_minutes")),
    ("个", Some("platform6_unit_items")),
    ("%", None),
];

fn service_label(kind: &str) -> (String, Tone) {
    KINDS.iter().find(|(value, _)| *value == kind).map_or_else(
        || (t!("platform6_connection_service"), Tone::Muted),
        |(_, key)| (t!(*key), Tone::Info),
    )
}

fn unit_label(unit: &str) -> String {
    UNITS
        .iter()
        .find(|(value, _)| *value == unit)
        .and_then(|(_, key)| *key)
        .map_or_else(|| unit.to_owned(), |key| t!(key))
}

fn unit_choices() -> Vec<SelectItem> {
    UNITS
        .into_iter()
        .map(|(value, key)| {
            SelectItem::new(value, key.map_or_else(|| value.to_owned(), |key| t!(key)))
        })
        .collect()
}

/// 服务类型过滤页签：选中态用主题主色，与页面其余原生 `tabs()` 一致。
fn filter_tab(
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

/// 额度数字输入：范围与整数校验留在 `Form::payload`，输入框只负责数字与步进。
fn quota_number_input(
    label: String,
    placeholder: String,
    value: Signal<Option<f64>>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    number_input()
        .w_full()
        .h(px(32.0))
        .app_class(
            "flex-row items-center rounded-md border border-input bg-background disabled:opacity-50",
        )
        .input_class("flex-1 text-center text-foreground text-sm")
        .input_style(|s| s.h(px(30.0)))
        .accessibility_label(label)
        .placeholder(placeholder)
        .step(1.0)
        .decrement_button(td("—"))
        .increment_button(td("+"))
        .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
        .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
        .disabled(disabled)
        .value(move || value.get())
        .on_change(move |v: &Option<f64>| value.set(*v))
}

#[derive(Deserialize, PartialEq)]
struct Data {
    items: Vec<Account>,
    can_manage: bool,
    mail_enabled: bool,
    mailboxes: Vec<Mailbox>,
}

#[derive(Deserialize, PartialEq)]
struct Mailbox {
    name: String,
    email: String,
    provider: String,
    status: String,
    last_sync_at: Option<i64>,
}

#[derive(Deserialize, PartialEq)]
struct Account {
    id: i64,
    revision: i64,
    health: String,
    imported_at: Option<i64>,
    token_expires_at: Option<i64>,
    token_days_left: Option<i64>,
    api_rate: Option<ApiRate>,
    muse_allowance: Option<Allowance>,
    muse_source: Option<String>,
    muse_filename: Option<String>,
    #[serde(default)]
    muse_window_active: bool,
    #[serde(default)]
    muse_weekly_active: bool,
    kind: String,
    name: String,
    account: String,
    enabled: bool,
    model: String,
    status: String,
    quota_used: Option<i64>,
    quota_limit: Option<i64>,
    quota_unit: String,
    quota_period: String,
    quota_reset_on: Option<String>,
    resource_scope: String,
    expires_on: Option<String>,
    days_left: Option<i64>,
    checked_at: Option<i64>,
    zone_count: Option<i64>,
    active_zones: Option<i64>,
    latest_check: Option<CheckRow>,
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Period {
    used_percent: f64,
    resets_at_ms: i64,
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Allowance {
    as_of_ms: i64,
    window: Period,
    weekly: Period,
}

#[derive(Deserialize, PartialEq)]
struct ApiRate {
    remaining: i64,
    limit: i64,
    window: i64,
    resets_at: i64,
}

#[derive(Deserialize, PartialEq)]
struct CheckRow {
    status: String,
    health: String,
    detail: String,
    checked_at: i64,
}

#[derive(Deserialize, PartialEq)]
struct ChecksData {
    items: Vec<CheckRow>,
    history: Vec<CheckRow>,
}

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Edit(Option<i64>),
    Rotate(i64),
    Import(i64),
    Muse(i64),
}

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    data: Signal<Option<Rc<Data>>>,
    filter: Signal<&'static str>,
    busy: Signal<bool>,
    checking: Signal<Option<i64>>,
    error: Signal<String>,
    notice: Signal<Option<String>>,
    dialog: Signal<Option<Dialog>>,
    expanded: Signal<Option<i64>>,
    checks: Signal<Option<Rc<ChecksData>>>,
    checks_error: Signal<String>,
    data_request: Signal<u64>,
    checks_request: Signal<u64>,
    // 同一时间只允许一个原生删除确认弹窗。
    confirming: Signal<bool>,
}

impl State {
    fn refresh(self) {
        let request = self.data_request.get_untracked() + 1;
        self.data_request.set(request);
        self.busy.set(true);
        self.error.set(String::new());
        crate::spawn_root(self.owner, async move {
            match api_get_authed::<Data>(API).await {
                Ok(data) => {
                    if self.data_request.get_untracked() == request {
                        self.data.set(Some(Rc::new(data)));
                        if let Some(id) = self.expanded.get_untracked() {
                            self.load_checks(id);
                        }
                    }
                }
                Err(message) => {
                    if self.data_request.get_untracked() == request {
                        self.data.set(None);
                        self.error.set(message);
                    }
                }
            }
            if self.data_request.get_untracked() == request {
                self.busy.set(false);
            }
        });
    }

    fn open(self, dialog: Dialog) {
        self.error.set(String::new());
        self.notice.set(None);
        self.dialog.set(Some(dialog));
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.dialog.set(None);
            self.error.set(String::new());
        }
    }

    fn complete(self, result: Result<(), String>, notice: String) {
        self.busy.set(false);
        self.checking.set(None);
        match result {
            Err(message) => self.error.set(message),
            Ok(()) => {
                self.close();
                self.notice.set(Some(notice));
                self.refresh();
            }
        }
    }

    fn test(self, id: i64) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(String::new());
        self.notice.set(None);
        self.checking.set(Some(id));
        crate::spawn_root(self.owner, async move {
            let result = api_post_ok_authed(&format!("{API}/{id}/test"), &json!({})).await;
            if result.is_err() && self.expanded.get_untracked() == Some(id) {
                self.load_checks(id);
            }
            self.complete(result, t!("platform5_connection_tested"));
        });
    }

    fn load_checks(self, id: i64) {
        let request = self.checks_request.get_untracked() + 1;
        self.checks_request.set(request);
        self.checks.set(None);
        self.checks_error.set(String::new());
        crate::spawn_root(self.owner, async move {
            match api_get_authed::<ChecksData>(&format!("{API}/{id}/checks")).await {
                Ok(data) => {
                    if request == self.checks_request.get_untracked()
                        && self.expanded.get_untracked() == Some(id)
                    {
                        self.checks.set(Some(Rc::new(data)));
                    }
                }
                Err(message) => {
                    if request == self.checks_request.get_untracked()
                        && self.expanded.get_untracked() == Some(id)
                    {
                        self.checks_error.set(message);
                    }
                }
            }
        });
    }

    fn toggle_checks(self, id: i64) {
        if self.expanded.get_untracked() == Some(id) {
            self.expanded.set(None);
            self.checks_request.update(|r| *r = r.wrapping_add(1));
            self.checks.set(None);
            self.checks_error.set(String::new());
            return;
        }
        self.expanded.set(Some(id));
        self.load_checks(id);
    }

    /// 删除是原生确认弹窗：只有显式确认才发 DELETE，取消不发任何请求。
    fn ask_remove(self, id: i64, name: String) {
        if self.busy.get_untracked() || self.confirming.get_untracked() {
            return;
        }
        let shown = alert_dialog()
            .title(t!("platform6_connections_account_row_14", name = name))
            .description(format!(
                "{}{}",
                t!("platform6_connections_confirm_remove_subtitle"),
                t!("platform6_connections_confirm_remove")
            ))
            .cancel("cancel", t!("common.cancel"))
            .destructive("delete", t!("platform6_connections_confirm_remove_2"))
            .close_on_escape(true)
            .show();
        self.confirming.set(true);
        crate::spawn_root(self.owner, async move {
            let confirmed = shown
                .await
                .is_ok_and(|result| result.action.as_deref() == Some("delete"));
            self.confirming.set(false);
            if confirmed {
                self.remove(id);
            }
        });
    }

    fn remove(self, id: i64) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(String::new());
        crate::spawn_root(self.owner, async move {
            let result = api_delete_ok_authed(&format!("{API}/{id}")).await;
            if result.is_ok() && self.expanded.get_untracked() == Some(id) {
                self.expanded.set(None);
                self.checks_request.update(|r| *r = r.wrapping_add(1));
                self.checks.set(None);
                self.checks_error.set(String::new());
            }
            self.complete(result, t!("platform5_connection_deleted"));
        });
    }
}

fn summary_badges(state: State) -> AnyElement {
    dynamic(move || {
        let Some(data) = state.data.get() else {
            return view().child(td_muted(if state.busy.get() {
                t!("platform6_connections_summary_badges")
            } else {
                t!("platform6_connections_summary_badges_2")
            }));
        };
        let total = data.items.len();
        let enabled = data.items.iter().filter(|item| item.enabled).count();
        let connected = data
            .items
            .iter()
            .filter(|item| item.enabled && matches!(item.status.as_str(), "verified" | "limited"))
            .count();
        let attention = data
            .items
            .iter()
            .filter(|item| {
                item.enabled
                    && (matches!(item.status.as_str(), "invalid" | "error")
                        || matches!(item.health.as_str(), "warning" | "critical")
                        || item.token_days_left.is_some_and(|days| days <= 7)
                        || item.days_left.is_some_and(|days| days <= 7)
                        || item
                            .quota_used
                            .zip(item.quota_limit)
                            .is_some_and(|(used, limit)| used >= limit))
            })
            .count();
        let disabled = total.saturating_sub(enabled);
        let mut row = view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(
                t!("platform6_connections_summary_badges_3", total = total),
                || Tone::Info,
            ))
            .child(status_badge(
                t!(
                    "platform6_connections_summary_badges_4",
                    connected = connected
                ),
                || Tone::Success,
            ));
        if attention > 0 {
            row = row.child(status_badge(
                t!(
                    "platform6_connections_summary_badges_5",
                    attention = attention
                ),
                || Tone::Warning,
            ));
        }
        if disabled > 0 {
            row = row.child(status_badge(
                t!(
                    "platform6_connections_summary_badges_6",
                    disabled = disabled
                ),
                || Tone::Danger,
            ));
        }
        row
    })
}

pub(crate) fn page(wide: Memo<bool>) -> impl IntoElement {
    let owner = Owner::current();
    let state = State {
        owner,
        data: signal(None),
        filter: signal(""),
        busy: signal(false),
        checking: signal(None),
        error: signal(String::new()),
        notice: signal(None),
        dialog: signal(None),
        expanded: signal(None),
        checks: signal(None),
        checks_error: signal(String::new()),
        data_request: signal(0),
        checks_request: signal(0),
        confirming: signal(false),
    };
    crate::command_ui::bridge_plain(state.notice, Tone::Success);
    state.refresh();
    let filters = dynamic(move || {
        let count = |kind: &'static str| {
            state.data.with(|data| {
                data.as_ref().map_or(0, |data| {
                    if kind.is_empty() {
                        data.items.len()
                    } else {
                        data.items.iter().filter(|item| item.kind == kind).count()
                    }
                })
            })
        };
        let loaded = state.data.with(Option::is_some);
        let mut list = tabs()
            .orientation(Some(nsh_core::geometry::Axis::Horizontal))
            .accessibility_label(t!("nav.connections"))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (kind, key) in std::iter::once(("", "platform6_connections_all")).chain(KINDS) {
            let title = t!(key);
            let label = if loaded {
                format!("{title} {}", count(kind))
            } else {
                title
            };
            list = list.child(filter_tab(
                label,
                move || state.filter.get() == kind,
                move || state.filter.set(kind),
            ));
        }
        list
    });
    let actions = action_group()
        .child(
            icon_button(
                Icon::Refresh,
                t!("platform6_connections_page"),
                || false,
                move || state.busy.get(),
                move || state.refresh(),
            )
            .disabled(move || state.busy.get())
            .tooltip(text_tooltip(t!("platform6_connections_page"))),
        )
        .child(button_primary_state(
            t!("platform6_connections_page_2"),
            move || {
                state.busy.get()
                    || !state
                        .data
                        .with(|d| d.as_ref().is_some_and(|d| d.can_manage))
            },
            move || state.open(Dialog::Edit(None)),
        ));
    let content = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(PAGE_GAP))
        .child(toolbar(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(summary_badges(state))
                .child(filters),
            actions,
        ))
        .child(muted_text(t!("platform6_connections_page_3")))
        .child(when(
            move || state.dialog.get().is_none() && !state.error.with(String::is_empty),
            move || error_state(move || state.error.get()),
        ))
        .child(dynamic(move || {
            state
                .notice
                .get()
                .map(|notice| inline_alert(notice, || Tone::Success))
        }))
        .child(when(
            move || {
                state.busy.get()
                    && state.dialog.with(Option::is_none)
                    && state.checking.with(Option::is_none)
            },
            || loading_state(t!("platform6_connections_page_4")),
        ))
        .child(dynamic(move || {
            let data = state.data.get()?;
            let filter = state.filter.get();
            let wide = wide.get();
            let mut body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(PAGE_GAP))
                .child(account_table(state, &data, filter, wide));
            if filter.is_empty() && data.mail_enabled {
                body = body.child(mail_table(&data.mailboxes, wide));
            }
            Some(body.into_element())
        }));
    view()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(page_shell(content))
        .child(dynamic(move || {
            let dialog = state.dialog.get()?;
            let data = state.data.get_untracked()?;
            let find = |id| data.items.iter().find(|item| item.id == id);
            Some(match dialog {
                Dialog::Edit(id) => editor(state, id.and_then(find)).into_element(),
                Dialog::Rotate(id) => rotate_dialog(state, find(id)?).into_element(),
                Dialog::Import(id) => import_dialog(state, find(id)?).into_element(),
                Dialog::Muse(id) => muse_dialog(state, find(id)?).into_element(),
            })
        }))
}

fn column() -> View {
    view().flex_1().min_w(px(0.0)).flex_col().gap(px(4.0))
}

fn account_table(state: State, data: &Data, filter: &str, wide: bool) -> View {
    let panel = table_panel();
    let mut rows = data
        .items
        .iter()
        .filter(|a| filter.is_empty() || a.kind == filter)
        .peekable();
    if rows.peek().is_none() {
        if !filter.is_empty() {
            return panel.child(empty_state(
                t!("platform6_connections_account_table"),
                Some(t!("platform6_connections_account_table_2")),
                Some(
                    button_secondary(t!("platform6_connections_account_table_3"), move || {
                        state.filter.set("")
                    })
                    .into_element(),
                ),
            ));
        }
        let action = data.can_manage.then(|| {
            button_primary_state(
                t!("platform6_connections_page_2"),
                move || state.busy.get(),
                move || state.open(Dialog::Edit(None)),
            )
            .into_element()
        });
        let desc = if data.can_manage {
            t!("platform6_connections_account_table_4")
        } else {
            t!("platform6_connections_account_table_5")
        };
        return panel.child(empty_state(
            t!("platform6_connections_account_table_6"),
            Some(desc),
            action,
        ));
    }
    let mut list = table()
        .w_full()
        .min_w(px(0.0))
        .accessibility_label(t!("nav.connections"));
    if wide {
        list = list.child(
            table_header().child(
                head_row()
                    .child(
                        table_head()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(t!("platform6_connections_account_table_7"))),
                    )
                    .child(
                        table_head()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(t!("platform6_connections_account_table_8"))),
                    )
                    .child(
                        table_head()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(t!("platform6_connections_account_table_9"))),
                    )
                    .child(
                        table_head()
                            .w(px(224.0))
                            .flex_none()
                            .flex_row()
                            .justify_end()
                            .child(th(t!("mail.actions"))),
                    ),
            ),
        );
    }
    panel.child(
        list.child(
            table_body().children(rows.map(|a| account_row(state, a, data.can_manage, wide))),
        ),
    )
}

fn health_badge(health: &str) -> (String, Tone) {
    match health {
        "ok" => (t!("platform6_connections_health_badge_ok"), Tone::Success),
        "warning" => (
            t!("platform6_connections_health_badge_warning"),
            Tone::Warning,
        ),
        "critical" => (
            t!("platform6_connections_health_badge_critical"),
            Tone::Danger,
        ),
        _ => (t!("platform6_unknown"), Tone::Muted),
    }
}

fn check_status_label(status: &str) -> String {
    match status {
        "verified" => t!("platform6_connections_check_status_label_verified"),
        "limited" => t!("platform6_connections_check_status_label_limited"),
        "invalid" => t!("platform6_connections_check_status_label_invalid"),
        "error" => t!("platform6_connections_check_status_label_error"),
        "manual" => t!("platform6_connections_check_status_label_manual"),
        _ => t!("platform6_connections_check_status_label"),
    }
}

fn check_status_tone(status: &str) -> Tone {
    match status {
        "verified" => Tone::Success,
        "limited" => Tone::Warning,
        "invalid" | "error" => Tone::Danger,
        "manual" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn history_panel(state: State) -> View {
    let body = dynamic(move || {
        if !state.checks_error.with(String::is_empty) {
            return Some(error_state(move || state.checks_error.get()).into_element());
        }
        match state.checks.get() {
            None => Some(loading_state(t!("platform6_connections_history_panel")).into_element()),
            Some(data) => {
                let mut body = view().w_full().min_w(px(0.0)).flex_col().gap(px(6.0));
                if data.history.is_empty() {
                    body = body.child(empty_state(
                        t!("platform6_connections_history_panel_2"),
                        Some(t!("platform6_connections_history_panel_3")),
                        None,
                    ));
                }
                body = body.children(data.history.iter().map(check_history_row));
                if !data.items.is_empty() {
                    body = body
                        .child(td(t!("platform6_connections_history_panel_4")))
                        .children(data.items.iter().map(check_history_row));
                }
                Some(body.into_element())
            }
        }
    });
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(10.0))
        .bg(move || theme().background)
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            text(t!("platform6_connections_history_panel_5"))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        .child(body)
}

fn check_history_row(check: &CheckRow) -> View {
    let (health, tone) = health_badge(&check.health);
    let status_label = check_status_label(&check.status);
    let status_tone = check_status_tone(&check.status);
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(status_badge(health, move || tone))
        .child(status_badge(status_label, move || status_tone))
        .child(td_muted(stamp(check.checked_at)))
        .when(!check.detail.is_empty(), |v| {
            v.child(td_muted(check.detail.clone()))
        })
}

fn account_row(state: State, a: &Account, manage: bool, wide: bool) -> impl IntoElement {
    let id = a.id;
    let delete_name = a.name.clone();
    let (kind, kind_tone) = service_label(&a.kind);
    let mut identity = column()
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(td(a.name.clone()))
                .child(status_badge(kind, move || kind_tone)),
        )
        .child(copyable_value(id.to_string(), &t!("platform5_id")));
    if !a.account.is_empty() {
        identity = identity.child(copyable_value(
            a.account.clone(),
            &t!("platform5_account_id"),
        ));
    }
    if !a.resource_scope.is_empty() {
        identity = identity.child(
            text(t!(
                "platform6_connections_account_row",
                resource_scope = a.resource_scope
            ))
            .max_w_full()
            .truncate()
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground)
            .tooltip(text(a.resource_scope.clone())),
        );
    }
    let (label, tone) = match a.status.as_str() {
        _ if !a.enabled => (t!("intercept.disabled"), Tone::Danger),
        "manual" => (t!("platform6_connections_account_row_manual"), Tone::Muted),
        "verified" => (
            t!("platform6_connections_check_status_label_verified"),
            Tone::Success,
        ),
        "limited" => (
            t!("platform6_connections_account_row_limited"),
            Tone::Warning,
        ),
        "invalid" => (
            t!("platform6_connections_account_row_invalid"),
            Tone::Danger,
        ),
        "error" => (t!("platform6_connections_account_row_error"), Tone::Danger),
        _ => (t!("platform6_connections_check_status_label"), Tone::Muted),
    };
    let mut status = column().child(status_badge(label, move || tone));
    if a.enabled {
        let (label, tone) = health_badge(&a.health);
        status = status.child(status_badge(
            t!("platform6_connections_account_row_2", label = label),
            move || tone,
        ));
    }
    if let Some(ts) = a.token_expires_at {
        let tone = match a.token_days_left {
            Some(n) if n < 0 => Tone::Danger,
            Some(0..=7) => Tone::Warning,
            _ => Tone::Muted,
        };
        status = status.child(status_badge(
            t!("platform6_connections_account_row_3", time = stamp(ts)),
            move || tone,
        ));
    }
    if let Some(total) = a.zone_count {
        let zones = a.active_zones.map_or_else(
            || t!("platform6_connections_account_row_4", total = total),
            |active| {
                t!(
                    "platform6_connections_account_row_5",
                    active = active,
                    total = total
                )
            },
        );
        status = status.child(td_muted(zones));
    }
    if let Some(ts) = a.checked_at {
        status = status.child(td_muted(stamp(ts)));
    }
    if !a.model.is_empty() {
        status = status.child(
            text(a.model.clone())
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground)
                .tooltip(text(a.model.clone())),
        );
    }
    if let Some(check) = &a.latest_check {
        let (label, tone) = health_badge(&check.health);
        status = status.child(status_badge(
            t!("platform6_connections_account_row_6", label = label),
            move || tone,
        ));
        if !check.detail.is_empty() {
            status = status.child(td_muted(check.detail.clone()));
        }
        let check_label = check_status_label(&check.status);
        let check_tone = check_status_tone(&check.status);
        status = status.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(check_label, move || check_tone))
                .child(td_muted(stamp(check.checked_at))),
        );
    }
    let quota = quota_column(a);
    let mut actions = action_group().justify_end();
    if a.kind == "cloudflare" {
        let enabled = a.enabled;
        actions = actions.child(button_secondary_state(
            move || {
                if state.checking.get() == Some(id) {
                    t!("platform6_connections_account_row_7")
                } else {
                    t!("agents_ui.role_tester")
                }
            },
            move || !enabled || !manage || state.busy.get(),
            move || state.test(id),
        ));
    }
    actions = actions.child(button_secondary_state(
        move || {
            if state.expanded.get() == Some(id) {
                t!("platform6_connections_account_row_8")
            } else {
                t!("platform6_connections_account_row_9")
            }
        },
        move || false,
        move || state.toggle_checks(id),
    ));
    let disabled = move || !manage || state.busy.get();
    if manage {
        if matches!(a.kind.as_str(), "cloudflare" | "llm") {
            actions = actions.child(button_secondary_state(
                t!("platform6_connections_account_row_10"),
                disabled,
                move || state.open(Dialog::Rotate(id)),
            ));
        }
        if a.kind == "muse" && a.enabled {
            actions = actions.child(button_secondary_state(
                t!("platform6_connections_account_row_11"),
                disabled,
                move || state.open(Dialog::Muse(id)),
            ));
        }
        actions = actions.child(button_secondary_state(
            t!("platform6_connections_account_row_12"),
            disabled,
            move || state.open(Dialog::Import(id)),
        ));
    }
    let edit = t!("platform6_connections_account_row_13", name = a.name);
    let delete = t!("platform6_connections_account_row_14", name = a.name);
    actions = actions
        .child(
            icon_button(
                Icon::Pencil,
                edit.clone(),
                || false,
                disabled,
                move || state.open(Dialog::Edit(Some(id))),
            )
            .disabled(disabled)
            .tooltip(text_tooltip(edit)),
        )
        .child(
            icon_button_danger(Icon::Trash2, delete.clone(), disabled, move || {
                state.ask_remove(id, delete_name.clone())
            })
            .disabled(disabled)
            .tooltip(text_tooltip(delete)),
        );
    let row = if wide {
        data_row()
            .child(table_cell().flex_1().min_w(px(0.0)).child(identity))
            .child(table_cell().flex_1().min_w(px(0.0)).child(status))
            .child(table_cell().flex_1().min_w(px(0.0)).child(quota))
            .child(table_cell().w(px(224.0)).flex_none().child(actions))
    } else {
        data_row().child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(toolbar(identity, actions))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(status)
                        .child(quota),
                ),
        )
    };
    collapsible()
        .open(move || state.expanded.get() == Some(id))
        .reveal(true)
        .content(history_panel(state))
        .child(row)
}

fn quota_suffix(a: &Account) -> Option<String> {
    if let Some(date) = a.quota_reset_on.as_deref().filter(|s| !s.is_empty()) {
        return Some(t!("platform6_connections_quota_suffix", date = date));
    }
    match a.quota_period.as_str() {
        "day" => Some(t!("platform6_connections_quota_suffix_2")),
        "month" => Some(t!("platform6_connections_quota_suffix_3")),
        "one_time" => Some(t!("platform6_connections_quota_suffix_4")),
        _ => None,
    }
}

fn quota_column(a: &Account) -> View {
    let unit = unit_label(&a.quota_unit);
    let suffix = quota_suffix(a);
    let (quota, tone) = match (a.quota_used, a.quota_limit) {
        (Some(u), Some(l)) if u >= l => (
            t!(
                "platform6_connections_quota_column",
                u = u,
                l = l,
                unit = unit
            ),
            Tone::Danger,
        ),
        (Some(u), Some(l)) if i128::from(u) * 10 >= i128::from(l) * 9 => (
            t!(
                "platform6_connections_quota_column_2",
                value = l - u,
                unit = unit
            ),
            Tone::Warning,
        ),
        (Some(u), Some(l)) => (
            t!(
                "platform6_connections_quota_column_3",
                u = u,
                l = l,
                unit = unit
            ),
            Tone::Info,
        ),
        (Some(u), None) => (
            t!("platform6_connections_quota_column_4", u = u, unit = unit),
            Tone::Muted,
        ),
        (None, Some(l)) => (
            t!("platform6_connections_quota_column_5", l = l, unit = unit),
            Tone::Muted,
        ),
        _ => (t!("platform6_connections_quota_column_6"), Tone::Muted),
    };
    let mut col = column().child(status_badge(quota, move || tone));
    if let Some(ts) = a.imported_at {
        col = col
            .child(action_group().child(status_badge(
                t!("platform6_connections_quota_column_7"),
                || Tone::Info,
            )))
            .child(td_muted(stamp(ts)));
    } else if a.quota_used.is_some() || a.quota_limit.is_some() {
        col = col.child(action_group().child(status_badge(
            t!("platform6_connections_check_status_label_manual"),
            || Tone::Info,
        )));
    }
    if let Some(usage) = &a.muse_allowance {
        let source = if a.muse_source.as_deref() == Some("file") {
            t!("platform6_connections_quota_column_8")
        } else {
            t!("platform6_connections_quota_column_7")
        };
        col = col
            .child(
                action_group().child(status_badge(format!("Muse Code · {source}"), || {
                    Tone::Info
                })),
            )
            .child(crate::hub_ui::muted_text(t!(
                "platform6_connections_quota_column_9",
                time = stamp(usage.as_of_ms / 1000)
            )));
        for (name, period, active) in [
            (
                t!("platform6_connections_quota_column_10"),
                &usage.window,
                a.muse_window_active,
            ),
            (
                t!("platform6_connections_quota_column_11"),
                &usage.weekly,
                a.muse_weekly_active,
            ),
        ] {
            if active {
                col = col.child(td_muted(t!(
                    "platform6_connections_quota_column_12",
                    name = name,
                    used_percent = period.used_percent
                )));
            } else {
                col = col.child(status_badge(
                    t!("platform6_connections_quota_column_13", name = name),
                    || Tone::Danger,
                ));
            }
            col = col.child(crate::hub_ui::muted_text(t!(
                "platform6_connections_quota_column_14",
                time = stamp(period.resets_at_ms / 1000)
            )));
        }
    }
    if let Some(r) = &a.api_rate {
        col = col
            .child(crate::hub_ui::muted_text(t!(
                "platform6_connections_quota_column_15",
                window = r.window,
                remaining = r.remaining,
                limit = r.limit
            )))
            .child(crate::hub_ui::muted_text(t!(
                "platform6_connections_quota_column_16",
                time = stamp(r.resets_at)
            )));
    }
    if let Some(s) = suffix {
        col = col.child(td_muted(s));
    }
    match (&a.expires_on, a.days_left) {
        (Some(date), Some(d)) if d < 0 => col.child(status_badge(
            t!("platform6_connections_quota_column_17", date = date),
            || Tone::Danger,
        )),
        (Some(_), Some(0)) => col.child(status_badge(
            t!("platform6_connections_quota_column_18"),
            || Tone::Warning,
        )),
        (Some(_), Some(d)) if d <= 7 => col.child(status_badge(
            t!("platform6_connections_quota_column_19", d = d),
            || Tone::Warning,
        )),
        (Some(date), _) => col.child(td_muted(t!(
            "platform6_connections_quota_column_20",
            date = date
        ))),
        _ => col.child(td_muted(t!("platform6_connections_quota_column_21"))),
    }
}

fn account_header(item: &Account) -> View {
    let id = item.id;
    let (kind, kind_tone) = service_label(&item.kind);
    let (state_label, state_tone) = if item.enabled {
        health_badge(&item.health)
    } else {
        (t!("intercept.disabled"), Tone::Danger)
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(td(format!("{} · #{id}", item.name)))
        .child(status_badge(kind, move || kind_tone))
        .child(status_badge(state_label, move || state_tone))
}

fn mail_table(accounts: &[Mailbox], wide: bool) -> View {
    let mut panel = table_panel();
    if accounts.is_empty() {
        panel = panel.child(empty_state(
            t!("platform6_connections_mail_table"),
            Some(t!("platform6_connections_mail_table_2")),
            None,
        ));
    }
    let rows = accounts.iter().map(|m| {
        let (label, tone) = match m.status.as_str() {
            "disabled" => (t!("intercept.disabled"), Tone::Danger),
            "synced" => (t!("platform6_connections_mail_table_synced"), Tone::Success),
            "error" => (t!("mailagg_ui.sync_error"), Tone::Danger),
            _ => (t!("platform6_connections_mail_table_3"), Tone::Warning),
        };
        let identity = column()
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(td(m.name.clone()))
                    .child(status_badge(m.provider.clone(), || Tone::Info)),
            )
            .child(copyable_value(
                m.email.clone(),
                &t!("platform5_email_address"),
            ));
        let mut status = column().child(status_badge(label, move || tone));
        if let Some(ts) = m.last_sync_at {
            status = status.child(td_muted(t!(
                "platform6_connections_mail_table_4",
                time = stamp(ts)
            )));
        }
        if wide {
            data_row()
                .child(table_cell().flex_1().min_w(px(0.0)).child(identity))
                .child(table_cell().flex_1().min_w(px(0.0)).child(status))
        } else {
            data_row().child(
                table_cell()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(column().child(identity).child(status)),
            )
        }
    });
    if !accounts.is_empty() {
        panel = panel.child(
            table()
                .w_full()
                .min_w(px(0.0))
                .accessibility_label(t!("mail.mailboxes_title"))
                .child(table_body().children(rows)),
        );
    }
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            status_badge(
                t!("platform6_connections_mail_table_5", count = accounts.len()),
                || Tone::Info,
            ),
            button_secondary(t!("rbac.perm_mail_manage"), || {
                crate::navigate("mail/accounts")
            }),
        ))
        .child(panel)
}

#[derive(Clone, Copy)]
struct Form {
    id: Option<i64>,
    revision: Option<i64>,
    kind: Signal<String>,
    name: Signal<String>,
    account: Signal<String>,
    enabled: Signal<bool>,
    model: Signal<String>,
    token: Signal<String>,
    used: Signal<Option<f64>>,
    limit: Signal<Option<f64>>,
    unit: Signal<String>,
    period: Signal<String>,
    reset: Signal<String>,
    scope: Signal<String>,
    expires: Signal<String>,
}

impl Form {
    fn new(state: State, item: Option<&Account>) -> Self {
        let filter = state.filter.get_untracked();
        let preset = if filter.is_empty() {
            "cloudflare"
        } else {
            filter
        };
        Self {
            id: item.map(|a| a.id),
            revision: item.map(|a| a.revision),
            kind: signal(item.map_or(preset, |a| &a.kind).to_owned()),
            name: signal(item.map(|a| a.name.clone()).unwrap_or_default()),
            account: signal(item.map(|a| a.account.clone()).unwrap_or_default()),
            enabled: signal(item.is_none_or(|a| a.enabled)),
            model: signal(item.map(|a| a.model.clone()).unwrap_or_default()),
            token: signal(String::new()),
            used: signal(item.and_then(|a| a.quota_used).map(|n| n as f64)),
            limit: signal(item.and_then(|a| a.quota_limit).map(|n| n as f64)),
            unit: signal(item.map_or(UNITS[0].0, |a| &a.quota_unit).to_owned()),
            period: signal(item.map_or("none", |a| a.quota_period.as_str()).to_owned()),
            reset: signal(
                item.and_then(|a| a.quota_reset_on.clone())
                    .unwrap_or_default(),
            ),
            scope: signal(item.map(|a| a.resource_scope.clone()).unwrap_or_default()),
            expires: signal(item.and_then(|a| a.expires_on.clone()).unwrap_or_default()),
        }
    }

    fn payload(self) -> Result<Value, String> {
        let number = |field: Signal<Option<f64>>| match field.get_untracked() {
            None => Ok(None),
            Some(value) if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 => {
                Ok(Some(value as i64))
            }
            Some(_) => Err(t!("platform6_connections_payload")),
        };
        let expires = self.expires.get_untracked();
        let expires = expires.trim();
        let reset = self.reset.get_untracked();
        let reset = reset.trim();
        Ok(json!({
            "revision":self.revision,
            "name":self.name.get_untracked(), "account":self.account.get_untracked(),
            "enabled":self.enabled.get_untracked(), "kind":self.kind.get_untracked(),
            "model":self.model.get_untracked(), "token":self.token.get_untracked(),
            "quota_used":number(self.used)?, "quota_limit":number(self.limit)?,
            "quota_unit":self.unit.get_untracked(), "quota_period":self.period.get_untracked(),
            "quota_reset_on":(!reset.is_empty()).then_some(reset), "quota_source":"manual",
            "resource_scope":self.scope.get_untracked().trim(),
            "expires_on":(!expires.is_empty()).then_some(expires),
        }))
    }

    fn save(self, state: State) {
        if state.busy.get_untracked() {
            return;
        }
        let body = match self.payload() {
            Ok(v) => v,
            Err(e) => {
                state.error.set(e);
                return;
            }
        };
        state.busy.set(true);
        state.error.set(String::new());
        crate::spawn_root(state.owner, async move {
            let result = match self.id {
                Some(id) => api_put_authed::<Value>(&format!("{API}/{id}"), &body)
                    .await
                    .map(|_| ()),
                None => api_post_ok_authed(API, &body).await,
            };
            if result.is_ok() {
                self.token.set(String::new());
                if self.id.is_none() {
                    state.filter.set("");
                }
            }
            state.complete(result, t!("platform5_connection_saved"));
        });
    }
}

fn editor(state: State, item: Option<&Account>) -> impl IntoElement {
    let form = Form::new(state, item);
    let busy = move || state.busy.get();
    let save = move || form.save(state);
    let editing = form.id.is_some();
    let field = move |label: &str, hint: &str, sig: Signal<String>| {
        field_group(
            label.into(),
            text_field(hint.into(), sig, move |v| sig.set(v)).on_submit(move |_: &str| save()),
            None,
        )
    };
    let body = view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dialog_error(state))
        .child(
            form_grid()
                .child(form_cell(choice_field(
                    t!("platform6_connections_editor"),
                    form.kind,
                    KINDS
                        .into_iter()
                        .map(|(k, key)| SelectItem::new(k, t!(key)))
                        .collect(),
                    move || busy() || editing,
                    move |_| {
                        form.token.set(String::new());
                        form.model.set(String::new());
                        state.error.set(String::new());
                    },
                )))
                .child(form_cell(field_group(
                    t!("platform6_connections_editor_2"),
                    switch()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .checked(move || form.enabled.get())
                        .disabled(busy)
                        .accessibility_label(t!("platform6_connections_editor_2"))
                        .track_class(
                            "w-10 h-6 rounded-full bg-input checked:bg-primary transition-colors",
                        )
                        .thumb_class(
                            "w-5 h-5 rounded-full bg-background checked:translate-x-4 transition-transform",
                        )
                        .on_change(move |checked: &bool| form.enabled.set(*checked))
                        .child(
                            text(move || {
                                if form.enabled.get() {
                                    t!("mail.enabled")
                                } else {
                                    t!("mail.disabled")
                                }
                            })
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                        ),
                    None,
                ))),
        )
        .child(
            form_grid()
                .child(form_cell(field(
                    &t!("platform6_connections_editor_3"),
                    &t!("platform6_connections_editor_name"),
                    form.name,
                )))
                .child(form_cell(field(
                    &t!("platform6_connections_editor_4"),
                    &t!("platform6_connections_editor_account"),
                    form.account,
                ))),
        )
        .child(dynamic(move || {
            let kind = form.kind.get();
            let mut group = view().w_full().flex_col().gap(px(SECTION_GAP));
            let hint = match kind.as_str() {
                "cloudflare" => t!("platform6_connections_editor_cloudflare"),
                "llm" => {
                    group = group.child(field(
                        &t!("platform6_connections_editor_5"),
                        &t!("platform6_connections_editor_model"),
                        form.model,
                    ));
                    t!("platform6_connections_editor_6")
                }
                _ => {
                    return Some(
                        inline_alert(t!("platform6_connections_editor_7"), || Tone::Info)
                            .into_element(),
                    );
                }
            };
            if editing {
                return Some(
                    group
                        .child(td_muted(t!("platform6_connections_editor_8")))
                        .into_element(),
                );
            }
            Some(
                group
                    .child(field_group(
                        t!("platform6_connections_editor_9"),
                        password_field(
                            t!("platform6_connections_editor_10"),
                            form.token,
                            move |v| form.token.set(v),
                        )
                        .on_submit(move |_: &str| save()),
                        Some(hint),
                    ))
                    .into_element(),
            )
        }))
        .child(td_muted(t!("platform6_connections_editor_11")))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("platform6_connections_editor_12"),
                    quota_number_input(
                        t!("platform6_connections_editor_12"),
                        t!("platform6_connections_editor_used"),
                        form.used,
                        busy,
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("platform6_connections_editor_13"),
                    quota_number_input(
                        t!("platform6_connections_editor_13"),
                        t!("platform6_connections_editor_limit"),
                        form.limit,
                        busy,
                    ),
                    None,
                ))),
        )
        .child(
            form_grid()
                .child(form_cell(choice_field(
                    t!("platform6_connections_editor_14"),
                    form.unit,
                    unit_choices(),
                    busy,
                    |_| {},
                )))
                .child(form_cell(choice_field(
                    t!("platform6_connections_editor_15"),
                    form.period,
                    period_choices(),
                    busy,
                    |_| {},
                ))),
        )
        .child(
            form_grid()
                .child(form_cell(field(
                    &t!("platform6_connections_editor_16"),
                    "YYYY-MM-DD",
                    form.reset,
                )))
                .child(form_cell(field(
                    &t!("platform6_connections_editor_17"),
                    "YYYY-MM-DD",
                    form.expires,
                ))),
        )
        .child(form_grid().child(form_cell(field(
            &t!("platform6_connections_editor_18"),
            &t!("platform6_connections_editor_scope"),
            form.scope,
        ))));
    let title = if editing {
        t!("platform6_connections_editor_19")
    } else {
        t!("platform6_connections_page_2")
    };
    let (badge_label, badge_tone) = if editing {
        (t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (t!("dlginfra_badge_create"), Tone::Info)
    };
    modal_frame(
        ModalFrame::new(title, 580.0, Rc::new(move || state.close()), body)
            .badge(badge_label, badge_tone)
            .subtitle(t!("platform6_connections_editor_subtitle"))
            .footer(dialog_actions(state).child(button_primary_state(
                move || {
                    if busy() {
                        t!("common.saving")
                    } else {
                        t!("platform6_connections_editor_20")
                    }
                },
                busy,
                save,
            ))),
    )
}

fn dialog_error(state: State) -> impl IntoElement {
    when(
        move || !state.error.with(String::is_empty),
        move || error_state(move || state.error.get()),
    )
}

fn dialog_actions(state: State) -> View {
    action_group().justify_end().child(button_secondary_state(
        t!("common.cancel"),
        move || state.busy.get(),
        move || state.close(),
    ))
}

fn rotate_dialog(state: State, item: &Account) -> impl IntoElement {
    let (id, revision) = (item.id, item.revision);
    let token = signal(String::new());
    let save = move || {
        if state.busy.get_untracked() {
            return;
        }
        let new_token = token.get_untracked();
        if new_token.is_empty() {
            state
                .error
                .set(t!("platform6_connections_rotate_dialog_error"));
            return;
        }
        state.busy.set(true);
        state.error.set(String::new());
        crate::spawn_root(state.owner, async move {
            let body = json!({"revision":revision,"token":new_token});
            let result = api_post_ok_authed(&format!("{API}/{id}/rotate"), &body).await;
            if result.is_ok() {
                token.set(String::new());
            }
            state.complete(result, t!("platform5_connection_rotated"));
        });
    };
    let note = if item.kind == "cloudflare" {
        t!("platform6_connections_rotate_dialog")
    } else {
        t!("platform6_connections_rotate_dialog_2")
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(account_header(item))
        .child(dialog_error(state))
        .child(inline_alert(
            t!("platform6_connections_rotate_dialog_3"),
            || Tone::Warning,
        ))
        .child(field_group(
            t!("platform6_connections_rotate_dialog_4"),
            password_field(
                t!("platform6_connections_rotate_dialog_5"),
                token,
                move |v| token.set(v),
            ),
            Some(note),
        ));
    modal_frame(
        ModalFrame::new(
            t!("platform6_connections_account_row_10"),
            460.0,
            Rc::new(move || state.close()),
            body,
        )
        .badge(t!("dlginfra_badge_warning"), Tone::Warning)
        .subtitle(t!("platform6_connections_rotate_dialog_subtitle"))
        .footer(dialog_actions(state).child(dynamic(move || {
            if !state.busy.get() && token.with(String::is_empty) {
                button_secondary_state(t!("platform6_connections_rotate_dialog_6"), || true, || {})
                    .into_element()
            } else {
                danger_confirmation(
                    t!("platform6_connections_rotate_dialog_6"),
                    move || state.busy.get(),
                    save,
                )
                .into_element()
            }
        }))),
    )
}

// The full export never leaves the browser. Send only the two mapped integers
// and explicit quota metadata, never arbitrary paths, labels or provider keys.
fn mapped_usage(
    document: &str,
    used: &str,
    limit: &str,
    percent: bool,
) -> Result<(i64, i64), String> {
    if document.len() > 128 * 1024 {
        return Err(t!("platform6_connections_mapped_usage"));
    }
    let data: Value =
        serde_json::from_str(document).map_err(|_| t!("platform6_connections_mapped_usage_2"))?;
    let number = |path: &str| -> Result<i64, String> {
        if !path.starts_with('/')
            || path.len() > 256
            || path
                .split('~')
                .skip(1)
                .any(|part| !part.starts_with(['0', '1']))
        {
            return Err(t!("platform6_connections_mapped_usage_3"));
        }
        data.pointer(path)
            .and_then(Value::as_i64)
            .filter(|n| (0..=9_007_199_254_740_991).contains(n))
            .ok_or_else(|| t!("platform6_connections_mapped_usage_4"))
    };
    if !percent && used == limit {
        return Err(t!("platform6_connections_mapped_usage_5"));
    }
    let used = number(used)?;
    let limit = if percent { 100 } else { number(limit)? };
    if limit == 0 {
        return Err(t!("platform6_connections_mapped_usage_6"));
    }
    Ok((used, limit))
}

fn muse_export(raw: &str) -> Result<Allowance, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Export {
        schema_version: u32,
        allowance: Option<Allowance>,
    }
    if raw.len() > 128 * 1024 {
        return Err(t!("platform6_connections_muse_export"));
    }
    let export: Export =
        serde_json::from_str(raw).map_err(|_| t!("platform6_connections_muse_export_2"))?;
    if export.schema_version != 1 {
        return Err(t!("platform6_connections_muse_export_3"));
    }
    let usage = export
        .allowance
        .ok_or(t!("platform6_connections_muse_export_4"))?;
    if !(1_000_000_000_000..=9_999_999_999_999).contains(&usage.as_of_ms)
        || [&usage.window, &usage.weekly].into_iter().any(|p| {
            !(0.0..=100.0).contains(&p.used_percent)
                || p.resets_at_ms <= usage.as_of_ms
                || p.resets_at_ms > usage.as_of_ms + 8 * 86_400_000
        })
    {
        return Err(t!("platform6_connections_muse_export_5"));
    }
    Ok(usage)
}

fn muse_dialog(state: State, item: &Account) -> impl IntoElement {
    let (id, revision) = (item.id, item.revision);
    let raw = signal(String::new());
    let save = move || {
        if state.busy.get_untracked() {
            return;
        }
        let usage = match raw.with_untracked(|raw| muse_export(raw)) {
            Ok(usage) => usage,
            Err(err) => {
                state.error.set(err);
                return;
            }
        };
        state.busy.set(true);
        state.error.set(String::new());
        let body = json!({"revision":revision,"allowance":usage});
        crate::spawn_root(state.owner, async move {
            state.complete(
                api_post_ok_authed(&format!("{API}/{id}/usage/muse"), &body).await,
                t!("platform5_connection_imported"),
            );
        });
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(account_header(item))
        .child(dialog_error(state))
        .child(inline_alert(
            t!("platform6_connections_muse_dialog"),
            || Tone::Info,
        ))
        .child(crate::hub_ui::muted_text(t!(
            "platform6_connections_muse_dialog_2",
            value = item.muse_filename.as_deref().unwrap_or_default()
        )))
        .child(field_group(
            "muse usage --json".into(),
            text_field(
                t!("platform6_connections_muse_dialog_3"),
                raw,
                move |text| raw.set(text),
            )
            .multiline(true)
            .h(px(104.0)),
            None,
        ))
        .child(dynamic(move || {
            raw.with(|text| {
                muse_export(text).ok().map(|v| {
                    column()
                        .child(td_muted(t!(
                            "platform6_connections_muse_dialog_4",
                            time = stamp(v.as_of_ms / 1000)
                        )))
                        .child(td(t!(
                            "platform6_connections_muse_dialog_5",
                            used_percent = v.window.used_percent,
                            time = stamp(v.window.resets_at_ms / 1000)
                        )))
                        .child(td(t!(
                            "platform6_connections_muse_dialog_6",
                            used_percent = v.weekly.used_percent,
                            time = stamp(v.weekly.resets_at_ms / 1000)
                        )))
                })
            })
        }));
    modal_frame(
        ModalFrame::new(
            t!("platform6_connections_muse_dialog_7"),
            540.0,
            Rc::new(move || state.close()),
            body,
        )
        .subtitle(t!("platform6_connections_muse_dialog_subtitle"))
        .footer(dialog_actions(state).child(button_primary_state(
            working_label(t!("platform6_connections_muse_dialog_8"), move || {
                state.busy.get()
            }),
            move || state.busy.get() || raw.with(String::is_empty),
            save,
        ))),
    )
}

fn import_dialog(state: State, item: &Account) -> impl IntoElement {
    let (id, revision) = (item.id, item.revision);
    let document = signal(String::new());
    let used_path = signal("/used".to_string());
    let limit_path = signal("/limit".to_string());
    let unit = signal(item.quota_unit.clone());
    let period = signal(item.quota_period.clone());
    let reset = signal(item.quota_reset_on.clone().unwrap_or_default());
    let busy = move || state.busy.get();
    let save = move || {
        if state.busy.get_untracked() {
            return;
        }
        let unit = unit.get_untracked();
        let mapped = document.with_untracked(|raw| {
            mapped_usage(
                raw,
                used_path.get_untracked().trim(),
                limit_path.get_untracked().trim(),
                unit == "%",
            )
        });
        let (used, limit) = match mapped {
            Ok(pair) => pair,
            Err(msg) => {
                state.error.set(msg);
                return;
            }
        };
        let reset = reset.get_untracked();
        let reset = reset.trim();
        let body = json!({"revision":revision,"used":used,"limit":limit,"unit":unit,"period":period.get_untracked(),"reset_on":(!reset.is_empty()).then_some(reset)});
        state.busy.set(true);
        state.error.set(String::new());
        crate::spawn_root(state.owner, async move {
            state.complete(
                api_post_ok_authed(&format!("{API}/{id}/usage/import"), &body).await,
                t!("platform5_connection_imported"),
            );
        });
    };
    let field = |label: &str, hint: &str, value: Signal<String>| {
        field_group(
            label.into(),
            text_field(hint.into(), value, move |v| value.set(v)),
            None,
        )
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(account_header(item))
        .child(dialog_error(state))
        .child(inline_alert(
            t!("platform6_connections_import_dialog"),
            || Tone::Info,
        ))
        .child(field_group(
            t!("platform6_connections_import_dialog_2"),
            text_field(r#"{"used":90,"limit":100}"#.into(), document, move |v| {
                document.set(v)
            })
            .multiline(true)
            .h(px(90.0)),
            Some(t!("platform6_connections_import_dialog_3")),
        ))
        .child(
            form_grid()
                .child(form_cell(field(
                    &t!("platform6_connections_import_dialog_4"),
                    "/used",
                    used_path,
                )))
                .child(when(
                    move || unit.get() != "%",
                    move || {
                        form_cell(field(
                            &t!("platform6_connections_import_dialog_5"),
                            "/limit",
                            limit_path,
                        ))
                    },
                )),
        )
        .child(
            form_grid()
                .child(form_cell(choice_field(
                    t!("platform6_connections_editor_14"),
                    unit,
                    unit_choices(),
                    busy,
                    |_| {},
                )))
                .child(form_cell(choice_field(
                    t!("platform6_connections_editor_15"),
                    period,
                    period_choices(),
                    busy,
                    |_| {},
                ))),
        )
        .child(field(
            &t!("platform6_connections_import_dialog_6"),
            "YYYY-MM-DD",
            reset,
        ));
    modal_frame(
        ModalFrame::new(
            t!("platform6_connections_import_dialog_7"),
            560.0,
            Rc::new(move || state.close()),
            body,
        )
        .subtitle(t!("platform6_connections_import_dialog_subtitle"))
        .footer(dialog_actions(state).child(button_primary_state(
            working_label(t!("platform6_connections_muse_dialog_8"), busy),
            busy,
            save,
        ))),
    )
}

fn period_choices() -> Vec<SelectItem> {
    vec![
        SelectItem::new("none", t!("platform6_connections_period_choices")),
        SelectItem::new("day", t!("platform6_connections_period_choices_2")),
        SelectItem::new("month", t!("platform6_connections_period_choices_3")),
        SelectItem::new("one_time", t!("platform6_connections_quota_suffix_4")),
    ]
}

#[cfg(test)]
mod tests {
    use super::{mapped_usage, muse_export};

    #[test]
    fn muse_periods_are_independent_and_private_metadata_stays_local() {
        crate::hub_ui::test_locale::run(|| {
            let src = r#"{"schemaVersion":1,"allowance":{"asOfMs":1794636810548,"tier":"private-value","window":{"usedPercent":1.25,"resetsAtMs":1794651434000},"weekly":{"usedPercent":91,"resetsAtMs":1794787200000}}}"#;
            let usage = muse_export(src).unwrap();
            assert_eq!(usage.window.used_percent, 1.25);
            assert_eq!(usage.weekly.used_percent, 91.0);
            assert!(
                !serde_json::to_string(&usage)
                    .unwrap()
                    .contains("private-value")
            );
            assert!(muse_export(&src.replace("1.25", "114")).is_err());
            assert!(muse_export(&src.replace("1794651434000", "1794651434")).is_err());
            assert!(muse_export(r#"{"schemaVersion":1,"allowance":null}"#).is_err());
        });
    }

    #[test]
    fn maps_only_explicit_integer_quota_fields() {
        crate::hub_ui::test_locale::run(|| {
            let data = r#"{"data":[{"a/b":92,"cap":120}],"float":2.5,"string":"100","big":9007199254740992,"zero":0}"#;
            assert_eq!(
                mapped_usage(data, "/data/0/a~1b", "/data/0/cap", false).unwrap(),
                (92, 120)
            );
            assert_eq!(
                mapped_usage(data, "/data/0/a~1b", "", true).unwrap(),
                (92, 100)
            );
            for path in [
                "/missing",
                "/float",
                "/string",
                "/big",
                "/zero",
                "/data/0/a~1b",
            ] {
                assert!(mapped_usage(data, "/data/0/a~1b", path, false).is_err());
            }
        });
    }
}
