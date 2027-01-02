use std::rc::Rc;

use nsh_base::{tab, tabs, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use super::feedback::{busy_label, copyable_row, danger_confirm_button};
use crate::{
    command_ui::bridge_plain,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_secondary_state, card, field_group,
        inline_alert, modal_frame, password_field, status_badge, text_field,
    },
    ui_layout::{action_group, form_cell, form_grid, loading_state},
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
    proxied: Signal<bool>,
    enabled: Signal<bool>,
    mode: Signal<Entry>,
    path: Signal<String>,
    repeat: Signal<String>,
    allowlist: Signal<String>,
    confirm_open: Signal<bool>,
    busy: Signal<bool>,
    message: Signal<Option<(bool, String)>>,
    notice: Signal<Option<SharedString>>,
}

impl Form {
    fn changed(self) {
        self.confirm_open.set(false);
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
            if !self.confirm_open.get_untracked() {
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
        let refreshing = !self.source.with_untracked(String::is_empty);
        self.busy.set(true);
        self.message.set(None);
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
                    self.proxied.set(data.proxied);
                    self.source.set(data.client_ip);
                    if save {
                        self.notice.set(Some(t!("settings.access_ok").into()));
                    } else if refreshing {
                        self.notice.set(Some(t!("core5_access_refreshed").into()));
                    }
                }
                Err(error) => self.message.set(Some((true, error))),
            }
        });
    }
}

/// 入口模式选择条：原生 tabs()，选中态用主题主色。
fn mode_tab(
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

fn confirm_access(form: Form) -> impl IntoElement {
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
        .child(inline_alert(t!("core5_access_scope"), || Tone::Warning))
        .child(inline_alert(t!("settings.access_confirm"), || Tone::Info))
        .child(dynamic(move || {
            form.message
                .get()
                .map(|(_, error)| inline_alert(error, || Tone::Danger))
        }));
    let footer = action_group()
        .child(button_secondary_state(t!("common.cancel"), busy, close))
        .child(danger_confirm_button(
            t!("settings.access_save"),
            t!("core5_saving"),
            busy,
            move || form.request(true),
        ));
    modal_frame(
        ModalFrame::new(t!("settings.access_save"), 480.0, Rc::new(close), body)
            .badge(t!("chrome2_command_danger"), Tone::Danger)
            .footer(footer),
    )
}

pub(super) fn access_card() -> View {
    let form = Form {
        source: signal(String::new()),
        proxied: signal(false),
        enabled: signal(false),
        mode: signal(Entry::Keep),
        path: signal(String::new()),
        repeat: signal(String::new()),
        allowlist: signal(String::new()),
        confirm_open: signal(false),
        busy: signal(false),
        message: signal(None),
        notice: signal(None),
    };
    bridge_plain(form.notice, Tone::Success);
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
        .child(when(
            move || !form.source.with(String::is_empty),
            move || {
                view()
                    .flex_col()
                    .gap(px(4.0))
                    .child(copyable_row(t!("settings.access_source"), move || {
                        form.source.get()
                    }))
                    .child(status_badge(
                        move || {
                            if form.proxied.get() {
                                t!("settings.access_proxy")
                            } else {
                                t!("settings.access_direct")
                            }
                        },
                        || Tone::Info,
                    ))
            },
        ))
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
                                Tone::Danger
                            }
                        },
                    ))
                    .child({
                        let mut choices = tabs()
                            .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0));
                        for (mode, key) in [
                            (Entry::Keep, "settings.access_keep"),
                            (Entry::Set, "settings.access_set"),
                            (Entry::Clear, "settings.access_clear"),
                        ] {
                            choices = choices.child(mode_tab(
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
            },
        ))
        .child(dynamic(move || {
            if form.confirm_open.get() {
                return None;
            }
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
                    busy_label(t!("common.refresh"), t!("core5_refreshing"), move || {
                        form.busy.get() && !form.confirm_open.get()
                    }),
                    move || form.busy.get(),
                    move || form.request(false),
                ))
                .child(button_danger_outline(
                    t!("settings.access_save"),
                    move || form.busy.get() || form.source.with(String::is_empty),
                    move || {
                        form.message.set(None);
                        form.confirm_open.set(true);
                    },
                )),
        )
        .child(when(
            move || form.confirm_open.get(),
            move || confirm_access(form),
        ))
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
