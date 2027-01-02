//! 经典面板的工作区标签栏与左右分屏（纯 Rust NSH）。

use std::cell::Cell;
use std::rc::Rc;

use nsh_base::{HandleEdge, button, resize_handle, tab, tabs, theme};
use nsh_core::{Checked, prelude::*};
use nsh_core::{element::ImageSrc, geometry::Axis};

use crate::{
    Page,
    command_ui::ToastState,
    desktop_ui::{load_flag, save_flag},
    icons::{Icon, icon},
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

    pub(super) fn on_layout(self, bounds: &Bounds<Points>) {
        self.bounds.set((
            bounds.origin.x.0,
            bounds.origin.y.0,
            bounds.size.width.0,
            bounds.size.height.0,
        ));
    }

    pub(super) fn is_split_terminal(self) -> bool {
        self.split.get() && self.secondary.get() == Page::Terminal
    }
}

fn divider(state: WorkspaceState) -> impl IntoElement {
    let from = nsh_core::element::stored(0.0_f32);
    let st_drag = state;
    view()
        .relative()
        .flex_none()
        .w(px(6.0))
        .h_full()
        .bg(move || theme().border)
        .child(
            resize_handle()
                .axis(Axis::Horizontal)
                .edge(Some(HandleEdge::Leading))
                .accessibility_label(SharedString::from(t!("workspace.split_divider")))
                .on_drag_start(move || {
                    from.replace(st_drag.ratio.get_untracked());
                })
                .on_drag_move(move |by: &Points| {
                    let w = st_drag.bounds.get_untracked().2;
                    if w > 100.0 {
                        let ratio = (from.get() + by.0 / w).clamp(0.25, 0.75);
                        st_drag.ratio.set(ratio);
                        save_flag(RATIO_KEY, &ratio.to_string());
                    }
                })
                .child(view().h_full().w(px(2.0)).bg(move || tone_fg(Tone::Info))),
        )
}

const SECONDARY_CHOICES: [Page; 6] = [
    Page::Terminal,
    Page::Logs,
    Page::Monitor,
    Page::Files,
    Page::Docker,
    Page::Firewall,
];

