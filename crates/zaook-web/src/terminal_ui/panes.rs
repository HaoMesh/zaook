use super::*;
use nsh_base::{h_resizable, resizable_panel, v_resizable};

const SPLIT_GAP: f32 = 1.0;

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Horizontal,
    Vertical,
}

pub(super) enum SplitNode {
    Leaf(Id),
    Split {
        id: Id,
        dir: Direction,
        sizes: Option<(f32, f32)>,
        a: Box<Self>,
        b: Box<Self>,
    },
}

impl SplitNode {
    pub(super) fn first(&self) -> Id {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { a, .. } => a.first(),
        }
    }

    pub(super) fn split(&mut self, anchor: Id, new: Id, dir: Direction) -> bool {
        match self {
            Self::Leaf(id) if *id == anchor => {
                *self = Self::Split {
                    id: new,
                    dir,
                    sizes: None,
                    a: Box::new(Self::Leaf(anchor)),
                    b: Box::new(Self::Leaf(new)),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { a, b, .. } => a.split(anchor, new, dir) || b.split(anchor, new, dir),
        }
    }

    pub(super) fn remove(&mut self, id: Id) -> bool {
        let Self::Split { a, b, .. } = self else {
            return false;
        };
        let sibling = match (&**a, &**b) {
            (Self::Leaf(n), _) if *n == id => b,
            (_, Self::Leaf(n)) if *n == id => a,
            _ => return a.remove(id) || b.remove(id),
        };
        *self = std::mem::replace(sibling.as_mut(), Self::Leaf(id));
        true
    }

    pub(super) fn set_sizes(&mut self, split: Id, first: f32, second: f32) -> bool {
        let Self::Split {
            id, sizes, a, b, ..
        } = self
        else {
            return false;
        };
        if *id != split {
            return a.set_sizes(split, first, second) || b.set_sizes(split, first, second);
        }
        *sizes = Some((first.max(1.0), second.max(1.0)));
        true
    }

    fn minimum(&self) -> (f32, f32) {
        match self {
            Self::Leaf(_) => (220.0, 180.0),
            Self::Split { dir, a, b, .. } => {
                let (w, h) = a.minimum();
                let (x, y) = b.minimum();
                match dir {
                    Direction::Horizontal => (w + x + SPLIT_GAP, h.max(y)),
                    Direction::Vertical => (w.max(x), h + y + SPLIT_GAP),
                }
            }
        }
    }
}

struct Layout<'a> {
    state: &'a State,
    tab: &'a Tab,
    files: OpenFiles,
}

