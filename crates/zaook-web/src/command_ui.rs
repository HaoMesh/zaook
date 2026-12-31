//! 全局命令面板（nsh-base `Command`）与轻量通知（nsh-base `Toast`）。
//! 纯 Rust 实现，与官方 gallery 使用同一套底层组件。

use std::{rc::Rc, time::Duration};

use nsh_base::{CommandEntry, CommandItem, ToastTransitionStatus, button, command, theme, toast};
use nsh_core::prelude::*;

use crate::ui::{ModalFrame, Tone, button_secondary, modal_frame, status_badge, tone_fg};
#[cfg(target_arch = "wasm32")]
use crate::ui_layout::CopyAction;
use crate::ui_layout::{action_group, empty_state, text_tooltip};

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AuthSuccess {
    Login,
    Onboarding,
    Logout,
}

#[derive(Clone, Copy)]
pub(super) struct ToastState {
    entries: Signal<Vec<(u64, SharedString, Tone)>>,
    seq: Signal<u64>,
    pending_auth: Signal<Option<AuthSuccess>>,
}

impl ToastState {
    pub(super) fn new() -> Self {
        let state = Self {
            entries: signal(Vec::new()),
            seq: signal(0),
            pending_auth: signal(None),
        };
        provide_context(state);
        state
    }

    pub(super) fn expect_auth(self, action: AuthSuccess) {
        self.pending_auth.set(Some(action));
    }

    pub(super) fn take_auth(self, action: AuthSuccess) -> bool {
        if self.pending_auth.get_untracked() == Some(action) {
            self.pending_auth.set(None);
            true
        } else {
            false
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
            .keywords([
                SharedString::from("theme"),
                SharedString::from("dark"),
                SharedString::from("light"),
                nsh_core::t!("chrome6_command_keyword_appearance").into(),
                nsh_core::t!("chrome6_command_keyword_theme").into(),
            ])
            .shortcut("mod+shift+t")
            .group(nsh_core::t!("command_palette.group_actions")),
    );
    items.push(
        CommandItem::new(
            "action:refresh",
            SharedString::from(nsh_core::t!("command_palette.refresh")),
        )
        .keywords([
            SharedString::from("refresh"),
            SharedString::from("reload"),
            nsh_core::t!("common.refresh").into(),
            nsh_core::t!("chrome6_command_keyword_reload").into(),
        ])
        .group(nsh_core::t!("command_palette.group_actions")),
    );
    items.push(
        CommandItem::new(
            "action:desktop",
            SharedString::from(nsh_core::t!("desktop_ui.mode_switch_desktop")),
        )
        .keywords([
            SharedString::from("desktop"),
            SharedString::from("webos"),
            nsh_core::t!("desktop_ui.desktop_title").into(),
            nsh_core::t!("desktop_ui.experimental_badge").into(),
        ])
        .group(nsh_core::t!("command_palette.group_actions")),
    );
    items
}

/// 结果项来源分组的文案 key；来源 / 类型标签统一使用信息色。
fn command_section(slug: &str) -> &'static str {
    match slug {
        "terminal" | "files" | "processes" | "services" | "cron" => "nav.section_system",
        "docker" | "website" | "certificate" | "database" | "ftp" => "nav.section_apps",
        "firewall" | "ssh" => "nav.section_security",
        "logs" | "backups" | "toolbox" => "nav.section_maint",
        "connectors" | "channels" | "apps" | "settings" => "nav.section_platform",
        "connections" | "bots" | "approvals" => "nav.section_workspace",
        slug if slug.starts_with("agents/") || slug.starts_with("mail/") => "nav.section_workspace",
        _ => "nav.section_core",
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
        (command_section(slug), Tone::Info, command_risk(slug))
    } else {
        let (key, tone) = action_tag(id);
        (key, tone, None)
    };
    let mut right = action_group()
        .justify_end()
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
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .tooltip(text_tooltip(entry.label.clone()))
        .child(
            text(entry.label.clone())
                .flex_1()
                .min_w(px(96.0))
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
            let items = state.items.get_untracked();
            let count = items.len();
            let query = signal(SharedString::from(""));
            let search_label = SharedString::from(nsh_core::t!("command_palette.placeholder"));
            #[cfg(target_arch = "wasm32")]
            let copy = CopyAction::new();
            let palette = command()
            .flex_1()
            .min_h(px(0.0))
            .items(items)
            .placeholder(Some(search_label.clone()))
            .search_accessibility_label(Some(search_label))
            .auto_focus(true)
            .query(move || Some(query.get()))
            .on_query_change(move |value: &SharedString| query.set(value.clone()))
            .search_bar_class(Some(SharedString::from(
                "flex-row items-center gap-2 border-b border-border px-3",
            )))
            .search_class(Some(SharedString::from(
                "flex-1 h-11 text-sm text-foreground placeholder:text-muted-foreground",
            )))
            .list_class(Some(SharedString::from("p-1.5 min-h-0 flex-1 overflow-y-auto")))
            .group_class(Some(SharedString::from(
                "px-2 pt-2.5 pb-1 text-xs font-medium text-muted-foreground",
            )))
            .separator_class(Some(SharedString::from("-mx-1.5 my-1 h-px bg-border")))
            .item_class(Some(SharedString::from(
                "group rounded-md border border-transparent px-2 py-1.5 transition-colors duration-100 hover:bg-muted focus:bg-accent active:opacity-70 disabled:opacity-50",
            )))
            .render_item(command_row)
            .empty(empty_state(
                nsh_core::t!("chrome2_command_empty"),
                Some(nsh_core::t!("chrome3_command_empty_hint")),
                Some(button_secondary(nsh_core::t!("chrome5_command_clear_query"), move || {
                    query.set(SharedString::from(""));
                }).into_element()),
            ))
            .on_select(move |id: &SharedString| {
                state.close();
                if let Some(slug) = id.strip_prefix("page:") {
                    on_page(slug);
                } else {
                    match id.as_ref() {
                        "action:theme" => on_theme(),
                        "action:refresh" => on_refresh(),
                        "action:desktop" => on_desktop(),
                        _ => {}
                    }
                }
            })
            // Command handles Escape while the search field owns focus.
            .on_cancel(move || state.close());
            let frame = ModalFrame::new(
                nsh_core::t!("chrome3_command_title"),
                600.0,
                Rc::new(move || state.close()),
                {
                    #[cfg(target_arch = "wasm32")]
                    let palette = palette.search_suffix(
                        copy.button(nsh_core::t!("chrome5_copy_page_link"), || {
                            web_sys::window()?.location().href().ok()
                        }),
                    );
                    let body = view()
                        .flex_1()
                        .min_h(px(0.0))
                        .flex_col()
                        .gap(px(8.0))
                        .child(action_group().child(status_badge(
                            nsh_core::t!("chrome3_command_count", count = count),
                            || Tone::Info,
                        )))
                        .child(palette);
                    #[cfg(target_arch = "wasm32")]
                    let body = body.child(copy.feedback());
                    body
                },
            )
            .subtitle(nsh_core::t!("chrome3_command_desc"))
            .height(488.0);
            modal_frame(frame)
        },
    )
}

