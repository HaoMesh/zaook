//! 数据库统一管理页：按引擎分组与筛选、远程接入状态、实例与库增删改查。
//! 密码只在编辑器中输入；没有后端接口的宝塔扩展能力明确标注不可用。

use std::collections::BTreeMap;
use std::rc::Rc;

use nsh_base::{
    SelectItem, alert_dialog, number_input, table, table_body, table_cell, table_head,
    table_header, theme, toggle, toggle_group,
};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::icons::Icon;
use crate::ui::{
    ModalFrame, Tone, button_primary_state, button_secondary_state, card, choice_field,
    field_group, icon_button_danger, inline_alert, modal_frame, password_field, status_badge,
    text_field,
};
use crate::ui_layout::{
    ModuleTab, SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid,
    loading_state, module_tabs, page_shell, table_panel, td, td_muted, th, toolbar,
};

use crate::website_ui::feedback::{copyable, data_row, head_row, tip, with_tip};

const API: &str = "/api/v1/databases";

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Driver {
    #[default]
    Sqlite,
    MySql,
    PostgreSql,
}

impl Driver {
    fn label(self) -> String {
        match self {
            Self::Sqlite => nsh_core::t!("database.sqlite"),
            Self::MySql => nsh_core::t!("database.mysql"),
            Self::PostgreSql => nsh_core::t!("database.postgresql"),
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::MySql => "mysql",
            Self::PostgreSql => "postgresql",
        }
    }

    fn from_kind(value: &str) -> Self {
        match value {
            "mysql" => Self::MySql,
            "postgresql" => Self::PostgreSql,
            _ => Self::Sqlite,
        }
    }

