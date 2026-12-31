use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::prelude::*;

use super::{AppId, CHROME_Z, Desktop, TOPBAR_HEIGHT, state::DOCK_RESERVE};
use crate::{
    icons::{Icon, ui_icon},
    ui::{ModalFrame, Tone, button_secondary_state, modal_frame, status_badge, tone_dot},
    ui_layout::{action_group, empty_state, error_state, text_tooltip},
};

fn tile(app: AppId, label_max_w: f32) -> View {
    let page = app.to_page();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .items_center()
        .gap(px(5.0))
        .child(
            view()
                .w(px(40.0))
                .h(px(40.0))
                .items_center()
                .justify_center()
                .rounded(px(12.0))
                .bg(move || theme().card.opacity(0.90))
                .shadow_sm()
                .child(ui_icon(page.icon(), 23.0).text_color(move || theme().primary)),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .justify_center()
                .child(
                    view()
                        .max_w(px(label_max_w))
                        .min_w(px(0.0))
                        .rounded(px(6.0))
                        .px(px(5.0))
                        .py(px(2.0))
                        .bg(move || theme().background.opacity(0.78))
                        .child(
                            text(page.title())
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        ),
                ),
        )
}

pub(super) fn shortcuts(desk: Desktop) -> View {
    view()
        .absolute()
        .top(px(TOPBAR_HEIGHT + 12.0))
        .left(px(12.0))
        .bottom(px(DOCK_RESERVE))
        .flex_col()
        .flex_wrap()
        .gap(px(6.0))
        .children(AppId::DESKTOP_SHORTCUTS.map(move |app| {
            // 原生 View 保留 clicks，Button 的 Press 事件只有 ()。
            let page = app.to_page();
            view()
                .w(px(80.0))
                .h(px(78.0))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(12.0))
                .hover(|s| s.bg(move || theme().primary.opacity(0.12)))
                .active(|s| s.bg(move || theme().primary.opacity(0.2)))
                .role(AccessibilityRole::Button)
                .focus_visible(|s| s.bg(move || theme().primary.opacity(0.12)))
                .label(page.title())
                .tooltip(text_tooltip(page.title()))
                .on_press(move |event: &PressEvent| {
                    if event.clicks == 2 || event.clicks == 0 {
                        desk.open(app);
                    } else {
                        desk.blurred.set(true);
                    }
                })
                .child(tile(app, 68.0))
        }))
}

fn dock_button(desk: Desktop, app: AppId) -> nsh_base::ButtonElement {
    let page = app.to_page();
    let running = computed(move || desk.state.with(|st| st.is_visible(app)));
    let minimized = computed(move || desk.state.with(|st| st.is_minimized(app)));
    let focused = move || desk.active.get() == Some(app);
    let status_label = move || {
        let app = page.title();
        if minimized.get() {
            nsh_core::t!("desktop_ui.dock_status_minimized", app = app)
        } else if running.get() {
            nsh_core::t!("desktop_ui.dock_status_running", app = app)
        } else {
            app
        }
    };
    button()
        .w(px(44.0))
        .h(px(44.0))
        .flex_col()
        .items_center()
        .justify_center()
        .pt(px(6.0))
        .gap(px(4.0))
        .rounded(px(12.0))
        .accessibility_label(move || Some(SharedString::from(status_label())))
        .tooltip(text_tooltip(status_label))
        .selected(focused)
        .focus_visible(|s| s.bg(move || theme().primary.opacity(0.22)))
        .style_when(focused, |s| s.bg(move || theme().primary.opacity(0.15)))
        .hover(|s| s.bg(move || theme().primary.opacity(0.22)))
        .on_press(move || {
            desk.activate(app, true);
        })
        .child(ui_icon(page.icon(), 22.0).text_color(move || {
            if focused() {
                theme().primary
            } else {
                theme().foreground
            }
        }))
        .child(
            tone_dot(move || {
                if minimized.get() {
                    Tone::Warning
                } else {
                    Tone::Success
                }
            })
            .w(px(5.0))
            .h(px(5.0))
            .style_when(
                move || !running.get() && !minimized.get(),
                |s| s.invisible(),
            ),
        )
}

