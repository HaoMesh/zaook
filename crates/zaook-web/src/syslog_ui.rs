//! 只读系统日志：刷新时重新发现来源，查询时仅提交当前筛选。
use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;

use crate::{
    api_get_authed, encode_segment,
    icons::Icon,
    pages::{
        feedback::{busy_label, copy_button, labeled_icon_button, with_text_tooltip},
        format_datetime_utc8,
    },
    ui::{
        ModalFrame, Tone, button_primary_state, button_secondary_state, filter_chip, inline_alert,
        kv_row, modal_frame, mono_font, status_badge, text_field,
    },
    ui_layout::{
        BODY_SIZE, SECTION_GAP, action_group, chip_group, empty_state, error_state, loading_state,
        page_shell, table_head, table_panel, table_row, td_mono, th, toolbar,
    },
};

const LEVELS: [&str; 9] = [
    "all", "emerg", "alert", "crit", "err", "warning", "notice", "info", "debug",
];

#[derive(Deserialize)]
struct Journal {
    available: bool,
}

#[derive(Deserialize)]
struct LogFile {
    name: String,
}

#[derive(Deserialize)]
struct Sources {
    journald: Journal,
    files: Vec<LogFile>,
}

#[derive(Clone, PartialEq)]
enum Source {
    Journal,
    File(String),
}

impl Source {
    fn label(&self) -> String {
        match self {
            Self::Journal => t!("syslog.journald"),
            Self::File(name) => t!("syslog.file", name = name),
        }
    }

