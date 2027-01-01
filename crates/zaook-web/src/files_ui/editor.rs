use super::*;

use std::sync::Arc;

use nsh_base::rich_editor::{
    extensions::{
        ExtensionManager, kit,
        markdown::{MarkdownOptions, markdown},
    },
    formats::{DocFormat, MarkdownFormat},
    model::{Node, Schema},
    state::{EditorState, EditorStateConfig},
    view::{EditorSession, NodeView, NodeViewCx, NodeViews, RichEditorChange, rich_editor},
};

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ConvertAction {
    #[default]
    ToSource,
    Save,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Conversion {
    action: ConvertAction,
    losses: Vec<String>,
    baseline_lossy: bool,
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
    soft_wrap: Signal<bool>,
    line_numbers: Signal<bool>,
    rich: Signal<Option<EditorSession>>,
    rich_baseline: Signal<Option<Node>>,
    rich_baseline_lossy: Signal<bool>,
    rich_dirty: Signal<bool>,
    rich_confirm: Signal<Option<Rc<Conversion>>>,
    rich_gen: Signal<u64>,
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
            soft_wrap: signal(false),
            line_numbers: signal(true),
            rich: signal(None),
            rich_baseline: signal(None),
            rich_baseline_lossy: signal(false),
            rich_dirty: signal(false),
            rich_confirm: signal(None),
            rich_gen: signal(0),
        }
    }

    pub(super) fn is_open(self) -> bool {
        self.path.with_untracked(|path| !path.is_empty())
    }

    fn dirty(self) -> bool {
        self.rich_dirty.get() || self.draft.get() != self.original.get()
    }

    fn locked(self) -> bool {
        self.saving.get() || self.discard.get() || self.rich_confirm.with(Option::is_some)
    }

    fn begin_load(self) -> u64 {
        let seq = self.seq.get_untracked() + 1;
        self.seq.set(seq);
        self.error.set(None);
        self.saved.set(false);
        self.saving.set(false);
        self.discard.set(false);
        self.pending_open.set(None);
        self.drop_rich();
        seq
    }

    fn accepts(self, seq: u64) -> bool {
        self.seq.get_untracked() == seq
    }

    fn close(self) {
        self.seq.set(self.seq.get_untracked() + 1);
        self.path.set(String::new());
        self.sha256.set(String::new());
        self.size.set(0);
        self.draft.set(SharedString::from(""));
        self.original.set(SharedString::from(""));
        self.error.set(None);
        self.saving.set(false);
        self.saved.set(false);
        self.discard.set(false);
        self.pending_open.set(None);
        self.drop_rich();
    }

    fn request_close(self) {
        if self.saving.get_untracked() {
            return;
        }
        self.rich_confirm.set(None);
        if self.dirty() {
            self.discard.set(!self.discard.get_untracked());
        } else {
            self.close();
        }
    }

    fn rich_changed(self) -> bool {
        let Some(session) = self
            .rich
            .with_untracked(|session| session.as_ref().cloned())
        else {
            return false;
        };
        let doc = session.state().doc().clone();
        self.rich_baseline
            .with_untracked(|baseline| baseline.as_ref().is_none_or(|baseline| &doc != baseline))
    }

    fn refresh_rich_dirty(self) {
        self.rich_dirty.set(self.rich_changed());
    }

    fn drop_rich(self) {
        self.rich.set(None);
        self.rich_baseline.set(None);
        self.rich_baseline_lossy.set(false);
        self.rich_dirty.set(false);
        self.rich_confirm.set(None);
    }

    fn enter_rich(self) {
        if self.rich.with_untracked(Option::is_some)
            || self.saving.get_untracked()
            || self.discard.get_untracked()
            || self.rich_confirm.with_untracked(Option::is_some)
            || !is_markdown_path(&self.path.get_untracked())
        {
            return;
        }
        let source = self.draft.get_untracked();
        self.error.set(None);
        match build_rich_session(source.as_ref()) {
            Ok((session, baseline_lossy)) => {
                let doc = session.state().doc().clone();
                self.rich_baseline.set(Some(doc));
                self.rich_baseline_lossy.set(baseline_lossy);
                self.rich_dirty.set(false);
                self.rich_confirm.set(None);
                self.rich_gen.set(self.rich_gen.get_untracked() + 1);
                self.rich.set(Some(session));
            }
            Err(detail) => {
                self.error.set(Some(nsh_core::t!(
                    "ns_editor_parse_failed",
                    detail = detail
                )));
            }
        }
    }

    fn switch_to_source(self) {
        if self.saving.get_untracked()
            || self.discard.get_untracked()
            || self.rich_confirm.with_untracked(Option::is_some)
            || self.rich.with_untracked(Option::is_none)
        {
            return;
        }
        if self.rich_changed() {
            self.prompt_conversion(ConvertAction::ToSource);
        } else {
            self.drop_rich();
        }
    }

    fn prompt_conversion(self, action: ConvertAction) {
        let Some(session) = self
            .rich
            .with_untracked(|session| session.as_ref().cloned())
        else {
            return;
        };
        let doc = session.state().doc().clone();
        let losses = rich_format().losses(&doc);
        self.rich_confirm.set(Some(Rc::new(Conversion {
            action,
            losses,
            baseline_lossy: self.rich_baseline_lossy.get_untracked(),
        })));
    }

    fn confirm_conversion(self, state: Files) {
        if self.saving.get_untracked() {
            return;
        }
        let Some(confirm) = self
            .rich_confirm
            .with_untracked(|confirm| confirm.as_ref().cloned())
        else {
            return;
        };
        let Some(session) = self
            .rich
            .with_untracked(|session| session.as_ref().cloned())
        else {
            self.rich_confirm.set(None);
            return;
        };
        let doc = session.state().doc().clone();
        self.error.set(None);
        match rich_format().serialize(&doc) {
            Ok(text) => {
                self.draft.set(SharedString::from(text));
                self.rich_baseline.set(Some(doc));
                self.rich_dirty.set(false);
                self.rich_confirm.set(None);
                match confirm.action {
                    ConvertAction::ToSource => self.drop_rich(),
                    ConvertAction::Save => self.save(state),
                }
            }
            Err(error) => {
                self.rich_confirm.set(None);
                self.error.set(Some(nsh_core::t!(
                    "ns_editor_serialize_failed",
                    detail = error.to_string()
                )));
            }
        }
    }

    fn request_save(self, state: Files) {
        if self.locked() {
            return;
        }
        if self.rich.with_untracked(Option::is_some) && self.rich_changed() {
            self.prompt_conversion(ConvertAction::Save);
            return;
        }
        self.save(state);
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
        let path = self.path.get_untracked();
        let base_sha256 = self.sha256.get_untracked();
        let seq = self.seq.get_untracked();
        let doc = self;
        self.error.set(None);
        self.saving.set(true);
        crate::spawn_root(state.owner, async move {
            let body = json!({
                "path": path, "content": content.as_ref(),
                "base_sha256": base_sha256, "confirm": true,
            });
            match request::<Written>("PUT", "write", Some(&body)).await {
                Ok(written) => {
                    if doc.accepts(seq) {
                        doc.sha256.set(written.sha256);
                        doc.size.set(content.len() as u64);
                        doc.original.set(content);
                        doc.saved.set(true);
                        doc.saving.set(false);
                        state.refresh();
                    }
                }
                Err(e) => {
                    if doc.accepts(seq) {
                        doc.error.set(Some(e));
                        doc.saving.set(false);
                    }
                }
            }
        });
    }
}

