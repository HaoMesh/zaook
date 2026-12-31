//! 数据库管理页：客户端探测、实例配置与库的增删。密码只在编辑器中输入。

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::icons::Icon;
use crate::ui::{
    ModalFrame, Tone, button_primary_state, button_secondary_state, field_group, filter_chip,
    icon_button_danger, inline_alert, modal_frame, password_field, status_badge, text_field,
};
use crate::ui_layout::{
    SECTION_GAP, action_group, chip_group, empty_state, error_state, form_cell, form_grid,
    loading_state, page_shell, table_head, table_panel, table_row, td, td_muted, th, toolbar,
};

use crate::website_ui::feedback::{copyable, danger_confirm, tip, with_tip};

const API: &str = "/api/v1/databases";

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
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

    fn port(self) -> u16 {
        match self {
            Self::Sqlite => 0,
            Self::MySql => 3306,
            Self::PostgreSql => 5432,
        }
    }

    fn tone(self) -> Tone {
        let _ = self;
        Tone::Info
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

#[derive(Clone, Copy, PartialEq)]
struct Editor {
    id: Option<i64>,
    name: Signal<String>,
    driver: Signal<Driver>,
    host: Signal<String>,
    port: Signal<String>,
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
            driver: signal(item.driver),
            host: signal(item.host),
            port: signal(if item.port == 0 {
                String::new()
            } else {
                item.port.to_string()
            }),
            username: signal(item.username),
            password: signal(String::new()),
            has_password: item.has_password,
            directory: signal(item.database_path),
            error: signal(None),
        }
    }

    fn select(self, driver: Driver) {
        if self.driver.get_untracked() != driver {
            self.port.set(String::new());
            self.password.set(String::new());
            self.error.set(None);
            self.driver.set(driver);
        }
    }

    fn payload(self) -> Result<Value, String> {
        let name = self.name.get_untracked();
        if !valid_name(&name, b"-") {
            return Err(nsh_core::t!("database.err_name"));
        }
        let driver = self.driver.get_untracked();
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
            return Ok(json!({"name":name, "driver":driver, "database_path":path}));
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
        let raw = self.port.get_untracked();
        let port = if raw.is_empty() {
            driver.port()
        } else {
            raw.parse::<u16>()
                .ok()
                .filter(|&p| p > 0 && raw.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| nsh_core::t!("database.err_port"))?
        };
        Ok(
            json!({"name":name, "driver":driver, "host":host, "port":port,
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
        Rc::new(Self {
            id: item.id,
            instance: item.name.clone(),
            driver: item.driver,
            path: format!("{API}/{}/databases", item.id),
            name: signal(String::new()),
            items: signal(Vec::new()),
            loading: signal(false),
            error: signal(None),
            notice: signal(None),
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
    Confirm(DeleteTarget),
}

#[derive(Clone, Copy)]
struct DatabaseState {
    items: Signal<Vec<Instance>>,
    drivers: Signal<Option<Drivers>>,
    loading: Signal<bool>,
    busy: Signal<bool>,
    error: Message,
    notice: Message,
    dialog: Signal<Option<Dialog>>,
    dialog_error: Message,
    testing: Signal<Option<i64>>,
}

impl DatabaseState {
    fn new() -> Self {
        Self {
            items: signal(Vec::new()),
            drivers: signal(None),
            loading: signal(false),
            busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            dialog_error: signal(None),
            testing: signal(None),
        }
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
                Ok(res) if res.ok => self.notice.set(Some(SharedString::from(nsh_core::t!(
                    "database.test_ok",
                    latency_ms = res.latency_ms,
                    message = res.message
                )))),
                Ok(res) if res.message.trim().is_empty() => self
                    .error
                    .set(Some(nsh_core::t!("database.test_failed").into())),
                Ok(res) => self.error.set(Some(
                    nsh_core::t!("infra5_database_test_reason", reason = res.message).into(),
                )),
                Err(e) => self.error.set(Some(
                    nsh_core::t!("infra5_database_test_reason", reason = e).into(),
                )),
            }
        });
    }

    fn ask_delete(self, target: DeleteTarget) {
        self.notice.set(None);
        self.dialog_error.set(None);
        self.dialog.set(Some(Dialog::Confirm(target)));
    }

    fn confirm_delete(self, target: DeleteTarget) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let path = match &target {
                DeleteTarget::Instance(id, _) => format!("{API}/{id}"),
                DeleteTarget::Database(browser, name) => format!("{}/{name}", browser.path),
            };
            let result = crate::api_delete_ok_authed(&path).await;
            self.busy.set(false);
            if let Err(e) = result {
                self.dialog_error.set(Some(e.into()));
                return;
            }
            match target {
                DeleteTarget::Instance(_, _) => {
                    self.dialog.set(None);
                    self.notice
                        .set(Some(nsh_core::t!("database.deleted").into()));
                    self.load();
                }
                DeleteTarget::Database(browser, _) => {
                    browser
                        .notice
                        .set(Some(nsh_core::t!("database.database_dropped").into()));
                    browser.load();
                    self.dialog.set(Some(Dialog::Browse(browser)));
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
                Dialog::Confirm(target) => delete_modal(state, target).into_element(),
            })
        }))
}