    fn url(
        &self,
        level: &str,
        keyword: &str,
        lines: usize,
        since: Option<i64>,
        unit: &str,
        cursor: Option<&str>,
    ) -> String {
        let source = match self {
            Self::Journal => "journald".into(),
            Self::File(name) => format!("file&name={}", encode_segment(name)),
        };
        let mut url = format!(
            "/api/v1/syslogs/query?source={source}&level={level}&keyword={}&lines={lines}",
            encode_segment(keyword)
        );
        if let Some(since) = since {
            url.push_str(&format!("&since={since}"));
        }
        if !unit.is_empty() {
            url.push_str(&format!("&unit={}", encode_segment(unit)));
        }
        if let Some(cursor) = cursor {
            url.push_str(&format!("&cursor={}", encode_segment(cursor)));
        }
        url
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Range {
    All,
    Last15m,
    Last1h,
    Last24h,
}

impl Range {
    fn since(self) -> Option<i64> {
        let seconds = match self {
            Self::All => return None,
            Self::Last15m => 900,
            Self::Last1h => 3600,
            Self::Last24h => 86_400,
        };
        let now = now_secs();
        Some(now.saturating_sub(seconds))
    }
}

fn now_secs() -> i64 {
    #[cfg(target_arch = "wasm32")]
    {
        (js_sys::Date::now() / 1000.0) as i64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(untagged)]
enum LogTime {
    Unix(u64),
    Text(String),
}

impl LogTime {
    fn label(&self) -> String {
        match self {
            Self::Unix(seconds) => format_datetime_utc8(seconds.saturating_mul(1000)),
            Self::Text(s) if !s.is_empty() => s.clone(),
            _ => t!("common.unknown"),
        }
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct Line {
    time: LogTime,
    level: String,
    unit: String,
    message: String,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Logs {
    lines: Vec<Line>,
    total: usize,
    truncated: bool,
    #[serde(default)]
    bounded: bool,
    #[serde(default)]
    next_cursor: Option<String>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Clone, PartialEq)]
enum Results {
    NoSources,
    Loading,
    Failed(SharedString),
    Ready(Logs),
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Sources,
    /// 用户激活那一行时的快照，不随后续查询结果变化。
    Detail(Line),
}

const TIME_COL: f32 = 166.0;
const LEVEL_COL: f32 = 78.0;
const UNIT_COL: f32 = 164.0;
const ROW_HEIGHT_WIDE: f32 = 48.0;
const ROW_HEIGHT_NARROW: f32 = 64.0;
const RESULTS_HEIGHT: f32 = 360.0;

#[derive(Clone, Copy)]
pub(crate) struct SyslogState {
    owner: Owner,
    sources: Signal<Vec<Source>>,
    selected: Signal<usize>,
    level: Signal<&'static str>,
    lines: Signal<usize>,
    keyword: Signal<String>,
    range: Signal<Range>,
    unit: Signal<String>,
    cursor: Signal<Option<String>>,
    results: Signal<Results>,
    dialog: Signal<Option<Dialog>>,
    generation: Signal<u64>,
    detail_origin: Signal<Option<ElementRef>>,
    results_ref: ElementRef,
}

impl SyslogState {
    pub(crate) fn new() -> Self {
        Self {
            owner: Owner::current(),
            sources: signal(Vec::new()),
            selected: signal(0),
            level: signal("all"),
            lines: signal(200),
            keyword: signal(String::new()),
            range: signal(Range::All),
            unit: signal(String::new()),
            cursor: signal(None),
            results: signal(Results::NoSources),
            dialog: signal(None),
            generation: signal(0),
            detail_origin: signal(None),
            results_ref: element_ref(),
        }
    }

    fn close_detail(self) {
        let origin = self.detail_origin.get_untracked();
        self.dialog.set(None);
        match origin {
            Some(origin) if origin.node().is_some() => origin.focus(),
            _ => self.results_ref.focus(),
        }
    }

    fn set_sources(self, data: Sources) {
        let mut choices = Vec::with_capacity(data.files.len() + 1);
        if data.journald.available {
            choices.push(Source::Journal);
        }
        choices.extend(data.files.into_iter().map(|file| Source::File(file.name)));
        // 刷新后顺序可能改变；优先保留已选来源，不存在才退回第一项。
        let selected = self.sources.with_untracked(|old| {
            old.get(self.selected.get_untracked())
                .and_then(|current| choices.iter().position(|s| s == current))
                .unwrap_or(0)
        });
        self.sources.set(choices);
        self.selected.set(selected);
    }

    fn loading(self) -> bool {
        self.results
            .with(|result| matches!(result, Results::Loading))
    }

    pub(crate) fn load(self, refresh: bool) {
        if self
            .results
            .with_untracked(|result| matches!(result, Results::Loading))
        {
            return;
        }
        self.cursor.set(None);
        self.generation.update(|g| *g = g.wrapping_add(1));
        self.dialog.set(None);
        self.results.set(Results::Loading);
        // 选择来源或重试会卸载触发按钮，查询必须跟随页面而非按钮的生命周期。
        crate::spawn_root(self.owner, async move {
            let result = self
                .fetch(refresh, None)
                .await
                .unwrap_or_else(|e| Results::Failed(e.into()));
            if let Results::Ready(data) = &result {
                self.cursor.set(data.next_cursor.clone());
            }
            self.results.set(result);
        });
    }

    pub(crate) fn load_older(self, cursor: String) {
        if self
            .results
            .with_untracked(|result| matches!(result, Results::Loading))
            || self.cursor.get_untracked().as_deref() != Some(cursor.as_str())
        {
            return;
        }
        let previous = self.results.with_untracked(|result| match result {
            Results::Ready(data) => Some(data.clone()),
            _ => None,
        });
        let Some(previous) = previous else { return };
        self.results.set(Results::Loading);
        crate::spawn_root(self.owner, async move {
            let result = match self.fetch(false, Some(cursor)).await {
                Ok(Results::Ready(mut older)) => {
                    older.lines.extend(previous.lines);
                    older.total = older.total.saturating_add(previous.total);
                    self.cursor.set(older.next_cursor.clone());
                    Results::Ready(older)
                }
                Ok(other) => other,
                Err(e) => Results::Failed(e.into()),
            };
            self.results.set(result);
        });
    }

    async fn fetch(self, refresh: bool, cursor: Option<String>) -> Result<Results, String> {
        if refresh {
            self.set_sources(api_get_authed("/api/v1/syslogs/sources").await?);
        }
        let url = self.sources.with_untracked(|sources| {
            let current = sources.get(self.selected.get_untracked())?;
            Some(self.keyword.with_untracked(|keyword| {
                current.url(
                    self.level.get_untracked(),
                    keyword,
                    self.lines.get_untracked(),
                    self.range.get_untracked().since(),
                    &self.unit.get_untracked(),
                    cursor.as_deref(),
                )
            }))
        });
        match url {
            Some(url) => api_get_authed(&url).await.map(Results::Ready),
            None => Ok(Results::NoSources),
        }
    }
}

pub(crate) fn syslog_page(wide: Memo<bool>) -> View {
    let state = SyslogState::new();
    state.load(true);
    page_view(state, wide)
}

pub(crate) fn page_view(state: SyslogState, wide: Memo<bool>) -> View {
    let busy = move || state.loading();
    let has_source = move || {
        state
            .sources
            .with(|items| items.get(state.selected.get()).is_some())
    };
    let disabled = move || busy() || !has_source();
    let source_label = move || {
        state
            .sources
            .with(|items| items.get(state.selected.get()).map(Source::label))
            .unwrap_or_else(|| t!("common.unknown"))
    };
    let source_badge = with_text_tooltip(
        status_badge(
            move || {
                t!(
                    "syslog.source",
                    name = crate::hub_ui::clip(&source_label(), 22)
                )
            },
            move || {
                if has_source() {
                    Tone::Info
                } else {
                    Tone::Muted
                }
            },
        ),
        source_label,
    );
    let select_source = button_secondary_state(t!("syslog.select_source"), disabled, move || {
        state.dialog.set(Some(Dialog::Sources))
    });
    let search = text_field(t!("syslog.keyword"), state.keyword, move |mut value| {
        if let Some((end, _)) = value.char_indices().nth(128) {
            value.truncate(end);
        }
        state.keyword.set(value);
    })
    .on_submit(move |_: &str| {
        if !disabled() {
            state.load(false);
        }
    });
    let counts = chip_group().children([100, 200, 500].map(|n| {
        filter_chip(
            t!("syslog.lines", n = n),
            move || state.lines.get() == n,
            move || {
                if !state.loading() && state.lines.get_untracked() != n {
                    state.lines.set(n);
                    state.load(false);
                }
            },
        )
    }));
    let ranges = chip_group().max_w_full().children(
        [
            (Range::All, t!("syslog.range_all")),
            (Range::Last15m, t!("syslog.range_15m")),
            (Range::Last1h, t!("syslog.range_1h")),
            (Range::Last24h, t!("syslog.range_24h")),
        ]
        .into_iter()
        .map(|(range, label)| {
            filter_chip(
                label,
                move || state.range.get() == range,
                move || {
                    if !state.loading() && state.range.get_untracked() != range {
                        state.range.set(range);
                        state.load(false);
                    }
                },
            )
        }),
    );
    let unit = text_field(t!("syslog.unit"), state.unit, move |mut value| {
        value.retain(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | ':' | '-' | '_'));
        value.truncate(128);
        state.unit.set(value);
    })
    .on_submit(move |_: &str| {
        if !disabled() {
            state.load(false);
        }
    });
    let levels = chip_group().max_w_full().children(LEVELS.map(|level| {
        filter_chip(
            if level == "all" {
                t!("syslog.all")
            } else {
                level_label(level)
            },
            move || state.level.get() == level,
            move || {
                if !state.loading() && state.level.get_untracked() != level {
                    state.level.set(level);
                    state.load(false);
                }
            },
        )
    }));
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            action_group()
                .max_w_full()
                .child(source_badge)
                .child(select_source)
                .child(view().w(px(206.0)).max_w_full().child(search))
                .child(counts),
            action_group()
                .child(button_primary_state(
                    busy_label(t!("syslog.query"), t!("syslog.loading"), busy),
                    disabled,
                    move || state.load(false),
                ))
                .child(labeled_icon_button(
                    Icon::Refresh,
                    t!("common.refresh"),
                    || false,
                    busy,
                    move || state.load(true),
                )),
        ))
        .child(toolbar(
            action_group()
                .child(ranges)
                .child(view().w(px(190.0)).max_w_full().child(unit)),
            dynamic(move || {
                state.results.with(|result| match result {
                    Results::Ready(data) if data.bounded => {
                        Some(status_badge(t!("syslog.range_bounded"), || Tone::Info))
                    }
                    _ => None,
                })
            }),
        ))
        .child(toolbar(
            levels,
            dynamic(move || {
                state.results.with(|result| match result {
                    Results::Ready(data) => {
                        let errors = data
                            .lines
                            .iter()
                            .filter(|line| {
                                matches!(line.level.as_str(), "emerg" | "alert" | "crit" | "err")
                            })
                            .count();
                        let warnings = data
                            .lines
                            .iter()
                            .filter(|line| line.level == "warning")
                            .count();
                        Some(
                            action_group()
                                .gap(px(8.0))
                                .child(status_badge(t!("syslog.total", n = data.total), || {
                                    Tone::Info
                                }))
                                .child(status_badge(
                                    t!("core2_syslog_errors", count = errors),
                                    move || {
                                        if errors > 0 {
                                            Tone::Danger
                                        } else {
                                            Tone::Muted
                                        }
                                    },
                                ))
                                .child(status_badge(
                                    t!("core2_syslog_warnings", count = warnings),
                                    move || {
                                        if warnings > 0 {
                                            Tone::Warning
                                        } else {
                                            Tone::Muted
                                        }
                                    },
                                )),
                        )
                    }
                    _ => None,
                })
            }),
        ))
        .child(dynamic(move || {
            state
                .results
                .with(|result| results_view(state, result, wide.get()))
        }));
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body))
        .child(dynamic(move || match state.dialog.get()? {
            Dialog::Sources => Some(source_dialog(state).into_element()),
            Dialog::Detail(line) => Some(detail_dialog(state, &line).into_element()),
        }))
}

