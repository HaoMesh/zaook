use super::*;
use crate::monitor::fmt_bytes;
use nsh_core::time::{Instant, now};

#[derive(Deserialize)]
struct RecordResult {
    recording: bool,
    file: String,
    #[serde(default)]
    bytes: u64,
}

pub(super) fn record(state: State, pane: Rc<Pane>) {
    if pane.record_busy.get_untracked() || !pane.ready() {
        return;
    }
    pane.record_busy.set(true);
    let op = if pane.recording.get_untracked() {
        "stop"
    } else {
        "start"
    };
    crate::spawn_root(pane.owner, async move {
        let path = format!("sessions/{}/record/{op}", segment(&pane.session_id));
        let result = api::<RecordResult>("POST", &path, None).await;
        pane.record_busy.set(false);
        match result {
            Ok(info) => {
                pane.recording.set(info.recording && pane.ready());
                pane.recording_file.set(Some(info.file.clone()));
                if info.recording {
                    state.notice.set(Some((
                        Tone::Success,
                        t!("system5_terminal_recording_started"),
                    )));
                } else {
                    state.notice.set(Some((
                        Tone::Success,
                        t!(
                            "terminal_ui.saved",
                            file = info.file,
                            size = fmt_bytes(info.bytes)
                        ),
                    )));
                    state.recordings_revision.update(|r| *r += 1);
                }
            }
            Err(e) => state.error(e),
        }
    });
}

#[derive(Deserialize, Clone, PartialEq)]
struct Recording {
    name: String,
    size: u64,
    created_at: crate::ApiTime,
}

#[derive(Deserialize)]
struct Recordings {
    items: Vec<Recording>,
}

#[derive(Deserialize)]
struct Header {
    version: u8,
    width: u16,
    height: u16,
}

#[derive(PartialEq)]
struct Cast {
    name: String,
    size: TerminalSize,
    duration: f64,
    events: Vec<(f64, String)>,
}

fn parse(name: String, text: &str) -> Option<Cast> {
    let mut lines = text.lines();
    let header: Header = serde_json::from_str(lines.next()?).ok()?;
    // 录制文件不可信；限制一次分配的网格大小。
    if header.version != 2
        || !(1..=1000).contains(&header.width)
        || !(1..=500).contains(&header.height)
    {
        return None;
    }
    let mut cast = Cast {
        name,
        size: TerminalSize::new(header.width, header.height),
        duration: 0.0,
        events: Vec::new(),
    };
    for line in lines.filter(|line| !line.trim().is_empty()) {
        let (time, kind, data): (f64, String, Value) = serde_json::from_str(line).ok()?;
        if !time.is_finite() || time < cast.duration {
            return None;
        }
        cast.duration = time;
        if kind == "o" {
            let Value::String(text) = data else {
                return None;
            };
            cast.events.push((time, text));
        }
    }
    Some(cast)
}

#[derive(Clone, Copy)]
struct Library {
    owner: Owner,
    reload: Signal<u64>,
    items: Signal<Option<Vec<Recording>>>,
    loading: Signal<bool>,
    fetching: Signal<bool>,
    error: Signal<Option<String>>,
    notice: Signal<Option<(Tone, String)>>,
    selected: Signal<Option<Rc<Cast>>>,
}

impl Library {
    fn fetch(self, name: String, play: bool) {
        if self.loading.get_untracked() || self.fetching.get_untracked() {
            return;
        }
        self.error.set(None);
        self.notice.set(None);
        self.fetching.set(true);
        crate::spawn_root(self.owner, async move {
            let path = format!("recordings/{}", segment(&name));
            let result = request("GET", &path, None).await.and_then(|text| {
                if play {
                    let cast = parse(name, &text).ok_or_else(|| t!("terminal_ui.invalid_cast"))?;
                    self.selected.set(Some(Rc::new(cast)));
                    Ok(())
                } else {
                    browser::download(&name, &text)?;
                    self.notice.set(Some((
                        Tone::Success,
                        t!("system5_terminal_download", name = name),
                    )));
                    Ok(())
                }
            });
            if let Err(e) = result {
                self.error.set(Some(e));
            }
            self.fetching.set(false);
        });
    }

