//! FTP / SFTP 文件传输管理页：账号增删改、启停确认与服务状态卡片。
//!
//! 服务状态卡片展示 vsftpd / sftp-server 的安装与监听情况；vsftpd 未安装时
//! 提供由应用中心 `sys.vsftpd` 配方支撑的可执行安装计划入口。

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::icons::Icon;
use crate::ui::{
    ModalFrame, Tone, button_primary_state, button_secondary_state, card, card_header, field_group,
    filter_chip, icon_button, icon_button_danger, inline_alert, modal_frame, password_field,
    status_badge, text_field,
};
use crate::ui_layout::{
    SECTION_GAP, action_group, chip_group, empty_state, error_state, form_cell, form_grid,
    loading_state, page_shell, table_head, table_panel, table_row, td, td_muted, th, toolbar,
};

use crate::website_ui::feedback::{copyable, danger_confirm, tip, with_tip};

const API: &str = "/api/v1/ftp";
const APPS_API: &str = "/api/v1/apps";

type Message = Signal<Option<SharedString>>;

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct ComponentStatus {
    installed: bool,
    version: String,
    active: bool,
    state: String,
    listening: bool,
    port: u16,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct InstallPlan {
    app_id: String,
    action: String,
    available: bool,
    steps: Vec<String>,
    hint: String,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct FtpStatus {
    vsftpd: ComponentStatus,
    sftp: ComponentStatus,
    allowed_root: String,
    accounts_total: i64,
    accounts_enabled: i64,
    install_plan: Option<InstallPlan>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct FtpAccount {
    id: i64,
    username: String,
    home_dir: String,
    permissions: String,
    allowed_ips: Vec<String>,
    enabled: bool,
}

#[derive(Deserialize)]
struct AccountList {
    items: Vec<FtpAccount>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct AppPlanView {
    plan_id: String,
    app_id: String,
    action: String,
    executable: bool,
    steps: Vec<String>,
    warnings: Vec<String>,
    conflicts: Vec<String>,
    digest: String,
}

fn read_only() -> bool {
    crate::auth_signals()
        .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
}

fn valid_username(value: &str) -> bool {
    let bytes = value.as_bytes();
    (3..=32).contains(&bytes.len())
        && bytes[0] != b'-'
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn valid_password(value: &str) -> bool {
    let len = value.chars().count();
    (8..=128).contains(&len) && !value.chars().any(char::is_control)
}

fn valid_home_dir(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 4096
        || !value.starts_with('/')
        || value.contains('\\')
        || value.contains('\0')
    {
        return false;
    }
    value.split('/').all(|part| !matches!(part, "." | ".."))
}

fn valid_ip_or_cidr(value: &str) -> bool {
    let (addr, prefix) = match value.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (value, None),
    };
    let ip = addr.parse::<std::net::IpAddr>();
    let Ok(ip) = ip else {
        return false;
    };
    if let Some(prefix) = prefix {
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(bits) = prefix.parse::<u8>() else {
            return false;
        };
        let max = match ip {
            std::net::IpAddr::V4(_) => 32,
            std::net::IpAddr::V6(_) => 128,
        };
        return bits <= max;
    }
    true
}

fn parse_allowed_ips(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split([',', '\n']) {
        let value = part.trim();
        if value.is_empty() {
            continue;
        }
        // Keep invalid entries intact so validation rejects the form instead of
        // silently dropping a rule and weakening the IP allowlist.
        if !out.contains(&value.to_string()) {
            out.push(value.to_string());
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
struct AccountEditor {
    id: Option<i64>,
    username: Signal<String>,
    password: Signal<String>,
    home_dir: Signal<String>,
    permissions: Signal<String>,
    allowed_ips: Signal<String>,
    enabled: Signal<bool>,
    error: Message,
}

impl AccountEditor {
    fn new(item: Option<&FtpAccount>, default_home: &str) -> Self {
        Self {
            id: item.map(|it| it.id),
            username: signal(item.map(|it| it.username.clone()).unwrap_or_default()),
            password: signal(String::new()),
            home_dir: signal(
                item.map(|it| it.home_dir.clone())
                    .unwrap_or_else(|| default_home.to_string()),
            ),
            permissions: signal(
                item.map(|it| it.permissions.clone())
                    .unwrap_or_else(|| "read".to_string()),
            ),
            allowed_ips: signal(item.map(|it| it.allowed_ips.join(", ")).unwrap_or_default()),
            enabled: signal(item.map(|it| it.enabled).unwrap_or(true)),
            error: signal(None),
        }
    }

    fn payload(self) -> Result<Value, String> {
        let username = self.username.get_untracked().trim().to_ascii_lowercase();
        if !valid_username(&username) {
            return Err(nsh_core::t!("ftp.err_username"));
        }
        let password = self.password.get_untracked();
        if self.id.is_none() && password.is_empty() {
            return Err(nsh_core::t!("ftp.err_password"));
        }
        if !password.is_empty() && !valid_password(&password) {
            return Err(nsh_core::t!("ftp.err_password"));
        }
        let home_dir = self.home_dir.get_untracked().trim().to_string();
        if !valid_home_dir(&home_dir) {
            return Err(nsh_core::t!("ftp.err_home"));
        }
        let permissions = self.permissions.get_untracked();
        if permissions != "read" && permissions != "write" {
            return Err(nsh_core::t!("ftp.err_permissions"));
        }
        let allowed_ips = parse_allowed_ips(&self.allowed_ips.get_untracked());
        if allowed_ips.len() > 32 || !allowed_ips.iter().all(|ip| valid_ip_or_cidr(ip)) {
            return Err(nsh_core::t!("ftp.err_ip"));
        }
        Ok(json!({
            "username": username,
            "password": password,
            "home_dir": home_dir,
            "permissions": permissions,
            "allowed_ips": allowed_ips,
            "enabled": self.enabled.get_untracked(),
        }))
    }
}

#[derive(Clone, PartialEq)]
enum ActionTarget {
    Delete(i64, String),
    Enable(i64, String),
    Disable(i64, String),
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Editor(AccountEditor),
    Confirm(ActionTarget),
    InstallPlan(AppPlanView),
}

#[derive(Clone, Copy)]
struct FtpState {
    accounts: Signal<Vec<FtpAccount>>,
    status: Signal<Option<FtpStatus>>,
    loading: Signal<bool>,
    busy: Signal<bool>,
    error: Message,
    notice: Message,
    dialog: Signal<Option<Dialog>>,
    dialog_error: Message,
}

impl FtpState {
    fn new() -> Self {
        Self {
            accounts: signal(Vec::new()),
            status: signal(None),
            loading: signal(false),
            busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            dialog_error: signal(None),
        }
    }

    fn load(self) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            let accounts = crate::api_get_authed::<AccountList>(&format!("{API}/accounts")).await;
            let status = crate::api_get_authed::<FtpStatus>(&format!("{API}/status")).await;
            match (accounts, status) {
                (Ok(list), Ok(st)) => {
                    self.accounts.set(list.items);
                    self.status.set(Some(st));
                }
                (Err(e), _) | (_, Err(e)) => self.error.set(Some(e.into())),
            }
            self.loading.set(false);
        });
    }

    fn edit(self, item: Option<&FtpAccount>) {
        let default_home = self
            .status
            .with(|s| s.as_ref().map(|s| s.allowed_root.clone()))
            .unwrap_or_default();
        let default_home = if default_home.is_empty() {
            "/srv/ftp".to_string()
        } else {
            match item {
                Some(_) => default_home,
                None => format!(
                    "{}/{}",
                    default_home.trim_end_matches('/'),
                    nsh_core::t!("ftp.home_hint")
                ),
            }
        };
        self.notice.set(None);
        self.dialog.set(Some(Dialog::Editor(AccountEditor::new(
            item,
            &default_home,
        ))));
    }

    fn submit(self, ed: AccountEditor) {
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
                Some(id) => {
                    crate::api_put_authed::<Value>(&format!("{API}/accounts/{id}"), &body).await
                }
                None => crate::api_post_authed::<Value>(&format!("{API}/accounts"), &body).await,
            };
            self.busy.set(false);
            match result {
                Ok(_) => {
                    ed.password.set(String::new());
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(if ed.id.is_some() {
                        nsh_core::t!("ftp.account_updated")
                    } else {
                        nsh_core::t!("ftp.account_created")
                    })));
                    self.load();
                }
                Err(e) => ed.error.set(Some(e.into())),
            }
        });
    }

    fn ask_action(self, target: ActionTarget) {
        self.notice.set(None);
        self.dialog_error.set(None);
        self.dialog.set(Some(Dialog::Confirm(target)));
    }

    fn confirm_action(self, target: ActionTarget) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let result = match &target {
                ActionTarget::Delete(id, _) => {
                    crate::api_delete_ok_authed(&format!("{API}/accounts/{id}")).await
                }
                ActionTarget::Enable(id, _) => crate::api_post_authed::<Value>(
                    &format!("{API}/accounts/{id}/enable"),
                    &json!({}),
                )
                .await
                .map(|_| ()),
                ActionTarget::Disable(id, _) => crate::api_post_authed::<Value>(
                    &format!("{API}/accounts/{id}/disable"),
                    &json!({}),
                )
                .await
                .map(|_| ()),
            };
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(match target {
                        ActionTarget::Delete(_, _) => nsh_core::t!("ftp.account_deleted"),
                        ActionTarget::Enable(_, _) => nsh_core::t!("ftp.account_enabled"),
                        ActionTarget::Disable(_, _) => nsh_core::t!("ftp.account_disabled"),
                    })));
                    self.load();
                }
                Err(e) => self.dialog_error.set(Some(e.into())),
            }
        });
    }

    fn create_install_plan(self, plan: InstallPlan) {
        if self.busy.get_untracked() || read_only() || !plan.available {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        self.dialog_error.set(None);
        let body = json!({"app_id": plan.app_id, "action": plan.action});
        spawn(async move {
            let result =
                crate::api_post_authed::<AppPlanView>(&format!("{APPS_API}/plans"), &body).await;
            self.busy.set(false);
            match result {
                Ok(view) => self.dialog.set(Some(Dialog::InstallPlan(view))),
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn apply_install_plan(self, plan: AppPlanView) {
        if self.busy.get_untracked() || read_only() || !plan.executable {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        let body = json!({"digest": plan.digest, "confirmed": true});
        let path = format!("{APPS_API}/plans/{}/apply", plan.plan_id);
        spawn(async move {
            let result = crate::api_post_authed::<Value>(&path, &body).await;
            self.busy.set(false);
            match result {
                Ok(_) => {
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "ftp.install_submitted"
                    ))));
                    self.load();
                }
                Err(e) => self.dialog_error.set(Some(e.into())),
            }
        });
    }
}

pub fn ftp_page() -> impl IntoElement {
    let state = FtpState::new();
    state.load();
    page_view(state)
}

fn page_view(state: FtpState) -> View {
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
                Dialog::Editor(ed) => editor_modal(state, ed).into_element(),
                Dialog::Confirm(target) => confirm_modal(state, target).into_element(),
                Dialog::InstallPlan(plan) => install_plan_modal(state, plan).into_element(),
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

fn col() -> View {
    view().flex_1().min_w(px(0.0)).flex_col()
}

fn actions() -> View {
    action_group().w(px(124.0)).flex_none().justify_end()
}

fn account_header() -> View {
    table_head()
        .child(col().child(th(nsh_core::t!("ftp.username"))))
        .child(col().child(th(nsh_core::t!("ftp.home_dir"))))
        .child(
            view()
                .w(px(80.0))
                .flex_none()
                .child(th(nsh_core::t!("ftp.permissions"))),
        )
        .child(
            view()
                .w(px(150.0))
                .flex_none()
                .child(th(nsh_core::t!("ftp.allowed_ips"))),
        )
        .child(
            view()
                .w(px(76.0))
                .flex_none()
                .child(th(nsh_core::t!("ftp.status"))),
        )
        .child(actions().child(th(nsh_core::t!("ftp.actions"))))
}

fn section_label(label: String) -> View {
    view().w_full().child(
        text(SharedString::from(label))
            .text_size(px(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || theme().foreground),
    )
}

fn status_badge_for(status: &ComponentStatus, name: &str) -> View {
    if status.installed {
        let label = if status.version.is_empty() {
            nsh_core::t!("ftp.component_ok", name = name)
        } else {
            format!("{name} {}", status.version)
        };
        status_badge(label, || Tone::Success)
    } else {
        status_badge(nsh_core::t!("ftp.component_missing", name = name), || {
            Tone::Warning
        })
    }
}

fn listening_badge(status: &ComponentStatus) -> impl IntoElement {
    if status.listening {
        status_badge(
            nsh_core::t!("ftp.listening", port = status.port.to_string()),
            || Tone::Success,
        )
    } else {
        let installed = status.installed;
        status_badge(nsh_core::t!("ftp.not_listening"), move || {
            if installed { Tone::Danger } else { Tone::Muted }
        })
    }
}

fn body_view(state: FtpState) -> View {
    let disabled = move || state.loading.get() || state.busy.get() || read_only();
    let status_section = dynamic(move || state.status.get().map(|st| status_card(state, st)));
    let accounts_table = table_panel()
        .child(when(|| window().width.0 >= 720.0, account_header))
        .child(dynamic(move || {
            if state.loading.get() {
                return loading_state(nsh_core::t!("ftp.loading"));
            }
            state.accounts.with(|items| {
                if items.is_empty() {
                    if state.error.get().is_some() {
                        return view();
                    }
                    return empty_state(
                        nsh_core::t!("infra3_ftp_empty_accounts_title"),
                        Some(nsh_core::t!("ftp.empty_accounts_desc")),
                        Some(
                            button_primary_state(
                                nsh_core::t!("ftp.create_account"),
                                disabled,
                                move || state.edit(None),
                            )
                            .into_element(),
                        ),
                    );
                }
                let narrow = window().width.0 < 720.0;
                view()
                    .w_full()
                    .flex_col()
                    .children(items.iter().map(|item| account_row(state, item, narrow)))
            })
        }));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            dynamic(move || {
                let (total, enabled) = state.accounts.with(|items| {
                    (
                        items.len(),
                        items.iter().filter(|item| item.enabled).count(),
                    )
                });
                let disabled = total.saturating_sub(enabled);
                action_group()
                    .child(status_badge(
                        format!("{} {total}", nsh_core::t!("ftp.accounts_title")),
                        || Tone::Info,
                    ))
                    .child(status_badge(
                        format!("{} {enabled}", nsh_core::t!("ftp.enabled")),
                        move || {
                            if enabled > 0 {
                                Tone::Success
                            } else {
                                Tone::Muted
                            }
                        },
                    ))
                    .child(status_badge(
                        format!("{} {disabled}", nsh_core::t!("ftp.disabled")),
                        move || {
                            if disabled > 0 {
                                Tone::Danger
                            } else {
                                Tone::Muted
                            }
                        },
                    ))
            }),
            action_group()
                .child(button_secondary_state(
                    move || {
                        if state.loading.get() {
                            nsh_core::t!("ftp.loading")
                        } else {
                            nsh_core::t!("common.refresh")
                        }
                    },
                    move || state.loading.get() || state.busy.get(),
                    move || state.load(),
                ))
                .child(button_primary_state(
                    nsh_core::t!("ftp.create_account"),
                    disabled,
                    move || state.edit(None),
                )),
        ))
        .child(alerts(state.error, state.notice))
        .child(status_section)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(section_label(nsh_core::t!("ftp.accounts_title")))
                .child(accounts_table),
        )
}

