use super::text::{
    LinkItem, LinkKind, MAX_CUSTOM_KEYWORDS, READER_LINK_LIMIT, READER_MATCH_LIMIT, extract_links,
    filter_history, keyword_counts, lines_with_keyword, parse_keyword_rules, push_find_history,
};
use super::*;
use nsh_base::{SheetEvent, sheet};

fn drawer_title(panel: Drawer) -> SharedString {
    match panel {
        Drawer::History => SharedString::from(t!("terminal_ui.history")),
        Drawer::Snippets => SharedString::from(t!("terminal_ui.snippets")),
        Drawer::Recordings => SharedString::from(t!("terminal_ui.recordings")),
        Drawer::Settings => SharedString::from(t!("terminal_ui.settings")),
        Drawer::Reader => SharedString::from(t!("terminal_ui.reader")),
    }
}

fn drawer_content(state: State, panel: Drawer) -> View {
    let drawer = state.drawer;
    let title = drawer_title(panel);
    let body = match panel {
        Drawer::History => history(state),
        Drawer::Snippets => snippets(state),
        Drawer::Recordings => replay::recordings(state),
        Drawer::Settings => settings(state),
        Drawer::Reader => reader(state),
    };
    view()
        .w_full()
        .h_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .px(px(10.0))
        .py(px(10.0))
        .overflow_hidden()
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .justify_between()
                .child(heading(title))
                .child(action(t!("terminal_ui.close"), move || drawer.set(None))),
        )
        .child(body)
}

pub(super) fn drawer_sheet(state: State) -> impl IntoElement {
    let drawer = state.drawer;
    let shown = stored(drawer.get_untracked());
    let close = state.clone();
    let content = state.clone();
    sheet()
        .open(move || Some(drawer.get().is_some()))
        .side(Placement::Right)
        .accessibility_label(move || drawer.get().or_else(|| shown.get()).map(drawer_title))
        .popup_style(move |s| {
            s.w(move || {
                px(if window().width.0 < 980.0 {
                    240.0_f32.min((window().width.0 - 48.0).max(180.0))
                } else {
                    296.0
                })
            })
            .bg(move || theme().card)
            .border_l_1()
            .border_color(move || theme().border)
            .flex_col()
            .overflow_hidden()
        })
        .backdrop_style(move |s| s.bg(move || theme().foreground.opacity(0.40)))
        .on_open_change(move |event: &SheetEvent| {
            if let SheetEvent::OpenChange(open, _) = event
                && !*open
            {
                close.drawer.set(None);
            }
        })
        .child(dynamic(move || {
            let panel = drawer.get().or_else(|| shown.get());
            if let Some(panel) = panel {
                shown.replace(Some(panel));
            }
            panel.map(|panel| drawer_content(content.clone(), panel))
        }))
}

fn settings(state: State) -> View {
    let prefs = state.prefs;
    let blink_state = state.clone();
    let clear_state = state.clone();
    let reset_state = state.clone();

    let mut size_row = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0));
    for size in [12.0_f32, 13.0, 14.0, 16.0, 18.0, 20.0] {
        let size_state = state.clone();
        size_row = size_row.child(filter_chip(
            format!("{size:.0} px"),
            move || (prefs.get().font_size - size).abs() < 0.01,
            move || size_state.set_font_size(size),
        ));
    }

    let mut scroll_row = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0));
    for lines in [2_000_u32, 5_000, 10_000, 20_000] {
        let scroll_state = state.clone();
        scroll_row = scroll_row.child(filter_chip(
            format!("{lines}"),
            move || prefs.get().scrollback == lines,
            move || scroll_state.set_scrollback(lines),
        ));
    }

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(heading(t!("terminal_ui.settings_font")))
        .child(size_row)
        .child(hint(t!("terminal_ui.settings_font_hint")))
        .child(heading(t!("terminal_ui.settings_scrollback")))
        .child(scroll_row)
        .child(hint(t!("terminal_ui.settings_scrollback_hint")))
        .child(heading(t!("terminal_ui.settings_cursor")))
        .child(filter_chip(
            t!("terminal_ui.settings_cursor_blink").to_string(),
            move || prefs.get().cursor_blink,
            move || blink_state.toggle_cursor_blink(),
        ))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .justify_end()
                .gap(px(6.0))
                .child(action(t!("terminal_ui.clear_screen"), move || {
                    clear_state.clear_focused()
                }))
                .child(action(t!("terminal_ui.settings_reset"), move || {
                    reset_state.reset_prefs()
                })),
        )
}