fn is_markdown_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((_, ext)) => ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"),
        None => false,
    }
}

fn rich_format() -> MarkdownFormat {
    MarkdownFormat::default()
}

/// Rich images are never loaded (a remote URL would be a network request on
/// render); they stay in the document so Markdown round-trips keep them, and
/// show as their alt text or source instead.
struct SafeImageView;

impl NodeView for SafeImageView {
    fn create(&self, _cx: &NodeViewCx, node: &Node) -> AnyElement {
        let attrs = node.attrs();
        let alt = attrs.get("alt").and_then(Value::as_str).unwrap_or("");
        let src = attrs.get("src").and_then(Value::as_str).unwrap_or("");
        let label = if alt.is_empty() { src } else { alt };
        let label = if label.is_empty() {
            nsh_core::t!("ns_editor_image_placeholder")
        } else {
            label.to_owned()
        };
        view()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(move || theme().muted)
            .border_1()
            .border_color(move || theme().border)
            .child(
                text(label)
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            )
            .into_element()
    }
}

fn build_rich_session(source: &str) -> Result<(EditorSession, bool), String> {
    // Code-block highlighting can fetch syntax definitions; keep the rich
    // Markdown draft fully local.
    let starter = kit::starter_kit().configure(json!({ "codeBlockHighlight": false }));
    let manager = ExtensionManager::with_core(vec![starter]).map_err(|e| e.to_string())?;
    let schema: Schema = manager.schema().clone();
    let format = rich_format();
    let doc = format.parse(&schema, source).map_err(|e| e.to_string())?;
    let baseline_lossy = format
        .serialize(&doc)
        .map(|out| out != source)
        .unwrap_or(true);
    let mut plugins = markdown(MarkdownOptions::default());
    plugins.extend(manager.plugins());
    let state = EditorState::create(EditorStateConfig::new(schema).doc(doc).plugins(plugins))
        .map_err(|e| e.to_string())?;
    let node_views = NodeViews::new().with("image", Arc::new(SafeImageView));
    Ok((EditorSession::new(state, node_views), baseline_lossy))
}

