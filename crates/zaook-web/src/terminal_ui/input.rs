use super::*;
use crate::process_ui::danger_confirm_button;
use crate::ui::{ModalFrame, modal_frame};

#[derive(Debug, PartialEq)]
pub(super) enum Confirm {
    Close {
        tab: Id,
        pane: Option<Id>,
    },
    Paste {
        targets: Vec<(Id, String)>,
        data: String,
    },
}

fn unbracket(data: &str) -> &str {
    data.strip_prefix("\x1b[200~")
        .and_then(|s| s.strip_suffix("\x1b[201~"))
        .unwrap_or(data)
}

fn multiline(data: &str) -> bool {
    let text = unbracket(data);
    text.strip_suffix(['\r', '\n'])
        .unwrap_or(text)
        .contains(['\r', '\n'])
}

fn preview(data: &str) -> (String, bool) {
    let mut out = String::new();
    let mut lines = 1;
    let mut chars = unbracket(data).chars().peekable();
    for _ in 0..800 {
        let Some(c) = chars.next() else {
            return (out, false);
        };
        if matches!(c, '\r' | '\n') {
            if lines == 15 {
                return (out, true);
            }
            if c == '\r' {
                chars.next_if_eq(&'\n');
            }
            lines += 1;
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    (out, chars.next().is_some())
}

// 不把光标键的 CSI / SS3 序列当作命令文本。
fn capture(buf: &mut String, data: &str, mut submit: impl FnMut(String)) {
    let mut chars = unbracket(data).chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' | '\n' => {
                if !buf.trim().is_empty() {
                    submit(std::mem::take(buf));
                } else {
                    buf.clear();
                }
            }
            '\x7f' | '\x08' => {
                buf.pop();
            }
            '\x03' | '\x15' => buf.clear(),
            '\x1b' => {
                if matches!(chars.peek(), Some('[' | 'O')) {
                    chars.next();
                    chars.find(|ch| ('@'..='~').contains(ch));
                }
            }
            _ if !c.is_control() => buf.push(c),
            _ => {}
        }
    }
}

fn remember(list: &mut Vec<String>, line: String, limit: usize) {
    if list.last() != Some(&line) {
        if list.len() == limit {
            list.remove(0);
        }
        list.push(line);
    }
}

impl TerminalState {
    pub(super) fn targets(&self) -> Vec<Rc<Pane>> {
        let active = self.active.get_untracked();
        let broadcast = self.broadcast.get_untracked();
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.iter().find(|t| t.id == active) else {
            return Vec::new();
        };
        tab.panes
            .values()
            .filter(|p| (broadcast || p.id == tab.focus) && p.ready())
            .cloned()
            .collect()
    }

    pub(super) fn pane_input(&self, id: Id, data: &str) {
        // 即使只读属性尚未更新，也不能让迟到的输入改变窗格焦点或广播给 PTY。
        if !self.keyboard_enabled.get_untracked() {
            return;
        }
        self.focus(id);
        self.input(data);
    }

    fn input(&self, data: &str) {
        if self.confirm.with_untracked(Option::is_some) || data.is_empty() {
            return;
        }
        let targets = self.targets();
        if targets.is_empty() {
            self.error(t!("terminal_ui.no_target"));
        } else if multiline(data) {
            self.confirm_error.set(None);
            self.confirm.set(Some(Rc::new(Confirm::Paste {
                targets: ids(&targets),
                data: data.to_owned(),
            })));
        } else if self.deliver(&targets, data) < targets.len() {
            self.error(t!("terminal_ui.disconnected"));
        }
    }

    fn deliver(&self, targets: &[Rc<Pane>], data: &str) -> usize {
        // 广播时全局历史只记录一份；各窗格可以有各自尚未提交的行前缀。
        let mut sent = 0;
        for p in targets {
            if p.send(data.as_bytes()) {
                capture(&mut p.typed.borrow_mut(), data, |line| {
                    if !super::text::rememberable(&line) {
                        return;
                    }
                    if sent == 0 {
                        self.history.update(|v| remember(v, line.clone(), 100));
                    }
                    p.history.update(|v| remember(v, line, 200));
                });
                sent += 1;
            }
        }
        sent
    }

