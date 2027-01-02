//! Personal channels; only the final approval button can send a notification.
use std::rc::Rc;

use nsh_base::{SelectItem, alert_dialog, table, table_body, table_cell, table_row, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use crate::{
    api_delete_ok_authed, api_get_authed, api_post_authed, api_post_ok_authed, api_put_authed,
    hub_ui::{
        clip, copyable_value, danger_confirmation, muted_text, paragraph, pre_text, stamp,
        working_label,
    },
    icons::Icon,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
        choice_field, field_group, icon_button, inline_alert, modal_frame, password_field,
        status_badge, text_field,
    },
    ui_layout::{
        PAGE_GAP, SECTION_GAP, action_group, empty_state, error_state, loading_state, page_shell,
        table_panel, td_muted, text_tooltip, toolbar,
    },
};

const API: &str = "/api/v1/connections/channels";
const PROVIDERS: [(&str, &str); 5] = [
    ("telegram", "platform6_channel_telegram"),
    ("feishu", "platform6_channel_feishu"),
    ("slack", "platform6_channel_slack"),
    ("github", "platform6_channel_github"),
    ("mcp", "platform6_channel_mcp"),
];

#[derive(Deserialize, PartialEq)]
struct Data {
    items: Vec<Channel>,
    can_manage: bool,
    can_read_events: bool,
}

#[derive(Deserialize, PartialEq)]
struct Channel {
    id: i64,
    kind: String,
    name: String,
    updated_at: i64,
}

impl Channel {
    fn label(&self) -> String {
        let provider = provider_label(&self.kind);
        format!("{} · {provider} · #{}", self.name, self.id)
    }
}

#[derive(Deserialize, PartialEq)]
struct Events {
    items: Vec<Event>,
}
#[derive(Deserialize, PartialEq)]
struct Event {
    id: i64,
    title: String,
    created_at: i64,
}

#[derive(Deserialize, PartialEq)]
struct Preview {
    ticket: String,
    expires_at: i64,
    event_id: i64,
    target: String,
    name: String,
    text: String,
}

#[derive(Deserialize, PartialEq)]
struct Summary {
    login: String,
    public_repos: u64,
    followers: u64,
    repos: Vec<Repo>,
}
#[derive(Deserialize, PartialEq)]
struct Repo {
    full_name: String,
    private: bool,
    stargazers_count: u64,
    forks_count: u64,
    archived: bool,
}
#[derive(Deserialize, PartialEq)]
struct Catalog {
    tools: Vec<Tool>,
    partial: bool,
}
#[derive(Deserialize, PartialEq)]
struct Tool {
    name: String,
    description: String,
    parameters: Vec<String>,
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Edit(Option<i64>),
    Choose(i64, Rc<Events>),
    Approve(i64, Rc<Preview>),
    Github(i64, Rc<Summary>),
    Mcp(i64, Rc<Catalog>),
}

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    data: Signal<Option<Rc<Data>>>,
    dialog: Signal<Option<Dialog>>,
    busy: Signal<bool>,
    error: Signal<String>,
    notice: Signal<String>,
    confirm: Signal<Option<DialogCloser>>,
    confirm_seq: Signal<u64>,
}

impl State {
    fn start(self) -> bool {
        if self.busy.get_untracked() {
            return false;
        }
        self.busy.set(true);
        self.error.set(String::new());
        self.notice.set(String::new());
        true
    }

    fn open(self, dialog: Option<Dialog>) {
        if !self.busy.get_untracked() {
            self.drop_confirm();
            self.error.set(String::new());
            self.notice.set(String::new());
            self.dialog.set(dialog);
        }
    }

    /// 收起原生确认框；之后到达的答复因序号不符而失效。
    fn drop_confirm(self) {
        if let Some(closer) = self.confirm.get_untracked() {
            self.confirm.set(None);
            self.confirm_seq.set(self.confirm_seq.get_untracked() + 1);
            closer.close();
        }
    }

    fn refresh(self) {
        if !self.start() {
            return;
        }
        self.drop_confirm();
        crate::spawn_root(self.owner, async move {
            match api_get_authed::<Data>(API).await {
                Ok(data) => self.data.set(Some(Rc::new(data))),
                Err(e) => {
                    self.error.set(e);
                    self.data.set(None);
                }
            }
            self.busy.set(false);
        });
    }

