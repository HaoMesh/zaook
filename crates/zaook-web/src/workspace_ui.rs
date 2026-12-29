//! 经典面板的工作区标签栏与左右分屏（纯 Rust NSH）。

use std::cell::Cell;
use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::element::ImageSrc;
use nsh_core::{LayoutAnimation, LayoutCurve, LayoutTransition, prelude::*};

const TAB_REORDER_ANIM_DURATION_MS: f32 = 200.0;
const TAB_REORDER_ANIM_BEZIER: [f32; 4] = [0.2, 0.0, 0.0, 1.0];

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

fn tab_reorder_target(
    tabs: &[Tab],
    rects: &[TabRect],
    drag_id: u64,
    local_x: f32,
) -> Option<usize> {
    if tabs.len() <= 1 {
        return None;
    }
    let from = tabs.iter().position(|tab| tab.id == drag_id)?;
    let total = tabs.len();
    let mut target = 0_usize;
    for tab in tabs {
        if tab.id == drag_id {
            continue;
        }
        if let Some(rect) = rects.iter().find(|rect| rect.id == tab.id)
            && (rect.left + rect.right) / 2.0 < local_x
        {
            target += 1;
        }
    }
    target = target.min(total - 1);
    (target != from).then_some(target)
}

fn project_tab_rects(tabs: &[Tab], rects: &mut Vec<TabRect>) {
    let base_x = tabs
        .iter()
        .filter_map(|tab| rects.iter().find(|r| r.id == tab.id).map(|r| r.left))
        .reduce(f32::min)
        .unwrap_or(0.0);
    let mut cursor = base_x;
    let mut next = Vec::with_capacity(tabs.len());
    for tab in tabs {
        if let Some(existing) = rects.iter().find(|r| r.id == tab.id) {
            let width = (existing.right - existing.left).max(0.0);
            next.push(TabRect {
                id: tab.id,
                left: cursor,
                right: cursor + width,
            });
            cursor += width + TAB_GAP;
        }
    }
    *rects = next;
}

use crate::{
    Page,
    desktop_ui::{load_flag, save_flag},
    icons::{Icon, icon, icon_sized},
};

