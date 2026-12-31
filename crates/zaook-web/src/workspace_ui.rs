//! 经典面板的工作区标签栏与左右分屏（纯 Rust NSH）。

use std::cell::Cell;
use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::element::ImageSrc;
use nsh_core::{
    AccessibilityCurrent, Checked, LayoutAnimation, LayoutCurve, LayoutTransition, prelude::*,
};

const TAB_REORDER_ANIM_DURATION_MS: f32 = 150.0;
const TAB_REORDER_ANIM_BEZIER: [f32; 4] = [0.25, 1.0, 0.5, 1.0];

fn tab_reorder_animation() -> LayoutAnimation {
    LayoutAnimation {
        create: None,
        update: Some(LayoutTransition::new(
            LayoutCurve::Bezier(TAB_REORDER_ANIM_BEZIER),
            TAB_REORDER_ANIM_DURATION_MS,
        )),
        delete: None,
    }
}

/// 把 `drag_id` 插到 `target_id` 前或后时在移除拖拽项后的落点；原地不动返回 `None`。
fn tab_reorder_position(tabs: &[Tab], drag_id: u64, target_id: u64, after: bool) -> Option<usize> {
    if tabs.len() <= 1 || drag_id == target_id {
        return None;
    }
    let from = tabs.iter().position(|tab| tab.id == drag_id)?;
    let target = tabs.iter().position(|tab| tab.id == target_id)?;
    let mut insert = target + usize::from(after);
    if from < insert {
        insert -= 1;
    }
    (insert != from).then_some(insert)
}

fn tab_drag_id(event: &DragEvent) -> Option<u64> {
    event.value.downcast_ref::<u64>().copied()
}

use crate::{
    Page,
    command_ui::ToastState,
    desktop_ui::{load_flag, save_flag},
    icons::{Icon, icon, icon_sized},
    ui::{Tone, filter_chip, status_badge, tone_fg},
    ui_layout::{CONTROL_H, chip_group, text_tooltip},
};