    fn port(self) -> u16 {
        match self {
            Self::Sqlite => 0,
            Self::MySql => 3306,
            Self::PostgreSql => 5432,
        }
    }
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Instance {
    id: i64,
    name: String,
    driver: Driver,
    host: String,
    port: u16,
    username: String,
    has_password: bool,
    database_path: String,
}

impl Instance {
    fn address(&self) -> String {
        if self.driver == Driver::Sqlite {
            self.database_path.clone()
        } else if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

#[derive(Clone, Default, Deserialize, PartialEq)]
struct DriverStatus {
    available: bool,
    version: String,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
struct Drivers {
    mysql: DriverStatus,
    postgresql: DriverStatus,
    sqlite: DriverStatus,
}

#[derive(Deserialize)]
struct InstanceList {
    drivers: Drivers,
    items: Vec<Instance>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Entry {
    name: String,
}

#[derive(Deserialize)]
struct EntryList {
    items: Vec<Entry>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
struct TestResult {
    ok: bool,
    latency_ms: u64,
    message: String,
}

type Message = Signal<Option<SharedString>>;

fn valid_name(name: &str, extra: &[u8]) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || extra.contains(&b))
}

fn read_only() -> bool {
    crate::auth_signals()
        .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
}

/// 宝塔数据库页展示的引擎分组；仅前 3 种有真实后端接口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // 预留引擎筛选，当前仅有前三类的后端接口入口
enum EngineFilter {
    All,
    MySql,
    PostgreSql,
    Sqlite,
    SqlServer,
    MongoDb,
    Redis,
}

impl EngineFilter {
    fn accepts(self, driver: Driver) -> bool {
        match self {
            Self::All => true,
            Self::MySql => driver == Driver::MySql,
            Self::PostgreSql => driver == Driver::PostgreSql,
            Self::Sqlite => driver == Driver::Sqlite,
            Self::SqlServer | Self::MongoDb | Self::Redis => false,
        }
    }

    #[allow(dead_code)]
    fn title_key(self) -> &'static str {
        match self {
            Self::All => "database.scope_all",
            Self::MySql => "database.mysql",
            Self::PostgreSql => "database.postgresql",
            Self::Sqlite => "database.sqlite",
            Self::SqlServer => "database.sqlserver",
            Self::MongoDb => "database.mongodb",
            Self::Redis => "database.redis",
        }
    }

    fn is_supported(self) -> bool {
        matches!(
            self,
            Self::All | Self::MySql | Self::PostgreSql | Self::Sqlite
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeFilter {
    All,
    Local,
    Remote,
}

impl ScopeFilter {
    fn accepts(self, item: &Instance) -> bool {
        match self {
            Self::All => true,
            Self::Local => !is_remote(item),
            Self::Remote => is_remote(item),
        }
    }

    #[allow(dead_code)]
    fn title_key(self) -> &'static str {
        match self {
            Self::All => "database.scope_all",
            Self::Local => "database.scope_local",
            Self::Remote => "database.scope_remote",
        }
    }
}

/// SQLite 或环回地址的 MySQL/PgSQL 视作本机实例；其他主机为远程接入。
fn is_remote(item: &Instance) -> bool {
    if item.driver == Driver::Sqlite {
        return false;
    }
    let host = item.host.trim().to_ascii_lowercase();
    !host.is_empty() && !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1")
}

/// 原生筛选组：`toggle_group()` + `toggle()`，与 Docker 模块风格一致。
fn native_filter<T: Copy + PartialEq + 'static>(
    current: Signal<T>,
    label: String,
    items: Vec<(T, &'static str)>,
) -> impl IntoElement {
    toggle_group()
        .axis(nsh_core::geometry::Axis::Horizontal)
        .accessibility_label(label)
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .children(items.into_iter().map(move |(value, caption)| {
            let active = move || current.get() == value;
            let title = nsh_core::t!(caption);
            toggle()
                .pressed(active)
                .accessibility_label(title.clone())
                .h(px(26.0))
                .px(px(10.0))
                .flex_row()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .border_1()
                .border_color(move || {
                    if active() {
                        theme().primary
                    } else {
                        theme().border
                    }
                })
                .bg(move || {
                    if active() {
                        theme().primary
                    } else {
                        theme().background
                    }
                })
                .on_change(move |_: &bool| current.set(value))
                .child(
                    text(title)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if active() {
                                theme().primary_foreground
                            } else {
                                theme().foreground
                            }
                        }),
                )
                .into_element()
        }))
}

#[derive(Clone, Copy, PartialEq)]
struct Editor {
    id: Option<i64>,
    name: Signal<String>,
    driver: Signal<String>,
    host: Signal<String>,
    port: Signal<Option<f64>>,
    username: Signal<String>,
    password: Signal<String>,
    has_password: bool,
    directory: Signal<String>,
    error: Message,
}

impl Editor {
    fn new(item: Option<&Instance>) -> Self {
        let id = item.map(|it| it.id);
        let item = item.cloned().unwrap_or_default();
        Self {
            id,
            name: signal(item.name),
            driver: signal(item.driver.kind().to_owned()),
            host: signal(item.host),
            port: signal((item.port > 0).then(|| f64::from(item.port))),
            username: signal(item.username),
            password: signal(String::new()),
            has_password: item.has_password,
            directory: signal(item.database_path),
            error: signal(None),
        }
    }

    fn select(self, driver: Driver) {
        if self.driver.get_untracked().as_str() != driver.kind() {
            self.port.set(None);
            self.password.set(String::new());
            self.error.set(None);
            self.driver.set(driver.kind().to_owned());
        }
    }

    fn payload(self) -> Result<Value, String> {
        let name = self.name.get_untracked();
        if !valid_name(&name, b"-") {
            return Err(nsh_core::t!("database.err_name"));
        }
        let driver = Driver::from_kind(&self.driver.get_untracked());
        if driver == Driver::Sqlite {
            let path = self.directory.get_untracked();
            if !path.is_empty()
                && (!path.starts_with('/')
                    || path.contains("..")
                    || !path.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.')
                    }))
            {
                return Err(nsh_core::t!("database.err_path"));
            }
            return Ok(json!({"name":name, "driver":driver.kind(), "database_path":path}));
        }
        let host = self.host.get_untracked();
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-'))
        {
            return Err(nsh_core::t!("database.err_host"));
        }
        let username = self.username.get_untracked();
        if !valid_name(&username, b".@-") {
            return Err(nsh_core::t!("database.err_username"));
        }
        let port = match self.port.get_untracked() {
            None => driver.port(),
            Some(value) if value.fract() == 0.0 && (1.0..=65535.0).contains(&value) => value as u16,
            Some(_) => return Err(nsh_core::t!("database.err_port")),
        };
        Ok(
            json!({"name":name, "driver":driver.kind(), "host":host, "port":port,
            "username":username, "password":self.password.get_untracked()}),
        )
    }
}

// 每次打开实例分配独立的列表状态，关闭后晚到的响应不会污染另一个实例。
#[derive(PartialEq)]
struct Browser {
    id: i64,
    instance: String,
    driver: Driver,
    path: String,
    name: Signal<String>,
    items: Signal<Vec<Entry>>,
    loading: Signal<bool>,
    error: Message,
    notice: Message,
}

impl Browser {
    fn new(item: &Instance) -> Rc<Self> {
        let notice = signal(None);
        crate::command_ui::bridge_plain(notice, Tone::Success);
        Rc::new(Self {
            id: item.id,
            instance: item.name.clone(),
            driver: item.driver,
            path: format!("{API}/{}/databases", item.id),
            name: signal(String::new()),
            items: signal(Vec::new()),
            loading: signal(false),
            error: signal(None),
            notice,
        })
    }

    fn load(self: &Rc<Self>) {
        self.loading.set(true);
        self.error.set(None);
        let browser = self.clone();
        spawn(async move {
            match crate::api_get_authed::<EntryList>(&browser.path).await {
                Ok(data) => browser.items.set(data.items),
                Err(e) => browser.error.set(Some(SharedString::from(e))),
            }
            browser.loading.set(false);
        });
    }

    fn validate(&self, name: &str) -> bool {
        self.notice.set(None);
        if !valid_name(name, b"") {
            self.error
                .set(Some(nsh_core::t!("database.err_database").into()));
            return false;
        }
        if self.driver == Driver::PostgreSql && name.len() > 63 {
            self.error
                .set(Some(nsh_core::t!("database.err_pg_name").into()));
            return false;
        }
        self.error.set(None);
        true
    }