    fn changed(self, result: Result<(), String>, notice: String) {
        self.busy.set(false);
        match result {
            Ok(()) => {
                self.open(None);
                self.refresh();
                self.notice.set(notice);
            }
            Err(e) => self.error.set(e),
        }
    }

    fn show(self, task: impl Future<Output = Result<Dialog, String>> + 'static) {
        if !self.start() {
            return;
        }
        crate::spawn_root(self.owner, async move {
            let result = task.await;
            self.busy.set(false);
            match result {
                Ok(dialog) => self.open(Some(dialog)),
                Err(e) => self.error.set(e),
            }
        });
    }

    fn remove(self, id: i64) {
        if !self.start() {
            return;
        }
        crate::spawn_root(self.owner, async move {
            self.changed(
                api_delete_ok_authed(&format!("{API}/{id}")).await,
                t!("platform5_channel_deleted"),
            );
        });
    }

    fn send(self, id: i64, preview: &Preview) {
        if !self.start() {
            return;
        }
        let body = json!({"ticket":preview.ticket,"event_id":preview.event_id,"approved":true});
        crate::spawn_root(self.owner, async move {
            let result = api_post_ok_authed(&format!("{API}/{id}/send"), &body).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.open(None);
                    self.notice.set(t!("platform6_channels_send"));
                }
                Err(e) => self.error.set(e),
            }
        });
    }
}

fn stack() -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
}

fn provider_label(kind: &str) -> String {
    t!(PROVIDERS
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or("platform6_unknown", |(_, key)| *key))
}

fn provider_tone(kind: &str) -> Tone {
    if PROVIDERS.iter().any(|(provider, _)| *provider == kind) {
        Tone::Info
    } else {
        Tone::Muted
    }
}

fn summary_badges(state: State) -> AnyElement {
    dynamic(move || {
        let Some(data) = state.data.get() else {
            return view().child(td_muted(t!("platform6_channels_summary_badges")));
        };
        let total = data.items.len();
        let notify = data
            .items
            .iter()
            .filter(|item| matches!(item.kind.as_str(), "telegram" | "feishu" | "slack"))
            .count();
        let readonly = total.saturating_sub(notify);
        let mut row = view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(
                t!("platform6_channels_summary_badges_2", total = total),
                || Tone::Info,
            ));
        if notify > 0 {
            row = row.child(status_badge(
                t!("platform6_channels_summary_badges_3", notify = notify),
                || Tone::Info,
            ));
        }
        if readonly > 0 {
            row = row.child(status_badge(
                t!("platform6_channels_summary_badges_4", readonly = readonly),
                || Tone::Info,
            ));
        }
        if !data.can_manage {
            row = row.child(status_badge(
                t!("platform6_channels_summary_badges_5"),
                || Tone::Info,
            ));
        }
        row
    })
}

