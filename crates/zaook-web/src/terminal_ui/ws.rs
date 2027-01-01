use super::*;

impl Pane {
    pub(super) fn resize(&self, size: TerminalSize) {
        self.dims.set(size);
        #[cfg(target_arch = "wasm32")]
        if self.ready()
            && let Some(socket) = self.socket.borrow().as_ref()
        {
            let text = json!({"type":"resize", "cols":size.cols, "rows":size.rows}).to_string();
            if socket.ws.send_with_str(&text).is_err() {
                self.disconnected(t!("terminal_ui.disconnected"));
            }
        }
    }

    pub(super) fn send(&self, bytes: &[u8]) -> bool {
        #[cfg(target_arch = "wasm32")]
        if self.ready()
            && let Some(socket) = self.socket.borrow().as_ref()
        {
            if socket.ws.send_with_u8_array(bytes).is_ok() {
                return true;
            }
            self.disconnected(t!("terminal_ui.disconnected"));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = bytes;
        false
    }

    pub(super) fn connect(self: &Rc<Self>) {
        #[cfg(target_arch = "wasm32")]
        match Socket::open(self) {
            Ok(socket) => {
                self.retries.set(0);
                self.socket.replace(Some(socket));
            }
            Err(()) => self.disconnected(t!("terminal_ui.connect_failed")),
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.status
            .set(Status::Error(t!("terminal_ui.browser_only")));
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn reconnect(self: &Rc<Self>) {
        if self.closing.get() {
            self.disconnected(t!("terminal_ui.disconnected"));
            return;
        }
        let attempt = self.retries.get();
        if attempt >= 3 {
            self.disconnected(t!("terminal_ui.disconnected"));
            return;
        }
        self.retries.set(attempt + 1);
        self.status.set(Status::Connecting);
        let weak = Rc::downgrade(self);
        let owner = self.owner;
        let delay = Duration::from_millis(500 * (1 << attempt));
        set_timeout(delay, move || {
            owner.run(|| {
                if let Some(pane) = weak.upgrade()
                    && !pane.closing.get()
                {
                    pane.connect();
                }
            });
        });
    }

    #[cfg(target_arch = "wasm32")]
    fn disconnected(&self, message: String) {
        self.recording.set(false);
        self.status.set(Status::Error(message));
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) use web::Socket;

#[cfg(target_arch = "wasm32")]
mod web {
    use super::*;
    use futures_channel::mpsc;
    use wasm_bindgen::{JsCast, closure::Closure};
    use web_sys::{MessageEvent, WebSocket};

    enum Frame {
        Output(Vec<u8>),
        Control(Value),
        Closed,
    }

    pub(in crate::terminal_ui) struct Socket {
        pub(super) ws: WebSocket,
        _message: Closure<dyn FnMut(MessageEvent)>,
        _closed: Closure<dyn FnMut()>,
    }

    impl Drop for Socket {
        fn drop(&mut self) {
            self.ws.set_onmessage(None);
            self.ws.set_onclose(None);
            self.ws.set_onerror(None);
            let _ = self.ws.close();
        }
    }

    fn url(session: &str) -> Result<String, ()> {
        let mut base = crate::api_base();
        let same_origin = base.is_empty();
        if same_origin {
            base = web_sys::window()
                .ok_or(())?
                .location()
                .origin()
                .map_err(|_| ())?;
        }
        let base = base
            .replacen("https:", "wss:", 1)
            .replacen("http:", "ws:", 1);
        let mut url = format!("{base}/api/v1/ws/terminal?id={}", segment(session));
        if !same_origin && let Some(token) = crate::session_token() {
            url.push_str("&token=");
            url.push_str(&segment(&token));
        }
        Ok(url)
    }

    impl Socket {
        pub(super) fn open(pane: &Rc<Pane>) -> Result<Self, ()> {
            let ws = WebSocket::new(&url(&pane.session_id)?).map_err(|_| ())?;
            // 工作区 web-sys 未启用 BinaryType；设置同一个原生属性，不注入脚本。
            js_sys::Reflect::set(&ws, &"binaryType".into(), &"arraybuffer".into())
                .map_err(|_| ())?;
            let (tx, mut rx) = mpsc::unbounded();
            let output = tx.clone();
            let message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
                let data = e.data();
                let frame = if data.is_instance_of::<js_sys::ArrayBuffer>() {
                    Frame::Output(js_sys::Uint8Array::new(&data).to_vec())
                } else if let Some(raw) = data.as_string()
                    && let Ok(value) = serde_json::from_str(&raw)
                {
                    Frame::Control(value)
                } else {
                    return;
                };
                let _ = output.unbounded_send(frame);
            });
            let closed = Closure::<dyn FnMut()>::new(move || {
                let _ = tx.unbounded_send(Frame::Closed);
            });
            ws.set_onmessage(Some(message.as_ref().unchecked_ref()));
            ws.set_onclose(Some(closed.as_ref().unchecked_ref()));
            ws.set_onerror(Some(closed.as_ref().unchecked_ref()));

            // 浏览器回调不在 NSH 响应式上下文；包括 write_bytes 在内均在任务内执行。
            let weak = Rc::downgrade(pane);
            crate::spawn_root(pane.owner, async move {
                while let Ok(frame) = rx.recv().await {
                    let Some(p) = weak.upgrade() else { break };
                    match frame {
                        Frame::Output(bytes) => p.output(&bytes),
                        Frame::Control(msg) => match msg["type"].as_str() {
                            Some("ready") => {
                                p.status.set(Status::Ready);
                                p.resize(p.dims.get());
                            }
                            Some("exit") => {
                                p.recording.set(false);
                                p.status
                                    .set(Status::Exited(msg["code"].as_i64().unwrap_or(-1) as i32));
                                break;
                            }
                            Some("error") => {
                                let err = msg.get("error").unwrap_or(&msg);
                                let detail = err["message"]
                                    .as_str()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| t!("terminal_ui.connect_failed"));
                                p.disconnected(error_message(
                                    err["code"].as_str().unwrap_or_default(),
                                    detail,
                                ));
                                break;
                            }
                            _ => {}
                        },
                        Frame::Closed => {
                            p.reconnect();
                            break;
                        }
                    }
                }
                if let Some(pane) = weak.upgrade() {
                    pane.socket.take();
                }
            });
            Ok(Self {
                ws,
                _message: message,
                _closed: closed,
            })
        }
    }
}