    fn create(self: &Rc<Self>, busy: Signal<bool>) {
        if busy.get_untracked() || self.loading.get_untracked() || read_only() {
            return;
        }
        let name = self.name.get_untracked();
        if !self.validate(&name) {
            return;
        }
        busy.set(true);
        let browser = self.clone();
        spawn(async move {
            let result = crate::api_post_ok_authed(&browser.path, &json!({"name":name})).await;
            busy.set(false);
            match result {
                Ok(()) => {
                    browser.name.set(String::new());
                    browser
                        .notice
                        .set(Some(nsh_core::t!("database.database_created").into()));
                    browser.load();
                }
                Err(e) => browser.error.set(Some(e.into())),
            }
        });
    }
}

#[derive(Clone, PartialEq)]
enum DeleteTarget {
    Instance(i64, String),
    Database(Rc<Browser>, String),
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Edit(Editor),
    Browse(Rc<Browser>),
}

#[derive(Clone, Copy)]
struct DatabaseState {
    items: Signal<Vec<Instance>>,
    drivers: Signal<Option<Drivers>>,
    engine: Signal<EngineFilter>,
    scope: Signal<ScopeFilter>,
    /// 真实连接测试结果：仅由 `/test` 接口写入，不推断未测试实例的状态。
    test_results: Signal<BTreeMap<i64, bool>>,
    loading: Signal<bool>,
    busy: Signal<bool>,
    error: Message,
    notice: Message,
    dialog: Signal<Option<Dialog>>,
    testing: Signal<Option<i64>>,
    // 同一时间只允许一个原生删除确认弹窗。
    confirming: Signal<bool>,
}

impl DatabaseState {
    fn new() -> Self {
        let state = Self {
            items: signal(Vec::new()),
            drivers: signal(None),
            engine: signal(EngineFilter::All),
            scope: signal(ScopeFilter::All),
            test_results: signal(BTreeMap::new()),
            loading: signal(false),
            busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            testing: signal(None),
            confirming: signal(false),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        state
    }

    fn load(self) {
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<InstanceList>(API).await {
                Ok(data) => {
                    self.drivers.set(Some(data.drivers));
                    self.items.set(data.items);
                }
                Err(e) => self.error.set(Some(e.into())),
            }
            self.loading.set(false);
        });
    }

    fn edit(self, item: Option<&Instance>) {
        self.notice.set(None);
        self.dialog.set(Some(Dialog::Edit(Editor::new(item))));
    }

    /// 远程数据库接入：沿用真实实例编辑器，预选 MySQL 远程主机表单。
    fn edit_remote(self) {
        self.notice.set(None);
        let ed = Editor::new(None);
        ed.select(Driver::MySql);
        self.dialog.set(Some(Dialog::Edit(ed)));
    }

    fn browse(self, item: &Instance) {
        self.notice.set(None);
        let browser = Browser::new(item);
        browser.load();
        self.dialog.set(Some(Dialog::Browse(browser)));
    }

    fn submit(self, ed: Editor) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        ed.error.set(None);
        self.busy.set(true);
        spawn(async move {
            let result = match ed.id {
                Some(id) => crate::api_put_authed::<Instance>(&format!("{API}/{id}"), &body).await,
                None => crate::api_post_authed::<Instance>(API, &body).await,
            };
            self.busy.set(false);
            match result {
                Ok(_) => {
                    ed.password.set(String::new());
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(if ed.id.is_some() {
                        nsh_core::t!("database.updated")
                    } else {
                        nsh_core::t!("database.created")
                    })));
                    self.load();
                }
                Err(e) => ed.error.set(Some(e.into())),
            }
        });
    }

    fn test(self, id: i64) {
        if self.busy.get_untracked() || self.testing.get_untracked().is_some() || read_only() {
            return;
        }
        self.testing.set(Some(id));
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let result =
                crate::api_post_authed::<TestResult>(&format!("{API}/{id}/test"), &json!({})).await;
            self.testing.set(None);
            match result {
                Ok(res) => {
                    self.test_results.update(|map| {
                        map.insert(id, res.ok);
                    });
                    if res.ok {
                        self.notice.set(Some(SharedString::from(nsh_core::t!(
                            "database.test_ok",
                            latency_ms = res.latency_ms,
                            message = res.message
                        ))));
                    } else if res.message.trim().is_empty() {
                        self.error
                            .set(Some(nsh_core::t!("database.test_failed").into()));
                    } else {
                        self.error.set(Some(
                            nsh_core::t!("infra5_database_test_reason", reason = res.message)
                                .into(),
                        ));
                    }
                }
                Err(e) => {
                    self.test_results.update(|map| {
                        map.insert(id, false);
                    });
                    self.error.set(Some(
                        nsh_core::t!("infra5_database_test_reason", reason = e).into(),
                    ));
                }
            }
        });
    }

    fn ask_delete(self, target: DeleteTarget) {
        if self.busy.get_untracked() || self.confirming.get_untracked() || read_only() {
            return;
        }
        self.notice.set(None);
        let (title, desc, label) = match &target {
            DeleteTarget::Instance(_, name) => (
                nsh_core::t!("database.delete_title"),
                nsh_core::t!("database.delete_desc", name = name.clone()),
                nsh_core::t!("database.delete"),
            ),
            DeleteTarget::Database(browser, name) => (
                nsh_core::t!("database.drop_title"),
                nsh_core::t!(
                    "database.drop_desc",
                    instance = browser.instance.clone(),
                    name = name.clone()
                ),
                nsh_core::t!("database.drop_title"),
            ),
        };
        let shown = alert_dialog()
            .title(title)
            .description(desc)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("delete", label)
            .close_on_escape(true)
            .show();
        self.confirming.set(true);
        spawn(async move {
            let confirmed = shown
                .await
                .is_ok_and(|result| result.action.as_deref() == Some("delete"));
            self.confirming.set(false);
            if confirmed {
                self.confirm_delete(target);
            }
        });
    }

    fn confirm_delete(self, target: DeleteTarget) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        self.busy.set(true);
        spawn(async move {
            let path = match &target {
                DeleteTarget::Instance(id, _) => format!("{API}/{id}"),
                DeleteTarget::Database(browser, name) => format!("{}/{name}", browser.path),
            };
            let result = crate::api_delete_ok_authed(&path).await;
            self.busy.set(false);
            if let Err(e) = result {
                match &target {
                    DeleteTarget::Instance(_, _) => self.error.set(Some(e.into())),
                    DeleteTarget::Database(browser, _) => browser.error.set(Some(e.into())),
                }
                return;
            }
            match target {
                DeleteTarget::Instance(_, _) => {
                    self.notice
                        .set(Some(nsh_core::t!("database.deleted").into()));
                    self.load();
                }
                DeleteTarget::Database(browser, _) => {
                    browser
                        .notice
                        .set(Some(nsh_core::t!("database.database_dropped").into()));
                    browser.load();
                }
            }
        });
    }
}

