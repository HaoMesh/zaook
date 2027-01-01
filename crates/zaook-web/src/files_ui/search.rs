use super::*;
use crate::icons::{Icon, file_icon, file_kind, ui_icon};
use crate::monitor::fmt_bytes;

#[derive(Deserialize, Clone, PartialEq)]
struct Found {
    name: String,
    path: String,
    kind: String,
    size: u64,
    mtime_ms: i64,
}

#[derive(Deserialize)]
struct FindResult {
    items: Vec<Found>,
    truncated: bool,
    scanned: u64,
    elapsed_ms: u64,
}

#[derive(Clone, Copy)]
pub(super) struct SearchState {
    open: Signal<bool>,
    root: Signal<String>,
    query: Signal<String>,
    kind: Signal<u8>,
    busy: Signal<bool>,
    items: Signal<Vec<Rc<Found>>>,
    note: Signal<Option<String>>,
    error: Signal<Option<String>>,
    searched: Signal<bool>,
    seq: Signal<u64>,
}

impl SearchState {
    pub(super) fn is_open(self) -> bool {
        self.open.get_untracked()
    }

    pub(super) fn new() -> Self {
        Self {
            open: signal(false),
            root: signal(String::new()),
            query: signal(String::new()),
            kind: signal(0),
            busy: signal(false),
            items: signal(Vec::new()),
            note: signal(None),
            error: signal(None),
            searched: signal(false),
            seq: signal(0),
        }
    }
}

fn parent_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((head, _)) => head.to_string(),
        None => "/".to_string(),
    }
}

pub(super) fn open(state: &Files) {
    let search = state.search;
    search.root.set(state.current().path());
    search.items.set(Vec::new());
    search.note.set(None);
    search.error.set(None);
    search.searched.set(false);
    search.open.set(true);
}

fn close(state: &Files) {
    state.search.open.set(false);
    state.search.seq.update(|v| *v = v.wrapping_add(1));
    state.search.busy.set(false);
}

fn run(state: Files) {
    let search = state.search;
    let q = search.query.get_untracked().trim().to_string();
    let root = search.root.get_untracked().trim().to_string();
    let root = if root.is_empty() {
        "/".to_string()
    } else {
        root
    };
    if q.is_empty() {
        search
            .error
            .set(Some(nsh_core::t!("files_ui.find_need_query")));
        return;
    }
    if !root.starts_with('/') {
        search
            .error
            .set(Some(nsh_core::t!("files_ui.find_root_invalid")));
        return;
    }
    let seq = search.seq.get_untracked().wrapping_add(1);
    search.seq.set(seq);
    search.busy.set(true);
    search.error.set(None);
    search.note.set(None);
    search.searched.set(true);
    let kind = match search.kind.get_untracked() {
        1 => "file",
        2 => "dir",
        _ => "all",
    };
    let endpoint = format!(
        "find?root={}&q={}&kind={}&limit=200",
        encode(&root),
        encode(&q),
        kind
    );
    crate::spawn_root(state.owner, async move {
        let result = request::<FindResult>("GET", &endpoint, None).await;
        apply_search_result(search, seq, result);
    });
}

/// 失败时清空结果并只渲染错误态；过期序号的迟到响应直接丢弃。
fn apply_search_result(search: SearchState, seq: u64, result: Result<FindResult, String>) {
    if search.seq.get_untracked() != seq {
        return;
    }
    match result {
        Ok(res) => {
            let count = res.items.len();
            let note = if res.truncated {
                nsh_core::t!(
                    "files_ui.find_truncated",
                    count = count,
                    scanned = res.scanned,
                    ms = res.elapsed_ms
                )
            } else {
                nsh_core::t!(
                    "files_ui.find_done",
                    count = count,
                    scanned = res.scanned,
                    ms = res.elapsed_ms
                )
            };
            search.error.set(None);
            search
                .items
                .set(res.items.into_iter().map(Rc::new).collect());
            search.note.set(Some(note));
        }
        Err(e) => {
            search.items.set(Vec::new());
            search.error.set(Some(e));
        }
    }
    search.busy.set(false);
}

