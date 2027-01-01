use super::*;
#[cfg(target_arch = "wasm32")]
use futures_channel::mpsc;
use nsh_base::{PopoverEvent, menu, menu_item, menu_separator, popover};
use panes::Entry;
#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;

// 上传状态机只接受浏览器真实字节进度与传输结果，不使用定时动画。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadPhase {
    Checking,
    AwaitingConfirm,
    Uploading,
    Cancelled,
    Failed,
    Succeeded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UploadState {
    pub(super) phase: UploadPhase,
    pub(super) loaded: u64,
    pub(super) total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadEvent {
    TargetFound,
    NoTarget,
    Confirm(bool),
    Bytes(u64),
    Succeeded,
    Failed,
    Cancelled,
    Retry,
}

impl UploadState {
    pub(super) fn new(total: u64) -> Self {
        Self {
            phase: UploadPhase::Checking,
            loaded: 0,
            total,
        }
    }

    pub(super) fn apply(&self, event: UploadEvent) -> Self {
        match (self.phase, event) {
            (UploadPhase::Checking, UploadEvent::TargetFound) => Self {
                phase: UploadPhase::AwaitingConfirm,
                ..self.clone()
            },
            (UploadPhase::Checking, UploadEvent::NoTarget) => Self {
                phase: UploadPhase::Uploading,
                ..self.clone()
            },
            (UploadPhase::AwaitingConfirm, UploadEvent::Confirm(true)) => Self {
                phase: UploadPhase::Uploading,
                ..self.clone()
            },
            (UploadPhase::AwaitingConfirm, UploadEvent::Confirm(false)) => Self {
                phase: UploadPhase::Cancelled,
                ..self.clone()
            },
            (UploadPhase::Uploading, UploadEvent::Bytes(bytes)) => Self {
                loaded: self.loaded.max(bytes.min(self.total)),
                ..self.clone()
            },
            (UploadPhase::Uploading, UploadEvent::Succeeded) => Self {
                phase: UploadPhase::Succeeded,
                loaded: self.total,
                total: self.total,
            },
            (
                UploadPhase::Uploading | UploadPhase::AwaitingConfirm | UploadPhase::Checking,
                UploadEvent::Failed,
            ) => Self {
                phase: UploadPhase::Failed,
                ..self.clone()
            },
            (
                UploadPhase::Uploading | UploadPhase::AwaitingConfirm | UploadPhase::Checking,
                UploadEvent::Cancelled,
            ) => Self {
                phase: UploadPhase::Cancelled,
                ..self.clone()
            },
            (UploadPhase::Cancelled | UploadPhase::Failed, UploadEvent::Retry) => {
                Self::new(self.total)
            }
            _ => self.clone(),
        }
    }

    pub(super) fn fraction(&self) -> f64 {
        if self.total == 0
            || matches!(
                self.phase,
                UploadPhase::Checking | UploadPhase::AwaitingConfirm
            )
        {
            0.0
        } else {
            (self.loaded.min(self.total) as f64) / (self.total as f64)
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(PartialEq)]
pub(super) enum UploadCommand {
    Confirm(bool),
    Skip,
    Retry,
}

#[cfg(target_arch = "wasm32")]
pub(super) struct UploadHandle {
    cancel: Rc<dyn Fn()>,
    #[allow(dead_code)]
    pub(super) keep_alive: Rc<dyn std::any::Any>,
}

#[cfg(target_arch = "wasm32")]
impl UploadHandle {
    pub(super) fn new(
        cancel: impl Fn() + 'static,
        keep_alive: impl std::any::Any + 'static,
    ) -> Self {
        Self {
            cancel: Rc::new(cancel),
            keep_alive: Rc::new(keep_alive),
        }
    }

    pub(super) fn cancel(&self) {
        (self.cancel)();
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) struct UploadDialog {
    pub(super) progress: Signal<Option<UploadState>>,
    pub(super) message: Signal<Option<String>>,
    pub(super) handle: Rc<RefCell<Option<UploadHandle>>>,
    pub(super) commands: mpsc::UnboundedSender<UploadCommand>,
}

impl PartialEq for Action {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Ancestors(a, x), Self::Ancestors(b, y)) => a == b && x == y,
            (Self::Mkdir(a), Self::Mkdir(b))
            | (Self::NewFile(a), Self::NewFile(b))
            | (Self::Rename(a), Self::Rename(b))
            | (Self::Extract(a), Self::Extract(b)) => a == b,
            (Self::Chmod(a, x), Self::Chmod(b, y)) => a == b && x == y,
            (
                Self::Transfer {
                    sources: sa,
                    dest: da,
                    moving: ma,
                },
                Self::Transfer {
                    sources: sb,
                    dest: db,
                    moving: mb,
                },
            ) => sa == sb && da == db && ma == mb,
            (Self::Quarantine(a), Self::Quarantine(b)) => a == b,
            (Self::Delete(a), Self::Delete(b)) => a == b,
            #[cfg(target_arch = "wasm32")]
            (Self::Upload(a), Self::Upload(b)) => Rc::ptr_eq(&a.handle, &b.handle),
            _ => false,
        }
    }
}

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
    #[cfg(target_arch = "wasm32")]
    Upload(UploadDialog),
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
            Self::Delete(_) => "移入回收站".into(),
            #[cfg(target_arch = "wasm32")]
            Self::Upload(_) => nsh_core::t!("files_ui.upload"),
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
                "移入回收站".into(),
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

fn sort_panel(state: Files, p: Pane) -> impl IntoElement {
    let (key, desc) = p.sort_state();
    let sort_open = state.sort_open;
    let st_open = state.clone();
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
    popover()
        .open(move || Some(sort_open.get()))
        .on_open_change(move |e: &PopoverEvent| {
            if let PopoverEvent::OpenChange(open, _) = e {
                st_open.sort_open.set(*open);
            }
        })
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(Points(6.0))
        .margin(Points(8.0))
        .trigger(icon_button(
            Icon::ArrowUpDown,
            nsh_core::t!("files_ui.sort"),
            move || sort_open.get(),
            || false,
            || {},
        ))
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
    let st_sort_panel = state.clone();
    let preview_pane = state.preview_pane;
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
        .child(sort_panel(st_sort_panel.clone(), p))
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
                        "移入回收站",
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
        let (commands, mut rx) = mpsc::unbounded::<UploadCommand>();
        let progress: Signal<Option<UploadState>> = signal(None);
        let message: Signal<Option<String>> = signal(None);
        let handle: Rc<RefCell<Option<UploadHandle>>> = Rc::new(RefCell::new(None));
        state.action.set(Some(Rc::new(Action::Upload(UploadDialog {
            progress,
            message,
            handle: Rc::clone(&handle),
            commands,
        }))));

        let count = files.len();
        let mut success = 0usize;
        let mut failures = Vec::new();
        for (idx, file) in files.iter().enumerate() {
            let name = file.name();
            let dest = child_path(&dir, &name);
            state.upload_progress.set(Some((idx + 1, count)));
            let mut st = UploadState::new(file.size());
            progress.set(Some(st.clone()));
            message.set(Some(format!("{name} · 0 / {}", fmt_bytes(file.size()))));

            let initial = match browser::stat_target(&dest).await {
                Ok(target) => target,
                Err(e) => {
                    progress.set(Some(st.apply(UploadEvent::Failed)));
                    failures.push(nsh_core::t!(
                        "files_ui.upload_failed",
                        name = name,
                        detail = e
                    ));
                    continue;
                }
            };
            let mut confirmed_target = None;
            if let Some(existing) = initial {
                st = st.apply(UploadEvent::TargetFound);
                progress.set(Some(st.clone()));
                message.set(Some(format!(
                    "{name} 已存在（{}），是否覆盖？",
                    fmt_bytes(existing.size)
                )));
                match rx.recv().await {
                    Ok(UploadCommand::Confirm(true)) => {
                        // 确认后目标可能已变化，必须重新核对再发送覆盖参数。
                        match browser::stat_target(&dest).await {
                            Ok(Some(current)) if current == existing => {
                                confirmed_target = Some(existing);
                                st = st.apply(UploadEvent::Confirm(true));
                                progress.set(Some(st.clone()));
                            }
                            _ => {
                                st = st.apply(UploadEvent::Failed);
                                progress.set(Some(st.clone()));
                                message.set(Some(format!("{name}：目标已变化，未覆盖")));
                                failures.push(nsh_core::t!(
                                    "files_ui.upload_failed",
                                    name = name,
                                    detail = "目标已变化，未覆盖"
                                ));
                                continue;
                            }
                        }
                    }
                    _ => {
                        st = st.apply(UploadEvent::Confirm(false));
                        progress.set(Some(st));
                        failures.push(format!("{name}：已取消覆盖"));
                        continue;
                    }
                }
            } else {
                st = st.apply(UploadEvent::NoTarget);
                progress.set(Some(st.clone()));
            }

            let confirm_overwrite = confirmed_target.is_some();
            loop {
                let confirm_ok = match confirmed_target {
                    Some(target) => match browser::stat_target(&dest).await {
                        Ok(Some(current)) if current == target => true,
                        _ => {
                            failures.push(nsh_core::t!(
                                "files_ui.upload_failed",
                                name = name,
                                detail = "目标已变化，未覆盖"
                            ));
                            break;
                        }
                    },
                    None => true,
                };
                if !confirm_ok {
                    break;
                }
                let p = progress;
                let msg = message;
                let label = name.clone();
                let bytes = file.size();
                let started = browser::start_upload_bytes(
                    &dest,
                    file,
                    confirm_overwrite,
                    move |loaded, total| {
                        p.update(|cur| {
                            let base = cur.clone().unwrap_or_else(|| UploadState::new(bytes));
                            *cur = Some(base.apply(UploadEvent::Bytes(loaded)));
                        });
                        msg.set(Some(format!(
                            "{label} · {} / {}",
                            fmt_bytes(loaded),
                            fmt_bytes(total)
                        )));
                    },
                );
                let (active, done) = match started {
                    Ok(started) => started,
                    Err(err) => {
                        if let Some(current) = progress.with(|s| s.clone()) {
                            st = current;
                        }
                        progress.set(Some(st.apply(UploadEvent::Failed)));
                        failures.push(nsh_core::t!(
                            "files_ui.upload_failed",
                            name = name,
                            detail = err.message
                        ));
                        break;
                    }
                };
                *handle.borrow_mut() = Some(active);
                let outcome = done.await;
                *handle.borrow_mut() = None;
                match outcome {
                    Ok(Ok(())) => {
                        success += 1;
                        progress.set(Some(st.apply(UploadEvent::Succeeded)));
                        break;
                    }
                    Ok(Err(err)) => {
                        if let Some(current) = progress.with(|s| s.clone()) {
                            st = current;
                        }
                        let detail = if err.cancelled {
                            "已取消上传，原文件未改动"
                        } else {
                            "上传失败，原文件未改动"
                        };
                        st = st.apply(if err.cancelled {
                            UploadEvent::Cancelled
                        } else {
                            UploadEvent::Failed
                        });
                        progress.set(Some(st.clone()));
                        message.set(Some(format!("{name}：{detail}（{}）", err.message)));
                        match rx.recv().await {
                            Ok(UploadCommand::Retry) => {
                                st = st.apply(UploadEvent::Retry);
                                progress.set(Some(st.clone()));
                            }
                            _ => {
                                failures.push(nsh_core::t!(
                                    "files_ui.upload_failed",
                                    name = name.clone(),
                                    detail = err.message.clone()
                                ));
                                break;
                            }
                        }
                    }
                    Err(_) => {
                        failures.push(nsh_core::t!(
                            "files_ui.upload_failed",
                            name = name,
                            detail = "上传中断"
                        ));
                        break;
                    }
                }
            }
        }
        progress.set(None);
        message.set(None);
        state.action.set(None);
        state.upload_progress.set(None);
        state.busy.set(false);
        if failures.is_empty() && success == count {
            state.notice.set(Some((
                Tone::Success,
                nsh_core::t!("files_ui.upload_done", count = count),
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
    let layout_open = state.layout_open;
    let st_open = state.clone();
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
    popover()
        .open(move || Some(layout_open.get()))
        .on_open_change(move |e: &PopoverEvent| {
            if let PopoverEvent::OpenChange(open, _) = e {
                st_open.layout_open.set(*open);
            }
        })
        .anchor(anchor)
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(Points(6.0))
        .margin(Points(8.0))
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
        execute(state.clone(), action, String::new(), None, false);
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
    permanent: bool,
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
            json!({"items":items, "confirm":true, "recursive":true, "permanent":permanent}),
        ),
        Action::Extract(path) => ("extract", json!({"path": path, "confirm": true})),
        Action::Ancestors(..) | Action::Quarantine(_) => return,
        #[cfg(target_arch = "wasm32")]
        Action::Upload(_) => return,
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
                let label = if permanent {
                    "永久删除".into()
                } else {
                    action.title()
                };
                state.notice.set(Some((
                    Tone::Success,
                    nsh_core::t!("files_ui.completed", action = label),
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
        #[cfg(target_arch = "wasm32")]
        Action::Upload(dlg) => {
            let bar = dlg.progress;
            let msg = dlg.message;
            let cmds = dlg.commands.clone();
            let handle = Rc::clone(&dlg.handle);
            let percent = move || {
                bar.with(|s| (s.as_ref().map_or(0.0, UploadState::fraction) * 100.0).round())
            };
            let body = body
                .child(hint(move || msg.with(|m| m.clone().unwrap_or_default())))
                .child(
                    view()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(move || theme().border)
                        .child(
                            view()
                                .h_full()
                                .rounded_full()
                                .bg(move || theme().primary)
                                .w(move || px(percent() as f32)),
                        ),
                )
                .child(hint(move || {
                    bar.with(|s| match s {
                        Some(v) => format!(
                            "{}% · {} / {}",
                            (v.fraction() * 100.0).round() as u32,
                            fmt_bytes(v.loaded),
                            fmt_bytes(v.total)
                        ),
                        None => String::new(),
                    })
                }));
            let primary_cmds = cmds.clone();
            let secondary_cmds = cmds.clone();
            let cancel_handle = Rc::clone(&handle);
            let primary = Rc::new(move || {
                let phase = bar.with(|s| s.as_ref().map(|v| v.phase));
                match phase {
                    Some(UploadPhase::AwaitingConfirm) => {
                        let _ = primary_cmds.unbounded_send(UploadCommand::Confirm(true));
                    }
                    Some(UploadPhase::Cancelled | UploadPhase::Failed) => {
                        let _ = primary_cmds.unbounded_send(UploadCommand::Retry);
                    }
                    _ => {}
                }
            });
            let secondary = move || {
                let phase = bar.with(|s| s.as_ref().map(|v| v.phase));
                match phase {
                    Some(UploadPhase::Uploading) => {
                        if let Some(h) = cancel_handle.borrow().as_ref() {
                            h.cancel();
                        }
                    }
                    Some(UploadPhase::AwaitingConfirm) => {
                        let _ = secondary_cmds.unbounded_send(UploadCommand::Confirm(false));
                    }
                    _ => {
                        let _ = secondary_cmds.unbounded_send(UploadCommand::Skip);
                    }
                }
            };
            let footer = row()
                .w_full()
                .flex_wrap()
                .justify_end()
                .child(button_secondary_state(
                    move || match bar.with(|s| s.as_ref().map(|v| v.phase)) {
                        Some(UploadPhase::Uploading) => "取消上传".to_owned(),
                        Some(UploadPhase::AwaitingConfirm) => "不覆盖".to_owned(),
                        _ => "跳过".to_owned(),
                    },
                    || false,
                    secondary,
                ))
                .child(when(
                    move || {
                        bar.with(|s| {
                            s.as_ref().is_some_and(|v| {
                                matches!(
                                    v.phase,
                                    UploadPhase::AwaitingConfirm
                                        | UploadPhase::Cancelled
                                        | UploadPhase::Failed
                                )
                            })
                        })
                    },
                    move || {
                        let p = primary.clone();
                        button_primary_state(
                            move || {
                                if bar.with(|s| {
                                    s.as_ref()
                                        .is_some_and(|v| v.phase == UploadPhase::AwaitingConfirm)
                                }) {
                                    "覆盖".to_owned()
                                } else {
                                    "重试".to_owned()
                                }
                            },
                            || false,
                            move || p.as_ref()(),
                        )
                    },
                ));
            return modal_frame(
                ModalFrame::new(action.title(), 540.0, on_close, body).footer(footer),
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
                            false,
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
                .child(inline_alert(
                    "将移入回收站；可在隔离区恢复，或在那里执行永久清理。",
                    || Tone::Warning,
                ))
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
                ))
                .child(hint(
                    "如需立即销毁且不可恢复，请使用“永久删除”（需再次确认）。",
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
        Action::Quarantine(cleanup::Operation::Purge(..)) => {
            (nsh_core::t!("chrome2_command_danger"), Tone::Danger)
        }
        Action::Delete(_) | Action::Quarantine(_) => {
            (nsh_core::t!("dlginfra_badge_warning"), Tone::Warning)
        }
        #[cfg(target_arch = "wasm32")]
        Action::Upload(_) => (nsh_core::t!("files_ui.upload"), Tone::Info),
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
                false,
            );
        }
    };
    let submit_permanent = {
        let confirm = action.clone();
        let submit_state = state.clone();
        move || {
            if stale_plan() {
                return;
            }
            execute(
                submit_state.clone(),
                confirm.clone(),
                String::new(),
                Some(modal_error),
                true,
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
        if matches!(&*action, Action::Delete(_)) {
            buttons = buttons.child(when(
                move || !stale_plan(),
                move || danger_confirm_button("永久删除", busy, submit_permanent.clone()),
            ));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_state_machine_preserves_bytes_cancel_and_retry() {
        let start = UploadState::new(1000);
        assert_eq!(start.phase, UploadPhase::Checking);
        // No progress may be reported before the transfer starts.
        assert_eq!(start.apply(UploadEvent::Bytes(400)), start);
        assert_eq!(start.fraction(), 0.0);

        let awaiting = start.apply(UploadEvent::TargetFound);
        assert_eq!(awaiting.phase, UploadPhase::AwaitingConfirm);
        assert_eq!(
            awaiting.apply(UploadEvent::Confirm(false)).phase,
            UploadPhase::Cancelled
        );
        assert_eq!(awaiting.apply(UploadEvent::Succeeded), awaiting);

        let uploading = awaiting.apply(UploadEvent::Confirm(true));
        assert_eq!(uploading.phase, UploadPhase::Uploading);
        let progressed = uploading
            .apply(UploadEvent::Bytes(400))
            .apply(UploadEvent::Bytes(250));
        assert_eq!(progressed.loaded, 400);
        assert_eq!(progressed.fraction(), 0.4);
        let clamped = progressed.apply(UploadEvent::Bytes(1200));
        assert_eq!(clamped.loaded, 1000);
        assert_ne!(clamped.phase, UploadPhase::Succeeded);

        // Cancellation preserves the last real byte count and never commits.
        let cancelled = progressed.apply(UploadEvent::Cancelled);
        assert_eq!(cancelled.phase, UploadPhase::Cancelled);
        assert_eq!(cancelled.loaded, 400);
        assert_eq!(cancelled.apply(UploadEvent::Succeeded), cancelled);
        assert_eq!(cancelled.apply(UploadEvent::Bytes(900)), cancelled);

        // Failure preserves bytes and can also be retried.
        let failed = progressed.apply(UploadEvent::Failed);
        assert_eq!(failed.phase, UploadPhase::Failed);
        assert_eq!(failed.loaded, 400);
        assert_eq!(failed.apply(UploadEvent::Succeeded), failed);

        // Retry restarts from zero bytes and can reach a real success.
        let retry = failed.apply(UploadEvent::Retry);
        assert_eq!(retry.phase, UploadPhase::Checking);
        assert_eq!(retry.loaded, 0);
        let retry_cancelled = cancelled.apply(UploadEvent::Retry);
        assert_eq!(retry_cancelled.phase, UploadPhase::Checking);
        let done = retry
            .apply(UploadEvent::NoTarget)
            .apply(UploadEvent::Bytes(1000))
            .apply(UploadEvent::Succeeded);
        assert_eq!(done.phase, UploadPhase::Succeeded);
        assert_eq!(done.loaded, 1000);
        assert_eq!(done.fraction(), 1.0);
    }
}
