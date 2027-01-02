//! 左侧导航栏模块：声明式菜单结构、单展开手风琴状态机与 NSH Accordion 渲染。
//!
//! 设计约定（参考 Ant Design Menu / shadcn Sidebar）：
//! - `NAV_LAYOUT` 是菜单分组与页面归属的唯一数据源，不再单独维护 `parent_group` 映射。
//! - 路由切换驱动分组展开态：进入某分组子页时自动展开该分组；切回非分组页面（分组不再活跃）时自动收起。
//! - 用户手动点击分组标题可随时展开/收起；同一时刻最多展开一个分组（手风琴）。
//! - 折叠为图标栏（rail）时点击分组图标，先展开侧栏再展开该分组；移动端抽屉始终以展开态呈现。

use std::rc::Rc;

use nsh_base::{
    accordion, accordion_header, accordion_item, accordion_panel, accordion_trigger, button, theme,
};
use nsh_core::{AccessibilityCurrent, prelude::*};

use crate::Page;
use crate::icons::{Icon, icon, icon_sized, ui_icon};
use crate::modules_ui::ModulesState;
use crate::ui::{CHROME_BOTTOM_H, CHROME_TOP_H, SIDEBAR_COLLAPSED_WIDTH, SIDEBAR_WIDTH};
use crate::ui_layout::{CopyAction, text_tooltip};

// ---------------------------------------------------------------------------
// 菜单声明模型（单一数据源）
// ---------------------------------------------------------------------------

/// 可折叠子菜单分组的强类型标识，避免手写字符串 key 漂移。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NavGroupId {
    Agents,
    Mail,
}

