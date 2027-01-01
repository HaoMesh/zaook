use super::*;
use nsh_base::{menu, menu_item, menu_separator};
use panes::Entry;

#[derive(PartialEq)]
pub(super) enum Action {
    Ancestors(usize, Vec<String>),
    Mkdir(String),
    NewFile(String),
    Rename(String),
    Chmod(String, String),
    Transfer {
        sources: Vec<String>,
        dest: String,
        moving: bool,
    },
    Quarantine(cleanup::Operation),
    Delete(Vec<Value>),
    Extract(String),
}

impl Action {
    fn title(&self) -> String {
        match self {
            Self::Ancestors(..) => nsh_core::t!("files_ui.ancestors"),
            Self::Mkdir(_) => nsh_core::t!("files_ui.mkdir"),
            Self::NewFile(_) => nsh_core::t!("files_ui.new_file"),
            Self::Rename(_) => nsh_core::t!("files_ui.rename"),
            Self::Chmod(..) => nsh_core::t!("files_ui.chmod"),
            Self::Transfer { moving: true, .. } => nsh_core::t!("files_ui.move"),
            Self::Transfer { .. } => nsh_core::t!("files_ui.copy"),
            Self::Quarantine(op) => op.title(),
            Self::Delete(_) => nsh_core::t!("files_ui.delete_confirm"),
            Self::Extract(_) => nsh_core::t!("files_ui.extract"),
        }
    }
}

use crate::process_ui::danger_confirm_button;
use crate::ui::{ModalFrame, modal_frame};

fn sep() -> impl IntoElement {
    view()
        .w(px(7.0))
        .h(px(20.0))
        .flex_row()
        .items_center()
        .justify_center()
        .child(view().w(px(1.0)).h(px(16.0)).bg(move || theme().border))
}

fn copy_across(st: &Files, e: Rc<Entry>) {
    let dest = st.panes[1 - st.focus.get_untracked()].path();
    transfer_to(st, vec![e.path.clone()], dest, false, e.kind != "file");
}

fn move_across(st: &Files, e: Rc<Entry>) {
    let dest = st.panes[1 - st.focus.get_untracked()].path();
    transfer_to(st, vec![e.path.clone()], dest, true, e.kind != "file");
}

fn selection_press(state: &Files, p: Pane, press: fn(&Files, Rc<Entry>)) -> impl Fn() + 'static {
    let st = state.clone();
    move || {
        p.focus_pane();
        if let Some(e) = st.current().selected.get_untracked() {
            press(&st, e);
        }
    }
}

fn selection_menu_item(label: String, danger: bool, press: impl Fn() + 'static) -> AnyElement {
    menu_item()
        .destructive(danger)
        .app_class(if danger {
            panes::MENU_ITEM_DANGER_CLASS
        } else {
            panes::MENU_ITEM_CLASS
        })
        .on_select(press)
        .child(text(label).text_size(px(12.0)).text_color(move || {
            if danger {
                theme().destructive
            } else {
                theme().popover_foreground
            }
        }))
        .into_element()
}