impl Layout<'_> {
    fn render(&self, node: &SplitNode) -> AnyElement {
        match node {
            SplitNode::Leaf(id) => self.leaf(self.tab.panes[id].clone()).into_element(),
            SplitNode::Split {
                id,
                dir,
                sizes,
                a,
                b,
            } => {
                let group = match dir {
                    Direction::Horizontal => h_resizable(),
                    Direction::Vertical => v_resizable(),
                };
                let child = |node: &SplitNode, size: Option<f32>| {
                    let (w, h) = node.minimum();
                    let min = match dir {
                        Direction::Horizontal => w,
                        Direction::Vertical => h,
                    };
                    let mut panel = resizable_panel().min_size(px(min));
                    if let Some(size) = size {
                        panel = panel.size(px(size));
                    }
                    panel.child(
                        view()
                            .flex_1()
                            .w_full()
                            .h_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .child(self.render(node)),
                    )
                };
                let state = self.state.clone();
                let tab = self.tab.id;
                let split = *id;
                group
                    .handle_style(move |s| s.bg(move || theme().border))
                    .on_resize(move |reported: &Vec<Points>| {
                        if let [first, second] = reported.as_slice() {
                            state.set_split_sizes(tab, split, first.0, second.0);
                        }
                    })
                    .child(child(a, (*sizes).map(|(first, _)| first)))
                    .child(child(b, (*sizes).map(|(_, second)| second)))
                    .into_element()
            }
        }
    }

    fn leaf(&self, pane: Rc<Pane>) -> View {
        let id = pane.id;
        let focused = self.state.focused;
        let keyboard_enabled = self.state.keyboard_enabled;
        let area = element_ref();
        let selected = self.state.clone();
        area.on_focus_in(move || selected.focus(id));
        let header = self.header(pane.clone());
        let status = pane.status;
        let reconnect = self.state.clone();
        let old = pane.clone();
        let live = self.state.clone();
        let prefs = self.state.prefs;
        let retry = dynamic(move || {
            let message = match status.get() {
                #[cfg(target_arch = "wasm32")]
                Status::Exited(code) => t!("terminal_ui.exited", code = code),
                Status::Error(detail) => detail,
                Status::Connecting => t!("terminal_ui.connecting"),
                Status::Ready => return None,
            };
            let connecting = status.get_untracked() == Status::Connecting;
            let pane = old.clone();
            let state = reconnect.clone();
            Some(
                row()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(6.0))
                    .h(px(30.0))
                    .child(status_badge(
                        move || status_label(&status.get()),
                        move || status_tone(&status.get()),
                    ))
                    .child(
                        text(message.clone())
                            .min_w(px(0.0))
                            .flex_1()
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(move || {
                                if connecting {
                                    theme().muted_foreground
                                } else {
                                    tone_fg(Tone::Danger)
                                }
                            })
                            .tooltip(text_tooltip(message)),
                    )
                    .child(when(!connecting, move || {
                        let p = pane.clone();
                        let s = state.clone();
                        action(t!("terminal_ui.reconnect"), move || {
                            p.status.set(Status::Connecting);
                            s.create(
                                p.cwd.clone(),
                                p.container.clone(),
                                p.dims.get(),
                                Destination::Reconnect(id),
                            );
                        })
                    })),
            )
        });
        view()
            .flex_col()
            .flex_1()
            .w_full()
            .h_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .element_ref(&area)
            .bg(move || theme().card)
            .rounded(px(8.0))
            .border_1()
            .border_color(move || {
                if focused.get() == id {
                    theme().primary
                } else {
                    theme().border
                }
            })
            .child(header)
            .child(dynamic(move || {
                screen::Screen::Live(pane.clone()).provide();
                let title = pane.title;
                let resized = pane.clone();
                let state = live.clone();
                terminal()
                    .component_ref(&pane.term)
                    .flex_1()
                    .min_h(px(120.0))
                    .font_family(terminal_font_family)
                    .font_size(move || px(prefs.get().font_size))
                    .line_height(move || px(prefs.get().line_height()))
                    .scrollback(move || prefs.get().scrollback)
                    .cursor_blink(move || prefs.get().cursor_blink)
                    .send_composing(false)
                    .read_only(move || !keyboard_enabled.get() || status.get() != Status::Ready)
                    .on_data(move |data: &SharedString| {
                        state.pane_input(id, data);
                    })
                    .on_resize(move |event: &TerminalEvent| {
                        if let TerminalEvent::Resize(cols, rows) = event {
                            resized.resize(TerminalSize::new(*cols as u16, *rows as u16));
                        }
                    })
                    .on_title_change(move |v: &SharedString| {
                        if !v.is_empty() {
                            title.set(v.to_string());
                        }
                    })
            }))
            .child(retry)
    }

    fn header(&self, pane: Rc<Pane>) -> View {
        let Pane {
            id,
            status,
            title,
            recording,
            record_busy,
            ..
        } = *pane;
        let broadcast = self.state.broadcast;
        let pending = self.state.pending;
        let notice = self.state.notice;
        let full_path = pane.container.as_ref().unwrap_or(&pane.cwd).clone();
        let copy_label = if pane.container.is_some() {
            t!("system5_copy_id")
        } else {
            t!("files_ui.copy_path")
        };
        let tab = self.tab.id;
        let path = match &pane.container {
            Some(c) => format!("exec:{}", short_container_label(c)),
            None => page::short_path(&pane.cwd),
        };
        let path_tip = path.clone();
        let focus = self.state.clone();
        let selected = pane.clone();
        let split = |label, dir| {
            let state = self.state.clone();
            let p = pane.clone();
            button_secondary_state(
                label,
                move || pending.get() > 0,
                move || {
                    state.create(
                        p.cwd.clone(),
                        p.container.clone(),
                        p.dims.get(),
                        Destination::Split(id, dir),
                    )
                },
            )
            .h(px(26.0))
            .px(px(7.0))
        };
        let mut tools = row()
            .gap(px(4.0))
            .child(status_badge(
                move || status_label(&status.get()),
                move || status_tone(&status.get()),
            ))
            .child(when(recording, || {
                status_badge(t!("system2_recording"), || Tone::Danger)
            }))
            .child(when(broadcast, || {
                status_badge(t!("terminal_ui.broadcast_mark"), || Tone::Warning)
            }))
            .child(
                button()
                    .tooltip(crate::ui_layout::text_tooltip(full_path.clone()))
                    .on_press(move || {
                        focus.focus(id);
                        selected.focus();
                    })
                    .child(
                        text(move || format!("{} · {path}", title.get()))
                            .max_w(px(200.0))
                            .truncate()
                            .text_size(px(12.0))
                            .tooltip(text_tooltip(move || {
                                SharedString::from(format!("{} · {path_tip}", title.get()))
                            })),
                    ),
            )
            .child(crate::files_ui::copy_button(
                copy_label,
                move || full_path.clone(),
                move |tone, msg| notice.set(Some((tone, msg))),
            ))
            .child(split(t!("terminal_ui.horizontal"), Direction::Horizontal))
            .child(split(t!("terminal_ui.vertical"), Direction::Vertical));
        let single = self.tab.panes.len() == 1;
        if !single {
            let state = self.state.clone();
            let zoom = self.tab.zoom.is_none();
            tools = tools.child(action(
                if zoom {
                    t!("terminal_ui.maximize")
                } else {
                    t!("terminal_ui.restore")
                },
                move || {
                    state.focus(id);
                    if let Some(tab) = state
                        .tabs
                        .borrow_mut()
                        .iter_mut()
                        .find(|t| t.panes.contains_key(&id))
                    {
                        tab.zoom = zoom.then_some(id);
                    }
                    state.changed();
                },
            ));
        }
        let record = pane.clone();
        let capture = pane.clone();
        let files = self.files.clone();
        let rec = self.state.clone();
        let save = self.state.clone();
        let close = self.state.clone();
        tools = tools
            .child(
                button_secondary_state(
                    move || {
                        if record_busy.get() {
                            t!("infra4_processing")
                        } else if recording.get() {
                            t!("terminal_ui.stop")
                        } else {
                            t!("terminal_ui.record")
                        }
                    },
                    move || record_busy.get() || status.get() != Status::Ready,
                    move || replay::record(rec.clone(), record.clone()),
                )
                .h(px(26.0))
                .px(px(7.0)),
            )
            .child(action(t!("terminal_ui.save_screen"), move || {
                if let Some(api) = capture.term.api::<TerminalApi>() {
                    let name = format!("terminal-{}.txt", crate::now_ms());
                    match browser::download(&name, &api.text()) {
                        Ok(()) => save.notice.set(Some((
                            Tone::Success,
                            t!("system5_terminal_download", name = name),
                        ))),
                        Err(reason) => save.error(reason),
                    }
                }
            }))
            .child(action(t!("terminal_ui.open_files"), move || {
                files(pane.cwd.clone())
            }))
            .child(
                button_danger_outline(
                    t!("terminal_ui.close_pane"),
                    move || single || pending.get() > 0,
                    move || close.request_close(tab, Some(id)),
                )
                .h(px(26.0))
                .px(px(7.0)),
            );
        view()
            .h(px(32.0))
            .flex_none()
            .px(px(5.0))
            .bg(move || {
                if broadcast.get() {
                    tone_fg(Tone::Warning).opacity(0.13)
                } else {
                    theme().muted
                }
            })
            .child(
                scroll()
                    .horizontal()
                    .w_full()
                    .min_w(px(0.0))
                    .h_full()
                    .child(tools.h(px(31.0))),
            )
    }
}