pub(super) fn stack(state: ToastState) -> impl IntoElement {
    if state.take_auth(AuthSuccess::Login) {
        state.push(nsh_core::t!("chrome5_login_done"), Tone::Success);
    } else if state.take_auth(AuthSuccess::Onboarding) {
        state.push(nsh_core::t!("chrome5_onboarding_done"), Tone::Success);
    }

    when(
        move || !state.entries.with(|list| list.is_empty()),
        move || {
            nsh_core::prelude::overlay()
                .anchor_point(move || point(window().width, window().height))
                .placement(Placement::Top)
                .align(Align::End)
                .margin(px(20.0))
                .child(
                    view()
                        .flex_col()
                        .gap(px(8.0))
                        .w(move || px(320.0_f32.min((window().width.0 - 40.0).max(0.0))))
                        .child(each(
                            move || state.entries.get(),
                            |(id, _, _)| *id,
                            move |entry, _| {
                                let (id, message, tone) = entry.get_untracked();
                                toast()
                                    .role(Some(if tone == Tone::Danger {
                                        AccessibilityRole::Alert
                                    } else {
                                        AccessibilityRole::Status
                                    }))
                                    .accessibility_label(message.clone())
                                    .transition_status(ToastTransitionStatus::Present)
                                    .on_dismiss_request(move || state.dismiss(id))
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
                                                text(message)
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .text_size(px(12.0))
                                                    .text_color(move || tone_fg(tone)),
                                            )
                                            .child(
                                                button()
                                                    .flex_none()
                                                    .w(px(24.0))
                                                    .h(px(24.0))
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded(px(6.0))
                                                    .hover(|s| s.bg(move || theme().accent))
                                                    .accessibility_label(nsh_core::t!(
                                                        "common.close"
                                                    ))
                                                    .tooltip(text_tooltip(nsh_core::t!(
                                                        "common.close"
                                                    )))
                                                    .on_press(move || state.dismiss(id))
                                                    .child(text("×").text_color(move || {
                                                        theme().muted_foreground
                                                    })),
                                            ),
                                    )
                            },
                        )),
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
            let items = build_items(|slug| slug == "overview", "Theme".to_string());
            let ids: Vec<String> = items.iter().map(|item| item.id.to_string()).collect();
            assert_eq!(ids.len(), 4);
            assert_eq!(ids[0], "page:overview");
            assert!(ids.contains(&"action:theme".to_string()));
            assert!(ids.contains(&"action:refresh".to_string()));
            assert!(ids.contains(&"action:desktop".to_string()));
            assert!(items[0].keywords.iter().any(|k| k.as_ref() == "overview"));
            assert!(!ids.iter().any(|id| id == "page:database"));
            let data = build_items(|slug| slug == "database", "Theme".to_string());
            assert!(data.iter().any(|item| item.id.as_ref() == "page:database"));
            assert!(!ids.iter().any(|id| id == "page:firewall"));
            let firewall = build_items(|slug| slug == "firewall", "Theme".to_string());
            assert!(
                firewall
                    .iter()
                    .any(|item| item.id.as_ref() == "page:firewall")
            );
            assert!(!ids.iter().any(|id| id == "page:ssh"));
            let ops = build_items(|slug| slug == "ssh", "Theme".to_string());
            assert!(ops.iter().any(|item| item.id.as_ref() == "page:ssh"));
            assert!(!ids.iter().any(|id| id == "page:logs"));
            let logs = build_items(|slug| slug == "logs", "Theme".to_string());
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
                        state.toggle(build_items(
                            |slug| matches!(slug, "overview" | "firewall"),
                            "Theme".into(),
                        ));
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
        let command_title = opened
            .iter()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. }
                    if text.text.ends_with(crate::Page::Firewall.title_key()) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("risk-marked command remains visible");
        let title = core.measure(command_title).unwrap();
        assert!(title.frame.size.width.0 >= 96.0);
        assert!(title.page.x.0 + title.frame.size.width.0 <= size.width.0);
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
