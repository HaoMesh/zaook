//! 全局命令面板（nsh-base `Command`）与轻量通知（nsh-base `Toast`）。
//! 纯 Rust 实现，与官方 gallery 使用同一套底层组件。

use std::{rc::Rc, time::Duration};

use nsh_base::{
    Anchor, CommandEntry, CommandItem, ToastManager, ToastMotion, ToastOptions, ToastStackState,
    ToastTransitionStatus, button, command, theme, toast, toast_stack,
};
use nsh_core::prelude::*;
use nsh_core::time::{Instant, now};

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

const MAX_TOASTS: usize = 4;
const TOAST_TIMEOUT_MS: u64 = 3200;
const TOAST_TICK_MS: u64 = 50;

#[derive(Clone)]
struct ToastAction {
    label: SharedString,
    on_press: Rc<dyn Fn()>,
}

impl std::fmt::Debug for ToastAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastAction")
            .field("label", &self.label)
            .finish()
    }
}

impl PartialEq for ToastAction {
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label && Rc::ptr_eq(&self.on_press, &other.on_press)
    }
}

#[derive(Clone)]
struct ToastContent {
    message: SharedString,
    tone: Tone,
    action: Option<ToastAction>,
}

#[derive(Clone, Debug, PartialEq)]
struct ShownToast {
    id: u64,
    message: SharedString,
    tone: Tone,
    action: Option<ToastAction>,
    status: ToastTransitionStatus,
}

fn toast_motion() -> ToastMotion {
    ToastMotion {
        collapsed_visible: MAX_TOASTS,
        ..ToastMotion::sonner()
    }
}

#[derive(Clone, Copy)]
pub(super) struct ToastState {
    manager: Stored<ToastManager<u64, ToastContent>>,
    shown: Signal<Vec<ShownToast>>,
    next_id: Stored<u64>,
    paused: Signal<bool>,
    pending_auth: Signal<Option<AuthSuccess>>,
}

impl ToastState {
    pub(super) fn new() -> Self {
        let state = Self {
            manager: stored(ToastManager::<u64, ToastContent>::new(toast_motion())),
            shown: signal(Vec::new()),
            next_id: stored(0_u64),
            paused: signal(false),
            pending_auth: signal(None),
        };
        // One interval owned by the App root: `set_interval` captures
        // `Owner::current()` and its task is cancelled when that owner goes,
        // so 0->1->0->1 transitions never create a second clock and unmount
        // leaves none behind. The root `ToastManager` keeps toasts alive
        // across `ToastStack` unmounts (auth changes), and `advance` is a
        // no-op with an empty manager.
        set_interval(Duration::from_millis(TOAST_TICK_MS), move || {
            state.tick(now());
        });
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
        self.push_content(message.into(), tone, None);
    }

    #[allow(dead_code)] // Ready for business undo/retry actions (e.g. draft delete).
    pub(super) fn push_action(
        self,
        message: impl Into<SharedString>,
        tone: Tone,
        action: impl Into<SharedString>,
        on_press: impl Fn() + 'static,
    ) {
        self.push_content(
            message.into(),
            tone,
            Some(ToastAction {
                label: action.into(),
                on_press: Rc::new(on_press),
            }),
        );
    }

    fn push_content(self, message: SharedString, tone: Tone, action: Option<ToastAction>) {
        let id = self.next_id.with(|next| {
            *next = (*next).wrapping_add(1);
            *next
        });
        let content = ToastContent {
            message,
            tone,
            action,
        };
        let at = now();
        self.manager
            .with(|manager| push_toast(manager, id, content, at));
        self.sync();
    }

    /// Advances the root lifecycle clock to `at`, pausing present timeouts
    /// while the hovered/expanded stack is active.
    fn tick(self, at: Instant) -> bool {
        let paused = self.paused.get_untracked();
        let changed = self
            .manager
            .with(|manager| manager.advance(at, paused).changed);
        if changed {
            self.sync();
        }
        changed
    }

    /// Empties the root manager when the stack unmounts, so toasts from a
    /// previous session neither expire invisibly nor reappear on re-auth.
    fn reset(self) {
        self.manager.replace(ToastManager::new(toast_motion()));
        self.shown.try_set(Vec::new());
    }

    fn dismiss(self, id: u64) {
        if self.manager.with(|manager| manager.dismiss(&id, now())) {
            self.sync();
        }
    }

    fn dismiss_newest(self) {
        let newest = self.manager.with(|manager| {
            manager
                .iter()
                .rev()
                .find(|(_, _, status)| *status != ToastTransitionStatus::Ending)
                .map(|(id, _, _)| *id)
        });
        if let Some(id) = newest {
            self.dismiss(id);
        }
    }

    fn sync(self) {
        let shown = self
            .manager
            .with(|manager| visible_toasts(manager, MAX_TOASTS));
        self.shown.set(shown);
    }
}

