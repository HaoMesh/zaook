//! 设置页「角色管理」「API 密钥」「登录日志」子区。

use std::rc::Rc;

use nsh_base::{
    SelectItem, alert_dialog, avatar, avatar_group, checkbox, pagination, table, table_body,
    table_cell, table_head, table_header, table_row, theme, toggle, toggle_group,
};
use nsh_core::prelude::*;
use serde::Deserialize;

use crate::{
    ApiTime,
    hub_ui::{copyable_value, working_label},
    pages::role_label,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
        button_secondary_state, card, choice_field, field_group, inline_alert, kv_row, modal_frame,
        status_badge, text_field,
    },
    ui_layout::{
        action_group, empty_state, error_state, form_cell, form_grid, loading_state, table_panel,
        td, th, toolbar,
    },
};

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RoleItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub user_count: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct RoleListData {
    #[serde(default)]
    pub items: Vec<RoleItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct PermissionPoint {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub group: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct PermissionListData {
    #[serde(default)]
    pub items: Vec<PermissionPoint>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ApiKeyItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub key_prefix: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<ApiTime>,
    #[serde(default)]
    pub last_used_at: Option<ApiTime>,
    #[serde(default)]
    pub created_at: ApiTime,
    #[serde(default)]
    pub revoked_at: Option<ApiTime>,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ApiKeyListData {
    #[serde(default)]
    pub items: Vec<ApiKeyItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ApiKeyCreated {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub key_prefix: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<ApiTime>,
    #[serde(default)]
    pub created_at: ApiTime,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct LoginLogItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub result: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub created_at: ApiTime,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct LoginLogListData {
    #[serde(default)]
    pub items: Vec<LoginLogItem>,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub page: u64,
    #[serde(default)]
    pub page_size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ApiKeyConfirm {
    Revoke(ApiKeyItem),
    Delete(ApiKeyItem),
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct RolesCardState {
    pub items: Signal<Vec<RoleItem>>,
    pub catalog: Signal<Vec<PermissionPoint>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub message: Signal<SharedString>,
    pub is_error: Signal<bool>,
    pub busy: Signal<bool>,
    pub modal_open: Signal<bool>,
    pub editing_id: Signal<Option<i64>>,
    pub form_name: Signal<String>,
    pub form_desc: Signal<String>,
    pub form_perms: Signal<Vec<String>>,
    pub on_load: Rc<dyn Fn()>,
    pub on_open_create: Rc<dyn Fn()>,
    pub on_open_edit: Rc<dyn Fn(RoleItem)>,
    pub on_open_copy: Rc<dyn Fn(RoleItem)>,
    pub on_close_modal: Rc<dyn Fn()>,
    pub on_save: Rc<dyn Fn()>,
    pub on_delete: Rc<dyn Fn(i64)>,
}

#[derive(Clone)]
pub struct ApiKeysCardState {
    pub items: Signal<Vec<ApiKeyItem>>,
    pub roles: Signal<Vec<RoleItem>>,
    pub catalog: Signal<Vec<PermissionPoint>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub message: Signal<SharedString>,
    pub is_error: Signal<bool>,
    pub busy: Signal<bool>,
    pub create_open: Signal<bool>,
    pub form_name: Signal<String>,
    pub form_role: Signal<String>,
    pub form_scopes: Signal<Vec<String>>,
    pub form_expiry_days: Signal<String>,
    pub created: Signal<Option<ApiKeyCreated>>,
    pub on_load: Rc<dyn Fn()>,
    pub on_open_create: Rc<dyn Fn()>,
    pub on_close_create: Rc<dyn Fn()>,
    pub on_create: Rc<dyn Fn()>,
    pub on_dismiss_created: Rc<dyn Fn()>,
    pub on_request_confirm: Rc<dyn Fn(ApiKeyConfirm)>,
    pub on_cancel_confirm: Rc<dyn Fn()>,
    pub on_confirm_action: Rc<dyn Fn()>,
}

#[derive(Clone)]
pub struct LoginLogsCardState {
    pub items: Signal<Vec<LoginLogItem>>,
    pub total: Signal<u64>,
    pub page: Signal<u64>,
    pub page_size: Signal<u64>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub filter_result: Signal<String>,
    pub filter_ip: Signal<String>,
    pub filter_range: Signal<String>,
    pub on_load: Rc<dyn Fn()>,
    pub on_page: Rc<dyn Fn(u64)>,
}

#[derive(Clone)]
pub struct SettingsRbacState {
    pub permissions: Signal<Vec<String>>,
    pub roles: RolesCardState,
    pub api_keys: ApiKeysCardState,
    pub login_logs: LoginLogsCardState,
}

// ---------------------------------------------------------------------------
// Labels
// ---------------------------------------------------------------------------

pub(crate) fn can(
    permissions: Signal<Vec<String>>,
    code: &'static str,
) -> impl Fn() -> bool + Copy {
    move || permissions.get().iter().any(|p| p == "*" || p == code)
}

fn perm_group_label(group: &str) -> String {
    let key = match group {
        "system" => "rbac.group_system",
        "audit" => "rbac.group_audit",
        "auth" => "rbac.group_auth",
        "settings" => "rbac.group_settings",
        "files" => "rbac.group_files",
        "monitor" => "rbac.group_monitor",
        "terminal" => "rbac.group_terminal",
        "network" => "rbac.group_network",
        "firewall" => "rbac.group_firewall",
        "docker" => "rbac.group_docker",
        "ops" => "rbac.group_ops",
        "cron" => "rbac.group_cron",
        "apps" => "rbac.group_apps",
        "website" => "rbac.group_website",
        "certificate" => "rbac.group_certificate",
        "database" => "rbac.group_database",
        "ssh" => "rbac.group_ssh",
        "syslog" => "rbac.group_syslog",
        "servers" => "rbac.group_servers",
        "agents" => "rbac.group_agents",
        "bots" => "rbac.group_bots",
        "connections" => "rbac.group_connections",
        "mail" => "rbac.group_mail",
        "ftp" => "rbac.group_ftp",
        "backup" => "rbac.group_backup",
        "tasks" => "rbac.group_tasks",
        "toolbox" => "rbac.group_toolbox",
        _ => return group.to_string(),
    };
    nsh_core::t!(key).to_string()
}

fn perm_label(code: &str) -> String {
    let key = match code {
        "system.read" => "rbac.perm_system_read",
        "audit.read" => "rbac.perm_audit_read",
        "users.manage" => "rbac.perm_users_manage",
        "sessions.manage" => "rbac.perm_sessions_manage",
        "settings.manage" => "rbac.perm_settings_manage",
        "modules.manage" => "rbac.perm_modules_manage",
        "files.read" => "rbac.perm_files_read",
        "files.write" => "rbac.perm_files_write",
        "metrics.read" => "rbac.perm_metrics_read",
        "monitor.read" => "rbac.perm_monitor_read",
        "monitor.manage" => "rbac.perm_monitor_manage",
        "terminal.read" => "rbac.perm_terminal_read",
        "terminal.execute" => "rbac.perm_terminal_execute",
        "recordings.manage" => "rbac.perm_recordings_manage",
        "network.read" => "rbac.perm_network_read",
        "firewall.manage" => "rbac.perm_firewall_manage",
        "firewalls.read" => "rbac.perm_firewalls_read",
        "firewalls.manage" => "rbac.perm_firewalls_manage",
        "docker.read" => "rbac.perm_docker_read",
        "docker.manage" => "rbac.perm_docker_manage",
        "ops.read" => "rbac.perm_ops_read",
        "processes.manage" => "rbac.perm_processes_manage",
        "ports.read" => "rbac.perm_ports_read",
        "services.manage" => "rbac.perm_services_manage",
        "cron.manage" => "rbac.perm_cron_manage",
        "cron.run" => "rbac.perm_cron_run",
        "apps.read" => "rbac.perm_apps_read",
        "apps.manage" => "rbac.perm_apps_manage",
        "apps.plugin.manage" => "rbac.perm_apps_plugin_manage",
        "websites.read" => "rbac.perm_websites_read",
        "websites.manage" => "rbac.perm_websites_manage",
        "website.read" => "rbac.perm_website_read",
        "website.manage" => "rbac.perm_website_manage",
        "certificates.read" => "rbac.perm_certificates_read",
        "certificates.manage" => "rbac.perm_certificates_manage",
        "databases.read" => "rbac.perm_databases_read",
        "databases.manage" => "rbac.perm_databases_manage",
        "ssh.read" => "rbac.perm_ssh_read",
        "ssh.manage" => "rbac.perm_ssh_manage",
        "servers.read" => "rbac.perm_servers_read",
        "servers.manage" => "rbac.perm_servers_manage",
        "syslog.read" => "rbac.perm_syslog_read",
        "syslog.manage" => "rbac.perm_syslog_manage",
        "agents.read" => "rbac.perm_agents_read",
        "agents.run" => "rbac.perm_agents_run",
        "agents.merge" => "rbac.perm_agents_merge",
        "agents.manage" => "rbac.perm_agents_manage",
        "bots.read" => "rbac.perm_bots_read",
        "bots.manage" => "rbac.perm_bots_manage",
        "bots.run" => "rbac.perm_bots_run",
        "bots.approve" => "rbac.perm_bots_approve",
        "connections.read" => "rbac.perm_connections_read",
        "connections.manage" => "rbac.perm_connections_manage",
        "mail.read" => "rbac.perm_mail_read",
        "mail.write" => "rbac.perm_mail_write",
        "mail.send" => "rbac.perm_mail_send",
        "mail.manage" => "rbac.perm_mail_manage",
        "ftp.read" => "rbac.perm_ftp_read",
        "ftp.manage" => "rbac.perm_ftp_manage",
        "backups.read" => "rbac.perm_backups_read",
        "backups.manage" => "rbac.perm_backups_manage",
        "tasks.manage" => "rbac.perm_tasks_manage",
        "toolbox.read" => "rbac.perm_toolbox_read",
        "toolbox.manage" => "rbac.perm_toolbox_manage",
        other => return other.to_string(),
    };
    nsh_core::t!(key).to_string()
}

fn login_result_label(result: &str) -> String {
    match result {
        "success" => nsh_core::t!("rbac.login_result_success").to_string(),
        "failed" => nsh_core::t!("rbac.login_result_failed").to_string(),
        "locked" => nsh_core::t!("rbac.login_result_locked").to_string(),
        other => other.to_string(),
    }
}

fn login_result_tone(result: &str) -> Tone {
    match result {
        "success" => Tone::Success,
        "failed" => Tone::Danger,
        "locked" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn login_reason_label(reason: &str) -> String {
    match reason {
        "invalid_credentials" => nsh_core::t!("rbac.reason_invalid_credentials").to_string(),
        "too_many_attempts" => nsh_core::t!("rbac.reason_too_many_attempts").to_string(),
        "rate_limited" => nsh_core::t!("rbac.reason_rate_limited").to_string(),
        "totp_required" => nsh_core::t!("rbac.reason_totp_required").to_string(),
        "invalid_totp" => nsh_core::t!("rbac.reason_invalid_totp").to_string(),
        "" => "-".to_string(),
        other => other.to_string(),
    }
}

fn api_key_status_label(status: &str) -> String {
    match status {
        "active" => nsh_core::t!("rbac.api_key_status_active").to_string(),
        "expired" => nsh_core::t!("rbac.api_key_status_expired").to_string(),
        "revoked" => nsh_core::t!("rbac.api_key_status_revoked").to_string(),
        other => other.to_string(),
    }
}

fn api_key_status_tone(status: &str) -> Tone {
    match status {
        "active" => Tone::Success,
        "expired" => Tone::Danger,
        "revoked" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn scopes_summary(scopes: &[String]) -> String {
    if scopes.is_empty() {
        nsh_core::t!("rbac.api_key_scopes_inherit").to_string()
    } else {
        nsh_core::t!("rbac.api_key_scopes_count", count = scopes.len() as u64).to_string()
    }
}

/// Permission codes granted to `role` among the catalog points. `None` means
/// the role is unknown or has no matching catalog entry, so the UI leaves the
/// choice to the backend's validation.
fn scope_codes_for_role(
    role: &str,
    roles: &[RoleItem],
    catalog: &[PermissionPoint],
) -> Option<Vec<String>> {
    let found = roles.iter().find(|item| item.name == role)?;
    let codes: Vec<String> = catalog.iter().map(|point| point.code.clone()).collect();
    if found.permissions.iter().any(|p| p == "*") {
        return Some(codes);
    }
    Some(
        codes
            .into_iter()
            .filter(|code| found.permissions.iter().any(|p| p == code))
            .collect(),
    )
}

fn role_select_items(roles: Signal<Vec<RoleItem>>) -> Vec<SelectItem> {
    let list = roles.get();
    if list.is_empty() {
        return ["admin", "operator", "viewer"]
            .into_iter()
            .map(|name| SelectItem::new(name, role_label(name)))
            .collect();
    }
    list.into_iter()
        .map(|role| {
            let label = role_label(&role.name);
            SelectItem::new(role.name, label)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

fn card_head(title: String, desc: String, actions: View) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(4.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(SharedString::from(title))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(actions),
        )
        .child(
            text(SharedString::from(desc))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

fn alert_view(
    message: Signal<SharedString>,
    is_error: Signal<bool>,
    error: Signal<Option<SharedString>>,
) -> impl IntoElement {
    dynamic(move || {
        if let Some(err) = error.get() {
            return error_state(err);
        }
        let msg = message.get();
        if msg.is_empty() {
            return view();
        }
        inline_alert(msg, move || {
            if is_error.get() {
                Tone::Danger
            } else {
                Tone::Success
            }
        })
    })
}

fn permission_editor(
    catalog: Signal<Vec<PermissionPoint>>,
    selected: Signal<Vec<String>>,
    scope_role: Option<Signal<String>>,
    scope_roles: Option<Signal<Vec<RoleItem>>>,
) -> impl IntoElement {
    dynamic(move || {
        let items = catalog.get();
        let chosen = selected.get();
        if items.is_empty() {
            return loading_state(nsh_core::t!("rbac.loading"));
        }
        let allowed = scope_role
            .zip(scope_roles)
            .and_then(|(role, roles)| scope_codes_for_role(&role.get(), &roles.get(), &items));
        let mut groups: Vec<(String, Vec<PermissionPoint>)> = Vec::new();
        for item in items {
            if let Some((_, list)) = groups.iter_mut().find(|(group, _)| *group == item.group) {
                list.push(item);
            } else {
                groups.push((item.group.clone(), vec![item]));
            }
        }
        let mut col = view().w_full().min_w(px(0.0)).flex_col().gap(px(10.0));
        for (group, points) in groups {
            let mut row = view().flex_row().flex_wrap().items_center().gap(px(12.0));
            for point in points {
                let code = point.code.clone();
                let checked_code = code.clone();
                let is_checked = chosen.iter().any(|p| p == &code);
                let enabled = allowed
                    .as_ref()
                    .is_none_or(|codes| codes.iter().any(|c| c == &code));
                let label = perm_label(&code);
                row = row.child(
                    checkbox()
                        .checked(move || selected.get().iter().any(|p| p == &checked_code))
                        .disabled(!enabled)
                        .disabled_style(|s| s.opacity(0.45))
                        .accessibility_label(label.clone())
                        .on_change(move |next: &bool| {
                            if !enabled {
                                return;
                            }
                            let code = code.clone();
                            selected.update(|list| {
                                if *next {
                                    if !list.iter().any(|p| p == &code) {
                                        list.push(code.clone());
                                        list.sort();
                                    }
                                } else if let Some(pos) = list.iter().position(|p| p == &code) {
                                    list.remove(pos);
                                }
                            });
                        })
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            view()
                                .w(px(14.0))
                                .h(px(14.0))
                                .flex_none()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(move || {
                                    if is_checked {
                                        theme().primary
                                    } else {
                                        theme().border
                                    }
                                })
                                .bg(move || {
                                    if is_checked {
                                        theme().primary
                                    } else {
                                        theme().background
                                    }
                                })
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .child(when(
                                    move || is_checked,
                                    || {
                                        text(nsh_core::t!("files_ui.check"))
                                            .text_size(px(10.0))
                                            .text_color(move || theme().primary_foreground)
                                    },
                                )),
                        )
                        .child(
                            text(SharedString::from(label))
                                .text_size(px(12.0))
                                .text_color(move || {
                                    if is_checked {
                                        theme().primary
                                    } else {
                                        theme().foreground
                                    }
                                }),
                        ),
                );
            }
            col = col.child(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        text(SharedString::from(perm_group_label(&group)))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(row),
            );
        }
        col
    })
}

// ---------------------------------------------------------------------------
// Roles
// ---------------------------------------------------------------------------

fn roles_header() -> impl IntoElement {
    table_header().child(
        table_row()
            .h(px(34.0))
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(move || theme().border)
            .bg(move || theme().background)
            .child(
                table_head()
                    .flex_1()
                    .min_w(px(180.0))
                    .child(th(nsh_core::t!("rbac.roles_field_name"))),
            )
            .child(
                table_head()
                    .flex_1()
                    .min_w(px(160.0))
                    .child(th(nsh_core::t!("rbac.roles_field_desc"))),
            )
            .child(table_head().flex_none()),
    )
}

fn role_row(
    state: &RolesCardState,
    on_delete: Rc<dyn Fn(RoleItem)>,
    role: RoleItem,
) -> impl IntoElement {
    let name = role.name.clone();
    let description = if role.description.trim().is_empty() {
        nsh_core::t!("rbac.roles_no_desc").to_string()
    } else {
        role.description.clone()
    };
    let builtin = role.builtin;
    let perm_count = role.permissions.len() as u64;
    let all_perms = role.permissions.iter().any(|p| p == "*");
    let user_count = role.user_count;
    let busy = state.busy;
    let on_edit = state.on_open_edit.clone();
    let on_copy = state.on_open_copy.clone();
    let role_for_edit = role.clone();
    let role_for_copy = role.clone();
    let role_for_delete = role;

    let perm_badge = if all_perms {
        nsh_core::t!("rbac.roles_all_perms").to_string()
    } else {
        nsh_core::t!("rbac.roles_perm_count", count = perm_count).to_string()
    };

    let mut actions = action_group();
    if !builtin {
        actions = actions.child(button_secondary_state(
            nsh_core::t!("rbac.roles_edit"),
            move || busy.get(),
            move || {
                let f = on_edit.clone();
                f(role_for_edit.clone());
            },
        ));
    }
    actions = actions.child(button_secondary_state(
        nsh_core::t!("rbac.roles_copy"),
        move || busy.get(),
        move || {
            let f = on_copy.clone();
            f(role_for_copy.clone());
        },
    ));
    if !builtin {
        let request_delete = on_delete.clone();
        actions = actions.child(button_danger_outline(
            nsh_core::t!("rbac.roles_delete"),
            move || busy.get(),
            move || request_delete(role_for_delete.clone()),
        ));
    }

    table_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            table_cell()
                .flex_1()
                .min_w(px(180.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    avatar()
                        .size(px(22.0))
                        .rounded(px(6.0))
                        .overflow_hidden()
                        .name(name.clone())
                        .accessibility_label("")
                        .fallback_class("flex items-center justify-center text-[10px] font-medium")
                        .fallback_style(|s| {
                            s.bg(move || theme().primary.opacity(0.12))
                                .text_color(move || theme().primary)
                        }),
                )
                .child(
                    text(SharedString::from(name))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(when(
                    move || builtin,
                    move || status_badge(nsh_core::t!("rbac.roles_builtin"), || Tone::Info),
                ))
                .child(when(
                    move || !builtin,
                    || status_badge(t!("platform3_rbac_custom_role"), || Tone::Info),
                ))
                .child(status_badge(perm_badge, || Tone::Info))
                .child(status_badge(
                    SharedString::from(
                        nsh_core::t!("rbac.roles_user_count", count = user_count).to_string(),
                    ),
                    || Tone::Muted,
                )),
        )
        .child(
            table_cell().flex_1().min_w(px(160.0)).child(
                text(SharedString::from(description))
                    .max_w_full()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            ),
        )
        .child(table_cell().flex_none().child(actions))
}

/// 删除角色：原生 alert_dialog 承接确认，只有明确选择删除才发请求。
fn request_role_delete(state: &RolesCardState, pending: Signal<Option<i64>>, role: RoleItem) {
    if state.busy.get_untracked() || pending.with_untracked(Option::is_some) {
        return;
    }
    let id = role.id;
    let shown = alert_dialog()
        .title(nsh_core::t!("monitor.delete_confirm_title"))
        .description(nsh_core::t!(
            "platform5_role_delete_scope",
            name = role.name.clone()
        ))
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .destructive("delete", nsh_core::t!("monitor.delete_confirm_btn"))
        .close_on_escape(true)
        .show();
    pending.set(Some(id));
    let on_delete = state.on_delete.clone();
    spawn(async move {
        let reply = shown.await;
        pending.set(None);
        if reply.is_ok_and(|answer| answer.action.as_deref() == Some("delete")) {
            on_delete(id);
        }
    });
}

fn role_modal(state: RolesCardState) -> impl IntoElement {
    let editing_id = state.editing_id;
    let editing = editing_id.get().is_some();
    let title = if editing {
        nsh_core::t!("rbac.roles_edit_title")
    } else {
        nsh_core::t!("rbac.roles_new_title")
    };
    let (badge_label, badge_tone) = if editing {
        (nsh_core::t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (nsh_core::t!("dlginfra_badge_create"), Tone::Info)
    };
    let cancel = state.on_close_modal.clone();
    let busy = state.busy;
    let on_save = state.on_save.clone();
    let close_confirm = Rc::new(move || {
        if !busy.get_untracked() {
            cancel();
        }
    });
    let cancel_btn = close_confirm.clone();
    let review_save: Rc<dyn Fn()> = Rc::new(move || {
        if busy.get_untracked() {
            return;
        }
        let shown = alert_dialog()
            .title(nsh_core::t!("platform3_rbac_save_role_title"))
            .description(nsh_core::t!("rbac.roles_edit_hint"))
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .action("save", nsh_core::t!("rbac.save"))
            .close_on_escape(true)
            .show();
        let save = on_save.clone();
        spawn(async move {
            if shown
                .await
                .is_ok_and(|answer| answer.action.as_deref() == Some("save"))
            {
                save();
            }
        });
    });
    let submit_name = review_save.clone();
    let submit_desc = review_save.clone();
    let name = state.form_name;
    let desc = state.form_desc;
    let perms = state.form_perms;
    let catalog = state.catalog;
    let message = state.message;
    let is_error = state.is_error;
    let error = state.error;

    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(alert_view(message, is_error, error))
        .child(dynamic(move || {
            editing_id
                .get()
                .map(|_| inline_alert(nsh_core::t!("rbac.roles_edit_hint"), || Tone::Info))
        }))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("rbac.roles_field_name"),
                    text_field(
                        nsh_core::t!("rbac.roles_name_placeholder"),
                        name,
                        move |value| name.set(value),
                    )
                    .on_submit(move |_: &str| submit_name()),
                    Some(nsh_core::t!("rbac.roles_name_hint").to_string()),
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("rbac.roles_field_desc"),
                    text_field(
                        nsh_core::t!("rbac.roles_desc_placeholder"),
                        desc,
                        move |value| desc.set(value),
                    )
                    .on_submit(move |_: &str| submit_desc()),
                    None,
                ))),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(6.0))
                .child(
                    text(nsh_core::t!("rbac.roles_field_perms"))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(nsh_core::t!("rbac.roles_perms_hint"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(permission_editor(catalog, perms, None, None)),
        );

    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || busy.get(),
            move || cancel_btn(),
        ))
        .child(button_primary_state(
            move || {
                if busy.get() {
                    nsh_core::t!("rbac.saving")
                } else {
                    nsh_core::t!("rbac.save")
                }
            },
            move || busy.get(),
            move || review_save(),
        ));
    modal_frame(
        ModalFrame::new(title, 680.0, close_confirm, body)
            .badge(badge_label, badge_tone)
            .subtitle(nsh_core::t!("platform3_rbac_role_dialog_desc"))
            .footer(footer),
    )
}

pub fn roles_card(state: &RolesCardState) -> View {
    let items = state.items;
    let loading = state.loading;
    let error = state.error;
    let message = state.message;
    let is_error = state.is_error;
    let busy = state.busy;
    let on_load = state.on_load.clone();
    let on_open_create = state.on_open_create.clone();
    let on_open_create_empty = state.on_open_create.clone();
    let rows_state = state.clone();
    let modal_state = state.clone();
    let pending_delete = signal(None::<i64>);
    let request_delete: Rc<dyn Fn(RoleItem)> = {
        let delete_state = state.clone();
        Rc::new(move |role| request_role_delete(&delete_state, pending_delete, role))
    };

    let card_view = card()
        .child(card_head(
            nsh_core::t!("rbac.roles_title").to_string(),
            nsh_core::t!("rbac.roles_desc").to_string(),
            action_group()
                .child(button_secondary_state(
                    working_label(nsh_core::t!("rbac.refresh"), move || loading.get()),
                    move || loading.get(),
                    move || on_load(),
                ))
                .child(button_primary_state(
                    nsh_core::t!("rbac.roles_new"),
                    move || busy.get(),
                    move || on_open_create(),
                )),
        ))
        .child(dynamic(move || {
            let list = items.get();
            if list.is_empty() {
                return view();
            }
            let total = list.len() as u64;
            let builtin = list.iter().filter(|role| role.builtin).count() as u64;
            let custom = total.saturating_sub(builtin);
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    avatar_group()
                        .limit(3)
                        .accessibility_label(nsh_core::t!("rbac.roles_title"))
                        .children(list.clone().into_iter().map(|role| {
                            avatar()
                                .size(px(22.0))
                                .rounded(px(6.0))
                                .overflow_hidden()
                                .name(role.name)
                                .accessibility_label("")
                                .fallback_class(
                                    "flex items-center justify-center text-[10px] font-medium",
                                )
                                .fallback_style(|s| {
                                    s.bg(move || theme().primary.opacity(0.12))
                                        .text_color(move || theme().primary)
                                })
                        }))
                        .overflow_class(
                            "flex items-center justify-center size-[22px] rounded-[6px] text-[10px] font-medium",
                        )
                        .overflow_style(|s| {
                            s.bg(move || theme().muted.opacity(0.45))
                                .text_color(move || theme().muted_foreground)
                        })
                        .overflow(text(format!("+{}", total.saturating_sub(3))))
                        .flex_row()
                        .items_center()
                        .gap(px(4.0)),
                )
                .child(status_badge(
                    nsh_core::t!("platform2_ui.rbac_roles_total", count = total),
                    || Tone::Info,
                ))
                .child(status_badge(
                    nsh_core::t!("platform2_ui.rbac_roles_builtin", count = builtin),
                    || Tone::Info,
                ))
                .child(status_badge(
                    nsh_core::t!("platform2_ui.rbac_roles_custom", count = custom),
                    || Tone::Info,
                ))
        }))
        .child(alert_view(message, is_error, error))
        .child(dynamic(move || {
            if loading.get() && items.get().is_empty() {
                return loading_state(nsh_core::t!("rbac.loading"));
            }
            let list = items.get();
            if list.is_empty() {
                if error.with(Option::is_some) {
                    return view();
                }
                let open = on_open_create_empty.clone();
                return empty_state(
                    nsh_core::t!("rbac.roles_empty"),
                    Some(nsh_core::t!("rbac.roles_empty_desc").to_string()),
                    Some(
                        button_primary_state(
                            nsh_core::t!("rbac.roles_new"),
                            move || busy.get(),
                            move || open(),
                        )
                        .into_element(),
                    ),
                );
            }
            let mut rows = table_body();
            for role in list {
                rows = rows.child(role_row(&rows_state, request_delete.clone(), role));
            }
            view().w_full().min_w(px(0.0)).child(
                table()
                    .w_full()
                    .accessibility_label(t!("rbac.roles_title"))
                    .child(roles_header())
                    .child(rows),
            )
        }));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(card_view)
        .child(when(
            move || modal_state.modal_open.get(),
            move || role_modal(modal_state.clone()),
        ))
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

fn api_keys_header() -> impl IntoElement {
    table_header().child(
        table_row()
            .h(px(34.0))
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(move || theme().border)
            .bg(move || theme().background)
            .child(
                table_head()
                    .flex_1()
                    .min_w(px(200.0))
                    .child(th(nsh_core::t!("rbac.api_key_field_name"))),
            )
            .child(
                table_head()
                    .flex_1()
                    .min_w(px(200.0))
                    .child(th(nsh_core::t!("rbac.api_key_meta_label"))),
            )
            .child(table_head().flex_none()),
    )
}

/// 吊销 / 删除密钥：原生 alert_dialog 承接确认，只有明确确认才发请求。
fn request_api_key_confirm(state: &ApiKeysCardState, pending: Signal<bool>, action: ApiKeyConfirm) {
    if state.busy.get_untracked() || pending.get_untracked() {
        return;
    }
    let (title, desc, confirm_label) = match &action {
        ApiKeyConfirm::Revoke(item) => (
            nsh_core::t!("rbac.api_key_revoke_title"),
            nsh_core::t!("rbac.api_key_revoke_desc", name = item.name.clone()),
            nsh_core::t!("rbac.api_key_revoke_confirm"),
        ),
        ApiKeyConfirm::Delete(item) => (
            nsh_core::t!("rbac.api_key_delete_title"),
            nsh_core::t!("rbac.api_key_delete_desc", name = item.name.clone()),
            nsh_core::t!("rbac.api_key_delete_confirm"),
        ),
    };
    let shown = alert_dialog()
        .title(title)
        .description(desc)
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .destructive("confirm", confirm_label)
        .close_on_escape(true)
        .show();
    pending.set(true);
    let request = state.on_request_confirm.clone();
    let confirm = state.on_confirm_action.clone();
    let cancel = state.on_cancel_confirm.clone();
    spawn(async move {
        let reply = shown.await;
        pending.set(false);
        if reply.is_ok_and(|answer| answer.action.as_deref() == Some("confirm")) {
            request(action);
            confirm();
        } else {
            cancel();
        }
    });
}

fn api_key_row(
    state: &ApiKeysCardState,
    pending: Signal<bool>,
    item: ApiKeyItem,
) -> impl IntoElement {
    let name = item.name.clone();
    let prefix = item.key_prefix.clone();
    let role = role_label(&item.role);
    let scopes = scopes_summary(&item.scopes);
    let status = item.status.clone();
    let status_label = api_key_status_label(&status);
    let status_tone = api_key_status_tone(&status);
    let created = item.created_at.format();
    let expires = match &item.expires_at {
        Some(time) => time.format(),
        None => nsh_core::t!("rbac.api_key_never_expires").to_string(),
    };
    let last_used = match &item.last_used_at {
        Some(time) => time.format(),
        None => nsh_core::t!("rbac.api_key_never_used").to_string(),
    };
    let busy = state.busy;
    let row_state = state.clone();
    let action = if status == "revoked" {
        ApiKeyConfirm::Delete(item)
    } else {
        ApiKeyConfirm::Revoke(item)
    };
    let label = match &action {
        ApiKeyConfirm::Revoke(_) => nsh_core::t!("rbac.api_key_revoke"),
        ApiKeyConfirm::Delete(_) => nsh_core::t!("rbac.api_key_delete"),
    };
    let actions = action_group().child(button_danger_outline(
        label,
        move || busy.get(),
        move || request_api_key_confirm(&row_state, pending, action.clone()),
    ));

    table_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            table_cell()
                .flex_1()
                .min_w(px(200.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(SharedString::from(name))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(copyable_value(prefix, &nsh_core::t!("rbac.api_key_prefix")))
                .child(status_badge(SharedString::from(status_label), move || {
                    status_tone
                }))
                .child(status_badge(SharedString::from(role), || Tone::Info))
                .child(status_badge(scopes, || Tone::Info)),
        )
        .child(
            table_cell().flex_1().min_w(px(200.0)).child(
                text(SharedString::from(nsh_core::t!(
                    "rbac.api_key_meta",
                    created = created,
                    expires = expires,
                    last_used = last_used
                )))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
            ),
        )
        .child(table_cell().flex_none().child(actions))
}

fn api_key_create_modal(state: ApiKeysCardState) -> impl IntoElement {
    let close = state.on_close_create.clone();
    let busy = state.busy;
    let on_close = Rc::new(move || {
        if !busy.get_untracked() {
            close();
        }
    });
    let cancel = on_close.clone();
    let name = state.form_name;
    let role = state.form_role;
    let scopes = state.form_scopes;
    let expiry_days = state.form_expiry_days;
    let catalog = state.catalog;
    let roles_sig = state.roles;
    let create = state.on_create.clone();
    let submit = move || {
        if !busy.get_untracked() {
            create();
        }
    };
    let submit_name = submit.clone();
    let submit_expiry = submit.clone();
    let role_items = role_select_items(roles_sig);
    let message = state.message;
    let is_error = state.is_error;
    let error = state.error;

    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(alert_view(message, is_error, error))
        .child(inline_alert(
            nsh_core::t!("rbac.api_key_create_warning"),
            || Tone::Warning,
        ))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("rbac.api_key_field_name"),
                    text_field(
                        nsh_core::t!("rbac.api_key_name_placeholder"),
                        name,
                        move |value| name.set(value),
                    )
                    .on_submit(move |_: &str| submit_name()),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("rbac.api_key_field_expiry"),
                    text_field(
                        nsh_core::t!("rbac.api_key_expiry_placeholder"),
                        expiry_days,
                        move |value| expiry_days.set(value),
                    )
                    .on_submit(move |_: &str| submit_expiry()),
                    Some(nsh_core::t!("rbac.api_key_expiry_hint").to_string()),
                ))),
        )
        .child(form_grid().child(form_cell(choice_field(
            nsh_core::t!("rbac.api_key_field_role"),
            role,
            role_items,
            move || busy.get(),
            move |next_role| {
                let allowed = scope_codes_for_role(
                    &next_role,
                    &roles_sig.get_untracked(),
                    &catalog.get_untracked(),
                );
                if let Some(allowed) = allowed {
                    scopes.update(|list| {
                        list.retain(|code| allowed.iter().any(|permitted| permitted == code));
                    });
                }
            },
        ))))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(6.0))
                .child(
                    text(nsh_core::t!("rbac.api_key_field_scopes"))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(nsh_core::t!("rbac.api_key_scopes_hint"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(permission_editor(
                    catalog,
                    scopes,
                    Some(role),
                    Some(roles_sig),
                )),
        );

    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || busy.get(),
            move || cancel(),
        ))
        .child(button_primary_state(
            move || {
                if busy.get() {
                    nsh_core::t!("rbac.saving")
                } else {
                    nsh_core::t!("rbac.api_key_create")
                }
            },
            move || busy.get(),
            submit,
        ));
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("rbac.api_key_create_title"),
            680.0,
            on_close,
            body,
        )
        .badge(nsh_core::t!("dlginfra_badge_create"), Tone::Info)
        .subtitle(nsh_core::t!("platform3_rbac_apikey_create_desc"))
        .footer(footer),
    )
}

fn api_key_created_modal(state: ApiKeysCardState) -> impl IntoElement {
    let on_close = state.on_dismiss_created.clone();
    let close = on_close.clone();
    let created = state.created;
    let body = view().w_full().min_w(px(0.0)).child(dynamic(move || {
        let Some(item) = created.get() else {
            return view();
        };
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(inline_alert(
                nsh_core::t!("rbac.api_key_once_warning"),
                || Tone::Warning,
            ))
            .child(field_group(
                nsh_core::t!("rbac.api_key_plaintext"),
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().muted)
                    .child(
                        text(SharedString::from(item.key.clone()))
                            .font_family(crate::ui::mono_font)
                            .text_size(px(13.0))
                            .text_color(move || theme().foreground),
                    ),
                Some(nsh_core::t!("rbac.api_key_plaintext_hint").to_string()),
            ))
            .child(field_group(
                nsh_core::t!("rbac.api_key_prefix"),
                copyable_value(item.key_prefix, &nsh_core::t!("rbac.api_key_prefix")),
                None,
            ))
            .child(kv_row(
                nsh_core::t!("rbac.api_key_field_role"),
                SharedString::from(role_label(&item.role)),
            ))
    }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_primary_state(
            nsh_core::t!("rbac.api_key_saved_close"),
            || false,
            move || close(),
        ));
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("rbac.api_key_created_title"),
            560.0,
            on_close,
            body,
        )
        .badge(nsh_core::t!("dlgplat_badge_success"), Tone::Success)
        .subtitle(nsh_core::t!("platform3_rbac_apikey_created_desc"))
        .footer(footer),
    )
}

pub fn api_keys_card(state: &ApiKeysCardState) -> View {
    let items = state.items;
    let loading = state.loading;
    let error = state.error;
    let message = state.message;
    let is_error = state.is_error;
    let busy = state.busy;
    let on_load = state.on_load.clone();
    let on_open_create = state.on_open_create.clone();
    let on_open_create_empty = state.on_open_create.clone();
    let rows_state = state.clone();
    let modal_state = state.clone();
    let pending_confirm = signal(false);

    let card_view = card()
        .child(card_head(
            nsh_core::t!("rbac.api_keys_title").to_string(),
            nsh_core::t!("rbac.api_keys_desc").to_string(),
            action_group()
                .child(button_secondary_state(
                    working_label(nsh_core::t!("rbac.refresh"), move || loading.get()),
                    move || loading.get(),
                    move || on_load(),
                ))
                .child(button_primary_state(
                    nsh_core::t!("rbac.api_keys_new"),
                    move || busy.get(),
                    move || on_open_create(),
                )),
        ))
        .child(dynamic(move || {
            let list = items.get();
            if list.is_empty() {
                return view();
            }
            let active = list.iter().filter(|item| item.status == "active").count() as u64;
            let expired = list.iter().filter(|item| item.status == "expired").count() as u64;
            let revoked = list.iter().filter(|item| item.status == "revoked").count() as u64;
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(
                    nsh_core::t!("platform2_ui.rbac_api_keys_active", count = active),
                    || Tone::Success,
                ))
                .child(status_badge(
                    nsh_core::t!("platform2_ui.rbac_api_keys_expired", count = expired),
                    || Tone::Danger,
                ))
                .child(status_badge(
                    nsh_core::t!("platform2_ui.rbac_api_keys_revoked", count = revoked),
                    || Tone::Danger,
                ))
        }))
        .child(alert_view(message, is_error, error))
        .child(dynamic(move || {
            if loading.get() && items.get().is_empty() {
                return loading_state(nsh_core::t!("rbac.loading"));
            }
            let list = items.get();
            if list.is_empty() {
                if error.with(Option::is_some) {
                    return view();
                }
                let open = on_open_create_empty.clone();
                return empty_state(
                    nsh_core::t!("rbac.api_keys_empty"),
                    Some(nsh_core::t!("rbac.api_keys_empty_desc").to_string()),
                    Some(
                        button_primary_state(
                            nsh_core::t!("rbac.api_keys_new"),
                            move || busy.get(),
                            move || open(),
                        )
                        .into_element(),
                    ),
                );
            }
            let mut rows = table_body();
            for item in list {
                rows = rows.child(api_key_row(&rows_state, pending_confirm, item));
            }
            view().w_full().min_w(px(0.0)).child(
                table()
                    .w_full()
                    .accessibility_label(t!("rbac.api_keys_title"))
                    .child(api_keys_header())
                    .child(rows),
            )
        }));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(card_view)
        .child(dynamic(move || {
            if modal_state.create_open.get() {
                Some(api_key_create_modal(modal_state.clone()).into_element())
            } else if modal_state.created.get().is_some() {
                Some(api_key_created_modal(modal_state.clone()).into_element())
            } else {
                None
            }
        }))
}

// ---------------------------------------------------------------------------
// Login logs
// ---------------------------------------------------------------------------

/// 过滤项：原生 `toggle()`，选中态用主题主色。
fn filter_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ToggleElement {
    toggle()
        .pressed(selected)
        .on_change(move |_: &bool| on_press())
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

fn login_log_row(item: LoginLogItem) -> impl IntoElement {
    let created = item.created_at.format();
    let result_label = login_result_label(&item.result);
    let result_tone = login_result_tone(&item.result);
    let username = if item.username.is_empty() {
        "-".to_string()
    } else {
        item.username
    };
    let reason = login_reason_label(&item.reason);
    let agent = if item.user_agent.trim().is_empty() {
        "-".to_string()
    } else {
        item.user_agent
    };
    table_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            table_cell()
                .w(px(150.0))
                .flex_none()
                .child(td(SharedString::from(created))),
        )
        .child(
            table_cell()
                .w(px(100.0))
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    avatar()
                        .size(px(22.0))
                        .rounded(px(11.0))
                        .overflow_hidden()
                        .name(username.clone())
                        .accessibility_label("")
                        .fallback_class("flex items-center justify-center text-[10px] font-medium")
                        .fallback_style(|s| {
                            s.bg(move || theme().muted.opacity(0.45))
                                .text_color(move || theme().foreground)
                        }),
                )
                .child(td(SharedString::from(username))),
        )
        .child(table_cell().w(px(146.0)).flex_none().child(copyable_value(
            item.ip,
            &nsh_core::t!("platform5_ip_address"),
        )))
        .child(
            table_cell()
                .w(px(80.0))
                .flex_none()
                .child(status_badge(SharedString::from(result_label), move || {
                    result_tone
                })),
        )
        .child(
            table_cell().w(px(140.0)).flex_none().child(
                text(SharedString::from(reason.clone()))
                    .max_w_full()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
                    .tooltip(text(SharedString::from(reason))),
            ),
        )
        .child(
            table_cell().flex_1().min_w(px(160.0)).child(
                text(SharedString::from(agent.clone()))
                    .max_w_full()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
                    .tooltip(text(SharedString::from(agent))),
            ),
        )
}

pub fn login_logs_card(state: &LoginLogsCardState) -> View {
    let items = state.items;
    let total = state.total;
    let page = state.page;
    let page_size = state.page_size;
    let loading = state.loading;
    let error = state.error;
    let result = state.filter_result;
    let ip = state.filter_ip;
    let range = state.filter_range;
    let on_load = state.on_load.clone();
    let on_page = state.on_page.clone();

    let result_loader = on_load.clone();
    let range_loader = on_load.clone();
    let search_loader = on_load.clone();
    let refresh_loader = on_load.clone();
    let empty_loader = on_load.clone();
    let page_loader = on_page.clone();

    let total_pages = move || {
        let size = page_size.get().max(1);
        total.get().div_ceil(size).max(1)
    };

    let mut result_tabs = toggle_group()
        .axis(Some(nsh_core::geometry::Axis::Horizontal))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0));
    for (value, key) in [
        ("", "rbac.login_result_all"),
        ("success", "rbac.login_result_success"),
        ("failed", "rbac.login_result_failed"),
        ("locked", "rbac.login_result_locked"),
    ] {
        let loader = result_loader.clone();
        result_tabs = result_tabs.child(filter_tab(
            nsh_core::t!(key).to_string(),
            move || result.get() == value,
            move || {
                result.set(value.to_string());
                loader();
            },
        ));
    }

    let mut range_tabs = toggle_group()
        .axis(Some(nsh_core::geometry::Axis::Horizontal))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0));
    for (value, key) in [
        ("", "rbac.login_range_all"),
        ("1h", "rbac.login_range_1h"),
        ("24h", "rbac.login_range_24h"),
        ("7d", "rbac.login_range_7d"),
        ("30d", "rbac.login_range_30d"),
    ] {
        let loader = range_loader.clone();
        range_tabs = range_tabs.child(filter_tab(
            nsh_core::t!(key).to_string(),
            move || range.get() == value,
            move || {
                range.set(value.to_string());
                loader();
            },
        ));
    }

    let header = table_header().child(
        table_row()
            .h(px(34.0))
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(move || theme().border)
            .bg(move || theme().background)
            .child(
                table_head()
                    .w(px(150.0))
                    .flex_none()
                    .child(th(nsh_core::t!("rbac.col_time"))),
            )
            .child(
                table_head()
                    .w(px(100.0))
                    .flex_none()
                    .child(th(nsh_core::t!("rbac.col_username"))),
            )
            .child(
                table_head()
                    .w(px(146.0))
                    .flex_none()
                    .child(th(nsh_core::t!("rbac.col_ip"))),
            )
            .child(
                table_head()
                    .w(px(80.0))
                    .flex_none()
                    .child(th(nsh_core::t!("rbac.col_result"))),
            )
            .child(
                table_head()
                    .w(px(140.0))
                    .flex_none()
                    .child(th(nsh_core::t!("rbac.col_reason"))),
            )
            .child(
                table_head()
                    .flex_1()
                    .min_w(px(160.0))
                    .child(th(nsh_core::t!("rbac.col_user_agent"))),
            ),
    );

    let table_panel_view = table_panel()
        .child(
            table()
                .w_full()
                .accessibility_label(t!("rbac.login_logs_title"))
                .child(header)
                .child(dynamic(move || {
                    let list = items.get();
                    let mut body = table_body();
                    for item in list {
                        body = body.child(login_log_row(item));
                    }
                    body
                })),
        )
        .child(when(
            move || loading.get() && items.get().is_empty(),
            move || loading_state(nsh_core::t!("rbac.loading")),
        ))
        .child(when(
            move || !loading.get() && items.get().is_empty() && error.get().is_none(),
            move || {
                let filtered = result.with(|v| !v.is_empty())
                    || ip.with(|v| !v.trim().is_empty())
                    || range.with(|v| !v.is_empty());
                let action = if filtered {
                    let reload = empty_loader.clone();
                    button_secondary(t!("platform3_rbac_clear_filters"), move || {
                        result.set(String::new());
                        ip.set(String::new());
                        range.set(String::new());
                        reload();
                    })
                    .into_element()
                } else {
                    let reload = empty_loader.clone();
                    button_secondary(t!("common.refresh"), move || reload()).into_element()
                };
                empty_state(
                    nsh_core::t!("rbac.login_logs_empty"),
                    Some(nsh_core::t!("rbac.login_logs_empty_desc").to_string()),
                    Some(action),
                )
            },
        ));
    let table_scroll = scroll()
        .horizontal()
        .w_full()
        .min_w(px(0.0))
        .child(view().w_full().min_w(px(720.0)).child(table_panel_view));

    card()
        .w_full()
        .child(card_head(
            nsh_core::t!("rbac.login_logs_title").to_string(),
            nsh_core::t!("rbac.login_logs_desc").to_string(),
            action_group().child(button_secondary_state(
                working_label(t!("common.refresh"), move || loading.get()),
                move || loading.get(),
                move || refresh_loader(),
            )),
        ))
        .child(dynamic(move || {
            let count = total.get();
            if count == 0 {
                return view();
            }
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(
                    nsh_core::t!("rbac.login_logs_total", total = count),
                    || Tone::Info,
                ))
        }))
        .child(toolbar(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(result_tabs)
                .child(range_tabs)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(
                            view().w(px(180.0)).min_w(px(140.0)).child(
                                text_field(
                                    nsh_core::t!("rbac.login_ip_placeholder"),
                                    ip,
                                    move |value| ip.set(value),
                                )
                                .on_submit({
                                    let submit = search_loader.clone();
                                    move |_: &str| submit()
                                }),
                            ),
                        )
                        .child(button_secondary_state(
                            nsh_core::t!("rbac.login_search"),
                            move || loading.get(),
                            move || search_loader(),
                        )),
                ),
            view(),
        ))
        .child(when(
            move || error.get().is_some(),
            move || error_state(move || error.get().map(|s| s.to_string()).unwrap_or_default()),
        ))
        .child(table_scroll)
        .child(
            pagination()
                .compact(false)
                .visible_pages(5)
                .page(move || page.get().max(1) as u32)
                .total_pages(move || total_pages() as u32)
                .disabled(move || loading.get())
                .accessibility_label(t!("rbac.login_logs_title"))
                .previous_accessibility_label(t!("audit.prev"))
                .next_accessibility_label(t!("audit.next"))
                .item_class(
                    "flex items-center justify-center h-6 min-w-6 rounded-md px-1.5 text-xs text-foreground hover:bg-accent focus:bg-accent selected:bg-muted disabled:opacity-40",
                )
                .on_change(move |next: &u32| page_loader(*next as u64))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(move || {
                        nsh_core::t!("audit.page_info", page = page.get(), pages = total_pages())
                    })
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    use nsh_core::{
        ApproxTextEngine, Command, Core, EventPayload, MountItem, NodeId, PayloadValue, ROOT_ID,
        element::Root, platform::Os,
    };

    fn dialog_command(items: &[MountItem]) -> Option<(u32, nsh_core::AlertDialogRequest)> {
        items.iter().rev().find_map(|item| match item {
            MountItem::Command {
                command: Command::Dialog(request),
                ..
            } => Some((request.id, (**request).clone())),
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
        let mut items = core.commit().map(|batch| batch.items).unwrap_or_default();
        loop {
            core.run_component_tasks();
            let Some(batch) = core.commit() else {
                break;
            };
            if batch.items.is_empty() {
                break;
            }
            items.extend(batch.items);
        }
        items
    }

    type RolesStateFixture = (RolesCardState, Rc<Cell<Option<i64>>>, Rc<Cell<usize>>);

    fn test_roles_state() -> RolesStateFixture {
        let deleted = Rc::new(Cell::new(None));
        let saved = Rc::new(Cell::new(0));
        let deleted_cb = deleted.clone();
        let saved_cb = saved.clone();
        let message = signal(SharedString::from(""));
        let is_error = signal(false);
        let modal_open = signal(false);
        let state = RolesCardState {
            items: signal(vec![RoleItem {
                id: 42,
                name: "dev-team".to_string(),
                description: "Developers".to_string(),
                permissions: vec!["system.read".to_string()],
                builtin: false,
                user_count: 2,
            }]),
            catalog: signal(vec![
                PermissionPoint {
                    code: "system.read".to_string(),
                    group: "system".to_string(),
                },
                PermissionPoint {
                    code: "agents.run".to_string(),
                    group: "agents".to_string(),
                },
            ]),
            loading: signal(false),
            error: signal(None),
            message,
            is_error,
            busy: signal(false),
            modal_open,
            editing_id: signal(None),
            form_name: signal(String::new()),
            form_desc: signal(String::new()),
            form_perms: signal(Vec::new()),
            on_load: Rc::new(|| {}),
            on_open_create: Rc::new(move || modal_open.set(true)),
            on_open_edit: Rc::new(|_| {}),
            on_open_copy: Rc::new(|_| {}),
            on_close_modal: Rc::new(|| {}),
            on_save: Rc::new(move || saved_cb.set(saved_cb.get() + 1)),
            on_delete: Rc::new(move |id| {
                deleted_cb.set(Some(id));
                is_error.set(true);
                message.set("角色仍分配给用户".into());
            }),
        };
        (state, deleted, saved)
    }

    fn has_text(items: &[MountItem], needle: &str) -> bool {
        items.iter().any(|item| match item {
            MountItem::Text { text, .. } => text.text.contains(needle),
            _ => false,
        })
    }

    fn node_for(items: &[MountItem], label: &str) -> NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text == label => Some(*id),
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

    thread_local! {
        static ROLE_DELETED: std::cell::RefCell<Option<Rc<Cell<Option<i64>>>>> =
            const { std::cell::RefCell::new(None) };
        static ROLE_LABELS: std::cell::RefCell<Option<(String, String, String)>> =
            const { std::cell::RefCell::new(None) };
    }

    #[component]
    fn RoleCardSurface() -> impl IntoElement {
        let (state, deleted, _saved) = test_roles_state();
        ROLE_DELETED.with(|cell| *cell.borrow_mut() = Some(deleted));
        ROLE_LABELS.with(|cell| {
            *cell.borrow_mut() = Some((
                nsh_core::t!("rbac.roles_delete").to_string(),
                nsh_core::t!("monitor.delete_confirm_title").to_string(),
                nsh_core::t!("monitor.delete_confirm_btn").to_string(),
            ))
        });
        roles_card(&state)
    }

    #[test]
    fn role_delete_requires_explicit_confirmation() {
        let size = Size::new(Points(1280.), Points(800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<RoleCardSurface>(|| ()));
        let init = core.commit().unwrap().items;
        let labels = || ROLE_LABELS.with(|cell| cell.borrow().clone().unwrap());
        let (delete_label, confirm_title, confirm_btn) = labels();
        assert!(has_text(&init, "dev-team"));
        assert!(dialog_command(&init).is_none());

        let deleted = || ROLE_DELETED.with(|cell| cell.borrow().clone().unwrap().get());
        let after_click = press(&mut core, &init, &delete_label);
        assert_eq!(deleted(), None, "delete must not fire before confirmation");
        let (dialog_id, request) = dialog_command(&after_click).expect("role deletion dialog");
        assert_eq!(request.title.as_deref(), Some(confirm_title.as_str()));
        assert!(request.message.is_some());
        assert!(request.buttons.iter().any(|btn| btn.text == confirm_btn));

        // 取消与关闭都不删除。
        answer_dialog(&mut core, dialog_id, 0);
        assert_eq!(deleted(), None);
        let reopened = press(&mut core, &init, &delete_label);
        let (dialog_id, _) = dialog_command(&reopened).expect("role deletion dialog again");
        answer_dialog(&mut core, dialog_id, -1);
        assert_eq!(deleted(), None);

        // 明确确认之后才删除，失败信息留在卡片上。
        let reopened = press(&mut core, &init, &delete_label);
        let (dialog_id, _) = dialog_command(&reopened).expect("role deletion dialog again");
        let after_confirm = answer_dialog(&mut core, dialog_id, 1);
        assert_eq!(deleted(), Some(42));
        assert!(has_text(&after_confirm, "角色仍分配给用户"));
    }

    #[component]
    fn RoleEditSurface() -> impl IntoElement {
        let (state, _, saved) = test_roles_state();
        state.form_name.set("ops-team".into());
        state.modal_open.set(true);
        ROLE_SAVE_CALLS.with(|slot| *slot.borrow_mut() = Some(saved));
        ROLE_SAVE_TITLE.with(|slot| {
            *slot.borrow_mut() = nsh_core::t!("platform3_rbac_save_role_title").to_string();
        });
        roles_card(&state)
    }

    thread_local! {
        static ROLE_SAVE_CALLS: std::cell::RefCell<Option<Rc<Cell<usize>>>> = const { std::cell::RefCell::new(None) };
        static ROLE_SAVE_TITLE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }

    #[test]
    fn enter_opens_role_save_review_without_saving() {
        let size = Size::new(Points(1280.), Points(800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<RoleEditSurface>(|| ()));
        let initial = core.commit().unwrap().items;
        let input = initial
            .iter()
            .find_map(|item| match item {
                MountItem::Events { id, events } if events.contains(EventKind::SubmitEditing) => {
                    Some(*id)
                }
                _ => None,
            })
            .expect("role form input");
        core.component_event(
            input,
            EventKind::SubmitEditing,
            &EventPayload::Text {
                text: "ops-team".into(),
                count: 1,
            },
        );
        let review = core.commit().unwrap().items;
        let save_title = ROLE_SAVE_TITLE.with(|slot| slot.borrow().clone());
        assert!(!save_title.is_empty());
        let (dialog_id, request) = dialog_command(&review).expect("role save review dialog");
        assert_eq!(request.title.as_deref(), Some(save_title.as_str()));
        let saves = || ROLE_SAVE_CALLS.with(|slot| slot.borrow().as_ref().unwrap().get());
        assert_eq!(saves(), 0, "save must wait for the confirmation");

        // 取消不保存；明确确认后才保存。
        answer_dialog(&mut core, dialog_id, 0);
        assert_eq!(saves(), 0);
        core.component_event(
            input,
            EventKind::SubmitEditing,
            &EventPayload::Text {
                text: "ops-team".into(),
                count: 1,
            },
        );
        let reopened = core.commit().unwrap().items;
        let (dialog_id, _) = dialog_command(&reopened).expect("role save review dialog again");
        answer_dialog(&mut core, dialog_id, 1);
        assert_eq!(saves(), 1);
    }

    #[test]
    fn permission_labels_cover_new_backend_catalog() {
        crate::with_page_owner(|| {
            // Mirrors `auth::PERMISSION_CATALOG` in zaook-server.
            for (code, group) in [
                ("system.read", "system"),
                ("audit.read", "audit"),
                ("users.manage", "auth"),
                ("sessions.manage", "auth"),
                ("settings.manage", "settings"),
                ("modules.manage", "settings"),
                ("files.read", "files"),
                ("files.write", "files"),
                ("metrics.read", "monitor"),
                ("monitor.read", "monitor"),
                ("monitor.manage", "monitor"),
                ("terminal.read", "terminal"),
                ("terminal.execute", "terminal"),
                ("recordings.manage", "terminal"),
                ("network.read", "network"),
                ("firewall.manage", "network"),
                ("firewalls.read", "firewall"),
                ("firewalls.manage", "firewall"),
                ("docker.read", "docker"),
                ("docker.manage", "docker"),
                ("ops.read", "ops"),
                ("processes.manage", "ops"),
                ("ports.read", "ops"),
                ("services.manage", "ops"),
                ("cron.manage", "cron"),
                ("cron.run", "cron"),
                ("apps.read", "apps"),
                ("apps.manage", "apps"),
                ("apps.plugin.manage", "apps"),
                ("websites.read", "website"),
                ("websites.manage", "website"),
                ("website.read", "website"),
                ("website.manage", "website"),
                ("certificates.read", "certificate"),
                ("certificates.manage", "certificate"),
                ("databases.read", "database"),
                ("databases.manage", "database"),
                ("ssh.read", "ssh"),
                ("ssh.manage", "ssh"),
                ("servers.read", "servers"),
                ("servers.manage", "servers"),
                ("syslog.read", "syslog"),
                ("syslog.manage", "syslog"),
                ("mail.read", "mail"),
                ("mail.write", "mail"),
                ("mail.send", "mail"),
                ("mail.manage", "mail"),
                ("agents.read", "agents"),
                ("agents.run", "agents"),
                ("agents.merge", "agents"),
                ("agents.manage", "agents"),
                ("bots.read", "bots"),
                ("bots.manage", "bots"),
                ("bots.run", "bots"),
                ("bots.approve", "bots"),
                ("connections.read", "connections"),
                ("connections.manage", "connections"),
                ("ftp.read", "ftp"),
                ("ftp.manage", "ftp"),
                ("backups.read", "backup"),
                ("backups.manage", "backup"),
                ("tasks.manage", "tasks"),
                ("toolbox.read", "toolbox"),
                ("toolbox.manage", "toolbox"),
            ] {
                let key = format!("rbac.perm_{}", code.replace('.', "_"));
                let label = perm_label(code);
                assert_eq!(label, nsh_core::t!(key.as_str()).to_string(), "{code}");
                assert_ne!(label, code, "untranslated {code}");
                assert_ne!(label, key, "missing locale key {key}");
                let group_label = perm_group_label(group);
                assert_eq!(
                    group_label,
                    nsh_core::t!(format!("rbac.group_{group}").as_str()).to_string(),
                    "{group}"
                );
                assert_ne!(group_label, group, "untranslated group {group}");
            }
            assert_eq!(perm_group_label("custom"), "custom");
        });
    }

    #[test]
    fn scope_codes_follow_role_permissions() {
        crate::with_page_owner(|| {
            let scopes = signal(vec!["agents.run".to_string(), "system.read".to_string()]);
            let roles = vec![
                RoleItem {
                    name: "admin".to_string(),
                    permissions: vec!["*".to_string()],
                    ..Default::default()
                },
                RoleItem {
                    name: "viewer".to_string(),
                    permissions: vec!["system.read".to_string()],
                    ..Default::default()
                },
            ];
            let catalog = vec![
                PermissionPoint {
                    code: "system.read".to_string(),
                    group: "system".to_string(),
                },
                PermissionPoint {
                    code: "agents.run".to_string(),
                    group: "agents".to_string(),
                },
            ];
            assert_eq!(
                scope_codes_for_role("admin", &roles, &catalog),
                Some(vec!["system.read".to_string(), "agents.run".to_string()])
            );
            assert_eq!(
                scope_codes_for_role("viewer", &roles, &catalog),
                Some(vec!["system.read".to_string()])
            );
            assert_eq!(scope_codes_for_role("missing", &roles, &catalog), None);
            let allowed = scope_codes_for_role("viewer", &roles, &catalog).unwrap();
            scopes.update(|list| list.retain(|code| allowed.contains(code)));
            assert_eq!(scopes.get(), vec!["system.read".to_string()]);
        });
    }
}
