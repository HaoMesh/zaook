use super::*;
use crate::ui_layout::{empty_state, loading_state, text_tooltip};
use nsh_base::{menu, menu_item, tab, tabs, toolbar, toolbar_group};
use nsh_core::geometry::Axis;

pub(super) fn row() -> View {
    view().flex_row().items_center().gap(px(6.0))
}

pub(super) fn heading(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_size(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground)
}

pub(super) fn hint(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_size(px(12.0))
        .text_color(move || theme().muted_foreground)
}

pub(super) fn action(
    label: impl IntoReactive<SharedString> + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button_secondary_state(label, || false, on_press)
        .h(px(26.0))
        .px(px(7.0))
}

/// 窄于该宽度时，次要工具收进菜单，仅保留核心动作直接可点。
const COMPACT_WIDTH: f32 = 720.0;
const MENU_POPUP_CLASS: &str =
    "min-w-40 max-w-56 rounded-lg border border-border bg-popover p-1 shadow-lg";
const MENU_ITEM_CLASS: &str = "flex-row items-center gap-2 w-full rounded-md px-2 py-1.5 text-xs text-popover-foreground hover:bg-accent focus:bg-accent checked:bg-accent";

#[derive(Clone, Copy)]
enum Tool {
    Snippets,
    History,
    Recordings,
    Settings,
    Reader,
}

impl Tool {
    const ALL: [Self; 5] = [
        Self::Snippets,
        Self::History,
        Self::Recordings,
        Self::Settings,
        Self::Reader,
    ];

    fn label(self) -> String {
        match self {
            Self::Snippets => t!("terminal_ui.snippets"),
            Self::History => t!("terminal_ui.history"),
            Self::Recordings => t!("terminal_ui.recordings"),
            Self::Settings => t!("terminal_ui.settings"),
            Self::Reader => t!("terminal_ui.reader"),
        }
    }

    fn drawer(self) -> Drawer {
        match self {
            Self::Snippets => Drawer::Snippets,
            Self::History => Drawer::History,
            Self::Recordings => Drawer::Recordings,
            Self::Settings => Drawer::Settings,
            Self::Reader => Drawer::Reader,
        }
    }

    fn active(self, drawer: Signal<Option<Drawer>>) -> impl Fn() -> bool + Copy + 'static {
        let target = self.drawer();
        move || drawer.get() == Some(target)
    }

    fn press(self, drawer: Signal<Option<Drawer>>) -> impl Fn() + Copy + 'static {
        let target = self.drawer();
        move || drawer.update(|open| *open = (*open != Some(target)).then_some(target))
    }
}

fn capacity(state: State) -> impl IntoElement {
    #[derive(Deserialize)]
    struct Sessions {
        items: Vec<serde::de::IgnoredAny>,
        max: usize,
    }
    let usage = signal(Option::<(usize, usize)>::None);
    // 也计入其他浏览器占用的会话，不尝试重复附着它们的 WebSocket。
    let live = computed(move || {
        state.revision.get();
        state
            .tabs
            .borrow()
            .iter()
            .flat_map(|t| t.panes.values())
            .filter(|p| {
                p.status
                    .with(|s| matches!(s, Status::Connecting | Status::Ready))
            })
            .map(|p| p.id)
            .collect::<Vec<_>>()
    });
    effect(move || {
        live.get();
        spawn(async move {
            if let Ok(sessions) = api::<Sessions>("GET", "sessions", None).await {
                usage.set(Some((sessions.items.len(), sessions.max)));
            }
        });
    });
    when(
        move || usage.with(Option::is_some),
        move || {
            view()
                .role(move || {
                    if usage.with(|u| u.is_some_and(|(used, max)| max > 0 && used >= max)) {
                        AccessibilityRole::Alert
                    } else {
                        AccessibilityRole::Status
                    }
                })
                .child(status_badge(
                    move || {
                        usage.with(|u| {
                            u.map(|(used, max)| t!("terminal_ui.sessions", used = used, max = max))
                                .unwrap_or_default()
                        })
                    },
                    move || {
                        usage.with(|u| {
                            u.map(|(used, max)| {
                                if used == 0 {
                                    Tone::Muted
                                } else if max > 0 && used >= max {
                                    Tone::Warning
                                } else {
                                    Tone::Success
                                }
                            })
                            .unwrap_or(Tone::Muted)
                        })
                    },
                ))
        },
    )
}

