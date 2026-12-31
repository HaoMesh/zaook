//! 全局命令面板（nsh-base `Command`）与轻量通知（nsh-base `Toast`）。
//! 纯 Rust 实现，与官方 gallery 使用同一套底层组件。

use std::time::Duration;

use nsh_base::{
    CommandEntry, CommandItem, ToastTransitionStatus, button, command, dialog, theme, toast,
};
use nsh_core::PointerEvents;
use nsh_core::prelude::*;

use crate::ui::{Tone, status_badge, tone_fg};

#[derive(Clone, Copy)]
pub(super) struct PaletteState {
    pub open: Signal<bool>,
    pub items: Signal<Vec<CommandItem>>,
}

impl PaletteState {
    pub(super) fn new() -> Self {
        Self {
            open: signal(false),
            items: signal(Vec::new()),
        }
    }

    pub(super) fn toggle(self, items: Vec<CommandItem>) {
        if self.open.get_untracked() {
            self.open.set(false);
        } else {
            self.items.set(items);
            self.open.set(true);
        }
    }

    pub(super) fn close(self) {
        self.open.set(false);
    }
}

#[derive(Clone, Copy)]
pub(super) struct ToastState {
    entries: Signal<Vec<(u64, SharedString, Tone)>>,
    seq: Signal<u64>,
}

impl ToastState {
    pub(super) fn new() -> Self {
        Self {
            entries: signal(Vec::new()),
            seq: signal(0),
        }
    }

    pub(super) fn push(self, message: impl Into<SharedString>, tone: Tone) {
        let id = self.seq.get_untracked().wrapping_add(1);
        self.seq.set(id);
        self.entries.update(|list| {
            list.push((id, message.into(), tone));
            while list.len() > 4 {
                list.remove(0);
            }
        });
        set_timeout(Duration::from_millis(3200), move || {
            self.entries
                .update(|list| list.retain(|(item, _, _)| *item != id));
        });
    }

    fn dismiss(self, id: u64) {
        self.entries
            .update(|list| list.retain(|(item, _, _)| *item != id));
    }
}

/// 构建命令列表：所有已启用页面 + 常用全局动作。
pub(super) fn build_items(enabled: impl Fn(&str) -> bool, theme_label: String) -> Vec<CommandItem> {
    let mut items = Vec::new();
    for page in crate::nav_all_pages() {
        let slug = page.slug();
        if !crate::hub_ui::visible(slug) || !enabled(slug) {
            continue;
        }
        items.push(
            CommandItem::new(
                SharedString::from(format!("page:{slug}")),
                SharedString::from(page.title()),
            )
            .keywords([slug.to_string(), nsh_core::t!(page.nav_key()).to_string()])
            .group(nsh_core::t!("command_palette.group_pages")),
        );
    }
    items.push(
        CommandItem::new("action:theme", SharedString::from(theme_label))
            .keywords(["theme", "dark", "light", "外观", "主题"])
            .shortcut("mod+shift+t")
            .group(nsh_core::t!("command_palette.group_actions")),
    );
    items.push(
        CommandItem::new(
            "action:refresh",
            SharedString::from(nsh_core::t!("command_palette.refresh")),
        )
        .keywords(["refresh", "reload", "刷新", "重载"])
        .group(nsh_core::t!("command_palette.group_actions")),
    );
    items.push(
        CommandItem::new(
            "action:desktop",
            SharedString::from(nsh_core::t!("desktop_ui.mode_switch_desktop")),
        )
        .keywords(["desktop", "webos", "桌面", "实验"])
        .group(nsh_core::t!("command_palette.group_actions")),
    );
    items
}

