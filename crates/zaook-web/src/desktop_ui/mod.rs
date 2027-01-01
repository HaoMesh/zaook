//! 登录期共享的桌面窗口、焦点和布局；页面业务状态仍由 App 持有。
mod dock;
pub mod state;
pub(crate) mod topbar;
pub(crate) mod wallpaper;
mod widget;
mod window;

use std::collections::BTreeMap;
use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::{prelude::*, t};

use crate::{
    Page, ThemeMode,
    icons::{Icon, ui_icon},
    monitor::MonitorState,
    ui::{
        ModalFrame, Tone, button_danger, button_secondary_state, inline_alert, modal_frame,
        status_badge, tone_fg,
    },
    ui_layout::{action_group, error_state, text_tooltip},
};

pub(crate) use state::{AppId, DesktopState};
use state::{DesktopError, MAX_WINDOWS, Rect, SnapPreview, TOPBAR_HEIGHT, WindowId};
use window::DragSession;

pub(crate) const MODE_KEY: &str = "zaook.desktop.mode";
pub(crate) const OPTIN_KEY: &str = "zaook.desktop.optin";
const WALLPAPER_KEY: &str = "zaook.desktop.wallpaper";
const WIDGET_KEY: &str = "zaook.desktop.widget";
const WINDOWS_KEY: &str = "zaook.desktop.windows";
const CHROME_Z: i32 = MAX_WINDOWS as i32 + 2;

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn load_saved_windows() -> Vec<(AppId, Rect)> {
    let Some(raw) = load_flag(WINDOWS_KEY) else {
        return Vec::new();
    };
    let Ok(map) = serde_json::from_str::<BTreeMap<String, SavedRect>>(&raw) else {
        return Vec::new();
    };
    map.into_iter()
        .filter_map(|(key, r)| {
            let app = AppId::from_storage_key(&key)?;
            (r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()).then_some((
                app,
                Rect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                },
            ))
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
mod storage {
    use wasm_bindgen::{JsCast, prelude::*};

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = Window)]
        type Browser;
        #[wasm_bindgen(method, getter = localStorage, catch)]
        fn local_storage(this: &Browser) -> Result<Storage, JsValue>;

        type Storage;
        #[wasm_bindgen(method, js_name = getItem, catch)]
        fn get_item(this: &Storage, key: &str) -> Result<Option<String>, JsValue>;
        #[wasm_bindgen(method, js_name = setItem, catch)]
        fn set_item(this: &Storage, key: &str, value: &str) -> Result<(), JsValue>;
    }

    fn storage() -> Option<Storage> {
        web_sys::window()?
            .unchecked_ref::<Browser>()
            .local_storage()
            .ok()
    }

    pub(crate) fn load_flag(key: &str) -> Option<String> {
        storage()?.get_item(key).ok().flatten()
    }

    pub(crate) fn save_flag(key: &str, value: &str) {
        if let Some(store) = storage() {
            let _ = store.set_item(key, value);
        }
    }

    pub(super) fn try_save_flag(key: &str, value: &str) -> Result<(), String> {
        let window =
            web_sys::window().ok_or_else(|| nsh_core::t!("chrome5_storage_unavailable"))?;
        window
            .unchecked_ref::<Browser>()
            .local_storage()
            .and_then(|store| store.set_item(key, value))
            .map_err(|error| {
                js_sys::Reflect::get(&error, &JsValue::from_str("message"))
                    .ok()
                    .and_then(|message| message.as_string())
                    .unwrap_or_else(|| nsh_core::t!("chrome5_storage_unavailable"))
            })
    }
}

#[cfg(target_arch = "wasm32")]
use storage::try_save_flag;
#[cfg(target_arch = "wasm32")]
pub(crate) use storage::{load_flag, save_flag};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_flag(_: &str) -> Option<String> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn save_flag(_: &str, _: &str) {}

