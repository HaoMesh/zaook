use super::*;
use crate::icons::{FileKind, Icon, file_icon, file_kind, ui_icon};
use nsh_base::{
    ContextMenuEvents, HandleEdge, context_menu, dialog, menu_item, menu_separator, pagination,
    resize_handle, submenu,
};
use nsh_core::geometry::Axis;

const PAGE_SIZE: usize = 80;
const PREVIEW_MONO: &str = "Consolas, 'Cascadia Mono', 'JetBrains Mono', 'SFMono-Regular', Menlo, Monaco, 'Liberation Mono', 'Courier New', monospace";

#[derive(Deserialize, PartialEq, Eq, Hash)]
pub(crate) struct Entry {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub mode: String,
    pub(super) size: u64,
    pub(super) mtime_ms: i64,
    symlink_target: Option<String>,
}

#[derive(PartialEq)]
pub(crate) struct DragStart {
    pub paths: Vec<String>,
    pub label: String,
    pub confirm: bool,
    pub x: f32,
    pub y: f32,
}

#[derive(PartialEq)]
pub(crate) struct DragInfo {
    pub paths: Vec<String>,
    pub label: String,
    pub confirm: bool,
}

#[derive(Clone)]
pub(super) struct FileMenu {
    pub open_terminal: Rc<dyn Fn(String)>,
    pub menu_open: Signal<bool>,
}

#[derive(Deserialize)]
struct Listing {
    path: String,
    total: usize,
    entries: Vec<Entry>,
}

#[derive(Clone, PartialEq)]
struct Query {
    path: String,
    page: u32,
    sort: &'static str,
    descending: bool,
    q: String,
    ext: String,
}

impl Query {
    fn endpoint(&self, show_hidden: bool) -> String {
        format!(
            "list?path={}&page={}&page_size={PAGE_SIZE}&sort={}&order={}&q={}&ext={}&show_hidden={}",
            encode(&self.path),
            self.page,
            self.sort,
            if self.descending { "desc" } else { "asc" },
            encode(&self.q),
            encode(&self.ext),
            if show_hidden { 1 } else { 0 }
        )
    }
}

#[derive(Clone, Copy)]
pub(super) struct Pane {
    owner: Owner,
    focus: Signal<usize>,
    show_hidden: Signal<bool>,
    folders: Signal<std::collections::HashMap<String, super::FolderPrefs>>,
    w_mtime: Signal<f32>,
    w_type: Signal<f32>,
    w_size: Signal<f32>,
    /// Live width of this pane, used to project detail columns responsively
    /// without touching saved column preferences.
    width: Signal<f32>,
    id: usize,
    query: Signal<Query>,
    search: Signal<String>,
    extension: Signal<String>,
    history: Signal<Vec<String>>,
    back: Signal<Vec<String>>,
    forward: Signal<Vec<String>>,
    entries: Signal<Vec<Rc<Entry>>>,
    total: Signal<usize>,
    pub selected: Signal<Option<Rc<Entry>>>,
    pub view: Signal<SharedString>,
    pub marked: Signal<Vec<String>>,
    loading: Signal<bool>,
    error: Signal<Option<String>>,
    sequence: Signal<u64>,
    pending_select: Signal<Option<String>>,
}

