use nsh_base::{checkbox, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ui::{
        Tone, button_primary_state, button_secondary_state, card, field_group, filter_chip,
        inline_alert, kv_row, password_field, status_badge, text_field,
    },
    ui_layout::{action_group, chip_group, form_cell, form_grid, loading_state},
};

const API: &str = "/api/v1/settings/access";

#[derive(Deserialize)]
struct Access {
    client_ip: String,
    proxied: bool,
    entry_enabled: bool,
    allowlist: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Keep,
    Set,
    Clear,
}

fn payload(
    mode: Entry,
    path: &str,
    repeat: &str,
    raw: &str,
    confirm: bool,
) -> Result<Value, String> {
    let entry = match mode {
        Entry::Keep => None,
        Entry::Clear => Some(""),
        Entry::Set => {
            if path != repeat
                || !(9..=65).contains(&path.len())
                || !path.starts_with('/')
                || !path.as_bytes()[1..]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err(t!("settings.access_entry_error"));
            }
            Some(path)
        }
    };
    let allowlist: Vec<_> = raw
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，'))
        .filter(|s| !s.is_empty())
        .collect();
    if (!raw.trim().is_empty() && allowlist.is_empty()) || allowlist.len() > 64 {
        return Err(t!("settings.access_list_error"));
    }
    Ok(json!({"entry":entry, "allowlist":allowlist, "confirm":confirm}))
}

#[derive(Clone, Copy)]
struct Form {
    source: Signal<String>,
    enabled: Signal<bool>,
    mode: Signal<Entry>,
    path: Signal<String>,
    repeat: Signal<String>,
    allowlist: Signal<String>,
    confirmed: Signal<bool>,
    busy: Signal<bool>,
    message: Signal<Option<(bool, String)>>,
}

impl Form {
    fn changed(self) {
        self.confirmed.set(false);
        self.message.set(None);
    }

    fn select(self, mode: Entry) {
        if !self.busy.get_untracked() {
            self.changed();
            self.mode.set(mode);
            self.path.set(String::new());
            self.repeat.set(String::new());
        }
    }

    fn request(self, save: bool) {
        if self.busy.get_untracked() {
            return;
        }
        let body = if save {
            if !self.confirmed.get_untracked() {
                return;
            }
            match payload(
                self.mode.get_untracked(),
                &self.path.get_untracked(),
                &self.repeat.get_untracked(),
                &self.allowlist.get_untracked(),
                true,
            ) {
                Ok(body) => Some(body),
                Err(error) => {
                    self.message.set(Some((true, error)));
                    return;
                }
            }
        } else {
            None
        };
        self.busy.set(true);
        self.changed();
        spawn(async move {
            let result: Result<Access, _> = match body {
                Some(body) => crate::api_put_authed(API, &body).await,
                None => crate::api_get_authed(API).await,
            };
            self.busy.set(false);
            match result {
                Ok(data) => {
                    self.select(Entry::Keep);
                    self.enabled.set(data.entry_enabled);
                    self.allowlist.set(data.allowlist.join(", "));
                    let via = if data.proxied {
                        t!("settings.access_proxy")
                    } else {
                        t!("settings.access_direct")
                    };
                    self.source.set(format!("{} · {via}", data.client_ip));
                    if save {
                        self.message.set(Some((false, t!("settings.access_ok"))));
                    }
                }
                Err(error) => self.message.set(Some((true, error))),
            }
        });
    }
}