fn status_card(state: FtpState, st: FtpStatus) -> View {
    let install_plan = st.install_plan.clone();
    let install_alert = install_plan.map(|plan| {
        let create_state = state;
        let open_state = state;
        view()
            .w_full()
            .flex_col()
            .gap(px(8.0))
            .child(inline_alert(plan.hint.clone(), || Tone::Warning))
            .child(
                text(SharedString::from(plan.steps.join("  →  ")))
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            )
            .child(
                action_group()
                    .child(button_secondary_state(
                        move || {
                            if state.busy.get() {
                                nsh_core::t!("infra4_processing")
                            } else {
                                nsh_core::t!("ftp.create_install_plan")
                            }
                        },
                        move || state.busy.get() || read_only() || !plan.available,
                        move || create_state.create_install_plan(plan.clone()),
                    ))
                    .child(button_primary_state(
                        nsh_core::t!("ftp.open_apps"),
                        || false,
                        move || open_state.goto_apps(),
                    )),
            )
    });
    let allowed_root = st.allowed_root.clone();
    card()
        .w_full()
        .flex_col()
        .gap(px(10.0))
        .child(card_header(nsh_core::t!("ftp.service_status")))
        .children(
            [(&st.vsftpd, "vsftpd"), (&st.sftp, "sftp-server")].map(|(status, name)| {
                action_group()
                    .max_w_full()
                    .child(status_badge_for(status, name))
                    .child(listening_badge(status))
            }),
        )
        .child(copyable(
            td_muted(nsh_core::t!("ftp.allowed_root", root = allowed_root)),
            nsh_core::t!("infra5_path"),
            allowed_root,
        ))
        .child(dynamic(move || install_alert.clone()))
}