fn stats(state: State, compact: Signal<bool>) -> impl IntoElement {
    let summary_state = state.clone();
    let summary = computed(move || {
        summary_state.revision.get();
        let mut ready = 0usize;
        let mut connecting = 0usize;
        let mut abnormal = 0usize;
        for tab in summary_state.tabs.borrow().iter() {
            for pane in tab.panes.values() {
                match pane.status.get() {
                    Status::Ready => ready += 1,
                    Status::Connecting => connecting += 1,
                    #[cfg(target_arch = "wasm32")]
                    Status::Exited(code) => {
                        if code != 0 {
                            abnormal += 1;
                        }
                    }
                    Status::Error(_) => abnormal += 1,
                }
            }
        }
        (ready, connecting, abnormal)
    });
    let pending = state.pending;
    row()
        .w_full()
        .min_w(px(0.0))
        .flex_wrap()
        .child(heading(t!("terminal_ui.title")))
        .child(when(
            move || !compact.get(),
            || hint(t!("terminal_ui.subtitle")),
        ))
        .child(capacity(state))
        .child(
            view()
                .role(move || {
                    if summary.get().2 > 0 {
                        AccessibilityRole::Alert
                    } else {
                        AccessibilityRole::Status
                    }
                })
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(status_badge(
                    move || format!("{} {}", t!("system2_ready"), summary.get().0),
                    move || {
                        if summary.get().0 > 0 {
                            Tone::Success
                        } else {
                            Tone::Muted
                        }
                    },
                ))
                .child(status_badge(
                    move || format!("{} {}", t!("system2_connecting"), summary.get().1),
                    move || {
                        if summary.get().1 > 0 {
                            Tone::Warning
                        } else {
                            Tone::Muted
                        }
                    },
                ))
                .child(status_badge(
                    move || format!("{} {}", t!("system2_abnormal"), summary.get().2),
                    move || {
                        if summary.get().2 > 0 {
                            Tone::Danger
                        } else {
                            Tone::Muted
                        }
                    },
                ))
                .child(when(
                    move || pending.get() > 0,
                    || status_badge(t!("terminal_ui.creating"), || Tone::Warning),
                )),
        )
}

// 宽区直接按钮与窄区菜单共用同一份动作映射，两个分支只挂载其一。
fn direct_tools(drawer: Signal<Option<Drawer>>) -> impl IntoElement {
    let mut bar = view().flex_row().items_center().gap(px(6.0));
    for tool in Tool::ALL {
        bar = bar.child(filter_chip(
            tool.label(),
            tool.active(drawer),
            tool.press(drawer),
        ));
    }
    bar
}

fn tool_menu(drawer: Signal<Option<Drawer>>) -> impl IntoElement {
    let mut m = menu()
        .presentation(nsh_base::MenuPresentation::Popover)
        .popup_class(MENU_POPUP_CLASS)
        .backdrop_class("bg-foreground/30")
        .margin(px(8.0))
        .trigger(action(t!("terminal_ui.more_tools"), || {}));
    for tool in Tool::ALL {
        let label = tool.label();
        let active = tool.active(drawer);
        m = m.child(
            menu_item()
                .app_class(MENU_ITEM_CLASS)
                .checked(active)
                .on_select(tool.press(drawer))
                .child(
                    text(label)
                        .text_size(px(12.0))
                        .text_color(move || theme().popover_foreground),
                ),
        );
    }
    m
}