fn toolbar_toggle(
    label: String,
    active: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(bool) + 'static,
) -> nsh_base::ToggleElement {
    let child_label = label.clone();
    nsh_base::toggle()
        .pressed(active)
        .disabled(disabled)
        .accessibility_label(label)
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if active() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if active() {
                theme().primary.opacity(0.14)
            } else {
                theme().background
            }
        })
        .hover(move |s| s.bg(move || theme().accent))
        .on_change(move |next: &bool| on_change(*next))
        .child(
            text(child_label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active() {
                        theme().primary
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn toolbar_row(doc: Document) -> impl IntoElement {
    nsh_base::toolbar()
        .accessibility_label(nsh_core::t!("ns_editor_toolbar"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .w_full()
        .min_w(px(0.0))
        .child(when(
            move || is_markdown_path(&doc.path.get()),
            move || {
                nsh_base::toggle_group()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(toolbar_toggle(
                        nsh_core::t!("ns_editor_source"),
                        move || doc.rich.with(Option::is_none),
                        move || doc.locked(),
                        move |next| {
                            if next {
                                doc.switch_to_source();
                            }
                        },
                    ))
                    .child(toolbar_toggle(
                        nsh_core::t!("ns_editor_rich"),
                        move || doc.rich.with(Option::is_some),
                        move || doc.locked() || !is_markdown_path(&doc.path.get()),
                        move |next| {
                            if next {
                                doc.enter_rich();
                            }
                        },
                    ))
            },
        ))
        .child(toolbar_toggle(
            nsh_core::t!("ns_editor_wrap"),
            move || doc.soft_wrap.get(),
            move || doc.saving.get() || doc.discard.get(),
            move |next| doc.soft_wrap.set(next),
        ))
        .child(toolbar_toggle(
            nsh_core::t!("ns_editor_line_numbers"),
            move || doc.line_numbers.get(),
            move || doc.saving.get() || doc.discard.get(),
            move |next| doc.line_numbers.set(next),
        ))
        .child(when(
            move || doc.rich.with(Option::is_some),
            || hint(nsh_core::t!("ns_editor_rich_hint")),
        ))
}

fn source_view(doc: Document) -> impl IntoElement {
    nsh_base::editor()
        .w_full()
        .h_full()
        // NSH 按路径识别文件名和扩展名，未知类型回退到纯文本。
        .language(move || SharedString::from(doc.path.get()))
        .auto_focus(true)
        .line_numbers(move || doc.line_numbers.get())
        .soft_wrap(move || doc.soft_wrap.get())
        .read_only(move || doc.saving.get() || doc.discard.get())
        .value(move || doc.draft.get())
        .on_change(move |c: &nsh_base::EditorChange| {
            doc.draft.set(c.value.clone());
        })
}

fn rich_view(doc: Document) -> impl IntoElement {
    let session = doc
        .rich
        .with_untracked(|session| session.as_ref().cloned())
        .expect("rich editor session");
    let key = SharedString::from(format!("rich-{}", doc.rich_gen.get_untracked()));
    rich_editor()
        .key(key)
        .editor(session)
        .auto_focus(true)
        .editable(move || !doc.locked())
        .on_change(move |_: &RichEditorChange| doc.refresh_rich_dirty())
        .w_full()
        .h_full()
}

fn conversion_panel(doc: Document, state: Files) -> impl IntoElement {
    let confirm = doc
        .rich_confirm
        .with_untracked(|c| c.as_ref().cloned())
        .unwrap_or_else(|| Rc::new(Conversion::default()));
    let message = if !confirm.losses.is_empty() {
        nsh_core::t!("ns_editor_convert_lossy", items = confirm.losses.join(", "))
    } else if confirm.baseline_lossy {
        nsh_core::t!("ns_editor_convert_baseline_lossy")
    } else {
        nsh_core::t!("ns_editor_convert_normalize")
    };
    view()
        .flex_col()
        .gap(px(8.0))
        .child(inline_alert(message, || Tone::Warning))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .justify_end()
                .child(button_secondary(
                    nsh_core::t!("ns_editor_convert_cancel"),
                    move || doc.rich_confirm.set(None),
                ))
                .child(button_primary_state(
                    nsh_core::t!("ns_editor_convert_confirm"),
                    move || doc.saving.get(),
                    move || doc.confirm_conversion(state.clone()),
                )),
        )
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
                    st.editor.request_save(state);
                }
            },
        );
    });
    when(
        move || doc.path.with(|s| !s.is_empty()),
        move || {
            let save = state.clone();
            let discard = state.clone();
            let conversion = state.clone();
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
                .child(toolbar_row(doc))
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_hidden()
                        .rounded(move || theme().radius)
                        .border_1()
                        .border_color(move || theme().border)
                        .child(when(
                            move || doc.rich.with(Option::is_none),
                            move || source_view(doc),
                        ))
                        .child(when(
                            move || doc.rich.with(Option::is_some),
                            move || rich_view(doc),
                        )),
                )
                .child(when(
                    move || doc.rich_confirm.with(Option::is_some),
                    move || conversion_panel(doc, conversion.clone()),
                ))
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
                                move || {
                                    doc.saving.get()
                                        || !doc.dirty()
                                        || doc.rich_confirm.with(Option::is_some)
                                },
                                move || doc.request_save(st.clone()),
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

    #[test]
    fn markdown_extensions_are_detected_case_insensitively() {
        assert!(is_markdown_path("/srv/README.md"));
        assert!(is_markdown_path("C:\\docs\\Note.MARKDOWN"));
        assert!(is_markdown_path("notes.md"));
        assert!(!is_markdown_path("/srv/README.mdx"));
        assert!(!is_markdown_path("/srv/README"));
        assert!(!is_markdown_path("/srv/md"));
    }

    #[test]
    fn toggling_rich_without_edits_never_normalizes_source() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            let source = "*  item\n\n\n#  Heading  \n";
            doc.path.set("/srv/note.md".into());
            doc.original.set(SharedString::from(source));
            doc.draft.set(SharedString::from(source));

            doc.enter_rich();
            assert!(doc.rich.with_untracked(Option::is_some));
            assert_eq!(doc.draft.get_untracked().as_ref(), source);
            assert!(!doc.dirty());

            doc.switch_to_source();
            assert!(doc.rich.with_untracked(Option::is_none));
            assert!(doc.rich_confirm.with_untracked(Option::is_none));
            assert_eq!(doc.draft.get_untracked().as_ref(), source);
            assert_eq!(doc.original.get_untracked().as_ref(), source);
            assert!(!doc.dirty());
        });
    }

    #[test]
    fn view_toggles_keep_draft_and_dirty_state() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            doc.path.set("/srv/note.md".into());
            doc.original.set(SharedString::from("hi\n"));
            doc.draft.set(SharedString::from("hi\n"));

            doc.soft_wrap.set(true);
            doc.line_numbers.set(false);
            assert!(doc.soft_wrap.get_untracked());
            assert!(!doc.line_numbers.get_untracked());
            assert_eq!(doc.draft.get_untracked().as_ref(), "hi\n");
            assert!(!doc.dirty());
        });
    }

    #[test]
    fn rich_edits_require_consent_before_source_is_rewritten() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            let source = "# Title\n\nbody\n";
            doc.path.set("/srv/note.md".into());
            doc.original.set(SharedString::from(source));
            doc.draft.set(SharedString::from(source));
            doc.enter_rich();

            let session = doc
                .rich
                .with_untracked(|r| r.as_ref().cloned())
                .expect("rich session");
            let current = session.state();
            let mut tr = current.tr();
            tr.insert_text(" more", None, None);
            session.dispatch(tr).unwrap();
            doc.refresh_rich_dirty();
            assert!(doc.dirty());
            assert_eq!(doc.draft.get_untracked().as_ref(), source);

            doc.switch_to_source();
            assert!(doc.rich.with_untracked(Option::is_some));
            let prompt = doc
                .rich_confirm
                .with_untracked(|c| c.as_ref().cloned())
                .expect("conversion prompt");
            assert_eq!(prompt.action, ConvertAction::ToSource);
            assert_eq!(doc.draft.get_untracked().as_ref(), source);

            // Cancel keeps the rich draft and leaves the source untouched.
            doc.rich_confirm.set(None);
            assert!(doc.rich.with_untracked(Option::is_some));
            assert_eq!(doc.draft.get_untracked().as_ref(), source);

            doc.switch_to_source();
            assert!(doc.rich_confirm.with_untracked(Option::is_some));
            doc.confirm_conversion(state.clone());
            assert!(doc.rich.with_untracked(Option::is_none));
            assert!(doc.rich_confirm.with_untracked(Option::is_none));
            assert!(doc.draft.get_untracked().contains("more"));
            assert_ne!(doc.draft.get_untracked().as_ref(), source);
            assert_eq!(doc.original.get_untracked().as_ref(), source);
            assert!(doc.dirty());
        });
    }

    #[test]
    fn lossy_rich_formatting_requires_explicit_consent() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            doc.path.set("/srv/note.md".into());
            doc.original.set(SharedString::from("hello\n"));
            doc.draft.set(SharedString::from("hello\n"));
            doc.enter_rich();

            let session = doc
                .rich
                .with_untracked(|r| r.as_ref().cloned())
                .expect("rich session");
            let current = session.state();
            let underline = current
                .schema()
                .mark_type("underline")
                .expect("underline mark")
                .create(None)
                .unwrap();
            let mut tr = current.tr();
            tr.add_mark(1, 6, underline).unwrap();
            session.dispatch(tr).unwrap();
            doc.refresh_rich_dirty();

            doc.switch_to_source();
            let prompt = doc
                .rich_confirm
                .with_untracked(|c| c.as_ref().cloned())
                .expect("conversion prompt");
            assert!(prompt.losses.iter().any(|name| name == "underline"));
            assert_eq!(doc.draft.get_untracked().as_ref(), "hello\n");
            assert!(doc.rich.with_untracked(Option::is_some));
        });
    }

    #[test]
    fn saving_rich_edits_requires_conversion_consent() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            doc.path.set("/srv/note.md".into());
            doc.original.set(SharedString::from("body\n"));
            doc.draft.set(SharedString::from("body\n"));
            doc.enter_rich();

            let session = doc
                .rich
                .with_untracked(|r| r.as_ref().cloned())
                .expect("rich session");
            let current = session.state();
            let mut tr = current.tr();
            tr.insert_text("x", None, None);
            session.dispatch(tr).unwrap();
            doc.refresh_rich_dirty();

            doc.request_save(state.clone());
            assert!(!doc.saving.get_untracked());
            let prompt = doc
                .rich_confirm
                .with_untracked(|c| c.as_ref().cloned())
                .expect("conversion prompt");
            assert_eq!(prompt.action, ConvertAction::Save);
            assert_eq!(doc.draft.get_untracked().as_ref(), "body\n");

            doc.rich_confirm.set(None);
            assert!(doc.rich.with_untracked(Option::is_some));
            assert_eq!(doc.draft.get_untracked().as_ref(), "body\n");
        });
    }

    #[test]
    fn rich_edits_keep_discard_confirmation_and_pending_open() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            doc.path.set("/srv/a.md".into());
            doc.original.set(SharedString::from("a\n"));
            doc.draft.set(SharedString::from("a\n"));
            doc.enter_rich();

            let session = doc
                .rich
                .with_untracked(|r| r.as_ref().cloned())
                .expect("rich session");
            let current = session.state();
            let mut tr = current.tr();
            tr.insert_text("b", None, None);
            session.dispatch(tr).unwrap();
            doc.refresh_rich_dirty();
            assert!(doc.dirty());

            open(state.clone(), "/srv/b.md".into());
            assert_eq!(doc.path.get_untracked(), "/srv/a.md");
            assert!(doc.discard.get_untracked());
            assert!(
                doc.pending_open
                    .with_untracked(|p| p.as_deref() == Some("/srv/b.md"))
            );
            assert!(doc.rich.with_untracked(Option::is_some));

            doc.pending_open.set(None);
            doc.discard.set(false);
            assert!(doc.dirty());

            doc.close();
            assert!(doc.rich.with_untracked(Option::is_none));
            assert!(!doc.dirty());
            assert!(doc.draft.get_untracked().is_empty());
        });
    }

    #[test]
    fn close_and_load_invalidate_inflight_responses_and_rich_state() {
        crate::with_page_owner(|| {
            let state = FilesState::new();
            let doc = state.editor;
            doc.path.set("/srv/note.md".into());
            doc.original.set(SharedString::from("hi\n"));
            doc.draft.set(SharedString::from("hi\n"));
            doc.enter_rich();
            assert!(doc.rich.with_untracked(Option::is_some));

            let seq = doc.seq.get_untracked();
            doc.close();
            assert!(!doc.accepts(seq));
            assert!(doc.rich.with_untracked(Option::is_none));
            assert!(doc.draft.get_untracked().is_empty());

            let next = doc.begin_load();
            assert!(doc.accepts(next));
            assert!(!doc.accepts(seq));
        });
    }

    #[test]
    fn rich_session_keeps_images_behind_a_non_loading_node_view() {
        let source = "![alt](https://example.com/remote.png)\n";
        let (session, _) = build_rich_session(source).expect("rich session");
        assert!(session.node_views().get("image").is_some());
        let doc = session.state().doc().clone();
        let mut found = false;
        doc.descendants(&mut |node, _, _, _| {
            if node.ty().name() == "image" {
                found = true;
                assert_eq!(
                    node.attrs().get("src").and_then(Value::as_str),
                    Some("https://example.com/remote.png")
                );
            }
            true
        });
        assert!(found);
        let out = rich_format().serialize(&doc).unwrap();
        assert!(out.contains("https://example.com/remote.png"));
    }
}
