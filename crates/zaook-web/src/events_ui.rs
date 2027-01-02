//! One personal inbox per authenticated shell. Only fetch a count in the background.
use std::time::Duration;

use nsh_base::{button, tab, table, table_body, table_cell, table_row, tabs, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    hub_ui::{muted_text, stamp},
    icons::{Icon, ui_icon},
    pages::feedback::{busy_label, copy_button, labeled_icon_button, with_text_tooltip},
    ui::{Tone, button_secondary_state, inline_alert, status_badge, tone_fg},
    ui_layout::{
        action_group, empty_state, error_state, loading_state, page_shell, table_panel, toolbar,
    },
};

const API: &str = "/api/v1/events";

#[derive(Deserialize)]
struct Count {
    unread_count: u64,
}

#[derive(Deserialize)]
struct Batch {
    items: Vec<Event>,
    unread_count: u64,
    has_more: bool,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Event {
    id: i64,
    title: String,
    kind: String,
    detail: String,
    level: String,
    approval_id: Option<i64>,
    connection_id: Option<i64>,
    bot_id: Option<i64>,
    run_id: Option<i64>,
    trigger_id: Option<i64>,
    #[serde(rename = "read_at", deserialize_with = "is_read")]
    read: bool,
    created_at: i64,
}

fn is_read<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    Ok(Option::<i64>::deserialize(value)?.is_some())
}

impl Event {
    fn presentation(&self) -> (&'static str, Option<(&'static str, &'static str)>) {
        if self.approval_id.is_some() || self.kind.starts_with("approval.") {
            (
                "core6_events_kind_approval",
                Some(("approvals", "nav.approvals")),
            )
        } else if self.connection_id.is_some() || self.kind.starts_with("connection.") {
            ("nav.connections", Some(("connections", "nav.connections")))
        } else if self.kind == "daily.report" {
            (
                "servers_ui.tab_report",
                Some(("resources", "nav.resources")),
            )
        } else if self.kind.starts_with("backup.") {
            ("core6_kind_backup", Some(("backups", "nav.backups")))
        } else if self.bot_id.is_some() || self.run_id.is_some() || self.trigger_id.is_some() {
            ("nav.bots", Some(("bots", "nav.bots")))
        } else {
            ("nav.section_system", None)
        }
    }
}

/// 过滤页签：与页面其余原生 `tabs()` 一致，选中态用主题主色。
fn filter_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    tab()
        .selected(selected)
        .on_press(move |_: &()| on_press())
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if selected() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

#[derive(Clone, Copy)]
pub(crate) struct Inbox {
    owner: Owner,
    count: Signal<u64>,
    revision: Signal<u64>,
    polling: Signal<bool>,
    pending: Signal<bool>,
    items: Signal<Vec<Event>>,
    only_unread: Signal<bool>,
    has_more: Signal<bool>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
}