pub fn database_page() -> impl IntoElement {
    let state = DatabaseState::new();
    state.load();
    page_view(state)
}

fn page_view(state: DatabaseState) -> View {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body_view(state)))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| match dialog {
                Dialog::Edit(ed) => editor_modal(state, ed).into_element(),
                Dialog::Browse(browser) => databases_modal(state, browser).into_element(),
            })
        }))
}

/// 错误态保留在内联提示，短操作反馈由页面状态创建时的 Toast 桥接负责。
fn alerts(error: Message) -> impl IntoElement {
    dynamic(move || error.get().map(error_state))
}

fn driver_badge(driver: Driver, info: DriverStatus) -> View {
    let name = driver.label();
    if info.available {
        view()
            .flex_col()
            .min_w(px(0.0))
            .max_w_full()
            .gap(px(2.0))
            .child(status_badge(
                nsh_core::t!("database.available", driver = name),
                || Tone::Success,
            ))
            .child(
                view()
                    .w(px(180.0))
                    .max_w_full()
                    .child(with_tip(td_muted(info.version.clone()), info.version)),
            )
    } else {
        status_badge(nsh_core::t!("database.unavailable", driver = name), || {
            Tone::Warning
        })
    }
}

fn page_busy(state: DatabaseState) -> bool {
    state.testing.with(Option::is_some) || state.loading.get() || state.busy.get()
}

fn test_disabled(state: DatabaseState) -> bool {
    page_busy(state) || read_only()
}

fn capability_row(title: String, state_label: String, tone: Tone, desc: String) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(4.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(title)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(state_label, move || tone)),
        )
        .child(
            text(desc)
                .text_size(px(11.5))
                .text_color(move || theme().muted_foreground),
        )
}

/// 宝塔扩展能力状态：备份指向真实存在的「备份与恢复」能力，其余明确标注无接口。
fn capabilities_panel() -> View {
    let unavailable = nsh_core::t!("database.capability_unavailable");
    card()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .px(px(14.0))
        .py(px(6.0))
        .child(
            text(nsh_core::t!("database.capabilities_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(capability_row(
            nsh_core::t!("database.capability_backup"),
            nsh_core::t!("database.capability_backup_state"),
            Tone::Info,
            nsh_core::t!("database.capability_backup_desc"),
        ))
        .child(capability_row(
            nsh_core::t!("database.capability_phpmyadmin"),
            unavailable.clone(),
            Tone::Muted,
            nsh_core::t!("database.capability_phpmyadmin_desc"),
        ))
        .child(capability_row(
            nsh_core::t!("database.capability_sync"),
            unavailable.clone(),
            Tone::Muted,
            nsh_core::t!("database.capability_sync_desc"),
        ))
        .child(capability_row(
            nsh_core::t!("database.capability_advanced"),
            unavailable,
            Tone::Muted,
            nsh_core::t!("database.capability_advanced_desc"),
        ))
}

fn grouped_section(
    state: DatabaseState,
    driver: Driver,
    items: Vec<Instance>,
    results: &BTreeMap<i64, bool>,
    client: Option<DriverStatus>,
) -> View {
    let narrow = window().width.0 < 680.0;
    let remote = items.iter().filter(|item| is_remote(item)).count();
    let mut header = view()
        .w_full()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(status_badge(driver.label(), || Tone::Info))
        .child(status_badge(
            nsh_core::t!("infra2_database_count", count = items.len()),
            || Tone::Info,
        ))
        .child(status_badge(
            nsh_core::t!(
                "database.group_remote_count",
                remote = remote,
                local = items.len() - remote
            ),
            || Tone::Muted,
        ));
    if let Some(info) = client {
        header = header.child(driver_badge(driver, info));
    }
    let results = Rc::new(results.clone());
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(header),
        )
        .child(dynamic(move || {
            table_body()
                .children(
                    items
                        .iter()
                        .map(|item| instance_row(state, item, narrow, &results)),
                )
                .into_element()
        }))
}

