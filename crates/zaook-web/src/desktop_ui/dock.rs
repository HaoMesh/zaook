use nsh_base::{button, theme};
use nsh_core::prelude::*;

use super::{AppId, CHROME_Z, Desktop, TOPBAR_HEIGHT, state::DOCK_RESERVE, window::close_button};
use crate::{
    icons::{Icon, ui_icon},
    ui::modal,
};

fn tile(app: AppId) -> View {
    let page = app.to_page();
    view()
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
                .rounded(px(6.0))
                .px(px(5.0))
                .py(px(2.0))
                .bg(move || theme().background.opacity(0.78))
                .child(
                    text(page.title())
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground),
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
                .label(app.to_page().title())
                .on_press(move |event: &PressEvent| {
                    if event.clicks == 2 || event.clicks == 0 {
                        desk.open(app);
                    } else {
                        desk.blurred.set(true);
                    }
                })
                .child(tile(app))
        }))
}

fn dock_button(desk: Desktop, app: AppId) -> nsh_base::ButtonElement {
    let page = app.to_page();
    let running = computed(move || desk.state.with(|st| st.is_visible(app)));
    let minimized = computed(move || desk.state.with(|st| st.is_minimized(app)));
    let focused = move || desk.active.get() == Some(app);
    button()
        .w(px(44.0))
        .h(px(44.0))
        .flex_col()
        .items_center()
        .justify_center()
        .pt(px(6.0))
        .gap(px(4.0))
        .rounded(px(12.0))
        .accessibility_label(move || {
            let app = page.title();
            Some(SharedString::from(if minimized.get() {
                nsh_core::t!("desktop_ui.dock_status_minimized", app = app)
            } else if running.get() {
                nsh_core::t!("desktop_ui.dock_status_running", app = app)
            } else {
                app
            }))
        })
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
            view()
                .w(px(5.0))
                .h(px(5.0))
                .rounded(px(3.0))
                .style_when(
                    move || !running.get() && !minimized.get(),
                    |s| s.invisible(),
                )
                .bg(move || {
                    if minimized.get() {
                        theme().muted_foreground
                    } else {
                        theme().primary
                    }
                }),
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
                        .accessibility_label(nsh_core::t!("desktop_ui.launchpad_title"))
                        .on_press(move || desk.launchpad.set(true))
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

pub(super) fn launchpad(desk: Desktop) -> impl IntoElement {
    let close = move || desk.launchpad.set(false);
    let panel = view()
        .flex_col()
        .gap(px(14.0))
        .p(px(20.0))
        .rounded(px(22.0))
        .shadow_xl()
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card.opacity(0.94))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(nsh_core::t!("desktop_ui.launchpad_all"))
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(close_button(close)),
        )
        .child(
            scroll()
                .w_full()
                .h(move || {
                    let rows = AppId::ALL
                        .iter()
                        .filter(|app| crate::hub_ui::visible(app.to_page().slug()))
                        .count()
                        .div_ceil(4);
                    let height = rows as f32 * 98.0 - 6.0;
                    px(height.min((desk.viewport.get().1 - 128.0).max(80.0)))
                })
                .child(
                    view().grid().grid_cols(4).gap(px(6.0)).w_full().children(
                        AppId::ALL
                            .into_iter()
                            .filter(|app| crate::hub_ui::visible(app.to_page().slug()))
                            .map(move |app| {
                                button()
                                    .h(px(92.0))
                                    .rounded(px(14.0))
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(move || theme().primary.opacity(0.12)))
                                    .accessibility_label(app.to_page().title())
                                    .on_press(move || {
                                        close();
                                        desk.open(app);
                                    })
                                    .child(tile(app))
                            }),
                    ),
                ),
        );
    modal(570.0, panel, close)
}
