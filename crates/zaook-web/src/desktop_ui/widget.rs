use nsh_base::theme;
use nsh_core::{prelude::*, t};

use super::{CHROME_Z, Desktop, TOPBAR_HEIGHT, topbar};
use crate::{
    icons::Icon,
    monitor::MonitorState,
    ui::{Tone, icon_button, status_badge, tone_fg},
    ui_layout::{action_group, error_state, loading_state, text_tooltip},
};

fn ratio_tone(ratio: f32) -> Tone {
    if ratio >= 0.90 {
        Tone::Danger
    } else if ratio >= 0.75 {
        Tone::Warning
    } else {
        Tone::Success
    }
}

fn row(label: String, value: impl Fn() -> String + Copy + 'static) -> View {
    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(4.0))
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .min_w(px(0.0))
                .max_w_full()
                .truncate()
                .tooltip(text_tooltip(value))
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

fn usage(
    label: String,
    value: impl Fn() -> String + Copy + 'static,
    ratio: impl Fn() -> f32 + Copy + 'static,
) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(5.0))
        .child(row(label, value))
        .child(
            view()
                .w_full()
                .h(px(4.0))
                .rounded_full()
                .bg(move || theme().muted)
                .child(
                    view()
                        .w(move || relative(ratio().clamp(0.0, 1.0)))
                        .h_full()
                        .rounded_full()
                        .bg(move || tone_fg(ratio_tone(ratio()))),
                ),
        )
}

pub(super) fn widget(desk: Desktop, monitor: MonitorState) -> View {
    let latest = monitor.latest;
    let connected = monitor.connected;
    let error = monitor.error;
    let status = monitor.status;
    let has_sample = move || latest.with(Option::is_some);
    let has_error = move || error.with(Option::is_some);
    let live = move || connected.get() && !has_error();
    view()
        .absolute()
        .right(px(12.0))
        .top(px(TOPBAR_HEIGHT + 12.0))
        .w(px(216.0))
        .z_index(CHROME_Z - 1)
        .flex_col()
        .gap(px(10.0))
        .rounded(px(12.0))
        .bg(move || theme().card.opacity(0.84))
        .border_1()
        .border_color(move || theme().border.opacity(0.6))
        .shadow_md()
        .p(px(12.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    action_group()
                        .flex_1()
                        .child(
                            text(t!("desktop_ui.widget_title"))
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                        )
                        .child(when(has_sample, move || {
                            status_badge(
                                move || {
                                    if live() {
                                        t!("chrome3_desktop_widget_live")
                                    } else {
                                        t!("chrome6_desktop_widget_last_sample")
                                    }
                                },
                                move || if live() { Tone::Success } else { Tone::Warning },
                            )
                            .tooltip(text_tooltip(move || status.get()))
                        })),
                )
                .child(
                    icon_button(
                        Icon::EyeOff,
                        t!("desktop_ui.widget_hide"),
                        || false,
                        || false,
                        move || desk.set_widget_visible(false),
                    )
                    .w(px(24.0))
                    .h(px(24.0))
                    .tooltip(text_tooltip(t!("desktop_ui.widget_hide"))),
                ),
        )
        .child(when(has_error, move || {
            error_state(move || error.get().unwrap_or_default())
        }))
        .child(when(
            move || !has_sample() && !has_error(),
            move || {
                loading_state(t!("chrome3_desktop_widget_waiting"))
                    .py(px(12.0))
                    .tooltip(text_tooltip(move || status.get()))
            },
        ))
        .child(when(has_sample, move || {
            view()
                .w_full()
                .flex_col()
                .gap(px(10.0))
                .child(usage(
                    t!("desktop_ui.widget_cpu"),
                    move || latest.with(|s| topbar::cpu_label(s.as_ref())),
                    move || {
                        latest.with(|s| {
                            s.as_ref().and_then(|s| s.cpu.usage_pct).unwrap_or_default() as f32
                                / 100.0
                        })
                    },
                ))
                .child(usage(
                    t!("desktop_ui.widget_memory"),
                    move || latest.with(|s| topbar::memory_label(s.as_ref(), false)),
                    move || {
                        latest.with(|s| match s.as_ref().map(|s| &s.memory) {
                            Some(m) if m.total_bytes > 0 => {
                                m.used_bytes as f32 / m.total_bytes as f32
                            }
                            _ => 0.0,
                        })
                    },
                ))
                .child(row(t!("desktop_ui.widget_network"), move || {
                    latest.with(|s| {
                        let (rx, tx) = topbar::network_rates(s.as_ref());
                        format!("↓ {rx}  ↑ {tx}")
                    })
                }))
                .child(row(t!("desktop_ui.widget_load"), move || {
                    latest.with(|s| match s {
                        Some(s) => format!(
                            "{:.2}  {:.2}  {:.2}",
                            s.load.one, s.load.five, s.load.fifteen
                        ),
                        None => t!("common.unknown"),
                    })
                }))
        }))
}
