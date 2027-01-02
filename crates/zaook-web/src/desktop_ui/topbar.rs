use std::{rc::Rc, time::Duration};

use nsh_base::{button, theme};
use nsh_core::{prelude::*, t};

use super::{CHROME_Z, Desktop, TOPBAR_HEIGHT};
use crate::{
    ThemeMode,
    command_ui::{AuthSuccess, ToastState},
    icons::{Icon, ui_icon},
    monitor::{MonitorState, Sample, fmt_bytes},
    now_ms,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_secondary_state, inline_alert,
        metrics_tone, modal_frame, status_badge,
    },
    ui_layout::{action_group, text_tooltip},
};

fn rate(values: impl Iterator<Item = f64>) -> String {
    match values.reduce(|a, b| a + b) {
        Some(sum) => format!("{}/s", fmt_bytes(sum.round() as u64)),
        None => t!("common.unknown"),
    }
}

pub(crate) fn cpu_label(sample: Option<&Sample>) -> String {
    sample
        .and_then(|s| s.cpu.usage_pct)
        .map_or_else(|| t!("common.unknown"), |pct| format!("{pct:.0}%"))
}

pub(crate) fn memory_label(sample: Option<&Sample>, compact: bool) -> String {
    match sample.map(|s| &s.memory) {
        Some(m) if m.total_bytes > 0 && compact => {
            format!("{:.0}%", m.used_bytes as f64 / m.total_bytes as f64 * 100.0)
        }
        Some(m) if m.total_bytes > 0 => {
            format!("{} / {}", fmt_bytes(m.used_bytes), fmt_bytes(m.total_bytes))
        }
        _ => t!("common.unknown"),
    }
}

pub(crate) fn network_rates(sample: Option<&Sample>) -> (String, String) {
    let interfaces = sample.map_or(&[][..], |s| s.networks.as_slice());
    let rx = rate(interfaces.iter().filter_map(|n| n.rx_bytes_per_sec));
    let tx = rate(interfaces.iter().filter_map(|n| n.tx_bytes_per_sec));
    (rx, tx)
}

pub(crate) fn metrics_label(sample: Option<&Sample>, compact: bool) -> String {
    if compact {
        return format!(
            "{} {} · {} {}",
            t!("desktop_ui.widget_cpu"),
            cpu_label(sample),
            t!("desktop_ui.widget_memory"),
            memory_label(sample, true)
        );
    }
    let (rx, tx) = network_rates(sample);
    t!(
        "desktop_ui.metrics",
        cpu = cpu_label(sample),
        memory = memory_label(sample, false),
        rx = rx,
        tx = tx
    )
}

pub(crate) fn metrics_badge(
    monitor: &MonitorState,
    compact: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let latest = monitor.latest;
    let connected = monitor.connected;
    let error = monitor.error;
    let status = monitor.status;
    let waiting = move || !connected.get() || latest.with(Option::is_none);
    let has_error = move || error.with(Option::is_some);
    let badge = button()
        .flex_none()
        .rounded(px(999.0))
        .hover(|s| s.opacity(0.88))
        .active(|s| s.opacity(0.78))
        .accessibility_label(t!("nav.monitor"))
        .on_press(|| crate::navigate("monitor"))
        .child(
            status_badge(
                move || {
                    if has_error() {
                        t!("chrome6_desktop_monitor_failed")
                    } else if waiting() {
                        t!("chrome3_desktop_widget_waiting")
                    } else {
                        latest.with(|sample| metrics_label(sample.as_ref(), compact()))
                    }
                },
                move || {
                    if has_error() {
                        Tone::Danger
                    } else if waiting() {
                        Tone::Warning
                    } else {
                        latest.with(|sample| metrics_tone(sample.as_ref()))
                    }
                },
            )
            .min_w(px(0.0))
            .max_w_full(),
        );
    crate::ui_layout::info_hover(
        badge,
        dynamic(move || {
            if let Some(reason) = error.get() {
                return view().w_full().child(inline_alert(reason, || Tone::Danger));
            }
            if waiting() {
                return view()
                    .child(text(status.get()).text_color(move || theme().muted_foreground));
            }
            let (cpu, memory, rx, tx, load, uptime) = latest.with(|sample| {
                let s = sample.as_ref();
                let (rx, tx) = network_rates(s);
                let load = s
                    .map(|v| {
                        format!(
                            "{:.2} / {:.2} / {:.2}",
                            v.load.one, v.load.five, v.load.fifteen
                        )
                    })
                    .unwrap_or_else(|| t!("common.unknown"));
                (
                    cpu_label(s),
                    memory_label(s, false),
                    rx,
                    tx,
                    load,
                    s.map_or(0, |v| v.uptime_seconds),
                )
            });
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .child(crate::ui::kv_row(t!("monitor.cpu_title"), cpu))
                .child(crate::ui::kv_row(t!("monitor.mem_title"), memory))
                .child(crate::ui::kv_row(t!("desktop_ui.widget_load"), load))
                .child(crate::ui::kv_row(t!("network_ui.rx"), rx))
                .child(crate::ui::kv_row(t!("network_ui.tx"), tx))
                .child(crate::ui::kv_row(
                    t!("overview.uptime"),
                    crate::pages::format_uptime(uptime),
                ))
        }),
    )
}

fn clock() -> impl IntoElement {
    // 与面板其他时间一样按 UTC+8 显示。定时器随本次桌面挂载的 Owner 一起释放。
    let minute = signal(now_ms() / 60_000);
    set_interval(Duration::from_secs(1), move || {
        minute.set(now_ms() / 60_000)
    });
    text(move || {
        let mut value = crate::pages::format_clock_utc8(minute.get() * 60_000);
        value.truncate(5);
        value
    })
    .text_size(px(12.0))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(move || theme().foreground)
}

