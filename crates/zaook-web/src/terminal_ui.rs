//! 会话、模拟器和命令历史属于 App；路由和布局只挂载可见的终端视图。
mod browser;
mod commands;
mod input;
mod page;
mod panes;
mod replay;
mod screen;
mod text;
mod ws;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::Duration,
};

use nsh_base::{
    Terminal, TerminalApi, TerminalEmulator, TerminalEvent, TerminalSize, VtEmulator, button,
    terminal, theme,
};
use nsh_core::{prelude::*, t};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ui::{
    ModalFrame, Tone, button_danger, button_danger_outline, button_primary_state,
    button_secondary_state, card, filter_chip, inline_alert, modal_frame, status_badge, text_field,
    tone_fg,
};
use crate::ui_layout::text_tooltip;

use input::Confirm;
pub(super) use page::terminal_page;
use page::{action, heading, hint, row};
use panes::{Direction, SplitNode};

type State = Rc<TerminalState>;
type Id = u64;
type OpenFiles = Rc<dyn Fn(String)>;
const SCROLLBACK: u32 = 10_000;
const TERMINAL_FONT_MONO: &str = "Consolas, 'Cascadia Mono', 'JetBrains Mono', 'SFMono-Regular', Menlo, Monaco, 'Liberation Mono', 'Courier New', monospace";
const TERMINAL_FONT_SIZE: f32 = 14.0;
const TERMINAL_LINE_HEIGHT: f32 = 20.0;

pub(super) fn terminal_font_family() -> SharedString {
    theme()
        .font_mono
        .clone()
        .unwrap_or_else(|| SharedString::from(TERMINAL_FONT_MONO))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drawer {
    History,
    Snippets,
    Recordings,
    Settings,
    Reader,
}

#[cfg(target_arch = "wasm32")]
const PREFS_KEY: &str = "zaook.terminal.prefs";
const PREF_FONT_MIN: f32 = 12.0;
const PREF_FONT_MAX: f32 = 20.0;
const PREF_SCROLLBACK_MIN: u32 = 1_000;
const PREF_SCROLLBACK_MAX: u32 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct TerminalPrefs {
    pub(super) font_size: f32,
    pub(super) scrollback: u32,
    pub(super) cursor_blink: bool,
}

impl Default for TerminalPrefs {
    fn default() -> Self {
        Self {
            font_size: TERMINAL_FONT_SIZE,
            scrollback: SCROLLBACK,
            cursor_blink: true,
        }
    }
}

impl TerminalPrefs {
    pub(super) fn clamped(self) -> Self {
        let font_size = if self.font_size.is_finite() {
            self.font_size.round().clamp(PREF_FONT_MIN, PREF_FONT_MAX)
        } else {
            TERMINAL_FONT_SIZE
        };
        Self {
            font_size,
            scrollback: self
                .scrollback
                .clamp(PREF_SCROLLBACK_MIN, PREF_SCROLLBACK_MAX),
            cursor_blink: self.cursor_blink,
        }
    }

    pub(super) fn line_height(self) -> f32 {
        (self.font_size * TERMINAL_LINE_HEIGHT / TERMINAL_FONT_SIZE).max(16.0)
    }
}

#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn parse_prefs(raw: &str) -> Option<TerminalPrefs> {
    serde_json::from_str::<TerminalPrefs>(raw)
        .ok()
        .map(TerminalPrefs::clamped)
}

#[derive(Clone, PartialEq)]
enum Status {
    Connecting,
    Ready,
    #[cfg(target_arch = "wasm32")]
    Exited(i32),
    Error(String),
}

fn status_label(status: &Status) -> String {
    match status {
        Status::Connecting => t!("system2_connecting"),
        Status::Ready => t!("system2_ready"),
        #[cfg(target_arch = "wasm32")]
        Status::Exited(_) => t!("system2_exited"),
        Status::Error(_) => t!("system2_error"),
    }
}

fn status_tone(status: &Status) -> Tone {
    match status {
        Status::Connecting => Tone::Warning,
        Status::Ready => Tone::Success,
        #[cfg(target_arch = "wasm32")]
        Status::Exited(code) => {
            if *code == 0 {
                Tone::Muted
            } else {
                Tone::Danger
            }
        }
        Status::Error(_) => Tone::Danger,
    }
}

