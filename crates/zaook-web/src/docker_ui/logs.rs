//! Docker 容器日志流弹窗：HTTP 初始拉取 + WebSocket 实时追加 + 断线重连（最多 5 次）。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use nsh_base::theme;
use nsh_core::{prelude::*, t};
use serde::Deserialize;

use super::*;
use crate::ui::{Tone, button_secondary, card, filter_chip, inline_alert, status_badge};

const MAX_LOG_LINES: usize = 2000;
const MAX_RETRIES: u8 = 5;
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
    Connected,
    Disconnected,
    Reconnecting(u8),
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
    lines: Signal<Vec<LogLine>>,
    scroll_ref: ElementRef,
    #[cfg(target_arch = "wasm32")]
    socket: RefCell<Option<WsHandle>>,
}

#[derive(Clone)]
pub(super) struct LogModalState {
    inner: Rc<LogsInner>,
}

impl LogModalState {
    pub(super) fn new(owner: Owner) -> Self {
        Self {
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
                lines: signal(Vec::new()),
                scroll_ref: element_ref(),
                #[cfg(target_arch = "wasm32")]
                socket: RefCell::new(None),
            }),
        }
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
        i.lines.set(Vec::new());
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
        i.lines.set(Vec::new());
        i.status.set(ConnStatus::Connecting);
        self.start_stream(next_gen, true);
    }

    fn clear_lines(&self) {
        self.inner.lines.set(Vec::new());
        self.inner.paused_new_lines.set(0);
    }

    fn toggle_pause(&self) {
        let i = &self.inner;
        let next = !i.paused.get_untracked();
        i.paused.set(next);
        if !next {
            i.paused_new_lines.set(0);
            self.scroll_to_bottom();
        }
    }

    fn scroll_to_bottom(&self) {
        let sr = self.inner.scroll_ref;
        self.inner.owner.run(move || {
            set_timeout(Duration::ZERO, move || {
                sr.scroll_to_end(false);
            });
        });
    }

    fn append_line(&self, text: String, is_stderr: bool) {
        let i = &self.inner;
        let seq = i.line_seq.get().wrapping_add(1);
        i.line_seq.set(seq);
        i.lines.update(|list| {
            list.push(LogLine {
                seq,
                text,
                is_stderr,
            });
            if list.len() > MAX_LOG_LINES {
                let overflow = list.len() - MAX_LOG_LINES;
                list.drain(0..overflow);
            }
        });
        if i.paused.get_untracked() {
            i.paused_new_lines.update(|n| *n += 1);
        } else {
            self.scroll_to_bottom();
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
                        let mut initial: Vec<LogLine> = Vec::new();
                        let start = data.lines.len().saturating_sub(MAX_LOG_LINES);
                        for line in data.lines.into_iter().skip(start) {
                            let seq = logs.inner.line_seq.get().wrapping_add(1);
                            logs.inner.line_seq.set(seq);
                            initial.push(LogLine {
                                seq,
                                text: line,
                                is_stderr: false,
                            });
                        }
                        logs.inner.lines.set(initial);
                        if !logs.inner.paused.get_untracked() {
                            logs.scroll_to_bottom();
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
            let lines_sig = i.lines;
            let sr = i.scroll_ref;

            let logs_pause = logs.clone();
            let logs_clear = logs.clone();
            let logs_retry = logs.clone();
            let logs_close_btn = logs.clone();
            let logs_close_esc = logs.clone();
            let logs_dl = logs.clone();

            let mut tail_chips = view().flex_row().items_center().flex_wrap().gap(px(6.0));
            for n in [100u32, 200, 500, 1000] {
                let l_chip = logs.clone();
                tail_chips = tail_chips.child(filter_chip(
                    t!("docker_ui.logs_tail", n = n),
                    move || tail_sig.get() == n,
                    move || l_chip.change_tail(n),
                ));
            }

            let content = card()
                .w_full()
                .min_w(px(0.0))
                .max_w_full()
                .max_h(move || px((window().height.0 - 32.0).max(280.0)))
                .overflow_hidden()
                .gap(px(10.0))
                // 标题栏
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            view()
                                .min_w(px(0.0))
                                .max_w_full()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    text(move || t!("docker_ui.logs_title", name = name_sig.get()))
                                        .max_w_full()
                                        .truncate()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(
                                    text(move || short_sig.get())
                                        .text_size(px(12.0))
                                        .font_family(mono_font)
                                        .text_color(move || theme().muted_foreground),
                                )
                                .child(status_badge(
                                    move || match status_sig.get() {
                                        ConnStatus::Connecting => t!("docker_ui.logs_connecting"),
                                        ConnStatus::Connected => t!("docker_ui.logs_connected"),
                                        ConnStatus::Disconnected => {
                                            t!("docker_ui.logs_disconnected")
                                        }
                                        ConnStatus::Reconnecting(n) => {
                                            t!("docker_ui.logs_reconnecting", n = n)
                                        }
                                        ConnStatus::Exhausted => {
                                            t!("docker_ui.logs_retry_exhausted")
                                        }
                                    },
                                    move || match status_sig.get() {
                                        ConnStatus::Connected => Tone::Success,
                                        ConnStatus::Connecting | ConnStatus::Reconnecting(_) => {
                                            Tone::Warning
                                        }
                                        ConnStatus::Disconnected | ConnStatus::Exhausted => {
                                            Tone::Danger
                                        }
                                    },
                                )),
                        )
                        .child(button_secondary(t!("docker_ui.close"), move || {
                            logs_close_btn.close();
                        })),
                )
                // 控制栏
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(tail_chips)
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
                                    move || {
                                        matches!(
                                            status_sig.get(),
                                            ConnStatus::Exhausted | ConnStatus::Disconnected
                                        )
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
                // 错误条
                .child(when(
                    move || error_sig.with(Option::is_some),
                    move || {
                        inline_alert(
                            move || error_sig.get().map(|s| s.to_string()).unwrap_or_default(),
                            || Tone::Danger,
                        )
                    },
                ))
                // 暂停滚动提示
                .child(when(
                    move || paused_sig.get() && paused_new.get() > 0,
                    move || {
                        inline_alert(
                            move || t!("docker_ui.logs_paused_hint", n = paused_new.get()),
                            || Tone::Warning,
                        )
                    },
                ))
                // 黑底等宽日志滚动区
                .child(
                    view()
                        .w_full()
                        .h(move || px((window().height.0 - 240.0).clamp(220.0, 440.0)))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(dark_bg)
                        .overflow_hidden()
                        .child(
                            scroll()
                                .w_full()
                                .h_full()
                                .min_w(px(0.0))
                                .element_ref(&sr)
                                .child(
                                    scroll().horizontal().w_full().child(
                                        view()
                                            .w_full()
                                            .flex_col()
                                            .p(px(10.0))
                                            .gap(px(2.0))
                                            .child(when(
                                                move || lines_sig.with(Vec::is_empty),
                                                || {
                                                    text(t!("docker_ui.logs_empty"))
                                                        .text_size(px(12.0))
                                                        .font_family(mono_font)
                                                        .text_color(dark_muted)
                                                },
                                            ))
                                            .child(each(
                                                move || lines_sig.get(),
                                                |line: &LogLine| line.seq,
                                                move |line: ReadSignal<LogLine>, _| {
                                                    let is_err =
                                                        line.with_untracked(|l| l.is_stderr);
                                                    text(move || line.get().text)
                                                        .w_full()
                                                        .text_size(px(12.0))
                                                        .line_height(px(18.0))
                                                        .font_family(mono_font)
                                                        .text_color(move || {
                                                            if is_err {
                                                                dark_err()
                                                            } else {
                                                                dark_fg()
                                                            }
                                                        })
                                                },
                                            )),
                                    ),
                                ),
                        ),
                );

            modal(900.0, content, move || logs_close_esc.close())
        },
    )
    .into_element()
}
