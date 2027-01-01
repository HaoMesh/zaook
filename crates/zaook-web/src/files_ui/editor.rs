use super::*;

#[derive(Deserialize)]
struct ReadFile {
    path: String,
    content: String,
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
struct Written {
    sha256: String,
}

#[derive(Clone, Copy)]
pub(super) struct Document {
    path: Signal<String>,
    sha256: Signal<String>,
    size: Signal<u64>,
    original: Signal<SharedString>,
    draft: Signal<SharedString>,
    error: Signal<Option<String>>,
    saving: Signal<bool>,
    saved: Signal<bool>,
    discard: Signal<bool>,
    pending_open: Signal<Option<String>>,
    seq: Signal<u64>,
}

impl Document {
    pub fn new() -> Self {
        Self {
            path: signal(String::new()),
            sha256: signal(String::new()),
            size: signal(0),
            original: signal(SharedString::from("")),
            draft: signal(SharedString::from("")),
            error: signal(None),
            saving: signal(false),
            saved: signal(false),
            discard: signal(false),
            pending_open: signal(None),
            seq: signal(0),
        }
    }

    pub(super) fn is_open(self) -> bool {
        self.path.with_untracked(|path| !path.is_empty())
    }

    fn dirty(self) -> bool {
        self.draft.get() != self.original.get()
    }

    fn begin_load(self) -> u64 {
        let seq = self.seq.get_untracked() + 1;
        self.seq.set(seq);
        self.error.set(None);
        self.saved.set(false);
        self.discard.set(false);
        self.pending_open.set(None);
        seq
    }

    fn accepts(self, seq: u64) -> bool {
        self.seq.get_untracked() == seq
    }

    fn close(self) {
        self.path.set(String::new());
        self.draft.set(SharedString::from(""));
        self.original.set(SharedString::from(""));
        self.error.set(None);
        self.saved.set(false);
        self.discard.set(false);
        self.pending_open.set(None);
    }

    fn request_close(self) {
        if self.saving.get_untracked() {
            return;
        }
        if self.dirty() {
            self.discard.set(!self.discard.get_untracked());
        } else {
            self.close();
        }
    }