// 选中项相关操作收拢到一个原生菜单，工具栏宽度不再随选中状态变化。
fn selection_menu(state: &Files, p: Pane) -> impl IntoElement {
    let st_items = state.clone();
    let busy = state.busy;
    let focus = state.focus;
    let selected = state.panes.map(|pane| pane.selected);
    // `icon_button` requires a Copy predicate: only Copy signals are captured.
    let disabled = move || busy.get() || selected[focus.get()].with(Option::is_none);
    menu()
        .popup_class(panes::MENU_POPUP_CLASS)
        .backdrop_class("bg-foreground/30")
        .margin(px(8.0))
        .trigger(
            icon_button(
                Icon::Sliders,
                nsh_core::t!("files_ui.more_actions"),
                || false,
                disabled,
                || {},
            )
            .disabled(disabled),
        )
        .child(dynamic(move || {
            let st = st_items.clone();
            let Some(entry) = st.current().selected.get() else {
                return view().flex_col().w_full().into_element();
            };
            let is_file = entry.kind == "file";
            let is_archive = is_file && is_archive_path(&entry.path);
            let dual = st.dual.get();
            let act = |press: fn(&Files, Rc<Entry>)| selection_press(&st, p, press);
            let mut items: Vec<AnyElement> = Vec::new();
            items.push(selection_menu_item(
                nsh_core::t!("files_ui.rename"),
                false,
                act(|st, e| {
                    st.action.set(Some(Rc::new(Action::Rename(e.path.clone()))));
                }),
            ));
            items.push(selection_menu_item(
                nsh_core::t!("files_ui.chmod"),
                false,
                act(|st, e| {
                    st.action
                        .set(Some(Rc::new(Action::Chmod(e.path.clone(), e.mode.clone()))));
                }),
            ));
            items.push(selection_menu_item(
                nsh_core::t!("files_ui.stage"),
                false,
                act(|st, e| {
                    shelf::add(st, e);
                }),
            ));
            items.push(selection_menu_item(
                nsh_core::t!("files_ui.preview"),
                false,
                act(|st, e| {
                    panes::open_quicklook(st, e);
                }),
            ));
            if is_file {
                items.push(selection_menu_item(
                    nsh_core::t!("files_ui.download"),
                    false,
                    act(|st, e| {
                        shelf::download(st.clone(), Some(e));
                    }),
                ));
            }
            if is_archive {
                items.push(selection_menu_item(
                    nsh_core::t!("files_ui.extract"),
                    false,
                    act(|st, e| {
                        st.action
                            .set(Some(Rc::new(Action::Extract(e.path.clone()))));
                    }),
                ));
            }
            if dual {
                items.push(selection_menu_item(
                    nsh_core::t!("files_ui.copy_across"),
                    false,
                    act(copy_across),
                ));
                items.push(selection_menu_item(
                    nsh_core::t!("files_ui.move_across"),
                    false,
                    act(move_across),
                ));
            }
            items.push(
                menu_separator()
                    .app_class(panes::MENU_SEPARATOR_CLASS)
                    .into_element(),
            );
            items.push(selection_menu_item(
                nsh_core::t!("files_ui.delete"),
                true,
                act(|st, e| {
                    plan(st.clone(), vec![e.path.clone()]);
                }),
            ));
            view().flex_col().w_full().children(items).into_element()
        }))
}

fn view_group(state: Files) -> impl IntoElement {
    let focus = state.focus;
    let views = state.panes.map(|pane| pane.view);
    let opt = |mode: &'static str, key: &'static str, icon: Icon| {
        let st = state.clone();
        let active = move || views[focus.get()].with(|v| v.as_ref() == mode);
        icon_button(
            icon,
            nsh_core::t!(key),
            active,
            || false,
            move || set_view(&st, mode),
        )
    };
    row()
        .gap(px(1.0))
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(move || theme().background)
        .child(opt("list", "files_ui.view_detail", Icon::List))
        .child(opt("columns", "files_ui.view_columns", Icon::Columns))
        .child(opt("grid", "files_ui.view_icons", Icon::LayoutGrid))
        .child(opt("large", "files_ui.view_large", Icon::GridLarge))
        .child(opt("gallery", "files_ui.view_gallery", Icon::Images))
}

fn sort_panel(state: Files, p: Pane, anchor: ElementRef) -> impl IntoElement {
    let (key, desc) = p.sort_state();
    let st_out = state.clone();
    let st_cancel = state.clone();
    let opt = |label: String, k: &'static str| {
        let st = state.clone();
        let active = key == k;
        button()
            .flex_1()
            .h(px(28.0))
            .rounded(px(7.0))
            .flex_row()
            .items_center()
            .justify_center()
            .bg(move || {
                if active {
                    theme().primary.opacity(0.14)
                } else {
                    theme().background
                }
            })
            .border_1()
            .border_color(move || {
                if active {
                    theme().primary
                } else {
                    theme().border
                }
            })
            .hover(|s| s.bg(move || theme().accent))
            .on_press(move || {
                st.sort_open.set(false);
                p.set_sort(k, if key == k { desc } else { false });
            })
            .child(
                text(label)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if active {
                            theme().primary
                        } else {
                            theme().foreground
                        }
                    }),
            )
    };
    let dir = |label: String, descending: bool| {
        let st = state.clone();
        let active = desc == descending;
        button()
            .flex_1()
            .h(px(28.0))
            .rounded(px(7.0))
            .flex_row()
            .items_center()
            .justify_center()
            .bg(move || {
                if active {
                    theme().primary.opacity(0.14)
                } else {
                    theme().background
                }
            })
            .border_1()
            .border_color(move || {
                if active {
                    theme().primary
                } else {
                    theme().border
                }
            })
            .hover(|s| s.bg(move || theme().accent))
            .on_press(move || {
                st.sort_open.set(false);
                p.set_sort(key, descending);
            })
            .child(
                text(label)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if active {
                            theme().primary
                        } else {
                            theme().foreground
                        }
                    }),
            )
    };
    overlay()
        .anchor(&anchor)
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(Points(6.0))
        .margin(Points(8.0))
        .on_press_outside(move |_: &Point<Points>| st_out.sort_open.set(false))
        .on_cancel(move || st_cancel.sort_open.set(false))
        .child(
            view()
                .w(px(244.0))
                .flex_col()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(move || theme().popover)
                .border_1()
                .border_color(move || theme().border)
                .child(
                    text(nsh_core::t!("files_ui.sort"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().popover_foreground),
                )
                .child(
                    row()
                        .gap(px(6.0))
                        .child(opt(nsh_core::t!("files_ui.name"), "name"))
                        .child(opt(nsh_core::t!("files_ui.mtime"), "mtime"))
                        .child(opt(nsh_core::t!("files_ui.size"), "size")),
                )
                .child(
                    row()
                        .gap(px(6.0))
                        .child(dir(nsh_core::t!("files_ui.sort_asc"), false))
                        .child(dir(nsh_core::t!("files_ui.sort_desc"), true)),
                ),
        )
}