impl NavGroupId {
    pub(crate) const fn label_key(self) -> &'static str {
        match self {
            Self::Agents => "nav.agents",
            Self::Mail => "nav.mail",
        }
    }

    /// 手风琴受控值的稳定字符串标识，与语言无关。
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Agents => "sidebar-group-agents",
            Self::Mail => "sidebar-group-mail",
        }
    }

    fn from_value(value: &str) -> Option<Self> {
        match value {
            "sidebar-group-agents" => Some(Self::Agents),
            "sidebar-group-mail" => Some(Self::Mail),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NavGroup {
    pub id: NavGroupId,
    pub icon: Icon,
    pub children: &'static [Page],
}

#[derive(Clone, Copy)]
pub(crate) enum NavEntry {
    Leaf(Page),
    Group(NavGroup),
}

#[derive(Clone, Copy)]
pub(crate) struct NavSection {
    pub label_key: &'static str,
    pub entries: &'static [NavEntry],
}

pub(crate) const NAV_LAYOUT: [NavSection; 5] = [
    NavSection {
        label_key: "nav.section_ops",
        entries: &[
            NavEntry::Leaf(Page::Overview),
            NavEntry::Leaf(Page::Website),
            NavEntry::Leaf(Page::Database),
            NavEntry::Leaf(Page::Docker),
            NavEntry::Leaf(Page::Files),
            NavEntry::Leaf(Page::Terminal),
            NavEntry::Leaf(Page::Monitor),
            NavEntry::Leaf(Page::Cron),
        ],
    },
    NavSection {
        label_key: "nav.section_system",
        entries: &[
            NavEntry::Leaf(Page::Firewall),
            NavEntry::Leaf(Page::Ssh),
            NavEntry::Leaf(Page::Certificate),
            NavEntry::Leaf(Page::Services),
            NavEntry::Leaf(Page::Processes),
            NavEntry::Leaf(Page::Logs),
            NavEntry::Leaf(Page::Backups),
            NavEntry::Leaf(Page::Ftp),
        ],
    },
    NavSection {
        label_key: "nav.section_workspace",
        entries: &[
            NavEntry::Leaf(Page::Bots),
            NavEntry::Leaf(Page::Approvals),
            NavEntry::Group(NavGroup {
                id: NavGroupId::Agents,
                icon: Icon::Modules,
                children: &[
                    Page::AgentRooms,
                    Page::AgentMerges,
                    Page::AgentRepos,
                    Page::AgentProviders,
                    Page::AgentSettings,
                ],
            }),
            NavEntry::Group(NavGroup {
                id: NavGroupId::Mail,
                icon: Icon::Mail,
                children: &[
                    Page::MailInbox,
                    Page::MailDrafts,
                    Page::MailOutbox,
                    Page::MailSent,
                    Page::MailTrash,
                    Page::MailAccounts,
                    Page::MailLocal,
                ],
            }),
            NavEntry::Leaf(Page::Connections),
        ],
    },
    NavSection {
        label_key: "nav.section_insights",
        entries: &[
            NavEntry::Leaf(Page::HealthCenter),
            NavEntry::Leaf(Page::Resources),
            NavEntry::Leaf(Page::Events),
        ],
    },
    NavSection {
        label_key: "nav.section_platform",
        entries: &[
            NavEntry::Leaf(Page::Apps),
            NavEntry::Leaf(Page::Toolbox),
            NavEntry::Leaf(Page::Connectors),
            NavEntry::Leaf(Page::Channels),
            NavEntry::Leaf(Page::Settings),
        ],
    },
];

/// 返回 `NAV_LAYOUT` 中页面所属的顶层分区标签键。
pub(crate) fn section_key_for_slug(slug: &str) -> &'static str {
    NAV_LAYOUT
        .iter()
        .find(|section| {
            section.entries.iter().any(|entry| match entry {
                NavEntry::Leaf(page) => page.slug() == slug,
                NavEntry::Group(group) => group.children.iter().any(|page| page.slug() == slug),
            })
        })
        .expect("command page slug must come from NAV_LAYOUT")
        .label_key
}

/// 从 `NAV_LAYOUT` 直接推导页面所属的折叠分组；叶子页返回 `None`。
pub(crate) fn group_for_page(page: Page) -> Option<NavGroupId> {
    for section in NAV_LAYOUT {
        for entry in section.entries {
            if let NavEntry::Group(group) = entry
                && group.children.contains(&page)
            {
                return Some(group.id);
            }
        }
    }
    None
}

/// 按菜单声明顺序返回全部页面，供命令面板与测试复用。
pub(crate) fn nav_all_pages() -> Vec<Page> {
    NAV_LAYOUT
        .iter()
        .flat_map(|section| {
            section.entries.iter().flat_map(|entry| match entry {
                NavEntry::Leaf(page) => vec![*page],
                NavEntry::Group(group) => group.children.to_vec(),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 侧栏状态机
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct SidebarState {
    pub collapsed: Signal<bool>,
    pub open_group: Signal<Option<NavGroupId>>,
}

impl SidebarState {
    pub(crate) fn new(collapsed: Signal<bool>, initial_page: Page) -> Self {
        Self {
            collapsed,
            open_group: signal(group_for_page(initial_page)),
        }
    }

    /// 路由变化时同步分组展开态：进入分组子页则展开对应分组，切到非分组页则自动收起。
    pub(crate) fn sync_active_page(self, page: Page) {
        self.open_group.set(group_for_page(page));
    }

    /// 手动切换分组展开态；若侧栏处于图标栏折叠态，则先展开侧栏再打开该分组。
    pub(crate) fn toggle_group(self, group: NavGroupId, drawer_mode: bool) {
        if !drawer_mode && self.collapsed.get_untracked() {
            self.collapsed.set(false);
            self.open_group.set(Some(group));
            return;
        }
        let next = if self.open_group.get_untracked() == Some(group) {
            None
        } else {
            Some(group)
        };
        self.open_group.set(next);
    }

    pub(crate) fn set_collapsed(self, collapsed: bool) {
        self.collapsed.set(collapsed);
    }

    /// 指定分组当前是否应展开子项（图标栏模式下始终收起子项）。
    pub(crate) fn is_group_open(self, group: NavGroupId, drawer_mode: bool) -> bool {
        let rail = !drawer_mode && self.collapsed.get();
        !rail && self.open_group.get() == Some(group)
    }
}

// ---------------------------------------------------------------------------
// 视图组件
// ---------------------------------------------------------------------------

fn brand_logo() -> View {
    view()
        .w(px(28.0))
        .h(px(28.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(move || theme().sidebar_primary)
        .child(
            text("z")
                .text_size(px(15.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().sidebar_primary_foreground),
        )
}

fn section_heading(
    label: String,
    is_first: bool,
    is_rail: impl Fn() -> bool + Copy + 'static,
) -> View {
    view()
        .h(move || px(if is_rail() { 0.0 } else { 30.0 }))
        .mt(px(6.0))
        .overflow_hidden()
        .px(px(12.0))
        .flex_row()
        .items_center()
        .child(when(
            move || !is_rail(),
            move || {
                view()
                    .w_full()
                    .h_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .when(!is_first, |v| {
                        v.border_t_1().border_color(move || theme().sidebar_border)
                    })
                    .child(
                        text(label.clone())
                            .min_w(px(0.0))
                            .max_w_full()
                            .truncate()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().muted_foreground),
                    )
            },
        ))
}

fn leaf_item(
    label: String,
    item_icon: Icon,
    active: impl Fn() -> bool + Copy + 'static,
    is_rail: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> View {
    let long = label.clone();
    let tooltip_label = SharedString::from(label.clone());
    let text_color = move || {
        if active() {
            theme().sidebar_accent_foreground
        } else {
            theme().sidebar_foreground
        }
    };
    let icon_color = move || {
        if active() {
            theme().sidebar_primary
        } else {
            theme().sidebar_foreground
        }
    };

    view().px(px(8.0)).child(
        button()
            .w_full()
            .h(px(36.0))
            .relative()
            .px(px(10.0))
            .flex_row()
            .items_center()
            .rounded(px(8.0))
            .bg(move || {
                if active() {
                    theme().sidebar_accent
                } else {
                    theme().sidebar_accent.opacity(0.0)
                }
            })
            .hover(move |s| s.bg(move || theme().sidebar_accent.opacity(0.55)))
            .active(|s| s.opacity(0.85))
            .accessibility_label(label)
            .tooltip(text_tooltip(tooltip_label))
            .focus_visible(|s| s.bg(move || theme().sidebar_accent))
            .accessibility_state(move || AccessibilityState {
                current: active().then_some(AccessibilityCurrent::Page),
                ..Default::default()
            })
            .on_press(on_press)
            .child(when(active, move || {
                view()
                    .absolute()
                    .left(px(0.0))
                    .top(px(7.0))
                    .bottom(px(7.0))
                    .w(px(3.0))
                    .rounded_full()
                    .bg(move || theme().sidebar_primary)
            }))
            .child(when(is_rail, move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(icon(item_icon).text_color(icon_color))
            }))
            .child(when(
                move || !is_rail(),
                move || {
                    let l = long.clone();
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(icon(item_icon).text_color(icon_color))
                        .child(
                            text(move || l.clone())
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(13.0))
                                .style_with(move |s| {
                                    s.font_weight(if active() {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                })
                                .text_color(text_color),
                        )
                },
            )),
    )
}

fn group_trigger(
    label: String,
    item_icon: Icon,
    active: impl Fn() -> bool + Copy + 'static,
    expanded: impl Fn() -> bool + Copy + 'static,
    is_rail: impl Fn() -> bool + Copy + 'static,
) -> View {
    let long = label.clone();
    let tooltip_label = SharedString::from(label.clone());
    let text_color = move || {
        if active() {
            theme().sidebar_accent_foreground
        } else {
            theme().sidebar_foreground
        }
    };
    let icon_color = move || {
        if active() {
            theme().sidebar_primary
        } else {
            theme().sidebar_foreground
        }
    };

    view().px(px(8.0)).child(
        accordion_trigger()
            .w_full()
            .h(px(36.0))
            .relative()
            .px(px(10.0))
            .flex_row()
            .items_center()
            .rounded(px(8.0))
            .bg(move || {
                if active() && is_rail() {
                    theme().sidebar_accent
                } else if active() {
                    theme().sidebar_accent.opacity(0.6)
                } else {
                    theme().sidebar_accent.opacity(0.0)
                }
            })
            .hover(move |s| s.bg(move || theme().sidebar_accent.opacity(0.55)))
            .active(|s| s.opacity(0.85))
            .accessibility_label(label)
            .tooltip(text_tooltip(tooltip_label))
            .focus_visible(|s| s.bg(move || theme().sidebar_accent))
            .child(when(
                move || active() && (is_rail() || !expanded()),
                move || {
                    view()
                        .absolute()
                        .left(px(0.0))
                        .top(px(7.0))
                        .bottom(px(7.0))
                        .w(px(3.0))
                        .rounded_full()
                        .bg(move || theme().sidebar_primary)
                },
            ))
            .child(when(is_rail, move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(icon(item_icon).text_color(icon_color))
            }))
            .child(when(
                move || !is_rail(),
                move || {
                    let l = long.clone();
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .child(icon(item_icon).text_color(icon_color))
                                .child(
                                    text(move || l.clone())
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(13.0))
                                        .style_with(move |s| {
                                            s.font_weight(if active() {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                        })
                                        .text_color(text_color),
                                ),
                        )
                        .child(dynamic(move || {
                            let chevron = if expanded() {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            };
                            icon_sized(chevron, 14.0).text_color(move || theme().muted_foreground)
                        }))
                },
            )),
    )
}

fn sub_item(
    label: String,
    active: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> View {
    let long = label.clone();
    let tooltip_label = SharedString::from(label.clone());
    let text_color = move || {
        if active() {
            theme().sidebar_accent_foreground
        } else {
            theme().muted_foreground
        }
    };

    view().px(px(8.0)).child(
        button()
            .w_full()
            .h(px(32.0))
            .relative()
            .pl(px(36.0))
            .pr(px(10.0))
            .flex_row()
            .items_center()
            .rounded(px(8.0))
            .bg(move || {
                if active() {
                    theme().sidebar_accent
                } else {
                    theme().sidebar_accent.opacity(0.0)
                }
            })
            .hover(move |s| s.bg(move || theme().sidebar_accent.opacity(0.55)))
            .active(|s| s.opacity(0.85))
            .accessibility_label(label)
            .tooltip(text_tooltip(tooltip_label))
            .focus_visible(|s| s.bg(move || theme().sidebar_accent))
            .accessibility_state(move || AccessibilityState {
                current: active().then_some(AccessibilityCurrent::Page),
                ..Default::default()
            })
            .on_press(on_press)
            .child(when(active, move || {
                view()
                    .absolute()
                    .left(px(18.0))
                    .top(px(7.0))
                    .bottom(px(7.0))
                    .w(px(3.0))
                    .rounded_full()
                    .bg(move || theme().sidebar_primary)
            }))
            .child(
                text(move || long.clone())
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(12.5))
                    .style_with(move |s| {
                        s.font_weight(if active() {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                    })
                    .text_color(text_color),
            ),
    )
}

fn brand_header(
    state: SidebarState,
    drawer_mode: bool,
    is_rail: impl Fn() -> bool + Copy + 'static,
    on_close: Option<Rc<dyn Fn()>>,
) -> View {
    view()
        .h(px(CHROME_TOP_H))
        .flex_none()
        .px(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .flex_row()
        .items_center()
        .child(when(is_rail, move || {
            button()
                .w_full()
                .h(px(36.0))
                .flex_row()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .hover(move |s| s.bg(move || theme().sidebar_accent))
                .active(|s| s.opacity(0.85))
                .accessibility_label(nsh_core::t!("nav.expand"))
                .tooltip(text_tooltip(nsh_core::t!("nav.expand")))
                .on_press(move || state.set_collapsed(false))
                .child(brand_logo())
        }))
        .child(when(
            move || !is_rail(),
            move || {
                let content = view()
                    .flex_1()
                    .min_w(px(0.0))
                    .h(px(36.0))
                    .px(px(4.0))
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(brand_logo())
                    .child(
                        view()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                text(nsh_core::t!("app.name"))
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(move || theme().sidebar_foreground),
                            )
                            .child(
                                text(nsh_core::t!("app.subtitle"))
                                    .text_size(px(10.0))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    );
                if drawer_mode {
                    let mut items: Vec<AnyElement> = vec![content.into_element()];
                    if let Some(close) = on_close.as_ref() {
                        let close = close.clone();
                        items.push(
                            button()
                                .w(px(30.0))
                                .h(px(30.0))
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .rounded(px(8.0))
                                .hover(move |s| s.bg(move || theme().sidebar_accent))
                                .accessibility_label(nsh_core::t!("nav.close_drawer"))
                                .on_press(move || close())
                                .child(
                                    ui_icon(Icon::X, 16.0)
                                        .text_color(move || theme().sidebar_foreground),
                                )
                                .into_element(),
                        );
                    }
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .children(items)
                        .into_element()
                } else {
                    button()
                        .w_full()
                        .h(px(36.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(move || theme().sidebar_accent))
                        .active(|s| s.opacity(0.85))
                        .accessibility_label(nsh_core::t!("nav.collapse"))
                        .tooltip(text_tooltip(nsh_core::t!("nav.collapse")))
                        .on_press(move || state.set_collapsed(true))
                        .child(content)
                        .into_element()
                }
            },
        ))
}

/// 把当前展开分组映射为 NSH accordion 的受控值。
fn open_group_values(state: SidebarState, drawer_mode: bool) -> Vec<SharedString> {
    NAV_LAYOUT
        .iter()
        .flat_map(|section| section.entries)
        .filter_map(|entry| match entry {
            NavEntry::Group(group) if state.is_group_open(group.id, drawer_mode) => {
                Some(SharedString::from(group.id.as_str()))
            }
            _ => None,
        })
        .collect()
}

/// 渲染完整侧边栏面板（桌面固定侧栏与移动端抽屉共用）。
pub(crate) fn sidebar_panel(
    state: SidebarState,
    active: Signal<Page>,
    modules: ModulesState,
    drawer_mode: bool,
    on_select: Rc<dyn Fn(Page)>,
    on_close: Option<Rc<dyn Fn()>>,
) -> View {
    let is_rail = move || !drawer_mode && state.collapsed.get();
    // 受控值完全由 `SidebarState::open_group` 推导（图标栏模式下子项始终收起）。
    let accordion_value: Signal<Vec<SharedString>> = signal(open_group_values(state, drawer_mode));
    effect(move || {
        accordion_value.set(open_group_values(state, drawer_mode));
    });
    let on_accordion_change = move |next: &Vec<SharedString>| {
        let group = next.first().and_then(|value| NavGroupId::from_value(value));
        if !drawer_mode && state.collapsed.get_untracked() {
            // 图标栏模式下点击分组图标：先展开侧栏，再展开该分组。
            if let Some(group) = group {
                state.toggle_group(group, drawer_mode);
            }
        } else {
            state.open_group.set(group);
        }
    };
    let nav_body = dynamic(move || {
        let mut nav_children: Vec<AnyElement> = Vec::new();
        let mut first_visible_section = true;
        for section in NAV_LAYOUT {
            let visible_entries: Vec<NavEntry> = section
                .entries
                .iter()
                .copied()
                .filter(|entry| match entry {
                    NavEntry::Leaf(page) => {
                        crate::hub_ui::visible(page.slug()) && modules.is_page_enabled(page.slug())
                    }
                    NavEntry::Group(group) => group
                        .children
                        .iter()
                        .any(|page| modules.is_page_enabled(page.slug())),
                })
                .collect();
            if visible_entries.is_empty() {
                continue;
            }
            nav_children.push(
                section_heading(
                    nsh_core::t!(section.label_key),
                    first_visible_section,
                    is_rail,
                )
                .into_element(),
            );
            first_visible_section = false;
            for entry in visible_entries {
                match entry {
                    NavEntry::Leaf(page) => {
                        let select = on_select.clone();
                        nav_children.push(
                            leaf_item(
                                nsh_core::t!(page.nav_key()),
                                page.icon(),
                                move || active.get() == page,
                                is_rail,
                                move || select(page),
                            )
                            .into_element(),
                        );
                    }
                    NavEntry::Group(group) => {
                        let group_id = group.id;
                        let is_open = move || state.is_group_open(group_id, drawer_mode);
                        let is_active = move || group_for_page(active.get()) == Some(group_id);
                        let visible_children: Vec<Page> = group
                            .children
                            .iter()
                            .copied()
                            .filter(|page| modules.is_page_enabled(page.slug()))
                            .collect();
                        let select = on_select.clone();
                        let sub_list = view().flex_col().gap(px(2.0)).pt(px(2.0)).children(
                            visible_children.into_iter().map(move |page| {
                                let select = select.clone();
                                sub_item(
                                    nsh_core::t!(page.nav_key()),
                                    move || active.get() == page,
                                    move || select(page),
                                )
                                .into_element()
                            }),
                        );
                        nav_children.push(
                            accordion_item()
                                .value(group_id.as_str())
                                .child(accordion_header().level(2).child(group_trigger(
                                    nsh_core::t!(group_id.label_key()),
                                    group.icon,
                                    is_active,
                                    is_open,
                                    is_rail,
                                )))
                                .child(
                                    accordion_panel()
                                        .reveal(true)
                                        .accessibility_label(nsh_core::t!(group_id.label_key()))
                                        .child(sub_list),
                                )
                                .into_element(),
                        );
                    }
                }
            }
        }
        view()
            .role(AccessibilityRole::Navigation)
            .label(nsh_core::t!("chrome5_sidebar_navigation"))
            .flex_col()
            .py(px(6.0))
            .child(
                accordion()
                    .value(accordion_value)
                    .on_change(on_accordion_change)
                    .flex_col()
                    .gap(px(2.0))
                    .children(nav_children),
            )
            .into_element()
    });

    view()
        .h_full()
        .flex_none()
        .overflow_hidden()
        .flex_col()
        .bg(move || theme().sidebar)
        .border_r_1()
        .border_color(move || theme().sidebar_border)
        .w(move || {
            px(if drawer_mode {
                SIDEBAR_WIDTH.min(window().width.0 * 0.86)
            } else if is_rail() {
                SIDEBAR_COLLAPSED_WIDTH
            } else {
                SIDEBAR_WIDTH
            })
        })
        .child(brand_header(state, drawer_mode, is_rail, on_close))
        .child(scroll().smooth_wheel(true).flex_1().child(nav_body))
        .child(
            view()
                .h(px(CHROME_BOTTOM_H))
                .flex_none()
                .w_full()
                .border_t_1()
                .border_color(move || theme().border)
                .flex_row()
                .items_center()
                .child(when(
                    move || !is_rail(),
                    move || {
                        let copy = CopyAction::new();
                        let version = env!("CARGO_PKG_VERSION");
                        let label =
                            SharedString::from(nsh_core::t!("nav.footer", version = version));
                        view()
                            .w_full()
                            .h_full()
                            .px(px(12.0))
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                text(label.clone())
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .tooltip(text_tooltip(label))
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(copy.button(nsh_core::t!("chrome5_copy_version"), move || {
                                Some(version.to_owned())
                            }))
                            .child(copy.feedback())
                    },
                ))
                .child(when(is_rail, move || {
                    let copy = CopyAction::new();
                    let version = env!("CARGO_PKG_VERSION");
                    view()
                        .w_full()
                        .h_full()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .child(copy.button(nsh_core::t!("chrome5_copy_version"), move || {
                            Some(version.to_owned())
                        }))
                        .child(copy.feedback())
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        AccessibilityRole, ApproxTextEngine, Core, MountItem, NodeId, element::Root, platform::Os,
    };

    #[test]
    fn layout_covers_every_page_once_and_derives_group() {
        let all = nav_all_pages();
        let unique: std::collections::BTreeSet<Page> = all.iter().copied().collect();
        assert_eq!(all.len(), 39, "all 39 pages are present in NAV_LAYOUT");
        assert_eq!(all.len(), unique.len(), "every page appears exactly once");
        assert_eq!(
            all,
            vec![
                Page::Overview,
                Page::Website,
                Page::Database,
                Page::Docker,
                Page::Files,
                Page::Terminal,
                Page::Monitor,
                Page::Cron,
                Page::Firewall,
                Page::Ssh,
                Page::Certificate,
                Page::Services,
                Page::Processes,
                Page::Logs,
                Page::Backups,
                Page::Ftp,
                Page::Bots,
                Page::Approvals,
                Page::AgentRooms,
                Page::AgentMerges,
                Page::AgentRepos,
                Page::AgentProviders,
                Page::AgentSettings,
                Page::MailInbox,
                Page::MailDrafts,
                Page::MailOutbox,
                Page::MailSent,
                Page::MailTrash,
                Page::MailAccounts,
                Page::MailLocal,
                Page::Connections,
                Page::HealthCenter,
                Page::Resources,
                Page::Events,
                Page::Apps,
                Page::Toolbox,
                Page::Connectors,
                Page::Channels,
                Page::Settings,
            ],
            "pages follow the 5-group nav order"
        );

        assert_eq!(NAV_LAYOUT.len(), 5, "nav has exactly 5 groups");
        assert_eq!(
            NAV_LAYOUT
                .iter()
                .map(|section| section.label_key)
                .collect::<Vec<_>>(),
            vec![
                "nav.section_ops",
                "nav.section_system",
                "nav.section_workspace",
                "nav.section_insights",
                "nav.section_platform",
            ]
        );
        assert_eq!(
            NAV_LAYOUT
                .iter()
                .map(|section| section.entries.len())
                .collect::<Vec<_>>(),
            vec![8, 8, 5, 3, 5]
        );

        let workspace = &NAV_LAYOUT[2];
        assert_eq!(workspace.entries.len(), 5);
        assert!(matches!(workspace.entries[0], NavEntry::Leaf(Page::Bots)));
        assert!(matches!(
            workspace.entries[1],
            NavEntry::Leaf(Page::Approvals)
        ));
        assert!(matches!(
            workspace.entries[2],
            NavEntry::Group(NavGroup {
                id: NavGroupId::Agents,
                ..
            })
        ));
        assert!(matches!(
            workspace.entries[3],
            NavEntry::Group(NavGroup {
                id: NavGroupId::Mail,
                ..
            })
        ));
        assert!(matches!(
            workspace.entries[4],
            NavEntry::Leaf(Page::Connections)
        ));
        if let NavEntry::Group(agents) = workspace.entries[2] {
            assert_eq!(agents.children.len(), 5);
        }
        if let NavEntry::Group(mail) = workspace.entries[3] {
            assert_eq!(mail.children.len(), 7);
        }

        for section in NAV_LAYOUT {
            for entry in section.entries {
                match entry {
                    NavEntry::Leaf(page) => assert_eq!(group_for_page(*page), None),
                    NavEntry::Group(group) => {
                        for page in group.children {
                            assert_eq!(group_for_page(*page), Some(group.id));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn state_machine_opens_active_group_and_closes_when_inactive() {
        crate::with_page_owner(|| {
            let collapsed = signal(false);
            let state = SidebarState::new(collapsed, Page::Overview);
            assert_eq!(state.open_group.get_untracked(), None);

            // 进入邮局子页：自动展开邮局。
            state.sync_active_page(Page::MailSent);
            assert_eq!(state.open_group.get_untracked(), Some(NavGroupId::Mail));
            assert!(state.is_group_open(NavGroupId::Mail, false));

            // 切换到非分组页（邮局不再活跃）：自动关闭邮局。
            state.sync_active_page(Page::Terminal);
            assert_eq!(state.open_group.get_untracked(), None);
            assert!(!state.is_group_open(NavGroupId::Mail, false));

            // 从邮局切到 Agent 子页：关闭邮局、展开 Agent。
            state.sync_active_page(Page::MailInbox);
            state.sync_active_page(Page::AgentRooms);
            assert_eq!(state.open_group.get_untracked(), Some(NavGroupId::Agents));
            assert!(!state.is_group_open(NavGroupId::Mail, false));

            // 手动折叠当前活跃分组，再手动重新展开。
            state.toggle_group(NavGroupId::Agents, false);
            assert_eq!(state.open_group.get_untracked(), None);
            state.toggle_group(NavGroupId::Agents, false);
            assert_eq!(state.open_group.get_untracked(), Some(NavGroupId::Agents));

            // 图标栏折叠态隐藏子项；点击分组图标自动展开侧栏并打开该分组。
            state.set_collapsed(true);
            assert!(!state.is_group_open(NavGroupId::Agents, false));
            assert!(state.is_group_open(NavGroupId::Agents, true));
            state.toggle_group(NavGroupId::Agents, true);
            assert!(collapsed.get_untracked());
            assert!(!state.is_group_open(NavGroupId::Agents, true));
            state.toggle_group(NavGroupId::Mail, false);
            assert!(!collapsed.get_untracked());
            assert_eq!(state.open_group.get_untracked(), Some(NavGroupId::Mail));
        });
    }

    fn has_text(items: &[MountItem], needle: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(needle)))
    }

    /// 手风琴原生 trigger 的 `aria-expanded` 状态，用于验证真实展开/收起。
    fn trigger_expanded(items: &[MountItem], label: &str) -> Option<bool> {
        items.iter().rev().find_map(|item| match item {
            MountItem::ViewProps { props, .. }
                if props.accessibility.role == AccessibilityRole::Button
                    && props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|value| value.contains(label)) =>
            {
                props.accessibility.state.expanded
            }
            _ => None,
        })
    }

    fn press_target(core: &Core<ApproxTextEngine>, items: &[MountItem], needle: &str) -> NodeId {
        let mut node = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.contains(needle) => Some(*id),
                MountItem::ViewProps { id, props, .. }
                    if props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|v| v.contains(needle)) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("target {needle:?} should be rendered"));
        while !core.listens(node, EventKind::Press) {
            node = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })
                .expect("text should have a pressable ancestor");
        }
        node
    }

    thread_local! {
        static OPEN_GROUP_SNAPSHOT: std::cell::Cell<Option<NavGroupId>> =
            const { std::cell::Cell::new(None) };
    }

    #[component]
    fn SidebarSurface() -> impl IntoElement {
        let active = signal(Page::Overview);
        let collapsed = signal(false);
        let state = SidebarState::new(collapsed, Page::Overview);
        effect(move || {
            state.sync_active_page(active.get());
        });
        effect(move || {
            OPEN_GROUP_SNAPSHOT.with(|slot| slot.set(state.open_group.get()));
        });
        let modules = ModulesState::new();
        sidebar_panel(
            state,
            active,
            modules,
            false,
            Rc::new(move |page| active.set(page)),
            None,
        )
    }

    #[test]
    fn sidebar_interaction_expands_group_and_auto_closes_on_leaf_navigation() {
        crate::with_page_owner(|| {
            sidebar_interaction_expands_group_and_auto_closes_on_leaf_navigation_inner()
        });
    }

    fn sidebar_interaction_expands_group_and_auto_closes_on_leaf_navigation_inner() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<SidebarSurface>(|| ()));

        let mail = nsh_core::t!("nav.mail");
        let agents = nsh_core::t!("nav.agents");
        let sent = nsh_core::t!("nav.mail_sent");
        let rooms = nsh_core::t!("nav.agent_rooms");
        let terminal = nsh_core::t!("nav.terminal");
        let mut seen = core.commit().unwrap().items;
        assert_eq!(OPEN_GROUP_SNAPSHOT.with(std::cell::Cell::get), None);
        assert_eq!(trigger_expanded(&seen, &mail), Some(false));
        assert!(!has_text(&seen, &sent));

        // 点击「邮局」的手风琴 trigger 展开子菜单。
        let mail_trigger = press_target(&core, &seen, &mail);
        core.component_event(mail_trigger, EventKind::Press, &EventPayload::None);
        seen.extend(core.commit().unwrap().items);
        assert_eq!(
            OPEN_GROUP_SNAPSHOT.with(std::cell::Cell::get),
            Some(NavGroupId::Mail)
        );
        assert_eq!(trigger_expanded(&seen, &mail), Some(true));
        assert_eq!(trigger_expanded(&seen, &agents), Some(false));
        assert!(has_text(&seen, &sent));
        assert!(!has_text(&seen, &rooms));

        // 点击子页「已发送」：邮局保持展开。
        let sent_btn = press_target(&core, &seen, &sent);
        core.component_event(sent_btn, EventKind::Press, &EventPayload::None);
        seen.extend(core.commit().unwrap().items);
        assert_eq!(
            OPEN_GROUP_SNAPSHOT.with(std::cell::Cell::get),
            Some(NavGroupId::Mail)
        );
        assert_eq!(trigger_expanded(&seen, &mail), Some(true));

        // 点击叶子页「终端」：邮局不再活跃，自动收起。
        let term_btn = press_target(&core, &seen, &terminal);
        core.component_event(term_btn, EventKind::Press, &EventPayload::None);
        seen.extend(core.commit().unwrap().items);
        assert_eq!(OPEN_GROUP_SNAPSHOT.with(std::cell::Cell::get), None);
        assert_eq!(trigger_expanded(&seen, &mail), Some(false));
        assert!(has_text(&seen, &terminal));
    }
}
