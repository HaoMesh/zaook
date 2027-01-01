use super::*;
use crate::icons::{Icon, ui_icon};

#[derive(PartialEq)]
pub(crate) struct Row {
    path: String,
    old: String,
    name: Signal<String>,
}

#[derive(PartialEq)]
pub(crate) struct BatchRename {
    rows: Vec<Rc<Row>>,
    error: Signal<Option<String>>,
    saving: Signal<bool>,
}

#[derive(Deserialize)]
struct Renamed {
    renamed: usize,
}

pub(super) fn open(state: &Files) {
    let marked = state.current().marked.get_untracked();
    if marked.is_empty() {
        return;
    }
    let rows = marked
        .into_iter()
        .map(|path| {
            let old = path.rsplit('/').next().unwrap_or_default().to_string();
            Rc::new(Row {
                path,
                name: signal(old.clone()),
                old,
            })
        })
        .collect();
    state.batch_rename.set(Some(Rc::new(BatchRename {
        rows,
        error: signal(None),
        saving: signal(false),
    })));
}

fn invalid_char(name: &str) -> bool {
    name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\0'])
}

fn submit(state: Files, batch: Rc<BatchRename>) {
    if batch.saving.get_untracked() {
        return;
    }
    let mut items = Vec::new();
    for row in &batch.rows {
        let name = row.name.get_untracked();
        if invalid_char(&name) {
            batch
                .error
                .set(Some(nsh_core::t!("files_ui.batch_name_invalid")));
            return;
        }
        if name != row.old {
            items.push(json!({"path": row.path, "name": name}));
        }
    }
    if items.is_empty() {
        state.batch_rename.set(None);
        return;
    }
    batch.saving.set(true);
    batch.error.set(None);
    crate::spawn_root(state.owner, async move {
        let body = json!({"items": items, "confirm": true});
        match request::<Renamed>("POST", "batch-rename", Some(&body)).await {
            Ok(result) => {
                state.batch_rename.set(None);
                state.current().clear_marked();
                state.notice.set(Some((
                    Tone::Success,
                    nsh_core::t!("files_ui.batch_renamed", count = result.renamed),
                )));
                state.refresh();
            }
            Err(e) => {
                batch.error.set(Some(e));
                batch.saving.set(false);
                state.refresh();
            }
        }
    });
}

pub(super) fn dialog(state: Files) -> impl IntoElement {
    let batch_sig = state.batch_rename;
    let close_state = state.clone();
    dynamic(move || {
        batch_sig.get().map(|batch| {
            let rows_sig = signal(batch.rows.clone());
            let rows_check = batch.rows.clone();
            let valid = computed(move || {
                let mut changed = 0usize;
                let mut seen = std::collections::HashSet::new();
                for row in &rows_check {
                    let name = row.name.get();
                    if invalid_char(&name) || !seen.insert(name.clone()) {
                        return false;
                    }
                    if name != row.old {
                        changed += 1;
                    }
                }
                changed > 0
            });
            let saving = batch.saving;
            let submit_state = state.clone();
            let submit_batch = batch.clone();
            let cancel_state = state.clone();
            let title = nsh_core::t!("files_ui.batch_rename_title", count = batch.rows.len());
            let body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(hint(nsh_core::t!("files_ui.batch_rename_hint")))
                .child(
                    scroll().h(px(320.0)).w_full().child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(6.0))
                            .child(each(
                                move || rows_sig.get(),
                                |row: &Rc<Row>| row.path.clone(),
                                move |item, _| {
                                    let current = item.get_untracked().name;
                                    let old = item.get_untracked().old.clone();
                                    row()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            text(old.clone())
                                                .w(px(190.0))
                                                .flex_none()
                                                .truncate()
                                                .text_size(px(12.0))
                                                .text_color(move || theme().muted_foreground)
                                                .tooltip(text_tooltip(old)),
                                        )
                                        .child(
                                            ui_icon(Icon::ArrowRight, 12.0)
                                                .text_color(move || theme().muted_foreground),
                                        )
                                        .child(
                                            view().flex_1().min_w(px(0.0)).child(
                                                text_field(
                                                    nsh_core::t!("files_ui.new_name"),
                                                    current,
                                                    move |value| current.set(value),
                                                )
                                                .h(px(32.0)),
                                            ),
                                        )
                                },
                            )),
                    ),
                )
                .child(errors(batch.error));
            let footer = row()
                .w_full()
                .flex_wrap()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary_state(
                    nsh_core::t!("files_ui.cancel"),
                    move || saving.get(),
                    move || {
                        if !saving.get_untracked() {
                            cancel_state.batch_rename.set(None);
                        }
                    },
                ))
                .child(button_primary_state(
                    move || {
                        if saving.get() {
                            nsh_core::t!("files_ui.saving")
                        } else {
                            nsh_core::t!("files_ui.confirm")
                        }
                    },
                    move || saving.get() || !valid.get(),
                    move || submit(submit_state.clone(), submit_batch.clone()),
                ));
            let close_state = close_state.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || {
                let busy = close_state
                    .batch_rename
                    .with_untracked(|b| b.as_ref().is_some_and(|b| b.saving.get_untracked()));
                if !busy {
                    close_state.batch_rename.set(None);
                }
            });
            modal_frame(
                ModalFrame::new(title, 620.0, on_close, body)
                    .badge(nsh_core::t!("dlginfra_badge_batch"), Tone::Warning)
                    .footer(footer),
            )
        })
    })
}