impl Inbox {
    pub(crate) fn new() -> Self {
        let state = Self {
            owner: Owner::current(),
            count: signal(0),
            revision: signal(0),
            polling: signal(false),
            pending: signal(false),
            items: signal(Vec::new()),
            only_unread: signal(false),
            has_more: signal(false),
            error: signal(None),
            notice: signal(None),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        if crate::hub_ui::permitted("bots.read") {
            state.poll();
            set_interval(Duration::from_secs(30), move || state.poll());
        }
        state
    }

    fn poll(self) {
        if self.polling.get_untracked() || self.pending.get_untracked() {
            return;
        }
        self.polling.set(true);
        let revision = self.revision.get_untracked();
        crate::spawn_root(self.owner, async move {
            let result = crate::api_get_authed::<Count>(&format!("{API}/unread-count")).await;
            self.polling.set(false);
            if self.revision.get_untracked() == revision
                && let Ok(count) = result
            {
                self.count.set(count.unread_count);
            }
        });
    }

    fn begin(self) {
        self.pending.set(true);
        self.revision.update(|value| *value += 1);
        self.error.set(None);
        self.notice.set(None);
    }

    fn load(self, unread: bool, more: bool) {
        if self.pending.get_untracked() {
            return;
        }
        self.begin();
        let mut url = format!("{API}?limit=25&unread={unread}");
        if more
            && let Some(id) = self
                .items
                .with_untracked(|items| items.last().map(|e| e.id))
        {
            url.push_str(&format!("&before={id}"));
        }
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<Batch>(&url).await {
                Ok(batch) => {
                    self.count.set(batch.unread_count);
                    self.has_more.set(batch.has_more);
                    self.only_unread.set(unread);
                    if more {
                        self.notice.set(Some(
                            nsh_core::t!("core5_events_loaded_more", count = batch.items.len())
                                .into(),
                        ));
                        self.items.update(|items| items.extend(batch.items));
                    } else {
                        self.items.set(batch.items);
                    }
                }
                Err(err) => self.error.set(Some(err.into())),
            }
            self.pending.set(false);
        });
    }

    fn mark(self, id: Option<i64>) {
        if self.pending.get_untracked() {
            return;
        }
        let path = match id {
            Some(id) => format!("{API}/{id}/read"),
            None => {
                let Some(last) = self
                    .items
                    .with_untracked(|items| items.first().map(|item| item.id))
                else {
                    return;
                };
                format!("{API}/read-all?through={last}")
            }
        };
        self.begin();
        crate::spawn_root(self.owner, async move {
            let response = crate::api_post_authed::<Count>(&path, &json!({})).await;
            self.pending.set(false);
            match response {
                Ok(count) => {
                    self.count.set(count.unread_count);
                    let only_unread = self.only_unread.get_untracked();
                    if let Some(id) = id {
                        self.items.update(|items| {
                            if only_unread {
                                items.retain(|event| event.id != id);
                            } else if let Some(row) = items.iter_mut().find(|event| event.id == id)
                            {
                                row.read = true;
                            }
                        });
                    }
                    if id.is_none() || self.items.with_untracked(Vec::is_empty) {
                        self.load(only_unread, false);
                    }
                    self.notice.set(Some(
                        if id.is_some() {
                            nsh_core::t!("core5_event_read")
                        } else {
                            nsh_core::t!("core5_events_read")
                        }
                        .into(),
                    ));
                }
                Err(err) => self.error.set(Some(err.into())),
            }
        });
    }

    pub(crate) fn button(self) -> impl IntoElement {
        when(
            || crate::hub_ui::permitted("bots.read"),
            move || {
                button()
                    .h(px(30.0))
                    .px(px(7.0))
                    .rounded(px(8.0))
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().background)
                    .hover(|s| s.bg(move || theme().accent))
                    .accessibility_label(nsh_core::t!("nav.events"))
                    .tooltip(crate::ui_layout::text_tooltip(nsh_core::t!("nav.events")))
                    .on_press(move || crate::navigate("events"))
                    .child(ui_icon(Icon::Bell, 16.0).text_color(move || theme().foreground))
                    .child(when(
                        move || self.count.get() != 0,
                        move || {
                            view()
                                .px(px(4.0))
                                .rounded(px(7.0))
                                .bg(move || tone_fg(Tone::Warning).opacity(0.14))
                                .child(
                                    text(move || match self.count.get() {
                                        100.. => "99+".to_string(),
                                        n => n.to_string(),
                                    })
                                    .text_color(move || tone_fg(Tone::Warning))
                                    .text_size(px(11.0)),
                                )
                        },
                    ))
            },
        )
    }

    fn row(self, item: &Event) -> impl IntoElement {
        let unread = !item.read;
        let (level, tone) = match item.level.as_str() {
            "error" => ("servers_ui.status_error", Tone::Danger),
            "warning" => ("core6_status_attention", Tone::Warning),
            "info" => ("syslog.message", Tone::Info),
            _ => ("servers_ui.status_unknown", Tone::Muted),
        };
        let (kind, destination) = item.presentation();
        let id = item.id;
        let mut heading = action_group()
            .max_w_full()
            .child(status_badge(t!(kind), || Tone::Info))
            .child(status_badge(t!(level), move || tone));
        if unread {
            heading = heading.child(status_badge(t!("core6_events_unread"), || Tone::Warning));
        }
        let mut actions = action_group()
            .child(copy_button(nsh_core::t!("core5_event_id"), move || {
                id.to_string().into()
            }));
        if unread {
            actions = actions.child(labeled_icon_button(
                Icon::Check,
                t!("core6_events_mark_read"),
                || false,
                move || self.pending.get(),
                move || self.mark(Some(id)),
            ));
        }
        if let Some((page, label)) = destination {
            actions = actions.child(button_secondary_state(
                t!(label),
                || false,
                move || crate::navigate(page),
            ));
        }
        let mut body = view()
            .min_w(px(0.0))
            .flex_1()
            .flex_col()
            .gap(px(6.0))
            .child(toolbar(
                heading.child(muted_text(stamp(item.created_at))),
                actions,
            ))
            .child(with_text_tooltip(
                crate::ui_layout::td(item.title.clone()),
                item.title.clone(),
            ));
        if !item.detail.is_empty() {
            body = body.child(with_text_tooltip(
                crate::ui_layout::td_muted(item.detail.clone()),
                item.detail.clone(),
            ));
        }
        table_row()
            .items_start()
            .gap(px(10.0))
            .px(px(12.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(move || theme().border)
            .child(table_cell().flex_1().min_w(px(0.0)).child(body))
    }

    pub(crate) fn page(self) -> View {
        if !crate::hub_ui::permitted("bots.read") {
            return page_shell(error_state(t!("core6_events_denied")));
        }
        self.load(self.only_unread.get_untracked(), false);
        let busy = move || self.pending.get();
        let filter_tabs = tabs()
            .orientation(Some(nsh_core::geometry::Axis::Horizontal))
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(6.0))
            .child(filter_tab(
                t!("ops.filter_all"),
                move || !self.only_unread.get(),
                move || self.load(false, false),
            ))
            .child(filter_tab(
                t!("core6_events_unread_filter"),
                move || self.only_unread.get(),
                move || self.load(true, false),
            ));
        let actions = action_group()
            .child(button_secondary_state(
                t!("core6_events_read_all"),
                move || busy() || self.count.get() == 0 || self.items.with(Vec::is_empty),
                move || self.mark(None),
            ))
            .child(labeled_icon_button(
                Icon::Refresh,
                t!("core6_events_refresh"),
                || false,
                busy,
                move || self.load(self.only_unread.get_untracked(), false),
            ));
        page_shell(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(12.0))
                .child(toolbar(
                    action_group()
                        .max_w_full()
                        .child(filter_tabs)
                        .child(status_badge(
                            move || t!("core6_events_unread_count", count = self.count.get()),
                            move || {
                                if self.count.get() > 0 {
                                    Tone::Warning
                                } else {
                                    Tone::Muted
                                }
                            },
                        )),
                    actions,
                ))
                .child(when(
                    move || busy() && !self.items.with(Vec::is_empty),
                    || status_badge(nsh_core::t!("infra4_processing"), || Tone::Info),
                ))
                .child(dynamic(move || self.error.get().map(error_state)))
                .child(dynamic(move || {
                    self.notice
                        .get()
                        .map(|msg| inline_alert(msg, || Tone::Success))
                }))
                .child(dynamic(move || {
                    self.items.with(|items| {
                        if items.is_empty() {
                            if busy() {
                                return loading_state(t!("core6_events_loading"));
                            }
                            if self.error.with(Option::is_some) {
                                return view();
                            }
                            if self.only_unread.get() {
                                return empty_state(
                                    t!("core6_events_unread_empty"),
                                    Some(nsh_core::t!("core3_events_unread_empty_desc")),
                                    Some(
                                        button_secondary_state(
                                            nsh_core::t!("core3_events_view_all"),
                                            || false,
                                            move || self.load(false, false),
                                        )
                                        .into_element(),
                                    ),
                                );
                            }
                            return empty_state(
                                t!("core6_events_empty"),
                                Some(nsh_core::t!("core3_events_empty_desc")),
                                Some(
                                    button_secondary_state(
                                        nsh_core::t!("common.refresh"),
                                        move || self.pending.get(),
                                        move || self.load(false, false),
                                    )
                                    .into_element(),
                                ),
                            );
                        }
                        table_panel().child(
                            table()
                                .w_full()
                                .accessibility_label(t!("nav.events"))
                                .child(
                                    table_body().children(items.iter().map(|item| self.row(item))),
                                ),
                        )
                    })
                }))
                .child(when(
                    move || self.has_more.get(),
                    move || {
                        button_secondary_state(
                            busy_label(
                                t!("core6_events_older"),
                                nsh_core::t!("infra4_processing"),
                                busy,
                            ),
                            busy,
                            move || self.load(self.only_unread.get_untracked(), true),
                        )
                    },
                )),
        )
    }
}
