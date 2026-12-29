//! 经典面板的工作区标签栏、左右分屏与底部常驻终端（纯 Rust NSH）。

use std::cell::Cell;
use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::prelude::*;

use crate::{
    Page,
    desktop_ui::{load_flag, save_flag},
    icons::{Icon, icon},
    ui::button_secondary_state,
};

const SPLIT_KEY: &str = "zaook.workspace.split";
const RATIO_KEY: &str = "zaook.workspace.ratio";
const SECONDARY_KEY: &str = "zaook.workspace.secondary";
const BOTTOM_KEY: &str = "zaook.workspace.bottom";
const BOTTOM_H_KEY: &str = "zaook.workspace.bottom_h";
const MAX_TABS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tab {
    pub id: u64,
    pub page: Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DragKind {
    Split,
    Bottom,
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
    bottom: Signal<bool>,
    bottom_h: Signal<f32>,
    drag: Signal<Option<DragKind>>,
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
        let bottom = load_flag(BOTTOM_KEY).as_deref() == Some("1") && window().width.0 >= 900.0;
        let bottom_h = load_flag(BOTTOM_H_KEY)
            .and_then(|s| s.parse::<f32>().ok())
            .map(|v| v.clamp(160.0, 520.0))
            .unwrap_or(240.0);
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
            bottom: signal(bottom),
            bottom_h: signal(bottom_h),
            drag: signal(None),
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

    fn toggle_bottom(self) {
        let next = !self.bottom.get_untracked();
        self.bottom.set(next);
        save_flag(BOTTOM_KEY, if next { "1" } else { "0" });
    }

    fn close_bottom(self) {
        self.bottom.set(false);
        save_flag(BOTTOM_KEY, "0");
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
        let (x, y, w, h) = self.bounds.get_untracked();
        match kind {
            DragKind::Split => {
                if w > 100.0 {
                    let ratio = ((event.page_position.x.0 - x) / w).clamp(0.25, 0.75);
                    self.ratio.set(ratio);
                    save_flag(RATIO_KEY, &ratio.to_string());
                }
            }
            DragKind::Bottom => {
                if h > 100.0 {
                    let height = (y + h - event.page_position.y.0).clamp(160.0, 520.0);
                    self.bottom_h.set(height);
                    save_flag(BOTTOM_H_KEY, &height.to_string());
                }
            }
        }
    }

    pub(super) fn on_mouse_up(self) {
        if self.drag.get_untracked().is_some() {
            self.drag.set(None);
        }
    }

    pub(super) fn is_bottom_terminal(self) -> bool {
        self.bottom.get()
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

/// 工作区顶部标签栏：标签切换、新建、分屏与底部终端开关。
pub(super) fn tabbar(state: WorkspaceState, on_select: impl Fn(Page) + Copy + 'static) -> View {
    let tabs = state.tabs.get();
    let active = state.active.get();
    let mut row = view()
        .h(px(36.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().muted.opacity(0.35));
    for tab in tabs {
        let is_active = tab.id == active;
        let sel = state;
        let close = state;
        let open = on_select;
        row = row.child(
            view()
                .h(px(28.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(move || {
                    if is_active {
                        theme().card
                    } else {
                        theme().muted.opacity(0.0)
                    }
                })
                .border_1()
                .border_color(move || {
                    if is_active {
                        theme().primary.opacity(0.45)
                    } else {
                        theme().border.opacity(0.0)
                    }
                })
                .on_press(move || {
                    if let Some(page) = sel.select(tab.id) {
                        open(page);
                    }
                })
                .child(
                    icon(tab.page.icon())
                        .w(px(13.0))
                        .h(px(13.0))
                        .text_color(move || {
                            if is_active {
                                theme().primary
                            } else {
                                theme().muted_foreground
                            }
                        }),
                )
                .child(
                    text(tab.page.title())
                        .text_size(px(12.0))
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(move || {
                            if is_active {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        }),
                )
                .child(when(
                    move || close.tabs.with(|list| list.len()) > 1,
                    move || {
                        let close_id = tab.id;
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
                )),
        );
    }
    let new_tab = state;
    let split = state;
    let terminal = state;
    row.child(
        button()
            .h(px(26.0))
            .px(px(8.0))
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
    .child(view().flex_1().min_w(px(0.0)))
    .child(
        button_secondary_state(
            nsh_core::t!("workspace_ui.split"),
            move || false,
            move || split.toggle_split(),
        )
        .h(px(26.0))
        .px(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(icon(Icon::Columns).w(px(13.0)).h(px(13.0))),
    )
    .child(
        button_secondary_state(
            nsh_core::t!("workspace_ui.bottom_terminal"),
            move || false,
            move || terminal.toggle_bottom(),
        )
        .h(px(26.0))
        .px(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(icon(Icon::Terminal).w(px(13.0)).h(px(13.0))),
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

fn bottom_bar(state: WorkspaceState) -> View {
    view()
        .h(px(28.0))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().muted.opacity(0.25))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icon(Icon::Terminal).w(px(13.0)).h(px(13.0)))
                .child(
                    text(nsh_core::t!("workspace_ui.bottom_terminal"))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                ),
        )
        .child(
            button()
                .h(px(20.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .accessibility_label(nsh_core::t!("workspace_ui.close_terminal"))
                .on_press(move || state.close_bottom())
                .child(
                    text("×")
                        .text_size(px(13.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
}

/// 经典面板主内容区域：标签栏 + 可选左右分屏 + 可选底部终端。
pub(super) fn page_area(
    state: WorkspaceState,
    render: Rc<dyn Fn(Page) -> AnyElement>,
    terminal: Rc<crate::terminal_ui::TerminalState>,
    open_files: Rc<dyn Fn(String) + 'static>,
) -> View {
    let st_layout = state;
    let st_split = state;
    let st_second = state;
    let st_bottom = state;
    let st_divider_split = state;
    let st_divider_bottom = state;
    let render_split = render.clone();
    let terminal_split = terminal.clone();
    let open_files_split = open_files.clone();
    let render_else = render.clone();
    let terminal_bottom = terminal.clone();
    let open_files_bottom = open_files.clone();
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
                            .child(render_else(st_bottom.current_page()))
                            .into_element()
                    }
                })),
        )
        .child(when(
            move || st_bottom.bottom.get(),
            move || {
                let open_files = open_files_bottom.clone();
                view()
                    .flex_none()
                    .h(move || px(st_bottom.bottom_h.get()))
                    .flex_col()
                    .overflow_hidden()
                    .child(divider(st_divider_bottom, DragKind::Bottom))
                    .child(bottom_bar(st_bottom))
                    .child(crate::terminal_ui::terminal_page(
                        terminal_bottom.clone(),
                        move |path| {
                            open_files(path);
                        },
                    ))
            },
        ))
}

/// 供 App 根注册的工作区快捷键：mod+j 切换底部终端。
pub(super) fn bind_shortcut(state: WorkspaceState) {
    effect(move || {
        on_key_with(
            "mod+j",
            KeyOptions {
                when: nsh_core::keymap::When::Always,
                over_focused: nsh_core::keymap::OverFocused::Always,
                ..Default::default()
            },
            move |_| state.toggle_bottom(),
        );
    });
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
}