/// 工作区顶部标签栏：原生 `tabs()` / `tab()` 的选中态、指示器与键盘语义，
/// 加上关闭标签与新建标签（外框由合并顶栏提供）。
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
    let tabs_row = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(TAB_GAP))
        .indicator_style(|s| {
            s.bottom(px(0.0))
                .h(px(2.0))
                .rounded(px(1.0))
                .bg(move || tone_fg(Tone::Info))
        })
        .child(each(
            move || state.tabs.get(),
            |tab| tab.id,
            move |tab_sig, _index| {
                let tab_id = tab_sig.get().id;
                let sel = state;
                let close = state;
                let open = on_select;
                let selected = move || state.active.get() == tab_id;
                tab()
                    .selected(selected)
                    .accessibility_label(move || SharedString::from(tab_sig.get().page.title()))
                    .h(px(28.0))
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(9.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(move || {
                        if selected() {
                            theme().border
                        } else {
                            AdaptiveColor::TRANSPARENT
                        }
                    })
                    .bg(move || {
                        if selected() {
                            theme().card
                        } else {
                            AdaptiveColor::TRANSPARENT
                        }
                    })
                    .hover(|s| s.bg(move || theme().accent.opacity(0.65)))
                    .focus_visible(|s| s.bg(move || theme().accent))
                    .tooltip(text_tooltip(move || {
                        SharedString::from(tab_sig.get().page.title())
                    }))
                    .on_press(move |_: &()| {
                        if let Some(page) = sel.select(tab_id) {
                            open(page);
                        }
                    })
                    .child(
                        svg(move || ImageSrc::svg_markup(tab_sig.get().page.icon().markup()))
                            .w(px(13.0))
                            .h(px(13.0))
                            .text_color(move || {
                                if selected() {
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
                                s.font_weight(if selected() {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                            })
                            .text_color(move || {
                                if selected() {
                                    theme().foreground
                                } else {
                                    theme().muted_foreground
                                }
                            }),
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
        .child(when(
            move || new_tab.tabs.with(|tabs| tabs.len()) > 1,
            move || {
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
                                nsh_core::t!(
                                    "chrome5_workspace_tab_replaced",
                                    page = previous.title()
                                ),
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
                    }))
            },
        ))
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
    use nsh_core::{ApproxTextEngine, Core, MountItem, NodeId, element::Root};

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
    fn tabbar_builds_without_panic() {
        crate::with_page_owner(|| {
            let st = WorkspaceState::new(Page::Overview);
            set_nav_state(Some(st));
            sync_page(Page::Monitor);
            let _view = tabbar(st, |_| {});
            set_nav_state(None);
        });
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

    fn commit_items(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    /// 把组件抛出的事件交回 Rust 组件处理后再提交。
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

    fn tab_count(batches: &[Vec<MountItem>]) -> usize {
        let mut tabs = std::collections::HashSet::new();
        let mut deleted = std::collections::HashSet::new();
        for batch in batches {
            for item in batch {
                match item {
                    MountItem::ViewProps { id, props }
                        if props.accessibility.role == AccessibilityRole::Tab =>
                    {
                        tabs.insert(*id);
                    }
                    MountItem::Delete { id } => {
                        deleted.insert(*id);
                    }
                    _ => {}
                }
            }
        }
        tabs.difference(&deleted).count()
    }

    fn tab_by_label(batches: &[Vec<MountItem>], key: &str) -> Option<NodeId> {
        batches.iter().find_map(|batch| {
            batch.iter().find_map(|item| match item {
                MountItem::ViewProps { id, props }
                    if props.accessibility.role == AccessibilityRole::Tab
                        && props
                            .accessibility
                            .label
                            .as_deref()
                            .is_some_and(|label| label.ends_with(key)) =>
                {
                    Some(*id)
                }
                _ => None,
            })
        })
    }

    fn is_selected(batches: &[Vec<MountItem>], id: NodeId) -> bool {
        let mut selected = false;
        for batch in batches {
            for item in batch {
                if let MountItem::ViewProps { id: node, props } = item
                    && *node == id
                {
                    selected = props.accessibility.state.selected;
                }
            }
        }
        selected
    }

    fn press_button_by_text(
        core: &Core<ApproxTextEngine>,
        items: &[MountItem],
        text: &str,
    ) -> NodeId {
        let mut node = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text {
                    id, text: label, ..
                } if label.text == text => Some(*id),
                _ => None,
            })
            .expect("button label should exist");
        let parents = parent_map(items);
        while !core.listens(node, EventKind::Press) {
            node = parents[&node];
        }
        node
    }

    #[test]
    fn native_tabs_select_indicate_and_keep_close_and_new_tab() {
        let mut core = Core::new(ApproxTextEngine, Size::new(Points(1280.0), Points(80.0)));
        core.mount_root(&Root::new::<TabbarSurface>(|| ()));

        let initial = commit_items(&mut core);
        let mut batches = vec![initial.clone()];
        assert!(!has_layout_animation(&initial));
        assert!(
            initial.iter().any(|item| matches!(item,
                MountItem::ViewProps { props, .. }
                    if props.accessibility.role == AccessibilityRole::Tablist)),
            "native tablist should be present"
        );
        assert!(
            initial.iter().any(|item| matches!(item,
                MountItem::ViewProps { props, .. }
                    if props.accessibility.hidden
                        && props.pointer_events == PointerEvents::None)),
            "native indicator should be present"
        );
        assert_eq!(tab_count(&batches), 3);

        let processes =
            tab_by_label(&batches, Page::Processes.title_key()).expect("selected processes tab");
        assert!(is_selected(&batches, processes));
        let overview = tab_by_label(&batches, Page::Overview.title_key()).expect("overview tab");
        assert!(!is_selected(&batches, overview));

        SELECTED_PAGE.with(|slot| slot.set(None));
        core.component_event(overview, EventKind::Press, &EventPayload::None);
        batches.push(pump_events(&mut core));
        assert_eq!(SELECTED_PAGE.with(|slot| slot.get()), Some(Page::Overview));
        assert!(is_selected(&batches, overview));
        assert!(!is_selected(&batches, processes));
        assert!(has_layout_animation(batches.last().unwrap()));

        let new_tab = press_button_by_text(&core, &initial, "+");
        core.component_event(new_tab, EventKind::Press, &EventPayload::None);
        batches.push(pump_events(&mut core));
        assert_eq!(tab_count(&batches), 4);

        let close = press_button_by_text(&core, &initial, "×");
        core.component_event(close, EventKind::Press, &EventPayload::None);
        batches.push(pump_events(&mut core));
        assert_eq!(tab_count(&batches), 3);

        set_nav_state(None);
    }
}
