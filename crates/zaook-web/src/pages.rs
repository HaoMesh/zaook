//! zaook 页面：概览、设置、审计日志与后续阶段占位页。

use std::rc::Rc;

use nsh_base::{SelectItem, avatar, select, theme, toggle};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    AUDIT_ACTIONS, AuditLogItem, HealthData, SessionItem, SystemInfoData, ThemeMode,
    command_ui::bridge_plain,
    icons::{Icon, ui_icon},
    monitor::MonitorState,
    rbac_ui::{RoleItem, SettingsRbacState, api_keys_card, can, login_logs_card, roles_card},
    ui::{
        self, ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
        button_secondary_state, card, field_group, inline_alert, kv_row, modal_frame,
        password_field, status_badge, text_field,
    },
    ui_layout::{
        SideNavEntry, SideNavGroup, action_group, empty_state, error_state, form_cell, form_grid,
        grouped_side_nav, loading_state, page_shell, pagination_bar, side_nav_width, split_content,
        split_layout, table_head, table_panel, table_row, td, td_muted, th, toolbar,
    },
};

use feedback::{
    busy_label, copy_button, copyable_row, danger_confirm_button, labeled_icon_button,
    with_text_tooltip,
};

fn dash() -> String {
    nsh_core::t!("common.unknown")
}

pub fn format_uptime(secs: u64) -> String {
    if secs < 60 {
        nsh_core::t!("common.duration_seconds", n = secs)
    } else if secs < 3600 {
        nsh_core::t!("common.duration_minutes", m = secs / 60, s = secs % 60)
    } else {
        nsh_core::t!(
            "common.duration_hours",
            h = secs / 3600,
            m = (secs % 3600) / 60
        )
    }
}

/// Formats epoch milliseconds as HH:MM:SS in UTC+8 (Asia/Shanghai).
pub fn format_clock_utc8(ms: u64) -> String {
    if ms == 0 {
        return nsh_core::t!("common.unknown");
    }
    let total = ms / 1000 + 8 * 3600;
    let day = total % 86_400;
    let h = day / 3600;
    let m = (day % 3600) / 60;
    let s = day % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
/// Formats epoch milliseconds as `YYYY-MM-DD HH:MM:SS` in UTC+8.
pub fn format_datetime_utc8(ms: u64) -> String {
    if ms == 0 {
        return nsh_core::t!("common.unknown");
    }
    let total = (ms / 1000) as i64 + 8 * 3600;
    let days = total.div_euclid(86_400);
    let secs = total.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn badge_kv_row(label: String, badge: View) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            text(label)
                .flex_none()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(badge)
}

fn health_card(
    health: Signal<Option<HealthData>>,
    last_updated: Signal<u64>,
    on_refresh: impl Fn() + Copy + 'static,
) -> View {
    let status_text = move || match health.get() {
        Some(h) if h.status == "ok" => nsh_core::t!("app.online"),
        Some(_) => nsh_core::t!("app.degraded"),
        None => nsh_core::t!("app.checking"),
    };
    let badge_tone = move || match health.get() {
        Some(h) if h.status == "ok" => Tone::Success,
        Some(_) => Tone::Warning,
        None => Tone::Muted,
    };

    card()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("overview.health_title"))
                        .text_size(px(theme_settings::home_status_font_size() + 2.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(status_badge(status_text, badge_tone))
                        .child(button_secondary(nsh_core::t!("common.refresh"), on_refresh)),
                ),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.uptime"), move || {
                    health
                        .get()
                        .map(|h| format_uptime(h.uptime_seconds))
                        .unwrap_or_else(dash)
                }))
                .child(
                    text(move || {
                        nsh_core::t!(
                            "overview.updated_at",
                            time = format_clock_utc8(last_updated.get())
                        )
                    })
                    .text_size(px(theme_settings::home_status_font_size()))
                    .text_color(move || theme().muted_foreground),
                ),
        )
        .child(badge_kv_row(
            nsh_core::t!("overview.database"),
            status_badge(
                move || match health.get() {
                    Some(h) if h.database == "ok" => nsh_core::t!("overview.db_ok"),
                    Some(_) => nsh_core::t!("overview.db_error"),
                    None => nsh_core::t!("overview.db_checking"),
                },
                move || match health.get() {
                    Some(h) if h.database == "ok" => Tone::Success,
                    Some(_) => Tone::Danger,
                    None => Tone::Muted,
                },
            ),
        ))
        .child(
            view().flex_col().child(kv_row(
                nsh_core::t!("overview.version"),
                move || match health.get() {
                    Some(h) => h.version,
                    None => dash(),
                },
            )),
        )
}

fn system_card(sysinfo: Signal<Option<SystemInfoData>>) -> View {
    let field = move |f: fn(&SystemInfoData) -> String| -> String {
        sysinfo
            .with(|current| current.as_ref().map(f))
            .unwrap_or_else(dash)
    };

    card()
        .child(
            text(nsh_core::t!("overview.system_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.os"), move || {
                    field(|s| s.os.clone())
                })),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.arch"), move || {
                    field(|s| s.arch.clone())
                })),
        )
        .child(copyable_row(nsh_core::t!("overview.hostname"), move || {
            sysinfo.with(|s| s.as_ref().map(|s| s.hostname.clone()).unwrap_or_default())
        }))
        .child(copyable_row(
            nsh_core::t!("overview.config_path"),
            move || {
                sysinfo.with(|s| {
                    s.as_ref()
                        .map(|s| s.config_path.clone())
                        .unwrap_or_default()
                })
            },
        ))
        .child(copyable_row(nsh_core::t!("overview.db_path"), move || {
            sysinfo.with(|s| s.as_ref().map(|s| s.db_path.clone()).unwrap_or_default())
        }))
        .child(copyable_row(nsh_core::t!("overview.log_dir"), move || {
            sysinfo.with(|s| s.as_ref().map(|s| s.log_dir.clone()).unwrap_or_default())
        }))
}