/// Begins the exit transition of non-ending toasts that the next push would
/// push out of the rendered window (`MAX_TOASTS - 1` newer existing toasts
/// plus the incoming one), so overflow plays its exit motion.
fn dismiss_overflow(manager: &mut ToastManager<u64, ToastContent>, at: Instant) {
    let overflow = manager.len().saturating_sub(MAX_TOASTS - 1);
    let ids = manager
        .iter()
        .enumerate()
        .filter(|(index, (_, _, status))| {
            *index < overflow && *status != ToastTransitionStatus::Ending
        })
        .map(|(_, (id, _, _))| *id)
        .collect::<Vec<_>>();
    for id in ids {
        manager.dismiss(&id, at);
    }
}

fn push_toast(
    manager: &mut ToastManager<u64, ToastContent>,
    id: u64,
    content: ToastContent,
    at: Instant,
) {
    dismiss_overflow(manager, at);
    // Actionable and error toasts stay long enough to read and act on.
    let timeout = if content.action.is_some() {
        None
    } else {
        let ms = match content.tone {
            Tone::Danger => 8000,
            Tone::Warning => 6000,
            _ => TOAST_TIMEOUT_MS,
        };
        Some(Duration::from_millis(ms))
    };
    manager.push(id, content, ToastOptions::timeout(timeout), at);
}

/// The newest `limit` mounted toasts, oldest first. Exiting toasts count
/// toward the cap, so their exit transition stays rendered.
fn visible_toasts(manager: &ToastManager<u64, ToastContent>, limit: usize) -> Vec<ShownToast> {
    let mut shown = manager
        .iter()
        .rev()
        .take(limit)
        .map(|(id, content, status)| ShownToast {
            id: *id,
            message: content.message.clone(),
            tone: content.tone,
            action: content.action.clone(),
            status,
        })
        .collect::<Vec<_>>();
    shown.reverse();
    shown
}

/// 窄屏没有桌面模式界面，隐藏该动作以免提示成功却无任何变化。
pub(super) fn desktop_action_available() -> bool {
    untracked(|| horizontal_size_class() != SizeClass::Compact)
}

/// 构建命令列表：所有已启用页面 + 常用全局动作。
pub(super) fn build_items(enabled: impl Fn(&str) -> bool, theme_label: String) -> Vec<CommandItem> {
    build_items_for_size(enabled, theme_label, desktop_action_available())
}

fn build_items_for_size(
    enabled: impl Fn(&str) -> bool,
    theme_label: String,
    allow_desktop: bool,
) -> Vec<CommandItem> {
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
    if allow_desktop {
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
    }
    items
}

/// 结果项来源分组的文案 key；来源 / 类型标签统一使用信息色。
fn command_section(slug: &str) -> &'static str {
    match slug {
        "overview" | "website" | "database" | "docker" | "files" | "terminal" | "monitor"
        | "cron" => "nav.section_ops",
        "firewall" | "ssh" | "certificate" | "services" | "processes" | "logs" | "backups"
        | "ftp" => "nav.section_system",
        "health" | "resources" | "events" => "nav.section_insights",
        "apps" | "toolbox" | "connectors" | "channels" | "settings" => "nav.section_platform",
        "connections" | "bots" | "approvals" => "nav.section_workspace",
        slug if slug.starts_with("agents/") || slug.starts_with("mail/") => "nav.section_workspace",
        _ => "nav.section_ops",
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
                        "action:desktop" if desktop_action_available() => on_desktop(),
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

/// Routes a page-level notice signal into the global Toast stack and clears it
/// so the same short feedback never renders twice (inline + toast). Safe to
/// call from page states created outside an App owner (e.g. unit tests): no
/// context means no bridge.
pub(super) fn bridge_notice<T: Clone + 'static>(
    signal: Signal<Option<T>>,
    extract: impl Fn(T) -> (SharedString, Tone) + 'static,
) {
    let Some(toasts) = use_context::<ToastState>() else {
        return;
    };
    effect(move || {
        if let Some(value) = signal.get() {
            let (message, tone) = extract(value);
            signal.set(None);
            toasts.push(message, tone);
        }
    });
}

pub(super) fn bridge_plain<T: Clone + Into<SharedString> + 'static>(
    signal: Signal<Option<T>>,
    tone: Tone,
) {
    bridge_notice(signal, move |value| (value.into(), tone));
}

pub(super) fn bridge_tone_message<T: Clone + Into<SharedString> + 'static>(
    signal: Signal<Option<(Tone, T)>>,
) {
    bridge_notice(signal, |(tone, message)| (message.into(), tone));
}

pub(super) fn bridge_message_tone<T: Clone + Into<SharedString> + 'static>(
    signal: Signal<Option<(T, Tone)>>,
) {
    bridge_notice(signal, |(message, tone)| (message.into(), tone));
}