impl FtpState {
    fn goto_apps(self) {
        crate::navigate("apps");
    }
}

fn enabled_badge(enabled: bool) -> impl IntoElement {
    if enabled {
        status_badge(nsh_core::t!("ftp.enabled"), || Tone::Success)
    } else {
        status_badge(nsh_core::t!("ftp.disabled"), || Tone::Danger)
    }
}

fn permissions_label(permissions: &str) -> (String, Tone) {
    match permissions {
        "read" => (nsh_core::t!("ftp.read"), Tone::Info),
        "write" => (nsh_core::t!("ftp.write"), Tone::Warning),
        _ => (nsh_core::t!("common.unknown"), Tone::Muted),
    }
}

fn account_row(state: FtpState, item: &FtpAccount, narrow: bool) -> View {
    let id = item.id;
    let name = item.username.clone();
    let data = Rc::new(item.clone());
    let edit = data.clone();
    let del_name = name.clone();
    let toggle_name = name.clone();
    let ips = item.allowed_ips.join(", ");
    let allowed = if ips.is_empty() {
        status_badge(nsh_core::t!("ftp.all_ips"), || Tone::Muted)
    } else {
        copyable(td_muted(ips.clone()), nsh_core::t!("ftp.allowed_ips"), ips)
    };
    let home = copyable(
        td_muted(item.home_dir.clone()),
        nsh_core::t!("ftp.home_dir"),
        item.home_dir.clone(),
    );
    let disabled = move || state.loading.get() || state.busy.get() || read_only();
    let toggle_label = if item.enabled {
        nsh_core::t!("ftp.disable")
    } else {
        nsh_core::t!("ftp.enable")
    };
    let controls = action_group()
        .child(
            icon_button(
                Icon::Pencil,
                nsh_core::t!("ftp.edit"),
                || false,
                disabled,
                move || state.edit(Some(&edit)),
            )
            .disabled(disabled)
            .tooltip(tip(nsh_core::t!("ftp.edit"))),
        )
        .child(
            icon_button(
                if item.enabled {
                    Icon::EyeOff
                } else {
                    Icon::Check
                },
                toggle_label.clone(),
                || false,
                disabled,
                move || {
                    let target = if data.enabled {
                        ActionTarget::Disable(id, toggle_name.clone())
                    } else {
                        ActionTarget::Enable(id, toggle_name.clone())
                    };
                    state.ask_action(target);
                },
            )
            .disabled(disabled)
            .tooltip(tip(toggle_label)),
        )
        .child(
            icon_button_danger(
                Icon::Trash2,
                nsh_core::t!("ftp.delete"),
                disabled,
                move || state.ask_action(ActionTarget::Delete(id, del_name.clone())),
            )
            .disabled(disabled)
            .tooltip(tip(nsh_core::t!("ftp.delete"))),
        );
    let (label, tone) = permissions_label(&item.permissions);
    let permissions = status_badge(label, move || tone);
    if narrow {
        return table_row()
            .flex_col()
            .items_start()
            .gap(px(6.0))
            .child(
                action_group()
                    .child(with_tip(td(item.username.clone()), item.username.clone()))
                    .child(enabled_badge(item.enabled))
                    .child(permissions),
            )
            .child(home)
            .child(allowed)
            .child(controls);
    }
    table_row()
        .child(col().child(with_tip(td(item.username.clone()), item.username.clone())))
        .child(col().child(home))
        .child(view().w(px(80.0)).flex_none().child(permissions))
        .child(view().w(px(150.0)).flex_none().child(allowed))
        .child(
            view()
                .w(px(76.0))
                .flex_none()
                .child(enabled_badge(item.enabled)),
        )
        .child(actions().child(controls))
}