const SPLIT_KEY: &str = "zaook.workspace.split";
const RATIO_KEY: &str = "zaook.workspace.ratio";
const SECONDARY_KEY: &str = "zaook.workspace.secondary";
const MAX_TABS: usize = 8;
const TAB_GAP: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tab {
    pub id: u64,
    pub page: Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DragKind {
    Split,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TabDrag {
    id: u64,
    start_x: f32,
    row_origin_x: f32,
    moved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TabRect {
    id: u64,
    left: f32,
    right: f32,
}

/// 指针移动超过该像素才视为标签排序拖动，避免普通点击误触发。
const TAB_DRAG_THRESHOLD: f32 = 4.0;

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
    tab_drag: Signal<Option<TabDrag>>,
    tab_rects: Signal<Vec<TabRect>>,
    hovered_tab: Signal<Option<u64>>,
    tab_suppress_click: Signal<bool>,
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
            tab_drag: signal(None),
            tab_rects: signal(Vec::new()),
            hovered_tab: signal(None),
            tab_suppress_click: signal(false),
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
            self.prune_tab_rects();
            if self.tab_drag.get_untracked().is_some_and(|d| d.id == id)
                || self.tabs.with_untracked(|list| list.len() <= 1)
            {
                self.tab_drag.set(None);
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
        self.prune_tab_rects();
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

    fn prune_tab_rects(self) {
        self.tabs.with_untracked(|tabs| {
            self.tab_rects.update(|rects| {
                rects.retain(|r| tabs.iter().any(|t| t.id == r.id));
            });
        });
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
        self.tab_drag
            .with(|drag| drag.as_ref().is_some_and(|d| d.moved))
    }

    fn begin_tab_drag(self, id: u64, page_x: f32, local_x: f32) {
        if self.tabs.with_untracked(|list| list.len() <= 1) {
            self.tab_drag.set(None);
            self.tab_suppress_click.set(false);
            return;
        }
        let row_origin_x = self
            .tab_rects
            .with_untracked(|list| {
                list.iter()
                    .find(|r| r.id == id)
                    .map(|r| (page_x - local_x) - r.left)
            })
            .unwrap_or(0.0);
        self.tab_suppress_click.set(false);
        self.tab_drag.set(Some(TabDrag {
            id,
            start_x: page_x,
            row_origin_x,
            moved: false,
        }));
    }

    fn end_tab_drag(self) {
        if let Some(drag) = self.tab_drag.get_untracked() {
            self.tab_drag.set(None);
            if drag.moved {
                self.tab_suppress_click.set(true);
            } else {
                self.tab_suppress_click.set(false);
            }
        }
    }

    fn take_tab_suppress(self) -> bool {
        if self.tab_suppress_click.get_untracked() {
            self.tab_suppress_click.set(false);
            true
        } else {
            false
        }
    }

    fn record_tab_rect(self, id: u64, left: f32, right: f32) {
        let changed =
            self.tab_rects
                .with_untracked(|list| match list.iter().find(|r| r.id == id) {
                    Some(r) => (r.left - left).abs() > 0.5 || (r.right - right).abs() > 0.5,
                    None => true,
                });
        if !changed {
            return;
        }
        self.tab_rects.update(|list| {
            if let Some(r) = list.iter_mut().find(|r| r.id == id) {
                r.left = left;
                r.right = right;
            } else {
                list.push(TabRect { id, left, right });
            }
        });
    }

    /// 拖动标签时按指针水平位置计算目标槽位并即时重排。
    fn drag_tab_to(self, page_x: f32) -> bool {
        let Some(mut drag) = self.tab_drag.get_untracked() else {
            return false;
        };
        if self
            .tabs
            .with_untracked(|list| list.len() <= 1 || !list.iter().any(|t| t.id == drag.id))
        {
            self.tab_drag.set(None);
            return false;
        }
        if !drag.moved {
            if (page_x - drag.start_x).abs() < TAB_DRAG_THRESHOLD {
                return false;
            }
            drag.moved = true;
            self.tab_drag.set(Some(drag));
        }
        let local_x = page_x - drag.row_origin_x;
        let rects = self.tab_rects.get_untracked();
        let target = self
            .tabs
            .with_untracked(|list| tab_reorder_target(list, &rects, drag.id, local_x));
        let Some(target) = target else {
            return false;
        };
        animate_layout(tab_reorder_animation());
        self.tabs.update(|list| {
            if let Some(pos) = list.iter().position(|tab| tab.id == drag.id) {
                let tab = list.remove(pos);
                let insert = target.min(list.len());
                list.insert(insert, tab);
            }
        });
        self.tab_rects.update(|rects| {
            self.tabs
                .with_untracked(|tabs| project_tab_rects(tabs, rects))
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
        if self.tab_drag.get_untracked().is_some() {
            self.drag_tab_to(event.page_position.x.0);
            return;
        }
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
        if self.tab_drag.get_untracked().is_some() {
            self.end_tab_drag();
            return;
        }
        if self.drag.get_untracked().is_some() {
            self.drag.set(None);
        }
    }

    pub(super) fn is_split_terminal(self) -> bool {
        self.split.get() && self.secondary.get() == Page::Terminal
    }
}

fn divider(state: WorkspaceState, kind: DragKind) -> View {
    let vertical = kind == DragKind::Split;
    let st = state;
    view()
        .flex_none()
        .w(move || px(if vertical { 6.0 } else { 0.0 }))
        .h(move || px(if vertical { 0.0 } else { 6.0 }))
        .bg(move || theme().border)
        .hover(|s| s.bg(move || theme().primary))
        .on_press_down(move |_: &PressEvent| st.start_drag(kind))
}

const SECONDARY_CHOICES: [Page; 6] = [
    Page::Terminal,
    Page::Logs,
    Page::Monitor,
    Page::Files,
    Page::Docker,
    Page::Network,
];

/// 工作区顶部标签栏：标签切换、拖动排序与新建标签（外框由合并顶栏提供）。
pub(super) fn tabbar(state: WorkspaceState, on_select: impl Fn(Page) + Copy + 'static) -> View {
    let row = view()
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
                let layout_state = state;
                let press_state = state;
                let hover_state = state;
                let unhover_state = state;
                view()
                    .h(px(28.0))
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .px(px(8.0))
                    .rounded(px(7.0))
                    .cursor(move || {
                        if state.tab_drag.with(Option::is_some) {
                            Cursor::Grabbing
                        } else if state.tabs.with(|list| list.len() > 1) {
                            Cursor::Grab
                        } else {
                            Cursor::Pointer
                        }
                    })
                    .z_index(move || {
                        if state
                            .tab_drag
                            .with(|drag| drag.as_ref().is_some_and(|d| d.id == tab_id))
                        {
                            10
                        } else {
                            0
                        }
                    })
                    .bg(move || {
                        let is_dragging = state
                            .tab_drag
                            .with(|drag| drag.as_ref().is_some_and(|d| d.id == tab_id && d.moved));
                        let is_active = state.active.get() == tab_id;
                        let is_hovered = state.hovered_tab.get() == Some(tab_id);
                        if is_dragging {
                            theme().primary.opacity(0.20)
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
                        let is_dragging = state
                            .tab_drag
                            .with(|drag| drag.as_ref().is_some_and(|d| d.id == tab_id && d.moved));
                        let is_active = state.active.get() == tab_id;
                        let is_hovered = state.hovered_tab.get() == Some(tab_id);
                        if is_dragging {
                            theme().primary.opacity(0.85)
                        } else if is_active {
                            theme().primary.opacity(0.45)
                        } else if is_hovered {
                            theme().border.opacity(0.6)
                        } else {
                            theme().border.opacity(0.0)
                        }
                    })
                    .on_mouse_enter(move |_: &MouseEvent| hover_state.hover_tab(tab_id))
                    .on_mouse_leave(move |_: &MouseEvent| unhover_state.unhover_tab(tab_id))
                    .on_layout(move |bounds: &Bounds<Points>| {
                        let left = bounds.origin.x.0;
                        layout_state.record_tab_rect(tab_id, left, left + bounds.size.width.0);
                    })
                    .on_press_down(move |event: &PressEvent| {
                        press_state.begin_tab_drag(
                            tab_id,
                            event.page_position.x.0,
                            event.position.x.0,
                        );
                    })
                    .on_press(move || {
                        if sel.take_tab_suppress() {
                            return;
                        }
                        if let Some(page) = sel.select(tab_id) {
                            open(page);
                        }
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
                                    let is_dragging = state
                                        .tab_drag
                                        .with(|drag| drag.as_ref().is_some_and(|d| d.id == tab_id));
                                    if is_dragging {
                                        1.0_f32
                                    } else if state.hovered_tab.get() == Some(tab_id) {
                                        0.85_f32
                                    } else {
                                        0.0_f32
                                    }
                                })
                                .child(icon_sized(Icon::GripVertical, 12.0).text_color(move || {
                                    let dragging_self = state
                                        .tab_drag
                                        .with(|drag| drag.as_ref().is_some_and(|d| d.id == tab_id));
                                    if dragging_self {
                                        theme().primary
                                    } else {
                                        theme().muted_foreground
                                    }
                                }))
                        },
                    ))
                    .child(
                        svg(move || ImageSrc::svg_markup(tab_sig.get().page.icon().markup()))
                            .w(px(13.0))
                            .h(px(13.0))
                            .text_color(move || {
                                if state.active.get() == tab_id {
                                    theme().primary
                                } else {
                                    theme().muted_foreground
                                }
                            }),
                    )
                    .child(
                        when(
                            move || state.active.get() == tab_id,
                            move || {
                                text(move || SharedString::from(tab_sig.get().page.title()))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().foreground)
                            },
                        )
                        .otherwise(move || {
                            text(move || SharedString::from(tab_sig.get().page.title()))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().muted_foreground)
                        }),
                    )
                    .child(when(
                        move || close.tabs.with(|list| list.len()) > 1,
                        move || {
                            let close_id = tab_id;
                            button()
                                .w(px(16.0))
                                .h(px(16.0))
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(move || theme().accent))
                                .accessibility_label(nsh_core::t!("workspace_ui.close_tab"))
                                .on_press(move || {
                                    if let Some(page) = close.close(close_id) {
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
    row.child(
        button()
            .h(px(26.0))
            .w(px(26.0))
            .flex_none()
            .flex_row()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .hover(|s| s.bg(move || theme().accent))
            .accessibility_label(nsh_core::t!("workspace_ui.new_tab"))
            .on_press(move || {
                new_tab.new_tab();
                on_select(Page::Overview);
            })
            .child(
                text("+")
                    .text_size(px(15.0))
                    .text_color(move || theme().foreground),
            ),
    )
}

/// 合并顶栏右侧的分屏开关（图标按钮，激活时高亮）。
pub(super) fn split_toggle(state: WorkspaceState) -> impl IntoElement {
    let split = computed(move || state.split.get());
    button()
        .h(px(30.0))
        .w(px(30.0))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || {
            if split.get() {
                theme().primary.opacity(0.5)
            } else {
                theme().border
            }
        })
        .bg(move || {
            if split.get() {
                theme().primary.opacity(0.14)
            } else {
                theme().background
            }
        })
        .hover(move |s| s.bg(move || theme().accent))
        .accessibility_label(nsh_core::t!("workspace_ui.split"))
        .on_press(move || state.toggle_split())
        .child(
            icon(Icon::Columns)
                .w(px(15.0))
                .h(px(15.0))
                .text_color(move || {
                    if split.get() {
                        theme().primary
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn secondary_bar(state: WorkspaceState) -> View {
    let current = state.secondary.get();
    let mut row = view()
        .h(px(30.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(10.0))
        .border_b_1()
        .border_color(move || theme().border);
    for page in SECONDARY_CHOICES {
        let active = current == page;
        let set = state;
        row = row.child(
            button()
                .h(px(22.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .bg(move || {
                    if active {
                        theme().primary.opacity(0.16)
                    } else {
                        theme().muted.opacity(0.0)
                    }
                })
                .on_press(move || set.set_secondary(page))
                .child(text(page.title()).text_size(px(11.0)).text_color(move || {
                    if active {
                        theme().primary
                    } else {
                        theme().muted_foreground
                    }
                })),
        );
    }
    row.child(view().flex_1().min_w(px(0.0))).child(
        button()
            .h(px(22.0))
            .px(px(8.0))
            .rounded(px(5.0))
            .accessibility_label(nsh_core::t!("workspace_ui.close_split"))
            .on_press(move || {
                let st = state;
                st.toggle_split();
            })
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
                        let ratio = st_split.ratio.get();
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
                                    .flex_grow(move || ratio)
                                    .flex_shrink(1.0)
                                    .overflow_hidden()
                                    .child(main),
                            )
                            .child(divider(st_divider_split, DragKind::Split))
                            .child(
                                view()
                                    .min_w(px(0.0))
                                    .flex_grow(move || 1.0 - ratio)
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
                Page::Network,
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
    fn dragging_tab_reorders_neighbors() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            sync_page(Page::Processes);
            st.record_tab_rect(1, 0.0, 60.0);
            st.record_tab_rect(2, 64.0, 124.0);
            st.record_tab_rect(3, 128.0, 200.0);
            // 轻微移动不触发排序拖动。
            st.begin_tab_drag(3, 140.0, 12.0);
            assert!(!st.drag_tab_to(142.0));
            assert!(!st.tab_drag.get_untracked().unwrap().moved);
            st.on_mouse_up();
            assert!(!st.take_tab_suppress());
            // 拖动距离达标但未跨过第二个标签中点：顺序不变。
            st.begin_tab_drag(3, 140.0, 12.0);
            assert!(!st.drag_tab_to(160.0));
            assert!(st.tab_drag.get_untracked().unwrap().moved);
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Monitor, Page::Processes]
            );
            // 继续向左拖到第一个标签之前：第三个标签排到最前。
            assert!(st.drag_tab_to(20.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Processes, Page::Overview, Page::Monitor]
            );
            // 再向右拖回末尾槽位：双向重排生效。
            assert!(st.drag_tab_to(190.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Monitor, Page::Processes]
            );
            st.on_mouse_up();
            assert!(st.tab_drag.get_untracked().is_none());
            // 拖动结束后抑制一次点击选中，避免释放鼠标时误切回被拖标签。
            assert!(st.take_tab_suppress());
            assert!(!st.take_tab_suppress());
            set_nav_state(None);
        });
    }

    #[test]
    fn dragging_tab_with_sidebar_offset_reorders_bidirectionally() {
        crate::with_page_owner(|| {
            let offset = 230.0_f32;
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            sync_page(Page::Processes);
            // 模拟父容器相对坐标（从 0 起算），指针坐标带 230px 侧栏+顶栏偏移。
            st.record_tab_rect(1, 0.0, 60.0);
            st.record_tab_rect(2, 64.0, 124.0);
            st.record_tab_rect(3, 128.0, 200.0);

            // 从最右侧标签开始向左拖到槽位 1，再到槽位 0，再拖回侧栏左侧仍保持在最前。
            st.begin_tab_drag(3, offset + 140.0, 12.0);
            assert!(st.drag_tab_to(offset + 70.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Processes, Page::Monitor]
            );
            assert!(st.drag_tab_to(offset + 10.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Processes, Page::Overview, Page::Monitor]
            );
            assert!(!st.drag_tab_to(40.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Processes, Page::Overview, Page::Monitor]
            );

            // 继续向右拖过槽位 1，再拖回槽位 2。
            assert!(st.drag_tab_to(offset + 120.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Processes, Page::Monitor]
            );
            assert!(st.drag_tab_to(offset + 190.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Monitor, Page::Processes]
            );
            st.on_mouse_up();
            assert!(st.tab_drag.get_untracked().is_none());
            assert!(st.take_tab_suppress());
            set_nav_state(None);
        });
    }

    #[test]
    fn single_tab_does_not_start_drag_or_reorder() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            st.record_tab_rect(1, 0.0, 80.0);
            st.begin_tab_drag(1, 260.0, 30.0);
            assert!(st.tab_drag.get_untracked().is_none());
            assert!(!st.drag_tab_to(10.0));
            assert!(!st.is_tab_dragging());
            let rects = st.tab_rects.get_untracked();
            let target = st
                .tabs
                .with_untracked(|tabs| tab_reorder_target(tabs, &rects, 1, 10.0));
            assert_eq!(target, None);
            set_nav_state(None);
        });
    }

    #[test]
    fn closing_tab_prunes_stale_rect_and_clears_drag_and_hover() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            sync_page(Page::Processes);
            st.record_tab_rect(1, 0.0, 60.0);
            st.record_tab_rect(2, 64.0, 124.0);
            st.record_tab_rect(3, 128.0, 200.0);

            st.hover_tab(2);
            st.begin_tab_drag(2, 300.0, 10.0);
            st.close(2);

            assert!(
                st.tab_rects
                    .with_untracked(|rects| !rects.iter().any(|r| r.id == 2))
            );
            assert!(st.tab_drag.get_untracked().is_none());
            assert_eq!(st.hovered_tab.get_untracked(), None);

            // 打开超过 MAX_TABS 个标签后，最旧被淘汰标签的 rect 也会被清理。
            let oldest_id = st.tabs.with_untracked(|list| list[0].id);
            st.record_tab_rect(oldest_id, 0.0, 60.0);
            for _ in 0..MAX_TABS {
                st.new_tab();
            }
            assert!(
                st.tab_rects
                    .with_untracked(|rects| !rects.iter().any(|r| r.id == oldest_id))
            );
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
            TAB_REORDER_ANIM_DURATION_MS.total_cmp(&200.0),
            std::cmp::Ordering::Equal
        );
        assert!(
            TAB_REORDER_ANIM_BEZIER
                .iter()
                .copied()
                .zip([0.2_f32, 0.0, 0.0, 1.0])
                .all(|(actual, expected)| actual.total_cmp(&expected) == std::cmp::Ordering::Equal)
        );
    }

    #[test]
    fn tab_reorder_target_requires_crossing_slot() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            sync_page(Page::Processes);
            st.record_tab_rect(1, 0.0, 60.0);
            st.record_tab_rect(2, 64.0, 124.0);
            st.record_tab_rect(3, 128.0, 200.0);
            let rects = st.tab_rects.get_untracked();
            let targets = st.tabs.with_untracked(|tabs| {
                (
                    tab_reorder_target(&[], &[], 1, 0.0),
                    tab_reorder_target(tabs, &rects, 99, 20.0),
                    tab_reorder_target(tabs, &rects, 3, 160.0),
                    tab_reorder_target(tabs, &rects, 3, 20.0),
                    tab_reorder_target(tabs, &rects, 1, 200.0),
                )
            });
            assert_eq!(targets, (None, None, None, Some(0), Some(2)));
            set_nav_state(None);
        });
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

    #[component]
    fn TabbarSurface() -> impl IntoElement {
        let st = WorkspaceState::new(Page::Overview);
        set_nav_state(Some(st));
        sync_page(Page::Monitor);
        sync_page(Page::Processes);
        view()
            .on_mouse_move(move |e: &MouseEvent| st.on_mouse_move(e))
            .on_mouse_up(move |_: &MouseEvent| st.on_mouse_up())
            .child(tabbar(st, |_| {}))
    }

    #[test]
    fn tab_reorder_commit_animates_existing_tab_nodes_only() {
        use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root};

        fn assert_no_layout_animation(items: &[MountItem]) {
            assert!(
                !items
                    .iter()
                    .any(|item| matches!(item, MountItem::LayoutAnimation(_)))
            );
        }

        fn commit_items(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
            core.commit().map(|batch| batch.items).unwrap_or_default()
        }

        let mut core = Core::new(ApproxTextEngine, Size::new(Points(1280.0), Points(80.0)));
        core.mount_root(&Root::new::<TabbarSurface>(|| ()));

        let initial = commit_items(&mut core);
        assert_no_layout_animation(&initial);

        let surface = initial
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. } if core.listens(*id, EventKind::MouseMove) => {
                    Some(*id)
                }
                _ => None,
            })
            .expect("surface should listen to mouse move");

        let tab_nodes: Vec<_> = initial
            .iter()
            .filter_map(|item| match item {
                MountItem::Create { id, .. }
                    if core.listens(*id, EventKind::PressDown)
                        && core.listens(*id, EventKind::Layout) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(tab_nodes.len(), 3);

        // 将初始布局结果回传给各标签的 on_layout，并记录初始横坐标。
        let mut initial_x = Vec::new();
        for &node in &tab_nodes {
            let frame = initial
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Frame { id, frame } if *id == node => Some(*frame),
                    _ => None,
                })
                .expect("tab node should have initial frame");
            initial_x.push(frame.origin.x.0);
            core.component_event(node, EventKind::Layout, &EventPayload::Layout(frame));
        }
        assert_no_layout_animation(&commit_items(&mut core));

        // 按下第 3 个标签并拖到第 1 个标签左侧，触发跨槽位重排与布局动画。
        let mut press = PressEvent::default();
        press.position = point(px(10.0), px(10.0));
        press.page_position = point(px(initial_x[2] + 10.0), px(10.0));
        core.component_event(
            tab_nodes[2],
            EventKind::PressDown,
            &EventPayload::Press(press),
        );
        assert_no_layout_animation(&commit_items(&mut core));

        let mut move_ev = MouseEvent::default();
        move_ev.page_position = point(px(0.0), px(10.0));
        core.component_event(surface, EventKind::MouseMove, &EventPayload::Mouse(move_ev));
        let drag_items = commit_items(&mut core);

        let animation_index = drag_items
            .iter()
            .position(|item| matches!(item, MountItem::LayoutAnimation(_)))
            .expect("tab reorder should emit layout animation");
        match &drag_items[animation_index] {
            MountItem::LayoutAnimation(anim) => assert_eq!(*anim, tab_reorder_animation()),
            _ => unreachable!(),
        }
        assert!(
            !drag_items
                .iter()
                .any(|item| matches!(item, MountItem::Create { .. })),
            "reordering tabs must reuse existing tab nodes"
        );
        for &node in &tab_nodes {
            assert!(
                drag_items[animation_index + 1..]
                    .iter()
                    .any(|item| matches!(item, MountItem::Frame { id, .. } if *id == node)),
                "every reordered tab node should receive a frame update under layout animation"
            );
        }

        // 释放鼠标、点击选中、新建标签、关闭标签均不触发布局动画。
        core.component_event(
            surface,
            EventKind::MouseUp,
            &EventPayload::Mouse(MouseEvent::default()),
        );
        assert_no_layout_animation(&commit_items(&mut core));

        // 第一次点击被拖动抑制，第二次点击触发选中。
        core.component_event(tab_nodes[0], EventKind::Press, &EventPayload::None);
        assert_no_layout_animation(&commit_items(&mut core));
        core.component_event(tab_nodes[0], EventKind::Press, &EventPayload::None);
        assert_no_layout_animation(&commit_items(&mut core));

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
        assert_no_layout_animation(&commit_items(&mut core));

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
        assert_no_layout_animation(&commit_items(&mut core));

        set_nav_state(None);
    }

    #[component]
    fn SidebarTabbarSurface() -> impl IntoElement {
        let st = WorkspaceState::new(Page::Overview);
        set_nav_state(Some(st));
        sync_page(Page::Monitor);
        sync_page(Page::Processes);
        view()
            .flex_row()
            .w(px(1280.0))
            .h(px(80.0))
            .on_mouse_move(move |e: &MouseEvent| st.on_mouse_move(e))
            .on_mouse_up(move |_: &MouseEvent| st.on_mouse_up())
            .child(view().w(px(220.0)).h(px(80.0)).flex_none())
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .px(px(10.0))
                    .child(tabbar(st, |_| {})),
            )
    }

    #[test]
    fn tab_reorder_commit_with_sidebar_offset_reorders_bidirectionally() {
        use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root};

        fn commit_items(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
            core.commit().map(|batch| batch.items).unwrap_or_default()
        }

        let offset = 230.0_f32;
        let mut core = Core::new(ApproxTextEngine, Size::new(Points(1280.0), Points(80.0)));
        core.mount_root(&Root::new::<SidebarTabbarSurface>(|| ()));

        let initial = commit_items(&mut core);
        let surface = initial
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. } if core.listens(*id, EventKind::MouseMove) => {
                    Some(*id)
                }
                _ => None,
            })
            .expect("surface should listen to mouse move");

        let tab_nodes: Vec<_> = initial
            .iter()
            .filter_map(|item| match item {
                MountItem::Create { id, .. }
                    if core.listens(*id, EventKind::PressDown)
                        && core.listens(*id, EventKind::Layout) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(tab_nodes.len(), 3);

        let mut initial_x = Vec::new();
        for &node in &tab_nodes {
            let frame = initial
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Frame { id, frame } if *id == node => Some(*frame),
                    _ => None,
                })
                .expect("tab node should have initial frame");
            initial_x.push(frame.origin.x.0);
            core.component_event(node, EventKind::Layout, &EventPayload::Layout(frame));
        }
        let _ = commit_items(&mut core);

        // 右→左：从最右侧标签按住（携带侧栏+padding 偏移）拖到最左侧槽位。
        let mut press = PressEvent::default();
        press.position = point(px(12.0), px(10.0));
        press.page_position = point(px(offset + initial_x[2] + 12.0), px(10.0));
        core.component_event(
            tab_nodes[2],
            EventKind::PressDown,
            &EventPayload::Press(press),
        );
        let _ = commit_items(&mut core);

        let mut move_left = MouseEvent::default();
        move_left.page_position = point(px(offset), px(10.0));
        core.component_event(
            surface,
            EventKind::MouseMove,
            &EventPayload::Mouse(move_left),
        );
        let left_items = commit_items(&mut core);
        let left_anim = left_items
            .iter()
            .position(|item| matches!(item, MountItem::LayoutAnimation(_)))
            .expect("right-to-left drag should emit layout animation");
        assert!(
            !left_items
                .iter()
                .any(|item| matches!(item, MountItem::Create { .. })),
            "reordering right-to-left must reuse existing tab nodes"
        );
        let left_frames: Vec<_> = left_items[left_anim + 1..]
            .iter()
            .filter_map(|item| match item {
                MountItem::Frame { id, frame } => Some((*id, frame.origin.x.0, frame.size.width.0)),
                _ => None,
            })
            .collect();
        for &node in &tab_nodes {
            assert!(
                left_items[left_anim + 1..]
                    .iter()
                    .any(|item| matches!(item, MountItem::Frame { id, .. } if *id == node)),
                "every reordered tab node should receive a frame update when dragging left: node={node:?}, tab_nodes={tab_nodes:?}, left_frames={left_frames:?}"
            );
        }

        // 左→右：同一拖拽手势越过所有标签中点（含 ApproxTextEngine 宽标签），拖回最右侧槽位。
        let mut move_right = MouseEvent::default();
        move_right.page_position = point(px(offset + 800.0), px(10.0));
        core.component_event(
            surface,
            EventKind::MouseMove,
            &EventPayload::Mouse(move_right),
        );
        let right_items = commit_items(&mut core);
        let right_anim = right_items
            .iter()
            .position(|item| matches!(item, MountItem::LayoutAnimation(_)))
            .expect("left-to-right drag should emit layout animation");
        assert!(
            !right_items
                .iter()
                .any(|item| matches!(item, MountItem::Create { .. })),
            "reordering left-to-right must reuse existing tab nodes"
        );
        let right_frames: Vec<_> = right_items[right_anim + 1..]
            .iter()
            .filter_map(|item| match item {
                MountItem::Frame { id, frame } => Some((*id, frame.origin.x.0, frame.size.width.0)),
                _ => None,
            })
            .collect();
        for &node in &tab_nodes {
            assert!(
                right_items[right_anim + 1..]
                    .iter()
                    .any(|item| matches!(item, MountItem::Frame { id, .. } if *id == node)),
                "every reordered tab node should receive a frame update when dragging right: node={node:?}, tab_nodes={tab_nodes:?}, left_frames={left_frames:?}, right_frames={right_frames:?}, initial_x={initial_x:?}"
            );
        }

        // NSH Web 在指针移动超过 10px 时会派发 PressUp（onPressOut），不得中断进行中的拖拽。
        core.component_event(
            tab_nodes[2],
            EventKind::PressUp,
            &EventPayload::Press(PressEvent::default()),
        );
        let _ = commit_items(&mut core);
        let mut move_after_press_up = MouseEvent::default();
        move_after_press_up.page_position = point(px(offset), px(10.0));
        core.component_event(
            surface,
            EventKind::MouseMove,
            &EventPayload::Mouse(move_after_press_up),
        );
        assert!(
            commit_items(&mut core)
                .iter()
                .any(|item| matches!(item, MountItem::LayoutAnimation(_))),
            "PressUp (onPressOut) during drag must not cancel reordering"
        );

        // 释放鼠标（MouseUp）后结束拖拽，后续 MouseMove 不再重排。
        core.component_event(
            surface,
            EventKind::MouseUp,
            &EventPayload::Mouse(MouseEvent::default()),
        );
        let _ = commit_items(&mut core);
        let mut move_after_up = MouseEvent::default();
        move_after_up.page_position = point(px(offset + 800.0), px(10.0));
        core.component_event(
            surface,
            EventKind::MouseMove,
            &EventPayload::Mouse(move_after_up),
        );
        assert!(
            !commit_items(&mut core)
                .iter()
                .any(|item| matches!(item, MountItem::LayoutAnimation(_))),
            "mouse move after MouseUp must not reorder tabs"
        );
        set_nav_state(None);
    }
}