fn alerts(error: Message, notice: Message) -> impl IntoElement {
    dynamic(move || {
        if let Some(e) = error.get() {
            Some(error_state(e))
        } else {
            notice.get().map(|msg| inline_alert(msg, || Tone::Success))
        }
    })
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

fn col() -> View {
    view().flex_1().min_w(px(0.0)).flex_col()
}

fn actions() -> View {
    action_group().w(px(225.0)).flex_none().justify_end()
}

fn test_disabled(state: DatabaseState) -> bool {
    state.testing.with(Option::is_some) || state.loading.get() || state.busy.get() || read_only()
}

fn body_view(state: DatabaseState) -> View {
    let disabled = move || state.loading.get() || state.busy.get() || read_only();
    let status = dynamic(move || {
        let count = state.items.with(|items| items.len());
        let mut row = action_group().max_w_full().child(status_badge(
            nsh_core::t!("infra2_database_count", count = count),
            || Tone::Info,
        ));
        if let Some(d) = state.drivers.get() {
            row = row
                .child(driver_badge(Driver::MySql, d.mysql))
                .child(driver_badge(Driver::PostgreSql, d.postgresql))
                .child(driver_badge(Driver::Sqlite, d.sqlite));
        }
        row
    });
    let header = || {
        table_head()
            .child(col().child(th(nsh_core::t!("database.name"))))
            .child(
                view()
                    .w(px(108.0))
                    .flex_none()
                    .child(th(nsh_core::t!("database.driver"))),
            )
            .child(col().child(th(nsh_core::t!("database.address"))))
            .child(col().child(th(nsh_core::t!("database.username"))))
            .child(actions().child(th(nsh_core::t!("database.actions"))))
    };
    let table = table_panel()
        .child(when(|| window().width.0 >= 680.0, header))
        .child(dynamic(move || {
            if state.loading.get() {
                return loading_state(nsh_core::t!("database.loading"));
            }
            state.items.with(|items| {
                if items.is_empty() {
                    if state.error.get().is_some() {
                        return view();
                    }
                    return empty_state(
                        nsh_core::t!("infra3_database_empty_title"),
                        Some(nsh_core::t!("database.empty_desc")),
                        Some(
                            button_primary_state(
                                nsh_core::t!("database.create"),
                                disabled,
                                move || state.edit(None),
                            )
                            .into_element(),
                        ),
                    );
                }
                let narrow = window().width.0 < 680.0;
                view()
                    .w_full()
                    .flex_col()
                    .children(items.iter().map(|item| instance_row(state, item, narrow)))
            })
        }));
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
                    move || {
                        state.loading.get()
                            || state.busy.get()
                            || state.testing.with(Option::is_some)
                    },
                    move || state.load(),
                ))
                .child(button_primary_state(
                    nsh_core::t!("database.create"),
                    disabled,
                    move || state.edit(None),
                )),
        ))
        .child(alerts(state.error, state.notice))
        .child(table)
}

