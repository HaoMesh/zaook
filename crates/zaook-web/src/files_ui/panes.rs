use super::*;
use crate::icons::{FileKind, Icon, file_icon, file_kind, ui_icon};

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

#[derive(PartialEq)]
pub(crate) struct CtxMenu {
    pub x: f32,
    pub y: f32,
    pub entry: Rc<Entry>,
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
    page: usize,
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

    fn pages(self) -> usize {
        self.total.get().div_ceil(PAGE_SIZE).max(1)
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

    fn page(self, forward: bool) {
        self.focus.set(self.id);
        self.query.update(|q| {
            if forward {
                q.page += 1;
            } else {
                q.page -= 1;
            }
        });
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

fn shortcut_icon(kind: u8, path: &str) -> Icon {
    match kind {
        0 => match path {
            "/" => Icon::HardDrive,
            "/home" => Icon::Home,
            _ => Icon::Folder,
        },
        1 => Icon::Bookmark,
        _ => Icon::Clock,
    }
}

fn shortcuts(state: Files, items: impl IntoReactive<Vec<String>>, kind: u8) -> AnyElement {
    each(
        items,
        |path: &String| path.clone(),
        move |item, _| {
            let press_st = state.clone();
            let hover_st = state.clone();
            let hl_state = state.clone();
            let hovered = move || {
                let path = item.get();
                hl_state
                    .drop_target
                    .with(|t| t.as_deref() == Some(path.as_str()))
            };
            button()
                .w_full()
                .h(px(30.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .bg(move || {
                    if hovered() {
                        theme().primary.opacity(0.14)
                    } else {
                        theme().background.opacity(0.0)
                    }
                })
                .hover(|s| s.bg(move || theme().accent))
                .on_mouse_move(move |e: &MouseEvent| {
                    let path = item.get_untracked();
                    hover_target(
                        &hover_st,
                        &path,
                        true,
                        e.page_position.x.0,
                        e.page_position.y.0,
                    );
                })
                .on_press(move || {
                    press_st.analysis.set(false);
                    press_st.current().go(item.get_untracked());
                })
                .child(
                    ui_icon(shortcut_icon(kind, &item.get_untracked()), 15.0).text_color(
                        move || match kind {
                            0 => theme()
                                .color("folder")
                                .unwrap_or_else(|| theme().muted_foreground),
                            _ => theme().muted_foreground,
                        },
                    ),
                )
                .child(
                    text(move || item.get())
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .truncate()
                        .text_color(move || theme().foreground),
                )
        },
    )
}

fn side_header(icon: Icon, key: &'static str) -> impl IntoElement {
    row()
        .w_full()
        .gap(px(6.0))
        .px(px(8.0))
        .pt(px(10.0))
        .pb(px(2.0))
        .child(ui_icon(icon, 13.0).text_color(move || theme().muted_foreground))
        .child(
            text(nsh_core::t!(key))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
}

fn sidebar_item(
    icon: Icon,
    label: impl IntoReactive<SharedString> + 'static,
    active: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .w_full()
        .h(px(30.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .bg(move || {
            if active() {
                theme().accent
            } else {
                theme().background
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .on_press(press)
        .child(ui_icon(icon, 15.0).text_color(move || theme().foreground))
        .child(
            text(label)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

fn sidebar(state: Files) -> View {
    let bookmarks = state.bookmarks;
    let toggle = state.clone();
    let label = state.clone();
    let home_state = state.clone();
    let home_active = state.clone();
    let bottom_refresh = state.clone();
    let bottom_mark = state.clone();
    let mark_focus = state.focus;
    let mark_panes = state.panes;
    let bottom_newtab = state.clone();
    let recent = state.clone();
    let places = state.clone();
    let bookmarks_state = state.clone();
    let search_state = state.clone();
    let home_press = move || {
        home_state.analysis.set(false);
        home_state.current().go("/".to_string());
    };
    let home_focus = home_active.focus;
    let home_panes = home_active.panes;
    let is_home = move || home_panes[home_focus.get().min(1)].path() == "/";
    view()
        .w(px(186.0))
        .h_full()
        .flex_none()
        .flex_col()
        .bg(move || theme().background)
        .border_r_1()
        .border_color(move || theme().border)
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(1.0))
                    .px(px(6.0))
                    .py(px(8.0))
                    .child(
                        button()
                            .w_full()
                            .h(px(30.0))
                            .mb(px(4.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .bg(move || theme().background)
                            .border_1()
                            .border_color(move || theme().border)
                            .hover(|s| s.bg(move || theme().accent))
                            .accessibility_label(nsh_core::t!("files_ui.global_search"))
                            .on_press(move || super::search::open(&search_state))
                            .child(
                                ui_icon(Icon::Search, 14.0)
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(
                                text(nsh_core::t!("files_ui.global_search"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    )
                    .child(sidebar_item(
                        Icon::Home,
                        nsh_core::t!("files_ui.home"),
                        is_home,
                        home_press,
                    ))
                    .child(side_header(Icon::Bookmark, "files_ui.bookmarks"))
                    .child(shortcuts(bookmarks_state, bookmarks, 1))
                    .child(
                        button()
                            .w_full()
                            .h(px(28.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .hover(|s| s.bg(move || theme().accent))
                            .on_press(move || {
                                let path = toggle.current().path();
                                bookmarks.update(|v| {
                                    if let Some(index) = v.iter().position(|s| *s == path) {
                                        v.remove(index);
                                    } else {
                                        v.push(path);
                                    }
                                });
                                #[cfg(target_arch = "wasm32")]
                                bookmarks.with_untracked(|paths| browser::store_bookmarks(paths));
                            })
                            .child(
                                ui_icon(Icon::BookmarkPlus, 15.0)
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(
                                text(move || {
                                    let path = label.current().path();
                                    if bookmarks.with(|v| v.contains(&path)) {
                                        nsh_core::t!("files_ui.unmark")
                                    } else {
                                        nsh_core::t!("files_ui.bookmark")
                                    }
                                })
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                            ),
                    )
                    .child(side_header(Icon::HardDrive, "files_ui.places"))
                    .child(shortcuts(
                        places,
                        ["/home", "/tmp", "/var/log", "/etc"]
                            .map(String::from)
                            .to_vec(),
                        0,
                    ))
                    .child(side_header(Icon::Clock, "files_ui.recent"))
                    .child(shortcuts(
                        recent.clone(),
                        move || recent.current().history.get(),
                        2,
                    )),
            ),
        )
        .child(
            row()
                .w_full()
                .flex_none()
                .items_center()
                .justify_between()
                .px(px(8.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(move || theme().border)
                .child(icon_button(
                    Icon::Refresh,
                    nsh_core::t!("files_ui.refresh"),
                    || false,
                    || false,
                    move || bottom_refresh.current().load(),
                ))
                .child(icon_button(
                    Icon::BookmarkPlus,
                    nsh_core::t!("files_ui.bookmark"),
                    move || {
                        let path = mark_panes[mark_focus.get().min(1)].path();
                        bookmarks.with(|v| v.contains(&path))
                    },
                    || false,
                    move || {
                        let path = bottom_mark.current().path();
                        bookmarks.update(|v| {
                            if let Some(index) = v.iter().position(|s| *s == path) {
                                v.remove(index);
                            } else {
                                v.push(path);
                            }
                        });
                        #[cfg(target_arch = "wasm32")]
                        bookmarks.with_untracked(|paths| browser::store_bookmarks(paths));
                    },
                ))
                .child(icon_button(
                    Icon::Plus,
                    nsh_core::t!("files_ui.tab_new"),
                    || false,
                    || false,
                    move || add_tab(&bottom_newtab),
                )),
        )
}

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
        .flex_row()
        .flex_wrap()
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
                .min_w(px(160.0))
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
        ))
        .child(actions::pane_actions(state, p))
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

fn resize_handle(state: &Files, kind: u8, width: Signal<f32>) -> AnyElement {
    let st = state.clone();
    let st_bg = state.clone();
    view()
        .absolute()
        .right(px(-3.0))
        .top(px(0.0))
        .w(px(COL_HANDLE_W))
        .h(px(30.0))
        .rounded(px(2.0))
        .bg(move || {
            if st_bg.resize_col.get() == kind {
                theme().primary.opacity(0.45)
            } else {
                theme().primary.opacity(0.0)
            }
        })
        .hover(|s| s.bg(move || theme().primary.opacity(0.35)))
        .on_press_down(move |e: &PressEvent| {
            st.resize_col.set(kind);
            st.resize_x.set(e.page_position.x.0);
            st.resize_w.set(width.get_untracked());
        })
        .into_element()
}

fn header_cell(state: Files, p: Pane, kind: u8) -> AnyElement {
    let width = column_width(&state, kind);
    let visible = column_visible(&state, kind);
    let st_down = state.clone();
    let st_skip = state.clone();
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
    when(
        move || visible.get(),
        move || {
            let st_d = st_down.clone();
            let st_s = st_skip.clone();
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
                )
                .on_press_down(move |e: &PressEvent| {
                    st_d.col_drag.set(kind);
                    st_d.col_drag_x.set(e.page_position.x.0);
                    st_d.col_skip_sort.set(false);
                })
                .on_press(move || {
                    if st_s.col_skip_sort.get_untracked() {
                        st_s.col_skip_sort.set(false);
                        return;
                    }
                    if let Some(key) = sort_key {
                        p.sort(key);
                    } else {
                        p.focus.set(p.id);
                    }
                });
            view()
                .w(move || px(width.get()))
                .flex_none()
                .h_full()
                .relative()
                .flex_row()
                .items_center()
                .child(label)
                .child(resize_handle(&state, kind, width))
        },
    )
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
    let order = state.col_order;
    let header_state = state.clone();
    let name_state = state.clone();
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
            let _ = &name_state;
            let st = header_state.clone();
            let items: Vec<AnyElement> = order
                .get()
                .iter()
                .map(|kind| header_cell(st.clone(), p, *kind))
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

fn entry_row(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> View {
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
    let col_mtime = state.col_mtime;
    let col_type = state.col_type;
    let col_size = state.col_size;
    let entry = item.get_untracked();
    let ctx_entry = entry.clone();
    let fk = file_kind(&entry.name, &entry.kind);
    let type_label = fk.label();
    let size_label = if entry.kind == "dir" {
        nsh_core::t!("files_ui.dash").to_string()
    } else {
        fmt_bytes(entry.size)
    };
    let order = state.col_order;
    let mtime_text = local_time(entry.mtime_ms);
    let type_text = type_label.clone();
    let size_text = size_label.clone();
    view()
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
        .on_context_menu(move |e: &ContextMenuEvent| {
            p.select(ctx_entry.clone());
            ctx_state.ctx_sub.set(false);
            ctx_state.ctx.set(Some(Rc::new(CtxMenu {
                x: e.page_position.x.0,
                y: e.page_position.y.0,
                entry: ctx_entry.clone(),
            })));
        })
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
                    for kind in order.get().iter().copied() {
                        let visible = match kind {
                            1 => col_mtime,
                            2 => col_type,
                            _ => col_size,
                        };
                        if !visible.get() {
                            continue;
                        }
                        let width = match kind {
                            1 => w_mtime,
                            2 => w_type,
                            _ => w_size,
                        };
                        if kind == 2 {
                            let label = type_text.clone();
                            cells.push(
                                view()
                                    .w(move || px(width.get()))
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
                                .w(move || px(width.get()))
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
        )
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

fn entry_card(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> View {
    entry_card_sized(state, p, item, 0)
}

fn entry_card_large(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> View {
    entry_card_sized(state, p, item, 1)
}

fn entry_card_gallery(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>) -> View {
    entry_card_sized(state, p, item, 2)
}

fn entry_card_sized(state: Files, p: Pane, item: ReadSignal<Rc<Entry>>, mode: u8) -> View {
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
    let ctx_entry = entry.clone();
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
    view()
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
        .on_context_menu(move |e: &ContextMenuEvent| {
            p.select(ctx_entry.clone());
            ctx_state.ctx_sub.set(false);
            ctx_state.ctx.set(Some(Rc::new(CtxMenu {
                x: e.page_position.x.0,
                y: e.page_position.y.0,
                entry: ctx_entry.clone(),
            })));
        })
        .on_mouse_move(move |ev: &MouseEvent| {
            let e = item.get_untracked();
            hover_dir(&enter_state, &e, ev.page_position.x.0, ev.page_position.y.0);
        })
        .on_mouse_up(move |ev: &MouseEvent| {
            let e = item.get_untracked();
            hover_dir(&up_state, &e, ev.page_position.x.0, ev.page_position.y.0);
        })
        .child(top)
        .child(click_area)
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
    view()
        .flex_1()
        .min_w(px(260.0))
        .h_full()
        .min_h(px(0.0))
        .flex_col()
        .overflow_hidden()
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
    row()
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
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            row()
                .gap(px(4.0))
                .child(
                    button_secondary_state(
                        nsh_core::t!("files_ui.prev"),
                        move || p.loading.get() || p.query.with(|q| q.page <= 1),
                        move || p.page(false),
                    )
                    .px(px(7.0))
                    .h(px(24.0)),
                )
                .child(
                    button_secondary_state(
                        nsh_core::t!("files_ui.next"),
                        move || p.loading.get() || p.query.with(|q| q.page >= p.pages()),
                        move || p.page(true),
                    )
                    .px(px(7.0))
                    .h(px(24.0)),
                ),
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
                Ok(file) => {
                    let text = if file.content.chars().count() > 4000 {
                        let mut t: String = file.content.chars().take(4000).collect();
                        t.push('…');
                        t
                    } else {
                        file.content
                    };
                    st_async.preview_text.set(Some(text));
                }
                Err(e) => st_async.preview_error.set(Some(e)),
            }
        });
    });

    view()
        .w(px(280.0))
        .h_full()
        .flex_none()
        .flex_col()
        .px(px(14.0))
        .py(px(12.0))
        .gap(px(10.0))
        .bg(move || theme().card)
        .border_l_1()
        .border_color(move || theme().border)
        .child(
            text(nsh_core::t!("files_ui.preview"))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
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

fn save_tab_stacks(state: &Files, pane: Pane, active: usize) {
    let back = pane.back.get_untracked();
    let forward = pane.forward.get_untracked();
    state.tab_backs.update(|slots| {
        if slots.len() <= active {
            slots.resize(active + 1, Vec::new());
        }
        slots[active] = back;
    });
    state.tab_forwards.update(|slots| {
        if slots.len() <= active {
            slots.resize(active + 1, Vec::new());
        }
        slots[active] = forward;
    });
}

fn restore_tab_stacks(state: &Files, pane: Pane, idx: usize) {
    let back = state
        .tab_backs
        .with(|slots| slots.get(idx).cloned())
        .unwrap_or_default();
    let forward = state
        .tab_forwards
        .with(|slots| slots.get(idx).cloned())
        .unwrap_or_default();
    pane.back.set(back);
    pane.forward.set(forward);
}

fn pick_tab(state: &Files, idx: usize) {
    let pane = state.panes[0];
    let was_analysis = state.analysis.get_untracked();
    let active = state.tab.get_untracked();
    if idx == active && !was_analysis {
        return;
    }
    state.analysis.set(false);
    if idx == active {
        pane.focus.set(0);
        return;
    }
    let cur = pane.path();
    let target = state
        .tabs
        .with(|list| list.get(idx).cloned())
        .unwrap_or_else(|| cur.clone());
    state.tabs.update(|list| {
        if active < list.len() {
            list[active] = cur;
        }
    });
    save_tab_stacks(state, pane, active);
    state.tab.set(idx);
    if target != pane.path() {
        pane.go(target);
    } else {
        pane.focus.set(0);
    }
    restore_tab_stacks(state, pane, idx);
}

fn close_tab(state: &Files, idx: usize) {
    if state.analysis.get_untracked() {
        return;
    }
    let pane = state.panes[0];
    let active = state.tab.get_untracked();
    let len = state.tabs.with(|l| l.len());
    if len <= 1 {
        return;
    }
    let cur = pane.path();
    if active < len {
        save_tab_stacks(state, pane, active);
    }
    state.tabs.update(|list| {
        if active < list.len() {
            list[active] = cur;
        }
        if idx < list.len() {
            list.remove(idx);
        }
    });
    state.tab_backs.update(|slots| {
        if idx < slots.len() {
            slots.remove(idx);
        }
    });
    state.tab_forwards.update(|slots| {
        if idx < slots.len() {
            slots.remove(idx);
        }
    });
    if idx < active {
        state.tab.set(active - 1);
    } else if idx == active {
        let remaining = len - 1;
        let next = idx.min(remaining - 1);
        state.tab.set(next);
        let target = state
            .tabs
            .with(|l| l.get(next).cloned())
            .unwrap_or_else(|| "/".into());
        if target != pane.path() {
            pane.go(target);
        } else {
            pane.load();
        }
        restore_tab_stacks(state, pane, next);
    }
}

fn add_tab(state: &Files) {
    state.analysis.set(false);
    let pane = state.panes[0];
    if state.tabs.with(|l| l.len()) >= 8 {
        return;
    }
    let cur = pane.path();
    let active = state.tab.get_untracked();
    if active < state.tabs.with(|l| l.len()) {
        save_tab_stacks(state, pane, active);
    }
    state.tabs.update(|list| {
        if active < list.len() {
            list[active] = cur.clone();
        }
        list.push(cur);
    });
    let last = state.tabs.with(|l| l.len()) - 1;
    state.tab_backs.update(|slots| {
        if slots.len() <= last {
            slots.resize(last + 1, Vec::new());
        }
        slots[last] = Vec::new();
    });
    state.tab_forwards.update(|slots| {
        if slots.len() <= last {
            slots.resize(last + 1, Vec::new());
        }
        slots[last] = Vec::new();
    });
    state.tab.set(last);
    pane.back.set(Vec::new());
    pane.forward.set(Vec::new());
    pane.load();
}

fn tabs_bar(state: Files, open_terminal: Rc<dyn Fn(String)>) -> View {
    let tabs = state.tabs;
    let tab = state.tab;
    let pane = state.panes[0];
    let summary_focus = state.focus;
    let summary_panes = state.panes;
    let summary_total = move || {
        let f = summary_focus.get().min(1);
        summary_panes[f].total.get()
    };
    let summary_marked = move || {
        let f = summary_focus.get().min(1);
        summary_panes[f].marked.with(Vec::len)
    };
    let tab_analysis = state.analysis;
    let analysis_tab_state = state.clone();
    let actions_analysis = state.analysis;
    let st_switch = state.clone();
    let st_close = state.clone();
    let st_add = state.clone();
    let layout_ref = element_ref();
    let layout_state = state.clone();
    let layout_toggle = state.clone();
    let layout_open = state.layout_open;
    let term_state = state.clone();
    let split_state = state.clone();
    let split_dual = state.dual;
    let split_sig = state.split;
    let items = move || {
        let active = tab.get();
        let current = pane.path();
        tabs.with(|list| {
            list.iter()
                .enumerate()
                .map(|(i, p)| {
                    (
                        i,
                        if i == active {
                            current.clone()
                        } else {
                            p.clone()
                        },
                    )
                })
                .collect::<Vec<(usize, String)>>()
        })
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(8.0))
        .pt(px(6.0))
        .child(
            scroll().horizontal().flex_1().min_w(px(0.0)).child(
                row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        button()
                            .h(px(28.0))
                            .flex_none()
                            .rounded(px(7.0))
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .px(px(8.0))
                            .bg(move || {
                                if tab_analysis.get() {
                                    theme().primary.opacity(0.12)
                                } else {
                                    theme().background
                                }
                            })
                            .border_1()
                            .border_color(move || {
                                if tab_analysis.get() {
                                    theme().primary.opacity(0.45)
                                } else {
                                    theme().border.opacity(0.0)
                                }
                            })
                            .hover(|s| s.bg(move || theme().accent))
                            .accessibility_label(nsh_core::t!("files_ui.analysis"))
                            .on_press(move || analysis_tab_state.analysis.set(true))
                            .child(ui_icon(Icon::PieChart, 13.0).text_color(move || {
                                if tab_analysis.get() {
                                    theme().primary
                                } else {
                                    theme().muted_foreground
                                }
                            }))
                            .child(
                                text(nsh_core::t!("files_ui.analysis"))
                                    .text_size(px(12.0))
                                    .text_color(move || {
                                        if tab_analysis.get() {
                                            theme().primary
                                        } else {
                                            theme().muted_foreground
                                        }
                                    }),
                            ),
                    )
                    .child(each(
                        items,
                        |(i, _): &(usize, String)| *i,
                        move |item, _| {
                            let idx = item.get_untracked().0;
                            let st = st_switch.clone();
                            let cl = st_close.clone();
                            let is_active = move || tab.get() == idx && !tab_analysis.get();
                            view()
                                .h(px(28.0))
                                .flex_none()
                                .rounded(px(7.0))
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .pl(px(8.0))
                                .pr(px(4.0))
                                .bg(move || {
                                    if is_active() {
                                        theme().card
                                    } else {
                                        theme().background
                                    }
                                })
                                .border_1()
                                .border_color(move || {
                                    if is_active() {
                                        theme().border
                                    } else {
                                        theme().border.opacity(0.0)
                                    }
                                })
                                .hover(|s| s.bg(move || theme().accent))
                                .on_press(move || pick_tab(&st, idx))
                                .child(ui_icon(Icon::Folder, 13.0).text_color(move || {
                                    theme().color("folder").unwrap_or(theme().muted_foreground)
                                }))
                                .child(
                                    text(move || {
                                        let path = item.with(|it| it.1.clone());
                                        tab_label(&path)
                                    })
                                    .max_w(px(120.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(move || {
                                        if is_active() {
                                            theme().foreground
                                        } else {
                                            theme().muted_foreground
                                        }
                                    })
                                    .tooltip(text_tooltip(
                                        move || {
                                            let path = item.with(|it| it.1.clone());
                                            SharedString::from(tab_label(&path))
                                        },
                                    )),
                                )
                                .child(when(
                                    move || tabs.with(|l| l.len() > 1) && !tab_analysis.get(),
                                    move || {
                                        let cl = cl.clone();
                                        button()
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .flex_none()
                                            .rounded(px(4.0))
                                            .flex_row()
                                            .items_center()
                                            .justify_center()
                                            .hover(|s| s.bg(move || theme().muted))
                                            .accessibility_label(nsh_core::t!("files_ui.tab_close"))
                                            .on_press(move || close_tab(&cl, idx))
                                            .child(
                                                text("×")
                                                    .text_size(px(12.0))
                                                    .text_color(move || theme().muted_foreground),
                                            )
                                    },
                                ))
                        },
                    ))
                    .child(
                        button()
                            .w(px(26.0))
                            .h(px(26.0))
                            .flex_none()
                            .rounded(px(6.0))
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(move || theme().accent))
                            .accessibility_label(nsh_core::t!("files_ui.tab_new"))
                            .on_press(move || add_tab(&st_add))
                            .child(
                                ui_icon(Icon::Plus, 15.0)
                                    .text_color(move || theme().muted_foreground),
                            ),
                    ),
            ),
        )
        .child(when(
            move || !actions_analysis.get(),
            move || {
                let term_state = term_state.clone();
                let open_terminal = open_terminal.clone();
                let layout_toggle = layout_toggle.clone();
                let split_state = split_state.clone();
                let layout_state = layout_state.clone();
                row()
                    .flex_none()
                    .items_center()
                    .gap(px(2.0))
                    .child(status_badge(
                        move || nsh_core::t!("files_ui.total_items", total = summary_total()),
                        move || {
                            if summary_total() > 0 {
                                Tone::Info
                            } else {
                                Tone::Muted
                            }
                        },
                    ))
                    .child(when(
                        move || summary_marked() > 0,
                        move || {
                            status_badge(
                                move || {
                                    nsh_core::t!(
                                        "files_ui.selected_count",
                                        count = summary_marked()
                                    )
                                },
                                || Tone::Warning,
                            )
                        },
                    ))
                    .child(icon_button(
                        Icon::Terminal,
                        nsh_core::t!("terminal_ui.open_terminal"),
                        || false,
                        || false,
                        move || {
                            let path = term_state.current().path();
                            open_terminal(path);
                        },
                    ))
                    .child(
                        icon_button(
                            Icon::Sliders,
                            nsh_core::t!("files_ui.layout"),
                            move || layout_open.get(),
                            || false,
                            move || layout_toggle.layout_open.update(|v| *v = !*v),
                        )
                        .element_ref(&layout_ref),
                    )
                    .child(when(
                        move || split_dual.get(),
                        move || {
                            button()
                                .h(px(28.0))
                                .px(px(7.0))
                                .flex_none()
                                .rounded(px(7.0))
                                .flex_row()
                                .items_center()
                                .hover(|s| s.bg(move || theme().accent))
                                .accessibility_label(nsh_core::t!("files_ui.split_equal"))
                                .on_press(move || split_sig.update(|v| *v = (*v + 1) % 3))
                                .child(
                                    text(move || match split_sig.get() {
                                        1 => nsh_core::t!("files_ui.split_left"),
                                        2 => nsh_core::t!("files_ui.split_right"),
                                        _ => nsh_core::t!("files_ui.split_equal"),
                                    })
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                                )
                        },
                    ))
                    .child(icon_button(
                        Icon::Columns,
                        nsh_core::t!("files_ui.dual_pane"),
                        move || split_dual.get(),
                        || false,
                        move || {
                            if split_state.dual.get_untracked() {
                                split_state.dual.set(false);
                                split_state.focus.set(0);
                            } else {
                                split_state.dual.set(true);
                                split_state.panes[1].load();
                            }
                            split_state.save_layout();
                        },
                    ))
                    .child(when(
                        move || layout_open.get(),
                        move || actions::layout_panel(layout_state.clone(), layout_ref),
                    ))
            },
        ))
}

// ---------------------------------------------------------------------------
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
                let text = if file.content.chars().count() > 60000 {
                    let mut t: String = file.content.chars().take(60000).collect();
                    t.push_str("\n…");
                    t
                } else {
                    file.content
                };
                st.ql_text.set(Some(text));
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
            overlay()
                .w_full()
                .h_full()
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

fn ctx_item(
    label: impl IntoReactive<SharedString> + 'static,
    danger: bool,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .w_full()
        .h(px(30.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .flex_row()
        .items_center()
        .hover(move |s| {
            s.bg(move || {
                if danger {
                    theme().destructive.opacity(0.1)
                } else {
                    theme().accent
                }
            })
        })
        .on_press(press)
        .child(text(label).text_size(px(12.0)).text_color(move || {
            if danger {
                theme().destructive
            } else {
                theme().popover_foreground
            }
        }))
}

fn ctx_sep() -> impl IntoElement {
    view()
        .w_full()
        .px(px(6.0))
        .py(px(4.0))
        .child(view().w_full().h(px(1.0)).bg(move || theme().border))
}

fn ctx_menu(state: &Files, menu: Rc<CtxMenu>, open_terminal: &Rc<dyn Fn(String)>) -> AnyElement {
    let entry = menu.entry.clone();
    let is_file = entry.kind == "file";
    let fk = file_kind(&entry.name, &entry.kind);
    let is_archive = is_file && actions::is_archive_path(&entry.path);
    let st = state.clone();
    let mut items = view().w_full().flex_col().gap(px(1.0));
    // 打开 / 预览 / 暂存架 / 下载
    let text_file = is_file && matches!(fk, FileKind::Text | FileKind::Code);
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
        items = items.child(ctx_item(open_label, false, move || {
            s.ctx.set(None);
            let f = s.focus.get_untracked().min(1);
            s.panes[f].open(&s, e.clone());
        }));
    }
    // 目录与文本文件单列「预览」；其它文件第一项「打开」即 Quick Look。
    if entry.kind == "dir" || text_file {
        let s = st.clone();
        let e = entry.clone();
        items = items.child(ctx_item(
            nsh_core::t!("files_ui.preview"),
            false,
            move || {
                s.ctx.set(None);
                open_quicklook(&s, e.clone());
            },
        ));
    }
    {
        let s = st.clone();
        let e = entry.clone();
        items = items.child(ctx_item(nsh_core::t!("files_ui.stage"), false, move || {
            s.ctx.set(None);
            shelf::add(&s, e.clone());
        }));
    }
    if is_file {
        let s = st.clone();
        let e = entry.clone();
        items = items.child(ctx_item(
            nsh_core::t!("files_ui.download"),
            false,
            move || {
                s.ctx.set(None);
                shelf::download(s.clone(), Some(e.clone()));
            },
        ));
    }
    if is_archive {
        let s = st.clone();
        let path = entry.path.clone();
        items = items.child(ctx_item(
            nsh_core::t!("files_ui.extract"),
            false,
            move || {
                s.ctx.set(None);
                s.action.set(Some(Rc::new(Action::Extract(path.clone()))));
            },
        ));
    }
    items = items.child(ctx_sep());
    {
        let s = st.clone();
        let path = entry.path.clone();
        items = items.child(ctx_item(
            nsh_core::t!("files_ui.rename"),
            false,
            move || {
                s.ctx.set(None);
                s.action.set(Some(Rc::new(Action::Rename(path.clone()))));
            },
        ));
    }
    {
        let s = st.clone();
        let path = entry.path.clone();
        let mode = entry.mode.clone();
        items = items.child(ctx_item(nsh_core::t!("files_ui.chmod"), false, move || {
            s.ctx.set(None);
            s.action
                .set(Some(Rc::new(Action::Chmod(path.clone(), mode.clone()))));
        }));
    }
    items = items.child(ctx_sep());
    {
        let s = st.clone();
        let path = entry.path.clone();
        items = items.child(ctx_item(nsh_core::t!("files_ui.delete"), true, move || {
            s.ctx.set(None);
            actions::plan(s.clone(), vec![path.clone()]);
        }));
    }
    items = items.child(ctx_sep());
    {
        let s = st.clone();
        let sub_open = state.ctx_sub;
        let label = nsh_core::t!("files_ui.more_actions");
        items = items.child(
            button()
                .w_full()
                .h(px(30.0))
                .px(px(9.0))
                .rounded(px(6.0))
                .flex_row()
                .items_center()
                .justify_between()
                .bg(move || {
                    if sub_open.get() {
                        theme().accent
                    } else {
                        theme().popover
                    }
                })
                .hover(move |s| s.bg(move || theme().accent))
                .on_press(move || {
                    s.ctx_sub.update(|v| *v = !*v);
                })
                .child(
                    text(label)
                        .text_size(px(12.0))
                        .text_color(move || theme().popover_foreground),
                )
                .child(
                    ui_icon(Icon::ChevronRight, 12.0).text_color(move || theme().muted_foreground),
                ),
        );
    }
    let sub_owner = st.clone();
    let sub_open = state.ctx_sub;
    let dual_sig = state.dual;
    let open_cb: Rc<dyn Fn(String)> = open_terminal.clone();
    let sub = dynamic(move || {
        if !sub_open.get() {
            return view().into_element();
        }
        let s = sub_owner.clone();
        let e = entry.clone();
        let terminal_path = if e.kind == "dir" {
            e.path.clone()
        } else {
            e.path
                .rsplit_once('/')
                .map(|(head, _)| {
                    if head.is_empty() {
                        "/".to_string()
                    } else {
                        head.to_string()
                    }
                })
                .unwrap_or_else(|| "/".to_string())
        };
        let s_term = s.clone();
        let path_term = terminal_path.clone();
        let term = open_cb.clone();
        let s_copy_path = s.clone();
        let clip_path = e.path.clone();
        let s_all = s.clone();
        let s_copy = s.clone();
        let path_copy = e.path.clone();
        let s_move = s.clone();
        let path_move = e.path.clone();
        let dual = dual_sig;
        let menu = view()
            .w(px(200.0))
            .p(px(4.0))
            .rounded(px(10.0))
            .flex_col()
            .gap(px(1.0))
            .bg(move || theme().popover)
            .border_1()
            .border_color(move || theme().border)
            .child(ctx_item(
                nsh_core::t!("files_ui.sub_terminal"),
                false,
                move || {
                    s_term.ctx.set(None);
                    s_term.ctx_sub.set(false);
                    term(path_term.clone());
                },
            ))
            .child(ctx_item(
                nsh_core::t!("files_ui.copy_path"),
                false,
                move || {
                    s_copy_path.ctx.set(None);
                    s_copy_path.ctx_sub.set(false);
                    let notice = s_copy_path.notice;
                    copy_text(s_copy_path.owner, &clip_path, move |tone, msg| {
                        notice.set(Some((tone, msg)));
                    });
                },
            ))
            .child(ctx_item(
                nsh_core::t!("files_ui.select_all_page"),
                false,
                move || {
                    s_all.ctx.set(None);
                    s_all.ctx_sub.set(false);
                    let f = s_all.focus.get_untracked().min(1);
                    s_all.panes[f].toggle_mark_all_page();
                },
            ))
            .child(when(
                move || dual.get(),
                move || {
                    let st_copy = s_copy.clone();
                    let st_move = s_move.clone();
                    let p_copy = path_copy.clone();
                    let p_move = path_move.clone();
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(1.0))
                        .child(ctx_item(
                            nsh_core::t!("files_ui.copy_across"),
                            false,
                            move || {
                                st_copy.ctx.set(None);
                                st_copy.ctx_sub.set(false);
                                let f = st_copy.focus.get_untracked().min(1);
                                let dest = st_copy.panes[1 - f].path();
                                actions::transfer_to(
                                    &st_copy,
                                    vec![p_copy.clone()],
                                    dest,
                                    false,
                                    true,
                                );
                            },
                        ))
                        .child(ctx_item(
                            nsh_core::t!("files_ui.move_across"),
                            false,
                            move || {
                                st_move.ctx.set(None);
                                st_move.ctx_sub.set(false);
                                let f = st_move.focus.get_untracked().min(1);
                                let dest = st_move.panes[1 - f].path();
                                actions::transfer_to(
                                    &st_move,
                                    vec![p_move.clone()],
                                    dest,
                                    true,
                                    true,
                                );
                            },
                        ))
                },
            ));
        view()
            .flex_row()
            .items_start()
            .gap(px(4.0))
            .child(menu)
            .into_element()
    });
    view()
        .flex_row()
        .items_start()
        .gap(px(4.0))
        .child(
            view()
                .w(px(208.0))
                .p(px(4.0))
                .rounded(px(10.0))
                .bg(move || theme().popover)
                .border_1()
                .border_color(move || theme().border)
                .child(items),
        )
        .child(sub)
        .into_element()
}

pub(super) fn context_menu(state: Files, open_terminal: Rc<dyn Fn(String)>) -> impl IntoElement {
    let cond_state = state.clone();
    let anchor_state = state.clone();
    let outside_state = state.clone();
    let cancel_state = state.clone();
    let body_owner = state.clone();
    let open_owner: Rc<dyn Fn(String)> = open_terminal.clone();
    when(
        move || cond_state.ctx.with(Option::is_some),
        move || {
            let body_state = body_owner.clone();
            let anchor_owner = anchor_state.clone();
            let outside_owner = outside_state.clone();
            let cancel_owner = cancel_state.clone();
            let open_inner = open_owner.clone();
            overlay()
                .anchor_point(move || {
                    anchor_owner.ctx.with(|m| {
                        m.as_ref().map_or(point(Points(0.0), Points(0.0)), |m| {
                            point(Points(m.x), Points(m.y))
                        })
                    })
                })
                .placement(Placement::Bottom)
                .align(Align::Start)
                .margin(Points(8.0))
                .pass_secondary_press(true)
                .on_press_outside(move |_: &Point<Points>| outside_owner.ctx.set(None))
                .on_cancel(move || cancel_owner.ctx.set(None))
                .child(dynamic(move || match body_state.ctx.get() {
                    Some(menu) => ctx_menu(&body_state, menu, &open_inner),
                    None => view().into_element(),
                }))
        },
    )
}

pub(super) fn manager(state: Files, open_terminal: Rc<dyn Fn(String)>) -> View {
    let width = signal(1000.0_f32);
    let st_width = state.clone();
    let [left, right] = state.panes;
    let dual = state.dual;
    let st_sidebar = state.clone();
    let st_left = state.clone();
    let st_right = state.clone();
    let st_preview = state.clone();
    let st_sel = state.clone();
    let st_preview_flag = state.clone();
    let batch_state = state.clone();
    let analysis = state.analysis;
    let st_scan = state.clone();
    let tabs_owner = state.clone();
    let open_bar = open_terminal.clone();
    let state_for_batch = state.clone();
    let state_for_sidebar_only = state.clone();
    let state_for_left = state.clone();
    let state_for_right = state.clone();
    let state_for_preview = state.clone();
    let state_for_shelf = state.clone();
    let has_selection = move || {
        let f = st_sel.focus.get().min(1);
        st_sel.panes[f].selected.with(Option::is_some)
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(
            view()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .bg(move || theme().card)
                .child(tabs_bar(tabs_owner.clone(), open_bar.clone()))
                .child(when(
                    move || !analysis.get(),
                    move || {
                        let _ = &batch_state;
                        actions::batch_bar(state_for_batch.clone())
                    },
                ))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .h(px(1.0))
                        .flex_none()
                        .bg(move || theme().border),
                )
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_1()
                        .min_h(px(0.0))
                        .flex_row()
                        .overflow_hidden()
                        .on_layout(move |b: &Bounds<Points>| {
                            width.set(b.size.width.0);
                            st_width.width.set(b.size.width.0);
                        })
                        .child(sidebar(st_sidebar.clone()))
                        .child(when(
                            move || !analysis.get(),
                            move || {
                                let _ = &st_left;
                                pane(state_for_left.clone(), left)
                            },
                        ))
                        .child(when(
                            move || dual.get() && !analysis.get(),
                            move || {
                                view()
                                    .w(px(1.0))
                                    .h_full()
                                    .flex_none()
                                    .bg(move || theme().border)
                            },
                        ))
                        .child(when(
                            move || dual.get() && !analysis.get(),
                            move || {
                                let _ = &st_right;
                                pane(state_for_right.clone(), right)
                            },
                        ))
                        .child(when(
                            move || {
                                !analysis.get()
                                    && width.get() >= 1180.0
                                    && has_selection()
                                    && st_preview_flag.preview_pane.get()
                            },
                            move || {
                                let _ = &st_preview;
                                preview_panel(state_for_preview.clone())
                            },
                        ))
                        .child(when(analysis, move || {
                            let scan_state = st_scan.clone();
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .min_h(px(0.0))
                                .overflow_hidden()
                                .child(super::scan::panel(scan_state))
                        })),
                )
                .child(when(
                    move || !analysis.get(),
                    move || {
                        let _ = &state_for_sidebar_only;
                        shelf::bar(state_for_shelf.clone())
                    },
                )),
        )
}