fn permission_chips(selected: Signal<String>, state: FtpState) -> View {
    let read_selected = move || selected.with(|v| v == "read");
    let write_selected = move || selected.with(|v| v == "write");
    chip_group()
        .child(filter_chip(
            nsh_core::t!("ftp.read"),
            read_selected,
            move || {
                if !state.busy.get_untracked() {
                    selected.set("read".into());
                }
            },
        ))
        .child(filter_chip(
            nsh_core::t!("ftp.write"),
            write_selected,
            move || {
                if !state.busy.get_untracked() {
                    selected.set("write".into());
                }
            },
        ))
}

fn enabled_chips(enabled: Signal<bool>, state: FtpState) -> View {
    chip_group()
        .child(filter_chip(
            nsh_core::t!("ftp.enabled"),
            move || enabled.get(),
            move || {
                if !state.busy.get_untracked() {
                    enabled.set(true);
                }
            },
        ))
        .child(filter_chip(
            nsh_core::t!("ftp.disabled"),
            move || !enabled.get(),
            move || {
                if !state.busy.get_untracked() {
                    enabled.set(false);
                }
            },
        ))
}

fn editor_modal(state: FtpState, ed: AccountEditor) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            ed.password.set(String::new());
            state.dialog.set(None);
        }
    });
    let cancel = on_close.clone();
    let title = if ed.id.is_some() {
        nsh_core::t!("ftp.edit_account")
    } else {
        nsh_core::t!("ftp.create_account")
    };
    let (badge_label, badge_tone) = if ed.id.is_some() {
        (nsh_core::t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (nsh_core::t!("dlginfra_badge_create"), Tone::Info)
    };
    let password_hint = if ed.id.is_some() {
        nsh_core::t!("ftp.keep_password")
    } else {
        nsh_core::t!("ftp.password_hint")
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("ftp.username"),
                    text_field(nsh_core::t!("ftp.username_hint"), ed.username, move |v| {
                        ed.username.set(v)
                    })
                    .on_submit(move |_: &str| state.submit(ed)),
                    Some(nsh_core::t!("ftp.username_help")),
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("ftp.home_dir"),
                    text_field(nsh_core::t!("ftp.home_dir_hint"), ed.home_dir, move |v| {
                        ed.home_dir.set(v)
                    })
                    .on_submit(move |_: &str| state.submit(ed)),
                    Some(nsh_core::t!("ftp.home_dir_help")),
                ))),
        )
        .child(field_group(
            nsh_core::t!("ftp.password"),
            password_field(password_hint, ed.password, move |v| ed.password.set(v))
                .on_submit(move |_: &str| state.submit(ed)),
            Some(nsh_core::t!("ftp.password_help")),
        ))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("ftp.permissions"),
                    permission_chips(ed.permissions, state),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("ftp.status"),
                    enabled_chips(ed.enabled, state),
                    None,
                ))),
        )
        .child(field_group(
            nsh_core::t!("ftp.allowed_ips"),
            text_field(
                nsh_core::t!("ftp.allowed_ips_hint"),
                ed.allowed_ips,
                move |v| ed.allowed_ips.set(v),
            )
            .on_submit(move |_: &str| state.submit(ed)),
            Some(nsh_core::t!("ftp.allowed_ips_help")),
        ))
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
                    nsh_core::t!("ftp.saving")
                } else {
                    nsh_core::t!("ftp.save")
                }
            },
            move || state.busy.get() || read_only(),
            move || state.submit(ed),
        ));
    modal_frame(
        ModalFrame::new(title, 620.0, on_close, body)
            .badge(badge_label, badge_tone)
            .footer(footer),
    )
}

