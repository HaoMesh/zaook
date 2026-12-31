//! One personal inbox per authenticated shell. Only fetch a count in the background.
use std::time::Duration;

use nsh_base::{button, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    hub_ui::{muted_text, stamp},
    icons::{Icon, ui_icon},
    pages::feedback::{busy_label, copy_button, labeled_icon_button, with_text_tooltip},
    ui::{Tone, button_secondary_state, filter_chip, inline_alert, status_badge},
    ui_layout::{
        action_group, chip_group, empty_state, error_state, loading_state, page_shell, table_panel,
        table_row, toolbar,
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
    fn destination(&self) -> Option<(&'static str, &'static str)> {
        if self.approval_id.is_some() || self.kind.starts_with("approval.") {
            Some(("approvals", "审批中心"))
        } else if self.connection_id.is_some() || self.kind.starts_with("connection.") {
            Some(("connections", "服务账号"))
        } else if self.kind == "daily.report" {
            Some(("resources", "资源中心"))
        } else if self.kind.starts_with("backup.") {
            Some(("backups", "备份中心"))
        } else if self.bot_id.is_some() || self.run_id.is_some() || self.trigger_id.is_some() {
            Some(("bots", "运维 Bot"))
        } else {
            None
        }
    }

    fn kind_badge(&self) -> (&'static str, Tone) {
        if self.approval_id.is_some() || self.kind.starts_with("approval.") {
            ("审批", Tone::Info)
        } else if self.connection_id.is_some() || self.kind.starts_with("connection.") {
            ("服务账号", Tone::Info)
        } else if self.kind == "daily.report" {
            ("运维日报", Tone::Info)
        } else if self.kind.starts_with("backup.") {
            ("备份", Tone::Info)
        } else if self.bot_id.is_some() || self.run_id.is_some() || self.trigger_id.is_some() {
            ("运维 Bot", Tone::Info)
        } else {
            ("系统", Tone::Muted)
        }
    }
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
                                .bg(move || theme().primary)
                                .child(
                                    text(move || match self.count.get() {
                                        100.. => "99+".to_string(),
                                        n => n.to_string(),
                                    })
                                    .text_color(move || theme().primary_foreground)
                                    .text_size(px(11.0)),
                                )
                        },
                    ))
            },
        )
    }

    fn row(self, item: &Event) -> View {
        let unread = !item.read;
        let (label, tone) = match item.level.as_str() {
            "error" => ("异常", Tone::Danger),
            "warning" => ("需关注", Tone::Warning),
            _ => ("消息", Tone::Info),
        };
        let (kind_label, kind_tone) = item.kind_badge();
        let id = item.id;
        let mut heading = action_group()
            .child(status_badge(kind_label, move || kind_tone))
            .child(status_badge(label, move || tone));
        if unread {
            heading = heading.child(status_badge("未读", || Tone::Warning));
        }
        let mut actions = action_group()
            .child(copy_button(nsh_core::t!("core5_event_id"), move || {
                id.to_string().into()
            }));
        if unread {
            actions = actions.child(labeled_icon_button(
                Icon::Check,
                "标为已读".into(),
                || false,
                move || self.pending.get(),
                move || self.mark(Some(id)),
            ));
        }
        if let Some((page, label)) = item.destination() {
            actions = actions.child(button_secondary_state(
                label,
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
        table_row().child(body)
    }

    pub(crate) fn page(self) -> View {
        if !crate::hub_ui::permitted("bots.read") {
            return page_shell(error_state("当前角色无权查看站内通知"));
        }
        self.load(self.only_unread.get_untracked(), false);
        let busy = move || self.pending.get();
        let tabs = chip_group()
            .child(filter_chip(
                "全部".into(),
                move || !self.only_unread.get(),
                move || self.load(false, false),
            ))
            .child(filter_chip(
                "未读".into(),
                move || self.only_unread.get(),
                move || self.load(true, false),
            ))
            .child(status_badge(
                move || format!("{} 条未读", self.count.get()),
                move || {
                    if self.count.get() > 0 {
                        Tone::Warning
                    } else {
                        Tone::Muted
                    }
                },
            ));
        let actions = action_group()
            .child(button_secondary_state(
                "全部标为已读",
                move || busy() || self.count.get() == 0 || self.items.with(Vec::is_empty),
                move || self.mark(None),
            ))
            .child(labeled_icon_button(
                Icon::Refresh,
                "刷新通知".into(),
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
                .child(toolbar(tabs, actions))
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
                                return loading_state("正在读取通知…");
                            }
                            if self.error.with(Option::is_some) {
                                return view();
                            }
                            if self.only_unread.get() {
                                return empty_state(
                                    "没有未读通知",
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
                                "暂无通知",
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
                        table_panel().children(items.iter().map(|item| self.row(item)))
                    })
                }))
                .child(when(
                    move || self.has_more.get(),
                    move || {
                        button_secondary_state(
                            busy_label(
                                "加载更早通知".into(),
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