pub(crate) fn page(wide: Memo<bool>) -> impl IntoElement {
    let state = State {
        owner: Owner::current(),
        data: signal(None),
        dialog: signal(None),
        busy: signal(false),
        error: signal(String::new()),
        notice: signal(String::new()),
        confirm: signal_with(None, SignalEquals::Never),
        confirm_seq: signal(0),
    };
    if let Some(toasts) = use_context::<crate::command_ui::ToastState>() {
        let notice = state.notice;
        effect(move || {
            let message = notice.get();
            if !message.is_empty() {
                notice.set(String::new());
                toasts.push(message, crate::ui::Tone::Success);
            }
        });
    }
    // 离开页面时收起原生确认框，之后到达的答复不再生效。
    state.owner.run(|| cleanup(move || state.drop_confirm()));
    state.refresh();
    let actions = action_group()
        .child(
            icon_button(
                Icon::Refresh,
                t!("platform6_channels_page"),
                || false,
                move || state.busy.get(),
                move || state.refresh(),
            )
            .disabled(move || state.busy.get())
            .tooltip(text_tooltip(t!("platform6_channels_page"))),
        )
        .child(button_primary_state(
            t!("platform6_channels_page_2"),
            move || {
                state.busy.get()
                    || !state
                        .data
                        .with(|data| data.as_ref().is_some_and(|d| d.can_manage))
            },
            move || state.open(Some(Dialog::Edit(None))),
        ));
    let content = stack()
        .gap(px(PAGE_GAP))
        .child(toolbar(summary_badges(state), actions))
        .child(muted_text(t!("platform6_channels_page_3")))
        .child(when(
            move || state.dialog.get().is_none() && !state.error.with(String::is_empty),
            move || error_state(move || state.error.get()),
        ))
        .child(when(
            move || !state.notice.with(String::is_empty),
            move || inline_alert(move || state.notice.get(), || Tone::Success),
        ))
        .child(when(
            move || state.busy.get() && state.dialog.get().is_none(),
            || loading_state(t!("platform6_channels_page_4")),
        ))
        .child(dynamic(move || {
            let data = state.data.get()?;
            let wide = wide.get();
            let panel =
                if data.items.is_empty() {
                    let action = data.can_manage.then(|| {
                        button_primary_state(
                            t!("platform6_channels_page_2"),
                            move || state.busy.get(),
                            move || state.open(Some(Dialog::Edit(None))),
                        )
                        .into_element()
                    });
                    table_panel().child(empty_state(
                        t!("platform6_channels_page_5"),
                        Some(if data.can_manage {
                            t!("platform6_channels_page_6")
                        } else {
                            t!("platform6_channels_page_7")
                        }),
                        action,
                    ))
                } else {
                    table_panel().child(
                        table()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .accessibility_label(t!("platform6_channels_summary_badges"))
                            .child(table_body().w_full().min_w(px(0.0)).flex_col().children(
                                data.items.iter().map(|item| row(state, &data, item, wide)),
                            )),
                    )
                };
            Some(panel.into_element())
        }));
    view()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(page_shell(content))
        .child(dynamic(move || {
            let dialog = state.dialog.get()?;
            let data = state.data.get_untracked()?;
            let find = |id| data.items.iter().find(|c| c.id == id);
            Some(match dialog {
                Dialog::Edit(id) => editor(state, id.and_then(find)),
                Dialog::Choose(id, events) => choose(state, find(id)?, &events),
                Dialog::Approve(id, preview) => approve(state, id, preview),
                Dialog::Github(id, summary) => frame(
                    state,
                    t!("platform6_channels_page_11"),
                    Some(t!("platform6_channels_page_12")),
                    None,
                    github(find(id)?, &summary),
                    None,
                ),
                Dialog::Mcp(id, catalog) => frame(
                    state,
                    t!("platform6_channels_page_13"),
                    Some(t!("platform6_channels_page_14")),
                    None,
                    tools(find(id)?, &catalog),
                    None,
                ),
            })
        }))
}