pub(super) fn stack(state: ToastState) -> impl IntoElement {
    if state.take_auth(AuthSuccess::Login) {
        state.push(nsh_core::t!("chrome5_login_done"), Tone::Success);
    } else if state.take_auth(AuthSuccess::Onboarding) {
        state.push(nsh_core::t!("chrome5_onboarding_done"), Tone::Success);
    }
    let stack_state = ToastStackState::new();
    // Mirror the stack's expansion into `paused`; the root clock reads it on
    // each tick. On unmount, `clean_owner` disposes this effect before running
    // cleanups, so the reset below cannot be overwritten by a stale read.
    effect(move || {
        state.paused.set(stack_state.is_expanded());
    });
    cleanup(move || {
        state.paused.try_set(false);
        state.reset();
    });
    nsh_core::prelude::overlay()
        .anchor_point(move || point(window().width, window().height))
        .placement(Placement::Top)
        .align(Align::End)
        .margin(px(20.0))
        .child(
            toast_stack()
                .motion(toast_motion())
                .placement(Anchor::BottomRight)
                .state(stack_state)
                .w(move || px(320.0_f32.min((window().width.0 - 40.0).max(0.0))))
                .on_cancel(move || state.dismiss_newest())
                .child(each(
                    move || state.shown.get(),
                    |entry| entry.id,
                    move |item, _| {
                        let entry = item.get_untracked();
                        let id = entry.id;
                        let tone = entry.tone;
                        let message = entry.message;
                        let action = entry.action;
                        let label = message.clone();
                        toast()
                            .role(Some(if tone == Tone::Danger {
                                AccessibilityRole::Alert
                            } else {
                                AccessibilityRole::Status
                            }))
                            .accessibility_label(move || Some(label.clone()))
                            .transition_status(move || item.get().status)
                            .on_dismiss_request(move || state.dismiss(id))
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
                            .transition_all()
                            .duration(200.0)
                            .starting_class("opacity-0 translate-y-4")
                            .ending_class("opacity-0 scale-95")
                            .swiping_class("transition-none")
                            .child(
                                text(message)
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(12.0))
                                    .text_color(move || tone_fg(tone)),
                            )
                            .child(when(
                                {
                                    let has_action = action.is_some();
                                    move || has_action
                                },
                                move || {
                                    let action = action.clone().expect("action checked");
                                    let dismiss_id = id;
                                    button()
                                        .flex_none()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(move || theme().accent)
                                        .hover(|s| s.opacity(0.85))
                                        .on_press(move || {
                                            (action.on_press)();
                                            state.dismiss(dismiss_id);
                                        })
                                        .child(
                                            text(action.label.clone())
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().card_foreground),
                                        )
                                },
                            ))
                            .child(
                                button()
                                    .flex_none()
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.0))
                                    .hover(|s| s.bg(move || theme().accent))
                                    .accessibility_label(nsh_core::t!("common.close"))
                                    .tooltip(text_tooltip(nsh_core::t!("common.close")))
                                    .on_press(move || state.dismiss(id))
                                    .child(text("×").text_color(move || theme().muted_foreground)),
                            )
                    },
                )),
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

    fn toast_content(text: impl Into<SharedString>) -> ToastContent {
        ToastContent {
            message: text.into(),
            tone: Tone::Info,
            action: None,
        }
    }

    #[test]
    fn toast_cap_includes_exiting_toasts_and_dismisses_overflow() {
        let motion = toast_motion();
        let start = Instant::now();
        let mut manager = ToastManager::<u64, ToastContent>::new(motion);
        for id in 1..=6 {
            push_toast(
                &mut manager,
                id,
                toast_content(id.to_string()),
                start + Duration::from_millis(id * 10),
            );
            let shown = visible_toasts(&manager, MAX_TOASTS);
            assert!(shown.len() <= MAX_TOASTS);
        }
        let ids = visible_toasts(&manager, MAX_TOASTS)
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec![3, 4, 5, 6]);
        // 1 and 2 were overflowed by pushes 5 and 6 and must be exiting.
        assert_eq!(
            manager
                .iter()
                .filter(|(id, _, status)| **id <= 2 && *status == ToastTransitionStatus::Ending)
                .count(),
            2
        );

        // An exiting toast inside the rendered window still counts toward 4.
        let at = start + Duration::from_millis(70);
        assert!(manager.dismiss(&5, at));
        push_toast(
            &mut manager,
            7,
            toast_content("7"),
            at + Duration::from_millis(10),
        );
        let shown = visible_toasts(&manager, MAX_TOASTS);
        assert_eq!(shown.len(), MAX_TOASTS);
        assert_eq!(
            shown.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![4, 5, 6, 7]
        );
        assert_eq!(shown[1].status, ToastTransitionStatus::Ending);
        assert_eq!(
            shown
                .iter()
                .filter(|t| t.status == ToastTransitionStatus::Ending)
                .count(),
            1
        );
    }

    #[test]
    fn toast_advance_with_deterministic_instants_pauses_timeout() {
        let motion = toast_motion();
        let start = Instant::now();
        let mut manager = ToastManager::<u64, ToastContent>::new(motion);
        push_toast(&mut manager, 1, toast_content("one"), start);
        assert_eq!(
            visible_toasts(&manager, MAX_TOASTS)[0].status,
            ToastTransitionStatus::Starting
        );

        let present_at = start + motion.duration;
        assert!(manager.advance(present_at, false).changed);
        assert_eq!(
            visible_toasts(&manager, MAX_TOASTS)[0].status,
            ToastTransitionStatus::Present
        );

        // Pausing freezes the present timeout even across a long tick.
        let paused_at = present_at + Duration::from_secs(60);
        assert!(!manager.advance(paused_at, true).changed);
        assert_eq!(
            visible_toasts(&manager, MAX_TOASTS)[0].status,
            ToastTransitionStatus::Present
        );

        // Only unpaused time counts toward the timeout.
        let ending_at = paused_at + Duration::from_millis(TOAST_TIMEOUT_MS);
        let ending = manager.advance(ending_at, false);
        assert_eq!(ending.ending, vec![1]);
        assert_eq!(
            visible_toasts(&manager, MAX_TOASTS)[0].status,
            ToastTransitionStatus::Ending
        );

        let removed = manager.advance(ending_at + motion.exit_duration, false);
        assert_eq!(removed.removed.len(), 1);
        assert!(visible_toasts(&manager, MAX_TOASTS).is_empty());
    }

    #[test]
    fn toast_timeout_scales_with_tone_and_action() {
        crate::with_page_owner(|| {
            let start = Instant::now();
            let mut manager = ToastManager::<u64, ToastContent>::new(toast_motion());
            push_toast(&mut manager, 1, toast_content("info"), start);
            push_toast(
                &mut manager,
                2,
                ToastContent {
                    message: "error".into(),
                    tone: Tone::Danger,
                    action: None,
                },
                start,
            );
            let state = ToastState::new();
            state.push_action("草稿已删除", Tone::Success, "撤销", || {});
            state.manager.with(|m| {
                let (id, content, _) = m.iter().next().expect("action toast");
                push_toast(&mut manager, 3, content.clone(), start);
                assert_eq!(
                    content.action.as_ref().map(|a| a.label.clone()),
                    Some(SharedString::from("撤销"))
                );
                assert_eq!(*id, 1);
            });
            assert_eq!(state.shown.get_untracked().len(), 1);

            let motion = toast_motion();
            manager.advance(start + motion.duration, false);
            let at = start + motion.duration + Duration::from_millis(TOAST_TIMEOUT_MS + 1000);
            let advanced = manager.advance(at, false);
            assert!(advanced.ending.contains(&1));
            assert!(!advanced.ending.contains(&2));
            assert!(!advanced.ending.contains(&3));
        });
    }

    fn toast_state_tick_syncs_and_honors_pause_body() {
        let state = ToastState::new();
        let motion = toast_motion();
        let start = Instant::now();
        state.manager.with(|manager| {
            push_toast(manager, 1, toast_content("one"), start);
        });
        state.sync();
        assert_eq!(state.shown.get_untracked().len(), 1);

        let present_at = start + motion.duration;
        assert!(state.tick(present_at));
        assert_eq!(
            state.shown.get_untracked()[0].status,
            ToastTransitionStatus::Present
        );

        let paused_at = present_at + Duration::from_millis(TOAST_TIMEOUT_MS) * 2;
        state.paused.set(true);
        assert!(!state.tick(paused_at));
        assert_eq!(
            state.shown.get_untracked()[0].status,
            ToastTransitionStatus::Present
        );

        state.paused.set(false);
        assert!(state.tick(paused_at + Duration::from_millis(TOAST_TIMEOUT_MS)));
        assert_eq!(
            state.shown.get_untracked()[0].status,
            ToastTransitionStatus::Ending
        );
    }

    #[test]
    fn toast_state_tick_syncs_and_honors_pause() {
        crate::with_page_owner(toast_state_tick_syncs_and_honors_pause_body);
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

            let compact = build_items_for_size(|_| true, "Theme".into(), false);
            let has = |items: &[CommandItem], id: &str| {
                items.iter().any(|item| item.id.to_string() == id)
            };
            assert!(has(&compact, "action:refresh"));
            assert!(has(&compact, "action:theme"));
            assert!(!has(&compact, "action:desktop"));
            let wide = build_items_for_size(|_| true, "Theme".into(), true);
            assert!(has(&wide, "action:desktop"));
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