const SPLIT_KEY: &str = "zaook.workspace.split";
const RATIO_KEY: &str = "zaook.workspace.ratio";
const SECONDARY_KEY: &str = "zaook.workspace.secondary";
const MAX_TABS: usize = 8;
const TAB_GAP: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tab {
    pub id: u64,
    pub page: Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DragKind {
    Split,
}

thread_local! {
    static NAV_STATE: Cell<Option<WorkspaceState>> = const { Cell::new(None) };
}

/// 当前已登录经典面板的工作区状态；供全局导航函数同步当前标签。
pub(crate) fn set_nav_state(state: Option<WorkspaceState>) {
    NAV_STATE.with(|slot| slot.set(state));
}

/// 由导航入口调用：把侧栏/命令面板/URL 变化同步到当前标签页。
pub(crate) fn sync_page(page: Page) {
    NAV_STATE.with(|slot| {
        if let Some(state) = slot.get() {
            state.sync_nav(page);
        }
    });
}

#[derive(Clone, Copy)]
pub(super) struct WorkspaceState {
    tabs: Signal<Vec<Tab>>,
    active: Signal<u64>,
    current: Signal<Page>,
    split: Signal<bool>,
    secondary: Signal<Page>,
    ratio: Signal<f32>,
    drag: Signal<Option<DragKind>>,
    dragging_tab: Signal<Option<u64>>,
    drag_over_tab: Signal<Option<u64>>,
    hovered_tab: Signal<Option<u64>>,
    seq: Signal<u64>,
    bounds: Signal<(f32, f32, f32, f32)>,
}

impl WorkspaceState {
    pub(super) fn new(initial: Page) -> Self {
        let split = load_flag(SPLIT_KEY).as_deref() == Some("1") && window().width.0 >= 1024.0;
        let secondary = load_flag(SECONDARY_KEY)
            .map(|s| Page::from_url(&format!("#/{s}")))
            .unwrap_or(Page::Terminal);
        let ratio = load_flag(RATIO_KEY)
            .and_then(|s| s.parse::<f32>().ok())
            .map(|v| v.clamp(0.25, 0.75))
            .unwrap_or(0.62);
        Self {
            tabs: signal(vec![Tab {
                id: 1,
                page: initial,
            }]),
            active: signal(1),
            current: signal(initial),
            split: signal(split),
            secondary: signal(secondary),
            ratio: signal(ratio),
            drag: signal(None),
            dragging_tab: signal(None),
            drag_over_tab: signal(None),
            hovered_tab: signal(None),
            seq: signal(1),
            bounds: signal((0.0, 0.0, 0.0, 0.0)),
        }
    }

    /// 当前展示页面（响应式）。
    pub(super) fn current_page(self) -> Page {
        self.current.get()
    }

    /// 侧栏/URL/命令面板导航：已有同页标签则激活，否则新建标签；满 8 个时复用最旧的非活动标签。
    pub(super) fn sync_nav(self, page: Page) {
        if self.current.get_untracked() == page {
            return;
        }
        let existing = self
            .tabs
            .with_untracked(|list| list.iter().find(|t| t.page == page).map(|t| t.id));
        if let Some(id) = existing {
            self.active.set(id);
            self.current.set(page);
            return;
        }
        let active_id = self.active.get_untracked();
        let full = self.tabs.with_untracked(|list| list.len() >= MAX_TABS);
        if full {
            let mut reused = active_id;
            self.tabs.update(|list| {
                let pos = list.iter().position(|t| t.id != active_id).unwrap_or(0);
                if let Some(tab) = list.get_mut(pos) {
                    tab.page = page;
                    reused = tab.id;
                }
            });
            self.active.set(reused);
        } else {
            let next = self.seq.get_untracked().wrapping_add(1);
            self.seq.set(next);
            self.tabs.update(|list| list.push(Tab { id: next, page }));
            self.active.set(next);
        }
        self.current.set(page);
    }

    fn select(self, id: u64) -> Option<Page> {
        let page = self
            .tabs
            .with_untracked(|list| list.iter().find(|t| t.id == id).map(|t| t.page))?;
        self.active.set(id);
        self.current.set(page);
        Some(page)
    }

    fn close(self, id: u64) -> Option<Page> {
        let mut target = None;
        let mut removed = false;
        self.tabs.update(|list| {
            if list.len() <= 1 {
                return;
            }
            if let Some(pos) = list.iter().position(|t| t.id == id) {
                list.remove(pos);
                removed = true;
                if self.active.get_untracked() == id
                    && let Some(next) = list.get(pos.min(list.len() - 1)).copied()
                {
                    self.active.set(next.id);
                    self.current.set(next.page);
                    target = Some(next.page);
                }
            }
        });
        if removed {
            if self.dragging_tab.get_untracked() == Some(id)
                || self.drag_over_tab.get_untracked() == Some(id)
                || self.tabs.with_untracked(|list| list.len() <= 1)
            {
                self.clear_tab_drag();
            }
            if self.hovered_tab.get_untracked() == Some(id) {
                self.hovered_tab.set(None);
            }
        }
        target
    }

    fn new_tab(self) -> u64 {
        let next = self.seq.get_untracked().wrapping_add(1);
        self.seq.set(next);
        self.tabs.update(|list| {
            if list.len() >= MAX_TABS {
                list.remove(0);
            }
            list.push(Tab {
                id: next,
                page: Page::Overview,
            });
        });
        self.active.set(next);
        self.current.set(Page::Overview);
        next
    }

    fn toggle_split(self) {
        let next = !self.split.get_untracked();
        self.split.set(next);
        save_flag(SPLIT_KEY, if next { "1" } else { "0" });
    }

    fn set_secondary(self, page: Page) {
        self.secondary.set(page);
        save_flag(SECONDARY_KEY, page.slug());
    }

    fn hover_tab(self, id: u64) {
        self.hovered_tab.set(Some(id));
    }

    fn unhover_tab(self, id: u64) {
        if self.hovered_tab.get_untracked() == Some(id) {
            self.hovered_tab.set(None);
        }
    }

    pub(super) fn is_tab_dragging(self) -> bool {
        self.dragging_tab.with(Option::is_some)
    }

    fn begin_tab_hover(self, drag_id: u64, target_id: u64) {
        if self.dragging_tab.get_untracked() != Some(drag_id) {
            self.dragging_tab.set(Some(drag_id));
        }
        if self.drag_over_tab.get_untracked() != Some(target_id) {
            self.drag_over_tab.set(Some(target_id));
        }
    }

    fn end_tab_hover(self, target_id: u64) {
        if self.drag_over_tab.get_untracked() == Some(target_id) {
            self.clear_tab_drag();
        }
    }

    fn clear_tab_drag(self) {
        if self.dragging_tab.get_untracked().is_some() {
            self.dragging_tab.set(None);
        }
        if self.drag_over_tab.get_untracked().is_some() {
            self.drag_over_tab.set(None);
        }
    }

    /// 拖拽经过另一个标签时，按指针在该标签的左/右半区即时插入并播放布局过渡。
    fn reorder_tab_over(self, drag_id: u64, target_id: u64, after: bool) -> bool {
        let Some(insert) = self
            .tabs
            .with_untracked(|tabs| tab_reorder_position(tabs, drag_id, target_id, after))
        else {
            return false;
        };
        animate_layout(tab_reorder_animation());
        self.tabs.update(|tabs| {
            if let Some(from) = tabs.iter().position(|tab| tab.id == drag_id) {
                let tab = tabs.remove(from);
                let insert = insert.min(tabs.len());
                tabs.insert(insert, tab);
            }
        });
        true
    }

    fn start_drag(self, kind: DragKind) {
        self.drag.set(Some(kind));
    }

    pub(super) fn on_layout(self, bounds: &Bounds<Points>) {
        self.bounds.set((
            bounds.origin.x.0,
            bounds.origin.y.0,
            bounds.size.width.0,
            bounds.size.height.0,
        ));
    }

    pub(super) fn on_mouse_move(self, event: &MouseEvent) {
        let Some(kind) = self.drag.get_untracked() else {
            return;
        };
        let (x, _y, w, _h) = self.bounds.get_untracked();
        match kind {
            DragKind::Split => {
                if w > 100.0 {
                    let ratio = ((event.page_position.x.0 - x) / w).clamp(0.25, 0.75);
                    self.ratio.set(ratio);
                    save_flag(RATIO_KEY, &ratio.to_string());
                }
            }
        }
    }

    pub(super) fn on_mouse_up(self) {
        if self.drag.get_untracked().is_some() {
            self.drag.set(None);
        }
    }

    pub(super) fn is_split_terminal(self) -> bool {
        self.split.get() && self.secondary.get() == Page::Terminal
    }
}

fn divider(state: WorkspaceState) -> View {
    view()
        .flex_none()
        .w(px(6.0))
        .h_full()
        .bg(move || {
            if state.drag.get() == Some(DragKind::Split) {
                tone_fg(Tone::Info)
            } else {
                theme().border
            }
        })
        .hover(|s| s.bg(move || tone_fg(Tone::Info)))
        .on_press_down(move |_: &PressEvent| state.start_drag(DragKind::Split))
}

const SECONDARY_CHOICES: [Page; 6] = [
    Page::Terminal,
    Page::Logs,
    Page::Monitor,
    Page::Files,
    Page::Docker,
    Page::Firewall,
];

/// 跟随指针的标签拖拽预览：与标签同高同宽的紧凑芯片。
fn tab_drag_preview(tab: Tab) -> View {
    view()
        .h(px(28.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .bg(move || theme().card)
        .border_1()
        .border_color(move || tone_fg(Tone::Info).opacity(0.85))
        .shadow_md()
        .child(
            svg(move || ImageSrc::svg_markup(tab.page.icon().markup()))
                .w(px(13.0))
                .h(px(13.0))
                .text_color(move || tone_fg(Tone::Info)),
        )
        .child(
            text(SharedString::from(tab.page.title()))
                .max_w(px(140.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
}

/// 工作区顶部标签栏：标签切换、拖动排序与新建标签（外框由合并顶栏提供）。
pub(super) fn tabbar(state: WorkspaceState, on_select: impl Fn(Page) + Copy + 'static) -> View {
    let toasts = use_context::<ToastState>();
    let full = move || state.tabs.with(|tabs| tabs.len() >= MAX_TABS);
    let new_tab_label = computed(move || {
        SharedString::from(state.tabs.with(|tabs| {
            if tabs.len() >= MAX_TABS {
                nsh_core::t!(
                    "chrome5_workspace_new_tab_at_limit",
                    page = tabs[0].page.title(),
                    max = MAX_TABS
                )
            } else {
                nsh_core::t!("workspace_ui.new_tab")
            }
        }))
    });
    let tabs_row = view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(TAB_GAP))
        .child(each(
            move || state.tabs.get(),
            |tab| tab.id,
            move |tab_sig, _index| {
                let tab_id = tab_sig.get().id;
                let sel = state;
                let close = state;
                let open = on_select;
                let hover_state = state;
                let unhover_state = state;
                let drag_enter_state = state;
                let drag_over_state = state;
                let drag_leave_state = state;
                let drop_state = state;
                view()
                    .h(px(28.0))
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(9.0))
                    .rounded(px(7.0))
                    .cursor(move || {
                        if state.dragging_tab.get() == Some(tab_id) {
                            Cursor::Grabbing
                        } else if state.tabs.with(|list| list.len() > 1) {
                            Cursor::Grab
                        } else {
                            Cursor::Pointer
                        }
                    })
                    .z_index(move || {
                        if state.dragging_tab.get() == Some(tab_id) {
                            10
                        } else {
                            0
                        }
                    })
                    .tooltip(text_tooltip(move || {
                        SharedString::from(tab_sig.get().page.title())
                    }))
                    .opacity(move || {
                        if state.dragging_tab.get() == Some(tab_id) {
                            0.45_f32
                        } else {
                            1.0_f32
                        }
                    })
                    .bg(move || {
                        let is_source = state.dragging_tab.get() == Some(tab_id);
                        let is_over = state.drag_over_tab.get() == Some(tab_id);
                        let is_active = state.active.get() == tab_id;
                        let is_hovered = state.hovered_tab.get() == Some(tab_id);
                        if is_source {
                            tone_fg(Tone::Warning).opacity(0.10)
                        } else if is_over {
                            tone_fg(Tone::Success).opacity(0.16)
                        } else if is_active {
                            theme().card
                        } else if is_hovered {
                            theme().accent.opacity(0.65)
                        } else {
                            theme().muted.opacity(0.0)
                        }
                    })
                    .border_1()
                    .border_color(move || {
                        let is_source = state.dragging_tab.get() == Some(tab_id);
                        let is_over = state.drag_over_tab.get() == Some(tab_id);
                        let is_active = state.active.get() == tab_id;
                        let is_hovered = state.hovered_tab.get() == Some(tab_id);
                        if is_over {
                            tone_fg(Tone::Success).opacity(0.85)
                        } else if is_source {
                            tone_fg(Tone::Warning).opacity(0.40)
                        } else if is_active {
                            tone_fg(Tone::Info).opacity(0.45)
                        } else if is_hovered {
                            theme().border.opacity(0.6)
                        } else {
                            theme().border.opacity(0.0)
                        }
                    })
                    .drag_value(DragValue::new(tab_id))
                    .drag_preview(tab_drag_preview(tab_sig.get()))
                    .can_drop(CanDrop::new(move |value: &DragValue| {
                        value.downcast_ref::<u64>().is_some_and(|id| *id != tab_id)
                    }))
                    .on_mouse_enter(move |_: &MouseEvent| hover_state.hover_tab(tab_id))
                    .on_mouse_leave(move |_: &MouseEvent| unhover_state.unhover_tab(tab_id))
                    .on_drag_enter(move |event: &DragEvent| {
                        if let Some(drag_id) = tab_drag_id(event) {
                            drag_enter_state.begin_tab_hover(drag_id, tab_id);
                        }
                    })
                    .on_drag_over(move |event: &DragEvent| {
                        let Some(drag_id) = tab_drag_id(event) else {
                            return;
                        };
                        drag_over_state.begin_tab_hover(drag_id, tab_id);
                        let after = event.size.width.0 > 0.0
                            && event.position.x.0 > event.size.width.0 / 2.0;
                        drag_over_state.reorder_tab_over(drag_id, tab_id, after);
                    })
                    .on_drag_leave(move |_: &DragEvent| drag_leave_state.end_tab_hover(tab_id))
                    .on_drop(move |event: &DragEvent| {
                        if let Some(drag_id) = tab_drag_id(event) {
                            let after = event.size.width.0 > 0.0
                                && event.position.x.0 > event.size.width.0 / 2.0;
                            drop_state.reorder_tab_over(drag_id, tab_id, after);
                        }
                        drop_state.clear_tab_drag();
                    })
                    .child(when(
                        move || state.tabs.with(|list| list.len()) > 1,
                        move || {
                            view()
                                .w(px(12.0))
                                .h(px(16.0))
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .transition_opacity()
                                .opacity(move || {
                                    let active_drag = state.dragging_tab.get() == Some(tab_id)
                                        || state.drag_over_tab.get() == Some(tab_id);
                                    if active_drag {
                                        1.0_f32
                                    } else if state.hovered_tab.get() == Some(tab_id) {
                                        0.85_f32
                                    } else {
                                        0.0_f32
                                    }
                                })
                                .child(icon_sized(Icon::GripVertical, 12.0).text_color(move || {
                                    if state.dragging_tab.get() == Some(tab_id) {
                                        tone_fg(Tone::Warning)
                                    } else if state.drag_over_tab.get() == Some(tab_id) {
                                        tone_fg(Tone::Success)
                                    } else {
                                        theme().muted_foreground
                                    }
                                }))
                        },
                    ))
                    .child(
                        button()
                            .h_full()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .rounded(px(4.0))
                            .focus_visible(|s| s.bg(move || theme().accent))
                            .accessibility_label(move || {
                                Some(SharedString::from(tab_sig.get().page.title()))
                            })
                            .accessibility_state(move || AccessibilityState {
                                current: (state.active.get() == tab_id)
                                    .then_some(AccessibilityCurrent::Page),
                                ..Default::default()
                            })
                            .on_press(move || {
                                if let Some(page) = sel.select(tab_id) {
                                    open(page);
                                }
                            })
                            .child(
                                svg(move || {
                                    ImageSrc::svg_markup(tab_sig.get().page.icon().markup())
                                })
                                .w(px(13.0))
                                .h(px(13.0))
                                .text_color(move || {
                                    if state.active.get() == tab_id {
                                        tone_fg(Tone::Info)
                                    } else {
                                        theme().muted_foreground
                                    }
                                }),
                            )
                            .child(
                                text(move || SharedString::from(tab_sig.get().page.title()))
                                    .max_w(px(140.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .style_with(move |s| {
                                        s.font_weight(if state.active.get() == tab_id {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                    })
                                    .text_color(move || {
                                        if state.active.get() == tab_id {
                                            theme().foreground
                                        } else {
                                            theme().muted_foreground
                                        }
                                    }),
                            ),
                    )
                    .child(when(
                        move || close.tabs.with(|list| list.len()) > 1,
                        move || {
                            let close_label = move || {
                                SharedString::from(nsh_core::t!(
                                    "chrome5_workspace_close_tab",
                                    page = tab_sig.get().page.title()
                                ))
                            };
                            button()
                                .w(px(16.0))
                                .h(px(16.0))
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(move || theme().accent))
                                .focus_visible(|s| s.bg(move || theme().accent))
                                .accessibility_label(move || Some(close_label()))
                                .tooltip(text_tooltip(close_label))
                                .on_press(move || {
                                    if let Some(page) = close.close(tab_id) {
                                        open(page);
                                    }
                                })
                                .child(
                                    text("×")
                                        .text_size(px(12.0))
                                        .text_color(move || theme().muted_foreground),
                                )
                        },
                    ))
            },
        ));
    let new_tab = state;
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(TAB_GAP))
        .child(
            scroll()
                .horizontal()
                .flex_1()
                .min_w(px(0.0))
                .h(px(28.0))
                .child(tabs_row),
        )
        .child(
            button()
                .h(px(26.0))
                .w(px(26.0))
                .flex_none()
                .flex_row()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .hover(|s| s.bg(move || theme().accent))
                .focus_visible(|s| s.bg(move || theme().accent))
                .accessibility_label(move || Some(new_tab_label.get()))
                .tooltip(text_tooltip(new_tab_label))
                .on_press(move || {
                    if let Some(toasts) = toasts
                        && untracked(full)
                    {
                        let previous = new_tab.tabs.with_untracked(|tabs| tabs[0].page);
                        toasts.push(
                            nsh_core::t!("chrome5_workspace_tab_replaced", page = previous.title()),
                            Tone::Warning,
                        );
                    }
                    new_tab.new_tab();
                    on_select(Page::Overview);
                })
                .child(text("+").text_size(px(15.0)).text_color(move || {
                    if full() {
                        tone_fg(Tone::Warning)
                    } else {
                        theme().foreground
                    }
                })),
        )
}

/// 合并顶栏右侧的分屏开关（图标按钮，激活时高亮并显示语义状态标签）。
pub(super) fn split_toggle(state: WorkspaceState) -> impl IntoElement {
    let split = computed(move || state.split.get());
    let label = move || {
        if split.get() {
            nsh_core::t!("workspace_ui.close_split")
        } else {
            nsh_core::t!("workspace_ui.split")
        }
    };
    view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            button()
                .h(px(CONTROL_H))
                .w(px(CONTROL_H))
                .flex_none()
                .flex_row()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || {
                    if split.get() {
                        tone_fg(Tone::Info).opacity(0.5)
                    } else {
                        theme().border
                    }
                })
                .bg(move || {
                    if split.get() {
                        tone_fg(Tone::Info).opacity(0.14)
                    } else {
                        theme().background
                    }
                })
                .hover(move |s| s.bg(move || theme().accent))
                .accessibility_label(move || Some(SharedString::from(label())))
                .accessibility_state(move || AccessibilityState {
                    pressed: Some(if split.get() {
                        Checked::True
                    } else {
                        Checked::False
                    }),
                    ..Default::default()
                })
                .focus_visible(|s| s.bg(move || theme().accent))
                .tooltip(text_tooltip(label))
                .on_press(move || state.toggle_split())
                .child(
                    icon(Icon::Columns)
                        .w(px(15.0))
                        .h(px(15.0))
                        .text_color(move || {
                            if split.get() {
                                tone_fg(Tone::Info)
                            } else {
                                theme().foreground
                            }
                        }),
                ),
        )
        .child(when(
            move || split.get(),
            || status_badge(nsh_core::t!("chrome6_workspace_split_on"), || Tone::Success),
        ))
}

fn secondary_bar(state: WorkspaceState) -> View {
    let current = state.secondary.get();
    let chips = chip_group().children(SECONDARY_CHOICES.into_iter().map(move |page| {
        filter_chip(
            page.title(),
            move || current == page,
            move || state.set_secondary(page),
        )
    }));
    view()
        .w_full()
        .min_h(px(34.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(4.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(view().flex_1().min_w(px(0.0)).child(chips))
        .child(
            button()
                .h(px(24.0))
                .flex_none()
                .px(px(9.0))
                .rounded(px(6.0))
                .hover(move |s| s.bg(move || theme().accent.opacity(0.6)))
                .focus_visible(|s| s.bg(move || theme().accent))
                .active(|s| s.opacity(0.85))
                .accessibility_label(nsh_core::t!("workspace_ui.close_split"))
                .tooltip(text_tooltip(nsh_core::t!("workspace_ui.close_split")))
                .on_press(move || state.toggle_split())
                .child(
                    text("×")
                        .text_size(px(13.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
}

/// 经典面板主内容区域：合并顶栏下方的页面内容 + 可选左右分屏。
pub(super) fn page_area(
    state: WorkspaceState,
    render: Rc<dyn Fn(Page) -> AnyElement>,
    terminal: Rc<crate::terminal_ui::TerminalState>,
    open_files: Rc<dyn Fn(String) + 'static>,
) -> View {
    let st_layout = state;
    let st_split = state;
    let st_second = state;
    let st_divider_split = state;
    let render_split = render.clone();
    let terminal_split = terminal.clone();
    let open_files_split = open_files.clone();
    let render_else = render.clone();
    let st_side_render = state;
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_col()
        .overflow_hidden()
        .on_layout(move |bounds: &Bounds<Points>| st_layout.on_layout(bounds))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex_col()
                .overflow_hidden()
                .child(dynamic(move || {
                    if st_split.split.get() {
                        let st_ratio = st_split;
                        let second = st_second.secondary.get();
                        let main = render_split(st_side_render.current_page());
                        let side = if second == Page::Terminal {
                            let open_files = open_files_split.clone();
                            crate::terminal_ui::terminal_page(terminal_split.clone(), move |path| {
                                open_files(path);
                            })
                            .into_element()
                        } else {
                            render_split(second)
                        };
                        let secondary_bar = secondary_bar(st_second);
                        view()
                            .flex_1()
                            .min_h(px(0.0))
                            .flex_row()
                            .overflow_hidden()
                            .child(
                                view()
                                    .min_w(px(0.0))
                                    .flex_grow(move || st_ratio.ratio.get())
                                    .flex_shrink(1.0)
                                    .overflow_hidden()
                                    .child(main),
                            )
                            .child(divider(st_divider_split))
                            .child(
                                view()
                                    .min_w(px(0.0))
                                    .flex_grow(move || 1.0 - st_ratio.ratio.get())
                                    .flex_shrink(1.0)
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(secondary_bar)
                                    .child(side),
                            )
                            .into_element()
                    } else {
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .overflow_hidden()
                            .child(render_else(st_side_render.current_page()))
                            .into_element()
                    }
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Core, MountItem, NodeId, PointerType, ROOT_ID, TouchEvent, TouchPhase,
        TouchPoint, element::Root,
    };

    #[test]
    fn tab_slug_falls_back_to_overview() {
        assert_eq!(Page::from_url("#/files"), Page::Files);
        assert_eq!(Page::from_url("#/unknown-page"), Page::Overview);
    }

    #[test]
    fn secondary_choices_are_distinct() {
        let mut seen = Vec::new();
        for page in SECONDARY_CHOICES {
            assert!(!seen.contains(&page));
            seen.push(page);
        }
    }

    #[test]
    fn sync_nav_opens_tabs_without_renaming_existing_ones() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Processes);
            assert_eq!(st.current_page(), Page::Processes);
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Processes]
            );
            // 已打开的页面只切换激活标签，不新增也不改写。
            sync_page(Page::Overview);
            assert_eq!(st.current_page(), Page::Overview);
            assert_eq!(st.tabs.with_untracked(|l| l.len()), 2);
            sync_page(Page::Processes);
            assert_eq!(st.current_page(), Page::Processes);
            assert_eq!(st.tabs.with_untracked(|l| l.len()), 2);
            // 新建标签是独立的概览页。
            let second = st.new_tab();
            assert_eq!(st.current_page(), Page::Overview);
            assert_eq!(st.active.get_untracked(), second);
            assert_eq!(st.tabs.with_untracked(|l| l.len()), 3);
            set_nav_state(None);
        });
    }

    #[test]
    fn sync_nav_reuses_oldest_inactive_tab_at_capacity() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            for page in [
                Page::Processes,
                Page::Files,
                Page::Terminal,
                Page::Docker,
                Page::Firewall,
                Page::Website,
                Page::Certificate,
            ] {
                sync_page(page);
            }
            assert_eq!(st.tabs.with_untracked(|l| l.len()), MAX_TABS);
            sync_page(Page::Database);
            assert_eq!(st.tabs.with_untracked(|l| l.len()), MAX_TABS);
            assert_eq!(st.current_page(), Page::Database);
            assert!(
                st.tabs
                    .with_untracked(|l| l.iter().any(|t| t.page == Page::Database))
            );
            set_nav_state(None);
        });
    }

    #[test]
    fn tab_reorder_position_handles_both_directions_and_noops() {
        let tabs = vec![
            Tab {
                id: 1,
                page: Page::Overview,
            },
            Tab {
                id: 2,
                page: Page::Monitor,
            },
            Tab {
                id: 3,
                page: Page::Processes,
            },
        ];
        assert_eq!(tab_reorder_position(&tabs[..1], 1, 1, false), None);
        assert_eq!(tab_reorder_position(&tabs, 1, 1, false), None);
        assert_eq!(tab_reorder_position(&tabs, 99, 1, false), None);
        assert_eq!(tab_reorder_position(&tabs, 3, 1, false), Some(0));
        assert_eq!(tab_reorder_position(&tabs, 3, 1, true), Some(1));
        assert_eq!(tab_reorder_position(&tabs, 1, 3, false), Some(1));
        assert_eq!(tab_reorder_position(&tabs, 1, 3, true), Some(2));
        assert_eq!(tab_reorder_position(&tabs, 2, 1, false), Some(0));
        assert_eq!(tab_reorder_position(&tabs, 2, 1, true), None);
        assert_eq!(tab_reorder_position(&tabs, 2, 3, false), None);
        assert_eq!(tab_reorder_position(&tabs, 2, 3, true), Some(2));
    }

    #[test]
    fn reorder_tab_over_moves_tabs_and_rejects_noops() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            sync_page(Page::Processes);
            assert!(st.reorder_tab_over(3, 1, false));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Processes, Page::Overview, Page::Monitor]
            );
            // 已在目标位置附近时再次经过不重复重排。
            assert!(!st.reorder_tab_over(3, 1, false));
            assert!(st.reorder_tab_over(3, 2, true));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Monitor, Page::Processes]
            );
            set_nav_state(None);
        });
    }

    #[test]
    fn single_tab_does_not_reorder() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            assert!(!st.reorder_tab_over(1, 1, false));
            assert_eq_tabs(st, &[Page::Overview]);
            set_nav_state(None);
        });
    }

    #[test]
    fn closing_tab_clears_matching_drag_and_hover_state() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            sync_page(Page::Processes);

            st.hover_tab(2);
            st.begin_tab_hover(3, 2);
            assert!(st.is_tab_dragging());
            // 离开别的标签不影响当前悬停目标。
            st.end_tab_hover(3);
            assert!(st.is_tab_dragging());
            assert_eq!(st.drag_over_tab.get_untracked(), Some(2));

            // 关闭当前悬停目标标签会清理拖拽状态与悬停状态。
            st.close(2);
            assert!(!st.is_tab_dragging());
            assert_eq!(st.dragging_tab.get_untracked(), None);
            assert_eq!(st.drag_over_tab.get_untracked(), None);
            assert_eq!(st.hovered_tab.get_untracked(), None);
            set_nav_state(None);
        });
    }

    #[test]
    fn tab_reorder_animation_is_update_only() {
        let animation = tab_reorder_animation();
        assert!(animation.create.is_none());
        assert!(animation.update.is_some());
        assert!(animation.delete.is_none());
        assert_eq!(
            TAB_REORDER_ANIM_DURATION_MS.total_cmp(&150.0),
            std::cmp::Ordering::Equal
        );
        assert!(
            TAB_REORDER_ANIM_BEZIER
                .iter()
                .copied()
                .zip([0.25_f32, 1.0, 0.5, 1.0])
                .all(|(actual, expected)| actual.total_cmp(&expected) == std::cmp::Ordering::Equal)
        );
    }

    #[test]
    fn tabbar_builds_without_panic() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            let _view = tabbar(st, |_| {});
            set_nav_state(None);
        });
    }

    fn assert_eq_tabs(st: WorkspaceState, expected: &[Page]) {
        assert_eq!(
            st.tabs
                .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
            expected
        );
    }

    thread_local! {
        static SELECTED_PAGE: Cell<Option<Page>> = const { Cell::new(None) };
    }

    #[component]
    fn TabbarSurface() -> impl IntoElement {
        let st = WorkspaceState::new(Page::Overview);
        set_nav_state(Some(st));
        sync_page(Page::Monitor);
        sync_page(Page::Processes);
        view()
            .flex_row()
            .w(px(1280.0))
            .h(px(80.0))
            .child(view().w(px(220.0)).h(px(80.0)).flex_none())
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .px(px(10.0))
                    .child(tabbar(st, |page| {
                        SELECTED_PAGE.with(|slot| slot.set(Some(page)));
                    })),
            )
    }

    fn order_by_x(frames: &Frames, parents: &Parents, nodes: &[NodeId]) -> Vec<NodeId> {
        let mut sorted = nodes.to_vec();
        sorted.sort_by(|a, b| {
            tab_rect(frames, parents, *a)
                .0
                .total_cmp(&tab_rect(frames, parents, *b).0)
        });
        sorted
    }

    fn commit_items(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    /// 模拟 nsh 引擎事件循环：把核心抛出的拖拽事件交回 Rust 组件处理后再提交。
    fn pump_events(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        let mut events = Vec::new();
        core.take_events(&mut events);
        for event in events {
            if let nsh_core::element::JsEvent::Event(id, kind, payload) = event {
                core.component_event(id, kind, &payload);
            }
        }
        commit_items(core)
    }

    fn has_layout_animation(items: &[MountItem]) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::LayoutAnimation(_)))
    }

    type Frames = std::collections::HashMap<NodeId, Bounds<Points>>;
    type Parents = std::collections::HashMap<NodeId, NodeId>;

    fn parent_map(items: &[MountItem]) -> Parents {
        let mut parents = Parents::new();
        for item in items {
            if let MountItem::Insert { parent, child, .. } = item {
                parents.insert(*child, *parent);
            }
        }
        parents
    }

    fn parent_chain(parents: &Parents, node: NodeId) -> Vec<NodeId> {
        let mut path = vec![node];
        let mut current = node;
        while let Some(parent) = parents.get(&current).copied() {
            path.push(parent);
            current = parent;
        }
        path
    }

    fn collect_frames(items: &[MountItem]) -> Frames {
        let mut frames = Frames::new();
        apply_frames(&mut frames, items);
        frames
    }

    fn apply_frames(frames: &mut Frames, items: &[MountItem]) {
        for item in items {
            if let MountItem::Frame { id, frame } = item {
                frames.insert(*id, *frame);
            }
        }
    }

    fn page_origin(frames: &Frames, parents: &Parents, node: NodeId) -> (f32, f32) {
        let path = parent_chain(parents, node);
        let mut x = 0.0;
        let mut y = 0.0;
        for node_id in path {
            if let Some(frame) = frames.get(&node_id) {
                x += frame.origin.x.0;
                y += frame.origin.y.0;
            }
        }
        (x, y)
    }

    fn tab_rect(frames: &Frames, parents: &Parents, node: NodeId) -> (f32, f32, f32, f32) {
        let (x, y) = page_origin(frames, parents, node);
        let frame = frames.get(&node).expect("tab node should have a frame");
        (x, y, frame.size.width.0, frame.size.height.0)
    }

    fn touch_event(phase: TouchPhase, x: f32, y: f32, path: &[NodeId]) -> EventPayload {
        EventPayload::Touch(Box::new(TouchEvent {
            phase,
            timestamp: 0.0,
            points: vec![TouchPoint {
                id: 1,
                target: path[0],
                path: path.to_vec(),
                page: point(px(x), px(y)),
                location: point(px(x), px(y)),
                changed: true,
                pointer_type: PointerType::Mouse,
                pressure: 0.5,
                tilt_x: 0.0,
                tilt_y: 0.0,
                coalesced: Vec::new(),
                eraser: false,
                barrel: false,
            }],
            activated: None,
            modifiers: Default::default(),
        }))
    }

    #[test]
    fn built_in_tab_drag_reorders_live_with_layout_animation() {
        let mut core = Core::new(ApproxTextEngine, Size::new(Points(1280.0), Points(80.0)));
        core.mount_root(&Root::new::<TabbarSurface>(|| ()));

        let initial = commit_items(&mut core);
        assert!(!has_layout_animation(&initial));
        let parents = parent_map(&initial);
        let mut frames = collect_frames(&initial);

        let mut tab_nodes: Vec<_> = initial
            .iter()
            .filter_map(|item| match item {
                MountItem::Create { id, .. } if core.listens(*id, EventKind::Touch) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(tab_nodes.len(), 3);
        tab_nodes.sort_by(|a, b| {
            tab_rect(&frames, &parents, *a)
                .0
                .total_cmp(&tab_rect(&frames, &parents, *b).0)
        });
        // 从最右侧标签拖到最左侧标签左半区：实时重排到最前。
        let (sx, sy, sw, sh) = tab_rect(&frames, &parents, tab_nodes[2]);
        let (dx, dy, dw, dh) = tab_rect(&frames, &parents, tab_nodes[0]);
        let source_path = parent_chain(&parents, tab_nodes[2]);
        core.component_event(
            ROOT_ID,
            EventKind::Touch,
            &touch_event(
                TouchPhase::Start,
                sx + sw / 2.0,
                sy + sh / 2.0,
                &source_path,
            ),
        );
        core.component_event(
            ROOT_ID,
            EventKind::Touch,
            &touch_event(TouchPhase::Move, dx + dw * 0.2, dy + dh / 2.0, &source_path),
        );
        let left_items = pump_events(&mut core);
        apply_frames(&mut frames, &left_items);
        let animation_index = left_items
            .iter()
            .position(|item| matches!(item, MountItem::LayoutAnimation(_)))
            .expect("tab reorder should emit layout animation");
        match &left_items[animation_index] {
            MountItem::LayoutAnimation(anim) => assert_eq!(*anim, tab_reorder_animation()),
            _ => unreachable!(),
        }
        assert!(
            !left_items
                .iter()
                .any(|item| matches!(item, MountItem::Delete { id } if tab_nodes.contains(id))),
            "reordering tabs must reuse existing tab nodes"
        );
        for &node in &tab_nodes {
            assert!(
                left_items[animation_index + 1..]
                    .iter()
                    .any(|item| matches!(item, MountItem::Frame { id, .. } if *id == node)),
                "every reordered tab node should receive a frame update under layout animation"
            );
        }
        assert_eq!(
            order_by_x(&frames, &parents, &tab_nodes),
            vec![tab_nodes[2], tab_nodes[0], tab_nodes[1]]
        );

        // 再拖到最右侧标签右半区：双向重排回到末尾。
        let right_nodes = order_by_x(&frames, &parents, &tab_nodes);
        let (rx, ry, rw, rh) = tab_rect(&frames, &parents, right_nodes[2]);
        let source_path = parent_chain(&parents, tab_nodes[2]);
        core.component_event(
            ROOT_ID,
            EventKind::Touch,
            &touch_event(TouchPhase::Move, rx + rw * 0.8, ry + rh / 2.0, &source_path),
        );
        let right_items = pump_events(&mut core);
        apply_frames(&mut frames, &right_items);
        assert!(has_layout_animation(&right_items));
        assert!(
            !right_items
                .iter()
                .any(|item| matches!(item, MountItem::Delete { id } if tab_nodes.contains(id))),
            "reordering left-to-right must reuse existing tab nodes"
        );
        assert_eq!(
            order_by_x(&frames, &parents, &tab_nodes),
            vec![tab_nodes[0], tab_nodes[1], tab_nodes[2]]
        );

        // 释放鼠标后结束拖拽，后续移动不再重排。
        core.component_event(
            ROOT_ID,
            EventKind::Touch,
            &touch_event(TouchPhase::End, rx + rw * 0.8, ry + rh / 2.0, &source_path),
        );
        let _ = pump_events(&mut core);
        let mut after_up = MouseEvent::default();
        after_up.page_position = point(px(10.0), px(10.0));
        core.component_event(
            ROOT_ID,
            EventKind::MouseMove,
            &EventPayload::Mouse(after_up),
        );
        let after_up_items = pump_events(&mut core);
        apply_frames(&mut frames, &after_up_items);
        assert!(!has_layout_animation(&after_up_items));
        assert_eq!(
            order_by_x(&frames, &parents, &tab_nodes),
            vec![tab_nodes[0], tab_nodes[1], tab_nodes[2]]
        );

        // 普通点击仍能切换标签（拖动释放不会误触发选中）。
        SELECTED_PAGE.with(|slot| slot.set(None));
        let overview_label = Page::Overview.title_key();
        let select_overview = initial
            .iter()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props }
                    if props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|label| label.ends_with(overview_label))
                        && core.listens(*id, EventKind::Press) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("focusable overview tab control");
        core.component_event(select_overview, EventKind::Press, &EventPayload::None);
        let _ = pump_events(&mut core);
        assert_eq!(SELECTED_PAGE.with(|slot| slot.get()), Some(Page::Overview));

        // 新建与关闭标签不触发布局动画。
        let new_tab_btn = initial
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text == "+" => Some(*id),
                _ => None,
            })
            .map(|mut node| {
                while !core.listens(node, EventKind::Press) {
                    node = initial
                        .iter()
                        .rev()
                        .find_map(|item| match item {
                            MountItem::Insert { parent, child, .. } if *child == node => {
                                Some(*parent)
                            }
                            _ => None,
                        })
                        .unwrap();
                }
                node
            })
            .expect("new tab button should exist");
        core.component_event(new_tab_btn, EventKind::Press, &EventPayload::None);
        assert!(!has_layout_animation(&pump_events(&mut core)));
        let close_btn = initial
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text == "×" => Some(*id),
                _ => None,
            })
            .map(|mut node| {
                while !core.listens(node, EventKind::Press) {
                    node = initial
                        .iter()
                        .rev()
                        .find_map(|item| match item {
                            MountItem::Insert { parent, child, .. } if *child == node => {
                                Some(*parent)
                            }
                            _ => None,
                        })
                        .unwrap();
                }
                node
            })
            .expect("close tab button should exist");
        core.component_event(close_btn, EventKind::Press, &EventPayload::None);
        assert!(!has_layout_animation(&pump_events(&mut core)));

        set_nav_state(None);
    }
}