fn source_dialog(state: SyslogState) -> impl IntoElement {
    let body = view().child(state.sources.with(|sources| {
        chip_group()
            .w_full()
            .children(sources.iter().enumerate().map(|(i, source)| {
                let label = source.label();
                with_text_tooltip(
                    filter_chip(
                        crate::hub_ui::clip(&label, 22),
                        move || state.selected.get() == i,
                        move || {
                            state.dialog.set(None);
                            if state.selected.get_untracked() != i {
                                state.selected.set(i);
                                state.load(false);
                            }
                        },
                    ),
                    label,
                )
            }))
    }));
    let footer = action_group().child(button_secondary_state(
        t!("common.close"),
        || false,
        move || state.dialog.set(None),
    ));
    modal_frame(
        ModalFrame::new(
            t!("syslog.select_source"),
            640.0,
            Rc::new(move || state.dialog.set(None)),
            body,
        )
        .badge(t!("dlgcore_config"), Tone::Info)
        .subtitle(t!("core3_syslog_source_desc"))
        .footer(footer),
    )
}

fn detail_dialog(state: SyslogState, line: &Line) -> impl IntoElement {
    let unit = if line.unit.is_empty() {
        t!("common.unknown")
    } else {
        line.unit.clone()
    };
    let mut unit_row = action_group()
        .w_full()
        .child(with_text_tooltip(kv_row(t!("syslog.unit"), unit.clone()), unit).flex_1());
    if !line.unit.is_empty() {
        let unit = SharedString::from(line.unit.clone());
        unit_row = unit_row.child(copy_button(t!("syslog.unit"), move || unit.clone()));
    }
    let message = SharedString::from(line.message.clone());
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(action_group().child(badge(&line.level)))
        .child(kv_row(t!("syslog.time"), line.time.label()))
        .child(unit_row)
        .child(toolbar(
            text(t!("syslog.message"))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
            copy_button(t!("syslog.message"), move || message.clone()),
        ))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().muted)
                .p(px(10.0))
                .child(
                    text(line.message.clone())
                        .w_full()
                        .min_w(px(0.0))
                        .font_family(mono_font)
                        .text_size(px(BODY_SIZE))
                        .line_height(px(19.0))
                        .text_color(|| theme().foreground),
                ),
        );
    let close = move || state.close_detail();
    let footer = action_group().child(button_secondary_state(t!("common.close"), || false, close));
    modal_frame(
        ModalFrame::new(t!("syslog.detail"), 760.0, Rc::new(close), body)
            .subtitle(t!("core3_syslog_detail_desc"))
            .footer(footer),
    )
}