#[derive(Deserialize)]
struct Session {
    #[serde(deserialize_with = "crate::lenient_string")]
    session_id: String,
    #[serde(default)]
    shell: String,
    #[serde(default)]
    cwd: String,
    cols: u16,
    rows: u16,
    #[serde(default)]
    recording: bool,
    #[serde(default)]
    container: Option<String>,
}

thread_local! {
    static PENDING_CONTAINER: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn open_container_session(container: String) {
    PENDING_CONTAINER.with(|slot| {
        *slot.borrow_mut() = Some(container);
    });
    crate::navigate("terminal");
}

pub(super) fn take_pending_container() -> Option<String> {
    PENDING_CONTAINER.with(|slot| slot.borrow_mut().take())
}

pub(super) fn short_container_label(container: &str) -> String {
    let trimmed = container.trim();
    if trimmed.len() >= 12 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        trimmed[..12].to_owned()
    } else if trimmed.chars().count() > 22 {
        let end = trimmed
            .char_indices()
            .nth(21)
            .map_or(trimmed.len(), |(i, _)| i);
        format!("{}…", &trimmed[..end])
    } else {
        trimmed.to_owned()
    }
}

struct Pane {
    owner: Owner,
    id: Id,
    session_id: String,
    cwd: String,
    container: Option<String>,
    title: Signal<String>,
    status: Signal<Status>,
    recording: Signal<bool>,
    recording_file: Signal<Option<String>>,
    record_busy: Signal<bool>,
    dims: Cell<TerminalSize>,
    term: ComponentRef<Terminal>,
    emulator: RefCell<VtEmulator>,
    #[cfg(target_arch = "wasm32")]
    socket: RefCell<Option<ws::Socket>>,
    history: Signal<Vec<String>>,
    typed: RefCell<String>,
    #[cfg(target_arch = "wasm32")]
    out_buf: RefCell<Vec<u8>>,
    #[cfg(target_arch = "wasm32")]
    draining: Cell<bool>,
    #[cfg(target_arch = "wasm32")]
    closing: Cell<bool>,
    #[cfg(target_arch = "wasm32")]
    retries: Cell<u8>,
}

struct Tab {
    id: Id,
    focus: Id,
    zoom: Option<Id>,
    layout: SplitNode,
    panes: BTreeMap<Id, Rc<Pane>>,
}

pub(super) struct TerminalState {
    owner: Owner,
    epoch: Cell<u64>,
    tabs: RefCell<Vec<Tab>>,
    next_tab: Cell<Id>,
    next_pane: Cell<Id>,
    active: Signal<Id>,
    focused: Signal<Id>,
    keyboard_enabled: Signal<bool>,
    revision: Signal<u64>,
    broadcast: Signal<bool>,
    notice: Signal<Option<(Tone, String)>>,
    drawer: Signal<Option<Drawer>>,
    find: Signal<bool>,
    confirm: Signal<Option<Rc<Confirm>>>,
    confirm_busy: Signal<bool>,
    confirm_error: Signal<Option<String>>,
    history: Signal<Vec<String>>,
    recordings_revision: Signal<u64>,
    pending: Signal<usize>,
    prefs: Signal<TerminalPrefs>,
}

fn segment(raw: &str) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            s.push(b as char);
        } else {
            let _ = write!(s, "%{b:02X}");
        }
    }
    s
}

fn error_message(code: &str, message: String) -> String {
    match code {
        "terminal_limit" => t!("terminal_ui.limit"),
        "terminal_busy" => t!("terminal_ui.busy"),
        "terminal_invalid_cwd" => t!("terminal_ui.invalid_cwd"),
        "terminal_not_running" => t!("terminal_ui.not_running"),
        "terminal_recording_not_found" => t!("terminal_ui.not_found"),
        "container_not_running" => t!("docker_ui.err_container_not_running"),
        "docker_unavailable" => t!("docker_ui.err_unavailable"),
        _ => message,
    }
}