fn body_view(state: DatabaseState) -> View {
    let disabled = move || test_disabled(state);
    let status = dynamic(move || {
        let items = state.items.get();
        let results = state.test_results.get();
        let (mut ok, mut failed, mut untested) = (0usize, 0usize, 0usize);
        for item in items.iter().filter(|item| is_remote(item)) {
            match results.get(&item.id) {
                Some(true) => ok += 1,
                Some(false) => failed += 1,
                None => untested += 1,
            }
        }
        let tone = if failed > 0 {
            Tone::Warning
        } else if ok > 0 {
            Tone::Success
        } else {
            Tone::Muted
        };
        action_group()
            .max_w_full()
            .child(status_badge(
                nsh_core::t!("infra2_database_count", count = items.len()),
                || Tone::Info,
            ))
            .child(status_badge(
                nsh_core::t!(
                    "database.remote_status_summary",
                    ok = ok,
                    failed = failed,
                    untested = untested
                ),
                move || tone,
            ))
    });
    let panel_ref = element_ref();
    let engine_tabs = module_tabs(
        nsh_core::t!("database.engine_filter_label"),
        panel_ref,
        [
            ModuleTab::new(EngineFilter::All, nsh_core::t!("database.scope_all")),
            ModuleTab::new(EngineFilter::MySql, nsh_core::t!("database.mysql")),
            ModuleTab::new(
                EngineFilter::PostgreSql,
                nsh_core::t!("database.postgresql"),
            ),
            ModuleTab::new(EngineFilter::Sqlite, nsh_core::t!("database.sqlite")),
        ],
        move || Some(state.engine.get()),
        move |next| state.engine.set(next),
    );
    let scope_filters = native_filter(
        state.scope,
        nsh_core::t!("database.scope_filter_label"),
        vec![
            (ScopeFilter::All, "database.scope_all"),
            (ScopeFilter::Local, "database.scope_local"),
            (ScopeFilter::Remote, "database.scope_remote"),
        ],
    );
    let body = dynamic(move || {
        let engine = state.engine.get();
        if !engine.is_supported() {
            let st = state;
            let driver = nsh_core::t!(engine.title_key());
            return empty_state(
                nsh_core::t!("database.engine_unsupported_title", driver = driver.clone()),
                Some(nsh_core::t!(
                    "database.engine_unsupported_desc",
                    driver = driver
                )),
                Some(
                    button_secondary_state(
                        nsh_core::t!("database.filter_all"),
                        || false,
                        move || st.engine.set(EngineFilter::All),
                    )
                    .into_element(),
                ),
            )
            .into_element();
        }
        if state.loading.get() {
            return loading_state(nsh_core::t!("database.loading")).into_element();
        }
        let scope = state.scope.get();
        let results = state.test_results.get();
        let drivers = state.drivers.get();
        let items: Vec<Instance> = state.items.with(|list| {
            list.iter()
                .filter(|item| engine.accepts(item.driver) && scope.accepts(item))
                .cloned()
                .collect()
        });
        if items.is_empty() {
            if state.error.get().is_some() {
                return view().into_element();
            }
            return empty_state(
                nsh_core::t!("infra3_database_empty_title"),
                Some(nsh_core::t!("database.empty_desc")),
                Some(
                    button_primary_state(nsh_core::t!("database.create"), disabled, move || {
                        state.edit(None)
                    })
                    .into_element(),
                ),
            )
            .into_element();
        }
        let mut col = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(SECTION_GAP));
        for (driver, client) in [
            (Driver::MySql, drivers.as_ref().map(|d| d.mysql.clone())),
            (
                Driver::PostgreSql,
                drivers.as_ref().map(|d| d.postgresql.clone()),
            ),
            (Driver::Sqlite, drivers.as_ref().map(|d| d.sqlite.clone())),
        ] {
            let group: Vec<Instance> = items
                .iter()
                .filter(|item| item.driver == driver)
                .cloned()
                .collect();
            if group.is_empty() {
                continue;
            }
            col = col.child(grouped_section(state, driver, group, &results, client));
        }
        col.into_element()
    });

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            status,
            action_group()
                .child(button_secondary_state(
                    move || {
                        if state.loading.get() {
                            nsh_core::t!("database.loading")
                        } else {
                            nsh_core::t!("common.refresh")
                        }
                    },
                    move || page_busy(state),
                    move || state.load(),
                ))
                .child(button_secondary_state(
                    nsh_core::t!("database.remote_button"),
                    disabled,
                    move || state.edit_remote(),
                ))
                .child(button_primary_state(
                    nsh_core::t!("database.create"),
                    disabled,
                    move || state.edit(None),
                )),
        ))
        .child(alerts(state.error))
        .child(engine_tabs)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(SECTION_GAP))
                .role(AccessibilityRole::TabPanel)
                .element_ref(&panel_ref)
                .child(scope_filters)
                .child(body),
        )
        .child(capabilities_panel())
}