    fn save(self, state: Files) {
        if self.saving.get_untracked() || !self.dirty() {
            return;
        }
        let content = self.draft.get_untracked();
        // 避免写入超出 read 的 2 MiB 限制、无法再打开的文件。
        if content.len() > 2 * 1024 * 1024 {
            self.error.set(Some(nsh_core::t!("files_ui.too_large")));
            return;
        }
        self.error.set(None);
        self.saving.set(true);
        crate::spawn_root(state.owner, async move {
            let body = json!({
                "path": self.path.get_untracked(), "content": content.as_ref(),
                "base_sha256": self.sha256.get_untracked(), "confirm": true,
            });
            match request::<Written>("PUT", "write", Some(&body)).await {
                Ok(written) => {
                    self.sha256.set(written.sha256);
                    self.size.set(content.len() as u64);
                    self.original.set(content);
                    self.saved.set(true);
                    state.refresh();
                }
                Err(e) => self.error.set(Some(e)),
            }
            self.saving.set(false);
        });
    }
}

pub(super) fn open(state: Files, path: String) {
    let doc = state.editor;
    if doc.path.with(|current| current == &path) {
        return;
    }
    if doc.dirty() {
        doc.pending_open.set(Some(path));
        doc.request_close();
        return;
    }
    load(state, path);
}

fn load(state: Files, path: String) {
    if !state.start() {
        return;
    }
    let doc = state.editor;
    let seq = doc.begin_load();
    crate::spawn_root(state.owner, async move {
        let endpoint = format!("read?path={}", encode(&path));
        match request::<ReadFile>("GET", &endpoint, None).await {
            Ok(file) if doc.accepts(seq) => {
                let content = SharedString::from(file.content);
                doc.original.set(content.clone());
                doc.draft.set(content);
                doc.size.set(file.size);
                doc.sha256.set(file.sha256);
                doc.error.set(None);
                doc.saved.set(false);
                doc.path.set(file.path);
            }
            Err(e) if doc.accepts(seq) => state.error(e),
            _ => {}
        }
        if doc.accepts(seq) {
            state.busy.set(false);
        }
    });
}

pub(super) fn overlay(state: Files) -> impl IntoElement {
    let doc = state.editor;
    let save_state = state.clone();
    effect(move || {
        let st = save_state.clone();
        on_key_with(
            "mod+s",
            KeyOptions {
                when: nsh_core::keymap::When::Always,
                over_focused: nsh_core::keymap::OverFocused::Always,
                ..Default::default()
            },
            move |_| {
                if !st.editor.path.with(|p| p.is_empty()) {
                    let state = st.clone();
                    st.editor.save(state);
                }
            },
        );
    });
    when(
        move || doc.path.with(|s| !s.is_empty()),
        move || {
            let save = state.clone();
            let discard = state.clone();
            let copied = signal(None);
            let report_copy = move |tone, msg| copied.set(Some((tone, msg)));
            let panel = card()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .h(move || px((window().height.0 - 32.0).clamp(300.0, 720.0)))
                .child(
                    row()
                        .w_full()
                        .min_w(px(0.0))
                        .child(
                            text(move || doc.path.get())
                                .min_w(px(0.0))
                                .flex_1()
                                .truncate()
                                .tooltip(text_tooltip(move || doc.path.get()))
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(copy_button(
                            nsh_core::t!("files_ui.copy_path"),
                            move || doc.path.get_untracked(),
                            report_copy,
                        )),
                )
                .child(errors(doc.error))
                .child(inline_feedback(copied))
                .child(
                    row()
                        .flex_wrap()
                        .child(hint(move || {
                            nsh_core::t!(
                                "files_ui.metadata",
                                size = fmt_bytes(doc.size.get()),
                                hash = doc.sha256.with(|h| h.chars().take(12).collect::<String>())
                            )
                        }))
                        .child(copy_button(
                            nsh_core::t!("system5_copy_checksum"),
                            move || doc.sha256.get_untracked(),
                            report_copy,
                        ))
                        .child(when(
                            move || doc.dirty(),
                            || status_badge(nsh_core::t!("files_ui.dirty"), || Tone::Warning),
                        ))
                        .child(when(
                            move || doc.saved.get() && !doc.dirty(),
                            || status_badge(nsh_core::t!("files_ui.saved"), || Tone::Success),
                        )),
                )
                .child(
                    view()
                        .flex_1()
                        .overflow_hidden()
                        .rounded(move || theme().radius)
                        .border_1()
                        .border_color(move || theme().border)
                        .child(
                            nsh_base::editor()
                                .w_full()
                                .h_full()
                                // NSH 按路径识别文件名和扩展名，未知类型回退到纯文本。
                                .language(doc.path.get_untracked())
                                .auto_focus(true)
                                .line_numbers(true)
                                .soft_wrap(false)
                                .read_only(move || doc.saving.get() || doc.discard.get())
                                .value(move || doc.draft.get())
                                .on_change(move |c: &nsh_base::EditorChange| {
                                    doc.draft.set(c.value.clone())
                                }),
                        ),
                )
                .child(
                    when(
                        move || doc.discard.get(),
                        move || {
                            let discard_click = discard.clone();
                            view()
                                .flex_col()
                                .gap(px(8.0))
                                .child(inline_alert(nsh_core::t!("files_ui.unsaved"), || {
                                    Tone::Warning
                                }))
                                .child(
                                    row()
                                        .w_full()
                                        .flex_wrap()
                                        .justify_end()
                                        .child(button_secondary(
                                            nsh_core::t!("files_ui.continue"),
                                            move || {
                                                doc.pending_open.set(None);
                                                doc.discard.set(false);
                                            },
                                        ))
                                        .child(button_danger(
                                            nsh_core::t!("files_ui.discard"),
                                            move || {
                                                let next =
                                                    doc.pending_open.with_untracked(|v| v.clone());
                                                doc.close();
                                                if let Some(path) = next {
                                                    load(discard_click.clone(), path);
                                                }
                                            },
                                        )),
                                )
                        },
                    )
                    .otherwise(move || {
                        let st = save.clone();
                        row()
                            .w_full()
                            .flex_wrap()
                            .justify_end()
                            .child(button_secondary_state(
                                nsh_core::t!("files_ui.close"),
                                move || doc.saving.get(),
                                move || doc.request_close(),
                            ))
                            .child(button_primary_state(
                                move || {
                                    if doc.saving.get() {
                                        nsh_core::t!("files_ui.saving")
                                    } else {
                                        nsh_core::t!("files_ui.save")
                                    }
                                },
                                move || doc.saving.get() || !doc.dirty(),
                                move || doc.save(st.clone()),
                            ))
                    }),
                );
            modal(960.0, panel, move || doc.request_close())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_another_file_preserves_unsaved_draft_until_discarded() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            doc.path.set("/srv/a.txt".into());
            doc.original.set(SharedString::from("saved"));
            doc.draft.set(SharedString::from("unsaved edit"));
            assert!(doc.dirty());

            open(state.clone(), "/srv/b.txt".into());
            assert_eq!(doc.path.get_untracked(), "/srv/a.txt");
            assert_eq!(doc.draft.get().as_ref(), "unsaved edit");
            assert!(doc.discard.get_untracked());
            assert!(
                doc.pending_open
                    .with_untracked(|v| v.as_deref() == Some("/srv/b.txt"))
            );

            // Continuing cancels the pending switch instead of discarding silently.
            doc.pending_open.set(None);
            doc.discard.set(false);
            assert_eq!(doc.path.get_untracked(), "/srv/a.txt");

            doc.pending_open.set(Some("/srv/b.txt".into()));
            let next = doc.pending_open.with_untracked(|v| v.clone());
            doc.close();
            assert_eq!(next.as_deref(), Some("/srv/b.txt"));
            assert!(doc.path.get_untracked().is_empty());
            assert!(!doc.dirty());
            assert!(doc.pending_open.with_untracked(Option::is_none));
        });
    }

    #[test]
    fn stale_editor_reads_are_ignored() {
        crate::with_page_owner(|| {
            let doc = Document::new();
            let first = doc.begin_load();
            let second = doc.begin_load();
            assert_ne!(first, second);
            assert!(!doc.accepts(first));
            assert!(doc.accepts(second));
        });
    }
}