fn level_label(level: &str) -> String {
    match level {
        "emerg" => t!("core4_syslog_level_emerg").to_string(),
        "alert" => t!("core4_syslog_level_alert").to_string(),
        "crit" => t!("core4_syslog_level_crit").to_string(),
        "err" => t!("core4_syslog_level_err").to_string(),
        "warning" => t!("core4_syslog_level_warning").to_string(),
        "notice" => t!("core4_syslog_level_notice").to_string(),
        "info" => t!("core4_syslog_level_info").to_string(),
        "debug" => t!("core4_syslog_level_debug"),
        "" | "unknown" => t!("servers_ui.status_unknown"),
        other => other.to_string(),
    }
}

fn badge(level: &str) -> View {
    let label = SharedString::from(level_label(level));
    let tone = match level {
        "emerg" | "alert" | "crit" | "err" => Tone::Danger,
        "warning" => Tone::Warning,
        "notice" | "info" | "debug" => Tone::Info,
        _ => Tone::Muted,
    };
    status_badge(label, move || tone)
}

fn reactive_badge(level: impl Fn() -> String + Copy + 'static) -> View {
    status_badge(
        move || level_label(&level()),
        move || match level().as_str() {
            "emerg" | "alert" | "crit" | "err" => Tone::Danger,
            "warning" => Tone::Warning,
            "notice" | "info" | "debug" => Tone::Info,
            _ => Tone::Muted,
        },
    )
}

