use super::*;
use crate::ui_layout::{empty_state, loading_state, text_tooltip};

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
            status_badge(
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
            )
        },
    )
}

fn toolbar(state: State) -> View {
    let TerminalState {
        broadcast,
        drawer,
        find,
        pending,
        ..
    } = *state;
    let stats_state = state.clone();
    let stats = computed(move || {
        stats_state.revision.get();
        let mut ready = 0usize;
        let mut connecting = 0usize;
        let mut abnormal = 0usize;
        for tab in stats_state.tabs.borrow().iter() {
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
    let count = state.clone();
    let new_tab = state.clone();
    let tools = |label, item| {
        filter_chip(
            label,
            move || drawer.get() == Some(item),
            move || {
                drawer.update(|open| *open = (*open != Some(item)).then_some(item));
            },
        )
    };
    row()
        .w_full()
        .min_w(px(0.0))
        .flex_wrap()
        .child(heading(t!("terminal_ui.title")))
        .child(hint(t!("terminal_ui.subtitle")))
        .child(capacity(state))
        .child(status_badge(
            move || format!("{} {}", t!("system2_ready"), stats.get().0),
            move || {
                if stats.get().0 > 0 {
                    Tone::Success
                } else {
                    Tone::Muted
                }
            },
        ))
        .child(status_badge(
            move || format!("{} {}", t!("system2_connecting"), stats.get().1),
            move || {
                if stats.get().1 > 0 {
                    Tone::Warning
                } else {
                    Tone::Muted
                }
            },
        ))
        .child(status_badge(
            move || format!("{} {}", t!("system2_abnormal"), stats.get().2),
            move || {
                if stats.get().2 > 0 {
                    Tone::Danger
                } else {
                    Tone::Muted
                }
            },
        ))
        .child(when(
            move || pending.get() > 0,
            || status_badge(t!("terminal_ui.creating"), || Tone::Warning),
        ))
        .child(view().flex_1())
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
                        let n = count
                            .tabs
                            .borrow()
                            .iter()
                            .find(|t| t.id == id)
                            .map_or(0, |t| {
                                t.panes
                                    .values()
                                    .filter(|p| p.status.get() == Status::Ready)
                                    .count()
                            });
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
        .child(tools(t!("terminal_ui.snippets"), Drawer::Snippets))
        .child(tools(t!("terminal_ui.history"), Drawer::History))
        .child(tools(t!("terminal_ui.recordings"), Drawer::Recordings))
        .child(tools(t!("terminal_ui.settings"), Drawer::Settings))
        .child(tools(t!("terminal_ui.reader"), Drawer::Reader))
        .child(filter_chip(
            t!("terminal_ui.find"),
            move || find.get(),
            move || find.update(|v| *v = !*v),
        ))
}

pub(super) fn short_path(path: &str) -> String {
    if path.chars().count() <= 22 {
        return path.to_owned();
    }
    let start = path.char_indices().rev().nth(19).map_or(0, |(i, _)| i);
    format!("…{}", &path[start..])
}

fn tabs(state: State) -> AnyElement {
    let active = state.active;
    let pending = state.pending;
    dynamic(move || {
        state.revision.get();
        if state.tabs.borrow().is_empty() {
            return None;
        }
        let mut strip = row();
        for tab in state.tabs.borrow().iter() {
            let id = tab.id;
            let label = state.clone();
            let tip_state = state.clone();
            let select = state.clone();
            let close = state.clone();
            let close_label = t!("system5_terminal_close_tab_label", id = id);
            strip = strip.child(
                row()
                    .gap(px(0.0))
                    .rounded(px(7.0))
                    .bg(move || {
                        if active.get() == id {
                            theme().primary.opacity(0.12)
                        } else {
                            theme().muted
                        }
                    })
                    .child(
                        button()
                            .px(px(10.0))
                            .h(px(30.0))
                            .justify_center()
                            .on_press(move || select.select(id))
                            .child(
                                text(move || {
                                    label.focused.get();
                                    let tab_info = label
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
                                    t!("terminal_ui.tab", id = id, path = tab_info)
                                })
                                .text_size(px(13.0))
                                .text_color(move || {
                                    if active.get() == id {
                                        theme().primary
                                    } else {
                                        theme().foreground
                                    }
                                })
                                .tooltip(text_tooltip(
                                    move || {
                                        tip_state.focused.get();
                                        let tab_info = tip_state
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
                                        SharedString::from(t!(
                                            "terminal_ui.tab",
                                            id = id,
                                            path = tab_info
                                        ))
                                    },
                                )),
                            ),
                    )
                    .child(
                        button()
                            .px(px(8.0))
                            .h(px(30.0))
                            .justify_center()
                            .hover(|s| s.bg(move || theme().destructive.opacity(0.14)))
                            .accessibility_label(close_label.clone())
                            .tooltip(text_tooltip(close_label))
                            .disabled(move || pending.get() > 0)
                            .disabled_style(|s| s.opacity(0.5))
                            .on_press(move || {
                                close.request_close(id, None);
                            })
                            .child(text("×").text_size(px(16.0))),
                    ),
            );
        }
        Some(
            scroll()
                .horizontal()
                .h(px(34.0))
                .w_full()
                .min_w(px(0.0))
                .child(strip),
        )
    })
}

fn notices(notice: Signal<Option<(Tone, String)>>) -> impl IntoElement {
    when(
        move || notice.with(Option::is_some),
        move || {
            row()
                .w_full()
                .min_w(px(0.0))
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
    let panels = state.clone();
    let search = state.clone();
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
        .child(toolbar(state.clone()))
        .child(notices(notice))
        .child(tabs(state.clone()))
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
                .child(dynamic(move || {
                    drawer
                        .get()
                        .map(|panel| commands::drawer(panels.clone(), panel))
                }))
                .child(when(find, move || commands::find(search.clone()))),
        )
        .child(input::dialogs(state))
}
