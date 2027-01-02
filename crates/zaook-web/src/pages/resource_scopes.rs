use std::rc::Rc;

use nsh_base::{tab, table, table_body, table_cell, table_row, tabs, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use super::feedback::{busy_label, copy_button, danger_confirm_button, with_text_tooltip};
use crate::{
    command_ui::bridge_plain,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_secondary_state, card, field_group,
        inline_alert, modal_frame, status_badge, text_field,
    },
    ui_layout::{action_group, empty_state, loading_state, td},
};

const USERS_API: &str = "/api/v1/users";
const TYPES: [&str; 5] = ["website", "docker", "database", "service", "files"];

#[derive(Deserialize, Clone, PartialEq)]
struct UserItem {
    id: i64,
    username: String,
    #[serde(default)]
    role: String,
}

#[derive(Deserialize)]
struct UserList {
    items: Vec<UserItem>,
}

#[derive(Deserialize, Clone)]
struct ScopeItem {
    resource_type: String,
    resource_id: String,
    actions: Vec<String>,
}

#[derive(Deserialize)]
struct ScopesData {
    items: Vec<ScopeItem>,
}

/// Row: (resource_type, resource_id, manage)
type Row = (String, String, bool);

fn scope_type_label(ty: &str) -> String {
    match ty {
        "website" => t!("core2_scope_type_website"),
        "docker" => t!("core2_scope_type_docker"),
        "database" => t!("core2_scope_type_database"),
        "service" => t!("core2_scope_type_service"),
        "files" => t!("core2_scope_type_files"),
        other => other.to_string(),
    }
}

fn payload(rows: &[Row]) -> Result<Value, String> {
    let mut items = Vec::new();
    for (ty, id, manage) in rows {
        let id = id.trim();
        if !TYPES.contains(&ty.as_str()) || id.is_empty() {
            return Err(t!("settings.scope_error"));
        }
        if ty == "files" && id != "*" && (!id.starts_with('/') || id.split('/').any(|s| s == ".."))
        {
            return Err(t!("settings.scope_error"));
        }
        let actions = if *manage {
            json!(["read", "manage"])
        } else {
            json!(["read"])
        };
        items.push(json!({"resource_type": ty, "resource_id": id, "actions": actions}));
    }
    Ok(json!({ "items": items }))
}

#[derive(Clone, Copy)]
struct Form {
    users: Signal<Vec<UserItem>>,
    users_loaded: Signal<bool>,
    scopes_loaded: Signal<bool>,
    confirm_open: Signal<bool>,
    selected: Signal<Option<i64>>,
    rows: Signal<Vec<Row>>,
    new_type: Signal<String>,
    new_id: Signal<String>,
    new_manage: Signal<bool>,
    busy: Signal<bool>,
    message: Signal<Option<(Tone, String)>>,
    notice: Signal<Option<SharedString>>,
}

impl Form {
    fn load_users(self) {
        if self.busy.get_untracked() {
            return;
        }
        self.message.set(None);
        self.users_loaded.set(false);
        self.busy.set(true);
        spawn(async move {
            let result: Result<UserList, _> = crate::api_get_authed(USERS_API).await;
            self.busy.set(false);
            self.users_loaded.set(true);
            match result {
                Ok(data) => self.users.set(
                    data.items
                        .into_iter()
                        .filter(|u| u.role != "admin")
                        .collect(),
                ),
                Err(error) => self.message.set(Some((Tone::Danger, error))),
            }
        });
    }

    fn select(self, id: i64) {
        if self.busy.get_untracked() {
            return;
        }
        self.scopes_loaded.set(false);
        self.selected.set(Some(id));
        self.rows.set(Vec::new());
        self.message.set(None);
        self.busy.set(true);
        spawn(async move {
            let result: Result<ScopesData, _> =
                crate::api_get_authed(&format!("{USERS_API}/{id}/scopes")).await;
            self.busy.set(false);
            match result {
                Ok(data) => {
                    self.rows.set(
                        data.items
                            .into_iter()
                            .map(|i| {
                                let manage = i.actions.iter().any(|a| a == "manage");
                                (i.resource_type, i.resource_id, manage)
                            })
                            .collect(),
                    );
                    self.scopes_loaded.set(true);
                }
                Err(error) => {
                    self.rows.set(Vec::new());
                    self.message.set(Some((Tone::Danger, error)));
                }
            }
        });
    }

    fn add(self) {
        if self.busy.get_untracked() || !self.scopes_loaded.get_untracked() {
            return;
        }
        let id = self.new_id.get_untracked().trim().to_string();
        if id.is_empty() {
            self.message
                .set(Some((Tone::Danger, t!("settings.scope_error"))));
            return;
        }
        let row = (
            self.new_type.get_untracked(),
            id,
            self.new_manage.get_untracked(),
        );
        if self
            .rows
            .with_untracked(|rows| rows.iter().any(|r| r.0 == row.0 && r.1 == row.1))
        {
            self.message
                .set(Some((Tone::Warning, t!("core5_scope_duplicate"))));
            return;
        }
        self.rows.update(|rows| rows.push(row));
        self.new_id.set(String::new());
        self.message
            .set(Some((Tone::Warning, t!("core5_scope_draft_added"))));
    }