    pub(super) fn command(&self, command: &str, run: bool) {
        if !self.keyboard_enabled.get_untracked() {
            return;
        }
        let command = command.trim_end_matches(['\r', '\n']);
        if run {
            self.input(&format!("{command}\r"));
        } else {
            self.input(command);
        }
        if self.confirm.with_untracked(Option::is_none)
            && let Some(p) = self.current()
        {
            p.focus();
        }
    }
}

fn ids(targets: &[Rc<Pane>]) -> Vec<(Id, String)> {
    targets
        .iter()
        .map(|p| (p.id, p.session_id.clone()))
        .collect()
}

pub(super) fn dialogs(state: State) -> AnyElement {
    let confirm = state.confirm;
    let busy = state.confirm_busy;
    let error = state.confirm_error;
    dynamic(move || {
        let question = confirm.get()?;
        let accept = state.clone();
        let cancel = move || {
            if !busy.get_untracked() {
                confirm.set(None);
            }
        };
        let (badge_label, badge_tone) = match question.as_ref() {
            Confirm::Close { .. } => (t!("chrome2_command_danger"), Tone::Danger),
            Confirm::Paste { .. } => (t!("dlginfra_badge_warning"), Tone::Warning),
        };
        let buttons = row()
            .w_full()
            .flex_wrap()
            .justify_end()
            .child(button_secondary_state(
                t!("terminal_ui.cancel"),
                move || busy.get(),
                cancel,
            ));
        let (title, body, footer) = match question.as_ref() {
            &Confirm::Close { tab, pane } => {
                let title = if pane.is_some() {
                    t!("terminal_ui.close_pane")
                } else {
                    t!("terminal_ui.close_tab")
                };
                let count_state = state.clone();
                let body = view().flex_col().gap(px(8.0)).child(
                    text(move || {
                        if let Some(id) = pane {
                            t!("system5_terminal_close_pane_impact", id = id)
                        } else {
                            count_state.revision.get();
                            let count = count_state
                                .tabs
                                .borrow()
                                .iter()
                                .find(|item| item.id == tab)
                                .map_or(0, |item| item.panes.len());
                            t!("terminal_ui.close_warning", count = count)
                        }
                    })
                    .text_size(px(13.0)),
                );
                let footer = buttons.child(danger_confirm_button(title.clone(), busy, move || {
                    accept.close_sessions(tab, pane)
                }));
                (title, body, footer)
            }
            Confirm::Paste { targets, data } => {
                let (preview, clipped) = preview(data);
                let send = question.clone();
                let mut details = view()
                    .flex_col()
                    .gap(px(5.0))
                    .child(inline_alert(t!("system5_terminal_paste_impact"), || {
                        Tone::Warning
                    }));
                for pane in state.targets() {
                    details = details.child(hint(format!(
                        "#{} · {} · {}",
                        pane.id,
                        pane.title.get_untracked(),
                        pane.cwd
                    )));
                }
                details = details.child(
                    scroll().horizontal().w_full().child(
                        view()
                            .p(px(10.0))
                            .rounded(px(6.0))
                            .bg(move || theme().muted)
                            .child(text(preview).text_size(px(13.0))),
                    ),
                );
                if clipped {
                    details = details.child(hint(t!("terminal_ui.clipped")));
                }
                let body = view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .child(status_badge(
                        t!("terminal_ui.targets", count = targets.len()),
                        || Tone::Warning,
                    ))
                    .child(
                        scroll()
                            .w_full()
                            .min_w(px(0.0))
                            .h(move || px((window().height.0 * 0.5).min(390.0)))
                            .child(details),
                    );
                let keyboard_enabled = state.keyboard_enabled;
                let footer = buttons.child(when(
                    move || error.with(Option::is_none) && keyboard_enabled.get(),
                    move || {
                        let accept = accept.clone();
                        let send = send.clone();
                        button_danger(t!("terminal_ui.send"), move || {
                            if let Confirm::Paste { targets, data } = send.as_ref() {
                                let ready = accept.targets();
                                if ids(&ready) != *targets {
                                    error.set(Some(t!("terminal_ui.targets_changed")));
                                    return;
                                }
                                let sent = accept.deliver(&ready, data);
                                if sent != ready.len() {
                                    error.set(Some(t!(
                                        "system5_terminal_paste_failed",
                                        sent = sent,
                                        count = ready.len()
                                    )));
                                    return;
                                }
                                cancel();
                                accept.notice.set(Some((
                                    Tone::Success,
                                    t!("system5_terminal_paste_sent", count = sent),
                                )));
                                if let Some(pane) = accept.current() {
                                    pane.focus();
                                }
                            }
                        })
                    },
                ));
                (t!("terminal_ui.paste_title"), body, footer)
            }
        };
        let body = body.child(dynamic(move || {
            error
                .get()
                .map(|reason| inline_alert(reason, || Tone::Danger))
        }));
        Some(modal_frame(
            ModalFrame::new(title, 560.0, Rc::new(cancel), body)
                .badge(badge_label, badge_tone)
                .footer(footer),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfocused_terminal_ignores_paste_and_commands_until_reenabled() {
        crate::with_page_owner(|| {
            let state = TerminalState::new();
            let pane = Pane::new(
                1,
                Session {
                    session_id: "session".into(),
                    shell: "sh".into(),
                    cwd: "/".into(),
                    container: None,
                    cols: 80,
                    rows: 24,
                    recording: false,
                },
                None,
                SCROLLBACK,
            );
            pane.status.set(Status::Ready);
            state.tabs.borrow_mut().push(Tab {
                id: 1,
                focus: 1,
                zoom: None,
                layout: SplitNode::Leaf(1),
                panes: BTreeMap::from([(1, pane.clone())]),
            });
            state.select(1);
            let paste = "echo a\necho b";
            state.set_keyboard_enabled(false);
            state.pane_input(1, paste);
            state.command(paste, true);
            assert!(state.confirm.get_untracked().is_none());
            state.set_keyboard_enabled(true);
            state.pane_input(1, paste);
            assert!(matches!(
                state.confirm.get_untracked().as_deref(),
                Some(Confirm::Paste { targets, data }) if data == paste && targets == &[(1, "session".to_string())]
            ));
            pane.owner.dispose();
        });
    }

    #[test]
    fn single_enter_and_bracketed_pastes() {
        for text in ["\r", "\n", "ls", "ls\r", "ls\n", "\x1b[200~ls\r\x1b[201~"] {
            assert!(!multiline(text));
        }
        for text in ["a\rb", "a\nb\n", "a\r\n", "\r\r", "\x1b[200~a\rb\x1b[201~"] {
            assert!(multiline(text));
        }
        assert_eq!(preview(&"字".repeat(801)), ("字".repeat(800), true));
        assert_eq!(
            preview(&"a\r\n".repeat(16)),
            (vec!["a"; 15].join("\n"), true)
        );
    }

    #[test]
    fn distinct_recent_commands() {
        let mut buf = String::new();
        let mut history = vec![];
        for data in [
            "p你\x7fwd\r",
            "\x1b[A",
            "\x1b[200~pwd\r\nwhoami\rls\x1b[201~",
            "\r",
        ] {
            capture(&mut buf, data, |line| remember(&mut history, line, 200));
        }
        assert_eq!(history, ["pwd", "whoami", "ls"]);
        for limit in [100, 200] {
            let mut lines = Vec::new();
            for i in 0..=limit {
                remember(&mut lines, i.to_string(), limit);
            }
            assert_eq!(lines.len(), limit);
            assert_eq!(lines[0], "1");
            assert_eq!(lines.last(), Some(&limit.to_string()));
        }
    }
}
