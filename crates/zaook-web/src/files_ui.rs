//! 文件页状态属于已登录的 shell，切换页面不会丢失暂存架或中断正在执行的操作。
mod actions;
mod batch;
#[cfg(target_arch = "wasm32")]
mod browser;
mod cleanup;
mod columns;
mod editor;
mod panes;
mod scan;
mod search;
mod shelf;

use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::icons::Icon;
use crate::monitor::fmt_bytes;
use crate::ui::{
    ModalFrame, Tone, button_danger, button_danger_outline, button_primary_state, button_secondary,
    button_secondary_state, card, filter_chip, icon_button, icon_button_danger, inline_alert,
    label_button, modal, modal_frame, status_badge, text_field,
};
use crate::ui_layout::text_tooltip;

use actions::Action;
use panes::Pane;

type Files = Rc<FilesState>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct LayoutPrefs {
    pub view: String,
    pub density: usize,
    pub grouped: bool,
    pub show_hidden: bool,
    pub show_ext: bool,
    pub dual: bool,
    pub preview_pane: bool,
    pub w_mtime: f32,
    pub w_type: f32,
    pub w_size: f32,
    pub col_mtime: bool,
    pub col_type: bool,
    pub col_size: bool,
    pub col_order: Vec<u8>,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct FolderPrefs {
    pub view: Option<String>,
    pub sort: Option<String>,
    pub descending: Option<bool>,
    pub w_mtime: Option<f32>,
    pub w_type: Option<f32>,
    pub w_size: Option<f32>,
}

impl Default for LayoutPrefs {
    fn default() -> Self {
        Self {
            view: "list".into(),
            density: 1,
            grouped: false,
            show_hidden: false,
            show_ext: true,
            dual: false,
            preview_pane: true,
            w_mtime: 118.0,
            w_type: 88.0,
            w_size: 76.0,
            col_mtime: true,
            col_type: true,
            col_size: true,
            col_order: vec![1, 2, 3],
        }
    }
}

pub(super) fn normalize_order(raw: &[u8]) -> [u8; 3] {
    if raw.len() == 3 && {
        let mut sorted = raw.to_vec();
        sorted.sort_unstable();
        sorted == [1, 2, 3]
    } {
        [raw[0], raw[1], raw[2]]
    } else {
        [1, 2, 3]
    }
}

pub(super) struct FilesState {
    owner: Owner,
    analysis: Signal<bool>,
    focus: Signal<usize>,
    show_hidden: Signal<bool>,
    pub(super) grouped: Signal<bool>,
    pub(super) show_ext: Signal<bool>,
    pub(super) density: Signal<usize>,
    pub(super) layout_open: Signal<bool>,
    pub(super) w_mtime: Signal<f32>,
    pub(super) w_type: Signal<f32>,
    pub(super) w_size: Signal<f32>,
    pub(super) col_mtime: Signal<bool>,
    pub(super) col_type: Signal<bool>,
    pub(super) col_size: Signal<bool>,
    pub(super) col_order: Signal<[u8; 3]>,
    pub(super) col_drag: Signal<u8>,
    pub(super) col_drag_x: Signal<f32>,
    pub(super) col_skip_sort: Signal<bool>,
    pub(super) ctx_sub: Signal<bool>,
    pub(super) tab_backs: Signal<Vec<Vec<String>>>,
    pub(super) tab_forwards: Signal<Vec<Vec<String>>>,
    pub(super) folders: Signal<std::collections::HashMap<String, FolderPrefs>>,
    pub(super) resize_col: Signal<u8>,
    pub(super) resize_x: Signal<f32>,
    pub(super) resize_w: Signal<f32>,
    pub(super) width: Signal<f32>,
    pub(super) preview_text: Signal<Option<String>>,
    pub(super) preview_path: Signal<String>,
    pub(super) preview_error: Signal<Option<String>>,
    pending_path: std::cell::RefCell<Option<String>>,
    panes: [Pane; 2],
    split: Signal<usize>,
    pub(super) dual: Signal<bool>,
    pub(super) preview_pane: Signal<bool>,
    pub(super) sort_open: Signal<bool>,
    pub(super) drag_start: Signal<Option<Rc<panes::DragStart>>>,
    pub(super) drag: Signal<Option<Rc<panes::DragInfo>>>,
    pub(super) drag_pos: Signal<(f32, f32)>,
    pub(super) drop_target: Signal<Option<String>>,
    pub(super) hover_seq: Signal<u32>,
    pub(super) last_hover_seq: Signal<u32>,
    pub(super) tabs: Signal<Vec<String>>,
    pub(super) tab: Signal<usize>,
    pub(super) quicklook: Signal<bool>,
    ql_path: Signal<String>,
    pub(super) ql_text: Signal<Option<String>>,
    pub(super) ql_error: Signal<Option<String>>,
    pub(super) ctx: Signal<Option<Rc<panes::CtxMenu>>>,
    bookmarks: Signal<Vec<String>>,
    shelf: Signal<Vec<String>>,
    busy: Signal<bool>,
    #[cfg(target_arch = "wasm32")]
    upload_progress: Signal<Option<(usize, usize)>>,
    notice: Signal<Option<(Tone, String)>>,
    action: Signal<Option<Rc<Action>>>,
    editor: editor::Document,
    scan: scan::Scan,
    pub(super) batch_rename: Signal<Option<Rc<batch::BatchRename>>>,
    search: search::SearchState,
    columns: columns::ColumnsState,
}

impl FilesState {
    pub(super) fn new() -> Files {
        let owner = Owner::current();
        let focus = signal(0);
        #[cfg(target_arch = "wasm32")]
        let prefs = browser::layout().unwrap_or_default();
        #[cfg(not(target_arch = "wasm32"))]
        let prefs = LayoutPrefs::default();
        let show_hidden = signal(prefs.show_hidden);
        let view = SharedString::from(match prefs.view.as_str() {
            "grid" | "large" | "gallery" | "columns" => prefs.view.clone(),
            _ => "list".to_string(),
        });
        #[cfg(target_arch = "wasm32")]
        let folders = browser::folders().unwrap_or_default();
        #[cfg(not(target_arch = "wasm32"))]
        let folders: std::collections::HashMap<String, FolderPrefs> =
            std::collections::HashMap::new();
        #[cfg(target_arch = "wasm32")]
        let bookmarks = browser::bookmarks().unwrap_or_default();
        #[cfg(not(target_arch = "wasm32"))]
        let bookmarks = Vec::new();
        let folder_signal = signal(folders);
        let order = normalize_order(&prefs.col_order);
        let w_mtime = signal(prefs.w_mtime.clamp(64.0, 280.0));
        let w_type = signal(prefs.w_type.clamp(56.0, 220.0));
        let w_size = signal(prefs.w_size.clamp(48.0, 200.0));
        let panes = [
            Pane::new(
                owner,
                focus,
                show_hidden,
                folder_signal,
                w_mtime,
                w_type,
                w_size,
                0,
                "/",
            ),
            Pane::new(
                owner,
                focus,
                show_hidden,
                folder_signal,
                w_mtime,
                w_type,
                w_size,
                1,
                "/home",
            ),
        ];
        for pane in panes {
            pane.view.set(view.clone());
        }
        Rc::new(Self {
            owner,
            analysis: signal(false),
            focus,
            show_hidden,
            grouped: signal(prefs.grouped),
            show_ext: signal(prefs.show_ext),
            density: signal(prefs.density.min(2)),
            layout_open: signal(false),
            w_mtime,
            w_type,
            w_size,
            col_mtime: signal(prefs.col_mtime),
            col_type: signal(prefs.col_type),
            col_size: signal(prefs.col_size),
            col_order: signal(order),
            col_drag: signal(0_u8),
            col_drag_x: signal(0.0_f32),
            col_skip_sort: signal(false),
            ctx_sub: signal(false),
            tab_backs: signal(vec![Vec::new()]),
            tab_forwards: signal(vec![Vec::new()]),
            folders: folder_signal,
            resize_col: signal(0_u8),
            resize_x: signal(0.0_f32),
            resize_w: signal(0.0_f32),
            width: signal(0.0_f32),
            preview_text: signal(None),
            preview_path: signal(String::new()),
            preview_error: signal(None),
            pending_path: Default::default(),
            panes,
            split: signal(0),
            dual: signal(prefs.dual),
            preview_pane: signal(prefs.preview_pane),
            sort_open: signal(false),
            drag_start: signal(None),
            drag: signal(None),
            drag_pos: signal((0.0_f32, 0.0_f32)),
            drop_target: signal(None),
            hover_seq: signal(0_u32),
            last_hover_seq: signal(0_u32),
            tabs: signal(vec!["/".to_string()]),
            tab: signal(0),
            quicklook: signal(false),
            ql_path: signal(String::new()),
            ql_text: signal(None),
            ql_error: signal(None),
            ctx: signal(None),
            bookmarks: signal(bookmarks),
            shelf: signal(Vec::new()),
            busy: signal(false),
            #[cfg(target_arch = "wasm32")]
            upload_progress: signal(None),
            notice: signal(None),
            action: signal(None),
            editor: editor::Document::new(),
            scan: scan::Scan::new(owner),
            batch_rename: signal(None),
            search: search::SearchState::new(),
            columns: columns::ColumnsState::new(),
        })
    }

    pub(super) fn save_layout(&self) {
        #[cfg(target_arch = "wasm32")]
        browser::store_layout(&LayoutPrefs {
            view: self.panes[0].view.with(|v| v.to_string()),
            density: self.density.get_untracked(),
            grouped: self.grouped.get_untracked(),
            show_hidden: self.show_hidden.get_untracked(),
            show_ext: self.show_ext.get_untracked(),
            dual: self.dual.get_untracked(),
            preview_pane: self.preview_pane.get_untracked(),
            w_mtime: self.w_mtime.get_untracked(),
            w_type: self.w_type.get_untracked(),
            w_size: self.w_size.get_untracked(),
            col_mtime: self.col_mtime.get_untracked(),
            col_type: self.col_type.get_untracked(),
            col_size: self.col_size.get_untracked(),
            col_order: self.col_order.get_untracked().to_vec(),
        });
    }

    pub(super) fn save_folders(&self) {
        #[cfg(target_arch = "wasm32")]
        browser::store_folders(&self.folders.get_untracked());
    }

    pub(super) fn request_path(&self, path: String) {
        self.pending_path.replace(Some(path));
    }

    fn current(&self) -> Pane {
        self.panes[self.focus.get()]
    }

    fn refresh(&self) {
        for p in self.panes {
            p.load();
        }
    }

    fn error(&self, message: String) {
        self.notice.set(Some((Tone::Danger, message)));
    }

    fn start(&self) -> bool {
        if self.busy.get_untracked() {
            return false;
        }
        self.busy.set(true);
        self.notice.set(None);
        true
    }
}

pub(super) fn copy_text(owner: Owner, text: &str, report: impl FnOnce(Tone, String) + 'static) {
    let done = move |result: Result<(), String>| match result {
        Ok(()) => report(Tone::Success, nsh_core::t!("system5_copy_done")),
        Err(reason) => report(
            Tone::Danger,
            nsh_core::t!("system5_copy_failed", reason = reason),
        ),
    };
    #[cfg(target_arch = "wasm32")]
    match browser::copy_text(text) {
        Ok(write) => crate::spawn_root(owner, async move {
            done(write.await.map(|_| ()).map_err(browser::clipboard_error));
        }),
        Err(error) => done(Err(error)),
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (owner, text);
        done(Err(nsh_core::t!("system5_copy_browser_only")));
    }
}

pub(super) fn copy_button(
    label: String,
    value: impl Fn() -> String + 'static,
    report: impl Fn(Tone, String) + Clone + 'static,
) -> nsh_base::ButtonElement {
    let owner = Owner::current();
    icon_button(
        Icon::Copy,
        label.clone(),
        || false,
        || false,
        move || {
            copy_text(owner, &value(), report.clone());
        },
    )
    .tooltip(text_tooltip(label))
}

pub(super) fn inline_feedback(notice: Signal<Option<(Tone, String)>>) -> impl IntoElement {
    when(
        move || notice.with(Option::is_some),
        move || {
            inline_alert(
                move || {
                    notice.with(|entry| {
                        entry
                            .as_ref()
                            .map(|(_, msg)| msg.clone())
                            .unwrap_or_default()
                    })
                },
                move || notice.with(|entry| entry.as_ref().map_or(Tone::Muted, |(tone, _)| *tone)),
            )
        },
    )
}

fn encode(input: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

// 用公共传输层处理会话、CSRF 和 401，同时保留文件接口的错误码。
async fn request<T: DeserializeOwned>(
    method: &str,
    endpoint: &str,
    body: Option<&Value>,
) -> Result<T, String> {
    let (status, raw) = crate::api_send(
        method,
        &format!("/api/v1/files/{endpoint}"),
        body,
        crate::session_token().as_deref(),
        crate::session_csrf().as_deref(),
    )
    .await?;
    if status == 413 {
        return Err(nsh_core::t!("files_ui.too_large"));
    }
    if status == 409
        && let Ok(err) = serde_json::from_str::<crate::ApiErrorEnvelope>(&raw)
    {
        return Err(match err.error.code.as_str() {
            "file_conflict" => nsh_core::t!("files_ui.conflict"),
            "file_changed" => nsh_core::t!("files_ui.changed", detail = err.error.message),
            _ => err.error.message,
        });
    }
    crate::decode_api(status, &raw)
}

fn row() -> View {
    view().flex_row().items_center().gap(px(6.0))
}

fn heading(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_size(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground)
}

fn hint(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_size(px(12.0))
        .text_color(move || theme().muted_foreground)
}

fn small_button(
    label: impl IntoReactive<SharedString> + 'static,
    press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button_secondary_state(label, || false, press)
        .h(px(26.0))
        .px(px(7.0))
}

fn errors(error: Signal<Option<String>>) -> impl IntoElement {
    when(
        move || error.with(Option::is_some),
        move || inline_alert(move || error.get().unwrap_or_default(), || Tone::Danger),
    )
}

static PENDING_FILES_PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(super) fn set_pending_path(path: String) {
    if let Ok(mut slot) = PENDING_FILES_PATH.lock() {
        *slot = Some(path);
    }
}

pub(super) fn take_pending_path() -> Option<String> {
    PENDING_FILES_PATH
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

pub(super) fn files_page(
    state: Files,
    open_terminal: impl Fn(String) + 'static,
) -> impl IntoElement {
    if let Some(path) = state.pending_path.take() {
        state.analysis.set(false);
        let focus = state.focus.get_untracked();
        state.panes[focus].go(path);
        state.panes[1 - focus].load();
    } else {
        state.refresh();
    }
    let FilesState {
        notice,
        busy,
        action,
        ..
    } = *state;
    let panes = state.clone();
    let resize_move = state.clone();
    let resize_up = state.clone();
    let ghost = state.clone();
    let ghost_show = ghost.clone();
    let kb = state.clone();
    let open_terminal: Rc<dyn Fn(String)> = Rc::new(open_terminal);
    let open_for_manager = open_terminal.clone();
    let shortcuts = |key: &'static str, kb: Files, action: fn(&Files)| {
        on_key_with(
            key,
            KeyOptions {
                when: nsh_core::keymap::When::NotEditing,
                ..Default::default()
            },
            move |_| {
                if kb.quicklook.get_untracked()
                    || kb.ctx.with(Option::is_some)
                    || kb.analysis.get_untracked()
                    || kb.action.with_untracked(Option::is_some)
                    || kb.batch_rename.with_untracked(Option::is_some)
                    || kb.editor.is_open()
                    || kb.search.is_open()
                {
                    return;
                }
                action(&kb);
            },
        );
    };
    shortcuts("space", kb.clone(), |kb| {
        let focused = kb.focus.get_untracked().min(1);
        if let Some(entry) = kb.panes[focused].selected.get_untracked() {
            panes::open_quicklook(kb, entry);
        }
    });
    shortcuts("down", kb.clone(), |kb| {
        let focused = kb.focus.get_untracked().min(1);
        kb.panes[focused].move_selection(1);
    });
    shortcuts("up", kb.clone(), |kb| {
        let focused = kb.focus.get_untracked().min(1);
        kb.panes[focused].move_selection(-1);
    });
    shortcuts("enter", kb.clone(), |kb| {
        let focused = kb.focus.get_untracked().min(1);
        kb.panes[focused].open_selected(kb);
    });
    shortcuts("backspace", kb.clone(), |kb| {
        let focused = kb.focus.get_untracked().min(1);
        kb.panes[focused].up_nav();
    });
    shortcuts("delete", kb.clone(), |kb| {
        let focused = kb.focus.get_untracked().min(1);
        if let Some(entry) = kb.panes[focused].selected.get_untracked() {
            actions::plan(kb.clone(), vec![entry.path.clone()]);
        }
    });
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .relative()
        .flex_col()
        .gap(px(0.0))
        .px(px(0.0))
        .py(px(0.0))
        .child(when(
            move || notice.with(Option::is_some),
            move || {
                row()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_wrap()
                    .px(px(10.0))
                    .py(px(6.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(inline_alert(
                                move || notice.get().map(|(_, msg)| msg).unwrap_or_default(),
                                move || notice.with(|n| n.as_ref().map_or(Tone::Muted, |n| n.0)),
                            )),
                    )
                    .child(small_button(nsh_core::t!("files_ui.close"), move || {
                        notice.set(None)
                    }))
            },
        ))
        .child(when(
            move || busy.get() && action.with(Option::is_none),
            || crate::ui_layout::loading_state(nsh_core::t!("infra4_processing")),
        ))
        .child(panes::manager(panes.clone(), open_for_manager.clone()))
        .on_mouse_move(move |e: &MouseEvent| {
            let dragged = resize_move.col_drag.get_untracked();
            if dragged != 0 {
                let x = e.page_position.x.0;
                let dx = x - resize_move.col_drag_x.get_untracked();
                if dx.abs() > 6.0 {
                    resize_move.col_skip_sort.set(true);
                }
                let order = resize_move.col_order.get_untracked();
                if let Some(idx) = order.iter().position(|kind| *kind == dragged) {
                    let width_of = |kind: u8| match kind {
                        1 => resize_move.w_mtime.get_untracked(),
                        2 => resize_move.w_type.get_untracked(),
                        _ => resize_move.w_size.get_untracked(),
                    };
                    let current = width_of(dragged);
                    if idx + 1 < 3 && dx > (current + width_of(order[idx + 1])) * 0.5 {
                        let mut next = order;
                        next.swap(idx, idx + 1);
                        resize_move.col_order.set(next);
                        resize_move.col_drag_x.set(x);
                        resize_move.save_layout();
                    } else if idx > 0 && dx < -(current + width_of(order[idx - 1])) * 0.5 {
                        let mut next = order;
                        next.swap(idx, idx - 1);
                        resize_move.col_order.set(next);
                        resize_move.col_drag_x.set(x);
                        resize_move.save_layout();
                    }
                }
                return;
            }
            let col = resize_move.resize_col.get_untracked();
            if col != 0 {
                let _ = e.pressed_button;
                let dx = e.page_position.x.0 - resize_move.resize_x.get_untracked();
                let width = resize_move.resize_w.get_untracked() + dx;
                match col {
                    1 => resize_move.w_mtime.set(width.clamp(64.0, 280.0)),
                    2 => resize_move.w_type.set(width.clamp(56.0, 220.0)),
                    _ => resize_move.w_size.set(width.clamp(48.0, 200.0)),
                }
                return;
            }
            let seq = resize_move.hover_seq.get_untracked();
            let seen = resize_move.last_hover_seq.get_untracked();
            if seq != seen {
                resize_move.last_hover_seq.set(seq);
            } else if resize_move.drag.with_untracked(Option::is_some)
                && resize_move.drop_target.with_untracked(Option::is_some)
            {
                resize_move.drop_target.set(None);
            }
            if let Some(start) = resize_move.drag_start.with_untracked(|s| s.clone()) {
                let px_x = e.page_position.x.0;
                let px_y = e.page_position.y.0;
                let active = resize_move.drag.with_untracked(Option::is_some);
                if active || (px_x - start.x).abs().max((px_y - start.y).abs()) > 6.0 {
                    if !active {
                        resize_move.drag.set(Some(Rc::new(panes::DragInfo {
                            paths: start.paths.clone(),
                            label: start.label.clone(),
                            confirm: start.confirm,
                        })));
                    }
                    resize_move.drag_pos.set((e.position.x.0, e.position.y.0));
                }
            }
        })
        .on_mouse_up(move |_: &MouseEvent| {
            if resize_up.col_drag.get_untracked() != 0 {
                resize_up.col_drag.set(0);
            }
            if resize_up.resize_col.get_untracked() != 0 {
                resize_up.resize_col.set(0);
                resize_up.save_layout();
                let path = resize_up.current().path();
                let (wm, wt, ws) = (
                    resize_up.w_mtime.get_untracked(),
                    resize_up.w_type.get_untracked(),
                    resize_up.w_size.get_untracked(),
                );
                resize_up.folders.update(|m| {
                    let entry = m.entry(path).or_default();
                    entry.w_mtime = Some(wm);
                    entry.w_type = Some(wt);
                    entry.w_size = Some(ws);
                });
                resize_up.save_folders();
            }
            if resize_up.drag_start.with_untracked(Option::is_some) {
                let info = resize_up.drag.with_untracked(|d| d.clone());
                let dest = resize_up.drop_target.with_untracked(|t| t.clone());
                resize_up.drag_start.set(None);
                resize_up.drag.set(None);
                resize_up.drop_target.set(None);
                if let (Some(info), Some(dest)) = (info, dest) {
                    actions::transfer_to(&resize_up, info.paths.clone(), dest, true, info.confirm);
                }
            }
        })
        .child(when(
            move || ghost_show.drag.with(Option::is_some),
            move || {
                let pos = ghost.drag_pos;
                let info_state = ghost.clone();
                view()
                    .absolute()
                    .left(move || px(pos.get().0 + 14.0))
                    .top(move || px(pos.get().1 + 14.0))
                    .pointer_events(nsh_core::PointerEvents::None)
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(move || theme().primary)
                    .child(
                        text(move || {
                            info_state
                                .drag
                                .with(|d| d.as_ref().map(|i| i.label.clone()).unwrap_or_default())
                        })
                        .text_size(px(12.0))
                        .text_color(move || theme().card),
                    )
            },
        ))
        .child(panes::quicklook(state.clone()))
        .child(panes::context_menu(state.clone(), open_terminal.clone()))
        .child(actions::dialogs(state.clone()))
        .child(batch::dialog(state.clone()))
        .child(search::overlay(state.clone()))
        .child(editor::overlay(state))
}
