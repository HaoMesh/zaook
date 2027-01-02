//! Docker 容器日志流弹窗：HTTP 初始拉取 + WebSocket 实时追加 + 断线重连（最多 5 次）。

use std::cell::Cell;
#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
#[cfg(target_arch = "wasm32")]
use std::time::Duration;

use nsh_base::{SelectItem, select, theme};
use nsh_core::{LiveRegion, prelude::*, t};
use serde::Deserialize;

use super::*;
use crate::files_ui::copy_text;
use crate::icons::Icon;
use crate::ui::{Tone, button_secondary, icon_button, inline_alert, status_badge};

const MAX_LOG_LINES: usize = 2000;
#[cfg(target_arch = "wasm32")]
const MAX_RETRIES: u8 = 5;
#[cfg(target_arch = "wasm32")]
const RETRY_DELAY: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default, Deserialize)]
struct ContainerLogsData {
    #[serde(default)]
    #[allow(dead_code)]
    container: String,
    #[serde(default)]
    #[allow(dead_code)]
    tail: u32,
    #[serde(default)]
    lines: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnStatus {
    Connecting,
    #[cfg(target_arch = "wasm32")]
    Connected,
    Disconnected,
    #[cfg(target_arch = "wasm32")]
    Reconnecting(u8),
    #[cfg(target_arch = "wasm32")]
    Exhausted,
}

#[derive(Clone, Debug, PartialEq)]
struct LogLine {
    seq: u64,
    text: String,
    is_stderr: bool,
}

#[cfg(target_arch = "wasm32")]
struct WsHandle {
    ws: web_sys::WebSocket,
    _on_open: wasm_bindgen::closure::Closure<dyn FnMut()>,
    _on_msg: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::MessageEvent)>,
    _on_close: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::CloseEvent)>,
    _on_error: wasm_bindgen::closure::Closure<dyn FnMut()>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for WsHandle {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        self.ws.set_onerror(None);
        let _ = self.ws.close();
    }
}

struct LogsInner {
    owner: Owner,
    generation: Cell<u64>,
    line_seq: Cell<u64>,
    retry_count: Cell<u8>,
    stop_retry: Cell<bool>,
    opened: Signal<bool>,
    container_id: Signal<String>,
    short_id: Signal<String>,
    container_name: Signal<String>,
    tail: Signal<u32>,
    paused: Signal<bool>,
    paused_new_lines: Signal<u64>,
    status: Signal<ConnStatus>,
    error: Signal<Option<SharedString>>,
    lines: Signal<VecDeque<LogLine>>,
    copy_notice: Signal<Option<(Tone, SharedString)>>,
    list_ref: ElementRef,
    #[cfg(target_arch = "wasm32")]
    socket: RefCell<Option<WsHandle>>,
}

#[derive(Clone)]
pub(super) struct LogModalState {
    inner: Rc<LogsInner>,
}

impl LogModalState {
    pub(super) fn new(owner: Owner) -> Self {
        let state = Self {
            inner: Rc::new(LogsInner {
                owner,
                generation: Cell::new(0),
                line_seq: Cell::new(0),
                retry_count: Cell::new(0),
                stop_retry: Cell::new(false),
                opened: signal(false),
                container_id: signal(String::new()),
                short_id: signal(String::new()),
                container_name: signal(String::new()),
                tail: signal(200),
                paused: signal(false),
                paused_new_lines: signal(0),
                status: signal(ConnStatus::Disconnected),
                error: signal(None),
                lines: signal(VecDeque::new()),
                copy_notice: signal(None),
                list_ref: element_ref(),
                #[cfg(target_arch = "wasm32")]
                socket: RefCell::new(None),
            }),
        };
        crate::command_ui::bridge_notice(state.inner.copy_notice, |(tone, msg)| (msg, tone));
        state
    }

    pub(super) fn is_open(&self) -> bool {
        self.inner.opened.get()
    }