fn instance_row(
    state: DatabaseState,
    item: &Instance,
    narrow: bool,
    results: &BTreeMap<i64, bool>,
) -> impl IntoElement {
    let id = item.id;
    let name = item.name.clone();
    let data = Rc::new(item.clone());
    let edit = data.clone();
    let busy = move || page_busy(state);
    let edit_disabled = move || test_disabled(state);
    let controls = action_group()
        .w(px(225.0))
        .flex_none()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("database.databases"),
            busy,
            move || state.browse(&data),
        ))
        .child(button_secondary_state(
            move || {
                if state.testing.get() == Some(id) {
                    nsh_core::t!("database.testing")
                } else {
                    nsh_core::t!("database.test")
                }
            },
            move || test_disabled(state),
            move || state.test(id),
        ))
        .child(
            crate::ui::icon_button(
                Icon::Pencil,
                nsh_core::t!("database.edit"),
                || false,
                edit_disabled,
                move || state.edit(Some(&edit)),
            )
            .disabled(edit_disabled)
            .tooltip(tip(nsh_core::t!("database.edit"))),
        )
        .child(
            icon_button_danger(
                Icon::Trash2,
                nsh_core::t!("database.delete"),
                edit_disabled,
                move || state.ask_delete(DeleteTarget::Instance(id, name.clone())),
            )
            .disabled(edit_disabled)
            .tooltip(tip(nsh_core::t!("database.delete"))),
        );
    let (scope_label, scope_tone) = if is_remote(item) {
        (nsh_core::t!("database.remote_access"), Tone::Info)
    } else {
        (nsh_core::t!("database.local_access"), Tone::Muted)
    };
    let scope = status_badge(scope_label, move || scope_tone);
    let (health_label, health_tone) = match results.get(&id) {
        Some(true) => (nsh_core::t!("database.test_status_ok"), Tone::Success),
        Some(false) => (nsh_core::t!("database.test_status_failed"), Tone::Danger),
        None => (nsh_core::t!("database.test_status_untested"), Tone::Muted),
    };
    let health = status_badge(health_label, move || health_tone);
    let address_text = item.address();
    let address = copyable(
        td_muted(address_text.clone()),
        nsh_core::t!("database.address"),
        address_text,
    );
    let user_text = if item.username.is_empty() {
        nsh_core::t!("common.unknown")
    } else {
        item.username.clone()
    };
    let user = with_tip(td_muted(user_text.clone()), user_text);
    if narrow {
        return data_row()
            .flex_wrap()
            .child(
                table_cell()
                    .flex_1()
                    .min_w(px(120.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(with_tip(td(item.name.clone()), item.name.clone()))
                    .child(scope)
                    .child(health)
                    .child(address)
                    .child(user),
            )
            .child(controls);
    }
    data_row()
        .child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(with_tip(td(item.name.clone()), item.name.clone())),
        )
        .child(table_cell().w(px(110.0)).flex_none().child(address))
        .child(table_cell().w(px(96.0)).flex_none().child(scope))
        .child(table_cell().w(px(110.0)).flex_none().child(health))
        .child(table_cell().flex_1().min_w(px(0.0)).child(user))
        .child(table_cell().flex_none().child(controls))
}