#[cfg(test)]
thread_local! {
    static TEST_OPTIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_test_optin(enabled: bool) {
    TEST_OPTIN.with(|cell| cell.set(enabled));
}

pub(crate) fn desktop_optin() -> bool {
    #[cfg(test)]
    if TEST_OPTIN.with(|cell| cell.get()) {
        return true;
    }
    load_flag(OPTIN_KEY).as_deref() == Some("1")
}

pub(crate) fn load_wallpaper() -> u8 {
    load_flag(WALLPAPER_KEY)
        .and_then(|s| s.parse().ok())
        .filter(|&kind| kind < wallpaper::COUNT)
        .unwrap_or_default()
}

pub(crate) type RenderPage = Rc<dyn Fn(Page) -> AnyElement>;

#[derive(Clone, Copy)]
pub(crate) struct Desktop {
    pub state: Signal<DesktopState>,
    pub enabled: Memo<bool>,
    pub active: Memo<Option<AppId>>,
    mode: Signal<bool>,
    wallpaper: Signal<u8>,
    wallpaper_open: Signal<bool>,
    menu: Signal<Option<(f32, f32)>>,
    widget_visible: Signal<bool>,
    viewport: Signal<(f32, f32)>,
    started: Stored<bool>,
    // 状态机只记录堆叠顺序。点击壁纸时保留顺序，但不把输入交给最上层。
    blurred: Signal<bool>,
    launchpad: Signal<bool>,
    reset_open: Signal<bool>,
    notice: Signal<Option<(String, Tone)>>,
    pub(super) snap: Signal<Option<SnapPreview>>,
}

impl Desktop {
    pub fn new(
        desktop: Memo<bool>,
        mode: Signal<bool>,
        state: Signal<DesktopState>,
        wallpaper: Signal<u8>,
    ) -> Self {
        let saved = load_saved_windows();
        if !saved.is_empty() {
            state.update(|st| st.load_saved(saved));
        }
        let blurred = signal(false);
        let launchpad = signal(false);
        let reset_open = signal(false);
        let wallpaper_open = signal(false);
        let menu = signal(None);
        let enabled = computed(move || desktop.get() && mode.get());
        let active = computed(move || {
            if blurred.get()
                || launchpad.get()
                || reset_open.get()
                || wallpaper_open.get()
                || menu.with(Option::is_some)
            {
                None
            } else {
                state.with(|st| st.active_window().map(|w| w.app))
            }
        });
        Self {
            state,
            enabled,
            active,
            mode,
            wallpaper,
            wallpaper_open,
            menu,
            widget_visible: signal(load_flag(WIDGET_KEY).as_deref() != Some("0")),
            viewport: signal((1280.0, 800.0)),
            started: nsh_core::element::stored(false),
            blurred,
            launchpad,
            reset_open,
            notice: signal(None),
            snap: signal(None),
        }
    }

    pub fn reset(self) {
        // 登录态检查与登出都会走到这里：清掉窗口但保留已持久化的布局记忆。
        let mut fresh = DesktopState::new();
        let saved = load_saved_windows();
        if !saved.is_empty() {
            fresh.load_saved(saved);
        }
        self.state.set(fresh);
        self.started.replace(false);
        self.blurred.set(false);
        self.close_overlays();
    }

    fn close_overlays(self) {
        self.launchpad.set(false);
        self.reset_open.set(false);
        self.wallpaper_open.set(false);
        self.menu.set(None);
        self.notice.set(None);
        self.snap.set(None);
    }

    pub(super) fn persist_layout(self) {
        if self.viewport.get_untracked().0 < 760.0 || self.viewport.get_untracked().1 < 400.0 {
            return;
        }
        let map: BTreeMap<String, SavedRect> = self
            .state
            .with_untracked(|st| st.saved_geometry())
            .into_iter()
            .map(|(app, r)| {
                (
                    app.storage_key().to_string(),
                    SavedRect {
                        x: r.x,
                        y: r.y,
                        w: r.w,
                        h: r.h,
                    },
                )
            })
            .collect();
        if let Ok(json) = serde_json::to_string(&map) {
            save_flag(WINDOWS_KEY, &json);
        }
    }

    fn show_launchpad(self) {
        self.notice.set(None);
        self.launchpad.set(true);
    }

    fn reset_layout(self) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        try_save_flag(WINDOWS_KEY, "{}")?;
        self.state.update(|st| st.reset_layout());
        self.snap.set(None);
        self.notice
            .set(Some((t!("desktop_ui.layout_reset"), Tone::Success)));
        Ok(())
    }

    fn set_widget_visible(self, visible: bool) {
        self.widget_visible.set(visible);
        save_flag(WIDGET_KEY, if visible { "1" } else { "0" });
    }

    pub fn switch_mode(self, desktop: bool) {
        self.mode.set(desktop);
        save_flag(OPTIN_KEY, if desktop { "1" } else { "0" });
        save_flag(MODE_KEY, if desktop { "desktop" } else { "classic" });
    }

    fn layout(self, viewport: (f32, f32), initial_page: Page) {
        // 后台标签页或布局尚未稳定时视口可能极小，此时不初始化窗口也不记录几何。
        if viewport.0 < 760.0 || viewport.1 < 400.0 {
            return;
        }
        self.viewport.set(viewport);
        if !self.started.replace(true) && self.state.with_untracked(|st| st.windows().is_empty()) {
            self.open(AppId::from_page(initial_page));
        } else {
            self.state.update(|st| st.clamp_to_viewport(viewport));
        }
    }

    pub fn open(self, app: AppId) -> bool {
        self.activate(app, false)
    }

    fn activate(self, app: AppId, dock: bool) -> bool {
        let viewport = self.viewport.get_untracked();
        let toggle = dock && !self.blurred.get_untracked();
        if !toggle && self.state.with_untracked(|st| st.is_focused(app)) {
            self.blurred.set(false);
            self.notice.set(None);
            return true;
        }
        let mut error = None;
        self.state.update(|st| {
            error = if toggle {
                st.dock_toggle(app, viewport)
            } else {
                st.open(app, viewport)
            }
            .err();
        });
        if let Some(DesktopError::WindowLimitReached { max }) = error {
            self.notice.set(Some((
                nsh_core::t!("desktop_ui.window_limit", max = max),
                Tone::Danger,
            )));
            return false;
        }
        self.notice.set(None);
        self.blurred.set(false);
        self.persist_layout();
        true
    }

    fn focus(self, id: WindowId) {
        self.blurred.set(false);
        if !self
            .state
            .with_untracked(|st| st.active_window().is_some_and(|w| w.id == id))
        {
            self.state.update(|st| {
                st.focus(id);
            });
        }
    }

    // 绑定在页面的模块门控内部：重新启用模块时也按当下的窗口状态暂停。
    pub fn pause_on_minimize(self, app: AppId, set_paused: impl Fn(bool) + 'static) {
        if self.enabled.get_untracked() {
            let paused = computed(move || self.state.with(|st| !st.is_visible(app)));
            effect(move || set_paused(paused.get()));
        }
    }
}