fn error_card(load_error: Signal<Option<SharedString>>) -> View {
    view()
        .flex_col()
        .gap(px(6.0))
        .px(px(20.0))
        .py(px(16.0))
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .rounded(move || theme().radius)
        .bg(move || theme().destructive.opacity(0.08))
        .border_1()
        .border_color(move || theme().destructive.opacity(0.35))
        .child(
            text(nsh_core::t!("overview.error_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().destructive),
        )
        .child(
            text(nsh_core::t!("overview.error_hint"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(move || {
                nsh_core::t!(
                    "overview.error_detail",
                    detail = load_error.get().map(|s| s.to_string()).unwrap_or_default()
                )
            })
            .text_size(px(12.0))
            .text_color(move || theme().destructive),
        )
}

fn overview_usage_tone(ratio: f32) -> Tone {
    if ratio >= 0.90 {
        Tone::Danger
    } else if ratio >= 0.75 {
        Tone::Warning
    } else {
        Tone::Success
    }
}

fn metric_line(label: String, value: impl Fn() -> String + 'static) -> View {
    view()
        .flex_1()
        .min_w(px(168.0))
        .flex_col()
        .gap(px(6.0))
        .rounded(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .bg(move || theme().muted.opacity(0.45))
        .child(
            text(label)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
}

fn usage_bar(
    label: String,
    value: impl Fn() -> String + 'static,
    ratio: impl Fn() -> f32 + Copy + 'static,
) -> View {
    let meter = crate::monitor::charts::meter(label.clone(), move || (ratio() * 100.0) as f64, 6.0);
    view()
        .flex_1()
        .min_w(px(168.0))
        .flex_col()
        .gap(px(8.0))
        .rounded(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .bg(move || theme().muted.opacity(0.45))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    text(label)
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(value)
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(move || ui::tone_fg(overview_usage_tone(ratio()))),
                ),
        )
        .child(meter)
}

fn live_history_charts(monitor: MonitorState) -> View {
    let chart = |label: String, hist: Signal<Vec<f64>>, cpu| {
        let latest = computed(move || hist.with(|v| v.last().copied()));
        view()
            .flex_1()
            .min_w(px(168.0))
            .flex_col()
            .gap(px(6.0))
            .rounded(px(8.0))
            .px(px(12.0))
            .py(px(10.0))
            .bg(move || theme().muted.opacity(0.3))
            .child(toolbar(
                text(label.clone())
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().muted_foreground),
                text(move || {
                    latest
                        .get()
                        .map(|v| format!("{v:.1}%"))
                        .unwrap_or_else(dash)
                })
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || {
                    ui::tone_fg(
                        latest
                            .get()
                            .map(|v| overview_usage_tone(v as f32 / 100.0))
                            .unwrap_or(Tone::Muted),
                    )
                }),
            ))
            .child(crate::monitor::charts::sparkline(hist, label, cpu))
    };
    view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .gap(px(12.0))
        .child(chart(t!("pages.cpu_history"), monitor.cpu_hist, true))
        .child(chart(t!("pages.memory_history"), monitor.mem_hist, false))
}

fn live_monitor_card(monitor: MonitorState) -> View {
    let latest = monitor.latest;
    card()
        .flex_col()
        .gap(px(12.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("desktop_ui.widget_title"))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(status_badge(
                    move || {
                        if latest.get().is_some() {
                            nsh_core::t!("app.online")
                        } else {
                            nsh_core::t!("app.checking")
                        }
                    },
                    move || {
                        if latest.get().is_some() {
                            Tone::Success
                        } else {
                            Tone::Muted
                        }
                    },
                )),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(px(12.0))
                .child(usage_bar(
                    nsh_core::t!("desktop_ui.widget_cpu"),
                    move || latest.with(|s| crate::desktop_ui::topbar::cpu_label(s.as_ref())),
                    move || {
                        latest.with(|s| {
                            s.as_ref().and_then(|s| s.cpu.usage_pct).unwrap_or_default() as f32
                                / 100.0
                        })
                    },
                ))
                .child(usage_bar(
                    nsh_core::t!("desktop_ui.widget_memory"),
                    move || {
                        latest.with(|s| crate::desktop_ui::topbar::memory_label(s.as_ref(), false))
                    },
                    move || {
                        latest.with(|s| match s.as_ref().map(|s| &s.memory) {
                            Some(m) if m.total_bytes > 0 => {
                                m.used_bytes as f32 / m.total_bytes as f32
                            }
                            _ => 0.0,
                        })
                    },
                ))
                .child(metric_line(
                    nsh_core::t!("desktop_ui.widget_network"),
                    move || {
                        latest.with(|s| {
                            let (rx, tx) = crate::desktop_ui::topbar::network_rates(s.as_ref());
                            format!("↓ {rx}  ↑ {tx}")
                        })
                    },
                ))
                .child(metric_line(
                    nsh_core::t!("desktop_ui.widget_load"),
                    move || {
                        latest.with(|s| match s {
                            Some(s) => format!(
                                "{:.2}  {:.2}  {:.2}",
                                s.load.one, s.load.five, s.load.fifteen
                            ),
                            None => dash(),
                        })
                    },
                )),
        )
        .child(live_history_charts(monitor))
}

fn monitor_disabled_hint() -> View {
    card()
        .flex_col()
        .gap(px(6.0))
        .child(
            text(nsh_core::t!("pages.monitor_disabled_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(nsh_core::t!("pages.monitor_disabled_hint"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

#[allow(clippy::too_many_arguments)]
pub fn overview_page(
    health: Signal<Option<HealthData>>,
    sysinfo: Signal<Option<SystemInfoData>>,
    load_error: Signal<Option<SharedString>>,
    last_updated: Signal<u64>,
    wide: Memo<bool>,
    monitor: MonitorState,
    monitor_enabled: impl Fn() -> bool + 'static,
    on_refresh: impl Fn() + Copy + 'static,
    setup: impl IntoElement,
) -> impl IntoElement {
    page_shell(
        view()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .gap(px(12.0))
            .child(when(
                move || load_error.get().is_some(),
                move || error_card(load_error),
            ))
            .child(setup)
            .child(
                when(monitor_enabled, move || live_monitor_card(monitor.clone()))
                    .otherwise(monitor_disabled_hint),
            )
            .child(when(
                move || wide.get() && theme_settings::home_status_style() == "card",
                move || {
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .gap(px(12.0))
                        .items_stretch()
                        .child(
                            health_card(health, last_updated, on_refresh)
                                .flex_1()
                                .overflow_hidden(),
                        )
                        .child(system_card(sysinfo).flex_1().overflow_hidden())
                },
            ))
            .child(when(
                move || !wide.get() || theme_settings::home_status_style() != "card",
                move || {
                    view()
                        .flex_col()
                        .gap(px(12.0))
                        .child(health_card(health, last_updated, on_refresh))
                        .child(system_card(sysinfo))
                },
            )),
    )
}

#[derive(Clone)]
pub struct PasswordCardState {
    pub current: Signal<String>,
    pub new_password: Signal<String>,
    pub confirm: Signal<String>,
    pub message: Signal<SharedString>,
    pub is_error: Signal<bool>,
    pub busy: Signal<bool>,
    pub on_submit: Rc<dyn Fn()>,
}

#[derive(Clone)]
pub struct SessionsCardState {
    pub items: Signal<Vec<SessionItem>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub message: Signal<SharedString>,
    pub is_error: Signal<bool>,
    pub revoking_others: Signal<bool>,
    pub on_refresh: Rc<dyn Fn()>,
    pub on_revoke: Rc<dyn Fn(String)>,
    pub on_revoke_others: Rc<dyn Fn()>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct TotpSetupData {
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub otpauth_url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct UserItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub totp_enabled: bool,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct UserListData {
    #[serde(default)]
    pub items: Vec<UserItem>,
}

#[derive(Clone)]
pub struct AccountCardState {
    pub role: Signal<Option<SharedString>>,
    pub totp_enabled: Signal<bool>,
    pub setup: Signal<Option<TotpSetupData>>,
    pub code: Signal<String>,
    pub disable_password: Signal<String>,
    pub message: Signal<SharedString>,
    pub is_error: Signal<bool>,
    pub busy: Signal<bool>,
    pub on_setup: Rc<dyn Fn()>,
    pub on_enable: Rc<dyn Fn()>,
    pub on_disable: Rc<dyn Fn()>,
}

#[derive(Clone)]
pub struct UsersCardState {
    pub roles: Signal<Vec<RoleItem>>,
    pub items: Signal<Vec<UserItem>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub message: Signal<SharedString>,
    pub is_error: Signal<bool>,
    pub busy: Signal<bool>,
    pub new_username: Signal<String>,
    pub new_password: Signal<String>,
    pub new_role: Signal<String>,
    pub reset_target: Signal<Option<i64>>,
    pub reset_password: Signal<String>,
    pub on_load: Rc<dyn Fn()>,
    pub on_create: Rc<dyn Fn()>,
    pub on_set_role: Rc<dyn Fn(i64, String)>,
    pub on_delete: Rc<dyn Fn(i64)>,
    pub on_begin_reset: Rc<dyn Fn(i64)>,
    pub on_cancel_reset: Rc<dyn Fn()>,
    pub on_reset_password: Rc<dyn Fn(i64)>,
}

#[derive(Clone)]
pub struct AuditPageState {
    pub items: Signal<Vec<AuditLogItem>>,
    pub total: Signal<u64>,
    pub page: Signal<u64>,
    pub page_size: Signal<u64>,
    pub action: Signal<usize>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub on_load: Rc<dyn Fn(usize, u64)>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct BackupItem {
    #[serde(default)]
    name: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    panel_version: String,
    #[serde(default)]
    db_size: u64,
    #[serde(default)]
    has_config: bool,
    #[serde(default)]
    kind: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct BackupListData {
    #[serde(default)]
    items: Vec<BackupItem>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct BackupCreateData {
    #[serde(default)]
    name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct CheckItem {
    #[serde(default)]
    level: String,
    #[serde(default)]
    message: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct CheckData {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    items: Vec<CheckItem>,
}

#[derive(Clone)]
struct MaintState {
    msg: Signal<Option<(bool, SharedString)>>,
    notice: Signal<Option<SharedString>>,
    backups: Signal<Vec<BackupItem>>,
    busy: Signal<bool>,
    check_ok: Signal<Option<bool>>,
    check_items: Signal<Vec<CheckItem>>,
}

impl MaintState {
    fn new() -> Self {
        let notice = signal(None);
        bridge_plain(notice, Tone::Success);
        Self {
            msg: signal(None),
            notice,
            backups: signal(Vec::new()),
            busy: signal(false),
            check_ok: signal(None),
            check_items: signal(Vec::new()),
        }
    }
}

fn open_external(url: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(url, "_blank");
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = url;
    }
}

fn backup_download_url(name: &str, file: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            encoded.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    let base = crate::api_base();
    format!("{base}/api/v1/system/backups/{encoded}/download?file={file}")
}

fn load_backups(st: MaintState, refresh: bool) {
    if st.busy.get_untracked() {
        return;
    }
    st.busy.set(true);
    st.msg.set(None);
    spawn(async move {
        match crate::api_get_authed::<BackupListData>("/api/v1/system/backups").await {
            Ok(data) => {
                st.backups.set(data.items);
                if refresh {
                    st.notice.set(Some(t!("core5_maint_refreshed").into()));
                }
            }
            Err(e) => st.msg.set(Some((true, SharedString::from(e)))),
        }
        st.busy.set(false);
    });
}

fn create_backup(st: MaintState) {
    if st.busy.get_untracked() {
        return;
    }
    st.busy.set(true);
    st.msg.set(None);
    spawn(async move {
        match crate::api_post_authed::<BackupCreateData>("/api/v1/system/backups", &json!({})).await
        {
            Ok(data) => {
                st.notice.set(Some(SharedString::from(t!(
                    "settings.maint_backup_created",
                    name = data.name
                ))));
                match crate::api_get_authed::<BackupListData>("/api/v1/system/backups").await {
                    Ok(list) => st.backups.set(list.items),
                    Err(e) => st.msg.set(Some((
                        true,
                        t!("core5_maint_backup_refresh_failed", error = e).into(),
                    ))),
                }
            }
            Err(e) => st.msg.set(Some((true, SharedString::from(e)))),
        }
        st.busy.set(false);
    });
}

fn run_system_check(st: MaintState) {
    if st.busy.get_untracked() {
        return;
    }
    st.busy.set(true);
    st.msg.set(None);
    st.check_ok.set(None);
    st.check_items.set(Vec::new());
    spawn(async move {
        match crate::api_get_authed::<CheckData>("/api/v1/system/check").await {
            Ok(data) => {
                st.check_ok.set(Some(data.ok));
                st.check_items.set(data.items);
                st.msg.set(None);
            }
            Err(e) => st.msg.set(Some((true, SharedString::from(e)))),
        }
        st.busy.set(false);
    });
}

fn backup_kind_label(kind: &str) -> String {
    match kind {
        "manual" => t!("settings.maint_kind_manual").to_string(),
        "pre-upgrade" => t!("settings.maint_kind_pre_upgrade").to_string(),
        _ => t!("settings.maint_kind_other").to_string(),
    }
}

fn maintenance_card(state: &MaintState) -> View {
    let msg = state.msg;
    let backups = state.backups;
    let busy = state.busy;
    let check_ok = state.check_ok;
    let check_items = state.check_items;
    let st_backup = state.clone();
    let st_check = state.clone();
    let st_refresh = state.clone();
    let st_empty = state.clone();

    let rows = dynamic(move || {
        let mut col = view().w_full().flex_col();
        for b in backups.get().into_iter().take(50) {
            let name_db = b.name.clone();
            let name_cfg = b.name.clone();
            let has_cfg = b.has_config;
            let created = format_datetime_utc8(b.created_at.max(0) as u64 * 1000);
            let kind = backup_kind_label(&b.kind);
            let meta = format!("{} · {}", created, crate::monitor::fmt_bytes(b.db_size));
            let title = b.name.clone();
            col = col.child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .child(
                        view()
                            .flex_col()
                            .min_w(px(0.0))
                            .flex_1()
                            .child(with_text_tooltip(td(title.clone()), title.clone()))
                            .child(
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(status_badge(kind, || Tone::Info))
                                    .child(
                                        text(meta)
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                    ),
                            ),
                    )
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(copy_button(t!("core5_backup_name"), move || {
                                title.clone().into()
                            }))
                            .child(button_secondary_state(
                                t!("settings.maint_download_db"),
                                || false,
                                move || open_external(&backup_download_url(&name_db, "db")),
                            ))
                            .child(when(
                                move || has_cfg,
                                move || {
                                    let n = name_cfg.clone();
                                    button_secondary_state(
                                        t!("settings.maint_download_config"),
                                        || false,
                                        move || open_external(&backup_download_url(&n, "config")),
                                    )
                                },
                            )),
                    ),
            );
        }
        col
    });

    let check_rows = dynamic(move || {
        let mut col = view().w_full().flex_col();
        for item in check_items.get().into_iter().take(24) {
            let tone = match item.level.as_str() {
                "ok" => Tone::Success,
                "warn" => Tone::Warning,
                _ => Tone::Danger,
            };
            let level = item.level.to_uppercase();
            let message = item.message.clone();
            col = col.child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(status_badge(level, move || tone))
                    .child(
                        text(message)
                            .flex_1()
                            .min_w(px(0.0))
                            .max_w_full()
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                    ),
            );
        }
        col
    });

    card()
        .child(
            text(t!("settings.maint_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("settings.maint_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(when(
            move || msg.get().is_some(),
            move || {
                inline_alert(
                    move || msg.get().map(|(_, m)| m.to_string()).unwrap_or_default(),
                    move || {
                        if msg.get().map(|(e, _)| e).unwrap_or(false) {
                            Tone::Danger
                        } else {
                            Tone::Success
                        }
                    },
                )
            },
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(button_primary_state(
                    t!("settings.maint_backup_now"),
                    move || busy.get(),
                    move || create_backup(st_backup.clone()),
                ))
                .child(button_secondary_state(
                    t!("settings.maint_check_now"),
                    move || busy.get(),
                    move || run_system_check(st_check.clone()),
                ))
                .child(button_secondary_state(
                    t!("settings.maint_refresh"),
                    move || busy.get(),
                    move || load_backups(st_refresh.clone(), true),
                ))
                .child(button_secondary(t!("settings.maint_open_repo"), || {
                    open_external("https://github.com/HaoMesh/zaook")
                })),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(t!("settings.maint_backups_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(status_badge(
                    move || t!("core2_maint_backup_count", count = backups.get().len()),
                    || Tone::Info,
                )),
        )
        .child(when(
            move || busy.get(),
            move || loading_state(t!("infra4_processing")),
        ))
        .child(when(
            move || {
                !busy.get()
                    && backups.with(Vec::is_empty)
                    && !msg.with(|message| message.as_ref().is_some_and(|(error, _)| *error))
            },
            move || {
                let backup_state = st_empty.clone();
                empty_state(
                    t!("settings.maint_backups_empty"),
                    Some(t!("core3_maint_backups_empty_desc")),
                    Some(
                        button_primary_state(
                            t!("settings.maint_backup_now"),
                            move || busy.get(),
                            move || create_backup(backup_state.clone()),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(rows)
        .child(when(
            move || check_ok.get().is_some(),
            move || {
                status_badge(
                    move || {
                        if check_ok.get().unwrap_or(true) {
                            t!("settings.maint_check_ok").to_string()
                        } else {
                            t!("settings.maint_check_failed").to_string()
                        }
                    },
                    move || {
                        if check_ok.get().unwrap_or(true) {
                            Tone::Success
                        } else {
                            Tone::Danger
                        }
                    },
                )
            },
        ))
        .child(check_rows)
}

mod ext_auth;
pub(crate) mod feedback;
mod panel_access;
mod panel_entry;
mod resource_scopes;
mod security_settings;
mod status_row;
pub(crate) mod theme_settings;

struct SettingsTab {
    id: usize,
    key: &'static str,
    permission: Option<&'static str>,
}

struct SettingsGroup {
    label_key: &'static str,
    tabs: &'static [SettingsTab],
}

static SETTINGS_GROUPS: [SettingsGroup; 4] = [
    SettingsGroup {
        label_key: "settings.group_general",
        tabs: &[
            SettingsTab {
                id: 0,
                key: "settings.appearance_title",
                permission: None,
            },
            SettingsTab {
                id: 1,
                key: "settings.runtime_title",
                permission: None,
            },
            SettingsTab {
                id: 14,
                key: "panel_entry.title",
                permission: Some("settings.manage"),
            },
            SettingsTab {
                id: 9,
                key: "settings.maint_title",
                permission: None,
            },
        ],
    },
    SettingsGroup {
        label_key: "settings.group_personal",
        tabs: &[
            SettingsTab {
                id: 3,
                key: "settings.account_title",
                permission: None,
            },
            SettingsTab {
                id: 2,
                key: "settings.password_title",
                permission: None,
            },
            SettingsTab {
                id: 7,
                key: "settings.sessions_title",
                permission: None,
            },
        ],
    },
    SettingsGroup {
        label_key: "settings.group_access",
        tabs: &[
            SettingsTab {
                id: 4,
                key: "settings.users_title",
                permission: Some("users.manage"),
            },
            SettingsTab {
                id: 5,
                key: "rbac.roles_title",
                permission: Some("users.manage"),
            },
            SettingsTab {
                id: 11,
                key: "settings.scope_title",
                permission: Some("users.manage"),
            },
            SettingsTab {
                id: 6,
                key: "rbac.api_keys_title",
                permission: Some("users.manage"),
            },
        ],
    },
    SettingsGroup {
        label_key: "settings.group_security",
        tabs: &[
            SettingsTab {
                id: 13,
                key: "settings.security_title",
                permission: Some("settings.manage"),
            },
            SettingsTab {
                id: 10,
                key: "settings.access_title",
                permission: Some("settings.manage"),
            },
            SettingsTab {
                id: 12,
                key: "settings.ext_auth_title",
                permission: Some("settings.manage"),
            },
            SettingsTab {
                id: 8,
                key: "rbac.login_logs_title",
                permission: Some("sessions.manage"),
            },
        ],
    },
];

/// 设置页：左侧 4 分组导航 + 右侧内容区，窄屏折叠为分组下拉选择器。
#[allow(clippy::too_many_arguments)]
pub fn settings_page(
    theme_mode: Signal<ThemeMode>,
    saving: Signal<bool>,
    save_msg: Signal<SharedString>,
    save_is_error: Signal<bool>,
    sysinfo: Signal<Option<SystemInfoData>>,
    wide: Memo<bool>,
    requested_section: Signal<Option<usize>>,
    on_save_theme: impl Fn(ThemeMode) + Copy + 'static,
    on_refresh_info: impl Fn() + Copy + 'static,
    password: PasswordCardState,
    sessions: SessionsCardState,
    account: AccountCardState,
    users: UsersCardState,
    rbac: SettingsRbacState,
) -> impl IntoElement {
    let maint = MaintState::new();
    load_backups(maint.clone(), false);
    let section = signal(0_usize);
    let permissions = rbac.permissions;
    let can_manage_settings = can(permissions, "settings.manage");
    effect(move || {
        if let Some(next) = requested_section.get() {
            requested_section.set(None);
            if untracked(can_manage_settings) {
                section.set(next);
            }
        }
    });
    let roles_state = rbac.roles.clone();
    let api_keys_state = rbac.api_keys.clone();
    let login_logs_state = rbac.login_logs.clone();
    let body_users = users.clone();
    let body_password = password.clone();
    let body_account = account.clone();
    let body_sessions = sessions.clone();

    let build_grouped_nav = move || -> View {
        view().w_full().min_w(px(0.0)).child(dynamic(move || {
            let groups = SETTINGS_GROUPS
                .iter()
                .map(|group| {
                    let entries = group
                        .tabs
                        .iter()
                        .filter(|tab| {
                            tab.permission
                                .is_none_or(|permission| can(permissions, permission)())
                        })
                        .map(|tab| {
                            SideNavEntry::new(tab.id, SharedString::from(nsh_core::t!(tab.key)))
                        })
                        .collect::<Vec<_>>();
                    SideNavGroup::new(SharedString::from(nsh_core::t!(group.label_key)), entries)
                })
                .collect::<Vec<_>>();
            grouped_side_nav(
                groups,
                move || Some(section.get()),
                move |next| section.set(next),
            )
        }))
    };

    let build_narrow_nav = move || -> View {
        view().w_full().min_w(px(0.0)).child(dynamic(move || {
            let mut items = Vec::new();
            for group in &SETTINGS_GROUPS {
                let group_label = nsh_core::t!(group.label_key);
                for tab in group.tabs {
                    if tab
                        .permission
                        .is_none_or(|permission| can(permissions, permission)())
                    {
                        items.push(SelectItem::new(
                            tab.id.to_string(),
                            format!("{group_label} · {}", nsh_core::t!(tab.key)),
                        ));
                    }
                }
            }
            let titles = items.clone();
            let trigger = view()
                .w_full()
                .min_w(px(0.0))
                .h(px(32.0))
                .px(px(10.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(move || theme().input)
                .bg(move || theme().background)
                .child(td(move || {
                    let current = section.get().to_string();
                    titles
                        .iter()
                        .find(|item| item.value.as_ref() == current.as_str())
                        .map(|item| item.title.to_string())
                        .unwrap_or(current)
                }))
                .child(
                    ui_icon(Icon::ChevronDown, 14.0).text_color(move || theme().muted_foreground),
                );
            select()
                .w_full()
                .accessibility_label(nsh_core::t!("nav.settings"))
                .items(items)
                .trigger(trigger)
                .popup_class("rounded-md border border-border bg-card p-1")
                .item_class(
                    "rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted",
                )
                .value(move || section.get().to_string())
                .on_change(move |picked: &Option<SharedString>| {
                    if let Some(next) = picked.as_ref().and_then(|v| v.parse::<usize>().ok()) {
                        section.set(next);
                    }
                })
        }))
    };

    let render_content = move || -> AnyElement {
        match section.get() {
            1 => runtime_card(sysinfo, on_refresh_info).into_element(),
            2 => password_card(&body_password).into_element(),
            3 => account_card(&body_account).into_element(),
            4 => users_card(&body_users).into_element(),
            5 => roles_card(&roles_state).into_element(),
            6 => api_keys_card(&api_keys_state).into_element(),
            7 => sessions_card(&body_sessions).into_element(),
            8 => login_logs_card(&login_logs_state).into_element(),
            9 => maintenance_card(&maint).into_element(),
            10 if can(permissions, "settings.manage")() => {
                panel_access::access_card().into_element()
            }
            11 if can(permissions, "users.manage")() => {
                resource_scopes::scopes_card().into_element()
            }
            12 if can(permissions, "settings.manage")() => ext_auth::ext_auth_card().into_element(),
            13 if can(permissions, "settings.manage")() => {
                security_settings::security_card(section, permissions).into_element()
            }
            14 if can(permissions, "settings.manage")() => {
                panel_entry::entry_card(section, permissions).into_element()
            }
            _ => theme_settings::ui_theme_card(
                theme_mode,
                saving,
                save_msg,
                save_is_error,
                on_save_theme,
            )
            .into_element(),
        }
    };

    dynamic(move || {
        if wide.get() {
            split_layout(
                side_nav_width(),
                build_grouped_nav(),
                split_content(render_content()),
            )
            .into_element()
        } else {
            view()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex_col()
                .overflow_hidden()
                .child(
                    view()
                        .w_full()
                        .flex_none()
                        .px(px(12.0))
                        .py(px(8.0))
                        .bg(move || theme().card)
                        .border_b_1()
                        .border_color(move || theme().border)
                        .child(build_narrow_nav()),
                )
                .child(split_content(render_content()))
                .into_element()
        }
    })
}

fn runtime_card(
    sysinfo: Signal<Option<SystemInfoData>>,
    on_refresh_info: impl Fn() + Copy + 'static,
) -> View {
    let info_field = move |f: fn(&SystemInfoData) -> String| -> String {
        sysinfo.get().map(|s| f(&s)).unwrap_or_else(dash)
    };
    card()
        .w_full()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("settings.runtime_title"))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(button_secondary(
                    nsh_core::t!("common.refresh"),
                    on_refresh_info,
                )),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("settings.panel_version"), move || {
                    info_field(|s| s.panel_version.clone())
                })),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("settings.config_path"), move || {
                    info_field(|s| s.config_path.clone())
                })),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("settings.db_path"), move || {
                    info_field(|s| s.db_path.clone())
                })),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("settings.log_dir"), move || {
                    info_field(|s| s.log_dir.clone())
                })),
        )
}

fn password_card(state: &PasswordCardState) -> View {
    let current = state.current;
    let new_password = state.new_password;
    let confirm = state.confirm;
    let message = state.message;
    let is_error = state.is_error;
    let busy = state.busy;
    let submit = state.on_submit.clone();
    let submit_for_enter = submit.clone();

    card()
        .w_full()
        .child(
            text(nsh_core::t!("settings.password_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(nsh_core::t!("settings.password_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("settings.password_current"),
                    password_field(
                        nsh_core::t!("settings.password_current_placeholder"),
                        current,
                        move |value| current.set(value),
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("settings.password_new"),
                    password_field(
                        nsh_core::t!("settings.password_new_placeholder"),
                        new_password,
                        move |value| new_password.set(value),
                    ),
                    Some(nsh_core::t!("settings.password_new_hint")),
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("settings.password_confirm"),
                    {
                        let submit = submit_for_enter.clone();
                        password_field(
                            nsh_core::t!("settings.password_confirm_placeholder"),
                            confirm,
                            move |value| confirm.set(value),
                        )
                        .on_submit(move |_: &str| submit())
                    },
                    None,
                ))),
        )
        .child(when(
            move || !message.get().is_empty(),
            move || {
                inline_alert(
                    move || message.get(),
                    move || {
                        if is_error.get() {
                            Tone::Danger
                        } else {
                            Tone::Success
                        }
                    },
                )
            },
        ))
        .child(view().flex_row().items_center().child(button_primary_state(
            move || {
                if busy.get() {
                    nsh_core::t!("settings.password_submitting")
                } else {
                    nsh_core::t!("settings.password_submit")
                }
            },
            move || busy.get(),
            move || submit(),
        )))
}

pub(crate) fn role_label(role: &str) -> String {
    match role {
        "admin" => nsh_core::t!("settings.role_admin").to_string(),
        "operator" => nsh_core::t!("settings.role_operator").to_string(),
        "viewer" => nsh_core::t!("settings.role_viewer").to_string(),
        other => other.to_string(),
    }
}

fn settings_confirmations<T: Clone + PartialEq + 'static>(
    message: Signal<SharedString>,
    is_error: Signal<bool>,
    api_busy: impl Fn() -> bool + Copy + 'static,
    describe: impl Fn(&T) -> (String, String) + 'static,
    execute: impl Fn(T) + Clone + 'static,
) -> (Signal<Option<T>>, impl IntoElement) {
    let target = signal(None::<T>);
    let submitted = signal(false);
    let error = signal(None::<SharedString>);
    effect(move || {
        if submitted.get() && !api_busy() {
            let message = message.get();
            if !message.is_empty() {
                if is_error.get() {
                    error.set(Some(message));
                } else {
                    target.set(None);
                }
                submitted.set(false);
            }
        }
    });
    let modal = dynamic(move || {
        let action = target.get()?;
        let (title, warning) = describe(&action);
        let busy = move || submitted.get() || api_busy();
        let close: Rc<dyn Fn()> = Rc::new(move || {
            if !submitted.get_untracked() && !api_busy() {
                target.set(None);
                error.set(None);
            }
        });
        let cancel = close.clone();
        let submit = execute.clone();
        let body = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(8.0))
            .child(inline_alert(warning, || Tone::Warning))
            .child(dynamic(move || error.get().map(error_state)));
        let footer = action_group()
            .child(button_secondary_state(
                t!("common.cancel"),
                busy,
                move || cancel(),
            ))
            .child(danger_confirm_button(
                title.clone(),
                t!("infra4_processing"),
                busy,
                move || {
                    error.set(None);
                    message.set(SharedString::default());
                    submit(action.clone());
                    submitted.set(true);
                },
            ));
        Some(modal_frame(
            ModalFrame::new(title, 460.0, close, body)
                .badge(t!("chrome2_command_danger"), Tone::Danger)
                .footer(footer),
        ))
    });
    (target, modal)
}

fn account_card(state: &AccountCardState) -> View {
    let role = state.role;
    let enabled = state.totp_enabled;
    let setup = state.setup;
    let code = state.code;
    let disable_password = state.disable_password;
    let message = state.message;
    let is_error = state.is_error;
    let busy = state.busy;
    let on_setup = state.on_setup.clone();
    let on_enable = state.on_enable.clone();
    let on_disable = state.on_disable.clone();
    let (disable_target, disable_dialog) = settings_confirmations(
        message,
        is_error,
        move || busy.get(),
        |_: &()| (t!("settings.totp_disable"), t!("core5_totp_disable_scope")),
        move |()| on_disable(),
    );

    card()
        .child(
            text(nsh_core::t!("settings.account_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(nsh_core::t!("settings.account_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_wrap()
                .child(
                    text(nsh_core::t!("settings.account_role"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(status_badge(
                    move || {
                        SharedString::from(
                            role.get()
                                .map(|r| role_label(&r))
                                .unwrap_or_else(|| "-".to_string()),
                        )
                    },
                    || Tone::Info,
                ))
                .child(status_badge(
                    move || {
                        SharedString::from(if enabled.get() {
                            nsh_core::t!("settings.totp_on").to_string()
                        } else {
                            nsh_core::t!("settings.totp_off").to_string()
                        })
                    },
                    move || {
                        if enabled.get() {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                )),
        )
        .child(
            view()
                .w_full()
                .flex_col()
                .gap(px(10.0))
                .child(when(
                    move || !enabled.get(),
                    move || {
                        let setup_btn = on_setup.clone();
                        let enable_btn = on_enable.clone();
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(10.0))
                            .child(when(
                                move || setup.get().is_none(),
                                move || {
                                    let s = setup_btn.clone();
                                    button_secondary_state(
                                        move || {
                                            if busy.get() {
                                                nsh_core::t!("settings.totp_setup_busy")
                                            } else {
                                                nsh_core::t!("settings.totp_setup")
                                            }
                                        },
                                        move || busy.get(),
                                        move || s(),
                                    )
                                },
                            ))
                            .child(when(
                                move || setup.get().is_some(),
                                move || {
                                    let data = setup.get().unwrap_or_default();
                                    let e = enable_btn.clone();
                                    let submit = enable_btn.clone();
                                    view()
                                        .w_full()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .child(
                                            text(nsh_core::t!("settings.totp_secret"))
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(move || theme().foreground),
                                        )
                                        .child(
                                            text(SharedString::from(data.secret))
                                                .text_size(px(14.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().foreground),
                                        )
                                        .child(
                                            text(nsh_core::t!("settings.totp_uri"))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        )
                                        .child(
                                            text(SharedString::from(data.otpauth_url))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        )
                                        .child(field_group(
                                            nsh_core::t!("settings.totp_code"),
                                            crate::interaction::otp(
                                                nsh_core::t!("settings.totp_code"),
                                                code,
                                                busy,
                                                move || {
                                                    if is_error.get_untracked() {
                                                        is_error.set(false);
                                                        message.set(SharedString::default());
                                                    }
                                                },
                                                move || submit(),
                                            ),
                                            None,
                                        ))
                                        .child(button_primary_state(
                                            move || {
                                                if busy.get() {
                                                    nsh_core::t!("settings.totp_enabling")
                                                } else {
                                                    nsh_core::t!("settings.totp_enable")
                                                }
                                            },
                                            move || busy.get(),
                                            move || e(),
                                        ))
                                },
                            ))
                    },
                ))
                .child(when(
                    move || enabled.get(),
                    move || {
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(10.0))
                            .child(field_group(
                                nsh_core::t!("settings.totp_disable_password"),
                                password_field(
                                    nsh_core::t!("settings.password_current_placeholder"),
                                    disable_password,
                                    move |value| disable_password.set(value),
                                )
                                .readonly(move || busy.get()),
                                None,
                            ))
                            .child(button_danger_outline(
                                nsh_core::t!("settings.totp_disable"),
                                move || busy.get() || disable_password.with(String::is_empty),
                                move || disable_target.set(Some(())),
                            ))
                    },
                ))
                .child(when(
                    move || disable_target.with(Option::is_none) && !message.with(|m| m.is_empty()),
                    move || {
                        inline_alert(
                            move || message.get(),
                            move || {
                                if is_error.get() {
                                    Tone::Danger
                                } else {
                                    Tone::Success
                                }
                            },
                        )
                    },
                )),
        )
        .child(disable_dialog)
}

fn role_chip(
    label: String,
    value: String,
    selected: Signal<String>,
    on_select: impl Fn(String) + 'static,
) -> impl IntoElement {
    let value = Rc::new(value);
    let active = {
        let value = value.clone();
        move || selected.get() == *value
    };
    let bg_value = value.clone();
    let border_value = value.clone();
    let text_value = value.clone();
    let on_value = value;
    toggle()
        .pressed(active)
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || {
            if selected.get() == *bg_value {
                theme().primary
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if selected.get() == *border_value {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(|s| s.opacity(0.9))
        .on_change(move |pressed: &bool| {
            if *pressed {
                on_select(on_value.as_ref().clone());
            }
        })
        .child(
            text(SharedString::from(label))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected.get() == *text_value {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

#[derive(Clone, PartialEq)]
struct UserChange {
    id: i64,
    username: String,
    role: Option<String>,
}

fn user_row(state: &UsersCardState, user: UserItem, confirm: Signal<Option<UserChange>>) -> View {
    let id = user.id;
    let is_current = user.current;
    let role = user.role.clone();
    let role_for_badge = role.clone();
    let totp_on = user.totp_enabled;
    let username = user.username;
    let action_username = username.clone();
    let on_begin_reset = state.on_begin_reset.clone();
    let on_cancel_reset = state.on_cancel_reset.clone();
    let on_reset_password = state.on_reset_password.clone();
    let reset_target = state.reset_target;
    let reset_password = state.reset_password;
    let busy = state.busy;
    let message = state.message;
    let is_error = state.is_error;
    let blocked = move || busy.get() || reset_target.with(Option::is_some);

    let info_row = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .flex_wrap()
        .child(crate::ui::identity_avatar(username.clone(), Tone::Info))
        .child(
            text(username.clone())
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(status_badge(
            move || SharedString::from(role_label(&role_for_badge)),
            || Tone::Info,
        ))
        .child(when(
            move || is_current,
            move || status_badge(nsh_core::t!("settings.users_current"), || Tone::Success),
        ))
        .child(when(
            move || totp_on,
            move || status_badge(nsh_core::t!("settings.users_totp_on"), || Tone::Success),
        ))
        .child(copy_button(t!("core5_user_id"), move || {
            id.to_string().into()
        }));

    let roles_signal = state.roles;
    let role_for_actions = role.clone();
    let actions = dynamic(move || {
        let mut row = view().flex_row().items_center().gap(px(6.0)).flex_wrap();
        if is_current {
            return row;
        }
        let mut list: Vec<String> = roles_signal
            .get()
            .into_iter()
            .map(|role| role.name)
            .collect();
        if list.is_empty() {
            list = vec![
                "admin".to_string(),
                "operator".to_string(),
                "viewer".to_string(),
            ];
        }
        for name in list {
            if name == role_for_actions {
                continue;
            }
            let label = t!("settings.users_role_set", role = role_label(&name));
            let change = UserChange {
                id,
                username: action_username.clone(),
                role: Some(name),
            };
            row = row.child(button_secondary_state(label, blocked, move || {
                confirm.set(Some(change.clone()))
            }));
        }
        let begin = on_begin_reset.clone();
        row = row.child(button_secondary_state(
            nsh_core::t!("settings.users_reset"),
            blocked,
            move || {
                let b = begin.clone();
                b(id);
            },
        ));
        let change = UserChange {
            id,
            username: action_username.clone(),
            role: None,
        };
        row = row.child(button_danger_outline(
            nsh_core::t!("settings.users_delete"),
            blocked,
            move || confirm.set(Some(change.clone())),
        ));
        row
    });

    let head = view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .flex_wrap()
        .child(info_row)
        .child(actions);

    let reset_form = when(
        move || reset_target.get() == Some(id),
        move || {
            let cancel = on_cancel_reset.clone();
            let submit_btn = on_reset_password.clone();
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(inline_alert(
                    t!("core5_users_reset_scope", name = username.as_str()),
                    || Tone::Warning,
                ))
                .child(field_group(
                    nsh_core::t!("settings.users_password"),
                    password_field(
                        nsh_core::t!("settings.users_reset_password_placeholder"),
                        reset_password,
                        move |value| reset_password.set(value),
                    )
                    .readonly(move || busy.get()),
                    None,
                ))
                .child(when(
                    move || is_error.get() && !message.with(|m| m.is_empty()),
                    move || error_state(message),
                ))
                .child(
                    action_group()
                        .child(button_secondary_state(
                            nsh_core::t!("settings.users_reset_cancel"),
                            move || busy.get(),
                            move || {
                                message.set(SharedString::default());
                                cancel();
                            },
                        ))
                        .child(danger_confirm_button(
                            nsh_core::t!("settings.users_reset_confirm"),
                            t!("infra4_submitting"),
                            move || busy.get(),
                            move || submit_btn(id),
                        )),
                )
        },
    );

    view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(head)
        .child(reset_form)
}

fn users_card(state: &UsersCardState) -> View {
    let loading = state.loading;
    let error = state.error;
    let message = state.message;
    let is_error = state.is_error;
    let busy = state.busy;
    let new_username = state.new_username;
    let new_password = state.new_password;
    let new_role = state.new_role;
    let on_load = state.on_load.clone();
    let on_create = state.on_create.clone();
    let on_delete = state.on_delete.clone();
    let on_set_role = state.on_set_role.clone();
    let rows_state = state.clone();
    let reset_target = state.reset_target;
    let (confirm, confirm_dialog) = settings_confirmations(
        message,
        is_error,
        move || busy.get(),
        |change: &UserChange| match &change.role {
            Some(role) => (
                t!("settings.users_role_set", role = role_label(role)),
                t!(
                    "core5_users_role_scope",
                    name = change.username.as_str(),
                    role = role_label(role)
                ),
            ),
            None => (
                t!("settings.users_delete"),
                t!("core5_users_delete_scope", name = change.username.as_str()),
            ),
        },
        move |change| match change.role {
            Some(role) => on_set_role(change.id, role),
            None => on_delete(change.id),
        },
    );

    let roles_signal = state.roles;
    let role_chips = dynamic(move || {
        let mut chips = view().flex_row().items_center().gap(px(6.0)).flex_wrap();
        let mut list: Vec<(String, String)> = roles_signal
            .get()
            .into_iter()
            .map(|role| (role.name.clone(), role_label(&role.name)))
            .collect();
        if list.is_empty() {
            list = ["admin", "operator", "viewer"]
                .into_iter()
                .map(|name| (name.to_string(), role_label(name)))
                .collect();
        }
        for (value, label) in list {
            chips = chips.child(role_chip(label, value, new_role, move |picked| {
                new_role.set(picked);
            }));
        }
        chips
    });

    card()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .flex_wrap()
                .child(
                    text(nsh_core::t!("settings.users_title"))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(button_secondary_state(
                    busy_label(
                        nsh_core::t!("settings.users_refresh"),
                        t!("core5_refreshing"),
                        move || loading.get(),
                    ),
                    move || loading.get() || busy.get(),
                    move || on_load(),
                )),
        )
        .child(
            text(nsh_core::t!("settings.users_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .w_full()
                .flex_col()
                .gap(px(8.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_wrap()
                        .child(view().flex_1().min_w(px(160.0)).child(field_group(
                            nsh_core::t!("settings.users_username"),
                            text_field(
                                nsh_core::t!("settings.users_username_placeholder"),
                                new_username,
                                move |value| new_username.set(value),
                            ),
                            None,
                        )))
                        .child(
                            view().flex_1().min_w(px(160.0)).child(field_group(
                                nsh_core::t!("settings.users_password"),
                                password_field(
                                    nsh_core::t!("settings.users_password_placeholder"),
                                    new_password,
                                    move |value| new_password.set(value),
                                )
                                .readonly(move || busy.get()),
                                None,
                            )),
                        )
                        .child(
                            view()
                                .flex_col()
                                .gap(px(5.0))
                                .child(
                                    text(nsh_core::t!("settings.users_role"))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().foreground),
                                )
                                .child(role_chips),
                        )
                        .child(button_primary_state(
                            move || {
                                if busy.get() {
                                    nsh_core::t!("settings.users_creating")
                                } else {
                                    nsh_core::t!("settings.users_create")
                                }
                            },
                            move || busy.get() || reset_target.with(Option::is_some),
                            move || on_create(),
                        )),
                )
                .child(when(
                    move || {
                        confirm.with(Option::is_none)
                            && reset_target.with(Option::is_none)
                            && !message.with(|m| m.is_empty())
                    },
                    move || {
                        inline_alert(
                            move || message.get(),
                            move || {
                                if is_error.get() {
                                    Tone::Danger
                                } else {
                                    Tone::Success
                                }
                            },
                        )
                    },
                ))
                .child(when(
                    move || error.get().is_some(),
                    move || inline_alert(move || error.get().unwrap_or_default(), || Tone::Danger),
                )),
        )
        .child(dynamic(move || {
            let list = rows_state.items.get();
            if list.is_empty() {
                if loading.get() {
                    return loading_state(nsh_core::t!("core3_users_loading")).into_element();
                }
                if error.get().is_none() {
                    return empty_state(
                        nsh_core::t!("settings.users_empty"),
                        Some(nsh_core::t!("core3_users_empty_desc")),
                        None,
                    )
                    .into_element();
                }
                return view().into_element();
            }
            let mut col = view().w_full().min_w(px(0.0)).flex_col();
            for user in list {
                col = col.child(user_row(&rows_state, user, confirm));
            }
            col.into_element()
        }))
        .child(confirm_dialog)
}

#[derive(Clone, PartialEq)]
enum SessionChange {
    One { id: String, ip: String },
    Others,
}

fn sessions_card(state: &SessionsCardState) -> View {
    let items = state.items;
    let loading = state.loading;
    let error = state.error;
    let message = state.message;
    let is_error = state.is_error;
    let revoking_others = state.revoking_others;
    let refresh = state.on_refresh.clone();
    let empty_refresh = state.on_refresh.clone();
    let revoke = state.on_revoke.clone();
    let revoke_others = state.on_revoke_others.clone();
    let (confirm, confirm_dialog) = settings_confirmations(
        message,
        is_error,
        move || revoking_others.get(),
        |action: &SessionChange| match action {
            SessionChange::One { ip, .. } => (
                t!("settings.sessions_kick"),
                t!("core5_session_revoke_scope", ip = ip.as_str()),
            ),
            SessionChange::Others => (
                t!("settings.sessions_revoke_others"),
                t!("core5_sessions_revoke_scope"),
            ),
        },
        move |action| match action {
            SessionChange::One { id, .. } => revoke(id),
            SessionChange::Others => revoke_others(),
        },
    );

    card()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .flex_wrap()
                .child(
                    view()
                        .flex_col()
                        .gap(px(4.0))
                        .min_w(px(0.0))
                        .child(
                            text(nsh_core::t!("settings.sessions_title"))
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(
                            text(nsh_core::t!("settings.sessions_desc"))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child({
                            let refresh = refresh.clone();
                            button_secondary_state(
                                busy_label(
                                    nsh_core::t!("common.refresh"),
                                    t!("core5_refreshing"),
                                    move || loading.get(),
                                ),
                                move || loading.get() || revoking_others.get(),
                                move || refresh(),
                            )
                        })
                        .child(button_danger_outline(
                            nsh_core::t!("settings.sessions_revoke_others"),
                            move || {
                                loading.get()
                                    || revoking_others.get()
                                    || !items.with(|items| items.iter().any(|item| !item.current))
                            },
                            move || confirm.set(Some(SessionChange::Others)),
                        )),
                ),
        )
        .child(when(
            move || error.get().is_some(),
            move || {
                inline_alert(
                    move || {
                        error
                            .get()
                            .map(|s| {
                                nsh_core::t!("settings.sessions_load_error", detail = s.to_string())
                            })
                            .unwrap_or_default()
                    },
                    || Tone::Danger,
                )
            },
        ))
        .child(when(
            move || !message.get().is_empty(),
            move || {
                inline_alert(
                    move || message.get(),
                    move || {
                        if is_error.get() {
                            Tone::Danger
                        } else {
                            Tone::Success
                        }
                    },
                )
            },
        ))
        .child(when(
            move || loading.get() && items.with(Vec::is_empty),
            move || loading_state(nsh_core::t!("core3_sessions_loading")),
        ))
        .child(when(
            move || !loading.get() && items.with(Vec::is_empty) && error.with(Option::is_none),
            move || {
                let refresh = empty_refresh.clone();
                empty_state(
                    nsh_core::t!("settings.sessions_empty"),
                    Some(nsh_core::t!("core3_sessions_empty_desc")),
                    Some(
                        button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            move || loading.get(),
                            move || refresh(),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(each(
            move || items.get(),
            |item: &SessionItem| item.id_text(),
            move |item: ReadSignal<SessionItem>, _| {
                session_row(item, confirm, move || {
                    loading.get() || revoking_others.get()
                })
            },
        ))
        .child(confirm_dialog)
}

fn session_row(
    item: ReadSignal<SessionItem>,
    confirm: Signal<Option<SessionChange>>,
    busy: impl Fn() -> bool + Copy + 'static,
) -> View {
    let current = move || item.with(|entry| entry.current);
    let ip = move || item.with(|entry| audit_dash(entry.ip.clone()));
    let avatar_name = move || Some(SharedString::from(ip()));
    let user_agent = move || item.with(|entry| audit_dash(entry.user_agent.clone()));
    let created = move || item.get().created_at.format();
    let last_active = move || item.get().last_active_at.format();
    let expires = move || item.get().expires_at.format();

    view()
        .w_full()
        .flex_col()
        .min_w(px(0.0))
        .overflow_hidden()
        .gap(px(6.0))
        .py(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_wrap()
                        .child(
                            avatar()
                                .size(px(24.0))
                                .rounded(px(12.0))
                                .overflow_hidden()
                                .name(avatar_name)
                                .accessibility_label("")
                                .fallback_class(
                                    "flex items-center justify-center text-[10px] font-medium",
                                )
                                .fallback_style(|s| {
                                    s.bg(move || theme().muted.opacity(0.45))
                                        .text_color(move || theme().muted_foreground)
                                }),
                        )
                        .child(
                            text(ip)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                        )
                        .child(when(
                            move || item.with(|entry| !entry.ip.trim().is_empty()),
                            move || {
                                copy_button(t!("core5_ip_address"), move || {
                                    item.with_untracked(|entry| entry.ip.clone().into())
                                })
                            },
                        ))
                        .child(when(current, move || {
                            status_badge(nsh_core::t!("settings.sessions_current"), || {
                                Tone::Success
                            })
                        })),
                )
                .child(when(
                    move || !current(),
                    move || {
                        button_danger_outline(
                            nsh_core::t!("settings.sessions_kick"),
                            busy,
                            move || {
                                confirm.set(Some(SessionChange::One {
                                    id: item.with_untracked(SessionItem::id_text),
                                    ip: ip(),
                                }))
                            },
                        )
                    },
                )),
        )
        .child(with_text_tooltip(td_muted(user_agent), user_agent))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .flex_wrap()
                .child(
                    text(move || {
                        nsh_core::t!("settings.sessions_active_line", time = last_active())
                    })
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(move || nsh_core::t!("settings.sessions_created_line", time = created()))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(move || nsh_core::t!("settings.sessions_expires_line", time = expires()))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
}

// ---------------------------------------------------------------------------
// 审计日志页
// ---------------------------------------------------------------------------

fn audit_result_tone(result: &str) -> Tone {
    match result.trim().to_ascii_lowercase().as_str() {
        "success" | "ok" | "allowed" | "succeeded" | "completed" => Tone::Success,
        "warning" | "warn" => Tone::Warning,
        "failure" | "failed" | "error" | "denied" | "blocked" | "locked" | "rejected" => {
            Tone::Danger
        }
        _ => Tone::Muted,
    }
}

fn audit_result_label(result: &str) -> String {
    match result.trim().to_ascii_lowercase().as_str() {
        "" => nsh_core::t!("common.unknown"),
        "success" | "ok" | "allowed" | "succeeded" | "completed" => {
            nsh_core::t!("audit.result_success")
        }
        "warning" | "warn" => nsh_core::t!("audit.result_warning"),
        "failure" | "failed" | "error" | "denied" | "blocked" | "locked" | "rejected" => {
            nsh_core::t!("audit.result_failure")
        }
        _ => result.to_string(),
    }
}

fn audit_action_label(action: &str) -> String {
    let lower = action.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" => nsh_core::t!("common.unknown"),
        "process.signal" => nsh_core::t!("audit.action_process"),
        "service.action" => nsh_core::t!("audit.action_service"),
        "service.unit_save" => nsh_core::t!("audit.action_unit_save"),
        "service.unit_rollback" => nsh_core::t!("audit.action_unit_rollback"),
        "cron.save" => nsh_core::t!("audit.action_cron_save"),
        "cron.toggle" => nsh_core::t!("audit.action_cron_toggle"),
        "module.enable" => nsh_core::t!("audit.action_module_enable"),
        "module.disable" => nsh_core::t!("audit.action_module_disable"),
        "module.config" => nsh_core::t!("audit.action_module_config"),
        "docker.container.start" => nsh_core::t!("audit.action_docker_container_start"),
        "docker.container.stop" => nsh_core::t!("audit.action_docker_container_stop"),
        "docker.container.restart" => nsh_core::t!("audit.action_docker_container_restart"),
        "docker.container.pause" => nsh_core::t!("audit.action_docker_container_pause"),
        "docker.container.unpause" => nsh_core::t!("audit.action_docker_container_unpause"),
        "docker.container.kill" => nsh_core::t!("audit.action_docker_container_kill"),
        "docker.container.remove" => nsh_core::t!("audit.action_docker_container_remove"),
        "docker.image.remove" => nsh_core::t!("audit.action_docker_image_remove"),
        "docker.network.remove" => nsh_core::t!("audit.action_docker_network_remove"),
        "docker.volume.remove" => nsh_core::t!("audit.action_docker_volume_remove"),
        "docker.volume.prune" => nsh_core::t!("audit.action_docker_volume_prune"),
        "docker.images.prune" => nsh_core::t!("audit.action_docker_images_prune"),
        "docker.containers.prune" => nsh_core::t!("audit.action_docker_containers_prune"),
        "docker.networks.prune" => nsh_core::t!("audit.action_docker_networks_prune"),
        "docker.build_cache.prune" => nsh_core::t!("audit.action_docker_build_cache_prune"),
        "docker.compose.up" => nsh_core::t!("audit.action_docker_compose_up"),
        "docker.compose.down" => nsh_core::t!("audit.action_docker_compose_down"),
        "docker.compose.restart" => nsh_core::t!("audit.action_docker_compose_restart"),
        "docker.compose.stop" => nsh_core::t!("audit.action_docker_compose_stop"),
        "docker.compose.start" => nsh_core::t!("audit.action_docker_compose_start"),
        "docker.compose.pull" => nsh_core::t!("audit.action_docker_compose_pull"),
        "docker.compose.write" => nsh_core::t!("audit.action_docker_compose_write"),
        "docker.compose.rollback" => nsh_core::t!("audit.action_docker_compose_rollback"),
        "toolbox.network.port" => nsh_core::t!("audit.action_toolbox_network_port"),
        "toolbox.network.dns" => nsh_core::t!("audit.action_toolbox_network_dns"),
        "toolbox.network.trace" => nsh_core::t!("audit.action_toolbox_network_trace"),
        "toolbox.cleanup.run" => nsh_core::t!("audit.action_toolbox_cleanup"),
        "toolbox.supervisor.start" => nsh_core::t!("audit.action_toolbox_supervisor_start"),
        "toolbox.supervisor.stop" => nsh_core::t!("audit.action_toolbox_supervisor_stop"),
        "toolbox.supervisor.restart" => nsh_core::t!("audit.action_toolbox_supervisor_restart"),
        _ if lower.starts_with("docker.") => nsh_core::t!("audit.action_docker"),
        _ if lower.starts_with("toolbox.") => nsh_core::t!("audit.action_toolbox"),
        _ if lower.contains("logout") => nsh_core::t!("audit.action_logout"),
        _ if lower.contains("login") => nsh_core::t!("audit.action_login"),
        _ if lower.contains("onboard") || lower.contains("setup") || lower.contains("init") => {
            nsh_core::t!("audit.action_onboarding")
        }
        _ if lower.contains("password") => nsh_core::t!("audit.action_password"),
        _ if lower.contains("session") => nsh_core::t!("audit.action_session"),
        _ if lower.starts_with("users.") => nsh_core::t!("audit.action_users"),
        _ if lower.starts_with("roles.") => nsh_core::t!("audit.action_roles"),
        _ if lower.starts_with("api_key.") => nsh_core::t!("audit.action_api_key"),
        _ if lower.contains("setting") || lower.contains("theme") => {
            nsh_core::t!("audit.action_settings")
        }
        _ => action.to_string(),
    }
}

fn audit_dash(value: String) -> String {
    if value.trim().is_empty() {
        nsh_core::t!("common.unknown").to_string()
    } else {
        value
    }
}

fn audit_detail(selected: Signal<Option<AuditLogItem>>) -> impl IntoElement {
    let value = move |field: fn(&AuditLogItem) -> String| {
        selected.with(|item| item.as_ref().map(field).unwrap_or_default())
    };
    let detail = value(|item| audit_dash(item.detail.clone()));
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(copyable_row(t!("core5_audit_id"), move || {
            value(AuditLogItem::id_text)
        }))
        .child(kv_row(
            t!("audit.col_time"),
            value(|item| item.created_at.format()),
        ))
        .child(kv_row(
            t!("audit.col_action"),
            value(|item| audit_action_label(&item.action)),
        ))
        .child(kv_row(
            t!("audit.col_actor"),
            value(|item| audit_dash(item.actor.clone())),
        ))
        .child(copyable_row(t!("audit.col_ip"), move || {
            value(|item| item.ip.clone())
        }))
        .child(copyable_row(t!("audit.col_target"), move || {
            value(|item| item.target.clone())
        }))
        .child(crate::hub_ui::pre_text(detail));
    let close = move || selected.set(None);
    let footer = action_group().child(button_secondary_state(t!("common.close"), || false, close));
    modal_frame(
        ModalFrame::new(t!("core5_audit_detail"), 640.0, Rc::new(close), body).footer(footer),
    )
}

fn audit_row(item: ReadSignal<AuditLogItem>, selected: Signal<Option<AuditLogItem>>) -> View {
    let created = move || item.get().created_at.format();
    let action = move || audit_action_label(&item.get().action);
    let target = move || audit_dash(item.get().target);
    let actor = move || audit_dash(item.get().actor);
    let ip = move || audit_dash(item.get().ip);
    let detail = move || audit_dash(item.get().detail);
    let duration = move || nsh_core::t!("audit.duration_value", ms = item.get().duration_ms);
    let result_label = move || audit_result_label(&item.get().result);
    let result_tone = move || audit_result_tone(&item.get().result);

    table_row()
        .child(view().w(px(148.0)).flex_none().child(td(created)))
        .child(view().w(px(96.0)).flex_none().child(td(action)))
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(with_text_tooltip(td(actor), actor)),
        )
        .child(
            view()
                .w(px(112.0))
                .flex_none()
                .child(with_text_tooltip(td_muted(ip), ip)),
        )
        .child(
            with_text_tooltip(td(target), target)
                .flex_1()
                .min_w(px(120.0)),
        )
        .child(
            with_text_tooltip(td_muted(detail), detail)
                .flex_1()
                .min_w(px(120.0)),
        )
        .child(
            view()
                .w(px(84.0))
                .flex_none()
                .child(status_badge(result_label, result_tone)),
        )
        .child(
            view()
                .w(px(64.0))
                .flex_none()
                .flex_row()
                .justify_end()
                .child(td_muted(duration)),
        )
        .child(labeled_icon_button(
            Icon::ChevronRight,
            t!("core5_audit_detail"),
            || false,
            || false,
            move || selected.set(Some(item.get_untracked())),
        ))
}

pub fn audit_logs_page(state: AuditPageState) -> impl IntoElement {
    let items = state.items;
    let total = state.total;
    let page = state.page;
    let page_size = state.page_size;
    let action = state.action;
    let loading = state.loading;
    let error = state.error;
    let selected = signal(None::<AuditLogItem>);

    let total_pages = move || {
        let size = page_size.get().max(1);
        total.get().div_ceil(size).max(1)
    };

    let filter_loader = state.on_load.clone();
    let refresh_loader = state.on_load.clone();
    let prev_loader = state.on_load.clone();
    let next_loader = state.on_load.clone();
    let empty_loader = state.on_load.clone();

    let header = table_head()
        .child(
            view()
                .w(px(148.0))
                .flex_none()
                .child(th(nsh_core::t!("audit.col_time"))),
        )
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(th(nsh_core::t!("audit.col_action"))),
        )
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(th(nsh_core::t!("audit.col_actor"))),
        )
        .child(
            view()
                .w(px(112.0))
                .flex_none()
                .child(th(nsh_core::t!("audit.col_ip"))),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(120.0))
                .child(th(nsh_core::t!("audit.col_target"))),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(120.0))
                .child(th(nsh_core::t!("audit.col_detail"))),
        )
        .child(
            view()
                .w(px(84.0))
                .flex_none()
                .child(th(nsh_core::t!("audit.col_result"))),
        )
        .child(
            view()
                .w(px(64.0))
                .flex_none()
                .child(th(nsh_core::t!("audit.col_duration"))),
        )
        .child(view().w(px(28.0)).flex_none());

    let table = table_panel()
        .child(header)
        .child(when(
            move || loading.get() && items.with(Vec::is_empty),
            move || loading_state(nsh_core::t!("audit.loading")),
        ))
        .child(when(
            move || !loading.get() && items.with(Vec::is_empty) && error.with(Option::is_none),
            move || {
                let loader = empty_loader.clone();
                empty_state(
                    nsh_core::t!("audit.empty"),
                    Some(nsh_core::t!("core3_audit_empty_desc")),
                    Some(
                        button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            move || loading.get(),
                            move || {
                                let current_action = action.get_untracked();
                                let current_page = page.get_untracked().max(1);
                                (loader)(current_action, current_page);
                            },
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(each(
            move || items.get(),
            |item: &AuditLogItem| item.id_text(),
            move |item: ReadSignal<AuditLogItem>, _| audit_row(item, selected),
        ));

    page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(toolbar(
                {
                    let items: Vec<SelectItem> = AUDIT_ACTIONS
                        .iter()
                        .enumerate()
                        .map(|(idx, (_, key))| SelectItem::new(idx.to_string(), nsh_core::t!(*key)))
                        .collect();
                    let titles = items.clone();
                    let trigger = view()
                        .w(px(220.0))
                        .h(px(30.0))
                        .px(px(10.0))
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(move || theme().input)
                        .bg(move || theme().background)
                        .child(td(move || {
                            let current = action.get().to_string();
                            titles
                                .iter()
                                .find(|item| item.value.as_ref() == current.as_str())
                                .map(|item| item.title.to_string())
                                .unwrap_or(current)
                        }))
                        .child(
                            ui_icon(Icon::ChevronDown, 14.0)
                                .text_color(move || theme().muted_foreground),
                        );
                    view().w(px(220.0)).child(
                        select()
                            .w_full()
                            .accessibility_label(nsh_core::t!("audit.col_action"))
                            .items(items)
                            .trigger(trigger)
                            .popup_class("rounded-md border border-border bg-card p-1")
                            .item_class(
                                "rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted",
                            )
                            .value(move || action.get().to_string())
                            .on_change(move |picked: &Option<SharedString>| {
                                if let Some(idx) =
                                    picked.as_ref().and_then(|v| v.parse::<usize>().ok())
                                {
                                    (filter_loader)(idx, 1);
                                }
                            }),
                    )
                },
                action_group().child({
                    let loader = refresh_loader.clone();
                    button_secondary_state(
                        busy_label(
                            nsh_core::t!("common.refresh"),
                            t!("core5_refreshing"),
                            move || loading.get(),
                        ),
                        move || loading.get(),
                        move || {
                            let current_action = action.get_untracked();
                            let current_page = page.get_untracked().max(1);
                            loader(current_action, current_page);
                        },
                    )
                }),
            ))
            .child(dynamic(move || {
                let list = items.get();
                if list.is_empty() {
                    return None;
                }
                let (mut ok, mut warn, mut fail) = (0usize, 0usize, 0usize);
                for item in &list {
                    match audit_result_tone(&item.result) {
                        Tone::Success => ok += 1,
                        Tone::Warning => warn += 1,
                        Tone::Danger => fail += 1,
                        _ => {}
                    }
                }
                Some(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(status_badge(
                            format!("{} {ok}", nsh_core::t!("audit.result_success")),
                            || Tone::Success,
                        ))
                        .child(status_badge(
                            format!("{} {warn}", nsh_core::t!("audit.result_warning")),
                            || Tone::Warning,
                        ))
                        .child(status_badge(
                            format!("{} {fail}", nsh_core::t!("audit.result_failure")),
                            || Tone::Danger,
                        )),
                )
            }))
            .child(when(
                move || error.get().is_some(),
                move || error_state(move || error.get().map(|s| s.to_string()).unwrap_or_default()),
            ))
            .child(
                scroll()
                    .horizontal()
                    .w_full()
                    .min_w(px(0.0))
                    .child(view().w_full().min_w(px(1000.0)).child(table)),
            )
            .child(pagination_bar(
                move || nsh_core::t!("audit.total", total = total.get()),
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child({
                        let loader = prev_loader.clone();
                        button_secondary_state(
                            nsh_core::t!("audit.prev"),
                            move || page.get() <= 1 || loading.get(),
                            move || {
                                let current = page.get_untracked();
                                if current > 1 {
                                    loader(action.get_untracked(), current - 1);
                                }
                            },
                        )
                    })
                    .child(
                        text(move || {
                            nsh_core::t!(
                                "audit.page_info",
                                page = page.get(),
                                pages = total_pages()
                            )
                        })
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                    )
                    .child({
                        let loader = next_loader.clone();
                        button_secondary_state(
                            nsh_core::t!("audit.next"),
                            move || loading.get() || page.get() >= total_pages(),
                            move || {
                                let current = page.get_untracked();
                                if current < total_pages() {
                                    loader(action.get_untracked(), current + 1);
                                }
                            },
                        )
                    }),
            ))
            .child(when(
                move || selected.with(Option::is_some),
                move || audit_detail(selected),
            )),
    )
}

pub fn placeholder_page(title: String, subtitle: String, phase: String) -> impl IntoElement {
    ui::placeholder(title, subtitle, phase, nsh_core::t!("placeholder.hint"))
}

#[cfg(test)]
mod account_tests {
    use super::*;

    #[test]
    fn role_labels_cover_all_roles() {
        crate::with_page_owner(|| {
            assert_eq!(
                role_label("admin"),
                nsh_core::t!("settings.role_admin").to_string()
            );
            assert_eq!(
                role_label("operator"),
                nsh_core::t!("settings.role_operator").to_string()
            );
            assert_eq!(
                role_label("viewer"),
                nsh_core::t!("settings.role_viewer").to_string()
            );
            assert_eq!(role_label("custom"), "custom");
        });
    }
}