pub(super) fn workspace(state: State, tab: &Tab, files: OpenFiles) -> View {
    let layout = Layout {
        state: &state,
        tab,
        files,
    };
    let zoomed;
    let root = if let Some(id) = tab.zoom {
        zoomed = SplitNode::Leaf(id);
        &zoomed
    } else {
        &tab.layout
    };
    let (w, h) = root.minimum();
    let size = signal((w, h));
    // 过窄/过矮时滚动整个工作区，避免末级窗格被挤到无法操作。
    view()
        .flex_1()
        .w_full()
        .h_full()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .overflow_hidden()
        .on_layout(move |b: &Bounds<Points>| {
            size.set((b.size.width.0.max(w), b.size.height.0.max(h)))
        })
        .child(
            scroll().horizontal().w_full().h_full().child(
                scroll().w(move || px(size.get().0)).h_full().child(
                    view()
                        .w(move || px(size.get().0))
                        .h(move || px(size.get().1))
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(layout.render(root)),
                ),
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_split_sizes_minimums_and_collapse() {
        let mut root = SplitNode::Leaf(1);
        assert_eq!(root.minimum(), (220.0, 180.0));
        root.split(1, 2, Direction::Horizontal);
        root.split(2, 3, Direction::Vertical);
        root.split(1, 4, Direction::Horizontal);
        assert_eq!(root.minimum(), (662.0, 361.0));
        assert!(root.set_sizes(3, 150.0, 50.0));
        assert!(root.set_sizes(4, 240.0, 160.0));
        let SplitNode::Split {
            sizes: root_sizes,
            a,
            b,
            ..
        } = &root
        else {
            panic!("outer split");
        };
        assert_eq!(*root_sizes, None);
        let SplitNode::Split { sizes: a_sizes, .. } = &**a else {
            panic!("left split");
        };
        assert_eq!(*a_sizes, Some((240.0, 160.0)));
        let SplitNode::Split { sizes: b_sizes, .. } = &**b else {
            panic!("right split");
        };
        assert_eq!(*b_sizes, Some((150.0, 50.0)));
        assert!(!root.set_sizes(99, 1.0, 1.0));
        assert!(root.remove(1));
        assert_eq!(root.first(), 4);
        assert!(root.remove(4));
        assert!(root.remove(3));
        assert!(matches!(root, SplitNode::Leaf(2)));
        assert!(!root.remove(2));
    }
}