fn row(state: State, data: &Data, item: &Channel, wide: bool) -> impl IntoElement {
    let can_manage = data.can_manage;
    let id = item.id;
    let busy = move || state.busy.get();
    let provider = provider_label(&item.kind);
    let provider_tone_value = provider_tone(&item.kind);
    let identity = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(item.name.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text(item.name.clone())),
                )
                .child(status_badge(provider, move || provider_tone_value))
                .child(copyable_value(id.to_string(), &t!("platform5_id"))),
        )
        .child(td_muted(t!(
            "platform6_channels_row",
            time = stamp(item.updated_at)
        )));
    let fallback_label = if data.can_manage {
        t!("platform6_channels_row_2")
    } else {
        t!("platform6_read_only")
    };
    let fallback_tone = if data.can_manage {
        Tone::Danger
    } else {
        Tone::Info
    };
    let mut actions = match item.kind.as_str() {
        "github" => {
            // GitHub MCP discovery is a POST, so rbac_guard requires
            // connections.manage in addition to the handler's connections.read.
            let mut buttons = action_group().child(button_secondary_state(
                t!("platform6_channels_row_3"),
                busy,
                move || {
                    state.show(async move {
                        let summary = api_get_authed(&format!("{API}/{id}/github")).await?;
                        Ok(Dialog::Github(id, Rc::new(summary)))
                    })
                },
            ));
            if can_manage {
                buttons = buttons.child(button_secondary_state(
                    t!("platform6_channels_row_4"),
                    busy,
                    move || {
                        state.show(async move {
                            let catalog =
                                api_post_authed(&format!("{API}/{id}/github-tools"), &json!({}))
                                    .await?;
                            Ok(Dialog::Mcp(id, Rc::new(catalog)))
                        })
                    },
                ));
            }
            buttons
        }
        "mcp" => action_group().child(button_secondary_state(
            t!("platform6_channels_row_5"),
            busy,
            move || {
                state.show(async move {
                    let catalog = api_get_authed(&format!("{API}/{id}/tools")).await?;
                    Ok(Dialog::Mcp(id, Rc::new(catalog)))
                })
            },
        )),
        _ if data.can_manage && data.can_read_events => action_group().child(
            button_secondary_state(t!("platform6_channels_row_6"), busy, move || {
                state.show(async move {
                    let events = api_get_authed("/api/v1/events?limit=200").await?;
                    Ok(Dialog::Choose(id, Rc::new(events)))
                })
            }),
        ),
        _ => action_group().child(status_badge(fallback_label, move || fallback_tone)),
    };
    if data.can_manage {
        let delete_label = item.label();
        actions = actions
            .child(button_secondary_state(
                t!("platform6_channels_row_7"),
                busy,
                move || state.open(Some(Dialog::Edit(Some(id)))),
            ))
            .child(button_danger_outline(
                t!("common.delete"),
                busy,
                move || confirm_delete(state, id, delete_label.clone()),
            ));
    }
    let mut row = table_row();
    row = if wide {
        row.child(table_cell().flex_1().min_w(px(0.0)).child(identity))
            .child(table_cell().flex_none().child(actions))
    } else {
        row.child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(stack().child(identity).child(actions)),
        )
    };
    row
}

/// 删除渠道：原生确认框承接，只有明确选择删除才发请求。
fn confirm_delete(state: State, id: i64, label: String) {
    if state.busy.get_untracked() {
        return;
    }
    state.error.set(String::new());
    state.notice.set(String::new());
    state.drop_confirm();
    let seq = state.confirm_seq.get_untracked() + 1;
    let shown = alert_dialog()
        .title(t!("platform6_channels_page_8"))
        .description(
            [
                label,
                t!("platform6_channels_page_9").to_string(),
                t!("platform6_channels_page_10").to_string(),
            ]
            .join(" · "),
        )
        .cancel("cancel", t!("common.cancel"))
        .destructive("delete", t!("intercept.delete_confirm"))
        .close_on_escape(true)
        .show();
    let Some(closer) = shown.closer() else {
        return;
    };
    state.confirm_seq.set(seq);
    state.confirm.set(Some(closer));
    crate::spawn_root(state.owner, async move {
        let reply = shown.await;
        if state.confirm_seq.get_untracked() != seq {
            return;
        }
        state.confirm.set(None);
        if reply.is_ok_and(|answer| answer.action.as_deref() == Some("delete")) {
            state.remove(id);
        }
    });
}

fn frame(
    state: State,
    title: String,
    subtitle: Option<String>,
    badge: Option<(String, Tone)>,
    body: View,
    action: Option<AnyElement>,
) -> AnyElement {
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(when(
            move || !state.error.with(String::is_empty),
            move || error_state(move || state.error.get()),
        ))
        .child(body)
        .child(when(
            move || state.busy.get(),
            || loading_state(t!("platform6_channels_frame")),
        ));
    let mut footer = action_group().justify_end().child(button_secondary_state(
        if action.is_some() {
            t!("common.cancel")
        } else {
            t!("common.close")
        },
        move || state.busy.get(),
        move || state.open(None),
    ));
    if let Some(action) = action {
        footer = footer.child(action);
    }
    let mut modal =
        ModalFrame::new(title, 560.0, Rc::new(move || state.open(None)), body).footer(footer);
    if let Some(subtitle) = subtitle {
        modal = modal.subtitle(subtitle);
    }
    if let Some((label, tone)) = badge {
        modal = modal.badge(label, tone);
    }
    modal_frame(modal).into_element()
}