    pub(super) fn open(&self, id: String, short_id: String, name: String) {
        self.close_socket();
        let i = &self.inner;
        let next_gen = i.generation.get().wrapping_add(1);
        i.generation.set(next_gen);
        i.retry_count.set(0);
        i.stop_retry.set(false);
        i.container_id.set(id);
        i.short_id.set(short_id);
        i.container_name.set(name);
        i.tail.set(200);
        i.paused.set(false);
        i.paused_new_lines.set(0);
        i.error.set(None);
        i.copy_notice.set(None);
        i.lines.set(VecDeque::new());
        i.status.set(ConnStatus::Connecting);
        i.opened.set(true);
        self.start_stream(next_gen, true);
    }

    pub(super) fn close(&self) {
        let i = &self.inner;
        let next_gen = i.generation.get().wrapping_add(1);
        i.generation.set(next_gen);
        i.stop_retry.set(true);
        self.close_socket();
        i.opened.set(false);
    }

    fn close_socket(&self) {
        #[cfg(target_arch = "wasm32")]
        {
            self.inner.socket.borrow_mut().take();
        }
    }

    fn change_tail(&self, new_tail: u32) {
        let i = &self.inner;
        if i.tail.get_untracked() == new_tail {
            return;
        }
        i.tail.set(new_tail);
        self.reconnect_fresh();
    }

    fn reconnect_fresh(&self) {
        self.close_socket();
        let i = &self.inner;
        let next_gen = i.generation.get().wrapping_add(1);
        i.generation.set(next_gen);
        i.retry_count.set(0);
        i.stop_retry.set(false);
        i.paused_new_lines.set(0);
        i.error.set(None);
        i.copy_notice.set(None);
        i.lines.set(VecDeque::new());
        i.status.set(ConnStatus::Connecting);
        self.start_stream(next_gen, true);
    }

    fn clear_lines(&self) {
        self.inner.lines.set(VecDeque::new());
        self.inner.paused_new_lines.set(0);
    }

    fn toggle_pause(&self) {
        let i = &self.inner;
        let next = !i.paused.get_untracked();
        i.paused.set(next);
        if !next {
            i.paused_new_lines.set(0);
            self.scroll_to_end();
        }
    }