pub(super) fn pane_actions(state: Files, p: Pane) -> View {
    let busy = state.busy;
    let st_mkdir = state.clone();
    let st_newfile = state.clone();
    let st_upload = state.clone();
    let sort_open = state.sort_open;
    let st_sort_btn = state.clone();
    let st_sort_panel = state.clone();
    let preview_pane = state.preview_pane;
    let sort_ref = element_ref();
    let st_view = state.clone();
    let st_prev_toggle = state.clone();
    row()
        .flex_row()
        .flex_none()
        .min_w(px(0.0))
        .items_center()
        .gap(px(2.0))
        .child(label_button(
            Icon::FolderPlus,
            nsh_core::t!("files_ui.mkdir"),
            move || busy.get(),
            move || {
                p.focus_pane();
                st_mkdir
                    .action
                    .set(Some(Rc::new(Action::Mkdir(st_mkdir.current().path()))));
            },
        ))
        .child(icon_button(
            Icon::FilePlus,
            nsh_core::t!("files_ui.new_file"),
            || false,
            move || busy.get(),
            move || {
                p.focus_pane();
                st_newfile
                    .action
                    .set(Some(Rc::new(Action::NewFile(st_newfile.current().path()))));
            },
        ))
        .child(icon_button(
            Icon::Upload,
            nsh_core::t!("files_ui.upload"),
            || false,
            move || busy.get(),
            move || {
                p.focus_pane();
                start_upload(st_upload.clone());
            },
        ))
        .child(selection_menu(&state, p))
        .child(sep())
        .child(
            icon_button(
                Icon::ArrowUpDown,
                nsh_core::t!("files_ui.sort"),
                move || sort_open.get(),
                || false,
                move || st_sort_btn.sort_open.update(|v| *v = !*v),
            )
            .element_ref(&sort_ref),
        )
        .child(when(
            move || sort_open.get(),
            move || sort_panel(st_sort_panel.clone(), p, sort_ref),
        ))
        .child(view_group(st_view))
        .child(icon_button(
            Icon::PanelRight,
            nsh_core::t!("files_ui.preview_pane"),
            move || preview_pane.get(),
            || false,
            move || {
                st_prev_toggle.preview_pane.update(|v| *v = !*v);
                st_prev_toggle.save_layout();
            },
        ))
}

