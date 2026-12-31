use nsh_base::theme;
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ui::{
        Tone, button_primary_state, button_secondary_state, card, field_group, filter_chip,
        inline_alert, status_badge, text_field,
    },
    ui_layout::{action_group, chip_group, empty_state, loading_state},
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
    selected: Signal<Option<i64>>,
    rows: Signal<Vec<Row>>,
    new_type: Signal<String>,
    new_id: Signal<String>,
    new_manage: Signal<bool>,
    busy: Signal<bool>,
    message: Signal<Option<(bool, String)>>,
}

impl Form {
    fn load_users(self) {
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
                Err(error) => self.message.set(Some((true, error))),
            }
        });
    }

    fn select(self, id: i64) {
        if self.busy.get_untracked() {
            return;
        }
        self.selected.set(Some(id));
        self.rows.set(Vec::new());
        self.message.set(None);
        self.busy.set(true);
        spawn(async move {
            let result: Result<ScopesData, _> =
                crate::api_get_authed(&format!("{USERS_API}/{id}/scopes")).await;
            self.busy.set(false);
            match result {
                Ok(data) => self.rows.set(
                    data.items
                        .into_iter()
                        .map(|i| {
                            let manage = i.actions.iter().any(|a| a == "manage");
                            (i.resource_type, i.resource_id, manage)
                        })
                        .collect(),
                ),
                Err(error) => {
                    self.rows.set(Vec::new());
                    self.message.set(Some((true, error)));
                }
            }
        });
    }

    fn add(self) {
        let id = self.new_id.get_untracked().trim().to_string();
        if id.is_empty() {
            self.message.set(Some((true, t!("settings.scope_error"))));
            return;
        }
        let row = (
            self.new_type.get_untracked(),
            id,
            self.new_manage.get_untracked(),
        );
        self.rows.update(|rows| {
            if !rows.iter().any(|r| r.0 == row.0 && r.1 == row.1) {
                rows.push(row);
            }
        });
        self.new_id.set(String::new());
        self.message.set(None);
    }

    fn remove(self, index: usize) {
        self.rows.update(|rows| {
            if index < rows.len() {
                rows.remove(index);
            }
        });
        self.message.set(None);
    }

    fn save(self) {
        let Some(id) = self.selected.get_untracked() else {
            return;
        };
        if self.busy.get_untracked() {
            return;
        }
        let body = match payload(&self.rows.get_untracked()) {
            Ok(body) => body,
            Err(error) => {
                self.message.set(Some((true, error)));
                return;
            }
        };
        self.busy.set(true);
        spawn(async move {
            let result: Result<ScopesData, _> =
                crate::api_put_authed(&format!("{USERS_API}/{id}/scopes"), &body).await;
            self.busy.set(false);
            match result {
                Ok(_) => self.message.set(Some((false, t!("settings.scope_ok")))),
                Err(error) => self.message.set(Some((true, error))),
            }
        });
    }
}

pub(super) fn scopes_card() -> View {
    let form = Form {
        users: signal(Vec::new()),
        users_loaded: signal(false),
        selected: signal(None),
        rows: signal(Vec::new()),
        new_type: signal("website".to_string()),
        new_id: signal(String::new()),
        new_manage: signal(false),
        busy: signal(false),
        message: signal(None),
    };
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
                        .with(|message| message.as_ref().map(|(error, _)| !*error).unwrap_or(true))
            },
            move || {
                empty_state(
                    t!("core3_scopes_no_users"),
                    Some(t!("core3_scopes_no_users_desc")),
                    None,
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
            let mut choices = chip_group();
            for user in users {
                let id = user.id;
                choices = choices.child(filter_chip(
                    user.username.clone(),
                    move || form.selected.get() == Some(id),
                    move || form.select(id),
                ));
            }
            Some(choices)
        }))
        .child(when(
            move || form.selected.get().is_some(),
            move || {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(dynamic(move || {
                        let mut list = view().w_full().flex_col().gap(px(6.0));
                        let rows = form.rows.get();
                        if rows.is_empty() {
                            list = list.child(
                                text(t!("settings.scope_unrestricted"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                            );
                        }
                        for (i, (ty, id, manage)) in rows.into_iter().enumerate() {
                            let action = if manage {
                                t!("settings.scope_manage")
                            } else {
                                t!("settings.scope_read")
                            };
                            let action_tone = if manage { Tone::Warning } else { Tone::Info };
                            let type_label = scope_type_label(&ty);
                            list = list.child(
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(status_badge(type_label, || Tone::Info))
                                    .child(
                                        text(id)
                                            .min_w(px(0.0))
                                            .flex_1()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(status_badge(action, move || action_tone))
                                    .child(button_secondary_state(
                                        t!("settings.scope_remove"),
                                        move || form.busy.get(),
                                        move || form.remove(i),
                                    )),
                            );
                        }
                        Some(list)
                    }))
                    .child({
                        let mut types = chip_group();
                        for ty in TYPES {
                            types = types.child(filter_chip(
                                ty.to_string(),
                                move || form.new_type.get() == ty,
                                move || form.new_type.set(ty.to_string()),
                            ));
                        }
                        types
                    })
                    .child(field_group(
                        t!("settings.scope_resource_id"),
                        text_field("*".into(), form.new_id, move |v| form.new_id.set(v))
                            .readonly(move || form.busy.get()),
                        Some(t!("settings.scope_id_hint")),
                    ))
                    .child(
                        chip_group()
                            .child(filter_chip(
                                t!("settings.scope_read"),
                                move || !form.new_manage.get(),
                                move || form.new_manage.set(false),
                            ))
                            .child(filter_chip(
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
                            .child(button_primary_state(
                                t!("settings.scope_save"),
                                move || form.busy.get(),
                                move || form.save(),
                            )),
                    )
            },
        ))
        .child(dynamic(move || {
            form.message.get().map(|(error, msg)| {
                inline_alert(
                    msg,
                    move || if error { Tone::Danger } else { Tone::Success },
                )
            })
        }))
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