    fn remove(self, index: usize) {
        self.rows.update(|rows| {
            if index < rows.len() {
                rows.remove(index);
            }
        });
        self.message
            .set(Some((Tone::Warning, t!("core5_scope_draft_removed"))));
    }

    fn save(self) {
        let Some(id) = self.selected.get_untracked() else {
            return;
        };
        if self.busy.get_untracked()
            || !self.scopes_loaded.get_untracked()
            || !self.confirm_open.get_untracked()
        {
            return;
        }
        let body = match self.rows.with_untracked(|rows| payload(rows)) {
            Ok(body) => body,
            Err(error) => {
                self.message.set(Some((Tone::Danger, error)));
                return;
            }
        };
        self.busy.set(true);
        self.message.set(None);
        spawn(async move {
            let result: Result<ScopesData, _> =
                crate::api_put_authed(&format!("{USERS_API}/{id}/scopes"), &body).await;
            self.busy.set(false);
            match result {
                Ok(_) => {
                    self.confirm_open.set(false);
                    self.notice.set(Some(t!("settings.scope_ok").into()));
                }
                Err(error) => self.message.set(Some((Tone::Danger, error))),
            }
        });
    }
}

/// 资源类型 / 用户 / 权限选择条：原生 tabs()，选中态用主题主色。
fn choice_tab(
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

fn confirm_scopes(form: Form) -> impl IntoElement {
    let name = form
        .users
        .with_untracked(|users| {
            users
                .iter()
                .find(|user| Some(user.id) == form.selected.get_untracked())
                .map(|user| user.username.clone())
        })
        .unwrap_or_default();
    let busy = move || form.busy.get();
    let close = move || {
        if !form.busy.get_untracked() {
            form.confirm_open.set(false);
        }
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(inline_alert(
            t!("core5_scope_replace_scope", name = name),
            || Tone::Warning,
        ))
        .child(when(
            move || form.rows.with(Vec::is_empty),
            || inline_alert(t!("settings.scope_unrestricted"), || Tone::Warning),
        ))
        .child(dynamic(move || {
            form.message
                .get()
                .map(|(_, error)| inline_alert(error, || Tone::Danger))
        }));
    let footer = action_group()
        .child(button_secondary_state(t!("common.cancel"), busy, close))
        .child(danger_confirm_button(
            t!("settings.scope_save"),
            t!("core5_saving"),
            busy,
            move || form.save(),
        ));
    modal_frame(
        ModalFrame::new(t!("settings.scope_save"), 480.0, Rc::new(close), body)
            .badge(t!("chrome2_command_danger"), Tone::Danger)
            .footer(footer),
    )
}

pub(super) fn scopes_card() -> View {
    let form = Form {
        users: signal(Vec::new()),
        users_loaded: signal(false),
        scopes_loaded: signal(false),
        confirm_open: signal(false),
        selected: signal(None),
        rows: signal(Vec::new()),
        new_type: signal("website".to_string()),
        new_id: signal(String::new()),
        new_manage: signal(false),
        busy: signal(false),
        message: signal(None),
        notice: signal(None),
    };
    bridge_plain(form.notice, Tone::Success);
    form.load_users();
    card()
        .w_full()
        .child(
            text(t!("settings.scope_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("settings.scope_hint"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(when(
            move || !form.users_loaded.get(),
            move || loading_state(t!("core3_scopes_loading")),
        ))
        .child(when(
            move || {
                form.users_loaded.get()
                    && form.users.with(Vec::is_empty)
                    && form
                        .message
                        .with(|message| !matches!(message, Some((Tone::Danger, _))))
            },
            move || {
                empty_state(
                    t!("core3_scopes_no_users"),
                    Some(t!("core3_scopes_no_users_desc")),
                    Some(
                        button_secondary_state(
                            busy_label(t!("common.refresh"), t!("core5_refreshing"), move || {
                                form.busy.get()
                            }),
                            move || form.busy.get(),
                            move || form.load_users(),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(dynamic(move || {
            if !form.users_loaded.get() {
                return None;
            }
            let users = form.users.get();
            if users.is_empty() {
                return None;
            }
            let mut choices = tabs()
                .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                .accessibility_label(t!("settings.scope_title"))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0));
            for user in users {
                let id = user.id;
                choices = choices.child(choice_tab(
                    user.username.clone(),
                    move || form.selected.get() == Some(id),
                    move || form.select(id),
                ));
            }
            Some(choices)
        }))
        .child(when(
            move || {
                form.selected.with(Option::is_some) && !form.scopes_loaded.get() && form.busy.get()
            },
            || loading_state(t!("core5_scope_loading")),
        ))
        .child(when(
            move || {
                form.users_loaded.get()
                    && !form.busy.get()
                    && form
                        .message
                        .with(|message| matches!(message, Some((Tone::Danger, _))))
                    && (form.users.with(Vec::is_empty) || !form.scopes_loaded.get())
            },
            move || {
                button_secondary_state(
                    t!("common.retry"),
                    move || form.busy.get(),
                    move || {
                        if let Some(id) = form.selected.get_untracked() {
                            form.select(id);
                        } else {
                            form.load_users();
                        }
                    },
                )
            },
        ))
        .child(when(
            move || form.scopes_loaded.get(),
            move || {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(dynamic(move || {
                        let rows = form.rows.get();
                        if rows.is_empty() {
                            return Some(
                                action_group()
                                    .child(status_badge(t!("settings.scope_unrestricted"), || {
                                        Tone::Muted
                                    })),
                            );
                        }
                        let mut body = table_body();
                        for (i, (ty, id, manage)) in rows.into_iter().enumerate() {
                            let action = if manage {
                                t!("settings.scope_manage")
                            } else {
                                t!("settings.scope_read")
                            };
                            let action_tone = if manage { Tone::Success } else { Tone::Info };
                            let copy_id = id.clone();
                            body = body.child(
                                table_row()
                                    .items_center()
                                    .gap(px(12.0))
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .border_b_1()
                                    .border_color(move || theme().border)
                                    .child(
                                        table_cell()
                                            .flex_none()
                                            .child(status_badge(scope_type_label(&ty), || {
                                                Tone::Info
                                            })),
                                    )
                                    .child(
                                        table_cell()
                                            .flex_1()
                                            .min_w(px(160.0))
                                            .child(with_text_tooltip(td(id.clone()), id.clone())),
                                    )
                                    .child(table_cell().flex_none().child(copy_button(
                                        t!("settings.scope_resource_id"),
                                        move || copy_id.clone().into(),
                                    )))
                                    .child(
                                        table_cell()
                                            .flex_none()
                                            .child(status_badge(action, move || action_tone)),
                                    )
                                    .child(table_cell().flex_none().child(button_secondary_state(
                                        t!("settings.scope_remove"),
                                        move || form.busy.get(),
                                        move || form.remove(i),
                                    ))),
                            );
                        }
                        Some(
                            view().w_full().min_w(px(0.0)).child(
                                table()
                                    .w_full()
                                    .accessibility_label(t!("settings.scope_title"))
                                    .child(body),
                            ),
                        )
                    }))
                    .child({
                        let mut types = tabs()
                            .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0));
                        for ty in TYPES {
                            types = types.child(choice_tab(
                                scope_type_label(ty),
                                move || form.new_type.get() == ty,
                                move || form.new_type.set(ty.to_string()),
                            ));
                        }
                        types
                    })
                    .child(field_group(
                        t!("settings.scope_resource_id"),
                        text_field("*".into(), form.new_id, move |v| form.new_id.set(v))
                            .readonly(move || form.busy.get())
                            .on_submit(move |_: &str| form.add()),
                        Some(t!("settings.scope_id_hint")),
                    ))
                    .child(
                        tabs()
                            .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(choice_tab(
                                t!("settings.scope_read"),
                                move || !form.new_manage.get(),
                                move || form.new_manage.set(false),
                            ))
                            .child(choice_tab(
                                t!("settings.scope_manage"),
                                move || form.new_manage.get(),
                                move || form.new_manage.set(true),
                            )),
                    )
                    .child(
                        action_group()
                            .child(button_secondary_state(
                                t!("settings.scope_add"),
                                move || form.busy.get(),
                                move || form.add(),
                            ))
                            .child(button_danger_outline(
                                t!("settings.scope_save"),
                                move || form.busy.get(),
                                move || {
                                    form.message.set(None);
                                    form.confirm_open.set(true);
                                },
                            )),
                    )
            },
        ))
        .child(dynamic(move || {
            if form.confirm_open.get() {
                return None;
            }
            form.message
                .get()
                .map(|(tone, msg)| inline_alert(msg, move || tone))
        }))
        .child(when(
            move || form.confirm_open.get(),
            move || confirm_scopes(form),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_validates_and_maps_actions() {
        crate::with_page_owner(|| {
            let body = payload(&[
                ("website".into(), "a.com".into(), false),
                ("files".into(), "/srv".into(), true),
            ])
            .unwrap();
            assert_eq!(body["items"][0]["actions"], json!(["read"]));
            assert_eq!(body["items"][1]["actions"], json!(["read", "manage"]));
            assert!(payload(&[("bogus".into(), "x".into(), false)]).is_err());
            assert!(payload(&[("website".into(), " ".into(), false)]).is_err());
            assert!(payload(&[("files".into(), "/a/../b".into(), false)]).is_err());
            assert!(payload(&[("files".into(), "rel".into(), false)]).is_err());
            assert!(
                payload(&[]).unwrap()["items"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        });
    }
}