fn operations(state: State, compact: Signal<bool>) -> impl IntoElement {
    let TerminalState {
        broadcast,
        drawer,
        find,
        pending,
        ..
    } = *state;
    let new_tab = state.clone();
    let count = state.clone();
    toolbar()
        .axis(Axis::Horizontal)
        .accessibility_label(SharedString::from(t!("terminal_ui.tools_label")))
        .h_full()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .child(
            toolbar_group()
                .h_full()
                .items_center()
                .gap(px(6.0))
                .child(button_primary_state(
                    move || {
                        if pending.get() > 0 {
                            t!("terminal_ui.creating")
                        } else {
                            t!("terminal_ui.new_tab")
                        }
                    },
                    move || pending.get() > 0,
                    move || new_tab.new_tab(),
                ))
                .child(
                    button()
                        .h(px(30.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(move || {
                            if broadcast.get() {
                                tone_fg(Tone::Warning)
                            } else {
                                theme().border
                            }
                        })
                        .bg(move || {
                            if broadcast.get() {
                                tone_fg(Tone::Warning).opacity(0.16)
                            } else {
                                theme().background
                            }
                        })
                        .on_press(move || broadcast.update(|on| *on = !*on))
                        .child(
                            text(move || {
                                if !broadcast.get() {
                                    return t!("terminal_ui.broadcast");
                                }
                                count.revision.get();
                                let id = count.active.get();
                                let n = count.tabs.borrow().iter().find(|t| t.id == id).map_or(
                                    0,
                                    |t| {
                                        t.panes
                                            .values()
                                            .filter(|p| p.status.get() == Status::Ready)
                                            .count()
                                    },
                                );
                                t!("terminal_ui.broadcast_count", count = n)
                            })
                            .text_size(px(13.0))
                            .text_color(move || {
                                if broadcast.get() {
                                    tone_fg(Tone::Warning)
                                } else {
                                    theme().foreground
                                }
                            }),
                        ),
                )
                .child(filter_chip(
                    t!("terminal_ui.find"),
                    move || find.get(),
                    move || find.update(|v| *v = !*v),
                ))
                .child(when(move || compact.get(), move || tool_menu(drawer)))
                .child(when(move || !compact.get(), move || direct_tools(drawer))),
        )
}

fn header(state: State, compact: Signal<bool>) -> View {
    let info = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_none()
        .flex_col()
        .gap(px(6.0))
        .on_layout(move |b: &Bounds<Points>| {
            let next = b.size.width.0 < COMPACT_WIDTH;
            if compact.get_untracked() != next {
                compact.set(next);
            }
        })
        .child(stats(info, compact))
        .child(
            scroll()
                .horizontal()
                .w_full()
                .min_w(px(0.0))
                .h(px(32.0))
                .child(operations(state, compact)),
        )
}

pub(super) fn short_path(path: &str) -> String {
    if path.chars().count() <= 22 {
        return path.to_owned();
    }
    let start = path.char_indices().rev().nth(19).map_or(0, |(i, _)| i);
    format!("…{}", &path[start..])
}

/// 标签内容与提示气泡共用的唯一标题派生：稳定会话 ID + 当前聚焦窗格的路径/容器。
fn tab_title(state: &State, id: Id) -> String {
    let path = state
        .tabs
        .borrow()
        .iter()
        .find(|t| t.id == id)
        .map(|t| {
            let p = &t.panes[&t.focus];
            if let Some(c) = &p.container {
                format!("exec:{}", short_container_label(c))
            } else {
                short_path(&p.cwd)
            }
        })
        .unwrap_or_default();
    t!("terminal_ui.tab", id = id, path = path)
}

fn session_tabs(state: State) -> impl IntoElement {
    let active = state.active;
    let pending = state.pending;
    let items_state = state.clone();
    when(
        move || {
            items_state.revision.get();
            !items_state.tabs.borrow().is_empty()
        },
        move || {
            let list_state = state.clone();
            let tab_state = state.clone();
            scroll()
                .horizontal()
                .h(px(34.0))
                .w_full()
                .min_w(px(0.0))
                .child(
                    tabs()
                        .orientation(Axis::Horizontal)
                        .accessibility_label(t!("terminal_ui.session_tabs_label"))
                        .h_full()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(each(
                            move || {
                                list_state.revision.get();
                                list_state.focused.get();
                                list_state
                                    .tabs
                                    .borrow()
                                    .iter()
                                    .map(|t| (t.id, tab_title(&list_state, t.id)))
                                    .collect::<Vec<_>>()
                            },
                            |item: &(Id, String)| item.0,
                            move |item, _| {
                                let (id, _) = item.get_untracked();
                                let label = item;
                                let select = tab_state.clone();
                                let close = tab_state.clone();
                                let close_label = SharedString::from(t!(
                                    "system5_terminal_close_tab_label",
                                    id = id
                                ));
                                view()
                                    .flex_row()
                                    .items_center()
                                    .flex_none()
                                    .rounded(px(7.0))
                                    .bg(move || {
                                        if active.get() == id {
                                            theme().primary.opacity(0.12)
                                        } else {
                                            theme().muted
                                        }
                                    })
                                    .child(
                                        tab()
                                            .selected(move || active.get() == id)
                                            .accessibility_label(move || {
                                                Some(SharedString::from(label.get().1.clone()))
                                            })
                                            .tooltip(text_tooltip(move || {
                                                SharedString::from(label.get().1.clone())
                                            }))
                                            .on_press(move |_: &()| select.select(id))
                                            .px(px(10.0))
                                            .h(px(30.0))
                                            .justify_center()
                                            .child(
                                                text(move || label.get().1.clone())
                                                    .text_size(px(13.0))
                                                    .text_color(move || {
                                                        if active.get() == id {
                                                            theme().primary
                                                        } else {
                                                            theme().foreground
                                                        }
                                                    }),
                                            ),
                                    )
                                    .child(
                                        button()
                                            .px(px(8.0))
                                            .h(px(30.0))
                                            .justify_center()
                                            .hover(|s| {
                                                s.bg(move || theme().destructive.opacity(0.14))
                                            })
                                            .accessibility_label(close_label.clone())
                                            .tooltip(text_tooltip(close_label))
                                            .disabled(move || pending.get() > 0)
                                            .disabled_style(|s| s.opacity(0.5))
                                            .on_press(move || {
                                                close.request_close(id, None);
                                            })
                                            .child(text("×").text_size(px(16.0))),
                                    )
                            },
                        )),
                )
        },
    )
}

fn notices(notice: Signal<Option<(Tone, String)>>) -> impl IntoElement {
    crate::command_ui::bridge_tone_message(notice);
    when(
        move || notice.with(Option::is_some),
        move || {
            row()
                .w_full()
                .min_w(px(0.0))
                .role(move || {
                    if notice.with(|n| n.as_ref().is_some_and(|n| n.0 == Tone::Danger)) {
                        AccessibilityRole::Alert
                    } else {
                        AccessibilityRole::Status
                    }
                })
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .child(inline_alert(
                            move || {
                                notice.with(|n| n.as_ref().map(|n| n.1.clone()).unwrap_or_default())
                            },
                            move || notice.with(|n| n.as_ref().map_or(Tone::Muted, |n| n.0)),
                        )),
                )
                .child(action(t!("terminal_ui.close"), move || notice.set(None)))
        },
    )
}

pub(super) fn shortcut(key: &'static str, f: impl Fn() + 'static) {
    on_key_with(
        key,
        KeyOptions {
            when: nsh_core::keymap::When::Always,
            over_focused: nsh_core::keymap::OverFocused::Always,
            ..Default::default()
        },
        move |_| f(),
    );
}

pub(crate) fn terminal_page(
    state: State,
    open_files: impl Fn(String) + 'static,
) -> impl IntoElement {
    if let Some(container) = take_pending_container() {
        state.open_container(container);
    }
    let TerminalState {
        drawer,
        find,
        confirm,
        notice,
        keyboard_enabled,
        pending,
        ..
    } = *state;
    let open_files: OpenFiles = Rc::new(open_files);
    let workspace = state.clone();
    let search = state.clone();
    let compact = signal(false);
    effect(move || {
        if keyboard_enabled.get() && confirm.with(Option::is_none) {
            shortcut("ctrl+shift+r", move || drawer.set(Some(Drawer::History)));
            shortcut("ctrl+f", move || find.set(true));
            if find.get() {
                shortcut("escape", move || find.set(false));
            }
        }
    });
    view()
        .flex_1()
        .w_full()
        .overflow_hidden()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .child(header(state.clone(), compact))
        .child(notices(notice))
        .child(session_tabs(state.clone()))
        .child(
            view()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .relative()
                .overflow_hidden()
                .flex_row()
                .gap(px(8.0))
                .child(dynamic(move || {
                    workspace.revision.get();
                    let id = workspace.active.get();
                    let tabs = workspace.tabs.borrow();
                    if let Some(tab) = tabs.iter().find(|t| t.id == id) {
                        panes::workspace(workspace.clone(), tab, open_files.clone())
                    } else if pending.get() > 0 {
                        loading_state(t!("terminal_ui.creating")).flex_1()
                    } else {
                        let add = workspace.clone();
                        empty_state(
                            t!("terminal_ui.empty"),
                            Some(t!("terminal_ui.empty_hint")),
                            Some(
                                button_primary_state(
                                    t!("terminal_ui.new_tab"),
                                    move || pending.get() > 0,
                                    move || add.new_tab(),
                                )
                                .into_element(),
                            ),
                        )
                        .flex_1()
                    }
                }))
                .child(when(find, move || commands::find(search.clone()))),
        )
        .child(commands::drawer_sheet(state.clone()))
        .child(input::dialogs(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_pane(id: Id, cwd: &str, container: Option<&str>) -> Rc<Pane> {
        Pane::new(
            id,
            Session {
                session_id: format!("session-{id}"),
                shell: "sh".into(),
                cwd: cwd.into(),
                cols: 80,
                rows: 24,
                recording: false,
                container: container.map(str::to_owned),
            },
            None,
            SCROLLBACK,
        )
    }

    fn push_tab(state: &State, id: Id, pane: Rc<Pane>) {
        state.tabs.borrow_mut().push(Tab {
            id,
            focus: id,
            zoom: None,
            layout: SplitNode::Leaf(id),
            panes: BTreeMap::from([(id, pane)]),
        });
        state.changed();
    }

    #[test]
    fn controlled_tab_labels_and_toolbar_mount_with_stable_ids() {
        crate::with_page_owner(|| {
            let state = TerminalState::new();
            let first = session_pane(1, "/srv/zaook", None);
            let second = session_pane(2, "/", Some("abcdef1234567890"));
            push_tab(&state, 1, first.clone());
            push_tab(&state, 2, second.clone());

            assert_eq!(
                tab_title(&state, 1),
                t!("terminal_ui.tab", id = 1, path = "/srv/zaook")
            );
            assert_eq!(
                tab_title(&state, 2),
                t!("terminal_ui.tab", id = 2, path = "exec:abcdef123456")
            );

            state.select(2);
            assert_eq!(state.active.get_untracked(), 2);
            assert_eq!(state.focused.get_untracked(), 2);
            assert_eq!(state.confirm.get_untracked(), None);

            let compact = signal(false);
            let _ = header(state.clone(), compact);
            let _ = session_tabs(state.clone());
            compact.set(true);
            let _ = header(state.clone(), compact);

            let drawer = signal(None);
            let press = Tool::History.press(drawer);
            assert!(!Tool::History.active(drawer)());
            press();
            assert_eq!(drawer.get_untracked(), Some(Drawer::History));
            assert!(Tool::History.active(drawer)());
            press();
            assert_eq!(drawer.get_untracked(), None);

            first.owner.dispose();
            second.owner.dispose();
        });
    }

    #[test]
    fn close_request_mounts_confirmation_and_honors_busy_state() {
        crate::with_page_owner(|| {
            let state = TerminalState::new();
            let pane = session_pane(1, "/", None);
            push_tab(&state, 1, pane.clone());
            state.set_keyboard_enabled(true);

            state.request_close(1, None);
            assert!(matches!(
                state.confirm.get_untracked().as_deref(),
                Some(Confirm::Close { tab: 1, pane: None })
            ));
            let _ = input::dialogs(state.clone());

            state.confirm.set(None);
            state.pending.set(1);
            state.request_close(1, None);
            assert!(state.confirm.get_untracked().is_none());

            state.pending.set(0);
            state.confirm_busy.set(true);
            state.request_close(1, None);
            assert!(state.confirm.get_untracked().is_none());

            state.confirm_busy.set(false);
            state.request_close(1, None);
            assert!(matches!(
                state.confirm.get_untracked().as_deref(),
                Some(Confirm::Close { tab: 1, pane: None })
            ));
            pane.owner.dispose();
        });
    }
}