fn confirm_modal(state: FtpState, target: ActionTarget) -> impl IntoElement {
    let (title, desc) = match &target {
        ActionTarget::Delete(_, name) => (
            nsh_core::t!("ftp.delete_title"),
            nsh_core::t!("ftp.delete_desc", name = name.clone()),
        ),
        ActionTarget::Enable(_, name) => (
            nsh_core::t!("ftp.enable_title"),
            nsh_core::t!("ftp.enable_desc", name = name.clone()),
        ),
        ActionTarget::Disable(_, name) => (
            nsh_core::t!("ftp.disable_title"),
            nsh_core::t!("ftp.disable_desc", name = name.clone()),
        ),
    };
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(None);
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
    let deleting = matches!(&target, ActionTarget::Delete(..));
    let dangerous = !matches!(&target, ActionTarget::Enable(..));
    let (badge_label, badge_tone) = match &target {
        ActionTarget::Delete(..) => (nsh_core::t!("dlginfra_badge_delete"), Tone::Danger),
        ActionTarget::Enable(..) => (nsh_core::t!("dlginfra_badge_restore"), Tone::Success),
        ActionTarget::Disable(..) => (nsh_core::t!("dlginfra_badge_warning"), Tone::Warning),
    };
    let mut footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || cancel(),
        ));
    let ready_label = title.clone();
    let label = move || {
        if !state.busy.get() {
            ready_label.clone()
        } else if deleting {
            nsh_core::t!("infra4_deleting")
        } else {
            nsh_core::t!("infra4_submitting")
        }
    };
    let disabled = move || state.busy.get() || read_only();
    let press = move || state.confirm_action(target.clone());
    footer = if dangerous {
        footer.child(danger_confirm(label, disabled, press))
    } else {
        footer.child(button_primary_state(label, disabled, press))
    };
    modal_frame(
        ModalFrame::new(title, 440.0, on_close, body)
            .badge(badge_label, badge_tone)
            .footer(footer),
    )
}