/// 结果项来源分组的语义色调与文案 key。
fn command_section(slug: &str) -> (&'static str, Tone) {
    match slug {
        "terminal" | "files" | "processes" | "services" | "cron" => {
            ("nav.section_system", Tone::Info)
        }
        "docker" | "website" | "certificate" | "database" | "ftp" => {
            ("nav.section_apps", Tone::Success)
        }
        "firewall" | "ssh" => ("nav.section_security", Tone::Warning),
        "logs" | "backups" | "toolbox" => ("nav.section_maint", Tone::Muted),
        "connectors" | "channels" | "apps" | "settings" => ("nav.section_platform", Tone::Info),
        "connections" | "bots" | "approvals" => ("nav.section_workspace", Tone::Info),
        slug if slug.starts_with("agents/") || slug.starts_with("mail/") => {
            ("nav.section_workspace", Tone::Info)
        }
        _ => ("nav.section_core", Tone::Info),
    }
}

/// 高风险命令的风险级别标签（Danger）。
fn command_risk(slug: &str) -> Option<(&'static str, Tone)> {
    match slug {
        "firewall" | "ssh" => Some(("chrome2_command_danger", Tone::Danger)),
        _ => None,
    }
}

/// 快捷操作的语义标签。
fn action_tag(id: &str) -> (&'static str, Tone) {
    match id {
        "action:desktop" => ("desktop_ui.experimental_badge", Tone::Warning),
        "action:refresh" => ("nav.section_system", Tone::Info),
        _ => ("command_palette.group_actions", Tone::Info),
    }
}

/// 自定义结果项：命令名称 + 类型/风险/来源彩色标签。
fn command_row(entry: &CommandEntry) -> View {
    let id = entry.id.as_ref();
    let (tag_key, tag_tone, risk) = if let Some(slug) = id.strip_prefix("page:") {
        let (key, tone) = command_section(slug);
        (key, tone, command_risk(slug))
    } else {
        let (key, tone) = action_tag(id);
        (key, tone, None)
    };
    let mut right = view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(status_badge(nsh_core::t!(tag_key), move || tag_tone).flex_none());
    if let Some((risk_key, risk_tone)) = risk {
        right = right.child(status_badge(nsh_core::t!(risk_key), move || risk_tone).flex_none());
    }
    if let Some(shortcut) = entry.shortcut_label.clone() {
        right = right.child(
            view()
                .flex_none()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .bg(move || theme().muted)
                .child(
                    text(shortcut)
                        .font_family(crate::ui::mono_font)
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                ),
        );
    }
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            text(entry.label.clone())
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(13.0))
                .text_color(move || theme().foreground),
        )
        .child(right)
}

