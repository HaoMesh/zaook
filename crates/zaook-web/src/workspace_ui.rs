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

fn tab_reorder_target(tabs: &[Tab], rects: &[TabRect], drag_id: u64, x: f32) -> Option<usize> {
    let from = tabs.iter().position(|tab| tab.id == drag_id)?;
    let total = tabs.len();
    let mut target = 0_usize;
    for tab in tabs {
        if tab.id == drag_id {
            continue;
        }
        if let Some(rect) = rects.iter().find(|rect| rect.id == tab.id)
            && (rect.left + rect.right) / 2.0 < x
        {
            target += 1;
        }
    }
    target = target.min(total - 1);
    (target != from).then_some(target)
}

use crate::{
    Page,
    desktop_ui::{load_flag, save_flag},
    icons::{Icon, icon},
};

const SPLIT_KEY: &str = "zaook.workspace.split";
const RATIO_KEY: &str = "zaook.workspace.ratio";
const SECONDARY_KEY: &str = "zaook.workspace.secondary";
const MAX_TABS: usize = 8;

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
        self.tabs.update(|list| {
            if list.len() <= 1 {
                return;
            }
            if let Some(pos) = list.iter().position(|t| t.id == id) {
                list.remove(pos);
                if self.active.get_untracked() == id
                    && let Some(next) = list.get(pos.min(list.len() - 1)).copied()
                {
                    self.active.set(next.id);
                    self.current.set(next.page);
                    target = Some(next.page);
                }
            }
        });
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

    fn begin_tab_drag(self, id: u64, start_x: f32) {
        self.tab_suppress_click.set(false);
        self.tab_drag.set(Some(TabDrag {
            id,
            start_x,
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
    fn drag_tab_to(self, x: f32) -> bool {
        let Some(mut drag) = self.tab_drag.get_untracked() else {
            return false;
        };
        if !drag.moved {
            if (x - drag.start_x).abs() < TAB_DRAG_THRESHOLD {
                return false;
            }
            drag.moved = true;
            self.tab_drag.set(Some(drag));
        }
        let rects = self.tab_rects.get_untracked();
        let target = self
            .tabs
            .with_untracked(|list| tab_reorder_target(list, &rects, drag.id, x));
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
        .gap(px(4.0))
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
                view()
                    .h(px(28.0))
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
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
                            .with(|drag| drag.as_ref().is_some_and(|d| d.id == tab_id));
                        let is_active = state.active.get() == tab_id;
                        if is_dragging {
                            theme().primary.opacity(0.2)
                        } else if is_active {
                            theme().card
                        } else {
                            theme().muted.opacity(0.0)
                        }
                    })
                    .border_1()
                    .border_color(move || {
                        let is_dragging = state
                            .tab_drag
                            .with(|drag| drag.as_ref().is_some_and(|d| d.id == tab_id));
                        let is_active = state.active.get() == tab_id;
                        if is_dragging {
                            theme().primary.opacity(0.8)
                        } else if is_active {
                            theme().primary.opacity(0.45)
                        } else {
                            theme().border.opacity(0.0)
                        }
                    })
                    .on_layout(move |bounds: &Bounds<Points>| {
                        let left = bounds.origin.x.0;
                        layout_state.record_tab_rect(tab_id, left, left + bounds.size.width.0);
                    })
                    .on_press_down(move |event: &PressEvent| {
                        press_state.begin_tab_drag(tab_id, event.page_position.x.0);
                    })
                    .on_press(move || {
                        if sel.take_tab_suppress() {
                            return;
                        }
                        if let Some(page) = sel.select(tab_id) {
                            open(page);
                        }
                    })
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
            st.begin_tab_drag(3, 140.0);
            assert!(!st.drag_tab_to(142.0));
            assert!(!st.tab_drag.get_untracked().unwrap().moved);
            st.on_mouse_up();
            assert!(!st.take_tab_suppress());
            // 向右拖过第二个标签中点：顺序不变。
            st.begin_tab_drag(3, 140.0);
            assert!(!st.drag_tab_to(160.0));
            assert!(st.tab_drag.get_untracked().unwrap().moved);
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Overview, Page::Monitor, Page::Processes]
            );
            // 继续拖到第一个标签之前：第三个标签排到最前。
            assert!(st.drag_tab_to(20.0));
            assert_eq!(
                st.tabs
                    .with_untracked(|l| l.iter().map(|t| t.page).collect::<Vec<_>>()),
                vec![Page::Processes, Page::Overview, Page::Monitor]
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
}