fn tool(label: String, press: impl Fn() + 'static) -> nsh_base::ButtonElement {
    let tooltip_label = SharedString::from(label.clone());
    button()
        .flex_none()
        .h(px(25.0))
        .px(px(6.0))
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.bg(move || theme().accent))
        .accessibility_label(label)
        .tooltip(text_tooltip(tooltip_label))
        .on_press(press)
}

pub(super) struct Account {
    pub username: Signal<Option<SharedString>>,
    pub logout_busy: Signal<bool>,
}

fn logout_dialog(open: Signal<bool>, busy: Signal<bool>, logout: Rc<dyn Fn()>) -> impl IntoElement {
    let toasts = use_context::<ToastState>();
    let close = move || {
        if !busy.get_untracked() {
            open.set(false);
        }
    };
    let body = inline_alert(t!("chrome5_logout_impact"), || Tone::Warning);
    let working = move || busy.get();
    let label = move || {
        if busy.get() {
            t!("auth.logout_busy")
        } else {
            t!("auth.logout")
        }
    };
    let footer = action_group()
        .justify_end()
        .child(button_secondary_state(
            t!("common.cancel"),
            move || busy.get(),
            close,
        ))
        .child(
            button_danger_outline(label, working, move || {
                if !busy.get_untracked() {
                    if let Some(toasts) = toasts {
                        toasts.expect_auth(AuthSuccess::Logout);
                    }
                    logout();
                }
            })
            .accessibility_label(move || Some(SharedString::from(label())))
            .busy(working),
        );
    modal_frame(ModalFrame::new(t!("auth.logout"), 400.0, Rc::new(close), body).footer(footer))
}

pub(super) fn topbar(
    desk: Desktop,
    inbox: crate::events_ui::Inbox,
    monitor: &MonitorState,
    theme_mode: Signal<ThemeMode>,
    Account {
        username,
        logout_busy,
    }: Account,
    on_cycle_theme: impl Fn() + 'static,
    on_logout: impl Fn() + 'static,
) -> View {
    monitor.ensure_connected();
    let compact = computed(move || desk.viewport.get().0 < 1000.0);
    let switch = t!("desktop_ui.mode_switch_classic");
    let logout_open = signal(false);
    let logout = Rc::new(on_logout);
    view()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .w_full()
        .h(px(TOPBAR_HEIGHT))
        .z_index(CHROME_Z)
        .flex_row()
        .items_center()
        .gap(move || px(if compact.get() { 4.0 } else { 10.0 }))
        .px(px(10.0))
        .bg(move || theme().background.opacity(0.82))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w(px(8.0))
                .h(px(8.0))
                .rounded(px(4.0))
                .bg(move || theme().primary),
        )
        .child(
            text(t!("app.name"))
                .text_size(px(14.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(move || {
                desk.active.get().map_or_else(
                    || t!("desktop_ui.desktop_title"),
                    |app| app.to_page().title(),
                )
            })
            .max_w(move || px(if compact.get() { 96.0 } else { 180.0 }))
            .truncate()
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().foreground)
            .tooltip(text_tooltip(move || {
                desk.active.get().map_or_else(
                    || t!("desktop_ui.desktop_title"),
                    |app| app.to_page().title(),
                )
            })),
        )
        .child({
            let switch_label = SharedString::from(switch.clone());
            tool(switch.clone(), move || desk.switch_mode(false))
                .child(ui_icon(Icon::PanelRight, 14.0).text_color(move || theme().primary))
                .child(when(
                    move || !compact.get(),
                    move || {
                        text(switch_label.clone())
                            .text_size(px(11.0))
                            .text_color(move || theme().primary)
                    },
                ))
        })
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .justify_end()
                .child(metrics_badge(monitor, move || compact.get())),
        )
        .child(
            tool(t!("common.toggle_theme"), on_cycle_theme)
                .child(crate::theme_icon(theme_mode))
                .child(when(
                    move || !compact.get(),
                    move || {
                        text(move || theme_mode.get().label())
                            .text_size(px(11.0))
                            .text_color(move || theme().foreground)
                    },
                )),
        )
        .child(
            tool(t!("desktop_ui.wallpaper_picker"), move || {
                desk.wallpaper_open.update(|open| *open = !*open);
            })
            .child(ui_icon(Icon::Images, 16.0).text_color(move || theme().foreground)),
        )
        .child(inbox.button())
        .child(clock())
        .child(when(
            move || !compact.get(),
            move || {
                text(move || username.get().unwrap_or_default())
                    .max_w(px(110.0))
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
                    .tooltip(text_tooltip(move || {
                        username
                            .get()
                            .unwrap_or_else(|| SharedString::from(t!("common.unknown")))
                    }))
            },
        ))
        .child(
            tool(t!("auth.logout"), move || logout_open.set(true))
                .disabled(move || logout_busy.get())
                .busy(move || logout_busy.get())
                .disabled_style(|s| s.opacity(0.6))
                .child(
                    text(move || {
                        if logout_busy.get() {
                            t!("auth.logout_busy")
                        } else {
                            t!("auth.logout")
                        }
                    })
                    .text_size(px(12.0))
                    .text_color(move || theme().destructive),
                ),
        )
        .child(when(logout_open, move || {
            logout_dialog(logout_open, logout_busy, logout.clone())
        }))
}
