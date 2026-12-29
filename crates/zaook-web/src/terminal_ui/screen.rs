//! 视图只借用窗格的 VT 状态。隐藏时仍解析字节、响应查询，不缓存无限的原始输出。
use super::*;
use nsh_base::{
    TerminalCursor, TerminalEmulator, TerminalEmulatorEvent as Event, TerminalEmulatorFactory,
    TerminalLine, TerminalModes,
};

#[derive(Clone)]
pub(super) enum Screen {
    Live(Rc<Pane>),
    Replay(TerminalSize, Rc<RefCell<VtEmulator>>),
}

impl Screen {
    // 在每个叶子的独立动态区域中提供，兄弟窗格不共享上下文。
    pub(super) fn provide(self) {
        provide_context(TerminalEmulatorFactory::new(move |_, _| {
            Box::new(self.clone())
        }));
    }

    fn vt(&self) -> &RefCell<VtEmulator> {
        match self {
            Self::Live(pane) => &pane.emulator,
            Self::Replay(_, emulator) => emulator,
        }
    }
}

impl TerminalEmulator for Screen {
    fn feed(&mut self, bytes: &[u8]) {
        self.vt().borrow_mut().feed(bytes);
    }
    fn resize(&mut self, size: TerminalSize) {
        if let Self::Live(pane) = self {
            pane.emulator.borrow_mut().resize(size);
        }
    }
    fn screen_size(&self) -> Option<TerminalSize> {
        match self {
            Self::Live(_) => None,
            Self::Replay(size, _) => Some(*size),
        }
    }
    fn line_count(&self) -> usize {
        self.vt().borrow().line_count()
    }
    fn line(&self, index: usize) -> TerminalLine {
        self.vt().borrow().line(index)
    }
    fn cursor(&self) -> Option<TerminalCursor> {
        self.vt().borrow().cursor()
    }
    fn cursor_position(&self) -> TerminalCursor {
        self.vt().borrow().cursor_position()
    }
    fn modes(&self) -> TerminalModes {
        self.vt().borrow().modes()
    }
    fn take_events(&mut self) -> Vec<Event> {
        let mut events = self.vt().borrow_mut().take_events();
        if let Self::Live(pane) = self {
            // 查询回复不是用户输入，不能广播给其他 PTY 或写入命令历史。
            events.retain(|event| {
                if let Event::Reply(bytes) = event {
                    pane.send(bytes);
                    false
                } else {
                    true
                }
            });
        }
        events
    }
}

impl Pane {
    /// 大输出保护：先入有上限的缓冲，每帧最多写入 64 KiB 并让出事件循环，
    /// 避免 `cat 大文件` / `yes` 之类输出把主线程卡死；超过 8 MiB 积压时丢弃新字节。
    #[cfg(target_arch = "wasm32")]
    pub(super) fn output(self: &Rc<Self>, bytes: &[u8]) {
        let immediate = {
            let mut buf = self.out_buf.borrow_mut();
            let take = text::accept_output(buf.len(), bytes.len());
            buf.extend_from_slice(&bytes[..take]);
            if take < bytes.len() {
                self.dropped
                    .set(self.dropped.get() + (bytes.len() - take) as u64);
            }
            if !self.draining.get() && buf.len() <= text::OUTPUT_CHUNK_BYTES {
                // 常规输出同步写入，不引入定时器延迟（后台标签页定时器会被节流）；
                // 只有单帧或积压超过 64 KiB 时才走分批排空。
                Some(std::mem::take(&mut *buf))
            } else {
                None
            }
        };
        if let Some(chunk) = immediate {
            if !chunk.is_empty() {
                self.write_chunk(&chunk);
            }
        } else if !self.draining.get() && !self.out_buf.borrow().is_empty() {
            self.draining.set(true);
            self.schedule_drain();
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn schedule_drain(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let owner = self.owner;
        owner.run(move || {
            set_timeout(Duration::from_millis(0), move || {
                let Some(pane) = weak.upgrade() else {
                    return;
                };
                let owner = pane.owner;
                owner.run(move || pane.drain_step());
            });
        });
    }

    #[cfg(target_arch = "wasm32")]
    fn drain_step(self: &Rc<Self>) {
        let chunk = {
            let mut buf = self.out_buf.borrow_mut();
            let take = text::drain_len(buf.len());
            buf.drain(..take).collect::<Vec<u8>>()
        };
        if !chunk.is_empty() {
            self.write_chunk(&chunk);
        }
        if self.out_buf.borrow().is_empty() {
            self.draining.set(false);
        } else {
            self.schedule_drain();
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn write_chunk(self: &Rc<Self>, bytes: &[u8]) {
        if let Some(api) = self.term.api::<TerminalApi>() {
            api.write_bytes(bytes);
            return;
        }
        let mut screen = Screen::Live(self.clone());
        screen.feed(bytes);
        for event in screen.take_events() {
            if let Event::Title(title) = event
                && !title.is_empty()
            {
                self.title.set(title);
            }
        }
    }
}
