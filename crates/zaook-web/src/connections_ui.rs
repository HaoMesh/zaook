use std::rc::Rc;

use nsh_base::{SelectItem, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api_delete_ok_authed, api_get_authed, api_post_ok_authed, api_put_authed,
    hub_ui::{copyable_value, danger_confirmation, muted_text, stamp, working_label},
    icons::Icon,
    ui::{
        ModalFrame, Tone, button_primary_state, button_secondary, button_secondary_state,
        choice_field, field_group, filter_chip, icon_button, icon_button_danger, inline_alert,
        modal_frame, password_field, status_badge, text_field,
    },
    ui_layout::{
        PAGE_GAP, SECTION_GAP, action_group, chip_group, empty_state, error_state, form_cell,
        form_grid, loading_state, page_shell, table_head, table_panel, table_row, td, td_muted,
        text_tooltip, th, toolbar,
    },
};

const API: &str = "/api/v1/connections";
const KINDS: [(&str, &str); 4] = [
    ("cloudflare", "Cloudflare"),
    ("muse", "Muse"),
    ("bot", "其他 Bot"),
    ("llm", "模型服务"),
];
const UNITS: [&str; 8] = ["次", "积分", "Token", "MB", "GB", "分钟", "个", "%"];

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
    Remove(i64),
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
                "正在读取连接概览…"
            } else {
                "连接概览待加载，请刷新重试。"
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
            .child(status_badge(format!("连接 {total}"), || Tone::Info))
            .child(status_badge(format!("已连接 {connected}"), || {
                Tone::Success
            }));
        if attention > 0 {
            row = row.child(status_badge(format!("需关注 {attention}"), || {
                Tone::Warning
            }));
        }
        if disabled > 0 {
            row = row.child(status_badge(format!("已停用 {disabled}"), || {
                Tone::Muted
            }));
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
    };
    state.refresh();
    let filters =
        dynamic(move || {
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
            chip_group().children(std::iter::once(("", "全部")).chain(KINDS).map(
                |(kind, title)| {
                    let label = if loaded {
                        format!("{title} {}", count(kind))
                    } else {
                        title.to_string()
                    };
                    filter_chip(
                        label,
                        move || state.filter.get() == kind,
                        move || state.filter.set(kind),
                    )
                },
            ))
        });
    let actions = action_group()
        .child(
            icon_button(
                Icon::Refresh,
                "刷新连接".into(),
                || false,
                move || state.busy.get(),
                move || state.refresh(),
            )
            .disabled(move || state.busy.get())
            .tooltip(text_tooltip("刷新连接")),
        )
        .child(button_primary_state(
            "添加连接",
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
        .child(muted_text(
            "每个账号单独记录验证状态、额度与到期日；凭据仅在本机加密保存，不会回显。",
        ))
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
            || loading_state("正在读取连接…"),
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
                Dialog::Remove(id) => confirm_remove(state, find(id)?).into_element(),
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
    let mut panel = table_panel();
    let mut rows = data
        .items
        .iter()
        .filter(|a| filter.is_empty() || a.kind == filter)
        .peekable();
    if rows.peek().is_none() {
        if !filter.is_empty() {
            return panel.child(empty_state(
                "该类型暂无连接",
                Some("切换其他服务类型，或查看全部连接。".into()),
                Some(
                    button_secondary("查看全部连接".to_string(), move || {
                        state.filter.set("")
                    })
                    .into_element(),
                ),
            ));
        }
        let action = data.can_manage.then(|| {
            button_primary_state(
                "添加连接",
                move || state.busy.get(),
                move || state.open(Dialog::Edit(None)),
            )
            .into_element()
        });
        let desc = if data.can_manage {
            "点击“添加连接”，为每个账号单独记录状态、额度和到期日。"
        } else {
            "当前账号只有查看权限，请联系管理员开启连接管理权限。"
        };
        return panel.child(empty_state("暂无连接", Some(desc.into()), action));
    }
    if wide {
        panel = panel.child(
            table_head()
                .child(column().child(th("服务与账号")))
                .child(column().child(th("验证状态")))
                .child(column().child(th("额度与到期日")))
                .child(
                    view()
                        .w(px(224.0))
                        .flex_none()
                        .items_end()
                        .child(th("操作")),
                ),
        );
    }
    panel.children(rows.map(|a| account_row(state, a, data.can_manage, wide)))
}

fn health_badge(health: &str) -> (&'static str, Tone) {
    match health {
        "ok" => ("正常", Tone::Success),
        "warning" => ("警告", Tone::Warning),
        "critical" => ("严重", Tone::Danger),
        _ => ("未知", Tone::Muted),
    }
}

fn check_status_label(status: &str) -> &'static str {
    match status {
        "verified" => "令牌有效",
        "limited" => "有效·区域受限",
        "invalid" => "令牌失效",
        "error" => "验证失败",
        "manual" => "手动记录",
        _ => "未验证",
    }
}

fn check_status_tone(status: &str) -> Tone {
    match status {
        "verified" => Tone::Success,
        "limited" => Tone::Warning,
        "invalid" | "error" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn history_panel(state: State) -> View {
    let body = dynamic(move || {
        if !state.checks_error.with(String::is_empty) {
            return Some(error_state(move || state.checks_error.get()).into_element());
        }
        match state.checks.get() {
            None => Some(loading_state("正在读取检查记录…").into_element()),
            Some(data) => {
                let mut body = view().w_full().min_w(px(0.0)).flex_col().gap(px(6.0));
                if data.history.is_empty() {
                    body = body.child(empty_state(
                        "暂无健康记录",
                        Some("点击连接上的「测试」或查看记录后，会保留最近 20 条验证结果。".into()),
                        None,
                    ));
                }
                body = body.children(data.history.iter().map(check_history_row));
                if !data.items.is_empty() {
                    body = body
                        .child(td("当前令牌验证（最近 20 条）"))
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
            text("健康与到期历史（最近 20 条，含轮换前状态）")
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

fn account_row(state: State, a: &Account, manage: bool, wide: bool) -> View {
    let id = a.id;
    let kind = KINDS
        .iter()
        .find(|(k, _)| *k == a.kind)
        .map_or("服务", |(_, label)| *label);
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
                .child(status_badge(kind, || Tone::Info)),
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
            text(format!("范围：{}", a.resource_scope))
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground)
                .tooltip(text(a.resource_scope.clone())),
        );
    }
    let (label, tone) = match a.status.as_str() {
        _ if !a.enabled => ("已停用", Tone::Danger),
        "manual" => ("手动记录 · 未验证", Tone::Muted),
        "verified" => ("令牌有效", Tone::Success),
        "limited" => ("有效 · 区域读取受限", Tone::Warning),
        "invalid" => ("令牌失效或被拒绝", Tone::Danger),
        "error" => ("验证失败，请重试", Tone::Danger),
        _ => ("未验证", Tone::Muted),
    };
    let mut status = column().child(status_badge(label, move || tone));
    if a.enabled {
        let (label, tone) = health_badge(&a.health);
        status = status.child(status_badge(format!("当前健康：{label}"), move || {
            tone
        }));
    }
    if let Some(ts) = a.token_expires_at {
        let tone = match a.token_days_left {
            Some(n) if n < 0 => Tone::Danger,
            Some(0..=7) => Tone::Warning,
            _ => Tone::Muted,
        };
        status = status.child(status_badge(
            format!("令牌到期 {}", stamp(ts)),
            move || tone,
        ));
    }
    if let Some(total) = a.zone_count {
        let zones = a.active_zones.map_or_else(
            || format!("可见区域 {total} 个"),
            |active| format!("活跃区域 {active} / {total}"),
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
        status = status.child(status_badge(format!("最近检查：{label}"), move || {
            tone
        }));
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
                    "测试中"
                } else {
                    "测试"
                }
            },
            move || !enabled || !manage || state.busy.get(),
            move || state.test(id),
        ));
    }
    actions = actions.child(button_secondary_state(
        move || {
            if state.expanded.get() == Some(id) {
                "收起记录"
            } else {
                "查看记录"
            }
        },
        move || false,
        move || state.toggle_checks(id),
    ));
    let disabled = move || !manage || state.busy.get();
    if manage {
        if matches!(a.kind.as_str(), "cloudflare" | "llm") {
            actions = actions.child(button_secondary_state(
                "轮换令牌",
                disabled,
                move || state.open(Dialog::Rotate(id)),
            ));
        }
        if a.kind == "muse" && a.enabled {
            actions = actions.child(button_secondary_state(
                "Muse Code 用量",
                disabled,
                move || state.open(Dialog::Muse(id)),
            ));
        }
        actions = actions.child(button_secondary_state(
            "导入额度",
            disabled,
            move || state.open(Dialog::Import(id)),
        ));
    }
    let edit = format!("编辑 {}", a.name);
    let delete = format!("删除 {}", a.name);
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
                state.open(Dialog::Remove(id))
            })
            .disabled(disabled)
            .tooltip(text_tooltip(delete)),
        );
    let row = if wide {
        table_row()
            .child(identity)
            .child(status)
            .child(quota)
            .child(actions.w(px(224.0)).flex_none())
    } else {
        table_row().child(
            column()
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
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .child(row)
        .child(dynamic(move || {
            (state.expanded.get() == Some(id)).then(|| history_panel(state).into_element())
        }))
}

fn quota_suffix(a: &Account) -> Option<String> {
    if let Some(date) = a.quota_reset_on.as_deref().filter(|s| !s.is_empty()) {
        return Some(format!("重置 {date}"));
    }
    match a.quota_period.as_str() {
        "day" => Some("每日重置".into()),
        "month" => Some("每月重置".into()),
        "one_time" => Some("一次性".into()),
        _ => None,
    }
}

fn quota_column(a: &Account) -> View {
    let unit = &a.quota_unit;
    let suffix = quota_suffix(a);
    let (quota, tone) = match (a.quota_used, a.quota_limit) {
        (Some(u), Some(l)) if u >= l => (format!("已用尽 · {u} / {l} {unit}"), Tone::Danger),
        (Some(u), Some(l)) if i128::from(u) * 10 >= i128::from(l) * 9 => {
            (format!("剩余 {} {unit}", l - u), Tone::Warning)
        }
        (Some(u), Some(l)) => (format!("已用 {u} / {l} {unit}"), Tone::Info),
        (Some(u), None) => (format!("已用 {u} {unit}"), Tone::Muted),
        (None, Some(l)) => (format!("上限 {l} {unit}"), Tone::Muted),
        _ => ("未记录额度".to_string(), Tone::Muted),
    };
    let mut col = column().child(status_badge(quota, move || tone));
    if let Some(ts) = a.imported_at {
        col = col.child(crate::hub_ui::muted_text(format!(
            "手动导入 · {}",
            stamp(ts)
        )));
    } else if a.quota_used.is_some() || a.quota_limit.is_some() {
        col = col.child(td_muted("手动记录"));
    }
    if let Some(usage) = &a.muse_allowance {
        let source = if a.muse_source.as_deref() == Some("file") {
            "文件同步"
        } else {
            "手动导入"
        };
        col =
            col.child(td_muted(format!("Muse Code · {source}")))
                .child(crate::hub_ui::muted_text(format!(
                    "采集 {}",
                    stamp(usage.as_of_ms / 1000)
                )));
        for (name, period, active) in [
            ("5 小时", &usage.window, a.muse_window_active),
            ("本周", &usage.weekly, a.muse_weekly_active),
        ] {
            if active {
                col = col.child(td_muted(format!("{name}已用 {}%", period.used_percent)));
            } else {
                col = col.child(status_badge(format!("{name}快照已过期"), || {
                    Tone::Danger
                }));
            }
            col = col.child(crate::hub_ui::muted_text(format!(
                "重置 {}",
                stamp(period.resets_at_ms / 1000)
            )));
        }
    }
    if let Some(r) = &a.api_rate {
        col = col
            .child(crate::hub_ui::muted_text(format!(
                "Cloudflare API 窗口（{} 秒）· 快照剩余 {}/{} 次",
                r.window, r.remaining, r.limit
            )))
            .child(crate::hub_ui::muted_text(format!(
                "窗口重置 {} · 非套餐额度",
                stamp(r.resets_at)
            )));
    }
    if let Some(s) = suffix {
        col = col.child(td_muted(s));
    }
    match (&a.expires_on, a.days_left) {
        (Some(date), Some(d)) if d < 0 => col
            .child(status_badge(format!("已过期 · {date}"), || {
                Tone::Danger
            })),
        (Some(_), Some(0)) => col.child(status_badge("即将到期 · 今天", || Tone::Warning)),
        (Some(_), Some(d)) if d <= 7 => col
            .child(status_badge(format!("即将到期 · {d} 天后"), || {
                Tone::Warning
            })),
        (Some(date), _) => col.child(td_muted(format!("{date} 到期"))),
        _ => col.child(td_muted("未设置到期日")),
    }
}

fn account_header(item: &Account) -> View {
    let id = item.id;
    let kind = KINDS
        .iter()
        .find(|(k, _)| *k == item.kind)
        .map_or("服务", |(_, label)| *label);
    let (state_label, state_tone) = if item.enabled {
        health_badge(&item.health)
    } else {
        ("已停用", Tone::Muted)
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(td(format!("{} · #{id}", item.name)))
        .child(status_badge(kind, || Tone::Info))
        .child(status_badge(state_label, move || state_tone))
}

fn mail_table(accounts: &[Mailbox], wide: bool) -> View {
    let mut panel = table_panel();
    if accounts.is_empty() {
        panel = panel.child(empty_state(
            "暂未关联邮箱",
            Some("在邮局添加账号后，邮箱会自动显示在这里。".into()),
            None,
        ));
    }
    panel = panel.children(accounts.iter().map(|m| {
        let (label, tone) = match m.status.as_str() {
            "disabled" => ("已停用", Tone::Danger),
            "synced" => ("同步成功", Tone::Success),
            "error" => ("同步失败", Tone::Danger),
            _ => ("等待同步", Tone::Muted),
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
            status = status.child(td_muted(format!("最近同步 {}", stamp(ts))));
        }
        if wide {
            table_row().child(identity).child(status)
        } else {
            table_row().child(column().child(identity).child(status))
        }
    }));
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            status_badge(format!("邮局账号 {}", accounts.len()), || Tone::Info),
            button_secondary("管理邮箱".into(), || crate::navigate("mail/accounts")),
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
    enabled: Signal<String>,
    model: Signal<String>,
    token: Signal<String>,
    used: Signal<String>,
    limit: Signal<String>,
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
            enabled: signal(
                if item.is_some_and(|a| !a.enabled) {
                    "off"
                } else {
                    "on"
                }
                .into(),
            ),
            model: signal(item.map(|a| a.model.clone()).unwrap_or_default()),
            token: signal(String::new()),
            used: signal(
                item.and_then(|a| a.quota_used)
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
            ),
            limit: signal(
                item.and_then(|a| a.quota_limit)
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
            ),
            unit: signal(item.map_or("次", |a| &a.quota_unit).to_owned()),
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
        let number = |field: Signal<String>| {
            let raw = field.get_untracked();
            if raw.trim().is_empty() {
                Ok(None)
            } else {
                raw.trim()
                    .parse::<i64>()
                    .map(Some)
                    .map_err(|_| "额度请输入整数".to_string())
            }
        };
        let expires = self.expires.get_untracked();
        let expires = expires.trim();
        let reset = self.reset.get_untracked();
        let reset = reset.trim();
        Ok(json!({
            "revision":self.revision,
            "name":self.name.get_untracked(), "account":self.account.get_untracked(),
            "enabled":self.enabled.get_untracked() == "on", "kind":self.kind.get_untracked(),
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
    let body = view().w_full().flex_col().gap(px(SECTION_GAP))
        .child(dialog_error(state))
        .child(form_grid()
            .child(form_cell(choice_field("服务类型".into(), form.kind,
                KINDS.into_iter().map(|(k,v)| SelectItem::new(k,v)).collect(),
                move || busy() || editing, move |_| {
                    form.token.set(String::new()); form.model.set(String::new()); state.error.set(String::new());
                })))
            .child(form_cell(choice_field("使用状态".into(), form.enabled,
                vec![SelectItem::new("on","启用"), SelectItem::new("off","停用")], busy, |_| {}))))
        .child(form_grid()
            .child(form_cell(field("连接名称", "例如，个人站点", form.name)))
            .child(form_cell(field("账号标识（可选）", "公开 ID 或别名，勿填密钥", form.account))))
        .child(dynamic(move || {
            let kind = form.kind.get();
            let mut group = view().w_full().flex_col().gap(px(SECTION_GAP));
            let hint = match kind.as_str() {
                "cloudflare" => "仅支持 Cloudflare 用户 API 令牌。测试时读取可用的令牌到期时间与 API 限流窗口。区域统计需 Zone Read 权限，不代表套餐额度。",
                "llm" => {
                    group = group.child(field("模型 ID", "服务商提供的模型名称", form.model));
                    "令牌仅用于服务器配置的模型服务。保存时不调用模型，调用前需在 Bot 中批准。"
                }
                _ => return Some(inline_alert("仅手动记录或离线导入用量，不在线验证。请勿填写凭据。", || Tone::Info).into_element()),
            };
            if editing {return Some(group.child(td_muted("更换凭据请使用列表中的“轮换令牌”。")).into_element());}
            Some(group.child(field_group("API 令牌".into(),
                password_field("输入 API 令牌".into(), form.token, move |v| form.token.set(v))
                    .on_submit(move |_: &str| save()), Some(hint.into()))).into_element())
        }))
        .child(td_muted("额度与到期日留空表示未知。启用时到期前 7 天、到期及已用达 90% 或用尽会提醒；周期仅作记录，不自动清零。"))
        .child(form_grid()
            .child(form_cell(field("已用额度", "非负整数", form.used)))
            .child(form_cell(field("额度上限", "正整数", form.limit))))
        .child(form_grid()
            .child(form_cell(choice_field("单位".into(), form.unit,
                UNITS.into_iter().map(|u| SelectItem::new(u,u)).collect(), busy, |_| {})))
            .child(form_cell(choice_field("额度周期".into(), form.period,
                period_choices(), busy, |_| {}))))
        .child(form_grid()
            .child(form_cell(field("下次额度重置日（可选）", "YYYY-MM-DD", form.reset)))
            .child(form_cell(field("到期日（UTC）", "YYYY-MM-DD", form.expires))))
        .child(form_grid()
            .child(form_cell(field("资源范围（可选）", "如：允许的域名/项目备注", form.scope))));
    let title = if editing {
        "编辑连接"
    } else {
        "添加连接"
    };
    modal_frame(
        ModalFrame::new(title, 580.0, Rc::new(move || state.close()), body)
            .subtitle("保存后加密存储凭据；令牌不会回显，保存时不会主动联网验证。")
            .footer(dialog_actions(state).child(button_primary_state(
                move || {
                    if busy() {
                        "保存中…".to_string()
                    } else {
                        "保存连接".to_string()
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
        "取消",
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
            state.error.set("请输入新令牌".into());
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
        "替换后需重新测试，原令牌的验证与限流快照将清除。"
    } else {
        "绑定此连接的 Bot 后续将使用新令牌。本操作不调用模型。"
    };
    let body=view().w_full().min_w(px(0.0)).flex_col().gap(px(SECTION_GAP))
        .child(account_header(item))
        .child(dialog_error(state))
        .child(inline_alert("请先在服务商创建新令牌。这里只替换本地加密凭据，不会撤销远端旧令牌，也不会修改手动到期日。",||Tone::Warning))
        .child(field_group("新 API 令牌".into(),password_field("仅写入，不回显".into(),token,move |v|token.set(v)),Some(note.into())));
    modal_frame(
        ModalFrame::new("轮换令牌", 460.0, Rc::new(move || state.close()), body)
            .subtitle("替换后需重新测试；原令牌的验证与限流快照将清除。")
            .footer(dialog_actions(state).child(dynamic(move || {
                if !state.busy.get() && token.with(String::is_empty) {
                    button_secondary_state("确认替换", || true, || {}).into_element()
                } else {
                    danger_confirmation("确认替换", move || state.busy.get(), save).into_element()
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
        return Err("JSON 最多 128 KiB".into());
    }
    let data: Value = serde_json::from_str(document).map_err(|_| "请输入有效的 JSON")?;
    let number = |path: &str| -> Result<i64, String> {
        if !path.starts_with('/')
            || path.len() > 256
            || path
                .split('~')
                .skip(1)
                .any(|part| !part.starts_with(['0', '1']))
        {
            return Err("字段路径应为以 / 开头的 JSON Pointer，最多 256 字节".into());
        }
        data.pointer(path)
            .and_then(Value::as_i64)
            .filter(|n| (0..=9_007_199_254_740_991).contains(n))
            .ok_or_else(|| "字段不存在或不是有效的非负整数，请核对路径".to_string())
    };
    if !percent && used == limit {
        return Err("已用量和上限不能选择同一字段".into());
    }
    let used = number(used)?;
    let limit = if percent { 100 } else { number(limit)? };
    if limit == 0 {
        return Err("额度上限须为正整数".into());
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
        return Err("用量文件超过 128 KiB".into());
    }
    let export: Export =
        serde_json::from_str(raw).map_err(|_| "请粘贴 muse usage --json 的输出")?;
    if export.schema_version != 1 {
        return Err("仅支持用量格式 v1".into());
    }
    let usage = export.allowance.ok_or("未返回订阅额度，不会记为零用量")?;
    if !(1_000_000_000_000..=9_999_999_999_999).contains(&usage.as_of_ms)
        || [&usage.window, &usage.weekly].into_iter().any(|p| {
            !(0.0..=100.0).contains(&p.used_percent)
                || p.resets_at_ms <= usage.as_of_ms
                || p.resets_at_ms > usage.as_of_ms + 8 * 86_400_000
        })
    {
        return Err("请核对百分比和毫秒重置时间".into());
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
    let body=view().w_full().min_w(px(0.0)).flex_col().gap(px(SECTION_GAP))
        .child(account_header(item))
        .child(dialog_error(state))
        .child(inline_alert("CLI 不返回账号标识，请核对目标。这里只导入 Muse Code 的两段用量和时间，不覆盖个人助手额度。",||Tone::Info))
        .child(crate::hub_ui::muted_text(format!("定时同步：让各账号将 CLI 用量导出至 ZAOOK_MUSE_USAGE_DIR 下的 {}（面板每 5 分钟读取）。",item.muse_filename.as_deref().unwrap_or_default())))
        .child(field_group("muse usage --json".into(),text_field("粘贴 CLI 输出，请勿输入登录凭据".into(),raw,move|text|raw.set(text)).multiline(true).h(px(104.0)),None))
        .child(dynamic(move||raw.with(|text|muse_export(text).ok().map(|v|column()
            .child(td_muted(format!("采集于 {}",stamp(v.as_of_ms/1000))))
            .child(td(format!("5 小时已用 {}% · 重置 {}",v.window.used_percent,stamp(v.window.resets_at_ms/1000))))
            .child(td(format!("本周已用 {}% · 重置 {}",v.weekly.used_percent,stamp(v.weekly.resets_at_ms/1000))))))));
    modal_frame(
        ModalFrame::new(
            "导入 Muse Code 用量",
            540.0,
            Rc::new(move || state.close()),
            body,
        )
        .subtitle("仅导入 CLI 返回的两段用量快照，不覆盖个人助手额度。")
        .footer(dialog_actions(state).child(button_primary_state(
            working_label("确认导入", move || state.busy.get()),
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
    let body=view().w_full().min_w(px(0.0)).flex_col().gap(px(SECTION_GAP))
        .child(account_header(item))
        .child(dialog_error(state))
        .child(inline_alert("手动导入会覆盖此连接的额度和周期，不联网、不验证账号。仅发送映射后的数值、单位、周期与重置日。",||Tone::Info))
        .child(field_group("供应商导出的用量 JSON（请勿粘贴密钥）".into(),
            text_field(r#"{"used":90,"limit":100}"#.into(),document,move |v|document.set(v)).multiline(true).h(px(90.0)),
            Some("使用 JSON Pointer 指定整数字段，例如 /data/used。单位为 % 时上限固定为 100。".into())))
        .child(form_grid().child(form_cell(field("已用量路径","/used",used_path)))
            .child(when(move || unit.get()!="%",move || form_cell(field("额度上限路径","/limit",limit_path)))))
        .child(form_grid()
            .child(form_cell(choice_field("单位".into(),unit,UNITS.into_iter().map(|u|SelectItem::new(u,u)).collect(),busy,|_|{})))
            .child(form_cell(choice_field("额度周期".into(),period,period_choices(),busy,|_|{}))))
        .child(field("下次重置日（可选）","YYYY-MM-DD",reset));
    modal_frame(
        ModalFrame::new("离线导入额度", 560.0, Rc::new(move || state.close()), body)
            .subtitle("从供应商导出的 JSON 映射额度字段；仅发送数值、单位、周期与重置日。")
            .footer(dialog_actions(state).child(button_primary_state(
                working_label("确认导入", busy),
                busy,
                save,
            ))),
    )
}

fn period_choices() -> Vec<SelectItem> {
    vec![
        SelectItem::new("none", "无"),
        SelectItem::new("day", "每日"),
        SelectItem::new("month", "每月"),
        SelectItem::new("one_time", "一次性"),
    ]
}

fn confirm_remove(state: State, item: &Account) -> impl IntoElement {
    let id = item.id;
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(account_header(item))
        .child(dialog_error(state))
        .child(inline_alert(
            "将永久删除本地记录和保存的凭据。此操作不会删除远端账号或撤销令牌。",
            || Tone::Danger,
        ));
    modal_frame(
        ModalFrame::new("删除连接", 420.0, Rc::new(move || state.close()), body)
            .subtitle("删除后无法恢复，请确认连接名称与类型。")
            .footer(dialog_actions(state).child(danger_confirmation(
                "删除连接",
                move || state.busy.get(),
                move || state.remove(id),
            ))),
    )
}

#[cfg(test)]
mod tests {
    use super::{mapped_usage, muse_export};

    #[test]
    fn muse_periods_are_independent_and_private_metadata_stays_local() {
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
    }

    #[test]
    fn maps_only_explicit_integer_quota_fields() {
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
    }
}
