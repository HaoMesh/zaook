//! zaook 页面：概览、设置、审计日志与后续阶段占位页。

use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::SvgPaint;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    AUDIT_ACTIONS, AuditLogItem, HealthData, SessionItem, SystemInfoData, ThemeMode,
    monitor::MonitorState,
    rbac_ui::{RoleItem, SettingsRbacState, api_keys_card, can, login_logs_card, roles_card},
    ui::{
        self, Tone, button_danger, button_danger_outline, button_primary_state, button_secondary,
        button_secondary_state, card, field_group, filter_chip, inline_alert, kv_row,
        password_field, status_badge, text_field, theme_option,
    },
    ui_layout::{
        SIDE_NAV_W, action_group, chip_group, empty_state, error_state, form_cell, form_grid,
        loading_state, page_shell, pagination_bar, side_nav_item, split_content, split_layout,
        table_head, table_panel, table_row, td, td_muted, th, toolbar,
    },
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
                        .text_size(px(14.0))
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
        .child(badge_kv_row(
            nsh_core::t!("overview.status"),
            status_badge(status_text, badge_tone),
        ))
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.uptime"), move || {
                    health
                        .get()
                        .map(|h| format_uptime(h.uptime_seconds))
                        .unwrap_or_else(dash)
                })),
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
        .child(
            text(move || {
                nsh_core::t!(
                    "overview.updated_at",
                    time = format_clock_utc8(last_updated.get())
                )
            })
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        )
}

fn system_card(sysinfo: Signal<Option<SystemInfoData>>) -> View {
    let field = move |f: fn(&SystemInfoData) -> String| -> String {
        sysinfo.get().map(|s| f(&s)).unwrap_or_else(dash)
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
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.hostname"), move || {
                    field(|s| s.hostname.clone())
                })),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.config_path"), move || {
                    field(|s| s.config_path.clone())
                })),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.db_path"), move || {
                    field(|s| s.db_path.clone())
                })),
        )
        .child(
            view()
                .flex_col()
                .child(kv_row(nsh_core::t!("overview.log_dir"), move || {
                    field(|s| s.log_dir.clone())
                })),
        )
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

fn metric_line(label: String, value: impl Fn() -> String + 'static) -> View {
    view()
        .flex_1()
        .min_w(px(160.0))
        .flex_col()
        .gap(px(6.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    text(label)
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(value)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                ),
        )
}

fn usage_bar(
    label: String,
    value: impl Fn() -> String + 'static,
    ratio: impl Fn() -> f32 + 'static,
) -> View {
    view()
        .flex_1()
        .min_w(px(160.0))
        .flex_col()
        .gap(px(6.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    text(label)
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(value)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                ),
        )
        .child(
            view()
                .w_full()
                .h(px(5.0))
                .rounded_full()
                .bg(move || theme().muted)
                .child(
                    view()
                        .w(move || relative(ratio().clamp(0.0, 1.0)))
                        .h_full()
                        .rounded_full()
                        .bg(move || theme().primary),
                ),
        )
}

fn sparkline(hist: nsh_core::prelude::Signal<Vec<f64>>, w: f32, h: f32) -> Painter {
    let data = hist.get();
    let mut p = Painter::new()
        .stroke_style_from_view(SvgPaint::CurrentColor)
        .line_width(1.0)
        .global_alpha(0.15);
    for gy in [h * 0.25_f32, h * 0.5_f32, h * 0.75_f32] {
        p = p.begin_path().move_to(0.0, gy).line_to(w, gy).stroke();
    }
    p = p.global_alpha(1.0).line_width(2.0);
    let take = data.len().min(60);
    if take > 1 {
        let start = data.len() - take;
        for i in 0..take {
            let x = i as f32 / (take - 1) as f32 * w;
            let pct = data[start + i].clamp(0.0, 100.0) as f32;
            let y = h - (pct / 100.0) * h;
            p = if i == 0 {
                p.begin_path().move_to(x, y)
            } else {
                p.line_to(x, y)
            };
        }
        p = p.stroke();
    }
    p
}