fn install_plan_modal(state: FtpState, plan: AppPlanView) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(None);
        }
    });
    let cancel = on_close.clone();
    let steps = view().w_full().flex_col().gap(px(6.0)).children(
        plan.steps
            .iter()
            .map(|step| text(SharedString::from(step.clone())).text_size(px(12.0))),
    );
    let warnings = if plan.conflicts.is_empty() && plan.warnings.is_empty() {
        view()
    } else {
        view().child(inline_alert(
            plan.conflicts
                .iter()
                .chain(plan.warnings.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join("；"),
            || Tone::Warning,
        ))
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            text(SharedString::from(nsh_core::t!(
                "ftp.install_plan_desc",
                app = plan.app_id.clone()
            )))
            .text_size(px(13.0))
            .text_color(move || theme().foreground),
        )
        .child(copyable(
            td_muted(plan.plan_id.clone()),
            nsh_core::t!("infra5_id"),
            plan.plan_id.clone(),
        ))
        .child(warnings)
        .child(steps)
        .child(dynamic(move || state.dialog_error.get().map(error_state)));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || cancel(),
        ))
        .child(button_secondary_state(
            nsh_core::t!("ftp.open_apps"),
            move || state.busy.get(),
            move || state.goto_apps(),
        ))
        .child(danger_confirm(
            move || {
                if state.busy.get() {
                    nsh_core::t!("infra4_submitting")
                } else {
                    nsh_core::t!("ftp.execute_plan")
                }
            },
            move || state.busy.get() || read_only() || !plan.executable,
            move || state.apply_install_plan(plan.clone()),
        ));
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("ftp.install_plan_title"),
            560.0,
            on_close,
            body,
        )
        .badge(nsh_core::t!("dlginfra_badge_warning"), Tone::Warning)
        .footer(footer),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[test]
    fn editor_validates_and_normalizes_inputs() {
        crate::with_page_owner(|| {
            let mut ed = AccountEditor::new(None, "/srv/ftp");
            assert!(ed.payload().is_err());
            ed.username.set("Alice".into());
            ed.password.set("secret-pass".into());
            ed.home_dir.set("/srv/ftp/alice".into());
            ed.allowed_ips.set("192.168.1.10, 10.0.0.0/8, ::1".into());
            let body = ed.payload().unwrap();
            assert_eq!(body["username"], "alice");
            assert_eq!(body["home_dir"], "/srv/ftp/alice");
            assert_eq!(body["permissions"], "read");
            assert_eq!(
                body["allowed_ips"],
                json!(["192.168.1.10", "10.0.0.0/8", "::1"])
            );

            ed.password.set("short".into());
            assert!(ed.payload().is_err());
            ed.password.set(String::new());
            ed.id = Some(1);
            assert!(ed.payload().is_ok());

            for home in [
                "relative",
                "/srv/ftp/../etc",
                "/srv/./ftp/alice",
                "/srv\\ftp",
            ] {
                ed.home_dir.set(home.into());
                assert!(ed.payload().is_err(), "home {home}");
            }
            ed.home_dir.set("/srv/ftp/alice".into());
            for ips in [
                "999.0.0.1",
                "10.0.0.0/33",
                "::1/129",
                "example.com",
                "10.0.0.0/8, 10.0.0.0/abc",
            ] {
                ed.allowed_ips.set(ips.into());
                assert!(ed.payload().is_err(), "ip {ips}");
            }
            let many: Vec<String> = (0..33).map(|i| format!("10.0.0.{i}")).collect();
            ed.allowed_ips.set(many.join(", "));
            assert!(ed.payload().is_err());

            ed.allowed_ips.set(String::new());
            ed.permissions.set("write".into());
            assert_eq!(ed.payload().unwrap()["permissions"], "write");
        });
    }

    #[test]
    fn validation_helpers_reject_unsafe_values() {
        assert!(valid_username("alice_01"));
        assert!(!valid_username("a"));
        assert!(!valid_username("-alice"));
        assert!(!valid_username("a.b"));
        assert!(valid_home_dir("/srv/ftp/alice"));
        assert!(!valid_home_dir("/srv/ftp/../etc"));
        assert!(valid_ip_or_cidr("192.168.1.1"));
        assert!(valid_ip_or_cidr("10.0.0.0/8"));
        assert!(!valid_ip_or_cidr("10.0.0.0/40"));
        crate::with_page_owner(|| {
            assert_eq!(
                permissions_label("write"),
                (nsh_core::t!("ftp.write"), Tone::Warning)
            );
            assert_eq!(
                permissions_label("read"),
                (nsh_core::t!("ftp.read"), Tone::Info)
            );
            assert_eq!(
                permissions_label(""),
                (nsh_core::t!("common.unknown"), Tone::Muted)
            );
        });
    }

    #[component]
    fn FtpSurface() -> impl IntoElement {
        let state = FtpState::new();
        state.status.set(Some(FtpStatus {
            vsftpd: ComponentStatus {
                port: 21,
                ..Default::default()
            },
            sftp: ComponentStatus {
                installed: true,
                version: "OpenSSH internal-sftp".into(),
                listening: true,
                port: 22,
                ..Default::default()
            },
            allowed_root: "/srv/ftp".into(),
            accounts_total: 1,
            accounts_enabled: 1,
            install_plan: Some(InstallPlan {
                app_id: "sys.vsftpd".into(),
                action: "install".into(),
                available: true,
                steps: vec!["apt-get update".into(), "apt-get install -y vsftpd".into()],
                hint: "vsftpd 未安装".into(),
            }),
        }));
        state.accounts.set(vec![FtpAccount {
            id: 1,
            username: "alice".into(),
            home_dir: "/srv/ftp/alice".into(),
            permissions: "write".into(),
            allowed_ips: vec!["10.0.0.0/8".into()],
            enabled: true,
        }]);
        page_view(state)
    }

    #[test]
    fn rendered_page_shows_status_and_opens_editor() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<FtpSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        let has = |items: &[MountItem], key: &str| {
            items
                .iter()
                .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)))
        };
        assert!(has(&mounted, "ftp.service_status"));
        assert!(has(&mounted, "alice") && has(&mounted, "/srv/ftp/alice"));
        assert!(has(&mounted, "apt-get install -y vsftpd"));
        let mut node = mounted
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.ends_with("ftp.create_account") => {
                    Some(*id)
                }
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
        assert!(has(&changes, "ftp.password_help"));
        assert!(has(&changes, "ftp.allowed_ips_help"));
    }
}