#[derive(Clone, PartialEq, Default)]
struct Insight {
    counts: Vec<(String, usize)>,
    matches: Vec<(usize, String)>,
    links: Vec<LinkItem>,
}

fn link_label(kind: LinkKind) -> String {
    match kind {
        LinkKind::Url => t!("terminal_ui.link_url").to_string(),
        LinkKind::Address => t!("terminal_ui.link_address").to_string(),
        LinkKind::Archive => t!("terminal_ui.link_archive").to_string(),
    }
}

fn reader(state: State) -> View {
    let custom = signal(browser::keywords());
    let active = signal(String::new());
    let input = signal(String::new());
    let insight = signal(Insight::default());
    let refresh = signal(0u64);
    let focused = state.focused;
    let revision = state.revision;
    let reader_state = state.clone();
    effect(move || {
        focused.get();
        revision.get();
        refresh.get();
        let custom_now = custom.get();
        let active_now = active.get();
        let text = reader_state
            .current()
            .map(|pane| pane.full_text())
            .unwrap_or_default();
        let counts = keyword_counts(&text, &custom_now);
        let matches = if active_now.is_empty() {
            Vec::new()
        } else {
            lines_with_keyword(&text, &active_now, READER_MATCH_LIMIT)
        };
        let links = extract_links(&text, READER_LINK_LIMIT);
        insight.set(Insight {
            counts,
            matches,
            links,
        });
    });

    let add_state = state.clone();
    let add_input = input;
    let add_custom = custom;
    let notice = state.notice;

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_1()
        .flex_col()
        .gap(px(6.0))
        .child(hint(t!("terminal_ui.reader_hint")))
        .child(
            row()
                .w_full()
                .justify_end()
                .child(action(t!("terminal_ui.reader_refresh"), move || {
                    refresh.update(|value| *value += 1)
                })),
        )
        .child(heading(t!("terminal_ui.reader_keywords")))
        .child(view().w_full().child(when(
            move || insight.get().counts.is_empty(),
            || hint(t!("terminal_ui.reader_keywords_empty")),
        )))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .child(each(
                    move || insight.get().counts,
                    |item: &(String, usize)| item.0.clone(),
                    move |item, _| {
                        let (word, count) = item.get_untracked();
                        let pick = word.clone();
                        action(format!("{word} ({count})"), move || {
                            active.update(|current| {
                                if *current == pick {
                                    current.clear();
                                } else {
                                    *current = pick.clone();
                                }
                            });
                        })
                    },
                )),
        )
        .child(when(
            move || !active.get().is_empty(),
            move || {
                hint(move || {
                    SharedString::from(
                        t!("terminal_ui.reader_active", word = active.get()).to_string(),
                    )
                })
            },
        ))
        .child(heading(t!("terminal_ui.reader_rules")))
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .gap(px(4.0))
                .child(
                    view().flex_1().min_w(px(0.0)).child(
                        text_field(
                            t!("terminal_ui.reader_rules_placeholder"),
                            input,
                            move |value| input.set(value),
                        )
                        .h(px(30.0)),
                    ),
                )
                .child(action(t!("terminal_ui.reader_rules_add"), move || {
                    let parsed = parse_keyword_rules(&add_input.get_untracked());
                    if parsed.is_empty() {
                        add_state.error(t!("terminal_ui.reader_rules_invalid").to_string());
                        return;
                    }
                    let mut merged = add_custom.get_untracked();
                    let mut added = 0usize;
                    for word in parsed {
                        if !merged.contains(&word) && merged.len() < MAX_CUSTOM_KEYWORDS {
                            merged.push(word);
                            added += 1;
                        }
                    }
                    if added == 0 {
                        add_state.error(t!("terminal_ui.reader_rules_invalid").to_string());
                        return;
                    }
                    if !browser::store_keywords(&merged) {
                        add_state.error(t!("terminal_ui.storage_failed").to_string());
                    }
                    add_custom.set(merged);
                    add_input.set(String::new());
                    add_state.notice.set(Some((
                        Tone::Success,
                        t!("terminal_ui.reader_rules_added", count = added).to_string(),
                    )));
                })),
        )
        .child(when(
            move || custom.get().is_empty(),
            || hint(t!("terminal_ui.reader_custom_empty")),
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .child(each(
                    move || custom.get(),
                    |item: &String| item.clone(),
                    move |item, _| {
                        let word = item.get_untracked();
                        let label = word.clone();
                        action(format!("{word} ×"), move || {
                            let mut list = custom.get_untracked();
                            list.retain(|entry| entry != &label);
                            let _ = browser::store_keywords(&list);
                            custom.set(list);
                        })
                    },
                )),
        )
        .child(heading(t!("terminal_ui.reader_matches")))
        .child(when(
            move || insight.get().matches.is_empty(),
            || hint(t!("terminal_ui.reader_matches_empty")),
        ))
        .child(scroll().w_full().min_w(px(0.0)).max_h(px(140.0)).child(
            view().w_full().flex_col().gap(px(2.0)).child(each(
                move || insight.get().matches,
                |item: &(usize, String)| item.clone(),
                move |item, _| {
                    let (line, body) = item.get_untracked();
                    let label = format!("L{line} · {body}");
                    text(label.clone())
                        .w_full()
                        .max_w_full()
                        .truncate()
                        .text_size(px(11.0))
                        .line_height(px(16.0))
                        .text_color(move || theme().muted_foreground)
                        .tooltip(text_tooltip(label))
                },
            )),
        ))
        .child(heading(t!("terminal_ui.reader_links")))
        .child(when(
            move || insight.get().links.is_empty(),
            || hint(t!("terminal_ui.reader_links_empty")),
        ))
        .child(scroll().w_full().min_w(px(0.0)).max_h(px(200.0)).child(
            view().w_full().flex_col().gap(px(4.0)).child(each(
                move || insight.get().links,
                |item: &LinkItem| item.text.clone(),
                move |item, _| {
                    let link = item.get_untracked();
                    let label = link_label(link.kind);
                    let copy_value = link.text.clone();
                    row()
                        .w_full()
                        .min_w(px(0.0))
                        .gap(px(4.0))
                        .child(status_badge(label, || Tone::Info))
                        .child(
                            text(link.text.clone())
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .tooltip(crate::ui_layout::text_tooltip(link.text.clone()))
                                .text_size(px(11.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(crate::files_ui::copy_button(
                            t!("terminal_ui.copy"),
                            move || copy_value.clone(),
                            move |tone, msg| notice.set(Some((tone, msg))),
                        ))
                },
            )),
        ))
}

fn command_row(state: State, line: String) -> View {
    let command: Rc<str> = line.into();
    let label = command.to_string();
    let fill = command.clone();
    let insert = state.clone();
    row()
        .w_full()
        .min_w(px(0.0))
        .gap(px(4.0))
        .h(px(32.0))
        .child(
            text(label.clone())
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .tooltip(text_tooltip(label)),
        )
        .child(action(t!("terminal_ui.fill"), move || {
            insert.command(&fill, false)
        }))
        .child(action(t!("terminal_ui.run"), move || {
            state.command(&command, true)
        }))
}

fn recent(state: State, lines: Signal<Vec<String>>, filter: Signal<String>) -> View {
    let items = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .flex_1()
        .child(when(
            move || {
                let query = filter.get();
                let empty = lines.with(Vec::is_empty);
                if empty {
                    true
                } else {
                    !query.trim().is_empty() && filter_history(&lines.get(), &query).is_empty()
                }
            },
            move || {
                let empty = lines.with(Vec::is_empty);
                crate::ui_layout::empty_state(
                    if empty {
                        t!("terminal_ui.no_history")
                    } else {
                        t!("terminal_ui.no_matches")
                    },
                    Some(if empty {
                        t!("system3_terminal_history_empty").to_string()
                    } else {
                        t!("system3_terminal_history_no_match").to_string()
                    }),
                    None,
                )
            },
        ))
        .child(
            scroll()
                .w_full()
                .min_w(px(0.0))
                .flex_1()
                .child(view().flex_col().child(each(
                    move || {
                        let query = filter.get();
                        let filtered = filter_history(&lines.get(), &query);
                        lines.with(|v| {
                            v.iter()
                                .enumerate()
                                .rev()
                                .filter(|(_, line)| filtered.contains(line))
                                .map(|(i, line)| (i, line.clone()))
                                .collect::<Vec<_>>()
                        })
                    },
                    |item: &(usize, String)| item.clone(),
                    move |item, _| command_row(items.clone(), item.get_untracked().1),
                ))),
        )
}

fn history(state: State) -> View {
    let active = state.clone();
    let clear = state.clone();
    let filter = signal(String::new());
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_1()
        .flex_col()
        .gap(px(6.0))
        .child(hint(t!("terminal_ui.history_hint")))
        .child(
            text_field(
                t!("terminal_ui.history_filter_placeholder"),
                filter,
                move |value| filter.set(value),
            )
            .h(px(30.0)),
        )
        .child(heading(t!("terminal_ui.this_pane")))
        .child(dynamic(move || {
            active.revision.get();
            active
                .current()
                .map(|pane| recent(active.clone(), pane.history, filter))
        }))
        .child(heading(t!("terminal_ui.global")))
        .child(recent(state.clone(), state.history, filter))
        .child(action(t!("terminal_ui.clear_history"), move || {
            if let Some(pane) = clear.current() {
                pane.history.set(Vec::new());
            }
        }))
}

#[derive(Clone, PartialEq, serde::Serialize, Deserialize)]
pub(super) struct Snippet {
    category: String,
    name: String,
    command: String,
}

fn snippets(state: State) -> View {
    let custom = signal(browser::snippets());
    let (category, name, command) = (
        signal(String::new()),
        signal(String::new()),
        signal(String::new()),
    );
    let field =
        |label, value: Signal<String>| text_field(label, value, move |s| value.set(s)).h(px(31.0));
    let save = state.clone();
    let form = view()
        .flex_col()
        .gap(px(5.0))
        .child(heading(t!("terminal_ui.custom")))
        .child(field(t!("terminal_ui.category"), category))
        .child(field(t!("terminal_ui.name"), name))
        .child(
            field(t!("terminal_ui.command"), command)
                .multiline(true)
                .h(px(62.0)),
        )
        .child(
            button_secondary_state(
                t!("terminal_ui.save"),
                move || {
                    [category, name, command]
                        .iter()
                        .any(|s| s.with(|v| v.trim().is_empty()))
                },
                move || {
                    custom.update(|list| {
                        list.push(Snippet {
                            category: category.get_untracked().trim().to_owned(),
                            name: name.get_untracked().trim().to_owned(),
                            command: command.get_untracked(),
                        })
                    });
                    persist(&save, custom);
                    name.set(String::new());
                    command.set(String::new());
                },
            )
            .h(px(28.0)),
        );
    let user = state.clone();
    let groups = dynamic(move || {
        custom.with(|list| {
            let mut groups = BTreeMap::new();
            for (i, item) in list.iter().enumerate() {
                groups
                    .entry(&item.category)
                    .or_insert_with(Vec::new)
                    .push((i, item));
            }
            let mut out = view().flex_col().gap(px(4.0));
            for (label, items) in groups {
                out = out.child(heading(label.clone()));
                for (i, item) in items {
                    let delete = user.clone();
                    out = out
                        .child(
                            row()
                                .w_full()
                                .min_w(px(0.0))
                                .child(
                                    text(item.name.clone())
                                        .min_w(px(0.0))
                                        .flex_1()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .tooltip(text_tooltip(item.name.clone())),
                                )
                                .child(action(t!("terminal_ui.delete"), move || {
                                    custom.update(|list| {
                                        list.remove(i);
                                    });
                                    persist(&delete, custom);
                                })),
                        )
                        .child(command_row(user.clone(), item.command.clone()));
                }
            }
            out
        })
    });
    let mut body = view()
        .w_full()
        .flex_col()
        .gap(px(6.0))
        .child(form)
        .child(groups);
    for (label, commands) in [
        (
            t!("terminal_ui.system"),
            &["uname -a", "uptime", "free -h", "df -h"][..],
        ),
        (t!("terminal_ui.network"), &["ss -tulpn", "ip addr"][..]),
        (
            t!("terminal_ui.services"),
            &[
                "systemctl --failed --no-pager",
                "journalctl -n 50 --no-pager",
            ][..],
        ),
        (
            t!("terminal_ui.files"),
            &["du -sh * | sort -h", "ls -lah"][..],
        ),
        (
            t!("terminal_ui.docker"),
            &["docker ps -a", "docker images"][..],
        ),
    ] {
        body = body.child(heading(label));
        for command in commands {
            body = body.child(command_row(state.clone(), (*command).into()));
        }
    }
    view().flex_1().child(scroll().flex_1().child(body))
}

fn persist(state: &State, custom: Signal<Vec<Snippet>>) {
    if !custom.with_untracked(|items| browser::store(items)) {
        state.error(t!("terminal_ui.storage_failed"));
    }
}

fn matches_in(text: &str, query: &str, sensitive: bool) -> Vec<(usize, String)> {
    if query.is_empty() {
        return Vec::new();
    }
    let needle = if sensitive {
        query.to_owned()
    } else {
        query.to_lowercase()
    };
    text.lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let folded;
            let haystack = if sensitive {
                line
            } else {
                folded = line.to_lowercase();
                &folded
            };
            let offset = haystack.find(&needle)?;
            let start = haystack[..offset].chars().count().saturating_sub(9);
            let mut excerpt = String::new();
            if start > 0 {
                excerpt.push('…');
            }
            excerpt.extend(line.chars().skip(start).take(55));
            Some((idx + 1, excerpt))
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Search {
    keyword: Signal<String>,
    sensitive: Signal<bool>,
    hits: Signal<Vec<(usize, String)>>,
    index: Signal<usize>,
    history: Signal<Vec<String>>,
}

impl Search {
    fn remember(self, history: Signal<Vec<String>>) {
        let keyword = self.keyword.get_untracked();
        let mut list = history.get_untracked();
        push_find_history(&mut list, &keyword);
        let _ = browser::store_find_history(&list);
        history.set(list);
    }

    fn refresh(self, state: &State, step: i32) {
        let query = self.keyword.get_untracked();
        let hits = if query.is_empty() {
            Vec::new()
        } else {
            state
                .current()
                .and_then(|p| p.term.api::<TerminalApi>())
                .map(|api| matches_in(&api.text(), &query, self.sensitive.get_untracked()))
                .unwrap_or_default()
        };
        let n = hits.len().max(1);
        let index = self.index.get_untracked();
        self.index.set(match step {
            -1 => (index + n - 1) % n,
            1 => (index + 1) % n,
            _ => 0,
        });
        self.hits.set(hits);
    }
}

pub(super) fn find(state: State) -> View {
    let search = Search {
        keyword: signal(String::new()),
        sensitive: signal(false),
        hits: signal(Vec::new()),
        index: signal(0),
        history: signal(browser::find_history()),
    };
    let Search {
        keyword,
        sensitive,
        hits,
        index,
        history,
    } = search;
    let find = state.find;
    let refresh = state.clone();
    effect(move || {
        refresh.focused.get();
        refresh.revision.get();
        keyword.get();
        sensitive.get();
        untracked(|| search.refresh(&refresh, 0));
    });
    let prev = state.clone();
    let next = state.clone();
    let history_state = state.clone();
    card()
        .absolute()
        .top(px(4.0))
        .right(px(4.0))
        .w(move || px((window().width.0 - 48.0).clamp(220.0, 370.0)))
        .max_w_full()
        .overflow_hidden()
        .px(px(12.0))
        .py(px(10.0))
        .gap(px(6.0))
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .child(
                    view().flex_1().min_w(px(0.0)).child(
                        text_field(t!("terminal_ui.keyword"), keyword, move |v| keyword.set(v))
                            .h(px(32.0))
                            .auto_focus(true)
                            .on_submit(move |_: &str| {
                                search.refresh(&state, 1);
                                search.remember(history);
                            }),
                    ),
                )
                .child(action(t!("terminal_ui.close"), move || find.set(false))),
        )
        .child(
            row()
                .flex_wrap()
                .child(filter_chip(
                    t!("terminal_ui.case"),
                    move || sensitive.get(),
                    move || sensitive.update(|v| *v = !*v),
                ))
                .child(action(t!("terminal_ui.previous"), move || {
                    search.refresh(&prev, -1);
                    search.remember(history);
                }))
                .child(action(t!("terminal_ui.next"), move || {
                    search.refresh(&next, 1);
                    search.remember(history);
                })),
        )
        .child(when(
            move || keyword.get().trim().is_empty() && !history.get().is_empty(),
            move || {
                let history_state = history_state.clone();
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(4.0))
                    .child(hint(t!("terminal_ui.find_history")))
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.0))
                            .child(each(
                                move || history.get(),
                                |item: &String| item.clone(),
                                move |item, _| {
                                    let label = item.get_untracked();
                                    let picked = label.clone();
                                    let state = history_state.clone();
                                    action(label, move || {
                                        keyword.set(picked.clone());
                                        search.refresh(&state, 0);
                                        search.remember(history);
                                    })
                                },
                            )),
                    )
            },
        ))
        .child(hint(move || {
            let n = hits.with(Vec::len);
            if n == 0 {
                t!("terminal_ui.no_match")
            } else {
                t!("terminal_ui.hit", index = index.get() + 1, count = n)
            }
        }))
        .child(dynamic(move || {
            hits.with(|lines| {
                let at = index.get();
                let mut results = view().flex_col().gap(px(4.0));
                for (i, (number, line)) in
                    lines.iter().enumerate().skip(at.saturating_sub(2)).take(6)
                {
                    let marker = if i == at { "→" } else { " " };
                    results = results.child(
                        text(format!("{marker} {number}  {line}"))
                            .text_size(px(12.0))
                            .w_full()
                            .max_w_full()
                            .truncate()
                            .text_color(move || {
                                if i == at {
                                    theme().primary
                                } else {
                                    theme().foreground
                                }
                            }),
                    );
                }
                results
            })
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_by_line_preserving_case_and_unicode() {
        let text = "one\n路径 /HOME\n/home/home";
        assert_eq!(
            matches_in(text, "home", false),
            [(2, "路径 /HOME".into()), (3, "/home/home".into())]
        );
        assert_eq!(matches_in(text, "home", true), [(3, "/home/home".into())]);
        assert!(matches_in(text, "", false).is_empty());
    }
}
