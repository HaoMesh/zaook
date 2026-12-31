use std::rc::Rc;

use nsh_base::{SelectItem, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api_delete_ok_authed, api_get_authed, api_post_ok_authed, api_put_authed,
    hub_ui::stamp,
    icons::Icon,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
        button_secondary_state, choice_field, field_group, filter_chip, icon_button,
        icon_button_danger, inline_alert, modal_frame, password_field, status_badge, text_field,
    },
    ui_layout::{
        PAGE_GAP, SECTION_GAP, action_group, chip_group, empty_state, error_state, form_cell,
        form_grid, loading_state, page_shell, table_head, table_panel, table_row, td, td_muted, th,
        toolbar,
    },
};

const API: &str = "/api/v1/connections";
const KINDS: [(&str, &str); 4] = [
    ("cloudflare", "Cloudflare"),
    ("muse", "Muse"),
    ("bot", "其他 Bot"),
    ("llm", "模型服务"),
];
const UNITS: [&str; 7] = ["次", "积分", "Token", "MB", "GB", "分钟", "个"];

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
    latest_check: Option<LatestCheck>,
}

#[derive(Deserialize, PartialEq)]
struct LatestCheck {
    status: String,
    health: String,
    detail: String,
    checked_at: i64,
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
}

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Edit(Option<i64>),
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
    dialog: Signal<Option<Dialog>>,
    expanded: Signal<Option<i64>>,
    checks: Signal<Option<Rc<Vec<CheckRow>>>>,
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
        self.dialog.set(Some(dialog));
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.dialog.set(None);
            self.error.set(String::new());
        }
    }

    fn complete(self, result: Result<(), String>) {
        self.busy.set(false);
        self.checking.set(None);
        match result {
            Err(message) => self.error.set(message),
            Ok(()) => {
                self.close();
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
        self.checking.set(Some(id));
        crate::spawn_root(self.owner, async move {
            let result = api_post_ok_authed(&format!("{API}/{id}/test"), &json!({})).await;
            self.complete(result);
            if self.expanded.get_untracked() == Some(id) {
                self.load_checks(id);
            }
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
                        self.checks.set(Some(Rc::new(data.items)));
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
        crate::spawn_root(self.owner, async move {
            let result = api_delete_ok_authed(&format!("{API}/{id}")).await;
            if result.is_ok() && self.expanded.get_untracked() == Some(id) {
                self.expanded.set(None);
                self.checks_request.update(|r| *r = r.wrapping_add(1));
                self.checks.set(None);
                self.checks_error.set(String::new());
            }
            self.complete(result);
        });
    }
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
        dialog: signal(None),
        expanded: signal(None),
        checks: signal(None),
        checks_error: signal(String::new()),
        data_request: signal(0),
        checks_request: signal(0),
    };
    state.refresh();
    let filters = chip_group().children(std::iter::once(("", "全部")).chain(KINDS).map(
        move |(kind, title)| {
            filter_chip(
                title.into(),
                move || state.filter.get() == kind,
                move || state.filter.set(kind),
            )
        },
    ));
    let actions = action_group()
        .child(icon_button(
            Icon::Refresh,
            "刷新连接".into(),
            || false,
            move || state.busy.get(),
            move || state.refresh(),
        ))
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
        .child(toolbar(filters, actions))
        .child(when(
            move || state.dialog.get().is_none() && !state.error.with(String::is_empty),
            move || error_state(move || state.error.get()),
        ))
        .child(dynamic(move || {
            let Some(data) = state.data.get() else {
                return state
                    .busy
                    .get()
                    .then(|| loading_state("正在读取连接…").into_element());
            };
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
        let desc = if data.can_manage {
            "点击“添加连接”，为每个账号单独记录状态、额度和到期日。"
        } else {
            "当前账号只有查看权限。"
        };
        return panel.child(empty_state("暂无连接", Some(desc.into()), None));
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

fn history_panel(state: State) -> View {
    let body = dynamic(move || {
        if !state.checks_error.with(String::is_empty) {
            return Some(error_state(move || state.checks_error.get()).into_element());
        }
        match state.checks.get() {
            None => Some(loading_state("正在读取检查记录…").into_element()),
            Some(items) if items.is_empty() => Some(
                view()
                    .w_full()
                    .child(td_muted("暂无检查记录，点击“测试”后生成。"))
                    .into_element(),
            ),
            Some(items) => Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(6.0))
                    .children(items.iter().map(check_history_row))
                    .into_element(),
            ),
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
            text("检查记录（最近 20 条）")
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        .child(body)
}

fn check_history_row(check: &CheckRow) -> View {
    let (health, tone) = health_badge(&check.health);
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(status_badge(health, move || tone))
        .child(td_muted(check_status_label(&check.status)))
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
    let mut detail = format!("{kind} · #{id}");
    if !a.account.is_empty() {
        detail.push_str(" · ");
        detail.push_str(&a.account);
    }
    let mut identity = column().child(td(a.name.clone())).child(td_muted(detail));
    if !a.resource_scope.is_empty() {
        identity = identity.child(td_muted(format!("范围：{}", a.resource_scope)));
    }
    let (label, tone) = match a.status.as_str() {
        _ if !a.enabled => ("已停用", Tone::Muted),
        "manual" => ("手动记录 · 未验证", Tone::Muted),
        "verified" => ("令牌有效", Tone::Success),
        "limited" => ("有效 · 区域读取受限", Tone::Warning),
        "invalid" => ("令牌失效或被拒绝", Tone::Danger),
        "error" => ("验证失败，请重试", Tone::Warning),
        _ => ("未验证", Tone::Muted),
    };
    let mut status = column().child(status_badge(label, move || tone));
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
        status = status.child(td_muted(a.model.clone()));
    }
    if let Some(check) = &a.latest_check {
        let (label, tone) = health_badge(&check.health);
        status = status.child(status_badge(format!("最近检查：{label}"), move || {
            tone
        }));
        if !check.detail.is_empty() {
            status = status.child(td_muted(check.detail.clone()));
        }
        status = status.child(td_muted(format!(
            "{} · {}",
            check_status_label(&check.status),
            stamp(check.checked_at)
        )));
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
    actions = actions
        .child(icon_button(
            Icon::Pencil,
            format!("编辑 {}", a.name),
            || false,
            disabled,
            move || state.open(Dialog::Edit(Some(id))),
        ))
        .child(icon_button_danger(
            Icon::Trash2,
            format!("删除 {}", a.name),
            disabled,
            move || state.open(Dialog::Remove(id)),
        ));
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
        (Some(u), Some(l)) if u * 10 >= l * 9 => (format!("剩余 {} {unit}", l - u), Tone::Warning),
        (Some(u), Some(l)) => (format!("已用 {u} / {l} {unit}"), Tone::Info),
        (Some(u), None) => (format!("已用 {u} {unit}"), Tone::Muted),
        (None, Some(l)) => (format!("上限 {l} {unit}"), Tone::Muted),
        _ => ("未记录额度".to_string(), Tone::Muted),
    };
    let mut col = column().child(status_badge(quota, move || tone));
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
            "disabled" => ("已停用", Tone::Muted),
            "synced" => ("同步成功", Tone::Success),
            "error" => ("同步失败", Tone::Danger),
            _ => ("等待同步", Tone::Muted),
        };
        let identity = column()
            .child(td(format!("{} · {}", m.name, m.provider)))
            .child(td_muted(m.email.clone()));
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
            td(format!("邮局账号 · {}", accounts.len())),
            button_secondary("管理邮箱".into(), || crate::navigate("mail/accounts")),
        ))
        .child(panel)
}

#[derive(Clone, Copy)]
struct Form {
    id: Option<i64>,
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
            state.complete(result);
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
            .child(form_cell(field("账号标识（可选）", "账号 ID 或别名，勿填密码", form.account))))
        .child(dynamic(move || {
            let kind = form.kind.get();
            let mut group = view().w_full().flex_col().gap(px(SECTION_GAP));
            let hint = match kind.as_str() {
                "cloudflare" => "仅支持 Cloudflare 用户 API 令牌。保存后点击测试，按令牌可见范围统计区域，需 Zone Read 权限。",
                "llm" => {
                    group = group.child(field("模型 ID", "服务商提供的模型名称", form.model));
                    "令牌仅用于服务器配置的模型服务。保存时不调用模型，调用前需在 Bot 中批准。"
                }
                _ => return Some(inline_alert("此类账号仅手动记录，无法在线验证。请勿填写凭据。", || Tone::Info).into_element()),
            };
            let placeholder = if editing { "留空保留已保存的令牌" } else { "输入 API 令牌" };
            Some(group.child(field_group(if editing { "更换令牌" } else { "API 令牌" }.into(),
                password_field(placeholder.into(), form.token, move |v| form.token.set(v))
                    .on_submit(move |_: &str| save()), Some(hint.into()))).into_element())
        }))
        .child(td_muted("手动记录额度、周期与到期日，留空表示未知。"))
        .child(form_grid()
            .child(form_cell(field("已用额度", "非负整数", form.used)))
            .child(form_cell(field("额度上限", "正整数", form.limit))))
        .child(form_grid()
            .child(form_cell(choice_field("单位".into(), form.unit,
                UNITS.into_iter().map(|u| SelectItem::new(u,u)).collect(), busy, |_| {})))
            .child(form_cell(choice_field("额度周期".into(), form.period,
                vec![
                    SelectItem::new("none", "无"),
                    SelectItem::new("day", "每日"),
                    SelectItem::new("month", "每月"),
                    SelectItem::new("one_time", "一次性"),
                ], busy, |_| {}))))
        .child(form_grid()
            .child(form_cell(field("下次额度重置日（可选）", "YYYY-MM-DD", form.reset)))
            .child(form_cell(field("到期日（UTC）", "YYYY-MM-DD", form.expires))))
        .child(form_grid()
            .child(form_cell(field("资源范围（可选）", "如：允许的域名/项目备注", form.scope))))
        .child(dialog_error(state));
    let title = if editing {
        "编辑连接"
    } else {
        "添加连接"
    };
    modal_frame(
        ModalFrame::new(title, 580.0, Rc::new(move || state.close()), body)
            .footer(dialog_actions(state).child(button_primary_state("保存连接", busy, save))),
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

fn confirm_remove(state: State, item: &Account) -> impl IntoElement {
    let id = item.id;
    let body = view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(td(format!("{} · #{id}", item.name)))
        .child(inline_alert(
            "将永久删除本地记录和保存的凭据。此操作不会删除远端账号或撤销令牌。",
            || Tone::Warning,
        ))
        .child(dialog_error(state));
    modal_frame(
        ModalFrame::new("删除连接", 420.0, Rc::new(move || state.close()), body).footer(
            dialog_actions(state).child(button_danger_outline(
                "删除连接",
                move || state.busy.get(),
                move || state.remove(id),
            )),
        ),
    )
}