    fn item(self, entry: Recording) -> View {
        let name = entry.name;
        let play = name.clone();
        view()
            .w_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex_col()
            .gap(px(5.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(move || theme().border)
            .child(
                row()
                    .w_full()
                    .min_w(px(0.0))
                    .child(
                        text(name.clone())
                            .flex_1()
                            .min_w(px(0.0))
                            .max_w_full()
                            .truncate()
                            .tooltip(crate::ui_layout::text_tooltip(name.clone()))
                            .text_size(px(13.0)),
                    )
                    .child(status_badge(t!("terminal_ui.record"), || Tone::Info)),
            )
            .child(hint(format!(
                "{} · {}",
                fmt_bytes(entry.size),
                entry.created_at.format()
            )))
            .child(
                row()
                    .flex_wrap()
                    .child(button_secondary_state(
                        t!("terminal_ui.replay"),
                        move || self.loading.get() || self.fetching.get(),
                        move || self.fetch(play.clone(), true),
                    ))
                    .child(button_secondary_state(
                        t!("terminal_ui.download"),
                        move || self.loading.get() || self.fetching.get(),
                        move || self.fetch(name.clone(), false),
                    )),
            )
    }
}

pub(super) fn recordings(state: State) -> View {
    let lib = Library {
        owner: Owner::current(),
        reload: state.recordings_revision,
        items: signal(None),
        loading: signal(false),
        fetching: signal(false),
        error: signal(None),
        notice: state.notice,
        selected: signal(None),
    };
    effect(move || {
        lib.reload.get();
        lib.error.set(None);
        lib.loading.set(true);
        spawn(async move {
            match api::<Recordings>("GET", "recordings", None).await {
                Ok(records) => lib.items.set(Some(records.items)),
                Err(e) => lib.error.set(Some(e)),
            }
            lib.loading.set(false);
        });
    });
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .flex_1()
        .gap(px(6.0))
        .child(button_secondary_state(
            t!("terminal_ui.refresh"),
            move || lib.loading.get() || lib.fetching.get(),
            move || lib.reload.update(|v| *v += 1),
        ))
        .child(when(
            move || lib.loading.get() || lib.fetching.get(),
            || crate::ui_layout::loading_state(t!("terminal_ui.loading")),
        ))
        .child(when(
            move || lib.error.with(Option::is_some),
            move || inline_alert(move || lib.error.get().unwrap_or_default(), || Tone::Danger),
        ))
        .child(
            scroll()
                .w_full()
                .min_w(px(0.0))
                .flex_1()
                .child(dynamic(move || {
                    lib.items.get().map(|items| {
                        if items.is_empty() {
                            return crate::ui_layout::empty_state(
                                t!("terminal_ui.no_recordings"),
                                Some(t!("system3_terminal_recordings_empty").to_string()),
                                None,
                            )
                            .into_element();
                        }
                        view()
                            .w_full()
                            .flex_col()
                            .children(items.into_iter().map(|item| lib.item(item)))
                            .into_element()
                    })
                })),
        )
        .child(dynamic(move || {
            lib.selected.get().map(|cast| player(cast, lib.selected))
        }))
}

struct Player {
    owner: Owner,
    cast: Rc<Cast>,
    term: ComponentRef<Terminal>,
    playing: Signal<bool>,
    speed: Signal<f64>,
    position: Signal<f64>,
    anchor: Cell<(Instant, f64)>,
    next: Cell<usize>,
    generation: Cell<u64>,
}

impl Player {
    fn position_now(&self) -> f64 {
        let (start, offset) = self.anchor.get();
        (offset + now().saturating_duration_since(start).as_secs_f64() * self.speed.get_untracked())
            .min(self.cast.duration)
    }

    fn pause(&self) {
        if self.playing.get_untracked() {
            self.position.set(self.position_now());
        }
        self.playing.set(false);
        self.generation.set(self.generation.get() + 1);
    }

    fn restart(self: &Rc<Self>) {
        self.pause();
        if let Some(api) = self.term.api::<TerminalApi>() {
            api.reset();
        }
        self.position.set(0.0);
        self.next.set(0);
        self.play();
    }

    fn play(self: &Rc<Self>) {
        self.anchor.set((now(), self.position.get_untracked()));
        self.playing.set(true);
        self.tick();
    }

    fn set_speed(self: &Rc<Self>, speed: f64) {
        let resume = self.playing.get_untracked();
        self.pause();
        self.speed.set(speed);
        if resume {
            self.play();
        }
    }

    // 用单调时钟计算录制内位置；延迟回调一次补齐到期事件，不累计漂移。
    fn tick(self: &Rc<Self>) {
        let Some(api) = self.term.api::<TerminalApi>() else {
            self.pause();
            return;
        };
        let position = self.position_now();
        let mut i = self.next.get();
        while let Some((at, data)) = self.cast.events.get(i) {
            if *at > position {
                break;
            }
            api.write_bytes(data.as_bytes());
            i += 1;
        }
        self.next.set(i);
        self.position.set(position);
        if position >= self.cast.duration {
            self.playing.set(false);
            return;
        }
        let at = self.cast.events.get(i).map_or(self.cast.duration, |e| e.0);
        let delay = ((at - position) / self.speed.get_untracked()).clamp(0.001, 0.25);
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        self.owner.run(move || {
            set_timeout(Duration::from_secs_f64(delay), move || {
                if let Some(player) = weak.upgrade()
                    && player.generation.get() == generation
                {
                    player.tick();
                }
            })
        });
    }
}

fn player(cast: Rc<Cast>, selected: Signal<Option<Rc<Cast>>>) -> impl IntoElement {
    let p = Rc::new(Player {
        owner: Owner::current(),
        cast: cast.clone(),
        term: component_ref::<Terminal>(),
        playing: signal(false),
        speed: signal(1.0),
        position: signal(0.0),
        anchor: Cell::new((now(), 0.0)),
        next: Cell::new(0),
        generation: Cell::new(0),
    });
    let Player {
        playing,
        speed,
        position,
        ..
    } = *p;
    let duration = cast.duration;
    let toggle = p.clone();
    let restart = p.clone();
    let mut controls = row()
        .flex_wrap()
        .child(action(
            move || {
                if playing.get() {
                    t!("terminal_ui.pause")
                } else {
                    t!("terminal_ui.play")
                }
            },
            move || {
                if playing.get_untracked() {
                    toggle.pause();
                } else if position.get_untracked() >= duration {
                    toggle.restart();
                } else {
                    toggle.play();
                }
            },
        ))
        .child(action(t!("terminal_ui.restart"), move || restart.restart()));
    for factor in [0.5, 1.0, 2.0, 4.0] {
        let rate = p.clone();
        controls = controls.child(filter_chip(
            format!("{factor}×"),
            move || speed.get() == factor,
            move || rate.set_speed(factor),
        ));
    }
    controls = controls.child(hint(move || {
        t!(
            "terminal_ui.progress",
            current = format!("{:.1}", position.get()),
            total = format!("{duration:.1}")
        )
    }));
    let size = cast.size;
    let terminal_ref = p.term;
    let output = dynamic(move || {
        screen::Screen::Replay(
            size,
            Rc::new(RefCell::new(VtEmulator::new(size, SCROLLBACK as usize))),
        )
        .provide();
        terminal()
            .component_ref(&terminal_ref)
            .read_only(true)
            .scrollback(SCROLLBACK)
            .font_family(terminal_font_family)
            .font_size(px(TERMINAL_FONT_SIZE))
            .line_height(px(TERMINAL_LINE_HEIGHT))
            .h_full()
            .w(px(size.cols as f32 * 9.5 + 4.0))
    });
    let close = move || {
        p.pause();
        selected.set(None);
    };
    let cancel = close.clone();
    let content = card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .h(move || {
            px((window().height.0 - 36.0)
                .min(size.rows as f32 * TERMINAL_LINE_HEIGHT + 152.0)
                .max(260.0))
        })
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .child(
                    text(format!("{} · {} × {}", cast.name, size.cols, size.rows))
                        .min_w(px(0.0))
                        .flex_1()
                        .truncate(),
                )
                .child(status_badge(
                    move || {
                        if playing.get() {
                            t!("system2_playing")
                        } else if duration > 0.0 && position.get() >= duration {
                            t!("system2_finished")
                        } else if position.get() > 0.0 {
                            t!("system2_paused")
                        } else {
                            t!("system2_ready")
                        }
                    },
                    move || {
                        if playing.get() {
                            Tone::Success
                        } else if duration > 0.0 && position.get() >= duration {
                            Tone::Muted
                        } else if position.get() > 0.0 {
                            Tone::Warning
                        } else {
                            Tone::Info
                        }
                    },
                ))
                .child(action(t!("terminal_ui.close"), close)),
        )
        .child(
            scroll()
                .horizontal()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .child(output),
        )
        .child(controls.w_full().min_w(px(0.0)));
    modal(1040.0, content, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_output_only_preserves_time_and_bytes() {
        let raw = "{\"version\":2,\"width\":100,\"height\":40}\n[0,\"i\",\"ls\"]\n[0.3,\"o\",\"a\\r\\n\"]\n[1.2,\"m\",\"end\"]\n";
        let cast = parse("a.cast".into(), raw).unwrap();
        assert_eq!(cast.size, TerminalSize::new(100, 40));
        assert_eq!(cast.duration, 1.2);
        assert_eq!(cast.events, [(0.3, "a\r\n".into())]);
        for bad in [
            raw.replace("version\":2", "version\":1"),
            raw.replace("100", "0"),
            format!("{raw}[0,\"o\",\"oops\"]"),
        ] {
            assert!(parse("bad".into(), &bad).is_none());
        }
    }
}