pub(super) fn overlay(
    state: PaletteState,
    on_page: impl Fn(&str) + Copy + 'static,
    on_theme: impl Fn() + Copy + 'static,
    on_refresh: impl Fn() + Copy + 'static,
    on_desktop: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    when(
        move || state.open.get(),
        move || {
            let close_click = state;
            let close_cancel = state;
            let close_select = state;
            let items = state.items.get_untracked();
            let count = items.len();
            dialog().on_cancel(move || close_cancel.close()).child(
            view()
                .w_full()
                .h_full()
                .relative()
                .bg(move || theme().foreground.opacity(0.42))
                .child(
                    view()
                        .absolute()
                        .left(px(0.0))
                        .top(px(0.0))
                        .w_full()
                        .h_full()
                        .on_press(move || close_click.close()),
                )
                .child(
                    view()
                        .absolute()
                        .top(px(96.0))
                        .left(px(0.0))
                        .right(px(0.0))
                        .flex_col()
                        .items_center()
                        .px(px(16.0))
                        .child(
                            view()
                                .w(move || {
                                    px(600.0_f32.min((window().width.0 - 32.0).max(0.0)))
                                })
                                .max_w_full()
                                .rounded(px(14.0))
                                .bg(move || theme().card)
                                .border_1()
                                .border_color(move || theme().border)
                                .shadow_lg()
                                .overflow_hidden()
                                .child(
                                    view()
                                        .w_full()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .px(px(14.0))
                                        .pt(px(10.0))
                                        .child(
                                            view()
                                                .w_full()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .child(
                                                    text(nsh_core::t!("chrome3_command_title"))
                                                        .text_size(px(13.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(move || theme().foreground),
                                                )
                                                .child(
                                                    status_badge(
                                                        move || {
                                                            nsh_core::t!(
                                                                "chrome3_command_count",
                                                                count = count
                                                            )
                                                        },
                                                        || Tone::Info,
                                                    )
                                                    .flex_none(),
                                                ),
                                        )
                                        .child(
                                            text(nsh_core::t!("chrome3_command_desc"))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                )
                                .child(
                                    command()
                                        .items(items)
                                        .placeholder(Some(SharedString::from(nsh_core::t!(
                                            "command_palette.placeholder"
                                        ))))
                                        .auto_focus(true)
                                        .search_bar_class(Some(SharedString::from(
                                            "flex-row items-center gap-2 border-b border-border px-3",
                                        )))
                                        .search_class(Some(SharedString::from(
                                            "flex-1 h-11 text-sm text-foreground placeholder:text-muted-foreground",
                                        )))
                                        .list_class(Some(SharedString::from(
                                            "p-1.5 max-h-80 overflow-y-auto",
                                        )))
                                        .group_class(Some(SharedString::from(
                                            "px-2 pt-2.5 pb-1 text-xs font-medium text-muted-foreground",
                                        )))
                                        .separator_class(Some(SharedString::from(
                                            "-mx-1.5 my-1 h-px bg-border",
                                        )))
                                        .item_class(Some(SharedString::from(
                                            "group rounded-md border border-transparent px-2 py-1.5 transition-colors duration-100 hover:bg-muted focus:bg-accent active:opacity-70 disabled:opacity-50",
                                        )))
                                        .render_item(command_row)
                                        .empty(
                                            view()
                                                .w_full()
                                                .flex_col()
                                                .items_center()
                                                .justify_center()
                                                .gap(px(6.0))
                                                .px(px(16.0))
                                                .py(px(20.0))
                                                .child(status_badge(
                                                    nsh_core::t!("chrome2_command_empty"),
                                                    || Tone::Muted,
                                                ))
                                                .child(
                                                    text(nsh_core::t!(
                                                        "chrome3_command_empty_hint"
                                                    ))
                                                    .text_size(px(11.0))
                                                    .text_color(move || theme().muted_foreground),
                                                ),
                                        )
                                        .on_select(move |id: &SharedString| {
                                            let raw = id.to_string();
                                            close_select.close();
                                            if let Some(slug) = raw.strip_prefix("page:") {
                                                on_page(slug);
                                            } else {
                                                match raw.as_str() {
                                                    "action:theme" => on_theme(),
                                                    "action:refresh" => on_refresh(),
                                                    "action:desktop" => on_desktop(),
                                                    _ => {}
                                                }
                                            }
                                        })
                                        .on_cancel(move || close_cancel.close()),
                                ),
                        ),
                ),
        )
        },
    )
}

pub(super) fn stack(state: ToastState) -> impl IntoElement {
    when(
        move || !state.entries.with(|list| list.is_empty()),
        move || {
            let entries = state.entries.get();
            let mut column = view()
                .flex_col()
                .gap(px(8.0))
                .w(move || px(320.0_f32.min((window().width.0 - 40.0).max(160.0))))
                .max_w_full();
            for (id, message, tone) in entries {
                let dismiss = state;
                column = column.child(
                    toast()
                        .transition_status(ToastTransitionStatus::Present)
                        .on_dismiss_request(move || dismiss.dismiss(id))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(10.0))
                                .bg(move || theme().card)
                                .border_1()
                                .border_color(move || theme().border)
                                .shadow_md()
                                .child(
                                    view()
                                        .flex_none()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded(px(999.0))
                                        .bg(move || tone_fg(tone)),
                                )
                                .child(
                                    text(message)
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(12.0))
                                        .text_color(move || theme().foreground),
                                )
                                .child(
                                    button()
                                        .flex_none()
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .flex_row()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(move || theme().accent))
                                        .accessibility_label(nsh_core::t!("common.close"))
                                        .on_press(move || dismiss.dismiss(id))
                                        .child(
                                            text("×")
                                                .text_size(px(14.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                ),
                        ),
                );
            }
            dialog().child(
                view()
                    .w_full()
                    .h_full()
                    .relative()
                    .pointer_events(PointerEvents::BoxNone)
                    .child(
                        view()
                            .absolute()
                            .right(px(20.0))
                            .bottom(px(20.0))
                            .child(column),
                    ),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_items_respects_disabled_modules_and_includes_actions() {
        crate::with_page_owner(|| {
            let items = build_items(|slug| slug == "overview", "深色".to_string());
            let ids: Vec<String> = items.iter().map(|item| item.id.to_string()).collect();
            assert_eq!(ids.len(), 4);
            assert_eq!(ids[0], "page:overview");
            assert!(ids.contains(&"action:theme".to_string()));
            assert!(ids.contains(&"action:refresh".to_string()));
            assert!(ids.contains(&"action:desktop".to_string()));
            assert!(items[0].keywords.iter().any(|k| k.as_ref() == "overview"));
            assert!(!ids.iter().any(|id| id == "page:database"));
            let data = build_items(|slug| slug == "database", "深色".to_string());
            assert!(data.iter().any(|item| item.id.as_ref() == "page:database"));
            assert!(!ids.iter().any(|id| id == "page:firewall"));
            let firewall = build_items(|slug| slug == "firewall", "深色".to_string());
            assert!(
                firewall
                    .iter()
                    .any(|item| item.id.as_ref() == "page:firewall")
            );
            assert!(!ids.iter().any(|id| id == "page:ssh"));
            let ops = build_items(|slug| slug == "ssh", "深色".to_string());
            assert!(ops.iter().any(|item| item.id.as_ref() == "page:ssh"));
            assert!(!ids.iter().any(|id| id == "page:logs"));
            let logs = build_items(|slug| slug == "logs", "深色".to_string());
            assert!(logs.iter().any(|item| item.id.as_ref() == "page:logs"));
        });
    }

    #[test]
    fn palette_toggle_and_close() {
        crate::with_page_owner(|| {
            let state = PaletteState::new();
            assert!(!state.open.get_untracked());
            state.toggle(vec![CommandItem::new("a", "A")]);
            assert!(state.open.get_untracked());
            assert_eq!(state.items.get_untracked().len(), 1);
            state.close();
            assert!(!state.open.get_untracked());
        });
    }

    #[component]
    fn PaletteSurface() -> impl IntoElement {
        let state = PaletteState::new();
        let selected: Signal<SharedString> = signal(SharedString::from(""));
        view()
            .flex_1()
            .child(
                button()
                    .on_press(move || {
                        state.toggle(build_items(|slug| slug == "overview", "深色".into()));
                    })
                    .child(text("open palette")),
            )
            .child(text(move || selected.get()))
            .child(overlay(
                state,
                move |slug| selected.set(SharedString::from(slug.to_owned())),
                || {},
                || {},
                || {},
            ))
    }

    #[test]
    fn palette_card_fits_narrow_viewport() {
        use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

        let size = Size::new(Points(360.), Points(640.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<PaletteSurface>(|| ()));
        let init = core.commit().unwrap().items;
        let label = init
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text == "open palette" => Some(*id),
                _ => None,
            })
            .unwrap();
        let mut target = label;
        while !core.listens(target, EventKind::Press) {
            target = init
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == target => Some(*parent),
                    _ => None,
                })
                .unwrap();
        }
        core.component_event(target, EventKind::Press, &EventPayload::None);
        let opened = core.commit().unwrap().items;
        let widths: Vec<f32> = opened
            .iter()
            .filter_map(|item| match item {
                MountItem::Frame { frame, .. } => Some(frame.size.width.0),
                _ => None,
            })
            .collect();
        assert!(!widths.is_empty());
        assert!(
            widths.iter().all(|w| *w <= size.width.0),
            "palette overflows narrow viewport: {widths:?}"
        );
        assert!(
            widths.iter().any(|w| *w <= size.width.0 - 32.0),
            "palette ignores viewport padding: {widths:?}"
        );
    }
}