fn editor_modal(state: DatabaseState, ed: Editor) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            ed.password.set(String::new());
            state.dialog.set(None);
        }
    });
    let cancel = on_close.clone();
    let title = if ed.id.is_some() {
        nsh_core::t!("database.edit_title")
    } else {
        nsh_core::t!("database.create")
    };
    let (badge_label, badge_tone) = if ed.id.is_some() {
        (nsh_core::t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (nsh_core::t!("dlginfra_badge_create"), Tone::Info)
    };
    let field = move |hint: String, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v)).on_submit(move |_: &str| state.submit(ed))
    };
    let drivers = choice_field(
        nsh_core::t!("database.driver"),
        ed.driver,
        [Driver::Sqlite, Driver::MySql, Driver::PostgreSql]
            .into_iter()
            .map(|driver| SelectItem::new(driver.kind(), driver.label()))
            .collect(),
        move || state.busy.get(),
        move |value| ed.select(Driver::from_kind(&value)),
    );
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(field_group(
            nsh_core::t!("database.name"),
            field(nsh_core::t!("database.name_hint"), ed.name),
            None,
        ))
        .child(drivers)
        .child(dynamic(move || {
            let driver = Driver::from_kind(&ed.driver.get());
            if driver == Driver::Sqlite {
                return field_group(
                    nsh_core::t!("database.directory"),
                    field(nsh_core::t!("database.directory_hint"), ed.directory),
                    Some(nsh_core::t!("database.directory_help")),
                );
            }
            let password_hint = if ed.has_password {
                nsh_core::t!("database.keep_password")
            } else {
                nsh_core::t!("database.password_hint")
            };
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("database.host"),
                    field(nsh_core::t!("database.host_hint"), ed.host),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("database.port"),
                    number_input()
                        .w_full()
                        .h(px(32.0))
                        .app_class(
                            "flex-row items-center rounded-md border border-input bg-background disabled:opacity-50",
                        )
                        .input_class("flex-1 text-center text-foreground text-sm")
                        .input_style(|s| s.h(px(30.0)))
                        .accessibility_label(nsh_core::t!("database.port"))
                        .placeholder(driver.port().to_string())
                        .step(1.0)
                        .decrement_button(td("—"))
                        .increment_button(td("+"))
                        .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
                        .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
                        .disabled(move || state.busy.get())
                        .value(move || ed.port.get())
                        .on_change(move |value: &Option<f64>| ed.port.set(*value)),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("database.username"),
                    field(nsh_core::t!("database.user_hint"), ed.username),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("database.password"),
                    password_field(password_hint, ed.password, move |v| ed.password.set(v))
                        .on_submit(move |_: &str| state.submit(ed)),
                    None,
                )))
        }))
        .child(dynamic(move || {
            ed.error.get().map(|msg| inline_alert(msg, || Tone::Danger))
        }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || cancel(),
        ))
        .child(button_primary_state(
            move || {
                if state.busy.get() {
                    nsh_core::t!("database.saving")
                } else {
                    nsh_core::t!("database.save")
                }
            },
            move || state.busy.get() || read_only(),
            move || state.submit(ed),
        ));
    modal_frame(
        ModalFrame::new(title, 600.0, on_close, body)
            .badge(badge_label, badge_tone)
            .subtitle(nsh_core::t!("infra3_database_editor_hint"))
            .footer(footer),
    )
}