async fn request(method: &str, path: &str, body: Option<&Value>) -> Result<String, String> {
    let (status, text) = crate::api_send(
        method,
        &format!("/api/v1/terminal/{path}"),
        body,
        crate::session_token().as_deref(),
        crate::session_csrf().as_deref(),
    )
    .await?;
    if (200..300).contains(&status) {
        Ok(text)
    } else if let Ok(e) = serde_json::from_str::<crate::ApiErrorEnvelope>(&text) {
        // WS 关闭也会回收 PTY，DELETE 可能后到。
        if method == "DELETE" && e.error.code == "terminal_not_running" {
            Ok(String::new())
        } else {
            Err(error_message(&e.error.code, e.error.message))
        }
    } else {
        Err(crate::decode_api_error(status, &text))
    }
}

async fn api<T: serde::de::DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<T, String> {
    let raw = request(method, path, body).await?;
    crate::decode_api(200, &raw)
}

impl Pane {
    fn new(
        id: Id,
        session: Session,
        requested_container: Option<String>,
        scrollback: u32,
    ) -> Rc<Self> {
        let size = TerminalSize::new(session.cols, session.rows);
        let container = session
            .container
            .filter(|c| !c.trim().is_empty())
            .or(requested_container);
        let initial_title = match &container {
            Some(c) => format!("exec:{}", short_container_label(c)),
            None => session
                .shell
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned(),
        };
        // 独立根可在关窗格时释放信号、引用和接收任务，不依赖当前页面的 Owner。
        nsh_core::element::create_root(|| {
            Rc::new(Self {
                owner: Owner::current(),
                id,
                session_id: session.session_id,
                cwd: session.cwd,
                container,
                title: signal(initial_title),
                status: signal(Status::Connecting),
                recording: signal(session.recording),
                recording_file: signal(None),
                record_busy: signal(false),
                dims: Cell::new(size),
                term: component_ref::<Terminal>(),
                emulator: RefCell::new(VtEmulator::new(size, scrollback as usize)),
                #[cfg(target_arch = "wasm32")]
                socket: RefCell::new(None),
                history: signal(Vec::new()),
                typed: RefCell::new(String::new()),
                #[cfg(target_arch = "wasm32")]
                out_buf: RefCell::new(Vec::new()),
                #[cfg(target_arch = "wasm32")]
                draining: Cell::new(false),
                #[cfg(target_arch = "wasm32")]
                closing: Cell::new(false),
                #[cfg(target_arch = "wasm32")]
                retries: Cell::new(0),
            })
        })
        .1
    }