pub(super) fn batch_bar(state: Files) -> impl IntoElement {
    let FilesState { busy, .. } = *state;
    let batch_active = state.clone();
    let batch = state.clone();
    when(
        move || !batch_active.current().marked.with(Vec::is_empty),
        move || {
            let st = batch.clone();
            let count_state = st.clone();
            let rename_state = st.clone();
            let stage_state = st.clone();
            let copy_state = st.clone();
            let copy_dual = copy_state.dual;
            let move_state = st.clone();
            let move_dual = move_state.dual;
            let delete_state = st.clone();
            let clear_state = st;
            row()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .mx(px(8.0))
                .my(px(4.0))
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(8.0))
                .bg(move || theme().primary.opacity(0.08))
                .border_1()
                .border_color(move || theme().primary.opacity(0.3))
                .child(status_badge(
                    move || {
                        nsh_core::t!(
                            "files_ui.selected_count",
                            count = count_state.current().marked.with(Vec::len)
                        )
                    },
                    || Tone::Info,
                ))
                .child(
                    button_secondary_state(
                        nsh_core::t!("files_ui.batch_stage"),
                        move || busy.get(),
                        move || {
                            let paths = stage_state.current().marked.get_untracked();
                            shelf::add_paths(&stage_state, paths);
                        },
                    )
                    .px(px(8.0))
                    .h(px(26.0)),
                )
                .child(
                    button_secondary_state(
                        nsh_core::t!("files_ui.batch_rename"),
                        move || busy.get(),
                        move || super::batch::open(&rename_state),
                    )
                    .px(px(8.0))
                    .h(px(26.0)),
                )
                .child(when(
                    move || copy_dual.get(),
                    move || {
                        let state = copy_state.clone();
                        button_secondary_state(
                            nsh_core::t!("files_ui.copy_across"),
                            || false,
                            move || {
                                let paths = state.current().marked.get_untracked();
                                let dest = state.panes[1 - state.focus.get_untracked()].path();
                                transfer_to(&state, paths, dest, false, true);
                            },
                        )
                        .px(px(8.0))
                        .h(px(26.0))
                    },
                ))
                .child(when(
                    move || move_dual.get(),
                    move || {
                        let state = move_state.clone();
                        button_secondary_state(
                            nsh_core::t!("files_ui.move_across"),
                            || false,
                            move || {
                                let paths = state.current().marked.get_untracked();
                                let dest = state.panes[1 - state.focus.get_untracked()].path();
                                transfer_to(&state, paths, dest, true, true);
                            },
                        )
                        .px(px(8.0))
                        .h(px(26.0))
                    },
                ))
                .child(
                    button_danger_outline(
                        nsh_core::t!("files_ui.batch_delete"),
                        move || busy.get(),
                        move || {
                            let paths = delete_state.current().marked.get_untracked();
                            plan(delete_state.clone(), paths);
                        },
                    )
                    .px(px(8.0))
                    .h(px(26.0)),
                )
                .child(
                    button_secondary_state(
                        nsh_core::t!("files_ui.deselect"),
                        move || busy.get(),
                        move || clear_state.current().clear_marked(),
                    )
                    .px(px(8.0))
                    .h(px(26.0)),
                )
        },
    )
}

pub(super) fn is_archive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".tar") || lower.ends_with(".tar.gz") || lower.ends_with(".tgz")
}