fn live_history_charts(monitor: MonitorState) -> View {
    let cpu_hist = monitor.cpu_hist;
    let mem_hist = monitor.mem_hist;
    view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .gap(px(20.0))
        .child(
            view()
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(nsh_core::t!("pages.cpu_history"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    canvas(move || sparkline(cpu_hist, 320.0, 56.0))
                        .w(px(320.0))
                        .h(px(56.0))
                        .text_color(move || theme().primary),
                ),
        )
        .child(
            view()
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(nsh_core::t!("pages.memory_history"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    canvas(move || sparkline(mem_hist, 320.0, 56.0))
                        .w(px(320.0))
                        .h(px(56.0))
                        .text_color(move || {
                            theme().color("success").unwrap_or_else(|| theme().primary)
                        }),
                ),
        )
}

fn live_monitor_card(monitor: MonitorState) -> View {
    let latest = monitor.latest;
    card()
        .flex_col()
        .gap(px(12.0))
        .child(
            text(nsh_core::t!("desktop_ui.widget_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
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
) -> impl IntoElement {
    scroll().flex_1().w_full().min_w(px(0.0)).child(
        view()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .gap(px(12.0))
            .px(px(16.0))
            .py(px(14.0))
            .child(when(
                move || load_error.get().is_some(),
                move || error_card(load_error),
            ))
            .child(
                when(monitor_enabled, move || live_monitor_card(monitor.clone()))
                    .otherwise(monitor_disabled_hint),
            )
            .child(when(
                move || wide.get(),
                move || {
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .gap(px(12.0))
                        .items_start()
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .child(health_card(health, last_updated, on_refresh)),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .child(system_card(sysinfo)),
                        )
                },
            ))
            .child(when(
                move || !wide.get(),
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

fn theme_tile(
    mode: ThemeMode,
    theme_mode: Signal<ThemeMode>,
    on_save: impl Fn(ThemeMode) + Copy + 'static,
) -> impl IntoElement {
    let title = match mode {
        ThemeMode::System => nsh_core::t!("settings.theme_system"),
        ThemeMode::Light => nsh_core::t!("settings.theme_light"),
        ThemeMode::Dark => nsh_core::t!("settings.theme_dark"),
    };
    let desc = match mode {
        ThemeMode::System => nsh_core::t!("settings.theme_system_desc"),
        ThemeMode::Light => nsh_core::t!("settings.theme_light_desc"),
        ThemeMode::Dark => nsh_core::t!("settings.theme_dark_desc"),
    };
    theme_option(
        title,
        desc,
        move || theme_mode.get() == mode,
        move || on_save(mode),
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
    backups: Signal<Vec<BackupItem>>,
    busy: Signal<bool>,
    check_ok: Signal<Option<bool>>,
    check_items: Signal<Vec<CheckItem>>,
}

impl MaintState {
    fn new() -> Self {
        Self {
            msg: signal(None),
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

fn load_backups(st: MaintState) {
    st.busy.set(true);
    spawn(async move {
        match crate::api_get_authed::<BackupListData>("/api/v1/system/backups").await {
            Ok(data) => {
                st.backups.set(data.items);
                st.msg.set(None);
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
    spawn(async move {
        match crate::api_post_authed::<BackupCreateData>("/api/v1/system/backups", &json!({})).await
        {
            Ok(data) => {
                st.msg.set(Some((
                    false,
                    SharedString::from(t!("settings.maint_backup_created", name = data.name)),
                )));
                if let Ok(list) =
                    crate::api_get_authed::<BackupListData>("/api/v1/system/backups").await
                {
                    st.backups.set(list.items);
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
                            .child(
                                text(title)
                                    .max_w_full()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().foreground),
                            )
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
                .child(button_secondary(t!("settings.maint_refresh"), move || {
                    load_backups(st_refresh.clone())
                }))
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
            move || busy.get() && backups.with(Vec::is_empty),
            move || loading_state(t!("core3_maint_loading")),
        ))
        .child(when(
            move || !busy.get() && backups.with(Vec::is_empty),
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
mod panel_access;
mod resource_scopes;

struct SettingsTab {
    key: &'static str,
    permission: Option<&'static str>,
}

static SETTINGS_TABS: [SettingsTab; 13] = [
    SettingsTab {
        key: "settings.appearance_title",
        permission: None,
    },
    SettingsTab {
        key: "settings.runtime_title",
        permission: None,
    },
    SettingsTab {
        key: "settings.password_title",
        permission: None,
    },
    SettingsTab {
        key: "settings.account_title",
        permission: None,
    },
    SettingsTab {
        key: "settings.users_title",
        permission: Some("users.manage"),
    },
    SettingsTab {
        key: "rbac.roles_title",
        permission: Some("users.manage"),
    },
    SettingsTab {
        key: "rbac.api_keys_title",
        permission: Some("users.manage"),
    },
    SettingsTab {
        key: "settings.sessions_title",
        permission: None,
    },
    SettingsTab {
        key: "rbac.login_logs_title",
        permission: Some("sessions.manage"),
    },
    SettingsTab {
        key: "settings.maint_title",
        permission: None,
    },
    SettingsTab {
        key: "settings.access_title",
        permission: Some("settings.manage"),
    },
    SettingsTab {
        key: "settings.scope_title",
        permission: Some("users.manage"),
    },
    SettingsTab {
        key: "settings.ext_auth_title",
        permission: Some("settings.manage"),
    },
];

/// 设置页：左侧分区导航 + 右侧内容区，右侧内容填满剩余宽度。
#[allow(clippy::too_many_arguments)]
pub fn settings_page(
    theme_mode: Signal<ThemeMode>,
    saving: Signal<bool>,
    save_msg: Signal<SharedString>,
    save_is_error: Signal<bool>,
    sysinfo: Signal<Option<SystemInfoData>>,
    wide: Memo<bool>,
    on_save_theme: impl Fn(ThemeMode) + Copy + 'static,
    on_refresh_info: impl Fn() + Copy + 'static,
    password: PasswordCardState,
    sessions: SessionsCardState,
    account: AccountCardState,
    users: UsersCardState,
    rbac: SettingsRbacState,
) -> impl IntoElement {
    let maint = MaintState::new();
    load_backups(maint.clone());
    let section = signal(0_usize);
    let permissions = rbac.permissions;
    let roles_state = rbac.roles.clone();
    let api_keys_state = rbac.api_keys.clone();
    let login_logs_state = rbac.login_logs.clone();
    let body_users = users.clone();
    let body_password = password.clone();
    let body_account = account.clone();
    let body_sessions = sessions.clone();

    let build_nav = move |horizontal: bool| -> View {
        let mut nav = if horizontal {
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
        } else {
            view().w_full().min_w(px(0.0)).flex_col().gap(px(2.0))
        };
        for (idx, tab) in SETTINGS_TABS.iter().enumerate() {
            let key = tab.key;
            let allowed = tab
                .permission
                .map(|permission| can(permissions, permission));
            if horizontal {
                let chip = move || {
                    filter_chip(
                        nsh_core::t!(key).to_string(),
                        move || section.get() == idx,
                        move || section.set(idx),
                    )
                };
                nav = match allowed {
                    Some(allowed) => nav.child(when(allowed, chip)),
                    None => nav.child(chip()),
                };
            } else {
                let item = move || {
                    side_nav_item(
                        SharedString::from(nsh_core::t!(key)),
                        move || section.get() == idx,
                        move || section.set(idx),
                    )
                };
                nav = match allowed {
                    Some(allowed) => nav.child(when(allowed, item)),
                    None => nav.child(item()),
                };
            }
        }
        nav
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
            _ => appearance_card(theme_mode, saving, save_msg, save_is_error, on_save_theme)
                .into_element(),
        }
    };

    dynamic(move || {
        if wide.get() {
            split_layout(
                SIDE_NAV_W,
                build_nav(false),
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
                        .px(px(10.0))
                        .py(px(8.0))
                        .bg(move || theme().card)
                        .border_b_1()
                        .border_color(move || theme().border)
                        .child(build_nav(true)),
                )
                .child(split_content(render_content()))
                .into_element()
        }
    })
}

fn appearance_card(
    theme_mode: Signal<ThemeMode>,
    saving: Signal<bool>,
    save_msg: Signal<SharedString>,
    save_is_error: Signal<bool>,
    on_save_theme: impl Fn(ThemeMode) + Copy + 'static,
) -> View {
    card()
        .w_full()
        .child(
            text(nsh_core::t!("settings.appearance_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(nsh_core::t!("settings.appearance_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            form_grid()
                .child(form_cell(theme_tile(
                    ThemeMode::System,
                    theme_mode,
                    on_save_theme,
                )))
                .child(form_cell(theme_tile(
                    ThemeMode::Light,
                    theme_mode,
                    on_save_theme,
                )))
                .child(form_cell(theme_tile(
                    ThemeMode::Dark,
                    theme_mode,
                    on_save_theme,
                ))),
        )
        .child(when(
            move || saving.get(),
            move || status_badge(nsh_core::t!("settings.saving"), || Tone::Info),
        ))
        .child(when(
            move || !saving.get() && !save_msg.get().is_empty(),
            move || {
                inline_alert(
                    move || save_msg.get(),
                    move || {
                        if save_is_error.get() {
                            Tone::Danger
                        } else {
                            Tone::Success
                        }
                    },
                )
            },
        ))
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
                            Tone::Muted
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
                                            text_field(
                                                nsh_core::t!("settings.totp_code_placeholder"),
                                                code,
                                                move |value| code.set(value),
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
                        let d = on_disable.clone();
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
                                ),
                                None,
                            ))
                            .child(button_secondary_state(
                                move || {
                                    if busy.get() {
                                        nsh_core::t!("settings.totp_disable_busy")
                                    } else {
                                        nsh_core::t!("settings.totp_disable")
                                    }
                                },
                                move || busy.get(),
                                move || d(),
                            ))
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
                )),
        )
}

fn role_chip(
    label: String,
    value: String,
    selected: Signal<String>,
    on_select: impl Fn(String) + 'static,
) -> impl IntoElement {
    let active_value = value.clone();
    let active = Rc::new(move || selected.get() == active_value);
    let a1 = active.clone();
    let a2 = active.clone();
    let a3 = active;
    button()
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || {
            if a1() {
                theme().primary
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if a2() {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(|s| s.opacity(0.9))
        .on_press(move || on_select(value.clone()))
        .child(
            text(SharedString::from(label))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if a3() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn user_row(state: &UsersCardState, user: UserItem) -> View {
    let id = user.id;
    let is_current = user.current;
    let role = user.role.clone();
    let role_for_badge = role.clone();
    let totp_on = user.totp_enabled;
    let on_set_role = state.on_set_role.clone();
    let on_delete = state.on_delete.clone();
    let on_begin_reset = state.on_begin_reset.clone();
    let on_cancel_reset = state.on_cancel_reset.clone();
    let on_reset_password = state.on_reset_password.clone();
    let reset_target = state.reset_target;
    let reset_password = state.reset_password;
    let busy = state.busy;

    let info_row = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .flex_wrap()
        .child(
            text(SharedString::from(user.username))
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
        ));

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
            let setter = on_set_role.clone();
            let value = name.clone();
            row = row.child(button_secondary_state(
                SharedString::from(nsh_core::t!(
                    "settings.users_role_set",
                    role = role_label(&name)
                )),
                move || busy.get(),
                move || {
                    let f = setter.clone();
                    f(id, value.clone());
                },
            ));
        }
        let begin = on_begin_reset.clone();
        row = row.child(button_secondary_state(
            nsh_core::t!("settings.users_reset"),
            move || busy.get(),
            move || {
                let b = begin.clone();
                b(id);
            },
        ));
        let del = on_delete.clone();
        row = row.child(button_secondary_state(
            nsh_core::t!("settings.users_delete"),
            move || busy.get(),
            move || {
                let d = del.clone();
                d(id);
            },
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
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_wrap()
                .child(view().flex_1().min_w(px(180.0)).child(field_group(
                    nsh_core::t!("settings.users_password"),
                    password_field(
                        nsh_core::t!("settings.users_reset_password_placeholder"),
                        reset_password,
                        move |value| reset_password.set(value),
                    ),
                    None,
                )))
                .child(button_primary_state(
                    nsh_core::t!("settings.users_reset_confirm"),
                    move || busy.get(),
                    move || {
                        let s = submit_btn.clone();
                        s(id);
                    },
                ))
                .child(button_secondary_state(
                    nsh_core::t!("settings.users_reset_cancel"),
                    move || busy.get(),
                    move || {
                        let c = cancel.clone();
                        c();
                    },
                ))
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
    let rows_state = state.clone();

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
                    nsh_core::t!("settings.users_refresh"),
                    move || loading.get(),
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
                        .child(view().flex_1().min_w(px(160.0)).child(field_group(
                            nsh_core::t!("settings.users_password"),
                            password_field(
                                nsh_core::t!("settings.users_password_placeholder"),
                                new_password,
                                move |value| new_password.set(value),
                            ),
                            None,
                        )))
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
                            move || busy.get(),
                            move || on_create(),
                        )),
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
                col = col.child(user_row(&rows_state, user));
            }
            col.into_element()
        }))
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
                                nsh_core::t!("common.refresh"),
                                move || loading.get(),
                                move || refresh(),
                            )
                        })
                        .child({
                            let revoke_others = revoke_others.clone();
                            button_danger(
                                move || {
                                    if revoking_others.get() {
                                        nsh_core::t!("settings.sessions_revoking")
                                    } else {
                                        nsh_core::t!("settings.sessions_revoke_others")
                                    }
                                },
                                move || revoke_others(),
                            )
                        }),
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
            move || loading.get() && items.get().is_empty(),
            move || loading_state(nsh_core::t!("core3_sessions_loading")),
        ))
        .child(when(
            move || !loading.get() && items.get().is_empty() && error.get().is_none(),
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
            move |item: ReadSignal<SessionItem>, _| session_row(item, revoke.clone()),
        ))
}

fn session_row(item: ReadSignal<SessionItem>, on_revoke: Rc<dyn Fn(String)>) -> View {
    let id = item.get_untracked().id_text();
    let current = move || item.get().current;
    let ip = move || {
        let value = item.get().ip;
        if value.trim().is_empty() {
            nsh_core::t!("common.unknown")
        } else {
            value
        }
    };
    let user_agent = move || {
        let value = item.get().user_agent;
        if value.trim().is_empty() {
            nsh_core::t!("common.unknown")
        } else {
            value
        }
    };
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
                            text(ip)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                        )
                        .child(when(current, move || {
                            status_badge(nsh_core::t!("settings.sessions_current"), || {
                                Tone::Success
                            })
                        })),
                )
                .child(when(
                    move || !current(),
                    move || {
                        let revoke = on_revoke.clone();
                        let id = id.clone();
                        button_danger_outline(
                            nsh_core::t!("settings.sessions_kick"),
                            || false,
                            move || revoke(id.clone()),
                        )
                    },
                )),
        )
        .child(
            text(user_agent)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground)
                .w_full()
                .max_w_full()
                .overflow_hidden(),
        )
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

fn audit_row(item: ReadSignal<AuditLogItem>) -> View {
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
        .child(view().w(px(96.0)).flex_none().child(td(actor)))
        .child(view().w(px(112.0)).flex_none().child(td_muted(ip)))
        .child(view().flex_1().min_w(px(120.0)).child(td(target)))
        .child(view().flex_1().min_w(px(120.0)).child(td_muted(detail)))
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
}

pub fn audit_logs_page(state: AuditPageState) -> impl IntoElement {
    let items = state.items;
    let total = state.total;
    let page = state.page;
    let page_size = state.page_size;
    let action = state.action;
    let loading = state.loading;
    let error = state.error;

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
        );

    let table = table_panel()
        .child(header)
        .child(when(
            move || loading.get() && items.get().is_empty(),
            move || loading_state(nsh_core::t!("audit.loading")),
        ))
        .child(when(
            move || !loading.get() && items.get().is_empty() && error.get().is_none(),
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
            move |item: ReadSignal<AuditLogItem>, _| audit_row(item),
        ));

    page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(toolbar(
                chip_group().children(AUDIT_ACTIONS.iter().enumerate().map(
                    move |(idx, (_, key))| {
                        let loader = filter_loader.clone();
                        filter_chip(
                            nsh_core::t!(*key),
                            move || action.get() == idx,
                            move || loader(idx, 1),
                        )
                    },
                )),
                action_group().child({
                    let loader = refresh_loader.clone();
                    button_secondary_state(
                        nsh_core::t!("common.refresh"),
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
                    .child(view().w_full().min_w(px(960.0)).child(table)),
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