impl Pane {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owner: Owner,
        focus: Signal<usize>,
        show_hidden: Signal<bool>,
        folders: Signal<std::collections::HashMap<String, super::FolderPrefs>>,
        w_mtime: Signal<f32>,
        w_type: Signal<f32>,
        w_size: Signal<f32>,
        id: usize,
        path: &str,
    ) -> Self {
        Self {
            owner,
            focus,
            show_hidden,
            folders,
            w_mtime,
            w_type,
            w_size,
            width: signal(1000.0),
            id,
            query: signal(Query {
                path: path.into(),
                page: 1,
                sort: "name",
                descending: false,
                q: String::new(),
                ext: String::new(),
            }),
            search: signal(String::new()),
            extension: signal(String::new()),
            history: signal(Vec::new()),
            back: signal(Vec::new()),
            forward: signal(Vec::new()),
            entries: signal(Vec::new()),
            total: signal(0),
            selected: signal(None),
            view: signal(SharedString::from("list")),
            marked: signal(Vec::new()),
            loading: signal(false),
            error: signal(None),
            sequence: signal(0),
            pending_select: signal(None),
        }
    }

    pub fn path(self) -> String {
        self.query.with(|q| q.path.clone())
    }

    fn pages(self) -> u32 {
        u32::try_from(self.total.get().div_ceil(PAGE_SIZE).max(1)).unwrap_or(u32::MAX)
    }

    pub fn load(self) {
        let seq = self.sequence.get_untracked() + 1;
        self.sequence.set(seq);
        self.selected.set(None);
        self.marked.set(Vec::new());
        self.error.set(None);
        self.loading.set(true);
        self.entries.set(Vec::new());
        let show_hidden = self.show_hidden.get_untracked();
        let endpoint = self.query.with_untracked(|q| q.endpoint(show_hidden));
        crate::spawn_root(self.owner, async move {
            let response = request::<Listing>("GET", &endpoint, None).await;
            if self.sequence.get_untracked() != seq {
                return;
            }
            match response {
                Ok(list) => {
                    self.total.set(list.total);
                    let pages = self.pages();
                    if self.query.with_untracked(|q| q.page > pages) {
                        self.query.update(|q| q.page = pages);
                        self.load();
                        return;
                    }
                    self.history.update(|items| {
                        items.retain(|path| path != &list.path);
                        items.insert(0, list.path);
                        items.truncate(20);
                    });
                    let entries: Vec<Rc<Entry>> = list.entries.into_iter().map(Rc::new).collect();
                    if let Some(want) = self.pending_select.with_untracked(|v| v.clone()) {
                        self.pending_select.set(None);
                        if let Some(hit) = entries.iter().find(|e| e.path == want) {
                            self.selected.set(Some(hit.clone()));
                        }
                    }
                    self.entries.set(entries);
                }
                Err(e) => {
                    self.total.set(0);
                    self.error.set(Some(e));
                }
            }
            self.loading.set(false);
        });
    }

    fn jump(self, path: String) {
        self.focus.set(self.id);
        self.search.set(String::new());
        self.extension.set(String::new());
        let pref = self.folders.with_untracked(|m| m.get(&path).cloned());
        if let Some(pref) = &pref {
            if let Some(view) = &pref.view {
                self.view.set(SharedString::from(view.clone()));
            }
            if let Some(w) = pref.w_mtime {
                self.w_mtime.set(w.clamp(64.0, 280.0));
            }
            if let Some(w) = pref.w_type {
                self.w_type.set(w.clamp(56.0, 220.0));
            }
            if let Some(w) = pref.w_size {
                self.w_size.set(w.clamp(48.0, 200.0));
            }
        }
        self.query.update(|q| {
            q.path = path;
            q.page = 1;
            q.q.clear();
            q.ext.clear();
            if let Some(pref) = &pref {
                if let Some(sort) = pref.sort.as_deref() {
                    q.sort = match sort {
                        "mtime" => "mtime",
                        "size" => "size",
                        _ => "name",
                    };
                }
                if let Some(descending) = pref.descending {
                    q.descending = descending;
                }
            }
        });
        self.load();
    }

    fn remember_sort(self) {
        let path = self.path();
        let (sort, descending) = self
            .query
            .with_untracked(|q| (q.sort.to_string(), q.descending));
        self.folders.update(|m| {
            let entry = m.entry(path).or_default();
            entry.sort = Some(sort);
            entry.descending = Some(descending);
        });
        #[cfg(target_arch = "wasm32")]
        super::browser::store_folders(&self.folders.get_untracked());
    }

    pub fn go(self, path: String) {
        let current = self.path();
        if current != path {
            self.back.update(|items| {
                items.push(current);
                if items.len() > 50 {
                    items.remove(0);
                }
            });
            self.forward.set(Vec::new());
        }
        self.jump(path);
    }

    pub fn reveal(self, dir: String, select: Option<String>) {
        self.pending_select.set(select);
        self.go(dir);
    }

    pub fn can_back(self) -> bool {
        self.back.with(|v| !v.is_empty())
    }

    pub fn can_forward(self) -> bool {
        self.forward.with(|v| !v.is_empty())
    }

    pub fn back_nav(self) {
        let mut prev = None;
        self.back.update(|items| prev = items.pop());
        if let Some(path) = prev {
            let current = self.path();
            self.forward.update(|items| {
                items.push(current);
                if items.len() > 50 {
                    items.remove(0);
                }
            });
            self.jump(path);
        }
    }

    pub fn forward_nav(self) {
        let mut next = None;
        self.forward.update(|items| next = items.pop());
        if let Some(path) = next {
            let current = self.path();
            self.back.update(|items| {
                items.push(current);
                if items.len() > 50 {
                    items.remove(0);
                }
            });
            self.jump(path);
        }
    }

    pub fn up_nav(self) {
        let current = self.path();
        if current == "/" {
            return;
        }
        let parent = current
            .rsplit_once('/')
            .map(|(head, _)| {
                if head.is_empty() {
                    "/".to_string()
                } else {
                    head.to_string()
                }
            })
            .unwrap_or_else(|| "/".to_string());
        self.go(parent);
    }

    fn submit(self) {
        self.focus.set(self.id);
        self.query.update(|q| {
            q.q = self.search.get_untracked();
            q.ext = self
                .extension
                .get_untracked()
                .trim()
                .trim_start_matches('.')
                .to_string();
            q.page = 1;
        });
        self.load();
    }

    pub(super) fn select(self, item: Rc<Entry>) {
        self.focus.set(self.id);
        self.selected.set(Some(item));
    }

    pub(super) fn pane_id(self) -> usize {
        self.id
    }

    pub(super) fn open(self, state: &Files, item: Rc<Entry>) {
        self.select(item.clone());
        match item.kind.as_str() {
            "dir" => self.go(item.path.clone()),
            "file" => {
                // 文本/代码进入编辑器，图片等二进制文件走 Quick Look 预览。
                let fk = file_kind(&item.name, &item.kind);
                if fk.is_text_previewable() {
                    editor::open(state.clone(), item.path.clone());
                } else {
                    open_quicklook(state, item);
                }
            }
            _ => {}
        }
    }

    /// 键盘上/下移动当前选中项；无选中时从首项（向下）或末项（向上）开始。
    pub fn move_selection(self, delta: i32) {
        let items = self.entries.get_untracked();
        if items.is_empty() {
            return;
        }
        let current = self
            .selected
            .get_untracked()
            .and_then(|sel| items.iter().position(|e| e.path == sel.path));
        let next = match current {
            Some(i) => (i as i32 + delta).clamp(0, items.len() as i32 - 1) as usize,
            None if delta >= 0 => 0,
            None => items.len() - 1,
        };
        self.select(items[next].clone());
    }

    /// 打开当前选中项（目录进入、文本编辑、其它文件 Quick Look）。
    pub fn open_selected(self, state: &Files) {
        if let Some(entry) = self.selected.get_untracked() {
            self.open(state, entry);
        }
    }

    fn go_page(self, page: u32) {
        self.focus.set(self.id);
        if page == 0 || page > self.pages() || self.query.with_untracked(|q| q.page == page) {
            return;
        }
        self.query.update(|q| q.page = page);
        self.load();
    }

    pub fn focus_pane(self) {
        self.focus.set(self.id);
    }

    pub fn sort_state(self) -> (&'static str, bool) {
        self.query.with(|q| (q.sort, q.descending))
    }

    pub fn set_sort(self, key: &'static str, descending: bool) {
        self.focus.set(self.id);
        self.query.update(|q| {
            q.sort = key;
            q.descending = descending;
            q.page = 1;
        });
        self.remember_sort();
        self.load();
    }

    fn sort(self, key: &'static str) {
        self.focus.set(self.id);
        self.query.update(|q| {
            q.descending = q.sort == key && !q.descending;
            q.sort = key;
            q.page = 1;
        });
        self.remember_sort();
        self.load();
    }

    pub fn toggle_mark(self, path: String) {
        self.focus.set(self.id);
        self.marked.update(|items| {
            if let Some(index) = items.iter().position(|p| p == &path) {
                items.remove(index);
            } else {
                items.push(path);
            }
        });
    }

    pub fn is_marked(self, path: &str) -> bool {
        self.marked.with(|v| v.iter().any(|p| p == path))
    }

    pub fn all_page_marked(self) -> bool {
        self.entries.with(|es| {
            !es.is_empty() && self.marked.with(|m| es.iter().all(|e| m.contains(&e.path)))
        })
    }

    pub fn toggle_mark_all_page(self) {
        self.focus.set(self.id);
        let all = self.all_page_marked();
        let paths: Vec<String> = self
            .entries
            .with(|es| es.iter().map(|e| e.path.clone()).collect());
        self.marked.update(|items| {
            if all {
                items.retain(|p| !paths.iter().any(|path| path == p));
            } else {
                for path in &paths {
                    if !items.iter().any(|p| p == path) {
                        items.push(path.clone());
                    }
                }
            }
        });
    }

    pub fn clear_marked(self) {
        self.marked.set(Vec::new());
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn local_time(ms: i64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        date.get_full_year(),
        date.get_month() + 1,
        date.get_date(),
        date.get_hours(),
        date.get_minutes()
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn local_time(ms: i64) -> String {
    let mut time = crate::pages::format_datetime_utc8(ms.max(0) as u64);
    time.truncate(16);
    time
}

mod workspace;

// (显示名称, 绝对路径)；根目录独立，隐藏祖先由省略号打开。
fn breadcrumbs(path: &str) -> Vec<(String, String)> {
    let mut parts = vec![("/".into(), "/".into())];
    let mut full = String::new();
    for part in path.split('/').filter(|s| !s.is_empty()) {
        full.push('/');
        full.push_str(part);
        parts.push((part.into(), full.clone()));
    }
    parts
}

fn nav_button(
    icon: Icon,
    label: String,
    disabled: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .w(px(28.0))
        .h(px(28.0))
        .flex_none()
        .rounded(px(6.0))
        .flex_row()
        .items_center()
        .justify_center()
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.35))
        .hover(|s| s.bg(move || theme().accent))
        .child(ui_icon(icon, 16.0).text_color(move || theme().foreground))
        .accessibility_label(label.clone())
        .tooltip(text_tooltip(label))
        .on_press(press)
}

fn path_bar(state: Files, p: Pane) -> View {
    let action = state.action;
    let dual = state.dual;
    let crumb_base = state.clone();
    let crumb_items = each(
        move || {
            let mut parts = breadcrumbs(&p.path());
            if parts.len() > 5 {
                let end = parts.len() - 2;
                parts.splice(2..end, [(nsh_core::t!("files_ui.more"), String::new())]);
            }
            parts
        },
        |part: &(String, String)| part.1.clone(),
        move |item, idx| {
            let is_last = item.with(|it| it.1 == p.path());
            let crumb_hover = crumb_base.clone();
            let crumb_hl = crumb_base.clone();
            let crumb_drop = move || {
                let path = item.get().1;
                !path.is_empty()
                    && crumb_hl
                        .drop_target
                        .with(|t| t.as_deref() == Some(path.as_str()))
            };
            let cell = button()
                .h(px(24.0))
                .px(px(6.0))
                .rounded(px(5.0))
                .flex_row()
                .items_center()
                .bg(move || {
                    if crumb_drop() {
                        theme().primary.opacity(0.18)
                    } else {
                        theme().background.opacity(0.0)
                    }
                })
                .hover(|s| s.bg(move || theme().accent))
                .on_mouse_move(move |e: &MouseEvent| {
                    let path = item.get_untracked().1;
                    hover_target(
                        &crumb_hover,
                        &path,
                        true,
                        e.page_position.x.0,
                        e.page_position.y.0,
                    );
                })
                .on_press(move || {
                    let path = item.get_untracked().1;
                    if path.is_empty() {
                        p.focus.set(p.id);
                        let parts = breadcrumbs(&p.path());
                        if parts.len() > 4 {
                            let paths = parts[2..parts.len() - 2]
                                .iter()
                                .map(|(_, path)| path.clone())
                                .collect();
                            action.set(Some(Rc::new(Action::Ancestors(p.id, paths))));
                        }
                    } else {
                        p.go(path);
                    }
                })
                .child(
                    text(move || item.get().0)
                        .text_size(px(12.0))
                        .font_weight(if is_last {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(move || {
                            if is_last {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        }),
                );
            view()
                .flex_row()
                .items_center()
                .gap(px(1.0))
                .child(when(
                    move || idx.get() > 0,
                    move || {
                        ui_icon(Icon::ChevronRight, 12.0)
                            .text_color(move || theme().muted_foreground)
                    },
                ))
                .child(cell)
        },
    );
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .flex_none()
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .pt(px(6.0))
                .pb(px(2.0))
                .child(when(
                    move || dual.get(),
                    move || {
                        filter_chip(
                            if p.id == 0 {
                                nsh_core::t!("files_ui.left")
                            } else {
                                nsh_core::t!("files_ui.right")
                            },
                            move || p.focus.get() == p.id,
                            move || p.focus.set(p.id),
                        )
                    },
                ))
                .child(nav_button(
                    Icon::ArrowLeft,
                    nsh_core::t!("files_ui.back"),
                    move || p.loading.get() || !p.can_back(),
                    move || p.back_nav(),
                ))
                .child(nav_button(
                    Icon::ArrowRight,
                    nsh_core::t!("files_ui.forward"),
                    move || p.loading.get() || !p.can_forward(),
                    move || p.forward_nav(),
                ))
                .child(nav_button(
                    Icon::ArrowUp,
                    nsh_core::t!("files_ui.up"),
                    move || p.loading.get() || p.path() == "/",
                    move || p.up_nav(),
                ))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(30.0))
                        .rounded(px(8.0))
                        .bg(move || theme().muted.opacity(0.35))
                        .overflow_hidden()
                        .child(
                            scroll().horizontal().w_full().h(px(28.0)).child(
                                view()
                                    .h_full()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(1.0))
                                    .px(px(4.0))
                                    .child(crumb_items),
                            ),
                        ),
                )
                .child(copy_button(
                    nsh_core::t!("files_ui.copy_path"),
                    move || p.path(),
                    {
                        let notice = state.notice;
                        move |tone, msg| notice.set(Some((tone, msg)))
                    },
                )),
        )
        // 第二条工具栏固定为单行：横向滚动承载操作按钮，选中项变化不会换行或顶动列表。
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_none()
                .px(px(8.0))
                .pb(px(6.0))
                .child(
                    scroll()
                        .horizontal()
                        .w_full()
                        .min_w(px(0.0))
                        .h(px(30.0))
                        .child(
                            nsh_base::toolbar()
                                .accessibility_label(nsh_core::t!("files_ui.files"))
                                .h_full()
                                .flex_none()
                                .child(actions::pane_actions(state, p)),
                        ),
                ),
        )
}