pub(super) fn dock(desk: Desktop) -> View {
    view()
        .absolute()
        .bottom(px(12.0))
        .left(px(0.0))
        .w_full()
        .z_index(CHROME_Z)
        .flex_row()
        .justify_center()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .p(px(6.0))
                .rounded(px(18.0))
                .shadow_lg()
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().card.opacity(0.86))
                .child(
                    button()
                        .w(px(44.0))
                        .h(px(44.0))
                        .rounded(px(12.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(move || theme().accent))
                        .focus_visible(|s| s.bg(move || theme().accent))
                        .accessibility_label(nsh_core::t!("desktop_ui.launchpad_title"))
                        .tooltip(text_tooltip(nsh_core::t!("desktop_ui.launchpad_title")))
                        .on_press(move || desk.show_launchpad())
                        .child(ui_icon(Icon::LayoutGrid, 23.0).text_color(move || theme().primary)),
                )
                .child(
                    view()
                        .w(px(1.0))
                        .h(px(28.0))
                        .mx(px(2.0))
                        .bg(move || theme().border),
                )
                .children(AppId::DOCK_APPS.map(move |app| dock_button(desk, app)))
                // 未固定的应用也要能从 Dock 找回最小化的窗口。
                .children(
                    AppId::ALL
                        .into_iter()
                        .filter(|app| !AppId::DOCK_APPS.contains(app))
                        .map(move |app| {
                            when(
                                move || desk.state.with(|st| st.find_by_app(app).is_some()),
                                move || dock_button(desk, app),
                            )
                        }),
                ),
        )
}

fn launchpad_cols() -> u16 {
    let width = window().width.0;
    if width < 420.0 {
        2
    } else if width < 640.0 {
        3
    } else {
        4
    }
}

pub(super) fn launchpad(desk: Desktop) -> impl IntoElement {
    let close = move || {
        desk.notice.set(None);
        desk.launchpad.set(false);
    };
    let visible: Vec<AppId> = AppId::ALL
        .into_iter()
        .filter(|app| crate::hub_ui::visible(app.to_page().slug()))
        .collect();
    let body = if visible.is_empty() {
        empty_state(
            nsh_core::t!("chrome3_desktop_launchpad_empty"),
            Some(nsh_core::t!("chrome3_desktop_launchpad_empty_desc")),
            Some(
                button_secondary_state(
                    nsh_core::t!("desktop_ui.mode_switch_classic"),
                    || false,
                    move || {
                        close();
                        desk.switch_mode(false);
                    },
                )
                .into_element(),
            ),
        )
    } else {
        let count = visible.len();
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        status_badge(
                            move || {
                                nsh_core::t!("chrome3_desktop_launchpad_available", count = count)
                            },
                            || Tone::Info,
                        )
                        .flex_none(),
                    )
                    .child(
                        status_badge(nsh_core::t!("desktop_ui.experimental_badge"), || {
                            Tone::Warning
                        })
                        .flex_none(),
                    ),
            )
            .child(
                view()
                    .grid()
                    .grid_cols(launchpad_cols())
                    .gap(px(6.0))
                    .w_full()
                    .children(visible.into_iter().map(move |app| {
                        let page = app.to_page();
                        button()
                            .w_full()
                            .min_w(px(0.0))
                            .h(px(92.0))
                            .px(px(4.0))
                            .rounded(px(12.0))
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(move || theme().primary.opacity(0.12)))
                            .focus_visible(|s| s.bg(move || theme().primary.opacity(0.12)))
                            .accessibility_label(page.title())
                            .tooltip(text_tooltip(page.title()))
                            .on_press(move || {
                                if desk.open(app) {
                                    close();
                                }
                            })
                            .child(tile(app, 104.0))
                    })),
            )
    };
    let footer = view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(when(
            move || {
                desk.notice
                    .with(|notice| matches!(notice, Some((_, Tone::Danger))))
            },
            move || {
                error_state(move || {
                    desk.notice.with(|notice| {
                        notice
                            .as_ref()
                            .map_or_else(String::new, |(message, _)| message.clone())
                    })
                })
            },
        ))
        .child(action_group().justify_end().child(button_secondary_state(
            nsh_core::t!("common.close"),
            || false,
            close,
        )));
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("desktop_ui.launchpad_all"),
            570.0,
            Rc::new(close),
            body,
        )
        .subtitle(nsh_core::t!("chrome3_desktop_launchpad_subtitle"))
        .footer(footer),
    )
}