fn column(width: f32) -> View {
    view().w(px(width)).flex_none().min_w(px(0.0))
}

fn flexible() -> View {
    view().flex_1().min_w(px(0.0))
}

fn results_view(state: SyslogState, result: &Results, wide: bool) -> View {
    let logs = match result {
        Results::Loading => return table_panel().child(loading_state(t!("syslog.loading"))),
        Results::Failed(err) => {
            return view()
                .w_full()
                .flex_col()
                .gap(px(SECTION_GAP))
                .child(error_state(err.clone()))
                .child(action_group().child(button_secondary_state(
                    t!("common.retry"),
                    move || state.loading(),
                    move || state.load(true),
                )));
        }
        Results::NoSources => {
            return table_panel().child(empty_state(
                t!("syslog.no_sources"),
                Some(t!("syslog.no_sources_desc")),
                Some(
                    button_secondary_state(
                        t!("common.refresh"),
                        move || state.loading(),
                        move || state.load(true),
                    )
                    .into_element(),
                ),
            ));
        }
        Results::Ready(data) if data.lines.is_empty() => {
            return table_panel().child(empty_state(
                t!("syslog.empty"),
                Some(t!("syslog.empty_desc")),
                Some(
                    button_secondary_state(
                        t!("core3_syslog_reset_filters"),
                        move || state.loading(),
                        move || {
                            state.level.set("all");
                            state.keyword.set(String::new());
                            state.load(false);
                        },
                    )
                    .into_element(),
                ),
            ));
        }
        Results::Ready(data) => data,
    };
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .label(t!("syslog.results_label"))
        .element_ref(&state.results_ref);
    if let Some(next) = logs.next_cursor.clone().filter(|_| logs.has_more) {
        body = body.child(button_secondary_state(
            t!("syslog.load_older"),
            || false,
            move || state.load_older(next.clone()),
        ));
    } else if logs.truncated {
        body = body.child(inline_alert(
            t!("syslog.truncated", n = logs.lines.len()),
            || Tone::Warning,
        ));
    }
    let mut table = table_panel();
    if wide {
        // 列头在虚拟列表之外，与行共用同一组列宽定义，保证滚动时对齐。
        table = table.child(
            table_head()
                .child(column(TIME_COL).child(th(t!("syslog.time"))))
                .child(column(LEVEL_COL).child(th(t!("syslog.level"))))
                .child(column(UNIT_COL).child(th(t!("syslog.unit"))))
                .child(flexible().child(th(t!("syslog.message")))),
        );
    }
    let row_height = if wide {
        ROW_HEIGHT_WIDE
    } else {
        ROW_HEIGHT_NARROW
    };
    let rows = nsh_core::element::list(
        move || {
            state.results.with(|result| match result {
                Results::Ready(data) => data.lines.len(),
                _ => 0,
            })
        },
        move |at| {
            let row_ref = element_ref();
            let line = move || {
                state.results.with(|result| match result {
                    Results::Ready(data) => data.lines.get(at.index()).cloned(),
                    _ => None,
                })
            };
            let time = move || {
                line()
                    .map(|line| line.time.label())
                    .unwrap_or_else(|| t!("common.unknown"))
            };
            let level = move || line().map(|line| line.level).unwrap_or_default();
            let unit = move || {
                line()
                    .map(|line| {
                        if line.unit.is_empty() {
                            t!("common.unknown")
                        } else {
                            line.unit.clone()
                        }
                    })
                    .unwrap_or_default()
            };
            let message = move || line().map(|line| line.message).unwrap_or_default();
            let time_cell = td_mono(move || SharedString::from(time()));
            let unit_cell =
                with_text_tooltip(td_mono(move || SharedString::from(unit())), move || {
                    SharedString::from(unit())
                });
            let message_cell =
                with_text_tooltip(td_mono(move || SharedString::from(message())), move || {
                    SharedString::from(message())
                });
            let badge_cell = reactive_badge(level);
            let row = table_row();
            let row = if wide {
                row.child(column(TIME_COL).child(time_cell))
                    .child(column(LEVEL_COL).child(badge_cell))
                    .child(column(UNIT_COL).child(unit_cell))
                    .child(flexible().child(message_cell))
            } else {
                row.child(
                    flexible()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            action_group()
                                .child(badge_cell)
                                .child(time_cell)
                                .child(unit_cell),
                        )
                        .child(message_cell),
                )
            };
            button()
                .w_full()
                .min_w(px(0.0))
                .h(px(row_height))
                .element_ref(&row_ref)
                .hover(|s| s.bg(move || theme().accent))
                .accessibility_label(move || {
                    Some(SharedString::from(t!(
                        "core5_syslog_open_detail",
                        time = time(),
                        message = crate::hub_ui::clip(&message(), 80)
                    )))
                })
                .on_press(move || {
                    let Some(line) = line() else { return };
                    state.detail_origin.set(Some(row_ref));
                    state.dialog.set(Some(Dialog::Detail(line)));
                })
                .child(row)
        },
    )
    .estimated_item_size(px(row_height))
    // 世代 + 行索引：区分重复文本与新一轮查询，避免重绑到同索引的新日志。
    .key_at(move |i| (state.generation.get(), i))
    .h(px(RESULTS_HEIGHT))
    .flex_none();
    body.child(table.child(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Core, MountItem,
        element::{JsEvent, Root},
        platform::Os,
    };

    /// Mounts everything pending, delivering the layout callbacks a real
    /// window would, so the virtual list reaches its first visible rows.
    fn settle(core: &mut Core<ApproxTextEngine>) -> Vec<MountItem> {
        let mut items = Vec::new();
        let mut events = Vec::new();
        loop {
            while let Some(batch) = core.commit() {
                items.extend(batch.items);
            }
            core.take_events(&mut events);
            if events.is_empty() {
                break;
            }
            for event in events.drain(..) {
                match event {
                    JsEvent::Event(id, kind, payload) => {
                        core.component_event(id, kind, &payload);
                    }
                    JsEvent::LayoutListener {
                        host,
                        id,
                        listener,
                        frame,
                    } => core.component_layout(host, id, &listener, frame),
                    _ => {}
                }
            }
        }
        items
    }

    fn sources(available: bool, names: &[&str]) -> Sources {
        Sources {
            journald: Journal { available },
            files: names
                .iter()
                .map(|name| LogFile {
                    name: (*name).into(),
                })
                .collect(),
        }
    }

    #[test]
    fn source_selection_prefers_journald_and_survives_file_rotation() {
        crate::with_page_owner(|| {
            let state = SyslogState::new();
            let current = || {
                state
                    .sources
                    .with_untracked(|choices| choices.get(state.selected.get_untracked()).cloned())
            };
            state.set_sources(sources(true, &["app.log"]));
            assert!(current() == Some(Source::Journal));
            state.set_sources(sources(false, &["app.log", "old"]));
            assert!(current() == Some(Source::File("app.log".into())));
            state.set_sources(sources(true, &["new", "app.log"]));
            assert!(current() == Some(Source::File("app.log".into())));
            state.set_sources(sources(false, &[]));
            assert!(current().is_none());
        });
    }

    #[test]
    fn query_encodes_file_and_keyword_separately() {
        assert_eq!(
            Source::File("a&b+ #.log".into()).url("err", "中&lines=1", 500, None, "", None),
            "/api/v1/syslogs/query?source=file&name=a%26b%2B%20%23.log&level=err&keyword=%E4%B8%AD%26lines%3D1&lines=500"
        );
        assert_eq!(
            Source::Journal.url("all", "", 200, None, "", None),
            "/api/v1/syslogs/query?source=journald&level=all&keyword=&lines=200"
        );
    }

    #[component]
    fn SyslogSurface() -> impl IntoElement {
        let state = SyslogState::new();
        state.set_sources(sources(true, &["app.log"]));
        state.results.set(Results::Ready(serde_json::from_str(r#"{
            "total": 3, "truncated": true, "lines": [
                {"time": 1700000000, "level":"err", "unit":"app.service", "message":"sample failure"},
                {"time":"Dec 29 07:55:01", "level":"warning", "unit":"", "message":"retrying"}
            ]}"#).unwrap()));
        page_view(state, computed(|| window().width.0 >= 840.0))
    }

    #[test]
    fn wide_and_narrow_rows_show_both_time_formats_and_open_details() {
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<SyslogSurface>(|| ()));
            let items = core.commit().unwrap().items;
            let find = |needle: &str| {
                items.iter().find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.ends_with(needle) => Some(*id),
                    _ => None,
                })
            };
            for label in [
                "2023-11-15 06:13:20",
                "Dec 29 07:55:01",
                "core4_syslog_level_err",
                "core4_syslog_level_warning",
                "app.service",
                "syslog.source",
                "retrying",
                "syslog.truncated",
            ] {
                assert!(find(label).is_some(), "missing {label} at {width}");
            }
            let mut node = find("sample failure").unwrap();
            while !core.listens(node, EventKind::Press) {
                node = items
                    .iter()
                    .find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })
                    .unwrap();
            }
            core.component_event(node, EventKind::Press, &EventPayload::None);
            let detail = core.commit().unwrap().items;
            assert!(detail.iter().any(|item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with("sample failure"))));
        }
    }

    #[component]
    fn LongSyslogSurface() -> impl IntoElement {
        let state = SyslogState::new();
        state.set_sources(sources(true, &[]));
        let lines: Vec<serde_json::Value> = (0..500)
            .map(|i| {
                serde_json::json!({
                    "time": 1700000000 + i,
                    "level": "info",
                    "unit": "app.service",
                    "message": format!("line-{i}")
                })
            })
            .collect();
        state.results.set(Results::Ready(
            serde_json::from_value(serde_json::json!({
                "total": 500, "truncated": false, "lines": lines
            }))
            .unwrap(),
        ));
        page_view(state, computed(|| true))
    }

    #[test]
    fn long_results_mount_only_visible_rows() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<LongSyslogSurface>(|| ()));
        let mut mounted = std::collections::HashSet::new();
        while let Some(batch) = core.commit() {
            for item in &batch.items {
                if let MountItem::Text { text, .. } = item
                    && text.text.starts_with("line-")
                {
                    mounted.insert(text.text.to_string());
                }
            }
        }
        assert!(!mounted.is_empty(), "no rows mounted");
        assert!(
            mounted.len() < 100,
            "expected virtualized rows, got {}",
            mounted.len()
        );
    }

    thread_local! {
        static DRIVE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    fn press_node(
        core: &Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> nsh_core::NodeId {
        // Virtual rows may carry their message only in the accessibility label.
        if let Some(id) = items.iter().rev().find_map(|item| match item {
            MountItem::ViewProps { id, props }
                if core.listens(*id, EventKind::Press)
                    && props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|value| value.contains(label)) =>
            {
                Some(*id)
            }
            _ => None,
        }) {
            return id;
        }
        let mut node = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.contains(label) => Some(*id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"));
        while !core.listens(node, EventKind::Press) {
            node = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })
                .unwrap();
        }
        node
    }

    /// 在页面自己的响应式 owner 中执行状态变更，避免跨 Core/owner 读写信号。
    fn drive(
        core: &mut Core<ApproxTextEngine>,
        driver: nsh_core::NodeId,
        action: impl FnOnce() + 'static,
    ) {
        DRIVE.with(|slot| *slot.borrow_mut() = Some(Box::new(action)));
        assert!(core.component_event(driver, EventKind::Press, &EventPayload::None));
    }

    fn has_in(items: &[MountItem], needle: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(needle)))
    }

    thread_local! {
        static ROTATING: std::cell::RefCell<Option<SyslogState>> =
            const { std::cell::RefCell::new(None) };
        /// 最近一次从详情对话框读出的消息，用于核对快照未被新结果改写。
        static SNAPSHOT: std::cell::RefCell<Option<Option<String>>> =
            const { std::cell::RefCell::new(None) };
    }

    #[component]
    fn RotatingSurface() -> impl IntoElement {
        let state = SyslogState::new();
        ROTATING.with(|slot| *slot.borrow_mut() = Some(state));
        state.set_sources(sources(true, &[]));
        state.results.set(Results::Ready(serde_json::from_str(r#"{
            "total": 2, "truncated": false, "lines": [
                {"time": 1700000000, "level":"err", "unit":"app.service", "message":"original error"},
                {"time": 1700000001, "level":"info", "unit":"app.service", "message":"other"}
            ]}"#).unwrap()));
        view()
            .child(page_view(state, computed(|| true)))
            .child(text("rotate").on_press(move || {
                state.results.set(Results::Ready(
                    serde_json::from_str(r#"{
                        "total": 2, "truncated": false, "lines": [
                            {"time": 1700000002, "level":"crit", "unit":"other.service", "message":"replaced error"},
                            {"time": 1700000003, "level":"info", "unit":"app.service", "message":"other"}
                        ]}"#).unwrap(),
                ));
            }))
            .child(text("close").on_press(move || state.close_detail()))
            .child(text("snapshot").on_press(move || {
                SNAPSHOT.with(|slot| {
                    *slot.borrow_mut() = Some(state.dialog.with_untracked(|dialog| match dialog {
                        Some(Dialog::Detail(line)) => Some(line.message.clone()),
                        _ => None,
                    }));
                });
            }))
    }

    #[test]
    fn detail_keeps_the_activated_snapshot_when_results_rotate() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.set_content_culling(false);
        core.mount_root(&Root::new::<RotatingSurface>(|| ()));
        let items = settle(&mut core);
        let node = press_node(&core, &items, "original error");
        core.component_event(node, EventKind::Press, &EventPayload::None);
        let detail = core.commit().unwrap().items;
        assert!(has_in(&detail, "syslog.detail"));
        assert!(has_in(&detail, "original error"));

        // 详情保持的是激活那一刻的行快照；结果轮换后对话框不重绘，
        // 因此从对话框状态读回，而不是期待增量批次里再次出现旧文本。
        let snapshot = |core: &mut Core<ApproxTextEngine>| -> Option<String> {
            let node = press_node(core, &items, "snapshot");
            core.component_event(node, EventKind::Press, &EventPayload::None);
            core.commit();
            SNAPSHOT.with(|slot| slot.borrow_mut().take()).flatten()
        };

        let rotate = press_node(&core, &items, "rotate");
        core.component_event(rotate, EventKind::Press, &EventPayload::None);
        core.commit();
        assert_eq!(
            snapshot(&mut core).as_deref(),
            Some("original error"),
            "detail lost the activated snapshot"
        );

        // 关闭详情时把焦点交还打开它的行或结果区域，并清空对话框。
        let close = press_node(&core, &items, "close");
        core.component_event(close, EventKind::Press, &EventPayload::None);
        let closed = core.commit().unwrap().items;
        assert!(closed.iter().any(|item| matches!(
            item,
            MountItem::Command {
                command: nsh_core::Command::Focus,
                ..
            }
        )));
        assert_eq!(snapshot(&mut core), None, "detail closed unexpectedly");
    }

    thread_local! {
        static STATE: std::cell::RefCell<Option<SyslogState>> =
            const { std::cell::RefCell::new(None) };
    }

    #[component]
    fn StatusSurface() -> impl IntoElement {
        let state = SyslogState::new();
        state.set_sources(sources(true, &[]));
        state.results.set(Results::NoSources);
        STATE.with(|slot| *slot.borrow_mut() = Some(state));
        view()
            .child(page_view(state, computed(|| true)))
            .child(text("drive").on_press(move || {
                if let Some(action) = DRIVE.with(|slot| slot.borrow_mut().take()) {
                    action();
                }
            }))
    }

    #[test]
    fn loading_empty_failed_and_no_sources_states_are_distinct() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.set_content_culling(false);
        core.mount_root(&Root::new::<StatusSurface>(|| ()));
        let initial = settle(&mut core);
        let driver = press_node(&core, &initial, "drive");
        let texts = |items: &[MountItem]| {
            items
                .iter()
                .filter_map(|item| match item {
                    MountItem::Text { text, .. } => Some(text.text.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let has = |list: &[String], needle: &str| list.iter().any(|text| text.ends_with(needle));
        let initial = texts(&initial);
        assert!(has(&initial, "syslog.no_sources"));

        drive(&mut core, driver, || {
            STATE.with(|slot| {
                slot.borrow().unwrap().results.set(Results::Loading);
            })
        });
        let loading = texts(&settle(&mut core));
        assert!(has(&loading, "syslog.loading"));

        drive(&mut core, driver, || {
            STATE.with(|slot| {
                slot.borrow()
                    .unwrap()
                    .results
                    .set(Results::Failed("boom".into()));
            })
        });
        let failed = texts(&settle(&mut core));
        assert!(has(&failed, "boom"));
        assert!(!has(&failed, "syslog.loading"));

        drive(&mut core, driver, || {
            STATE.with(|slot| {
                slot.borrow().unwrap().results.set(Results::NoSources);
            })
        });
        let none = texts(&settle(&mut core));
        assert!(has(&none, "syslog.no_sources"));

        drive(&mut core, driver, || {
            STATE.with(|slot| {
                slot.borrow().unwrap().results.set(Results::Ready(Logs {
                    lines: Vec::new(),
                    total: 0,
                    truncated: false,
                    bounded: false,
                    next_cursor: None,
                    has_more: false,
                }));
            })
        });
        let empty = texts(&settle(&mut core));
        assert!(has(&empty, "syslog.empty"));
    }
}