fn instance_row(state: DatabaseState, item: &Instance, narrow: bool) -> View {
    let id = item.id;
    let name = item.name.clone();
    let data = Rc::new(item.clone());
    let edit = data.clone();
    let busy =
        move || state.loading.get() || state.busy.get() || state.testing.with(Option::is_some);
    let edit_disabled = move || busy() || read_only();
    let controls = actions()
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
    let driver_tone = item.driver.tone();
    let driver = status_badge(item.driver.label(), move || driver_tone);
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
        return table_row()
            .flex_wrap()
            .child(
                col()
                    .min_w(px(120.0))
                    .gap(px(4.0))
                    .child(with_tip(td(item.name.clone()), item.name.clone()))
                    .child(driver)
                    .child(address)
                    .child(user),
            )
            .child(controls);
    }
    table_row()
        .child(col().child(with_tip(td(item.name.clone()), item.name.clone())))
        .child(view().w(px(108.0)).flex_none().child(driver))
        .child(col().child(address))
        .child(col().child(user))
        .child(controls)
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
    let field = move |hint: String, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v)).on_submit(move |_: &str| state.submit(ed))
    };
    let drivers = chip_group().children(
        [Driver::Sqlite, Driver::MySql, Driver::PostgreSql]
            .into_iter()
            .map(move |driver| {
                filter_chip(
                    driver.label(),
                    move || ed.driver.get() == driver,
                    move || {
                        if !state.busy.get_untracked() {
                            ed.select(driver);
                        }
                    },
                )
            }),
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
        .child(field_group(nsh_core::t!("database.driver"), drivers, None))
        .child(dynamic(move || {
            let driver = ed.driver.get();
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
                    field(driver.port().to_string(), ed.port),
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
    let driver_tone = browser.driver.tone();
    let id = browser.id.to_string();
    let controls = toolbar(
        view()
            .flex_1()
            .min_w(px(160.0))
            .flex_col()
            .gap(px(6.0))
            .child(
                action_group()
                    .child(status_badge(driver, move || driver_tone))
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
    let messages = alerts(browser.error, browser.notice);
    let table = table_panel()
        .child(
            table_head()
                .child(col().child(th(nsh_core::t!("database.database_name"))))
                .child(
                    view()
                        .w(px(48.0))
                        .flex_none()
                        .justify_end()
                        .child(th(nsh_core::t!("database.actions"))),
                ),
        )
        .child(dynamic(move || {
            if loading.get() {
                return loading_state(nsh_core::t!("database.loading_databases"));
            }
            browser.items.with(|items| {
                if items.is_empty() {
                    if browser.error.get().is_some() {
                        return view();
                    }
                    return empty_state(
                        nsh_core::t!("infra3_database_empty_databases_title"),
                        Some(nsh_core::t!("database.empty_databases_desc")),
                        None,
                    );
                }
                view()
                    .w_full()
                    .flex_col()
                    .children(items.iter().map(|entry| {
                        let target = browser.clone();
                        let name = entry.name.clone();
                        table_row()
                            .child(col().child(copyable(
                                td(name.clone()),
                                nsh_core::t!("database.database_name"),
                                name.clone(),
                            )))
                            .child(
                                view().w(px(48.0)).flex_none().justify_end().child(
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
            })
        }));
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

fn delete_modal(state: DatabaseState, target: DeleteTarget) -> impl IntoElement {
    let (title, desc, back) = match &target {
        DeleteTarget::Instance(_, name) => (
            nsh_core::t!("database.delete_title"),
            nsh_core::t!("database.delete_desc", name = name.clone()),
            None,
        ),
        DeleteTarget::Database(browser, name) => (
            nsh_core::t!("database.drop_title"),
            nsh_core::t!(
                "database.drop_desc",
                instance = browser.instance.clone(),
                name = name.clone()
            ),
            Some(Dialog::Browse(browser.clone())),
        ),
    };
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(back.clone());
        }
    });
    let cancel = on_close.clone();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            text(SharedString::from(desc))
                .text_size(px(13.0))
                .text_color(move || theme().foreground),
        )
        .child(dynamic(move || state.dialog_error.get().map(error_state)));
    let delete_label = title.clone();
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || cancel(),
        ))
        .child(danger_confirm(
            move || {
                if state.busy.get() {
                    nsh_core::t!("infra4_deleting")
                } else {
                    delete_label.clone()
                }
            },
            move || state.busy.get() || read_only(),
            move || state.confirm_delete(target.clone()),
        ));
    modal_frame(ModalFrame::new(title, 440.0, on_close, body).footer(footer))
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
            for port in ["0", "65536", "-1", " 12", "5432\n"] {
                ed.port.set(port.into());
                assert!(ed.payload().is_err());
            }
            ed.port.set("1234".into());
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
    fn rendered_instance_list_opens_editor_and_switches_driver() {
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
            ("database.mysql", "database.password"),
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