fn filters(p: Pane) -> View {
    let field = move |label, value: Signal<String>| {
        text_field(label, value, move |v| value.set(v))
            .h(px(28.0))
            .px(px(8.0))
            .on_focus(move || p.focus.set(p.id))
            .on_submit(move |_: &str| p.submit())
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .px(px(8.0))
        .pb(px(6.0))
        .child(
            view()
                .flex_1()
                .min_w(px(140.0))
                .child(field(nsh_core::t!("files_ui.query"), p.search)),
        )
        .child(
            view()
                .w(px(74.0))
                .child(field(nsh_core::t!("files_ui.ext"), p.extension)),
        )
        .child(icon_button(
            Icon::Search,
            nsh_core::t!("files_ui.search"),
            || false,
            || false,
            move || p.submit(),
        ))
}

fn mark_box(
    marked: impl Fn() -> bool + Copy + 'static,
    label: String,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .w(px(18.0))
        .h(px(18.0))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(move || {
            if marked() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if marked() {
                theme().primary
            } else {
                theme().card
            }
        })
        .on_press(press)
        .accessibility_label(label)
        .child(when(marked, move || {
            ui_icon(Icon::Check, 11.0).text_color(move || theme().primary_foreground)
        }))
}

const COL_HANDLE_W: f32 = 9.0;

fn display_name(name: &str, kind: &str, show_ext: bool) -> String {
    if show_ext || kind != "file" {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => stem.to_string(),
        _ => name.to_string(),
    }
}

fn permission_tone(mode: &str) -> Tone {
    let Some(bits) = u32::from_str_radix(mode.trim(), 8).ok() else {
        return Tone::Muted;
    };
    if bits & 0o002 != 0 {
        Tone::Danger
    } else if bits & 0o020 != 0 || bits & 0o6000 != 0 {
        Tone::Warning
    } else {
        Tone::Info
    }
}

fn row_height(density: usize) -> f32 {
    match density {
        0 => 28.0,
        1 => 34.0,
        _ => 42.0,
    }
}

fn column_width(state: &Files, kind: u8) -> Signal<f32> {
    match kind {
        1 => state.w_mtime,
        2 => state.w_type,
        _ => state.w_size,
    }
}

fn column_visible(state: &Files, kind: u8) -> Signal<bool> {
    match kind {
        1 => state.col_mtime,
        2 => state.col_type,
        _ => state.col_size,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ColumnMode {
    Wide,
    Medium,
    Compact,
}

pub(super) fn column_mode(pane_width: f32) -> ColumnMode {
    if pane_width < 560.0 {
        ColumnMode::Compact
    } else if pane_width < 760.0 {
        ColumnMode::Medium
    } else {
        ColumnMode::Wide
    }
}

/// Detail columns projected for the current pane width as `(kind, width cap)`.
/// `None` keeps the saved, drag-resizable width; `Some(cap)` is a derived cap
/// that leaves `column_width` signals untouched for persistence.
/// Called inside `dynamic` so pane layout changes re-project the columns.
pub(super) fn effective_columns(state: &Files, p: Pane) -> Vec<(u8, Option<f32>)> {
    let width = p.width.get();
    match column_mode(width) {
        ColumnMode::Compact => Vec::new(),
        ColumnMode::Medium => {
            if !state.col_size.get() {
                return Vec::new();
            }
            // Filename keeps >45% of the row even with a large saved size width.
            let cap = (width * 0.35).max(48.0);
            vec![(3, Some(cap))]
        }
        ColumnMode::Wide => state
            .col_order
            .get()
            .iter()
            .copied()
            .filter(|kind| column_visible(state, *kind).get())
            .map(|kind| (kind, None))
            .collect(),
    }
}

fn column_resize_handle(state: &Files, kind: u8, width: Signal<f32>) -> AnyElement {
    let from = nsh_core::element::stored(0.0_f32);
    let st_drag = state.clone();
    let st_end = state.clone();
    let label = SharedString::from(match kind {
        1 => t!("files_ui.mtime"),
        2 => t!("files_ui.type_col"),
        _ => t!("files_ui.size"),
    });
    view()
        .absolute()
        .right(px(-3.0))
        .top(px(0.0))
        .w(px(COL_HANDLE_W))
        .h(px(30.0))
        .child(
            resize_handle()
                .axis(Axis::Horizontal)
                .edge(Some(HandleEdge::Trailing))
                .accessibility_label(label)
                .on_drag_start(move || {
                    from.replace(width.get_untracked());
                })
                .on_drag_move(move |by: &Points| {
                    let w = from.get() + by.0;
                    match kind {
                        1 => st_drag.w_mtime.set(w.clamp(64.0, 280.0)),
                        2 => st_drag.w_type.set(w.clamp(56.0, 220.0)),
                        _ => st_drag.w_size.set(w.clamp(48.0, 200.0)),
                    }
                })
                .on_drag_end(move |_: &Points| {
                    st_end.save_layout();
                    st_end.save_column_widths();
                })
                .child(
                    view()
                        .w(px(2.0))
                        .h(px(30.0))
                        .rounded(px(2.0))
                        .bg(move || theme().primary.opacity(0.35)),
                ),
        )
        .into_element()
}

fn header_cell(state: Files, p: Pane, kind: u8, cap: Option<f32>) -> AnyElement {
    let width = column_width(&state, kind);
    let shown_w = move || cap.map_or_else(|| width.get(), |max| width.get().min(max));
    let sort_key: Option<&'static str> = match kind {
        1 => Some("mtime"),
        3 => Some("size"),
        _ => None,
    };
    let title = match kind {
        1 => nsh_core::t!("files_ui.mtime"),
        2 => nsh_core::t!("files_ui.type_col"),
        _ => nsh_core::t!("files_ui.size"),
    };
    let label_title = title.clone();
    let p_q = p;
    let label = view()
        .flex_row()
        .items_center()
        .h_full()
        .flex_1()
        .min_w(px(0.0))
        .child(
            text(move || match sort_key {
                Some(key) => p_q.query.with(|q| {
                    if q.sort != key {
                        label_title.clone()
                    } else if q.descending {
                        nsh_core::t!("files_ui.desc", name = label_title.clone())
                    } else {
                        nsh_core::t!("files_ui.asc", name = label_title.clone())
                    }
                }),
                None => label_title.clone(),
            })
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground),
        );
    let label = label.on_press(move || {
        if let Some(key) = sort_key {
            p.sort(key);
        } else {
            p.focus.set(p.id);
        }
    });
    let cell = view()
        .w(move || px(shown_w()))
        .flex_none()
        .h_full()
        .relative()
        .flex_row()
        .items_center()
        .child(label);
    if cap.is_none() {
        cell.child(column_resize_handle(&state, kind, width))
    } else {
        cell
    }
    .into_element()
}

fn name_header(p: Pane) -> AnyElement {
    let title = nsh_core::t!("files_ui.name");
    let p_q = p;
    view()
        .h_full()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .on_press(move || p.sort("name"))
        .hover(|s| s.opacity(0.75))
        .child(
            text(move || {
                p_q.query.with(|q| {
                    if q.sort != "name" {
                        title.clone()
                    } else if q.descending {
                        nsh_core::t!("files_ui.desc", name = title.clone())
                    } else {
                        nsh_core::t!("files_ui.asc", name = title.clone())
                    }
                })
            })
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground),
        )
        .into_element()
}