fn editor(state: State, item: Option<&Channel>) -> AnyElement {
    let id = item.map(|c| c.id);
    let kind = signal(item.map_or("telegram", |c| c.kind.as_str()).to_owned());
    let name = signal(item.map(|c| c.name.clone()).unwrap_or_default());
    let token = signal(String::new());
    let target = signal(String::new());
    let raw = signal(String::new());
    let body = stack()
        .child(choice_field(
            t!("agents_ui.field_memory_kind"),
            kind,
            PROVIDERS
                .into_iter()
                .map(|(k, key)| SelectItem::new(k, t!(key)))
                .collect(),
            move || id.is_some() || state.busy.get(),
            move |_| {
                token.set(String::new());
                target.set(String::new());
                raw.set(String::new());
                state.error.set(String::new());
            },
        ))
        .child(field_group(
            t!("platform6_channels_editor"),
            text_field(t!("platform6_channels_editor_2"), name, move |v| {
                name.set(v)
            }),
            None,
        ))
        .child(dynamic(move || {
            let kind = kind.get();
            if kind == "mcp" {
                return Some(
                    field_group(
                        t!("platform6_channels_editor_3"),
                        text_field(t!("platform6_channels_editor_4"), raw, move |v| raw.set(v))
                            .multiline(true)
                            .h(px(138.0)),
                        Some(t!("platform6_channels_editor_5")),
                    )
                    .into_element(),
                );
            }
            let (label, hint, recipient) = match kind.as_str() {
                "telegram" => (
                    "Bot Token".to_owned(),
                    t!("platform6_channels_editor_6"),
                    Some(("Chat ID".to_owned(), t!("platform6_channels_editor_7"))),
                ),
                "feishu" => (
                    t!("platform6_channels_editor_feishu"),
                    t!("platform6_channels_editor_8"),
                    None,
                ),
                "slack" => (
                    "Slack Bot Token".to_owned(),
                    t!("platform6_channels_editor_9"),
                    Some((
                        t!("platform6_channels_editor_10"),
                        t!("platform6_channels_editor_11"),
                    )),
                ),
                _ => (
                    t!("platform6_channels_editor_12"),
                    t!("platform6_channels_editor_13"),
                    None,
                ),
            };
            let mut fields = stack().child(field_group(
                label,
                password_field(t!("platform6_channels_editor_14"), token, move |v| {
                    token.set(v)
                }),
                Some(hint),
            ));
            if let Some((label, placeholder)) = recipient {
                fields = fields.child(field_group(
                    label,
                    text_field(placeholder, target, move |v| target.set(v)),
                    None,
                ));
            }
            Some(fields.into_element())
        }))
        .child(muted_text(if id.is_some() {
            t!("platform6_channels_editor_15")
        } else {
            t!("platform6_channels_editor_16")
        }));
    let save = move || {
        if !state.start() {
            return;
        }
        let body = json!({"name":name.get_untracked(),"kind":kind.get_untracked(),"token":token.get_untracked(),"target":target.get_untracked(),"tools_json":raw.get_untracked()});
        crate::spawn_root(state.owner, async move {
            let result = match id {
                Some(id) => api_put_authed::<serde_json::Value>(&format!("{API}/{id}"), &body)
                    .await
                    .map(|_| ()),
                None => api_post_ok_authed(API, &body).await,
            };
            if result.is_ok() {
                token.set(String::new());
                raw.set(String::new());
            }
            state.changed(result, t!("platform5_channel_saved"));
        });
    };
    frame(
        state,
        if id.is_some() {
            t!("platform6_channels_editor_17")
        } else {
            t!("platform6_channels_page_2")
        },
        Some(if id.is_some() {
            t!("platform6_channels_editor_18")
        } else {
            t!("platform6_channels_editor_19")
        }),
        Some((
            if id.is_some() {
                t!("dlginfra_badge_edit")
            } else {
                t!("dlginfra_badge_create")
            },
            Tone::Info,
        )),
        body,
        Some(
            button_primary_state(
                move || {
                    if state.busy.get() {
                        t!("common.saving")
                    } else {
                        t!("platform6_channels_editor_20")
                    }
                },
                move || state.busy.get(),
                save,
            )
            .into_element(),
        ),
    )
}