#[cfg(target_arch = "wasm32")]
pub(super) fn start_upload(state: Files) {
    if state.busy.get_untracked() {
        return;
    }
    let dir = state.current().path();
    crate::spawn_root(state.owner, async move {
        let files = match browser::pick_files().await {
            Ok(files) => files,
            Err(e) => {
                state.error(e);
                return;
            }
        };
        if files.is_empty() {
            return;
        }
        if !state.start() {
            return;
        }
        let total = files.len();
        let mut success = 0usize;
        let mut failures = Vec::new();
        for (idx, file) in files.iter().enumerate() {
            state.upload_progress.set(Some((idx + 1, total)));
            let name = file.name();
            let dest = child_path(&dir, &name);
            match browser::upload_file(&dest, file).await {
                Ok(()) => success += 1,
                Err(err) => failures.push(nsh_core::t!(
                    "files_ui.upload_failed",
                    name = name,
                    detail = err
                )),
            }
        }
        state.upload_progress.set(None);
        state.busy.set(false);
        if success == total {
            state.notice.set(Some((
                Tone::Success,
                nsh_core::t!("files_ui.upload_done", count = total),
            )));
        } else {
            state.error(failures.join("\n"));
        }
        for pane in state.panes {
            pane.clear_marked();
        }
        state.refresh();
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn start_upload(state: Files) {
    state.error(nsh_core::t!("files_ui.upload_browser_only"));
}

fn layout_option(
    label: String,
    active: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .flex_1()
        .h(px(30.0))
        .rounded(px(7.0))
        .flex_row()
        .items_center()
        .justify_center()
        .bg(move || {
            if active() {
                theme().primary.opacity(0.14)
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if active() {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .on_press(press)
        .child(
            text(label)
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

fn layout_switch(
    label: String,
    on: impl Fn() -> bool + Copy + 'static,
    toggle: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .py(px(3.0))
        .child(
            text(label)
                .text_size(px(12.5))
                .text_color(move || theme().foreground),
        )
        .child(
            button()
                .w(px(36.0))
                .h(px(20.0))
                .flex_none()
                .rounded(px(999.0))
                .flex_row()
                .items_center()
                .px(px(2.0))
                .bg(move || if on() { theme().primary } else { theme().muted })
                .on_press(toggle)
                .child(
                    view()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded(px(999.0))
                        .bg(move || theme().card)
                        .ml(move || px(if on() { 16.0 } else { 0.0 })),
                ),
        )
}

fn set_view(state: &Files, mode: &'static str) {
    for pane in state.panes {
        pane.view.set(SharedString::from(mode));
    }
    let focused = state.focus.get_untracked().min(1);
    let path = state.panes[focused].path();
    state.folders.update(|m| {
        m.entry(path).or_default().view = Some(mode.to_string());
    });
    state.save_layout();
    state.save_folders();
}

pub(super) fn layout_panel(state: Files, anchor: ElementRef) -> impl IntoElement {
    let focus = state.focus;
    let views = state.panes.map(|pane| pane.view);
    let density = state.density;
    let grouped = state.grouped;
    let show_hidden = state.show_hidden;
    let show_ext = state.show_ext;
    let st_out = state.clone();
    let st_cancel = state.clone();
    let st_list = state.clone();
    let st_columns = state.clone();
    let st_grid = state.clone();
    let st_large = state.clone();
    let st_gallery = state.clone();
    let col_mtime = state.col_mtime;
    let col_type = state.col_type;
    let col_size = state.col_size;
    let st_cm = state.clone();
    let st_ct = state.clone();
    let st_cs = state.clone();
    let st_hidden = state.clone();
    let st_group = state.clone();
    let st_ext = state.clone();
    let d0 = state.clone();
    let d1 = state.clone();
    let d2 = state.clone();
    overlay()
        .anchor(&anchor)
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(Points(6.0))
        .margin(Points(8.0))
        .on_press_outside(move |_: &Point<Points>| st_out.layout_open.set(false))
        .on_cancel(move || st_cancel.layout_open.set(false))
        .child(
            view()
                .w(px(304.0))
                .flex_col()
                .gap(px(10.0))
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(move || theme().popover)
                .border_1()
                .border_color(move || theme().border)
                .child(
                    text(nsh_core::t!("files_ui.layout"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().popover_foreground),
                )
                .child(
                    view()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            text(nsh_core::t!("files_ui.view_mode"))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            row()
                                .gap(px(6.0))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.view_detail"),
                                    move || views[focus.get()].with(|v| v.as_ref() == "list"),
                                    move || set_view(&st_list, "list"),
                                ))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.view_columns"),
                                    move || views[focus.get()].with(|v| v.as_ref() == "columns"),
                                    move || set_view(&st_columns, "columns"),
                                ))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.view_icons"),
                                    move || views[focus.get()].with(|v| v.as_ref() == "grid"),
                                    move || set_view(&st_grid, "grid"),
                                ))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.view_large"),
                                    move || views[focus.get()].with(|v| v.as_ref() == "large"),
                                    move || set_view(&st_large, "large"),
                                ))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.view_gallery"),
                                    move || views[focus.get()].with(|v| v.as_ref() == "gallery"),
                                    move || set_view(&st_gallery, "gallery"),
                                )),
                        ),
                )
                .child(
                    view()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            text(nsh_core::t!("files_ui.density"))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            row()
                                .gap(px(6.0))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.density_compact"),
                                    move || density.get() == 0,
                                    move || {
                                        d0.density.set(0);
                                        d0.save_layout();
                                    },
                                ))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.density_standard"),
                                    move || density.get() == 1,
                                    move || {
                                        d1.density.set(1);
                                        d1.save_layout();
                                    },
                                ))
                                .child(layout_option(
                                    nsh_core::t!("files_ui.density_loose"),
                                    move || density.get() == 2,
                                    move || {
                                        d2.density.set(2);
                                        d2.save_layout();
                                    },
                                )),
                        ),
                )
                .child(view().w_full().h(px(1.0)).bg(move || theme().border))
                .child(layout_switch(
                    nsh_core::t!("files_ui.grouped_items"),
                    move || grouped.get(),
                    move || {
                        grouped.update(|v| *v = !*v);
                        st_group.save_layout();
                    },
                ))
                .child(layout_switch(
                    nsh_core::t!("files_ui.show_hidden_items"),
                    move || show_hidden.get(),
                    move || {
                        show_hidden.update(|v| *v = !*v);
                        st_hidden.refresh();
                        st_hidden.save_layout();
                    },
                ))
                .child(layout_switch(
                    nsh_core::t!("files_ui.show_ext"),
                    move || show_ext.get(),
                    move || {
                        show_ext.update(|v| *v = !*v);
                        st_ext.save_layout();
                    },
                ))
                .child(view().w_full().h(px(1.0)).bg(move || theme().border))
                .child(
                    text(nsh_core::t!("files_ui.columns_shown"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(layout_switch(
                    nsh_core::t!("files_ui.mtime"),
                    move || col_mtime.get(),
                    move || {
                        col_mtime.update(|v| *v = !*v);
                        st_cm.save_layout();
                    },
                ))
                .child(layout_switch(
                    nsh_core::t!("files_ui.type_col"),
                    move || col_type.get(),
                    move || {
                        col_type.update(|v| *v = !*v);
                        st_ct.save_layout();
                    },
                ))
                .child(layout_switch(
                    nsh_core::t!("files_ui.size"),
                    move || col_size.get(),
                    move || {
                        col_size.update(|v| *v = !*v);
                        st_cs.save_layout();
                    },
                )),
        )
}

pub(super) fn transfer_to(
    state: &Files,
    sources: Vec<String>,
    dest: String,
    moving: bool,
    confirm: bool,
) {
    let action = Rc::new(Action::Transfer {
        sources,
        dest,
        moving,
    });
    if confirm || moving {
        state.action.set(Some(action));
    } else {
        execute(state.clone(), action, String::new(), None);
    }
}

#[derive(Deserialize)]
struct DeletePlan {
    // 不交给 JS 的 Number 处理 dev、ino 等 64 位整数；保留所有服务端字段。
    items: Vec<Value>,
}

pub(super) fn plan(state: Files, paths: Vec<String>) {
    if paths.is_empty() || state.busy.get_untracked() {
        return;
    }
    state.action.set(None);
    // 父子项同批删除会让第二次 lstat 失败，避免产生只完成一部分的删除。
    let chosen: std::collections::HashSet<_> = paths.iter().map(String::as_str).collect();
    if paths.iter().any(|path| {
        path.match_indices('/')
            .any(|(idx, _)| chosen.contains(&path[..idx]))
    }) {
        state.error(nsh_core::t!("files_ui.overlap"));
        return;
    }
    state.start();
    crate::spawn_root(state.owner, async move {
        let response =
            request::<DeletePlan>("POST", "delete-plan", Some(&json!({"paths":paths}))).await;
        state.busy.set(false);
        match response {
            Ok(plan) => {
                if plan.items.len() != paths.len()
                    || !plan.items.iter().zip(&paths).all(|(item, path)| {
                        item["path"].as_str() == Some(path) && item["exists"] == true
                    })
                {
                    state.error(nsh_core::t!("files_ui.missing"));
                    state.refresh();
                    return;
                }
                state.action.set(Some(Rc::new(Action::Delete(plan.items))));
            }
            Err(e) => state.error(e),
        }
    });
}

fn child_path(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

fn execute(
    state: Files,
    action: Rc<Action>,
    input: String,
    modal_error: Option<Signal<Option<String>>>,
) {
    if !valid_input(&action, &input) {
        return;
    }
    let (endpoint, body) = match action.as_ref() {
        Action::Mkdir(dir) => ("mkdir", json!({"path":child_path(dir, &input)})),
        Action::NewFile(dir) => ("new-file", json!({"path":child_path(dir, &input)})),
        Action::Rename(from) => {
            let dir = from.rsplit_once('/').map_or("", |(dir, _)| dir);
            (
                "rename",
                json!({"from":from, "to":child_path(dir, &input), "confirm":true}),
            )
        }
        Action::Chmod(path, _) => ("chmod", json!({"path":path, "mode":input})),
        Action::Transfer {
            sources,
            dest,
            moving,
        } => (
            if *moving { "move" } else { "copy" },
            json!({"sources":sources, "dest_dir":dest, "confirm":true}),
        ),
        Action::Delete(items) => (
            "delete",
            json!({"items":items, "confirm":true, "recursive":true}),
        ),
        Action::Extract(path) => ("extract", json!({"path": path, "confirm": true})),
        Action::Ancestors(..) | Action::Quarantine(_) => return,
    };
    if !state.start() {
        return;
    }
    if let Some(error) = modal_error {
        error.set(None);
    }
    crate::spawn_root(state.owner, async move {
        let result = request::<Value>("POST", endpoint, Some(&body)).await;
        match result {
            Ok(_) => {
                if modal_error.is_some() {
                    state.action.set(None);
                }
                let removed: Vec<&str> = match action.as_ref() {
                    Action::Transfer {
                        moving: true,
                        sources,
                        ..
                    } => sources.iter().map(String::as_str).collect(),
                    Action::Rename(path) => vec![path],
                    Action::Delete(items) => {
                        items.iter().filter_map(|v| v["path"].as_str()).collect()
                    }
                    _ => Vec::new(),
                };
                if !removed.is_empty() {
                    state.shelf.update(|items| {
                        items.retain(|p| {
                            !removed.iter().any(|old| {
                                p == old
                                    || p.strip_prefix(old)
                                        .is_some_and(|tail| tail.starts_with('/'))
                            })
                        })
                    });
                    state.scan.invalidate();
                }
                state.notice.set(Some((
                    Tone::Success,
                    nsh_core::t!("files_ui.completed", action = action.title()),
                )));
            }
            Err(e) => match modal_error {
                Some(error) => error.set(Some(e)),
                None => state.error(e),
            },
        }
        // 批量操作可能部分生效，失败后也重新读取目录。
        state.refresh();
        state.busy.set(false);
    });
}

fn valid_input(action: &Action, input: &str) -> bool {
    match action {
        Action::Mkdir(_) | Action::NewFile(_) | Action::Rename(_) => {
            !matches!(input, "" | "." | "..") && !input.contains(['/', '\0'])
        }
        Action::Chmod(..) => {
            (input.len() == 3 || (input.len() == 4 && input.starts_with('0')))
                && input.bytes().all(|b| matches!(b, b'0'..=b'7'))
        }
        _ => true,
    }
}

fn path_list(paths: Vec<String>) -> impl IntoElement {
    scroll()
        .w_full()
        .h(px(180.0))
        .child(view().flex_col().gap(px(6.0)).child(each(
            paths,
            |p: &String| p.clone(),
            |p, _| {
                text(move || p.get())
                    .w_full()
                    .truncate()
                    .tooltip(text_tooltip(move || p.get()))
                    .text_size(px(12.0))
                    .text_color(move || theme().foreground)
                    .tooltip(text_tooltip(move || p.get()))
            },
        )))
}

fn confirmation(state: Files, action: Rc<Action>) -> impl IntoElement {
    let current = state.action;
    let busy = state.busy;
    let dismiss = move || {
        if !busy.get_untracked() {
            current.set(None);
        }
    };
    let on_close: Rc<dyn Fn()> = Rc::new(dismiss);
    let mut body = view().w_full().min_w(px(0.0)).flex_col().gap(px(8.0));
    let input = signal(match action.as_ref() {
        Action::Rename(path) => path.rsplit('/').next().unwrap_or_default().to_owned(),
        Action::Chmod(_, mode) => mode.clone(),
        _ => String::new(),
    });
    let modal_error: Signal<Option<String>> = signal(None);
    let requires_new_plan = matches!(
        &*action,
        Action::Delete(_) | Action::Quarantine(cleanup::Operation::Put(..))
    );
    let stale_plan = move || requires_new_plan && modal_error.with(Option::is_some);
    match action.as_ref() {
        Action::Ancestors(id, paths) => {
            let pane = state.panes[*id];
            let body = body.child(scroll().h(px(200.0)).child(
                view().flex_col().gap(px(6.0)).child(each(
                    paths.clone(),
                    |p: &String| p.clone(),
                    move |path, _| {
                        small_button(
                            move || path.get(),
                            move || {
                                dismiss();
                                pane.go(path.get_untracked());
                            },
                        )
                    },
                )),
            ));
            return modal_frame(
                ModalFrame::new(action.title(), 540.0, on_close, body)
                    .footer(row().child(button_secondary(nsh_core::t!("files_ui.close"), dismiss))),
            );
        }
        Action::NewFile(path) => {
            let check = action.clone();
            let submit_state = state.clone();
            let submit_action = action.clone();
            body = body
                .child(hint(path.clone()))
                .child(
                    text_field(nsh_core::t!("files_ui.new_file_name"), input, move |s| {
                        input.set(s)
                    })
                    .select_text_on_focus(true)
                    .on_submit(move |_: &str| {
                        execute(
                            submit_state.clone(),
                            submit_action.clone(),
                            input.get_untracked(),
                            Some(modal_error),
                        );
                    }),
                )
                .child(when(
                    move || input.with(|s| !s.is_empty() && !valid_input(&check, s)),
                    || hint(nsh_core::t!("files_ui.invalid_name")),
                ));
        }
        Action::Mkdir(path) | Action::Rename(path) | Action::Chmod(path, _) => {
            let mode = matches!(&*action, Action::Chmod(..));
            let label = if mode {
                nsh_core::t!("files_ui.mode_hint")
            } else {
                nsh_core::t!("files_ui.new_name")
            };
            let check = action.clone();
            body = body
                .child(hint(path.clone()))
                .child(text_field(label, input, move |s| input.set(s)).select_text_on_focus(true))
                .child(when(
                    move || input.with(|s| !s.is_empty() && !valid_input(&check, s)),
                    move || {
                        hint(if mode {
                            nsh_core::t!("files_ui.mode_hint")
                        } else {
                            nsh_core::t!("files_ui.invalid_name")
                        })
                    },
                ));
        }
        Action::Transfer {
            sources,
            dest,
            moving,
        } => {
            body = body
                .child(hint(nsh_core::t!(
                    "files_ui.destination",
                    path = dest.clone()
                )))
                .child(path_list(sources.clone()));
            if *moving {
                body = body.child(inline_alert(
                    nsh_core::t!("system5_files_move_impact"),
                    || Tone::Warning,
                ));
            }
        }
        Action::Quarantine(op) => {
            body = body.child(crate::hub_ui::paragraph(op.description()));
            if let cleanup::Operation::Put(plan, _) = op {
                body = body.child(path_list(plan.paths()));
            }
        }
        Action::Delete(items) => {
            let size = items
                .iter()
                .filter_map(|i| i["size"].as_u64())
                .fold(0, u64::saturating_add);
            body = body
                .child(inline_alert(nsh_core::t!("files_ui.warning"), || {
                    Tone::Danger
                }))
                .child(hint(nsh_core::t!(
                    "files_ui.plan_total",
                    count = items.len(),
                    size = fmt_bytes(size)
                )))
                .child(path_list(
                    items
                        .iter()
                        .filter_map(|i| i["path"].as_str().map(str::to_owned))
                        .collect(),
                ));
        }
        Action::Extract(path) => {
            body = body
                .child(hint(path.clone()))
                .child(hint(nsh_core::t!("files_ui.extract_hint")));
        }
    }

    let (badge_label, badge_tone) = match action.as_ref() {
        Action::NewFile(_) | Action::Mkdir(_) => {
            (nsh_core::t!("dlginfra_badge_create"), Tone::Info)
        }
        Action::Rename(_) | Action::Chmod(..) | Action::Extract(_) => {
            (nsh_core::t!("dlginfra_badge_edit"), Tone::Info)
        }
        Action::Transfer { moving: true, .. } => {
            (nsh_core::t!("dlginfra_badge_warning"), Tone::Warning)
        }
        Action::Transfer { .. } => (nsh_core::t!("dlginfra_badge_edit"), Tone::Info),
        Action::Quarantine(cleanup::Operation::Purge(..)) | Action::Delete(_) => {
            (nsh_core::t!("chrome2_command_danger"), Tone::Danger)
        }
        Action::Quarantine(_) => (nsh_core::t!("dlginfra_badge_warning"), Tone::Warning),
        Action::Ancestors(..) => (nsh_core::t!("dlginfra_badge_config"), Tone::Info),
    };

    let mut buttons = row()
        .w_full()
        .flex_wrap()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("files_ui.cancel"),
            move || busy.get(),
            dismiss,
        ));
    let title = action.title();
    let confirm = action.clone();
    let submit_state = state.clone();
    let submit = move || {
        if stale_plan() {
            return;
        }
        if let Action::Quarantine(op) = confirm.as_ref() {
            cleanup::submit(submit_state.clone(), op, modal_error);
        } else {
            execute(
                submit_state.clone(),
                confirm.clone(),
                input.get_untracked(),
                Some(modal_error),
            );
        }
    };
    if matches!(
        &*action,
        Action::Delete(_)
            | Action::Quarantine(cleanup::Operation::Put(..) | cleanup::Operation::Purge(..))
            | Action::Transfer { moving: true, .. }
    ) {
        let label = title.clone();
        buttons = buttons.child(when(
            move || !stale_plan(),
            move || danger_confirm_button(label.clone(), busy, submit.clone()),
        ));
    } else {
        let invalid = computed(move || input.with(|s| !valid_input(&action, s)));
        buttons = buttons.child(button_primary_state(
            move || {
                if busy.get() {
                    nsh_core::t!("infra4_processing")
                } else {
                    nsh_core::t!("files_ui.confirm")
                }
            },
            move || busy.get() || invalid.get(),
            submit,
        ));
    }
    let body = body.child(errors(modal_error)).child(when(stale_plan, || {
        hint(nsh_core::t!("system5_files_review_again"))
    }));
    modal_frame(
        ModalFrame::new(title, 540.0, on_close, body)
            .badge(badge_label, badge_tone)
            .footer(buttons),
    )
}

pub(super) fn dialogs(state: Files) -> impl IntoElement {
    let action = state.action;
    dynamic(move || action.get().map(|a| confirmation(state.clone(), a)))
}