fn menu_item(
    desk: Desktop,
    icon: Icon,
    label: String,
    action: impl Fn() + 'static,
) -> impl IntoElement {
    let label = SharedString::from(label);
    button()
        .w_full()
        .h(px(30.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(move || theme().accent))
        .accessibility_label(label.clone())
        .tooltip(text_tooltip(label.clone()))
        .on_press(move || {
            desk.menu.set(None);
            action();
        })
        .child(ui_icon(icon, 15.0).text_color(move || theme().muted_foreground))
        .child(
            text(label)
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

fn menu_separator() -> View {
    view()
        .h(px(1.0))
        .my(px(4.0))
        .mx(px(6.0))
        .bg(move || theme().border)
}

fn desktop_menu(desk: Desktop) -> impl IntoElement {
    const MARGIN: f32 = 8.0;
    const WIDTH: f32 = 200.0;
    let items = view()
        .w_full()
        .flex_col()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(9.0))
                .pt(px(4.0))
                .pb(px(6.0))
                .child(
                    text(t!("desktop_ui.desktop_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(
                    status_badge(t!("desktop_ui.experimental_badge"), || Tone::Warning).flex_none(),
                ),
        )
        .child(menu_separator())
        .child(menu_item(
            desk,
            Icon::LayoutGrid,
            t!("desktop_ui.menu_launchpad"),
            move || desk.show_launchpad(),
        ))
        .child(menu_item(
            desk,
            Icon::Images,
            t!("desktop_ui.menu_wallpaper"),
            move || {
                desk.wallpaper_open.set(true);
            },
        ))
        .child(dynamic(move || {
            let visible = desk.widget_visible.get();
            let (icon, label) = if visible {
                (Icon::EyeOff, t!("desktop_ui.menu_widget_hide"))
            } else {
                (Icon::Eye, t!("desktop_ui.menu_widget_show"))
            };
            menu_item(desk, icon, label, move || desk.set_widget_visible(!visible))
        }))
        .child(menu_separator())
        .child(menu_item(
            desk,
            Icon::Terminal,
            t!("desktop_ui.menu_terminal"),
            move || {
                desk.open(AppId::Terminal);
            },
        ))
        .child(menu_item(
            desk,
            Icon::Files,
            t!("desktop_ui.menu_files"),
            move || {
                desk.open(AppId::Files);
            },
        ))
        .child(menu_item(
            desk,
            Icon::Refresh,
            t!("desktop_ui.menu_reset_layout"),
            move || desk.reset_open.set(true),
        ))
        .child(menu_separator())
        .child(menu_item(
            desk,
            Icon::PanelRight,
            t!("desktop_ui.menu_classic"),
            move || {
                desk.switch_mode(false);
            },
        ));

    overlay()
        .anchor_point(move || {
            let (x, y) = desk.menu.get().unwrap_or_default();
            let (w, h) = desk.viewport.get();
            // 横向留出整张菜单的宽度，纵向由 NSH 按实测高度自动翻到锚点上方。
            point(
                Points(x.min(w - WIDTH - MARGIN).max(MARGIN)),
                Points(y.min(h - MARGIN).max(MARGIN)),
            )
        })
        .placement(Placement::Bottom)
        .align(Align::Start)
        .margin(Points(MARGIN))
        .pass_secondary_press(true)
        .on_press_outside(move |_: &Point<Points>| desk.menu.set(None))
        .on_cancel(move || desk.menu.set(None))
        .child(
            view()
                .w(px(WIDTH))
                .p(px(4.0))
                .rounded(px(10.0))
                .bg(move || theme().card)
                .shadow_md()
                .child(
                    scroll()
                        .w_full()
                        .max_h(move || px((desk.viewport.get().1 - 2.0 * MARGIN - 8.0).max(0.0)))
                        .child(items),
                ),
        )
}

fn reset_layout_dialog(desk: Desktop) -> impl IntoElement {
    let error = signal(None::<SharedString>);
    let close = move || desk.reset_open.set(false);
    let body = view()
        .flex_col()
        .gap(px(8.0))
        .child(inline_alert(t!("chrome5_desktop_reset_impact"), || {
            Tone::Warning
        }))
        .child(when(
            move || error.with(Option::is_some),
            move || error_state(move || error.get().unwrap_or_default()),
        ));
    let footer = action_group()
        .justify_end()
        .child(
            button_secondary_state(t!("common.cancel"), || false, close)
                .accessibility_label(t!("common.cancel")),
        )
        .child(button_danger(
            t!("chrome5_desktop_reset_confirm"),
            move || match desk.reset_layout() {
                Ok(()) => close(),
                Err(detail) => error.set(Some(
                    t!("chrome5_desktop_reset_failed", detail = detail).into(),
                )),
            },
        ));
    modal_frame(
        ModalFrame::new(
            t!("desktop_ui.menu_reset_layout"),
            440.0,
            Rc::new(close),
            body,
        )
        .footer(footer),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn desktop_page(
    desk: Desktop,
    inbox: crate::events_ui::Inbox,
    active_page: Signal<Page>,
    render_page: RenderPage,
    monitor: MonitorState,
    theme_mode: Signal<ThemeMode>,
    username: Signal<Option<SharedString>>,
    logout_busy: Signal<bool>,
    on_cycle_theme: impl Fn() + 'static,
    on_logout: impl Fn() + 'static,
) -> View {
    let drag = signal(None::<DragSession>);
    let notice = desk.notice;
    cleanup(move || desk.close_overlays());
    let topbar = topbar::topbar(
        desk,
        inbox,
        &monitor,
        theme_mode,
        topbar::Account {
            username,
            logout_busy,
        },
        on_cycle_theme,
        on_logout,
    );

    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .relative()
        .overflow_hidden()
        .on_layout(move |b: &Bounds<Points>| {
            desk.layout(
                (b.size.width.0, b.size.height.0),
                active_page.get_untracked(),
            );
        })
        .on_mouse_move(move |e: &MouseEvent| {
            if let Some(session) = drag.get_untracked() {
                session.apply(desk, e.page_position);
            }
        })
        .on_mouse_up(move |e: &MouseEvent| {
            if let Some(session) = drag.get_untracked() {
                session.finish(desk, drag, e.page_position);
            } else {
                desk.snap.set(None);
            }
        })
        .child(
            view()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w_full()
                .h_full()
                .on_press_down(move || desk.blurred.set(true))
                .on_context_menu(move |e: &ContextMenuEvent| {
                    desk.menu
                        .set(Some((e.page_position.x.0, e.page_position.y.0)));
                })
                .child(wallpaper::wallpaper(desk.wallpaper))
                // z_index 只比较兄弟节点。小组件浮在壁纸上，不能抢占重叠窗口的操作。
                .child(when(desk.widget_visible, move || {
                    widget::widget(desk, monitor.clone())
                })),
        )
        .child(dock::shortcuts(desk))
        .child(window::windows(desk, drag, render_page))
        .child(when(
            move || desk.snap.with(Option::is_some),
            move || {
                view()
                    .absolute()
                    .rounded(px(10.0))
                    .border_2()
                    .border_color(move || theme().primary.opacity(0.65))
                    .bg(move || theme().primary.opacity(0.16))
                    .pointer_events(PointerEvents::None)
                    .z_index(CHROME_Z - 1)
                    .style_with(move |s| {
                        desk.snap.with(|snap| {
                            let Some(preview) = snap else {
                                return s.invisible();
                            };
                            let Rect { x, y, w, h } = preview.rect;
                            s.left(px(x)).top(px(y)).w(px(w)).h(px(h))
                        })
                    })
            },
        ))
        .child(topbar)
        .child(dock::dock(desk))
        .child(when(
            move || !desk.launchpad.get() && notice.with(Option::is_some),
            move || {
                let notice_tone = move || {
                    notice.with(|n| n.as_ref().map(|(_, tone)| *tone).unwrap_or(Tone::Muted))
                };
                view()
                    .absolute()
                    .top(px(TOPBAR_HEIGHT + 10.0))
                    .w_full()
                    .z_index(CHROME_Z + 1)
                    .flex_row()
                    .justify_center()
                    .child(
                        view()
                            .role(move || {
                                if notice_tone() == Tone::Danger {
                                    AccessibilityRole::Alert
                                } else {
                                    AccessibilityRole::Status
                                }
                            })
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .max_w(move || px((window().width.0 - 32.0).max(0.0)))
                            .pl(px(12.0))
                            .pr(px(4.0))
                            .py(px(5.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(move || tone_fg(notice_tone()).opacity(0.35))
                            .shadow_md()
                            .bg(move || theme().card)
                            .child(
                                status_badge(
                                    move || match notice_tone() {
                                        Tone::Danger => nsh_core::t!("chrome2_error"),
                                        Tone::Success => {
                                            nsh_core::t!("chrome3_desktop_notice_done")
                                        }
                                        _ => nsh_core::t!("chrome3_desktop_notice_title"),
                                    },
                                    notice_tone,
                                )
                                .flex_none(),
                            )
                            .child(
                                text(move || {
                                    notice.with(|n| {
                                        n.as_ref()
                                            .map(|(message, _)| message.clone())
                                            .unwrap_or_default()
                                    })
                                })
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground)
                                .tooltip(text_tooltip(
                                    move || {
                                        notice.with(|n| {
                                            n.as_ref()
                                                .map(|(message, _)| message.clone())
                                                .unwrap_or_default()
                                        })
                                    },
                                )),
                            )
                            .child(window::close_button(move || notice.set(None))),
                    )
            },
        ))
        .child(when(
            move || desk.menu.with(Option::is_some),
            move || desktop_menu(desk),
        ))
        .child(when(desk.wallpaper_open, move || wallpaper::picker(desk)))
        .child(when(desk.launchpad, move || dock::launchpad(desk)))
        .child(when(desk.reset_open, move || reset_layout_dialog(desk)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Core, EventKind, EventPayload, MountItem, NodeId,
        element::{Environment, JsEvent, Root},
        platform::Os,
    };

    #[test]
    fn classic_is_the_default_mode_without_explicit_optin() {
        assert!(!desktop_optin());
    }

    #[test]
    fn focus_limit_and_mode_follow_the_visible_desktop() {
        crate::with_page_owner(|| {
            let width = signal(1200.);
            let desk = Desktop::new(
                computed(move || width.get() >= 760.),
                signal(true),
                signal(DesktopState::new()),
                signal(0),
            );
            desk.layout((1200., 780.), Page::Overview);
            desk.open(AppId::Terminal);
            desk.blurred.set(true);
            assert_eq!(desk.active.get(), None);
            desk.activate(AppId::Terminal, true);
            assert_eq!(desk.active.get(), Some(AppId::Terminal));
            desk.launchpad.set(true);
            assert_eq!(desk.active.get(), None);
            desk.launchpad.set(false);
            desk.activate(AppId::Terminal, true);
            assert_eq!(desk.active.get(), Some(AppId::Overview));
            for app in &AppId::ALL[..MAX_WINDOWS] {
                assert!(desk.open(*app));
            }
            assert!(!desk.open(AppId::Mail));
            assert!(desk.notice.get().is_some());
            assert!(desk.open(AppId::Files));
            assert!(desk.notice.get().is_none());
            width.set(759.);
            assert!(!desk.enabled.get());
            width.set(760.);
            assert!(desk.enabled.get());
            assert_eq!(desk.active.get(), Some(AppId::Files));
            desk.switch_mode(false);
            width.set(1600.);
            assert!(!desk.enabled.get());
            desk.reset();
            assert_eq!(desk.active.get(), None);
        });
    }

    // 真实的 App 和 NSH 布局，不轮询任何网络任务。
    #[component]
    fn TestSurface() -> impl IntoElement {
        view()
            .flex_1()
            .child(crate::App::element(()))
            .child(text("sign in").absolute().on_press(|| {
                let auth = crate::auth_signals().unwrap();
                auth.permissions.set(vec!["*".into()]);
                auth.state.set(crate::AuthState::Authenticated);
            }))
    }

    fn render(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        let mut items = Vec::new();
        loop {
            if let Some(batch) = core.commit() {
                items.extend(batch.items);
            }
            if !core.has_events() {
                return items;
            }
            let mut events = Vec::new();
            core.take_events(&mut events);
            for event in events {
                match event {
                    JsEvent::Event(id, kind, payload) => {
                        core.component_event(id, kind, &payload);
                    }
                    JsEvent::LayoutListener {
                        host,
                        id,
                        listener,
                        frame,
                    } => core.component_layout(host, id, &listener, frame),
                    _ => {}
                }
            }
        }
    }

    fn button_id(items: &[MountItem], key: &str) -> NodeId {
        items
            .iter()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props }
                    if props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|s| s.ends_with(key)) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| {
                let labels: Vec<&str> = items
                    .iter()
                    .filter_map(|item| match item {
                        MountItem::ViewProps { props, .. } => props.accessibility.label.as_deref(),
                        _ => None,
                    })
                    .filter(|label| label.contains("title") || label.contains("launchpad"))
                    .collect();
                panic!("missing button: {key}; labels: {labels:?}")
            })
    }

    fn button_id_in_batches(batches: &[Vec<MountItem>], key: &str) -> NodeId {
        for items in batches.iter().rev() {
            if let Some(id) = items.iter().find_map(|item| match item {
                MountItem::ViewProps { id, props }
                    if props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|s| s.ends_with(key)) =>
                {
                    Some(*id)
                }
                _ => None,
            }) {
                return id;
            }
        }
        panic!("missing button in rendered batches: {key}");
    }

    fn signed_in_desktop() -> (Core<ApproxTextEngine>, Vec<MountItem>) {
        set_test_optin(true);
        let size = Size::new(Points(1280.), Points(800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<TestSurface>(|| ()));
        let init = render(&mut core);
        let login = init
            .iter()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text == "sign in" => Some(*id),
                _ => None,
            })
            .unwrap();
        core.component_event(login, EventKind::Press, &EventPayload::None);
        let items = render(&mut core);
        (core, items)
    }

    fn press(core: &mut Core<ApproxTextEngine>, id: NodeId) -> Vec<MountItem> {
        core.component_event(id, EventKind::Press, &EventPayload::None);
        render(core)
    }

    #[component]
    fn MonitorSurface() -> impl IntoElement {
        let desk = Desktop::new(
            computed(|| true),
            signal(true),
            signal(DesktopState::new()),
            signal(0),
        );
        let monitor = MonitorState::new();
        let latest = monitor.latest;
        let connected = monitor.connected;
        let error = monitor.error;
        view().flex_1()
            .child(widget::widget(desk, monitor))
            .child(text("sampling error").on_press(move || error.set(Some("sampling failed".into()))))
            .child(text("disconnect").on_press(move || connected.set(false)))
            .child(text("sample").on_press(move || {
                connected.set(true);
                error.set(None);
                latest.set(Some(serde_json::from_value(serde_json::json!({
                    "timestamp_ms": 1, "uptime_seconds": 5,
                    "cpu": { "usage_pct": 63, "logical_cores": 2 },
                    "memory": {
                        "total_bytes": 8589934592_u64, "used_bytes": 2147483648_u64,
                        "available_bytes": 0, "free_bytes": 0, "buffers_bytes": 0,
                        "cached_bytes": 0, "swap_total_bytes": 0, "swap_used_bytes": 0, "swap_free_bytes": 0
                    },
                    "load": {"one": 0.42, "five": 0.31, "fifteen": 0.25, "running": 1, "total": 20},
                    "disks": [], "filesystems": [],
                    "networks": [
                        {"interface": "a", "operstate": "up", "rx_bytes_per_sec": 512, "tx_bytes_per_sec": 2048,
                         "total_rx_bytes": 512, "total_tx_bytes": 2048},
                        {"interface": "b", "operstate": "up", "rx_bytes_per_sec": 512, "tx_bytes_per_sec": null,
                         "total_rx_bytes": 512, "total_tx_bytes": 0}
                    ]
                })).unwrap()));
            }))
            .child(text("reset counters").on_press(move || {
                latest.update(|sample| {
                    let sample = sample.as_mut().unwrap();
                    sample.cpu.usage_pct = None;
                    sample.memory.total_bytes = 0;
                    sample.networks.clear();
                });
            }))
    }

    #[test]
    fn widget_updates_rates_and_clears_bars_for_missing_counters() {
        let mut core = Core::new(ApproxTextEngine, Size::new(Points(1280.), Points(800.)));
        core.mount_root(&Root::new::<MonitorSurface>(|| ()));
        let init = render(&mut core);
        let trigger = |name: &str| {
            init.iter()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text == name => Some(*id),
                    _ => None,
                })
                .unwrap()
        };
        assert!(init.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text.ends_with("chrome3_desktop_widget_waiting")
        )));
        let failed = press(&mut core, trigger("sampling error"));
        assert!(failed.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text == "sampling failed"
        )));
        let updated = press(&mut core, trigger("sample"));
        for expected in [
            "63%",
            "2.0 GB / 8.0 GB",
            "↓ 1.0 KB/s  ↑ 2.0 KB/s",
            "0.42  0.31  0.25",
        ] {
            assert!(
                updated.iter().any(|item| matches!(item,
                    MountItem::Text { text, .. } if text.text == expected
                )),
                "missing reading: {expected}"
            );
        }
        let fills: Vec<_> = updated
            .iter()
            .filter_map(|item| {
                let MountItem::Create { id, .. } = item else {
                    return None;
                };
                let size = core.measure(*id)?.frame.size;
                (size.height.0 == 4. && size.width.0 > 0. && size.width.0 < 190.).then_some(*id)
            })
            .collect();
        assert_eq!(fills.len(), 2);
        press(&mut core, trigger("reset counters"));
        for id in fills {
            assert_eq!(core.measure(id).unwrap().frame.size.width.0, 0.);
        }
        let disconnected = press(&mut core, trigger("disconnect"));
        assert!(disconnected.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text.ends_with("chrome6_desktop_widget_last_sample")
        )));
    }

    #[component]
    fn FullLaunchpadSurface() -> impl IntoElement {
        let mut windows = DesktopState::new();
        for app in AppId::ALL.into_iter().take(MAX_WINDOWS) {
            windows.open(app, (1280.0, 800.0)).unwrap();
        }
        let desk = Desktop::new(computed(|| true), signal(true), signal(windows), signal(0));
        desk.show_launchpad();
        when(desk.launchpad, move || dock::launchpad(desk))
    }

    #[test]
    fn launchpad_keeps_the_limit_error_in_the_dialog_until_an_app_opens() {
        let mut core = Core::new(ApproxTextEngine, Size::new(Points(1280.), Points(800.)));
        core.mount_root(&Root::new::<FullLaunchpadSurface>(|| ()));
        let initial = render(&mut core);
        let new_app = button_id(&initial, AppId::Docker.to_page().title_key());
        let feedback = press(&mut core, new_app);
        assert!(feedback.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text.ends_with("desktop_ui.window_limit")
        )));
        assert!(core.measure(new_app).is_some());

        press(&mut core, button_id(&initial, Page::Overview.title_key()));
        assert!(core.measure(new_app).is_none());
    }

    #[test]
    fn wallpaper_preview_stays_open_and_remembers_selection_after_dismissal() {
        let (mut core, desktop) = signed_in_desktop();
        let picker = button_id(&desktop, "desktop_ui.wallpaper_picker");
        let grid = press(&mut core, picker);
        let cards = std::array::from_fn::<_, 6, _>(|i| {
            button_id(&grid, &format!("desktop_ui.wallpaper_name_{i}"))
        });
        let first = core.measure(cards[0]).unwrap();
        let last = core.measure(cards[5]).unwrap();
        assert!(first.frame.size.height.0 > 100.);
        assert_eq!(first.page.y, core.measure(cards[2]).unwrap().page.y);
        assert_eq!(last.page.x, core.measure(cards[2]).unwrap().page.x);
        assert!(last.page.y.0 >= first.page.y.0 + first.frame.size.height.0);
        for card in &cards[1..] {
            let preview = press(&mut core, *card);
            assert!(preview.iter().any(|item| matches!(item,
                MountItem::ViewProps { id, props } if id == card && props.accessibility.state.selected
            )));
        }
        let backdrop = grid
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. }
                    if core.listens(*id, EventKind::Press)
                        && core.measure(*id)?.frame.size
                            == Size::new(Points(1280.), Points(800.)) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        press(&mut core, backdrop);
        assert!(core.measure(cards[5]).is_none());
        let reopened = press(&mut core, picker);
        let selected = button_id(&reopened, "desktop_ui.wallpaper_name_5");
        assert!(reopened.iter().any(|item| matches!(item,
            MountItem::ViewProps { id, props } if *id == selected && props.accessibility.state.selected
        )));
        press(&mut core, button_id(&reopened, "desktop_ui.wallpaper_done"));
        assert!(core.measure(selected).is_none());
    }

    #[test]
    fn desktop_menu_fits_in_corner_dismisses_outside_and_restores_widget() {
        let (mut core, desktop) = signed_in_desktop();
        let background = desktop
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. } if core.listens(*id, EventKind::ContextMenu) => {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        let menu_at = |core: &mut Core<ApproxTextEngine>, x, y| {
            let at = point(Points(x), Points(y));
            let event = ContextMenuEvent::new(
                at,
                at,
                Default::default(),
                Some(nsh_core::PointerType::Mouse),
            );
            core.component_event(
                background,
                EventKind::ContextMenu,
                &EventPayload::ContextMenu(event),
            );
            render(core)
        };
        let hide = button_id(&desktop, "desktop_ui.widget_hide");
        press(&mut core, hide);
        assert!(core.measure(hide).is_none());
        let menu = menu_at(&mut core, 1279., 799.);
        let first = button_id(&menu, "desktop_ui.menu_launchpad");
        let last = core
            .measure(button_id(&menu, "desktop_ui.menu_classic"))
            .unwrap();
        assert!(last.page.x.0 + last.frame.size.width.0 < 1280.);
        assert!(last.page.y.0 + last.frame.size.height.0 < 800.);
        assert!(last.page.y.0 > core.measure(first).unwrap().page.y.0);
        let restored = press(&mut core, button_id(&menu, "desktop_ui.menu_widget_show"));
        let hide = button_id(&restored, "desktop_ui.widget_hide");
        assert!(core.measure(first).is_none());

        let menu = menu_at(&mut core, 110., 200.);
        let toggle = button_id(&menu, "desktop_ui.menu_widget_hide");
        let outside = core.presses_on_native(background, point(Points(500.), Points(600.)));
        for (id, event) in outside {
            core.component_event(id, EventKind::PressOutside, &event);
        }
        render(&mut core);
        assert!(core.measure(toggle).is_none());
        assert!(core.measure(hide).is_some());
        let menu = menu_at(&mut core, 300., 120.);
        press(&mut core, button_id(&menu, "desktop_ui.menu_widget_hide"));
        assert!(core.measure(hide).is_none());
        let menu = menu_at(&mut core, 120., 120.);
        let picker = press(&mut core, button_id(&menu, "desktop_ui.menu_wallpaper"));
        let done = button_id(&picker, "desktop_ui.wallpaper_done");
        assert!(core.measure(done).is_some());
        press(&mut core, done);

        let window = button_id(&desktop, "desktop_ui.window_close");
        let menu = menu_at(&mut core, 120., 120.);
        let confirmation = press(&mut core, button_id(&menu, "desktop_ui.menu_reset_layout"));
        let dismiss = confirmation
            .iter()
            .find_map(|item| match item {
                MountItem::Events { id, events } if events.contains(EventKind::RequestClose) => {
                    Some(*id)
                }
                _ => None,
            })
            .expect("reset confirmation accepts Escape");
        assert!(core.measure(window).is_some());
        assert!(
            core.measure(button_id(&confirmation, "common.cancel"))
                .is_some()
        );
        core.component_event(dismiss, EventKind::RequestClose, &EventPayload::None);
        render(&mut core);
        assert!(core.measure(window).is_some());

        let menu = menu_at(&mut core, 120., 120.);
        let confirmation = press(&mut core, button_id(&menu, "desktop_ui.menu_reset_layout"));
        let mut confirm = confirmation
            .iter()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. }
                    if text.text.ends_with("chrome5_desktop_reset_confirm") =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("reset confirmation button");
        while !core.listens(confirm, EventKind::Press) {
            confirm = confirmation
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == confirm => Some(*parent),
                    _ => None,
                })
                .expect("reset press target");
        }
        let reset = press(&mut core, confirm);
        assert!(core.measure(window).is_none());
        assert!(reset.iter().any(|item| matches!(item,
            MountItem::Text { text, .. } if text.text.ends_with("desktop_ui.layout_reset")
        )));
    }

    #[test]
    fn dragging_maximizing_and_minimizing_keep_the_same_window() {
        let (mut core, items) = signed_in_desktop();
        let minimize = button_id(&items, "desktop_ui.window_minimize");
        let ancestor = |mut child, kind| {
            while !core.listens(child, kind) {
                child = items
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Insert {
                            parent, child: id, ..
                        } if *id == child => Some(*parent),
                        _ => None,
                    })
                    .expect("window gesture handler above the minimize button");
            }
            child
        };
        let frame = ancestor(minimize, EventKind::Touch);
        let root = ancestor(frame, EventKind::MouseMove);
        let title = items
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. }
                    if core.listens(*id, EventKind::PressDown)
                        && core.listens(*id, EventKind::Press)
                        && core.measure(*id)?.frame.size.width.0 > 400. =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        let original = core.measure(frame).unwrap();
        assert_eq!(original.frame.size.width.0, 840.);
        let press = PressEvent {
            page_position: original.page,
            clicks: 1,
            ..Default::default()
        };
        core.component_event(title, EventKind::PressDown, &EventPayload::Press(press));
        let mut mouse = MouseEvent::default();
        mouse.page_position = point(
            Points(original.page.x.0 + 40.),
            Points(original.page.y.0 + 20.),
        );
        core.component_event(root, EventKind::MouseMove, &EventPayload::Mouse(mouse));
        core.component_event(root, EventKind::MouseUp, &EventPayload::Mouse(mouse));
        render(&mut core);
        let moved = core.measure(frame).unwrap();
        assert_eq!(moved.page, mouse.page_position);
        core.component_event(
            title,
            EventKind::Press,
            &EventPayload::Press(PressEvent { clicks: 2, ..press }),
        );
        render(&mut core);
        assert_eq!(
            core.measure(frame).unwrap().frame.size,
            Size::new(Points(1280.), Points(696.))
        );
        core.component_event(minimize, EventKind::Press, &EventPayload::None);
        render(&mut core);
        let dock = items
            .iter()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props }
                    if props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|s| s.ends_with("pages.overview.title"))
                        && core.measure(*id)?.frame.size.width.0 == 44. =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        core.component_event(dock, EventKind::Press, &EventPayload::None);
        render(&mut core);
        core.component_event(
            title,
            EventKind::Press,
            &EventPayload::Press(PressEvent { clicks: 2, ..press }),
        );
        let restored = render(&mut core);
        assert_eq!(core.measure(frame), Some(moved));
        let grip = restored
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. }
                    if core.listens(*id, EventKind::PressDown)
                        && core.measure(*id)?.page.x.0 > moved.page.x.0 + 800.
                        && core.measure(*id)?.page.y.0 > moved.page.y.0 + 520. =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        core.component_event(grip, EventKind::PressDown, &EventPayload::Press(press));
        mouse.page_position = point(Points(-800.), Points(-800.));
        core.component_event(root, EventKind::MouseMove, &EventPayload::Mouse(mouse));
        core.component_event(root, EventKind::MouseUp, &EventPayload::Mouse(mouse));
        render(&mut core);
        let resized = core.measure(frame).unwrap();
        assert_eq!(resized.page, moved.page);
        assert_eq!(resized.frame.size, Size::new(Points(560.), Points(380.)));

        let mut batches = vec![items];
        for app in AppId::ALL.into_iter().filter(|app| *app != AppId::Overview) {
            let launcher = button_id_in_batches(&batches, "desktop_ui.launchpad_title");
            core.component_event(launcher, EventKind::Press, &EventPayload::None);
            batches.push(render(&mut core));
            let icon = button_id_in_batches(&batches, app.to_page().title_key());
            core.component_event(icon, EventKind::Press, &EventPayload::None);
            batches.push(render(&mut core));
            let close = button_id_in_batches(&batches, "desktop_ui.window_close");
            core.component_event(close, EventKind::Press, &EventPayload::None);
            batches.push(render(&mut core));
            assert_eq!(core.measure(frame), Some(resized));
        }
    }
}