pub(super) fn access_card() -> View {
    let form = Form {
        source: signal(String::new()),
        enabled: signal(false),
        mode: signal(Entry::Keep),
        path: signal(String::new()),
        repeat: signal(String::new()),
        allowlist: signal(String::new()),
        confirmed: signal(false),
        busy: signal(false),
        message: signal(None),
    };
    form.request(false);
    let password = move |value: Signal<String>| {
        password_field("/…".into(), value, move |v| {
            form.changed();
            value.set(v);
        })
        .readonly(move || form.busy.get())
    };
    card()
        .w_full()
        .child(
            text(t!("settings.access_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("core3_access_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(kv_row(t!("settings.access_source"), move || {
            let source = form.source.get();
            if source.is_empty() {
                nsh_core::t!("common.unknown")
            } else {
                source
            }
        }))
        .child(when(
            move || form.busy.get() && form.source.with(|value| value.is_empty()),
            move || loading_state(t!("core3_access_loading")),
        ))
        .child(inline_alert(t!("settings.access_risk"), || Tone::Warning))
        .child(when(
            move || !form.source.with(String::is_empty),
            move || {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(field_group(
                        t!("settings.access_allowlist"),
                        text_field(
                            "203.0.113.8, 2001:db8::/48".into(),
                            form.allowlist,
                            move |v| {
                                form.changed();
                                form.allowlist.set(v);
                            },
                        )
                        .readonly(move || form.busy.get()),
                        Some(t!("settings.access_list_hint")),
                    ))
                    .child(status_badge(
                        move || {
                            if form.enabled.get() {
                                t!("settings.access_entry_on")
                            } else {
                                t!("settings.access_entry_off")
                            }
                        },
                        move || {
                            if form.enabled.get() {
                                Tone::Success
                            } else {
                                Tone::Warning
                            }
                        },
                    ))
                    .child({
                        let mut choices = chip_group();
                        for (mode, key) in [
                            (Entry::Keep, "settings.access_keep"),
                            (Entry::Set, "settings.access_set"),
                            (Entry::Clear, "settings.access_clear"),
                        ] {
                            choices = choices.child(filter_chip(
                                t!(key),
                                move || form.mode.get() == mode,
                                move || form.select(mode),
                            ));
                        }
                        choices
                    })
                    .child(when(
                        move || form.mode.get() == Entry::Set,
                        move || {
                            form_grid()
                                .child(form_cell(field_group(
                                    t!("settings.access_entry"),
                                    password(form.path),
                                    Some(t!("settings.access_hint")),
                                )))
                                .child(form_cell(field_group(
                                    t!("settings.access_repeat"),
                                    password(form.repeat),
                                    None,
                                )))
                        },
                    ))
                    .child(
                        text(t!("settings.access_recovery"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        checkbox()
                            .checked(move || form.confirmed.get())
                            .on_change(move |checked: &bool| form.confirmed.set(*checked))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                view()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .flex_none()
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(move || {
                                        if form.confirmed.get() {
                                            theme().primary
                                        } else {
                                            theme().input
                                        }
                                    })
                                    .items_center()
                                    .justify_center()
                                    .bg(move || {
                                        if form.confirmed.get() {
                                            theme().primary
                                        } else {
                                            theme().background
                                        }
                                    })
                                    .child(when(
                                        move || form.confirmed.get(),
                                        || {
                                            text(t!("files_ui.check"))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().primary_foreground)
                                        },
                                    )),
                            )
                            .child(
                                text(t!("settings.access_confirm"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().foreground),
                            ),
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
        .child(
            action_group()
                .child(button_secondary_state(
                    t!("common.refresh"),
                    move || form.busy.get(),
                    move || form.request(false),
                ))
                .child(button_primary_state(
                    t!("settings.access_save"),
                    move || {
                        form.busy.get()
                            || !form.confirmed.get()
                            || form.source.with(String::is_empty)
                    },
                    move || form.request(true),
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_the_allowlist_does_not_clear_or_replace_an_existing_entry() {
        crate::with_page_owner(|| {
            let body = payload(Entry::Keep, "", "", "192.0.2.7， 2001:db8::/64", true).unwrap();
            assert!(body["entry"].is_null());
            assert_eq!(body["allowlist"], json!(["192.0.2.7", "2001:db8::/64"]));
            assert!(payload(Entry::Keep, "", "", " , ", true).is_err());
            assert_eq!(
                payload(Entry::Clear, "", "", "", true).unwrap()["entry"],
                ""
            );
            assert!(payload(Entry::Set, "/entry-123", "/entry-124", "", true).is_err());
            assert!(payload(Entry::Set, "/entry/123", "/entry/123", "", true).is_err());
            assert_eq!(
                payload(Entry::Set, "/entry-123", "/entry-123", "", true).unwrap()["entry"],
                "/entry-123"
            );
        });
    }
}