fn choose(state: State, channel: &Channel, events: &Events) -> AnyElement {
    let id = channel.id;
    let selected = signal(String::new());
    let mut body = stack().child(paragraph(channel.label()));
    if events.items.is_empty() {
        return frame(
            state,
            t!("platform6_channels_row_6"),
            Some(t!("platform6_channels_choose")),
            None,
            body.child(empty_state(
                t!("platform6_channels_choose_2"),
                Some(t!("platform6_channels_choose_3")),
                None,
            )),
            None,
        );
    }
    let items = std::iter::once(SelectItem::new("", t!("platform6_channels_choose_4")))
        .chain(events.items.iter().map(|e| {
            SelectItem::new(
                e.id.to_string(),
                format!(
                    "#{} · {} · {}",
                    e.id,
                    clip(&e.title, 32),
                    stamp(e.created_at)
                ),
            )
        }))
        .collect();
    body = body
        .child(choice_field(
            t!("platform6_channels_choose_5"),
            selected,
            items,
            move || state.busy.get(),
            |_| {},
        ))
        .child(muted_text(t!("platform6_channels_choose_6")));
    let preview = move || {
        if let Ok(event_id) = selected.get_untracked().parse::<i64>() {
            state.show(async move {
                let preview = api_post_authed(
                    &format!("{API}/{id}/preview"),
                    &json!({"event_id":event_id}),
                )
                .await?;
                Ok(Dialog::Approve(id, Rc::new(preview)))
            });
        }
    };
    frame(
        state,
        t!("platform6_channels_row_6"),
        Some(t!("platform6_channels_choose_7")),
        None,
        body,
        Some(
            button_primary_state(
                working_label(t!("platform6_channels_choose_8"), move || state.busy.get()),
                move || state.busy.get() || selected.with(String::is_empty),
                preview,
            )
            .into_element(),
        ),
    )
}

fn approve(state: State, id: i64, preview: Rc<Preview>) -> AnyElement {
    let submitted = signal(false);
    let busy = move || state.busy.get();
    let body = stack()
        .child(paragraph(format!(
            "{} · #{id} → {}",
            preview.name, preview.target
        )))
        .child(muted_text(t!("platform6_channels_approve")))
        .child(pre_text(preview.text.clone()))
        .child(inline_alert(t!("platform6_channels_approve_2"), || {
            Tone::Warning
        }))
        .child(muted_text(t!(
            "platform6_channels_approve_3",
            time = stamp(preview.expires_at)
        )))
        .child(when(
            move || submitted.get() && !busy(),
            || muted_text(t!("platform5_channel_send_again")),
        ));
    frame(
        state,
        t!("platform6_channels_approve_4"),
        Some(t!("platform6_channels_approve_5")),
        Some((t!("dlginfra_badge_warning"), Tone::Warning)),
        body,
        Some(
            when(
                move || !submitted.get() || busy(),
                move || {
                    let preview = preview.clone();
                    danger_confirmation(t!("platform6_channels_approve_6"), busy, move || {
                        if !submitted.get_untracked() && !state.busy.get_untracked() {
                            submitted.set(true);
                            state.send(id, &preview);
                        }
                    })
                },
            )
            .into_element(),
        ),
    )
}

fn github(channel: &Channel, summary: &Summary) -> View {
    let body = stack()
        .child(paragraph(channel.label()))
        .child(paragraph(t!(
            "platform6_channels_github",
            login = summary.login,
            public_repos = summary.public_repos,
            followers = summary.followers
        )))
        .child(muted_text(t!("platform6_channels_github_2")));
    if summary.repos.is_empty() {
        return body.child(empty_state(
            t!("platform6_channels_github_3"),
            Some(t!("platform6_channels_github_4")),
            None,
        ));
    }
    body.child(
        table_panel().child(
            table()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .accessibility_label(t!("platform6_channels_page_11"))
                .child(table_body().w_full().min_w(px(0.0)).flex_col().children(
                    summary.repos.iter().map(|repo| {
                        let access_label = if repo.private {
                            t!("platform6_channels_github_5")
                        } else {
                            t!("platform6_channels_github_6")
                        };
                        let archived = repo.archived;
                        let mut badges =
                            action_group().child(status_badge(access_label, || Tone::Info));
                        if archived {
                            badges = badges
                                .child(status_badge(t!("platform6_channels_github_7"), || {
                                    Tone::Muted
                                }));
                        }
                        let details = view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(4.0))
                            .child(paragraph(repo.full_name.clone()))
                            .child(badges)
                            .child(muted_text(t!(
                                "platform6_channels_github_8",
                                stargazers_count = repo.stargazers_count,
                                forks_count = repo.forks_count
                            )));
                        table_row().child(table_cell().flex_1().min_w(px(0.0)).child(details))
                    }),
                )),
        ),
    )
}