    /// One explicit positioning on open snapshot and on resume; streaming
    /// otherwise relies on the list's `follow_end` and keeps the reader's place.
    fn scroll_to_end(&self) {
        self.inner.list_ref.scroll_to_end(false);
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn append_line(&self, text: String, is_stderr: bool) {
        let i = &self.inner;
        let seq = i.line_seq.get().wrapping_add(1);
        i.line_seq.set(seq);
        i.lines.update(|list| {
            list.push_back(LogLine {
                seq,
                text,
                is_stderr,
            });
            while list.len() > MAX_LOG_LINES {
                list.pop_front();
            }
        });
        if i.paused.get_untracked() {
            i.paused_new_lines.update(|n| *n += 1);
        }
    }

    fn start_stream(&self, generation: u64, fetch_initial: bool) {
        let i = &self.inner;
        let id = i.container_id.get_untracked();
        let tail = i.tail.get_untracked();
        let logs = self.clone();

        if fetch_initial {
            crate::spawn_root(i.owner, async move {
                let ep = format!("containers/{}/logs?tail={tail}", encode_segment(&id));
                match api_req::<ContainerLogsData>("GET", &ep, None).await {
                    Ok(data) => {
                        if logs.inner.generation.get() != generation
                            || !logs.inner.opened.get_untracked()
                        {
                            return;
                        }
                        let mut initial: VecDeque<LogLine> = VecDeque::new();
                        let start = data.lines.len().saturating_sub(MAX_LOG_LINES);
                        for line in data.lines.into_iter().skip(start) {
                            let seq = logs.inner.line_seq.get().wrapping_add(1);
                            logs.inner.line_seq.set(seq);
                            initial.push_back(LogLine {
                                seq,
                                text: line,
                                is_stderr: false,
                            });
                        }
                        logs.inner.lines.set(initial);
                        if !logs.inner.paused.get_untracked() {
                            logs.scroll_to_end();
                        }
                        // Snapshot already contains the last `tail` lines; stream
                        // only new lines to avoid duplicating history on open.
                        logs.open_ws(generation, true);
                    }
                    Err(e) => {
                        if logs.inner.generation.get() != generation
                            || !logs.inner.opened.get_untracked()
                        {
                            return;
                        }
                        logs.inner.error.set(Some(SharedString::from(e.message)));
                        logs.inner.status.set(ConnStatus::Disconnected);
                    }
                }
            });
        } else {
            self.open_ws(generation, false);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_ws(&self, _generation: u64, _only_new: bool) {
        self.inner.status.set(ConnStatus::Disconnected);
    }

    #[cfg(target_arch = "wasm32")]
    fn open_ws(&self, generation: u64, only_new: bool) {
        use futures_channel::mpsc;
        use wasm_bindgen::{JsCast, closure::Closure};
        use web_sys::{CloseEvent, MessageEvent, WebSocket};

        enum WsEvent {
            Open,
            Line { line: String, is_stderr: bool },
            ServerError(String),
            Closed,
        }

        if self.inner.generation.get() != generation || !self.inner.opened.get_untracked() {
            return;
        }
        self.close_socket();
        self.inner.status.set(ConnStatus::Connecting);

        let id = self.inner.container_id.get_untracked();
        let tail = if only_new {
            0
        } else {
            self.inner.tail.get_untracked()
        };
        let url = ws_logs_url(&id, tail);

        let ws = match WebSocket::new(&url) {
            Ok(w) => w,
            Err(_) => {
                self.handle_ws_closed(generation);
                return;
            }
        };

        let (tx, mut rx) = mpsc::unbounded::<WsEvent>();

        let tx_open = tx.clone();
        let on_open = Closure::<dyn FnMut()>::new(move || {
            let _ = tx_open.unbounded_send(WsEvent::Open);
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let tx_msg = tx.clone();
        let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let Some(raw) = e.data().as_string() else {
                return;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
                return;
            };
            if val.get("error").is_some() {
                let msg = val
                    .get("message")
                    .and_then(|v| v.as_str())
                    .or_else(|| val.get("error").and_then(|v| v.as_str()))
                    .unwrap_or("log stream error")
                    .to_owned();
                let _ = tx_msg.unbounded_send(WsEvent::ServerError(msg));
                return;
            }
            if let Some(line) = val.get("line").and_then(|v| v.as_str()) {
                let is_stderr = val
                    .get("stream")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("stderr"));
                let _ = tx_msg.unbounded_send(WsEvent::Line {
                    line: line.to_owned(),
                    is_stderr,
                });
            }
        });
        ws.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));

        let tx_close = tx.clone();
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |_| {
            let _ = tx_close.unbounded_send(WsEvent::Closed);
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        let on_error = Closure::<dyn FnMut()>::new(|| {});
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        *self.inner.socket.borrow_mut() = Some(WsHandle {
            ws,
            _on_open: on_open,
            _on_msg: on_msg,
            _on_close: on_close,
            _on_error: on_error,
        });

        let logs = self.clone();
        crate::spawn_root(self.inner.owner, async move {
            while let Ok(ev) = rx.recv().await {
                if logs.inner.generation.get() != generation || !logs.inner.opened.get_untracked() {
                    break;
                }
                match ev {
                    WsEvent::Open => {
                        logs.inner.retry_count.set(0);
                        logs.inner.status.set(ConnStatus::Connected);
                        logs.inner.error.set(None);
                    }
                    WsEvent::Line { line, is_stderr } => {
                        logs.append_line(line, is_stderr);
                    }
                    WsEvent::ServerError(msg) => {
                        logs.inner.stop_retry.set(true);
                        logs.inner.error.set(Some(SharedString::from(msg)));
                        logs.inner.status.set(ConnStatus::Disconnected);
                        logs.close_socket();
                        break;
                    }
                    WsEvent::Closed => {
                        logs.handle_ws_closed(generation);
                        break;
                    }
                }
            }
        });
    }

    #[cfg(target_arch = "wasm32")]
    fn handle_ws_closed(&self, generation: u64) {
        self.close_socket();
        let i = &self.inner;
        if i.generation.get() != generation || !i.opened.get_untracked() || i.stop_retry.get() {
            return;
        }
        let next_retry = i.retry_count.get().saturating_add(1);
        i.retry_count.set(next_retry);
        if next_retry > MAX_RETRIES {
            i.status.set(ConnStatus::Exhausted);
            return;
        }
        i.status.set(ConnStatus::Reconnecting(next_retry));
        let logs = self.clone();
        i.owner.run(move || {
            set_timeout(RETRY_DELAY, move || {
                if logs.inner.generation.get() == generation
                    && logs.inner.opened.get_untracked()
                    && !logs.inner.stop_retry.get()
                {
                    logs.start_stream(generation, true);
                }
            });
        });
    }
}

#[cfg(target_arch = "wasm32")]
fn ws_logs_url(container_id: &str, tail: u32) -> String {
    let base = crate::api_base();
    let enc_id = encode_segment(container_id);
    let mut url = if base.is_empty() {
        if let Some(win) = web_sys::window() {
            let loc = win.location();
            let scheme = if loc.protocol().map(|p| p == "https:").unwrap_or(false) {
                "wss"
            } else {
                "ws"
            };
            format!(
                "{scheme}://{}/api/v1/ws/docker/logs/{enc_id}?tail={tail}",
                loc.host().unwrap_or_else(|_| "127.0.0.1".into())
            )
        } else {
            format!("ws://127.0.0.1/api/v1/ws/docker/logs/{enc_id}?tail={tail}")
        }
    } else {
        format!(
            "{}/api/v1/ws/docker/logs/{enc_id}?tail={tail}",
            base.replacen("http://", "ws://", 1)
                .replacen("https://", "wss://", 1)
        )
    };
    if let Some(token) = crate::session_token() {
        url.push_str("&token=");
        url.push_str(&encode_segment(&token));
    }
    url
}

// ---------------------------------------------------------------------------
// 日志弹窗视图
// ---------------------------------------------------------------------------

fn download_logs(logs: LogModalState) {
    let id = logs.inner.container_id.get_untracked();
    let tail = logs.inner.tail.get_untracked();
    if id.is_empty() {
        return;
    }
    #[cfg(target_arch = "wasm32")]
    {
        let base = crate::api_base();
        let path = format!(
            "/api/v1/docker/containers/{}/logs/download?tail={tail}",
            encode_segment(&id)
        );
        let url = if base.is_empty() {
            path
        } else {
            format!("{base}{path}")
        };
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(&url, "_blank");
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (id, tail);
    }
}

/// Single virtualized, recycling surface for the log rows: only the rows
/// near the viewport exist, keyed by `seq` so an eviction + append keeps
/// the reader's anchor. Each cell's text and stderr appearance are read
/// reactively from `at.index()` as the cell is reused.
fn log_list_view(logs: &LogModalState) -> List {
    let i = &logs.inner;
    let lines_sig = i.lines;
    let paused_sig = i.paused;
    let list_ref = i.list_ref;
    let owner = i.owner;
    let copy_notice = i.copy_notice;

    list(
        move || lines_sig.with(VecDeque::len),
        move |at| {
            let lines_text = lines_sig;
            let lines_color = lines_sig;
            let lines_copy = lines_sig;
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_start()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(2.0))
                .child(
                    text(move || {
                        lines_text.with(|v| {
                            v.get(at.index())
                                .map(|l| l.text.clone())
                                .unwrap_or_default()
                        })
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .font_family(mono_font)
                    .text_color(move || {
                        if lines_color.with(|v| v.get(at.index()).is_some_and(|l| l.is_stderr)) {
                            dark_err()
                        } else {
                            dark_fg()
                        }
                    }),
                )
                .child(
                    icon_button(
                        Icon::Copy,
                        t!("docker_ui.logs_copy_line"),
                        || false,
                        || false,
                        move || {
                            let line = lines_copy.with(|v| {
                                v.get(at.index())
                                    .map(|l| l.text.clone())
                                    .unwrap_or_default()
                            });
                            copy_text(owner, &line, move |tone, msg| {
                                copy_notice.set(Some((tone, SharedString::from(msg))));
                            });
                        },
                    )
                    .w(px(22.0))
                    .h(px(22.0)),
                )
        },
    )
    .key_at(move |index| lines_sig.with(|v| v.get(index).map(|l| l.seq).unwrap_or(0)))
    .estimated_item_size(px(24.0))
    .follow_end(move || (!paused_sig.get()).then_some(px(36.0)))
    .follow_end_animated(false)
    .empty(
        text(t!("docker_ui.logs_empty"))
            .text_size(px(12.0))
            .font_family(mono_font)
            .text_color(dark_muted),
    )
    .label(t!("docker_ui.logs_view_label"))
    .element_ref(&list_ref)
    .w_full()
    .flex_1()
    .min_w(px(0.0))
    .min_h(px(0.0))
}

pub(super) fn overlay(state: DockerState) -> AnyElement {
    let logs = state.logs.clone();
    let opened = logs.inner.opened;

    when(
        move || opened.get(),
        move || {
            let i = &logs.inner;
            let name_sig = i.container_name;
            let short_sig = i.short_id;
            let tail_sig = i.tail;
            let paused_sig = i.paused;
            let paused_new = i.paused_new_lines;
            let status_sig = i.status;
            let error_sig = i.error;
            let copy_notice = i.copy_notice;

            let logs_pause = logs.clone();
            let logs_clear = logs.clone();
            let logs_retry = logs.clone();
            let logs_close_btn = logs.clone();
            let logs_close_esc = logs.clone();
            let logs_dl = logs.clone();
            let logs_tail = logs.clone();

            let tail_items: Vec<SelectItem> = [100u32, 200, 500, 1000]
                .into_iter()
                .map(|n| SelectItem::new(n.to_string(), t!("docker_ui.logs_tail", n = n)))
                .collect();
            let tail_select = select()
                .accessibility_label(t!("docker_ui.logs_tail_label"))
                .items(tail_items)
                .value(move || SharedString::from(tail_sig.get().to_string()))
                .on_change(move |value: &Option<SharedString>| {
                    if let Some(n) = value.as_deref().and_then(|v| v.parse::<u32>().ok()) {
                        logs_tail.change_tail(n);
                    }
                })
                .trigger(
                    view()
                        .h(px(28.0))
                        .px(px(10.0))
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(move || theme().background)
                        .child(
                            text(move || t!("docker_ui.logs_tail", n = tail_sig.get()))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text("▾")
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        ),
                );

            let body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_1()
                .min_h(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            view()
                                .role(AccessibilityRole::Status)
                                .accessibility_live_region(move || LiveRegion::Polite)
                                .child(status_badge(
                                    move || match status_sig.get() {
                                        ConnStatus::Connecting => t!("docker_ui.logs_connecting"),
                                        #[cfg(target_arch = "wasm32")]
                                        ConnStatus::Connected => t!("docker_ui.logs_connected"),
                                        ConnStatus::Disconnected => {
                                            t!("docker_ui.logs_disconnected")
                                        }
                                        #[cfg(target_arch = "wasm32")]
                                        ConnStatus::Reconnecting(n) => {
                                            t!("docker_ui.logs_reconnecting", n = n)
                                        }
                                        #[cfg(target_arch = "wasm32")]
                                        ConnStatus::Exhausted => {
                                            t!("docker_ui.logs_retry_exhausted")
                                        }
                                    },
                                    move || match status_sig.get() {
                                        #[cfg(target_arch = "wasm32")]
                                        ConnStatus::Connected => Tone::Success,
                                        ConnStatus::Connecting => Tone::Warning,
                                        #[cfg(target_arch = "wasm32")]
                                        ConnStatus::Reconnecting(_) => Tone::Warning,
                                        ConnStatus::Disconnected => Tone::Danger,
                                        #[cfg(target_arch = "wasm32")]
                                        ConnStatus::Exhausted => Tone::Danger,
                                    },
                                )),
                        )
                        .child(
                            text(move || short_sig.get())
                                .text_size(px(12.0))
                                .font_family(mono_font)
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(tail_select)
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child(small_btn(
                                    t!("docker_ui.logs_download"),
                                    || false,
                                    move || download_logs(logs_dl.clone()),
                                ))
                                .child(small_btn(
                                    move || {
                                        if paused_sig.get() {
                                            t!("docker_ui.logs_resume")
                                        } else {
                                            t!("docker_ui.logs_pause")
                                        }
                                    },
                                    || false,
                                    move || logs_pause.toggle_pause(),
                                ))
                                .child(small_btn(
                                    t!("docker_ui.logs_clear"),
                                    || false,
                                    move || {
                                        logs_clear.clear_lines();
                                    },
                                ))
                                .child(when(
                                    move || match status_sig.get() {
                                        ConnStatus::Disconnected => true,
                                        #[cfg(target_arch = "wasm32")]
                                        ConnStatus::Exhausted => true,
                                        _ => false,
                                    },
                                    move || {
                                        let l_r = logs_retry.clone();
                                        small_btn(
                                            t!("docker_ui.logs_reconnect"),
                                            || false,
                                            move || {
                                                l_r.reconnect_fresh();
                                            },
                                        )
                                    },
                                )),
                        ),
                )
                .child(when(
                    move || error_sig.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || error_sig.get().map(|s| s.to_string()).unwrap_or_default(),
                            || Tone::Danger,
                        )
                    },
                ))
                .child(when(
                    move || paused_sig.get() && paused_new.get() > 0,
                    move || {
                        inline_alert(
                            move || t!("docker_ui.logs_paused_hint", n = paused_new.get()),
                            || Tone::Warning,
                        )
                    },
                ))
                .child(when(
                    move || copy_notice.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || {
                                copy_notice
                                    .with(|n| n.as_ref().map(|(_, msg)| msg.clone()))
                                    .unwrap_or_default()
                            },
                            move || {
                                copy_notice
                                    .with(|n| n.as_ref().map_or(Tone::Muted, |(tone, _)| *tone))
                            },
                        )
                    },
                ))
                .child(
                    view()
                        .w_full()
                        .flex_1()
                        .min_h(px(220.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(dark_bg)
                        .overflow_hidden()
                        .child(log_list_view(&logs)),
                );
            let title = t!("docker_ui.logs_title", name = name_sig.get_untracked());
            let subtitle = short_sig.get_untracked();
            let on_close: Rc<dyn Fn()> = Rc::new(move || logs_close_esc.close());
            let footer = view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary(t!("docker_ui.close"), move || {
                    logs_close_btn.close();
                }));
            modal_frame(
                ModalFrame::new(title, 900.0, on_close, body)
                    .height(700.0)
                    .subtitle(subtitle)
                    .footer(footer),
            )
        },
    )
    .into_element()
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use nsh_core::{
        ApproxTextEngine, Color, Command, Core, EventKind, EventPayload, MountItem, NodeId,
        element::Root,
        geometry::{Points, Size},
    };

    use super::*;

    thread_local! {
        static ACTIVE_LOGS: RefCell<Option<LogModalState>> = const { RefCell::new(None) };
        static NEXT_STEP: Cell<Option<fn(&LogModalState)>> = const { Cell::new(None) };
        static TEST_GEN: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    }

    #[component]
    fn LogListSurface() -> impl IntoElement {
        let logs = LogModalState::new(Owner::current());
        ACTIVE_LOGS.with(|slot| *slot.borrow_mut() = Some(logs.clone()));
        view()
            .flex_1()
            .child(log_list_view(&logs))
            .child(text("step").on_press(move || {
                if let Some(step) = NEXT_STEP.with(|slot| slot.take()) {
                    step(&logs);
                }
            }))
    }

    struct Fixture {
        core: Core<ApproxTextEngine>,
        trigger: NodeId,
    }

    fn fixture() -> Fixture {
        ACTIVE_LOGS.with(|slot| *slot.borrow_mut() = None);
        NEXT_STEP.with(|slot| slot.set(None));
        let size = Size::new(Points(900.0), Points(600.0));
        let mut core = crate::hub_ui::test_locale::core(size);
        core.mount_root(&Root::new::<LogListSurface>(|| ()));
        let items = drain(&mut core);
        let mut trigger = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text == "step" => Some(*id),
                _ => None,
            })
            .expect("test trigger");
        while !core.listens(trigger, EventKind::Press) {
            trigger = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == trigger => Some(*parent),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing press target: step"));
        }
        Fixture { core, trigger }
    }

    impl Fixture {
        /// Runs `step` inside this core's reactive runtime and drains the
        /// resulting mount items.
        fn step(&mut self, step: fn(&LogModalState)) -> Vec<MountItem> {
            NEXT_STEP.with(|slot| slot.set(Some(step)));
            self.core
                .component_event(self.trigger, EventKind::Press, &EventPayload::None);
            drain(&mut self.core)
        }
    }

    fn drain(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        let mut items = Vec::new();
        while let Some(batch) = core.commit() {
            items.extend(batch.items);
        }
        items
    }

    fn visible_lines(items: &[MountItem]) -> Vec<(String, Option<Color>)> {
        items
            .iter()
            .filter_map(|item| match item {
                MountItem::Text { text, .. }
                    if text.text.starts_with("line-") || text.text.starts_with("err-") =>
                {
                    Some((text.text.clone(), text.spans.first().map(|s| s.style.color)))
                }
                _ => None,
            })
            .collect()
    }

    fn line_number(text: &str) -> u32 {
        text.rsplit('-').next().unwrap().parse().unwrap()
    }

    fn color_of(lines: &[(String, Option<Color>)], prefix: &str) -> Color {
        lines
            .iter()
            .find(|(text, color)| text.starts_with(prefix) && color.is_some())
            .and_then(|(_, color)| *color)
            .expect("visible row of each stream")
    }

    #[test]
    fn ring_buffer_keeps_last_2000_lines_and_monotonic_seq() {
        crate::with_page_owner(|| {
            let logs = LogModalState::new(Owner::current());
            for n in 0..2100u32 {
                logs.append_line(format!("line-{n}"), n % 5 == 0);
            }
            logs.inner.lines.with(|v| {
                assert_eq!(v.len(), MAX_LOG_LINES);
                assert_eq!(v.front().unwrap().seq, 101);
                assert_eq!(v.back().unwrap().seq, 2100);
                assert_eq!(v.front().unwrap().text, "line-100");
                assert_eq!(v.back().unwrap().text, "line-2099");
                assert!(v.iter().map(|l| l.seq).eq(101..=2100));
                assert_eq!(v[95].text, "line-195");
                assert!(v[95].is_stderr);
                assert!(!v[96].is_stderr);
            });
            assert_eq!(logs.inner.paused_new_lines.get_untracked(), 0);
        });
    }

    #[test]
    fn virtual_list_mounts_bounded_rows_and_recycles_on_equal_length_rotation() {
        let mut f = fixture();
        let initial = f.step(|logs| {
            for n in 0..2100u32 {
                let is_err = n % 5 == 0;
                let prefix = if is_err { "err-" } else { "line-" };
                logs.append_line(format!("{prefix}{n}"), is_err);
            }
        });
        let visible = visible_lines(&initial);
        assert!(!visible.is_empty());
        assert!(visible.len() < 120, "mounted {} log rows", visible.len());
        assert!(
            visible
                .iter()
                .all(|(text, _)| (100..=2099).contains(&line_number(text)))
        );
        let err_color = color_of(&visible, "err-");
        let out_color = color_of(&visible, "line-");
        assert_ne!(
            err_color, out_color,
            "stderr must look different from stdout"
        );

        // Rotation keeps the count at 2000 while shifting every seq by 100.
        let rotated = f.step(|logs| {
            for n in 2100..2200u32 {
                let is_err = n % 5 == 0;
                let prefix = if is_err { "err-" } else { "line-" };
                logs.append_line(format!("{prefix}{n}"), is_err);
            }
        });
        let after = visible_lines(&rotated);
        assert!(!after.is_empty());
        assert!(after.len() < 120, "mounted {} log rows", after.len());
        assert!(
            after
                .iter()
                .all(|(text, _)| (200..=2199).contains(&line_number(text)))
        );
        for (text, color) in &after {
            assert_eq!(
                *color == Some(err_color),
                line_number(text) % 5 == 0,
                "stderr appearance must be read reactively at the recycled index: {text}"
            );
        }
        let deleted = rotated
            .iter()
            .filter(|item| matches!(item, MountItem::Delete { .. }))
            .count();
        assert!(deleted < 120, "rotation deleted {deleted} view nodes");
    }

    #[test]
    fn pause_counts_stream_and_resume_only_seeks_end_explicitly() {
        let mut f = fixture();
        let paused = f.step(|logs| {
            logs.toggle_pause();
            assert!(logs.inner.paused.get_untracked());
            for n in 0..7u32 {
                logs.append_line(format!("line-{n}"), false);
            }
            assert_eq!(logs.inner.paused_new_lines.get_untracked(), 7);
        });
        assert!(!paused.iter().any(|item| matches!(
            item,
            MountItem::Command {
                command: Command::ScrollToEnd { .. },
                ..
            }
        )));

        let resumed = f.step(|logs| {
            logs.toggle_pause();
            assert!(!logs.inner.paused.get_untracked());
            assert_eq!(logs.inner.paused_new_lines.get_untracked(), 0);
        });
        assert!(resumed.iter().any(|item| matches!(
            item,
            MountItem::Command {
                command: Command::ScrollToEnd { animated: false }
                    | Command::ScrollTo {
                        animated: false,
                        ..
                    },
                ..
            }
        )));
    }

    #[test]
    fn close_reopen_and_clear_invalidate_old_generation() {
        let mut f = fixture();
        f.step(|logs| {
            let initial_gen = logs.inner.generation.get();
            TEST_GEN.with(|slot| slot.set((initial_gen, initial_gen)));
            logs.append_line("line-0".into(), false);
            logs.close();
            assert!(!logs.is_open());
            assert_eq!(logs.inner.generation.get(), initial_gen.wrapping_add(1));
            assert!(logs.inner.stop_retry.get());
            logs.clear_lines();
            assert!(logs.inner.lines.with(VecDeque::is_empty));
            assert_eq!(logs.inner.paused_new_lines.get_untracked(), 0);
        });

        f.step(|logs| {
            let (initial_gen, _) = TEST_GEN.with(|slot| slot.get());
            logs.open("cid".into(), "cid".into(), "app".into());
            assert!(logs.is_open());
            assert_eq!(logs.inner.generation.get(), initial_gen.wrapping_add(2));
            assert_eq!(logs.inner.tail.get_untracked(), 200);
            assert!(!logs.inner.paused.get_untracked());
            assert!(logs.inner.lines.with(VecDeque::is_empty));
            let reopened_gen = logs.inner.generation.get();
            TEST_GEN.with(|slot| slot.set((initial_gen, reopened_gen)));
        });

        // A second close/open pair keeps advancing the generation so a late
        // stream from an earlier open can never pass the guard.
        f.step(|logs| {
            let (initial_gen, reopened_gen) = TEST_GEN.with(|slot| slot.get());
            logs.close();
            logs.open("cid".into(), "cid".into(), "app".into());
            assert_eq!(logs.inner.generation.get(), reopened_gen.wrapping_add(2));
            assert_ne!(logs.inner.generation.get(), initial_gen);
        });
    }
}
