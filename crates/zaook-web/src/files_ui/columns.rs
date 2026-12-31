use super::panes::{CtxMenu, Entry};
use super::*;
use crate::icons::file_icon;

#[derive(Clone, PartialEq)]
struct ColumnList {
    path: String,
    entries: Vec<Rc<Entry>>,
    loading: bool,
    error: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) struct ColumnsState {
    lists: [Signal<Vec<ColumnList>>; 2],
    hidden: Signal<bool>,
}

impl ColumnsState {
    pub(super) fn new() -> Self {
        Self {
            lists: [signal(Vec::new()), signal(Vec::new())],
            hidden: signal(false),
        }
    }
}

#[derive(Deserialize)]
struct ColumnListing {
    entries: Vec<Entry>,
}

fn chain_of(path: &str) -> Vec<String> {
    let mut out = vec!["/".to_string()];
    let mut current = String::new();
    for part in path.split('/').filter(|s| !s.is_empty()) {
        current.push('/');
        current.push_str(part);
        out.push(current.clone());
    }
    out
}

fn load_column(state: Files, path: String, pane_id: usize) {
    let lists = state.columns.lists[pane_id];
    let show_hidden = state.show_hidden.get_untracked();
    let endpoint = format!(
        "list?path={}&page=1&page_size=200&sort=name&order=asc&q=&ext=&show_hidden={}",
        encode(&path),
        if show_hidden { 1 } else { 0 }
    );
    crate::spawn_root(state.owner, async move {
        match request::<ColumnListing>("GET", &endpoint, None).await {
            Ok(list) => {
                let entries: Vec<Rc<Entry>> = list.entries.into_iter().map(Rc::new).collect();
                lists.update(|cols| {
                    if let Some(col) = cols.iter_mut().find(|c| c.path == path && c.loading) {
                        col.entries = entries;
                        col.error = None;
                        col.loading = false;
                    }
                });
            }
            Err(message) => {
                lists.update(|cols| {
                    if let Some(col) = cols.iter_mut().find(|c| c.path == path && c.loading) {
                        col.error = Some(message);
                        col.loading = false;
                    }
                });
            }
        }
    });
}

fn sync(state: Files, p: Pane) {
    let chain = chain_of(&p.path());
    let lists = state.columns.lists[p.pane_id()];
    let hidden = state.show_hidden.get_untracked();
    let hidden_changed = state.columns.hidden.get_untracked() != hidden;
    if hidden_changed {
        state.columns.hidden.set(hidden);
        lists.set(Vec::new());
    }
    let current = lists.get_untracked();
    let same = chain.len() == current.len()
        && chain
            .iter()
            .zip(current.iter())
            .all(|(path, col)| col.path == *path && !col.loading);
    if same {
        return;
    }
    let mut next: Vec<ColumnList> = Vec::with_capacity(chain.len());
    for (i, path) in chain.iter().enumerate() {
        match current.get(i) {
            Some(col) if col.path == *path => next.push(col.clone()),
            _ => next.push(ColumnList {
                path: path.clone(),
                entries: Vec::new(),
                loading: true,
                error: None,
            }),
        }
    }
    lists.set(next);
    for (i, path) in chain.iter().enumerate() {
        let is_new = current.get(i).is_none_or(|col| col.path != *path);
        if is_new {
            load_column(state.clone(), path.clone(), p.pane_id());
        }
    }
}

pub(super) fn columns_view(state: Files, p: Pane) -> impl IntoElement {
    let st_sync = state.clone();
    effect(move || {
        let _ = p.path();
        let _ = st_sync.show_hidden.get();
        sync(st_sync.clone(), p);
    });
    let lists = state.columns.lists[p.pane_id()];
    scroll()
        .horizontal()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .child(view().h_full().flex_row().items_start().child(each(
            move || lists.get(),
            |col: &ColumnList| col.path.clone(),
            move |col, _| render_column(state.clone(), p, col),
        )))
}

fn render_column(state: Files, p: Pane, col: ReadSignal<ColumnList>) -> impl IntoElement {
    let col_path = col.with(|c| c.path.clone());
    let col_loading = move || col.with(|c| c.loading);
    let col_error = move || col.with(|c| c.error.clone().unwrap_or_default());
    view()
        .w(px(230.0))
        .h_full()
        .flex_none()
        .flex_col()
        .overflow_hidden()
        .border_r_1()
        .border_color(move || theme().border)
        .child(
            scroll().flex_1().min_h(px(0.0)).w_full().child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .py(px(4.0))
                    .child(when(col_loading, || {
                        view()
                            .px(px(10.0))
                            .py(px(8.0))
                            .child(crate::ui_layout::loading_state(nsh_core::t!(
                                "files_ui.loading"
                            )))
                    }))
                    .child(when(
                        move || col.with(|c| c.error.is_some()),
                        move || {
                            view()
                                .px(px(10.0))
                                .py(px(8.0))
                                .child(inline_alert(col_error, || Tone::Danger))
                        },
                    ))
                    .child(each(
                        move || col.get().entries,
                        |e: &Rc<Entry>| e.clone(),
                        move |item, _| render_entry(state.clone(), p, item, col_path.clone()),
                    )),
            ),
        )
}

fn render_entry(
    state: Files,
    p: Pane,
    item: ReadSignal<Rc<Entry>>,
    col_path: String,
) -> impl IntoElement {
    let hover_state = state.clone();
    let open_state = state.clone();
    let ctx_state = state.clone();
    let in_chain = {
        let col_path = col_path.clone();
        move || {
            let cur = p.path();
            if cur == col_path {
                return false;
            }
            let entry = item.get();
            entry.kind == "dir"
                && (cur == entry.path || cur.starts_with(&format!("{}/", entry.path)))
        }
    };
    let selected = move || {
        p.selected
            .with(|sel| sel.as_ref().is_some_and(|s| s.path == item.get().path))
    };
    let drop_hover = move || {
        let path = item.get().path.clone();
        hover_state
            .drop_target
            .with(|t| t.as_deref() == Some(path.as_str()))
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .h(px(28.0))
        .px(px(9.0))
        .bg(move || {
            if drop_hover() {
                theme().primary.opacity(0.18)
            } else if in_chain() || selected() {
                theme().primary.opacity(0.12)
            } else {
                theme().card
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .on_context_menu(move |e: &ContextMenuEvent| {
            let entry = item.get_untracked();
            p.select(entry.clone());
            ctx_state.ctx_sub.set(false);
            ctx_state.ctx.set(Some(Rc::new(CtxMenu {
                x: e.page_position.x.0,
                y: e.page_position.y.0,
                entry,
            })));
        })
        .on_press(move |event: &PressEvent| {
            let entry = item.get_untracked();
            if entry.kind == "dir" {
                p.go(entry.path.clone());
            } else if event.clicks == 2 {
                p.open(&open_state, entry);
            } else {
                p.select(entry);
            }
        })
        .child(item.with(|e| file_icon(&e.name, &e.kind, 15.0)))
        .child(
            text(move || item.get().name.clone())
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.5))
                .text_color(move || theme().foreground)
                .tooltip(text_tooltip(move || item.get().name.clone())),
        )
        .child(
            text(move || {
                let entry = item.get();
                if entry.kind == "dir" {
                    String::new()
                } else {
                    crate::monitor::fmt_bytes(entry.size)
                }
            })
            .flex_none()
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
}