fn tools(channel: &Channel, catalog: &Catalog) -> View {
    let mut body = stack()
        .child(paragraph(t!(
            "platform6_channels_tools",
            value = channel.label(),
            count = catalog.tools.len()
        )))
        .child(muted_text(if channel.kind == "github" {
            t!("platform6_channels_tools_2")
        } else {
            t!("platform6_channels_tools_3")
        }));
    if catalog.partial {
        body = body.child(muted_text(t!("platform6_channels_tools_4")));
    }
    if catalog.tools.is_empty() {
        return body.child(empty_state(
            t!("platform6_channels_tools_5"),
            Some(t!("platform6_channels_tools_6")),
            None,
        ));
    }
    body.child(
        table_panel().child(
            table()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .accessibility_label(t!("platform6_channels_page_13"))
                .child(table_body().w_full().min_w(px(0.0)).flex_col().children(
                    catalog.tools.iter().map(|tool| {
                        let mut info = stack().child(paragraph(tool.name.clone())).child(
                            paragraph(if tool.description.is_empty() {
                                t!("rbac.roles_no_desc")
                            } else {
                                tool.description.clone()
                            }),
                        );
                        if !tool.parameters.is_empty() {
                            info = info.child(muted_text(t!(
                                "platform6_channels_tools_7",
                                values = tool.parameters.join("、")
                            )));
                        }
                        table_row().child(table_cell().flex_1().min_w(px(0.0)).child(info))
                    }),
                )),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        MountItem,
        element::Root,
        geometry::{Points, Size},
    };

    fn github_row(can_manage: bool) -> impl IntoElement {
        let state = State {
            owner: Owner::current(),
            data: signal(None),
            dialog: signal(None),
            busy: signal(false),
            error: signal(String::new()),
            notice: signal(String::new()),
            confirm: signal_with(None, SignalEquals::Never),
            confirm_seq: signal(0),
        };
        let data = Data {
            items: Vec::new(),
            can_manage,
            can_read_events: false,
        };
        let item = Channel {
            id: 7,
            kind: "github".into(),
            name: "ci".into(),
            updated_at: 0,
        };
        row(state, &data, &item, true).into_element()
    }

    #[component]
    fn ManageGithubRow() -> impl IntoElement {
        github_row(true)
    }

    #[component]
    fn ReadOnlyGithubRow() -> impl IntoElement {
        github_row(false)
    }

    fn render(root: Root) -> Vec<MountItem> {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = crate::hub_ui::test_locale::core(size);
        core.mount_root(&root);
        core.commit().map(|b| b.items).unwrap_or_default()
    }

    fn has_text(items: &[MountItem], label: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text == label))
    }

    #[test]
    fn github_mcp_directory_action_requires_manage_permission() {
        let manage = render(Root::new::<ManageGithubRow>(|| ()));
        assert!(has_text(&manage, "读取 GitHub 摘要"));
        assert!(has_text(&manage, "读取 GitHub MCP 目录"));
        assert!(has_text(&manage, "重新配置"));
        assert!(has_text(&manage, "删除"));

        let readonly = render(Root::new::<ReadOnlyGithubRow>(|| ()));
        assert!(has_text(&readonly, "读取 GitHub 摘要"));
        assert!(!has_text(&readonly, "读取 GitHub MCP 目录"));
        assert!(!has_text(&readonly, "重新配置"));
        assert!(!has_text(&readonly, "删除"));
    }
}