    pub(super) fn full_text(&self) -> String {
        if let Some(api) = self.term.api::<TerminalApi>() {
            return api.text();
        }
        let emulator = self.emulator.borrow();
        (0..emulator.line_count())
            .map(|index| emulator.line(index).text().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn ready(&self) -> bool {
        self.status.with_untracked(|s| *s == Status::Ready)
    }

    fn focus(&self) {
        if let Some(api) = self.term.api::<TerminalApi>() {
            api.focus();
        }
    }

    fn retire(&self, state: &TerminalState, delete: bool) {
        #[cfg(target_arch = "wasm32")]
        {
            self.closing.set(true);
            self.socket.take();
        }
        if delete {
            state.delete(&self.session_id);
        }
        // 先让本次响应式更新卸载读这些信号的视图。
        let owner = self.owner;
        state
            .owner
            .run(move || set_timeout(Duration::ZERO, move || owner.dispose()));
    }
}

enum Destination {
    NewTab,
    Split(Id, Direction),
    Reconnect(Id),
}

impl TerminalState {
    pub(super) fn new() -> State {
        let state = Rc::new(Self {
            owner: Owner::current(),
            epoch: Cell::new(0),
            tabs: RefCell::default(),
            next_tab: Cell::new(1),
            next_pane: Cell::new(1),
            active: signal(0),
            focused: signal(0),
            keyboard_enabled: signal(true),
            revision: signal(0),
            broadcast: signal(false),
            notice: signal(None),
            drawer: signal(None),
            find: signal(false),
            confirm: signal(None),
            confirm_busy: signal(false),
            confirm_error: signal(None),
            history: signal(Vec::new()),
            recordings_revision: signal(0),
            pending: signal(0),
            prefs: signal(browser::prefs().unwrap_or_default().clamped()),
        });
        crate::command_ui::bridge_tone_message(state.notice);
        state
    }

    pub(super) fn set_font_size(&self, size: f32) {
        let mut prefs = self.prefs.get_untracked();
        prefs.font_size = size;
        self.apply_prefs(prefs);
    }

    pub(super) fn set_scrollback(&self, lines: u32) {
        let mut prefs = self.prefs.get_untracked();
        prefs.scrollback = lines;
        self.apply_prefs(prefs);
    }

    pub(super) fn toggle_cursor_blink(&self) {
        let mut prefs = self.prefs.get_untracked();
        prefs.cursor_blink = !prefs.cursor_blink;
        self.apply_prefs(prefs);
    }

    pub(super) fn reset_prefs(&self) {
        self.apply_prefs(TerminalPrefs::default());
    }

    fn apply_prefs(&self, prefs: TerminalPrefs) {
        let prefs = prefs.clamped();
        self.prefs.set(prefs);
        let _ = browser::store_prefs(&prefs);
    }

    pub(super) fn clear_focused(&self) {
        let Some(pane) = self.current() else {
            return;
        };
        if let Some(api) = pane.term.api::<TerminalApi>() {
            api.reset();
        } else {
            pane.emulator.borrow_mut().feed(b"\x1bc");
        }
    }

    /// 只控制前台输入；PTY 的接收、VT 查询回复及尺寸同步不依赖焦点。
    pub(crate) fn set_keyboard_enabled(&self, enabled: bool) {
        self.keyboard_enabled.set(enabled);
    }

    pub(super) fn sign_out(&self) {
        self.epoch.set(self.epoch.get() + 1);
        for tab in self.tabs.take() {
            for pane in tab.panes.values() {
                pane.retire(self, false);
            }
        }
        self.active.set(0);
        self.focused.set(0);
        self.broadcast.set(false);
        self.notice.set(None);
        self.confirm.set(None);
        self.confirm_busy.set(false);
        self.confirm_error.set(None);
        self.drawer.set(None);
        self.find.set(false);
        self.history.set(Vec::new());
        self.pending.set(0);
    }

    fn changed(&self) {
        self.revision.update(|r| *r += 1);
    }

    fn error(&self, message: String) {
        self.notice.set(Some((Tone::Danger, message)));
    }

    fn current(&self) -> Option<Rc<Pane>> {
        let id = self.focused.get();
        self.tabs
            .borrow()
            .iter()
            .find_map(|tab| tab.panes.get(&id).cloned())
    }

    fn focus(&self, id: Id) {
        let active = self.active.get_untracked();
        let mut tabs = self.tabs.borrow_mut();
        let Some(tab) = tabs
            .iter_mut()
            .find(|t| t.id == active && t.panes.contains_key(&id))
        else {
            return;
        };
        tab.focus = id;
        drop(tabs);
        self.focused.set(id);
    }

    fn select(&self, id: Id) {
        let focus = self
            .tabs
            .borrow()
            .iter()
            .find(|t| t.id == id)
            .map_or(0, |t| t.focus);
        self.active.set(id);
        self.focused.set(focus);
    }

    pub(super) fn open_at(self: &State, path: String) {
        self.create(path, None, TerminalSize::default(), Destination::NewTab);
    }

    pub(super) fn open_container(self: &State, container: String) {
        self.create(
            "/".to_owned(),
            Some(container),
            TerminalSize::default(),
            Destination::NewTab,
        );
    }

    fn new_tab(self: &State) {
        self.open_at(
            self.current()
                .filter(|p| p.container.is_none())
                .map_or_else(|| "/".to_owned(), |p| p.cwd.clone()),
        );
    }

    fn create(
        self: &State,
        cwd: String,
        container: Option<String>,
        size: TerminalSize,
        destination: Destination,
    ) {
        if !cfg!(target_arch = "wasm32") {
            self.error(t!("terminal_ui.browser_only"));
            return;
        }
        let state = self.clone();
        let epoch = self.epoch.get();
        self.pending.update(|n| *n += 1);
        crate::spawn_root(self.owner, async move {
            let body = match &container {
                Some(c) => json!({
                    "cwd": cwd,
                    "cols": size.cols,
                    "rows": size.rows,
                    "record": false,
                    "container": c
                }),
                None => json!({
                    "cwd": cwd,
                    "cols": size.cols,
                    "rows": size.rows,
                    "record": false
                }),
            };
            let result = api::<Session>("POST", "sessions", Some(&body)).await;
            if state.epoch.get() != epoch {
                return;
            }
            state.pending.update(|n| *n -= 1);
            match result {
                Ok(session) => state.attach(session, container, destination),
                Err(message) => {
                    if let Destination::Reconnect(id) = destination {
                        if let Some(pane) =
                            state.tabs.borrow().iter().find_map(|t| t.panes.get(&id))
                        {
                            pane.status.set(Status::Error(message));
                        }
                    } else {
                        state.error(message);
                    }
                }
            }
        });
    }

    fn attach(
        &self,
        session: Session,
        requested_container: Option<String>,
        destination: Destination,
    ) {
        let id = self.next_pane.get();
        self.next_pane.set(id + 1);
        let scrollback = self.prefs.get_untracked().scrollback;
        let mut tabs = self.tabs.borrow_mut();
        let pane = match destination {
            Destination::NewTab => {
                let tab_id = self.next_tab.get();
                self.next_tab.set(tab_id + 1);
                let pane = Pane::new(id, session, requested_container, scrollback);
                tabs.push(Tab {
                    id: tab_id,
                    focus: id,
                    zoom: None,
                    layout: SplitNode::Leaf(id),
                    panes: BTreeMap::from([(id, pane.clone())]),
                });
                drop(tabs);
                self.select(tab_id);
                pane
            }
            Destination::Split(anchor, _) | Destination::Reconnect(anchor) => {
                // 请求期间用户可能已关闭原窗格。不能留下无主的 PTY。
                let Some(tab) = tabs.iter_mut().find(|t| t.panes.contains_key(&anchor)) else {
                    self.delete(&session.session_id);
                    return;
                };
                let pane = if let Destination::Split(_, dir) = destination {
                    tab.layout.split(anchor, id, dir);
                    tab.zoom = None;
                    tab.focus = id;
                    Pane::new(id, session, requested_container, scrollback)
                } else {
                    let old = &tab.panes[&anchor];
                    let pane = Pane::new(anchor, session, requested_container, scrollback);
                    pane.history.set(old.history.get_untracked());
                    old.retire(self, true);
                    pane
                };
                tab.panes.insert(pane.id, pane.clone());
                let (tab_id, focus) = (tab.id, tab.focus);
                drop(tabs);
                if self.active.get_untracked() == tab_id {
                    self.focused.set(focus);
                }
                pane
            }
        };
        pane.connect();
        self.changed();
    }

    fn delete(&self, session: &str) {
        let path = format!("sessions/{}", segment(session));
        let notice = self.notice;
        crate::spawn_root(self.owner, async move {
            if let Err(e) = request("DELETE", &path, None).await {
                notice.set(Some((Tone::Danger, e)));
            }
        });
    }

    fn request_close(&self, tab: Id, pane: Option<Id>) {
        if self.confirm_busy.get_untracked() || self.pending.get_untracked() > 0 {
            return;
        }
        self.confirm_error.set(None);
        self.confirm
            .set(Some(Rc::new(Confirm::Close { tab, pane })));
    }

    fn close_sessions(self: &State, tab_id: Id, pane_id: Option<Id>) {
        let busy = self.confirm_busy;
        let error = self.confirm_error;
        if busy.get_untracked() || self.pending.get_untracked() > 0 {
            return;
        }
        let sessions: Vec<_> = self
            .tabs
            .borrow()
            .iter()
            .find(|tab| tab.id == tab_id)
            .into_iter()
            .flat_map(|tab| tab.panes.values())
            .filter(|pane| pane_id.is_none_or(|id| id == pane.id))
            .map(|pane| (pane.id, format!("sessions/{}", segment(&pane.session_id))))
            .collect();
        if sessions.is_empty() {
            self.confirm.set(None);
            return;
        }
        busy.set(true);
        error.set(None);
        let state = self.clone();
        let epoch = self.epoch.get();
        crate::spawn_root(self.owner, async move {
            let mut failures = Vec::new();
            for (id, path) in sessions {
                let result = request("DELETE", &path, None).await;
                if state.epoch.get() != epoch {
                    return;
                }
                match result {
                    Ok(_) => state.remove_closed_pane(tab_id, id),
                    Err(reason) => failures.push(t!(
                        "system5_terminal_close_failed",
                        id = id,
                        reason = reason
                    )),
                }
            }
            busy.set(false);
            if failures.is_empty() {
                state.confirm.set(None);
                state
                    .notice
                    .set(Some((Tone::Success, t!("system5_terminal_closed"))));
            } else {
                error.set(Some(failures.join("\n")));
            }
        });
    }

    fn set_split_sizes(&self, tab_id: Id, split: Id, first: f32, second: f32) {
        if let Some(tab) = self
            .tabs
            .borrow_mut()
            .iter_mut()
            .find(|tab| tab.id == tab_id)
        {
            tab.layout.set_sizes(split, first, second);
        }
    }

    fn remove_closed_pane(&self, tab_id: Id, id: Id) {
        let mut tabs = self.tabs.borrow_mut();
        let Some(index) = tabs.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        let tab = &mut tabs[index];
        let Some(pane) = tab.panes.remove(&id) else {
            return;
        };
        let active = self.active.get_untracked() == tab_id;
        if tab.panes.is_empty() {
            tabs.remove(index);
            let next = tabs
                .get(index)
                .or_else(|| tabs.last())
                .map_or(0, |tab| tab.id);
            drop(tabs);
            if active {
                self.select(next);
            }
        } else {
            tab.layout.remove(id);
            tab.zoom = None;
            if tab.focus == id {
                tab.focus = tab.layout.first();
            }
            let focus = tab.focus;
            drop(tabs);
            if active {
                self.focused.set(focus);
            }
        }
        self.changed();
        pane.retire(self, false);
    }
}

#[cfg(test)]
mod prefs_tests {
    use super::*;

    #[test]
    fn prefs_defaults_clamps_and_line_height() {
        let default = TerminalPrefs::default();
        assert_eq!(default.font_size, 14.0);
        assert_eq!(default.scrollback, 10_000);
        assert!(default.cursor_blink);
        assert_eq!(default.clamped(), default);

        let low = TerminalPrefs {
            font_size: 4.0,
            scrollback: 10,
            cursor_blink: false,
        }
        .clamped();
        assert_eq!(low.font_size, 12.0);
        assert_eq!(low.scrollback, 1_000);
        assert!(!low.cursor_blink);

        let high = TerminalPrefs {
            font_size: 99.0,
            scrollback: 999_999,
            cursor_blink: true,
        }
        .clamped();
        assert_eq!(high.font_size, 20.0);
        assert_eq!(high.scrollback, 20_000);

        let mid = TerminalPrefs {
            font_size: 16.0,
            scrollback: 5_000,
            cursor_blink: true,
        };
        assert!((mid.line_height() - 16.0 * 20.0 / 14.0).abs() < 0.001);
        let nan = TerminalPrefs {
            font_size: f32::NAN,
            scrollback: 5_000,
            cursor_blink: true,
        }
        .clamped();
        assert_eq!(nan.font_size, 14.0);
    }

    #[test]
    fn parse_prefs_falls_back_to_defaults_for_missing_fields_and_rejects_garbage() {
        let parsed = parse_prefs(r#"{"font_size":16.0,"scrollback":5000}"#).unwrap();
        assert_eq!(parsed.font_size, 16.0);
        assert_eq!(parsed.scrollback, 5_000);
        assert!(parsed.cursor_blink);
        assert!(parse_prefs("not json").is_none());
        assert!(parse_prefs(r#"{"font_size":"big"}"#).is_none());
        assert!(parse_prefs(r#"{"font_size":null}"#).is_none());
        let clamped = parse_prefs(r#"{"font_size":100.0,"scrollback":1}"#).unwrap();
        assert_eq!(clamped.font_size, 20.0);
        assert_eq!(clamped.scrollback, 1_000);
        let round = serde_json::to_string(&clamped).unwrap();
        assert_eq!(parse_prefs(&round), Some(clamped));
    }
}