fn databases_modal(state: DatabaseState, browser: Rc<Browser>) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(None);
        }
    });
    let close = on_close.clone();
    let title = nsh_core::t!("database.databases_title", name = browser.instance.clone());
    let loading = browser.loading;
    let disabled = move || loading.get() || state.busy.get();
    let name = browser.name;
    let enter = browser.clone();
    let add = browser.clone();
    let refresh = browser.clone();
    let driver = browser.driver.label();
    let id = browser.id.to_string();
    let controls = toolbar(
        view()
            .flex_1()
            .min_w(px(160.0))
            .flex_col()
            .gap(px(6.0))
            .child(
                action_group()
                    .child(status_badge(driver, || Tone::Info))
                    .child(copyable(
                        td_muted(format!("#{id}")),
                        nsh_core::t!("infra5_id"),
                        id,
                    )),
            )
            .child(
                text_field(nsh_core::t!("database.database_hint"), name, move |v| {
                    name.set(v)
                })
                .readonly(move || disabled() || read_only())
                .on_submit(move |_: &str| enter.create(state.busy)),
            ),
        action_group()
            .child(button_secondary_state(
                move || {
                    if loading.get() {
                        nsh_core::t!("database.loading_databases")
                    } else {
                        nsh_core::t!("common.refresh")
                    }
                },
                disabled,
                move || refresh.load(),
            ))
            .child(button_primary_state(
                move || {
                    if state.busy.get() {
                        nsh_core::t!("infra4_creating")
                    } else {
                        nsh_core::t!("database.create_database")
                    }
                },
                move || disabled() || read_only(),
                move || add.create(state.busy),
            )),
    );
    let messages = alerts(browser.error);
    let table = table_panel().child(
        table()
            .w_full()
            .min_w(px(0.0))
            .accessibility_label(nsh_core::t!("database.databases"))
            .child(
                table_header().child(
                    head_row()
                        .child(
                            table_head()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(th(nsh_core::t!("database.database_name"))),
                        )
                        .child(
                            table_head()
                                .w(px(48.0))
                                .flex_none()
                                .flex_row()
                                .justify_end()
                                .child(th(nsh_core::t!("database.actions"))),
                        ),
                ),
            )
            .child(dynamic(move || {
                if loading.get() {
                    return loading_state(nsh_core::t!("database.loading_databases"))
                        .into_element();
                }
                browser.items.with(|items| {
                    if items.is_empty() {
                        if browser.error.get().is_some() {
                            return view().into_element();
                        }
                        return empty_state(
                            nsh_core::t!("infra3_database_empty_databases_title"),
                            Some(nsh_core::t!("database.empty_databases_desc")),
                            None,
                        )
                        .into_element();
                    }
                    table_body()
                        .children(items.iter().map(|entry| {
                            let target = browser.clone();
                            let name = entry.name.clone();
                            data_row()
                                .child(table_cell().flex_1().min_w(px(0.0)).child(copyable(
                                    td(name.clone()),
                                    nsh_core::t!("database.database_name"),
                                    name.clone(),
                                )))
                                .child(
                                    table_cell()
                                        .w(px(48.0))
                                        .flex_none()
                                        .flex_row()
                                        .justify_end()
                                        .child(
                                            icon_button_danger(
                                                Icon::Trash2,
                                                nsh_core::t!("database.delete"),
                                                move || disabled() || read_only(),
                                                move || {
                                                    // 列表可能包含面板不支持的标识符，不能直接拼到请求路径中。
                                                    if target.validate(&name) {
                                                        state.ask_delete(DeleteTarget::Database(
                                                            target.clone(),
                                                            name.clone(),
                                                        ));
                                                    }
                                                },
                                            )
                                            .disabled(move || disabled() || read_only())
                                            .tooltip(tip(nsh_core::t!("database.delete"))),
                                        ),
                                )
                        }))
                        .into_element()
                })
            })),
    );
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(controls)
        .child(messages)
        .child(table);
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.close"),
            move || state.busy.get(),
            move || close(),
        ));
    modal_frame(
        ModalFrame::new(title, 620.0, on_close, body)
            .subtitle(nsh_core::t!("infra3_database_browse_hint"))
            .footer(footer),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[test]
    fn editor_switches_defaults_and_omits_hidden_credentials() {
        crate::with_page_owner(|| {
            let ed = Editor::new(None);
            assert!(ed.payload().is_err());
            ed.name.set("Local_1".into());
            ed.directory.set("/tmp/../data".into());
            assert!(ed.payload().is_err());
            ed.directory.set(String::new());
            assert_eq!(
                ed.payload().unwrap(),
                json!({"name":"Local_1","driver":"sqlite","database_path":""})
            );
            ed.select(Driver::MySql);
            ed.host.set("::1".into());
            ed.username.set("user".into());
            assert_eq!(ed.payload().unwrap()["port"], 3306);
            assert_eq!(ed.payload().unwrap()["host"], "::1");
            for port in [0.0, 65536.0, -1.0, 12.5] {
                ed.port.set(Some(port));
                assert!(ed.payload().is_err());
            }
            ed.port.set(Some(1234.0));
            assert_eq!(ed.payload().unwrap()["port"], 1234);
            ed.select(Driver::PostgreSql);
            let body = ed.payload().unwrap();
            assert_eq!(body["port"], 5432);
            assert_eq!(body["driver"], "postgresql");
            ed.password.set("hidden".into());
            ed.select(Driver::Sqlite);
            assert!(ed.payload().unwrap().get("password").is_none());
        });
    }

    #[test]
    fn editing_keeps_password_blank_and_drop_paths_require_identifiers() {
        crate::with_page_owner(|| {
            let item: Instance = serde_json::from_value(json!({
                "id":7, "name":"test", "driver":"mysql", "host":"::1", "port":3310,
                "username":"user", "has_password":true
            }))
            .unwrap();
            assert_eq!(item.address(), "[::1]:3310");
            let ed = Editor::new(Some(&item));
            let body = ed.payload().unwrap();
            assert_eq!(body["port"], 3310);
            assert_eq!(body["password"], "");
            let browser = Browser::new(&item);
            assert!(browser.validate("_db1"));
            for name in ["../", "a/b", "a?b", "a#b", "a\n", "a;b", "a b", ""] {
                assert!(!browser.validate(name));
            }
        });
    }

    #[component]
    fn DatabaseSurface() -> impl IntoElement {
        let state = DatabaseState::new();
        state.drivers.set(Some(Drivers::default()));
        state.items.set(vec![Instance {
            name: "local_test".into(),
            database_path: "/var/data".into(),
            ..Default::default()
        }]);
        page_view(state)
    }

    #[test]
    fn rendered_instance_list_opens_editor_and_reports_validation() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<DatabaseSurface>(|| ()));
        let mut mounted = core.commit().unwrap().items;
        let has = |items: &[MountItem], key: &str| {
            items.iter().any(
                |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
            )
        };
        assert!(
            has(&mounted, "local_test")
                && has(&mounted, "/var/data")
                && has(&mounted, "database.test")
        );
        for (button, expected) in [
            ("database.create", "database.directory"),
            ("database.save", "database.err_name"),
        ] {
            let mut node = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.ends_with(button) => Some(*id),
                    _ => None,
                })
                .unwrap();
            while !core.listens(node, EventKind::Press) {
                node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })
                    .unwrap();
            }
            core.component_event(node, EventKind::Press, &EventPayload::None);
            let changes = core.commit().unwrap().items;
            assert!(has(&changes, expected), "missing {expected}");
            mounted.extend(changes);
        }
    }

    #[test]
    fn connection_tests_are_disabled_while_another_instance_is_being_tested() {
        crate::with_page_owner(|| {
            let state = DatabaseState::new();
            assert!(!test_disabled(state));
            state.testing.set(Some(8));
            assert!(test_disabled(state));
            state.testing.set(None);
            assert!(!test_disabled(state));
        });
    }
}