/// 空结果提示与错误态互斥。
fn shows_empty_results(search: SearchState) -> bool {
    search.searched.get()
        && !search.busy.get()
        && search.error.with(Option::is_none)
        && search.items.with(Vec::is_empty)
}

fn reveal(state: Files, found: Rc<Found>) {
    close(&state);
    state.analysis.set(false);
    let pane = state.current();
    if found.kind == "dir" {
        pane.go(found.path.clone());
    } else {
        let parent = parent_of(&found.path);
        pane.reveal(parent, Some(found.path.clone()));
    }
}

pub(super) fn overlay(state: Files) -> impl IntoElement {
    let search = state.search;
    when(
        move || search.open.get(),
        move || {
            let state = state.clone();
            let close_state = state.clone();
            let run_state = state.clone();
            let run_click = state.clone();
            let close_panel = state.clone();
            let root = search.root;
            let kind_sig = search.kind;
            let kind_all = state.clone();
            let kind_file = state.clone();
            let kind_dir = state.clone();
            let root_submit = state.clone();
            let panel = card()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .h(move || px((window().height.0 - 120.0).clamp(300.0, 620.0)))
                .flex_col()
                .child(
                    row()
                        .w_full()
                        .flex_none()
                        .items_center()
                        .gap(px(8.0))
                        .child(ui_icon(Icon::Search, 16.0).text_color(move || theme().primary))
                        .child(
                            text(nsh_core::t!("files_ui.global_search"))
                                .flex_1()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(button_secondary(
                            nsh_core::t!("files_ui.close"),
                            move || close(&close_panel),
                        )),
                )
                .child(
                    row()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_none()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                text_field(
                                    nsh_core::t!("files_ui.find_placeholder"),
                                    search.query,
                                    move |v| search.query.set(v),
                                )
                                .on_submit(move |_: &str| run(run_click.clone())),
                            ),
                        )
                        .child(button_primary_state(
                            move || {
                                if search.busy.get() {
                                    nsh_core::t!("files_ui.working")
                                } else {
                                    nsh_core::t!("files_ui.search")
                                }
                            },
                            move || search.busy.get(),
                            move || run(run_state.clone()),
                        )),
                )
                .child(
                    row()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_none()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            view().flex_1().min_w(px(140.0)).child(
                                text_field(nsh_core::t!("files_ui.find_root"), root, move |v| {
                                    root.set(v)
                                })
                                .h(px(32.0))
                                .on_submit(move |_: &str| run(root_submit.clone())),
                            ),
                        )
                        .child(filter_chip(
                            nsh_core::t!("files_ui.find_kind_all"),
                            move || kind_sig.get() == 0,
                            move || kind_all.search.kind.set(0),
                        ))
                        .child(filter_chip(
                            nsh_core::t!("files_ui.find_kind_file"),
                            move || kind_sig.get() == 1,
                            move || kind_file.search.kind.set(1),
                        ))
                        .child(filter_chip(
                            nsh_core::t!("files_ui.find_kind_dir"),
                            move || kind_sig.get() == 2,
                            move || kind_dir.search.kind.set(2),
                        )),
                )
                .child(hint(nsh_core::t!("files_ui.find_hint")))
                .child(when(
                    move || search.note.with(Option::is_some),
                    move || hint(move || search.note.get().unwrap_or_default()),
                ))
                .child(errors(search.error))
                .child({
                    let retry_state = state.clone();
                    when(
                        move || search.error.with(Option::is_some) && !search.busy.get(),
                        move || {
                            let retry_state = retry_state.clone();
                            row()
                                .gap(px(6.0))
                                .child(button_secondary(nsh_core::t!("common.retry"), move || {
                                    run(retry_state.clone())
                                }))
                        },
                    )
                })
                .child(
                    scroll().flex_1().min_h(px(0.0)).child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(2.0))
                            .child(when(
                                move || !search.searched.get() && !search.busy.get(),
                                move || {
                                    crate::ui_layout::empty_state(
                                        nsh_core::t!("files_ui.global_search"),
                                        Some(nsh_core::t!("system3_files_find_idle")),
                                        None,
                                    )
                                },
                            ))
                            .child(when(
                                move || shows_empty_results(search),
                                move || {
                                    crate::ui_layout::empty_state(
                                        nsh_core::t!("files_ui.find_empty"),
                                        Some(nsh_core::t!("system3_files_find_empty")),
                                        Some(
                                            button_secondary(
                                                nsh_core::t!("files_ui.clear"),
                                                move || search.query.set(String::new()),
                                            )
                                            .into_element(),
                                        ),
                                    )
                                },
                            ))
                            .child(each(
                                move || search.items.get(),
                                |found: &Rc<Found>| found.path.clone(),
                                move |item, _| {
                                    let row_state = state.clone();
                                    let found = item.get_untracked();
                                    let name = found.name.clone();
                                    let path = found.path.clone();
                                    let is_dir = found.kind == "dir";
                                    let kind_label =
                                        file_kind(&name, if is_dir { "dir" } else { "file" })
                                            .label();
                                    row()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .px(px(8.0))
                                        .py(px(6.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(move || theme().accent))
                                        .on_press(move || reveal(row_state.clone(), found.clone()))
                                        .child(file_icon(
                                            &name,
                                            if is_dir { "dir" } else { "file" },
                                            16.0,
                                        ))
                                        .child(status_badge(kind_label, || Tone::Info))
                                        .child(
                                            view()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex_col()
                                                .gap(px(1.0))
                                                .child(
                                                    text(name.clone())
                                                        .w_full()
                                                        .truncate()
                                                        .text_size(px(12.5))
                                                        .text_color(move || theme().foreground)
                                                        .tooltip(text_tooltip(name)),
                                                )
                                                .child(
                                                    text(path.clone())
                                                        .w_full()
                                                        .truncate()
                                                        .text_size(px(11.0))
                                                        .text_color(move || {
                                                            theme().muted_foreground
                                                        })
                                                        .tooltip(text_tooltip(path)),
                                                ),
                                        )
                                        .child(
                                            text(move || {
                                                if is_dir {
                                                    nsh_core::t!("files_ui.dash")
                                                } else {
                                                    fmt_bytes(item.get_untracked().size)
                                                }
                                            })
                                            .flex_none()
                                            .text_size(px(11.5))
                                            .text_color(move || theme().muted_foreground),
                                        )
                                        .child(
                                            text(move || {
                                                super::panes::local_time(
                                                    item.get_untracked().mtime_ms,
                                                )
                                            })
                                            .flex_none()
                                            .text_size(px(11.5))
                                            .text_color(move || theme().muted_foreground),
                                        )
                                },
                            )),
                    ),
                );
            modal(720.0, panel, move || close(&close_state))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_error_excludes_empty_state() {
        crate::with_page_owner(|| {
            let search = SearchState::new();
            let stale = search.seq.get_untracked().wrapping_add(1);
            let current = stale.wrapping_add(1);
            search.seq.set(current);
            search.searched.set(true);
            search.busy.set(true);

            apply_search_result(search, stale, Err("stale failure".into()));
            assert_eq!(search.error.get_untracked(), None);
            assert!(search.busy.get_untracked());

            apply_search_result(search, current, Err("network down".into()));
            assert_eq!(
                search.error.get_untracked().as_deref(),
                Some("network down")
            );
            assert!(search.items.with(Vec::is_empty));
            assert!(!shows_empty_results(search));
            assert!(!search.busy.get_untracked());

            apply_search_result(
                search,
                current,
                Ok(FindResult {
                    items: Vec::new(),
                    truncated: false,
                    scanned: 0,
                    elapsed_ms: 1,
                }),
            );
            assert_eq!(search.error.get_untracked(), None);
            assert!(shows_empty_results(search));
        });
    }
}