fn columns(state: Files, p: Pane) -> View {
    let header_state = state.clone();
    row()
        .w_full()
        .min_w(px(0.0))
        .gap(px(8.0))
        .px(px(8.0))
        .h(px(30.0))
        .flex_none()
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w(px(18.0))
                .flex_none()
                .h_full()
                .flex_row()
                .items_center()
                .child(mark_box(
                    move || p.all_page_marked(),
                    nsh_core::t!("files_ui.select_all_page"),
                    move || p.toggle_mark_all_page(),
                )),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex_row()
                .items_center()
                .child(name_header(p)),
        )
        .child(dynamic(move || {
            let st = header_state.clone();
            let items: Vec<AnyElement> = effective_columns(&st, p)
                .into_iter()
                .map(|(kind, cap)| header_cell(st.clone(), p, kind, cap))
                .collect();
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .h_full()
                .children(items)
                .into_element()
        }))
}

fn entry_row(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> impl IntoElement {
    let open = state.clone();
    let selected = move || {
        p.selected.with(|sel| {
            sel.as_ref()
                .is_some_and(|s| item.with(|e| s.path == e.path))
        })
    };
    let marked = move || item.with(|e| p.is_marked(&e.path));
    let ctx_state = state.clone();
    let drag_state = state.clone();
    let enter_state = state.clone();
    let up_state = state.clone();
    let drop_target = state.drop_target;
    let drop_hover =
        move || item.with(|e| drop_target.with(|t| t.as_deref() == Some(e.path.as_str())));
    let density = state.density;
    let show_ext = state.show_ext;
    let w_mtime = state.w_mtime;
    let w_type = state.w_type;
    let w_size = state.w_size;
    let entry = item.get_untracked();
    let fk = file_kind(&entry.name, &entry.kind);
    let type_label = fk.label();
    let size_label = if entry.kind == "dir" {
        nsh_core::t!("files_ui.dash").to_string()
    } else {
        fmt_bytes(entry.size)
    };
    let mtime_text = local_time(entry.mtime_ms);
    let type_text = type_label.clone();
    let size_text = size_label.clone();
    let trigger = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .h(move || px(row_height(density.get())))
        .bg(move || {
            if drop_hover() {
                theme().primary.opacity(0.22)
            } else if selected() {
                theme().primary.opacity(0.12)
            } else if marked() {
                theme().primary.opacity(0.08)
            } else {
                theme().card
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .on_mouse_move(move |ev: &MouseEvent| {
            let e = item.get_untracked();
            hover_dir(&enter_state, &e, ev.page_position.x.0, ev.page_position.y.0);
        })
        .on_mouse_up(move |ev: &MouseEvent| {
            let e = item.get_untracked();
            hover_dir(&up_state, &e, ev.page_position.x.0, ev.page_position.y.0);
        })
        .child(mark_box(marked, nsh_core::t!("files_ui.mark"), {
            let mark_path = entry.path.clone();
            move || p.toggle_mark(mark_path.clone())
        }))
        .child(
            row()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .gap(px(8.0))
                .on_press_down(move |event: &PressEvent| {
                    let e = item.get_untracked();
                    begin_drag(
                        &drag_state,
                        p,
                        &e,
                        event.page_position.x.0,
                        event.page_position.y.0,
                    );
                })
                .on_press(move |event: &PressEvent| {
                    let e = item.get_untracked();
                    if event.clicks == 2 {
                        p.open(&open, e);
                    } else {
                        p.select(e);
                    }
                })
                .child(file_icon(&entry.name, &entry.kind, 18.0))
                .child(
                    text(move || item.with(|e| display_name(&e.name, &e.kind, show_ext.get())))
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(move || theme().foreground)
                        .tooltip(text_tooltip(move || {
                            SharedString::from(item.with(|e| e.name.clone()))
                        })),
                )
                .child(dynamic(move || {
                    let mut cells: Vec<AnyElement> = Vec::new();
                    for (kind, cap) in effective_columns(&state, p) {
                        let width = match kind {
                            1 => w_mtime,
                            2 => w_type,
                            _ => w_size,
                        };
                        let shown_w =
                            move || cap.map_or_else(|| width.get(), |max| width.get().min(max));
                        if kind == 2 {
                            let label = type_text.clone();
                            cells.push(
                                view()
                                    .w(move || px(shown_w()))
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .child(status_badge(label, || Tone::Info))
                                    .into_element(),
                            );
                            continue;
                        }
                        let value = match kind {
                            1 => mtime_text.clone(),
                            _ => size_text.clone(),
                        };
                        cells.push(
                            text(value)
                                .w(move || px(shown_w()))
                                .flex_none()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground)
                                .into_element(),
                        );
                    }
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .children(cells)
                        .into_element()
                })),
        );
    entry_menu(ctx_state, p, item, trigger)
}

fn entry_marked(p: Pane, item: ReadSignal<Rc<Entry>>) -> bool {
    item.with(|e| p.is_marked(&e.path))
}

fn entry_selected(p: Pane, item: ReadSignal<Rc<Entry>>) -> bool {
    p.selected.with(|sel| {
        sel.as_ref()
            .is_some_and(|s| item.with(|e| s.path == e.path))
    })
}

fn entry_card(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> impl IntoElement {
    entry_card_sized(state, p, item, 0)
}

fn entry_card_large(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> impl IntoElement {
    entry_card_sized(state, p, item, 1)
}

fn entry_card_gallery(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> impl IntoElement {
    entry_card_sized(state, p, item, 2)
}

fn entry_card_sized(
    state: Files,
    p: Pane,
    item: ReadSignal<Rc<Entry>>,
    mode: u8,
) -> impl IntoElement {
    let large = mode >= 1;
    let gallery = mode == 2;
    let open = state.clone();
    let ctx_state = state.clone();
    let drag_state = state.clone();
    let enter_state = state.clone();
    let up_state = state.clone();
    let show_ext = state.show_ext;
    let drop_target = state.drop_target;
    let drop_hover =
        move || item.with(|e| drop_target.with(|t| t.as_deref() == Some(e.path.as_str())));
    let entry = item.get_untracked();
    let fk = file_kind(&entry.name, &entry.kind);
    let kind_label = fk.label();
    let size_label = if entry.kind == "dir" {
        nsh_core::t!("files_ui.dash").to_string()
    } else {
        fmt_bytes(entry.size)
    };
    let (thumb_w, thumb_h, icon_size) = if gallery {
        (232.0, 164.0, 84.0)
    } else if large {
        (176.0, 124.0, 72.0)
    } else {
        (96.0, 66.0, 42.0)
    };
    let top = row()
        .w_full()
        .min_w(px(0.0))
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .child(mark_box(
            move || entry_marked(p, item),
            nsh_core::t!("files_ui.mark"),
            {
                let path = entry.path.clone();
                move || p.toggle_mark(path.clone())
            },
        ))
        .child(status_badge(kind_label.clone(), || Tone::Info));
    let click_area = view()
        .w_full()
        .flex_col()
        .gap(px(4.0))
        .items_center()
        .on_press_down(move |event: &PressEvent| {
            let e = item.get_untracked();
            begin_drag(
                &drag_state,
                p,
                &e,
                event.page_position.x.0,
                event.page_position.y.0,
            );
        })
        .on_press(move |event: &PressEvent| {
            let e = item.get_untracked();
            if event.clicks == 2 {
                p.open(&open, e);
            } else {
                p.select(e);
            }
        })
        .child(if fk == FileKind::Image {
            view()
                .w(px(thumb_w))
                .h(px(thumb_h))
                .rounded(px(if gallery { 8.0 } else { 6.0 }))
                .overflow_hidden()
                .bg(move || theme().muted)
                .child(
                    image(SharedString::from(preview_url(&entry.path)))
                        .w_full()
                        .h_full()
                        .object_fit(ResizeMode::Cover),
                )
                .into_element()
        } else if gallery {
            view()
                .w(px(thumb_w))
                .h(px(thumb_h))
                .rounded(px(8.0))
                .items_center()
                .justify_center()
                .bg(move || theme().muted.opacity(0.5))
                .child(file_icon(&entry.name, &entry.kind, icon_size))
                .into_element()
        } else {
            view()
                .w(px(thumb_w))
                .h(px(thumb_h))
                .flex_row()
                .items_center()
                .justify_center()
                .child(file_icon(&entry.name, &entry.kind, icon_size))
                .into_element()
        })
        .child(
            view().w_full().items_center().child(
                text(move || item.with(|e| display_name(&e.name, &e.kind, show_ext.get())))
                    .w_full()
                    .max_w_full()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(move || theme().foreground)
                    .tooltip(text_tooltip(move || {
                        SharedString::from(item.with(|e| e.name.clone()))
                    })),
            ),
        )
        .child(
            text(size_label.clone())
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    let trigger = view()
        .w(px(if gallery {
            252.0
        } else if large {
            200.0
        } else {
            116.0
        }))
        .flex_col()
        .gap(px(if large { 8.0 } else { 6.0 }))
        .p(px(if large { 10.0 } else { 8.0 }))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || {
            if drop_hover() || entry_marked(p, item) || entry_selected(p, item) {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if drop_hover() {
                theme().primary.opacity(0.2)
            } else if entry_marked(p, item) {
                theme().primary.opacity(0.14)
            } else if entry_selected(p, item) {
                theme().primary.opacity(0.08)
            } else {
                theme().card
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .on_mouse_move(move |ev: &MouseEvent| {
            let e = item.get_untracked();
            hover_dir(&enter_state, &e, ev.page_position.x.0, ev.page_position.y.0);
        })
        .on_mouse_up(move |ev: &MouseEvent| {
            let e = item.get_untracked();
            hover_dir(&up_state, &e, ev.page_position.x.0, ev.page_position.y.0);
        })
        .child(top)
        .child(click_area);
    entry_menu(ctx_state, p, item, trigger)
}

fn begin_drag(state: &Files, p: Pane, entry: &Entry, x: f32, y: f32) {
    let marked = p.marked.get_untracked();
    let paths: Vec<String> = if marked.iter().any(|m| m == &entry.path) {
        marked
    } else {
        vec![entry.path.clone()]
    };
    let entries = p.entries.get_untracked();
    let confirm = paths.iter().any(|path| {
        entries
            .iter()
            .any(|item| &item.path == path && item.kind == "dir")
    });
    let label = if paths.len() > 1 {
        nsh_core::t!("files_ui.drag_move_many", count = paths.len())
    } else {
        nsh_core::t!("files_ui.drag_move_one", name = entry.name.clone())
    };
    state.drag_start.set(Some(Rc::new(DragStart {
        paths,
        label,
        confirm,
        x,
        y,
    })));
}

fn parent_path(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((head, _)) => head.to_string(),
        None => "/".to_string(),
    }
}

fn hover_target(state: &Files, target_path: &str, is_dir: bool, px_x: f32, px_y: f32) {
    let Some(start) = state.drag_start.with_untracked(|s| s.clone()) else {
        return;
    };
    let active = state.drag.with_untracked(Option::is_some);
    if !active && (px_x - start.x).abs().max((px_y - start.y).abs()) <= 6.0 {
        return;
    }
    if !active {
        state.drag.set(Some(Rc::new(DragInfo {
            paths: start.paths.clone(),
            label: start.label.clone(),
            confirm: start.confirm,
        })));
    }
    state.hover_seq.update(|v| *v = v.wrapping_add(1));
    if !is_dir || target_path.is_empty() {
        if state.drop_target.with_untracked(Option::is_some) {
            state.drop_target.set(None);
        }
        return;
    }
    let blocked = start.paths.iter().any(|src| {
        target_path == src
            || target_path.starts_with(&format!("{src}/"))
            || parent_path(src) == target_path
    });
    if blocked {
        if state
            .drop_target
            .with(|t| t.as_deref() == Some(target_path))
        {
            state.drop_target.set(None);
        }
        return;
    }
    if state
        .drop_target
        .with(|t| t.as_deref() != Some(target_path))
    {
        state.drop_target.set(Some(target_path.to_string()));
    }
}

fn hover_dir(state: &Files, entry: &Entry, px_x: f32, px_y: f32) {
    hover_target(state, &entry.path, entry.kind == "dir", px_x, px_y);
}

fn group_rank(kind: FileKind) -> u8 {
    match kind {
        FileKind::Dir => 0,
        FileKind::Image => 1,
        FileKind::Video => 2,
        FileKind::Audio => 3,
        FileKind::Archive => 4,
        FileKind::Pdf => 5,
        FileKind::Code => 6,
        FileKind::Text => 7,
        FileKind::Symlink => 8,
        FileKind::Generic => 9,
    }
}

fn group_entries(entries: &[Rc<Entry>]) -> Vec<(String, Vec<Rc<Entry>>)> {
    let mut groups: Vec<(u8, String, Vec<Rc<Entry>>)> = Vec::new();
    for entry in entries {
        let fk = file_kind(&entry.name, &entry.kind);
        let rank = group_rank(fk);
        if let Some(group) = groups.iter_mut().find(|g| g.0 == rank) {
            group.2.push(entry.clone());
        } else {
            groups.push((rank, fk.label(), vec![entry.clone()]));
        }
    }
    groups.sort_by_key(|g| g.0);
    groups
        .into_iter()
        .map(|(_, label, items)| (label, items))
        .collect()
}

fn pane(state: Files, p: Pane) -> View {
    let list_state = state.clone();
    let columns_state = state.clone();
    let grid_state = state.clone();
    let large_state = state.clone();
    let gallery_state = state.clone();
    let group_state = state.clone();
    let bar_state = state.clone();
    let col_state = state.clone();
    let grouped = state.grouped;
    let pane_width = p.width;
    view()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .min_h(px(0.0))
        .flex_col()
        .overflow_hidden()
        .on_layout(move |b: &Bounds<Points>| pane_width.set(b.size.width.0))
        .bg(move || theme().card)
        .child(path_bar(bar_state, p))
        .child(when(
            move || p.view.with(|v| v.as_ref() != "columns"),
            move || filters(p),
        ))
        .child(when(
            move || p.view.with(|v| v.as_ref() == "list"),
            move || columns(col_state.clone(), p),
        ))
        .child(when(
            move || p.view.with(|v| v.as_ref() != "columns") && p.error.with(Option::is_some),
            move || {
                view()
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .child(errors(p.error))
            },
        ))
        .child(when(
            move || p.view.with(|v| v.as_ref() != "columns") && p.loading.get(),
            move || {
                view()
                    .px(px(10.0))
                    .py(px(6.0))
                    .child(crate::ui_layout::loading_state(nsh_core::t!(
                        "files_ui.loading"
                    )))
            },
        ))
        .child(when(
            move || {
                p.view.with(|v| v.as_ref() != "columns")
                    && !p.loading.get()
                    && p.error.with(Option::is_none)
                    && p.total.get() == 0
            },
            move || {
                let filtered = p.search.with(|s| !s.trim().is_empty())
                    || p.extension.with(|s| !s.trim().is_empty());
                let (title, desc) = if filtered {
                    (
                        nsh_core::t!("files_ui.empty"),
                        nsh_core::t!("system3_files_empty_filtered"),
                    )
                } else {
                    (
                        nsh_core::t!("system3_files_empty_title"),
                        nsh_core::t!("system3_files_empty_dir"),
                    )
                };
                let action = if filtered {
                    button_secondary(nsh_core::t!("files_ui.clear"), move || {
                        p.search.set(String::new());
                        p.extension.set(String::new());
                        p.submit();
                    })
                    .into_element()
                } else {
                    button_secondary(nsh_core::t!("files_ui.refresh"), move || p.load())
                        .into_element()
                };
                crate::ui_layout::empty_state(title, Some(desc), Some(action))
            },
        ))
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .child(when(
                    move || p.view.with(|v| v.as_ref() == "list") && !grouped.get(),
                    move || {
                        let st = list_state.clone();
                        view().w_full().flex_col().child(each(
                            p.entries,
                            |e: &Rc<Entry>| e.clone(),
                            move |item, _| entry_row(st.clone(), p, item),
                        ))
                    },
                ))
                .child(when(
                    move || p.view.with(|v| v.as_ref() == "list") && grouped.get(),
                    move || {
                        let st_row = group_state.clone();
                        view().w_full().flex_col().child(each(
                            move || group_entries(&p.entries.get()),
                            |g: &(String, Vec<Rc<Entry>>)| g.0.clone(),
                            move |group, _| {
                                let st_row = st_row.clone();
                                let title = group.with(|g| g.0.clone());
                                let items = group.with(|g| g.1.clone());
                                view()
                                    .w_full()
                                    .flex_col()
                                    .child(
                                        view()
                                            .w_full()
                                            .flex_none()
                                            .px(px(10.0))
                                            .pt(px(8.0))
                                            .pb(px(3.0))
                                            .child(
                                                text(title)
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(move || theme().muted_foreground),
                                            ),
                                    )
                                    .child(each(
                                        move || items.clone(),
                                        |e: &Rc<Entry>| e.clone(),
                                        move |item, _| entry_row(st_row.clone(), p, item),
                                    ))
                            },
                        ))
                    },
                ))
                .child(when(
                    move || p.view.with(|v| v.as_ref() == "grid"),
                    move || {
                        let st = grid_state.clone();
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .p(px(8.0))
                            .child(each(
                                p.entries,
                                |e: &Rc<Entry>| e.clone(),
                                move |item, _| entry_card(st.clone(), p, item),
                            ))
                    },
                ))
                .child(when(
                    move || p.view.with(|v| v.as_ref() == "large"),
                    move || {
                        let st = large_state.clone();
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .flex_wrap()
                            .gap(px(8.0))
                            .p(px(10.0))
                            .child(each(
                                p.entries,
                                |e: &Rc<Entry>| e.clone(),
                                move |item, _| entry_card_large(st.clone(), p, item),
                            ))
                    },
                ))
                .child(when(
                    move || p.view.with(|v| v.as_ref() == "gallery"),
                    move || {
                        let st = gallery_state.clone();
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .flex_wrap()
                            .gap(px(10.0))
                            .p(px(10.0))
                            .child(each(
                                p.entries,
                                |e: &Rc<Entry>| e.clone(),
                                move |item, _| entry_card_gallery(st.clone(), p, item),
                            ))
                    },
                ))
                .child(when(
                    move || p.view.with(|v| v.as_ref() == "columns"),
                    move || columns::columns_view(columns_state.clone(), p),
                )),
        )
        .child(when(
            move || p.view.with(|v| v.as_ref() != "columns"),
            move || footer(p),
        ))
}

fn footer(p: Pane) -> impl IntoElement {
    let compact = signal(false);
    row().on_layout(move |b: &Bounds<Points>| compact.set(b.size.width.0 < 480.0))
        .w_full()
        .min_w(px(0.0))
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(5.0))
        .border_t_1()
        .border_color(move || theme().border)
        .child(
            text(move || {
                let base = format!(
                    "{} · {}",
                    nsh_core::t!("files_ui.total_items", total = p.total.get()),
                    nsh_core::t!(
                        "files_ui.page_short",
                        page = p.query.with(|q| q.page),
                        pages = p.pages()
                    )
                );
                let count = p.marked.with(Vec::len);
                if count > 0 {
                    format!(
                        "{base} · {}",
                        nsh_core::t!("files_ui.selected_count", count = count)
                    )
                } else {
                    base
                }
            })
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            pagination()
                .compact(compact)
                .page(move || p.query.with(|q| q.page))
                .total_pages(move || p.pages())
                .disabled(move || p.loading.get())
                .accessibility_label(move || {
                    SharedString::from(nsh_core::t!(
                        "files_ui.pagination",
                        page = p.query.with(|q| q.page),
                        pages = p.pages(),
                        total = p.total.get()
                    ))
                })
                .previous_accessibility_label(nsh_core::t!("files_ui.prev"))
                .next_accessibility_label(nsh_core::t!("files_ui.next"))
                .item_class(
                    "flex items-center justify-center h-6 min-w-6 rounded-md px-1.5 text-xs text-foreground hover:bg-accent focus:bg-accent selected:bg-muted disabled:opacity-40",
                )
                .on_change(move |page: &u32| p.go_page(*page))
                .flex_none(),
        )
}

#[derive(Deserialize)]
struct PreviewRead {
    #[serde(default)]
    content: String,
}

fn preview_url(path: &str) -> String {
    let base = crate::api_base();
    format!("{base}/api/v1/files/preview?path={}", encode(path))
}

fn meta_row(label: String, value: String) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(1.0))
        .child(
            text(label)
                .text_size(px(10.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value.clone())
                .w_full()
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().foreground)
                .tooltip(text_tooltip(value)),
        )
}

fn meta_badge_row(label: String, badge: View) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .child(
            text(label)
                .text_size(px(10.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(view().w_full().flex_row().items_center().child(badge))
}

fn preview_panel(state: Files) -> View {
    let preview_text = state.preview_text;
    let preview_error = state.preview_error;
    let focus = state.focus;

    let st_load = state.clone();
    effect(move || {
        let entry = {
            let f = st_load.focus.get().min(1);
            st_load.panes[f].selected.get()
        };
        let path = entry
            .as_ref()
            .filter(|e| e.kind == "file")
            .map(|e| e.path.clone())
            .unwrap_or_default();
        let needs_text = entry
            .as_ref()
            .map(|e| file_kind(&e.name, &e.kind).is_text_previewable())
            .unwrap_or(false);
        if st_load.preview_path.get_untracked() == path {
            return;
        }
        st_load.preview_path.set(path.clone());
        st_load.preview_text.set(None);
        st_load.preview_error.set(None);
        if path.is_empty() || !needs_text {
            return;
        }
        let st_async = st_load.clone();
        crate::spawn_root(st_load.owner, async move {
            let endpoint = format!("read?path={}", encode(&path));
            match request::<PreviewRead>("GET", &endpoint, None).await {
                Ok(file) if st_async.preview_path.with_untracked(|p| p == &path) => {
                    st_async
                        .preview_text
                        .set(Some(preview_excerpt(file.content, 4000)));
                }
                Err(e) if st_async.preview_path.with_untracked(|p| p == &path) => {
                    st_async.preview_error.set(Some(e));
                }
                _ => {}
            }
        });
    });

    view()
        .w_full()
        .min_w(px(0.0))
        .h_full()
        .flex_col()
        .px(px(12.0))
        .py(px(10.0))
        .gap(px(10.0))
        .bg(move || theme().card)
        .child(dynamic(move || {
            let entry = {
                let f = focus.get().min(1);
                state.panes[f].selected.get()
            };
            let Some(entry) = entry else {
                return view()
                    .w_full()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(
                        text(nsh_core::t!("files_ui.preview_empty"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .into_element();
            };
            let fk = file_kind(&entry.name, &entry.kind);
            let kind_label = fk.label();
            let size_label = if entry.kind == "dir" {
                nsh_core::t!("files_ui.dash").to_string()
            } else {
                fmt_bytes(entry.size)
            };
            let mut col = view().w_full().min_w(px(0.0)).flex_col().gap(px(10.0));
            match fk {
                FileKind::Image => {
                    col = col.child(
                        view()
                            .w_full()
                            .h(px(168.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(move || theme().border)
                            .overflow_hidden()
                            .bg(move || theme().muted)
                            .child(
                                image(SharedString::from(preview_url(&entry.path)))
                                    .w_full()
                                    .h_full(),
                            ),
                    );
                }
                FileKind::Text | FileKind::Code => {
                    col = col.child(
                        scroll().w_full().min_w(px(0.0)).max_h(px(230.0)).child(
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .p(px(8.0))
                                .rounded(px(8.0))
                                .bg(move || theme().background)
                                .border_1()
                                .border_color(move || theme().border)
                                .child(when(
                                    move || preview_error.get().is_some(),
                                    move || {
                                        text(move || preview_error.get().unwrap_or_default())
                                            .text_size(px(11.0))
                                            .text_color(move || theme().destructive)
                                    },
                                ))
                                .child(when(
                                    move || preview_text.get().is_some(),
                                    move || {
                                        text(move || preview_text.get().unwrap_or_default())
                                            .font_family(SharedString::from(PREVIEW_MONO))
                                            .text_size(px(11.0))
                                            .line_height(px(16.0))
                                            .text_color(move || theme().foreground)
                                    },
                                ))
                                .child(when(
                                    move || {
                                        preview_text.get().is_none()
                                            && preview_error.get().is_none()
                                    },
                                    move || {
                                        text(nsh_core::t!("files_ui.preview_loading"))
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground)
                                    },
                                )),
                        ),
                    );
                }
                _ => {
                    col = col.child(
                        view()
                            .w_full()
                            .items_center()
                            .py(px(18.0))
                            .gap(px(8.0))
                            .child(file_icon(&entry.name, &entry.kind, 56.0))
                            .child(status_badge(kind_label.clone(), || Tone::Info))
                            .child(
                                text(nsh_core::t!("files_ui.preview_unsupported"))
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    );
                }
            }
            let mode_label = entry.mode.clone();
            let mode_tone = permission_tone(&mode_label);
            col = col
                .child(meta_row(nsh_core::t!("files_ui.name"), entry.name.clone()))
                .child(meta_badge_row(
                    nsh_core::t!("files_ui.type_col"),
                    status_badge(kind_label.clone(), || Tone::Info),
                ))
                .child(meta_row(nsh_core::t!("files_ui.size"), size_label))
                .child(meta_row(
                    nsh_core::t!("files_ui.mtime"),
                    local_time(entry.mtime_ms),
                ))
                .child(meta_badge_row(
                    nsh_core::t!("files_ui.mode"),
                    status_badge(mode_label, move || mode_tone),
                ))
                .child(meta_row(
                    nsh_core::t!("files_ui.preview_path"),
                    entry.path.clone(),
                ));
            if let Some(target) = &entry.symlink_target {
                col = col.child(meta_row(
                    nsh_core::t!("files_ui.preview_target"),
                    target.clone(),
                ));
            }
            scroll()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .child(col)
                .into_element()
        }))
}

// ---------------------------------------------------------------------------
// 多目录标签

fn tab_label(path: &str) -> String {
    if path == "/" {
        "/".to_string()
    } else {
        path.rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("/")
            .to_string()
    }
}

// The active directory lives in the primary pane. Park its path and both
// navigation stacks together when selecting a different tab.
#[derive(Clone, Default, PartialEq)]
pub(super) struct DirectoryTab {
    path: String,
    back: Vec<String>,
    forward: Vec<String>,
}

fn pick_tab(state: &Files, idx: usize) {
    let pane = state.panes[0];
    let active = state.tab.get_untracked();
    state.analysis.set(false);
    pane.focus.set(0);
    if active == idx {
        return;
    }
    let mut target = DirectoryTab::default();
    state.tabs.update(|tabs| {
        tabs[active] = DirectoryTab {
            path: pane.path(),
            back: pane.back.get_untracked(),
            forward: pane.forward.get_untracked(),
        };
        target = std::mem::take(&mut tabs[idx]);
    });
    state.tab.set(idx);
    pane.back.set(target.back);
    pane.forward.set(target.forward);
    pane.jump(target.path);
}

fn close_tab(state: &Files, idx: usize) {
    let len = state.tabs.with_untracked(Vec::len);
    if len <= 1 || idx >= len {
        return;
    }
    batch(|| {
        let active = state.tab.get_untracked();
        if active == idx {
            pick_tab(state, if idx + 1 < len { idx + 1 } else { idx - 1 });
        }
        state.tabs.update(|tabs| {
            tabs.remove(idx);
        });
        if idx < state.tab.get_untracked() {
            state.tab.update(|active| *active -= 1);
        }
    });
}

const TAB_LIMIT: usize = 8;

fn add_tab(state: &Files) {
    let len = state.tabs.with_untracked(Vec::len);
    if len >= TAB_LIMIT {
        return;
    }
    batch(|| {
        state.tabs.update(|tabs| {
            tabs.push(DirectoryTab {
                path: state.current().path(),
                ..DirectoryTab::default()
            })
        });
        pick_tab(state, len);
    });
}

fn preview_excerpt(mut content: String, limit: usize) -> String {
    if let Some((end, _)) = content.char_indices().nth(limit) {
        content.truncate(end);
        content.push('…');
    }
    content
}

// Quick Look 全屏预览

pub(super) fn open_quicklook(state: &Files, entry: Rc<Entry>) {
    state.quicklook.set(true);
    let path = entry.path.clone();
    if state.ql_path.get_untracked() == path {
        return;
    }
    state.ql_path.set(path.clone());
    state.ql_text.set(None);
    state.ql_error.set(None);
    let fk = file_kind(&entry.name, &entry.kind);
    if !matches!(fk, FileKind::Text | FileKind::Code) {
        return;
    }
    let st = state.clone();
    crate::spawn_root(st.owner, async move {
        let endpoint = format!("read?path={}", encode(&path));
        match request::<PreviewRead>("GET", &endpoint, None).await {
            Ok(file) if st.ql_path.with_untracked(|current| current == &path) => {
                st.ql_text.set(Some(preview_excerpt(file.content, 60000)));
            }
            Err(e) if st.ql_path.with_untracked(|current| current == &path) => {
                st.ql_error.set(Some(e));
            }
            _ => {}
        }
    });
}

fn quicklook_panel(state: Files) -> AnyElement {
    let f = state.focus.get_untracked().min(1);
    let Some(entry) = state.panes[f].selected.get_untracked() else {
        return view().into_element();
    };
    let fk = file_kind(&entry.name, &entry.kind);
    let kind_label = fk.label();
    let ql_error = state.ql_error;
    let ql_text = state.ql_text;
    let close = state.clone();
    let header = row()
        .w_full()
        .min_w(px(0.0))
        .items_center()
        .gap(px(8.0))
        .px(px(14.0))
        .py(px(10.0))
        .child(file_icon(&entry.name, &entry.kind, 20.0))
        .child(
            text(entry.name.clone())
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(status_badge(kind_label.clone(), || Tone::Info))
        .child(
            button_secondary_state(
                nsh_core::t!("files_ui.close"),
                || false,
                move || close.quicklook.set(false),
            )
            .h(px(26.0))
            .px(px(8.0)),
        );
    let body: AnyElement = match fk {
        FileKind::Image => view()
            .w_full()
            .h_full()
            .p(px(12.0))
            .child(
                image(SharedString::from(preview_url(&entry.path)))
                    .w_full()
                    .h_full()
                    .object_fit(ResizeMode::Contain),
            )
            .into_element(),
        FileKind::Text | FileKind::Code => scroll()
            .w_full()
            .h_full()
            .child(
                view()
                    .w_full()
                    .p(px(14.0))
                    .child(when(
                        move || ql_error.get().is_some(),
                        move || {
                            text(move || ql_error.get().unwrap_or_default())
                                .text_size(px(12.0))
                                .text_color(move || theme().destructive)
                        },
                    ))
                    .child(when(
                        move || ql_text.get().is_some(),
                        move || {
                            text(move || ql_text.get().unwrap_or_default())
                                .font_family(SharedString::from(PREVIEW_MONO))
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(move || theme().foreground)
                        },
                    ))
                    .child(when(
                        move || ql_text.get().is_none() && ql_error.get().is_none(),
                        move || {
                            text(nsh_core::t!("files_ui.preview_loading"))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground)
                        },
                    )),
            )
            .into_element(),
        _ => view()
            .w_full()
            .h_full()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(file_icon(&entry.name, &entry.kind, 72.0))
            .child(status_badge(kind_label.clone(), || Tone::Info))
            .child(
                text(nsh_core::t!("files_ui.preview_unsupported"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            )
            .into_element(),
    };
    let footer = row()
        .w_full()
        .min_w(px(0.0))
        .flex_wrap()
        .gap(px(10.0))
        .px(px(14.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(move || theme().border)
        .child(status_badge(kind_label.clone(), || Tone::Info))
        .child(
            text(if entry.kind == "dir" {
                nsh_core::t!("files_ui.dash").to_string()
            } else {
                fmt_bytes(entry.size)
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            text(local_time(entry.mtime_ms))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(entry.path.clone())
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    view()
        .w(move || px((window().width.0 - 72.0).clamp(360.0, 1080.0)))
        .h(move || px((window().height.0 - 72.0).clamp(280.0, 760.0)))
        .flex_col()
        .rounded(px(12.0))
        .bg(move || theme().card)
        .border_1()
        .border_color(move || theme().border)
        .overflow_hidden()
        .child(header)
        .child(
            view()
                .w_full()
                .flex_1()
                .min_h(px(0.0))
                .overflow_hidden()
                .bg(move || theme().background)
                .child(body),
        )
        .child(footer)
        .into_element()
}

pub(super) fn quicklook(state: Files) -> impl IntoElement {
    let open = state.quicklook;
    let st = state.clone();
    when(
        move || open.get(),
        move || {
            let st_body = st.clone();
            let st_cancel = st.clone();
            let st_back = st.clone();
            dialog()
                .label(nsh_core::t!("files_ui.preview"))
                .on_cancel(move || st_cancel.quicklook.set(false))
                .child(
                    view()
                        .w_full()
                        .h_full()
                        .relative()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .bg(move || theme().foreground.opacity(0.45))
                        .child(
                            view()
                                .absolute()
                                .left(px(0.0))
                                .top(px(0.0))
                                .w_full()
                                .h_full()
                                .on_press(move || st_back.quicklook.set(false)),
                        )
                        .child(dynamic(move || quicklook_panel(st_body.clone()))),
                )
        },
    )
}

// ---------------------------------------------------------------------------
// 右键菜单

pub(super) const MENU_POPUP_CLASS: &str =
    "min-w-48 rounded-lg border border-border bg-popover p-1 shadow-lg";
pub(super) const MENU_ITEM_CLASS: &str = "flex-row items-center gap-2 w-full rounded-md px-2 py-1.5 text-xs text-popover-foreground hover:bg-accent focus:bg-accent";
pub(super) const MENU_ITEM_DANGER_CLASS: &str = "flex-row items-center gap-2 w-full rounded-md px-2 py-1.5 text-xs text-destructive hover:bg-destructive/10 focus:bg-destructive/10";
pub(super) const MENU_SEPARATOR_CLASS: &str = "my-1 h-px bg-border";

fn menu_action(
    label: impl IntoReactive<SharedString> + 'static,
    danger: bool,
    press: impl Fn() + 'static,
) -> AnyElement {
    menu_item()
        .destructive(danger)
        .app_class(if danger {
            MENU_ITEM_DANGER_CLASS
        } else {
            MENU_ITEM_CLASS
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

fn context_menu_entry_items(
    state: &Files,
    entry: Rc<Entry>,
    open_terminal: &Rc<dyn Fn(String)>,
) -> Vec<AnyElement> {
    let st = state.clone();
    let is_file = entry.kind == "file";
    let fk = file_kind(&entry.name, &entry.kind);
    let is_archive = is_file && actions::is_archive_path(&entry.path);
    let text_file = is_file && matches!(fk, FileKind::Text | FileKind::Code);
    let mut items: Vec<AnyElement> = Vec::new();
    // 打开 / 预览 / 暂存架 / 下载
    {
        let s = st.clone();
        let e = entry.clone();
        let open_label = if entry.kind == "dir" {
            nsh_core::t!("files_ui.enter")
        } else if text_file {
            nsh_core::t!("files_ui.edit")
        } else {
            nsh_core::t!("files_ui.open_file")
        };
        items.push(menu_action(open_label, false, move || {
            let f = s.focus.get_untracked().min(1);
            s.panes[f].open(&s, e.clone());
        }));
    }
    // 目录与文本文件单列「预览」；其它文件第一项「打开」即 Quick Look。
    if entry.kind == "dir" || text_file {
        let s = st.clone();
        let e = entry.clone();
        items.push(menu_action(
            nsh_core::t!("files_ui.preview"),
            false,
            move || {
                open_quicklook(&s, e.clone());
            },
        ));
    }
    {
        let s = st.clone();
        let e = entry.clone();
        items.push(menu_action(
            nsh_core::t!("files_ui.stage"),
            false,
            move || {
                shelf::add(&s, e.clone());
            },
        ));
    }
    if is_file {
        let s = st.clone();
        let e = entry.clone();
        items.push(menu_action(
            nsh_core::t!("files_ui.download"),
            false,
            move || {
                shelf::download(s.clone(), Some(e.clone()));
            },
        ));
    }
    if is_archive {
        let s = st.clone();
        let path = entry.path.clone();
        items.push(menu_action(
            nsh_core::t!("files_ui.extract"),
            false,
            move || {
                s.action.set(Some(Rc::new(Action::Extract(path.clone()))));
            },
        ));
    }
    items.push(
        menu_separator()
            .app_class(MENU_SEPARATOR_CLASS)
            .into_element(),
    );
    {
        let s = st.clone();
        let path = entry.path.clone();
        items.push(menu_action(
            nsh_core::t!("files_ui.rename"),
            false,
            move || {
                s.action.set(Some(Rc::new(Action::Rename(path.clone()))));
            },
        ));
    }
    {
        let s = st.clone();
        let path = entry.path.clone();
        let mode = entry.mode.clone();
        items.push(menu_action(
            nsh_core::t!("files_ui.chmod"),
            false,
            move || {
                s.action
                    .set(Some(Rc::new(Action::Chmod(path.clone(), mode.clone()))));
            },
        ));
    }
    items.push(
        menu_separator()
            .app_class(MENU_SEPARATOR_CLASS)
            .into_element(),
    );
    {
        let s = st.clone();
        let path = entry.path.clone();
        items.push(menu_action(
            nsh_core::t!("files_ui.delete"),
            true,
            move || {
                actions::plan(s.clone(), vec![path.clone()]);
            },
        ));
    }
    items.push(
        menu_separator()
            .app_class(MENU_SEPARATOR_CLASS)
            .into_element(),
    );

    // 更多操作（子菜单）
    let terminal_path = if entry.kind == "dir" {
        entry.path.clone()
    } else {
        parent_path(&entry.path)
    };
    let mut sub_items: Vec<AnyElement> = Vec::new();
    {
        let term = open_terminal.clone();
        let path = terminal_path;
        sub_items.push(menu_action(
            nsh_core::t!("files_ui.sub_terminal"),
            false,
            move || {
                term(path.clone());
            },
        ));
    }
    {
        let s = st.clone();
        let clip_path = entry.path.clone();
        sub_items.push(menu_action(
            nsh_core::t!("files_ui.copy_path"),
            false,
            move || {
                let notice = s.notice;
                copy_text(s.owner, &clip_path, move |tone, msg| {
                    notice.set(Some((tone, msg)));
                });
            },
        ));
    }
    {
        let s = st.clone();
        sub_items.push(menu_action(
            nsh_core::t!("files_ui.select_all_page"),
            false,
            move || {
                let f = s.focus.get_untracked().min(1);
                s.panes[f].toggle_mark_all_page();
            },
        ));
    }
    {
        let dual = st.dual;
        let st_copy = st.clone();
        let st_move = st.clone();
        let path_copy = entry.path.clone();
        let path_move = entry.path.clone();
        sub_items.push(
            when(
                move || dual.get(),
                move || {
                    let st_copy = st_copy.clone();
                    let st_move = st_move.clone();
                    let path_copy = path_copy.clone();
                    let path_move = path_move.clone();
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(1.0))
                        .child(menu_action(
                            nsh_core::t!("files_ui.copy_across"),
                            false,
                            move || {
                                let f = st_copy.focus.get_untracked().min(1);
                                let dest = st_copy.panes[1 - f].path();
                                actions::transfer_to(
                                    &st_copy,
                                    vec![path_copy.clone()],
                                    dest,
                                    false,
                                    true,
                                );
                            },
                        ))
                        .child(menu_action(
                            nsh_core::t!("files_ui.move_across"),
                            false,
                            move || {
                                let f = st_move.focus.get_untracked().min(1);
                                let dest = st_move.panes[1 - f].path();
                                actions::transfer_to(
                                    &st_move,
                                    vec![path_move.clone()],
                                    dest,
                                    true,
                                    true,
                                );
                            },
                        ))
                        .into_element()
                },
            )
            .into_element(),
        );
    }
    let sub_label = nsh_core::t!("files_ui.more_actions");
    let sub = submenu()
        .trigger(
            menu_item().app_class(MENU_ITEM_CLASS).child(
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        text(sub_label)
                            .text_size(px(12.0))
                            .text_color(move || theme().popover_foreground),
                    )
                    .child(
                        ui_icon(Icon::ChevronRight, 12.0)
                            .text_color(move || theme().muted_foreground),
                    ),
            ),
        )
        .children(sub_items);
    items.push(sub.into_element());
    items
}

pub(super) fn entry_menu(
    state: Files,
    p: Pane,
    item: ReadSignal<Rc<Entry>>,
    trigger: View,
) -> impl IntoElement {
    let FileMenu {
        open_terminal,
        menu_open,
    } = use_context().expect("file workspace menu context");
    context_menu()
        .popup_class(MENU_POPUP_CLASS)
        .backdrop_class("bg-foreground/30")
        .margin(px(8.0))
        .trigger(trigger)
        .on_open_change(move |event: &ContextMenuEvents| {
            if let ContextMenuEvents::OpenChange(open, _) = event {
                menu_open.set(*open);
                if *open {
                    p.select(item.get_untracked());
                }
            }
        })
        .child(dynamic(move || {
            view()
                .flex_col()
                .w_full()
                .children(context_menu_entry_items(&state, item.get(), &open_terminal))
        }))
}

pub(super) fn manager(state: Files, open_terminal: Rc<dyn Fn(String)>) -> View {
    workspace::workspace(state, open_terminal)
}
