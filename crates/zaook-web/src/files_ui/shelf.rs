use super::*;
use panes::Entry;

pub(super) fn add(state: &Files, item: Rc<Entry>) {
    state.shelf.update(|paths| {
        if !paths.contains(&item.path) {
            paths.push(item.path.clone());
        }
    });
}

pub(super) fn add_paths(state: &Files, paths: Vec<String>) {
    state.shelf.update(|current| {
        for path in paths {
            if !current.contains(&path) {
                current.push(path);
            }
        }
    });
}

#[cfg(target_arch = "wasm32")]
pub(super) fn download(state: Files, item: Option<Rc<Entry>>) {
    if !state.start() {
        return;
    }
    let (endpoint, body, name) = match item {
        Some(file) => (
            format!("download?path={}", encode(&file.path)),
            None,
            file.name.clone(),
        ),
        None => (
            "archive".into(),
            Some(
                state
                    .shelf
                    .with_untracked(|paths| json!({"paths":paths}).to_string()),
            ),
            "archive.tar.gz".into(),
        ),
    };
    crate::spawn_root(state.owner, async move {
        match browser::download(&endpoint, body, &name).await {
            Ok(()) => state.notice.set(Some((
                Tone::Success,
                nsh_core::t!("files_ui.downloading", name = name),
            ))),
            Err(e) => state.error(e),
        }
        state.busy.set(false);
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn download(state: Files, _: Option<Rc<Entry>>) {
    state.error(nsh_core::t!("files_ui.browser_only"));
}

fn transfer_button(state: Files, moving: bool) -> nsh_base::ButtonElement {
    let st = state.clone();
    let label = if moving {
        nsh_core::t!("files_ui.move_here")
    } else {
        nsh_core::t!("files_ui.copy_here")
    };
    let shelf = state.shelf;
    let busy = state.busy;
    button_secondary_state(
        label,
        move || busy.get() || shelf.with(Vec::is_empty),
        move || {
            actions::transfer_to(
                &st,
                shelf.get_untracked(),
                st.current().path(),
                moving,
                true,
            );
        },
    )
    .h(px(26.0))
    .px(px(8.0))
}

pub(super) fn bar(state: Files) -> View {
    let FilesState { shelf, busy, .. } = *state;
    let dest_path = state.clone();
    let dest_tip = state.clone();
    let archive = state.clone();
    let delete = state.clone();
    let clear = state.clone();
    let shelf_path = state.clone();
    let shelf_path2 = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_none()
        .flex_col()
        .gap(px(4.0))
        .px(px(10.0))
        .py(px(7.0))
        .border_t_1()
        .border_color(move || theme().border)
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .gap(px(5.0))
                .child(
                    text(move || nsh_core::t!("files_ui.shelf", count = shelf.with(Vec::len)))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(when(
                    move || shelf.with(Vec::is_empty),
                    || hint(nsh_core::t!("files_ui.shelf_hint")),
                ))
                .child(
                    text(move || {
                        nsh_core::t!("files_ui.destination", path = dest_path.current().path())
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground)
                    .tooltip(text_tooltip(move || {
                        SharedString::from(nsh_core::t!(
                            "files_ui.destination",
                            path = dest_tip.current().path()
                        ))
                    })),
                )
                .child(when(
                    move || !shelf.with(Vec::is_empty),
                    move || transfer_button(shelf_path.clone(), false),
                ))
                .child(when(
                    move || !shelf.with(Vec::is_empty),
                    move || transfer_button(shelf_path2.clone(), true),
                ))
                .child(when(
                    move || !shelf.with(Vec::is_empty),
                    move || {
                        let archive = archive.clone();
                        button_secondary_state(
                            nsh_core::t!("files_ui.archive"),
                            move || busy.get() || shelf.with(Vec::is_empty),
                            move || {
                                download(archive.clone(), None);
                            },
                        )
                        .h(px(26.0))
                        .px(px(8.0))
                    },
                ))
                .child(when(
                    move || !shelf.with(Vec::is_empty),
                    move || {
                        let delete = delete.clone();
                        button_danger_outline(
                            nsh_core::t!("files_ui.batch_delete"),
                            move || busy.get() || shelf.with(Vec::is_empty),
                            move || {
                                actions::plan(delete.clone(), shelf.get_untracked());
                            },
                        )
                        .h(px(26.0))
                        .px(px(8.0))
                    },
                ))
                .child(when(
                    move || !shelf.with(Vec::is_empty),
                    move || {
                        let clear = clear.clone();
                        button_secondary_state(
                            nsh_core::t!("files_ui.clear"),
                            move || busy.get(),
                            move || {
                                clear.shelf.set(Vec::new());
                            },
                        )
                        .h(px(26.0))
                        .px(px(8.0))
                    },
                )),
        )
        .child(when(
            move || !shelf.with(Vec::is_empty),
            move || {
                scroll().w_full().min_w(px(0.0)).max_h(px(96.0)).child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(2.0))
                        .child(each(
                            shelf,
                            |path: &String| path.clone(),
                            move |item, _| {
                                row()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .px(px(4.0))
                                    .child(
                                        text(move || item.get())
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_size(px(11.5))
                                            .text_color(move || theme().muted_foreground)
                                            .tooltip(text_tooltip(move || item.get())),
                                    )
                                    .child(
                                        button_secondary_state(
                                            nsh_core::t!("files_ui.remove"),
                                            || false,
                                            move || {
                                                let path = item.get_untracked();
                                                shelf.update(|paths| paths.retain(|p| p != &path));
                                            },
                                        )
                                        .h(px(22.0))
                                        .px(px(7.0)),
                                    )
                            },
                        )),
                )
            },
        ))
}
