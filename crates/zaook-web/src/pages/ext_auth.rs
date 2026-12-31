use std::rc::Rc;

use nsh_base::{checkbox, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::feedback::{busy_label, danger_confirm_button};
use crate::{
    ui::{
        ModalFrame, Tone, button_danger_outline, button_secondary_state, card, field_group,
        inline_alert, modal_frame, password_field, status_badge, text_field,
    },
    ui_layout::{action_group, form_cell, form_grid, loading_state},
};

const API: &str = "/api/v1/settings/ext-auth";
const LDAP_TEST_API: &str = "/api/v1/settings/ext-auth/ldap/test";
const N: usize = 10;

const OIDC_KEYS: [&str; 10] = [
    "display_name",
    "issuer_url",
    "authorize_url",
    "token_url",
    "userinfo_url",
    "client_id",
    "redirect_uri",
    "scopes",
    "username_claim",
    "default_role",
];
const LDAP_KEYS: [&str; 7] = [
    "display_name",
    "url",
    "bind_dn",
    "base_dn",
    "user_filter",
    "username_attr",
    "default_role",
];

#[derive(Deserialize, Default)]
struct Provider {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    auto_create_user: bool,
    #[serde(default)]
    has_client_secret: bool,
    #[serde(default)]
    has_bind_password: bool,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Deserialize, Default)]
struct ExtAuth {
    #[serde(default)]
    oidc: Provider,
    #[serde(default)]
    ldap: Provider,
}

#[derive(Deserialize)]
struct TestResult {
    ok: bool,
    detail: String,
}

fn is_url(v: &str, schemes: &[&str]) -> bool {
    schemes.iter().any(|s| {
        v.strip_prefix(s)
            .and_then(|r| r.strip_prefix("://"))
            .is_some_and(|r| !r.is_empty() && !r.contains(char::is_whitespace))
    })
}

/// Build the PUT payload for one provider. `vals` is aligned with `keys`.
#[allow(clippy::too_many_arguments)]
fn provider_payload(
    keys: &[&str],
    vals: &[String],
    enabled: bool,
    auto_create: bool,
    secret_key: &str,
    secret: &str,
    url_keys: &[(&str, &[&str])],
    required: &[&str],
) -> Result<Value, String> {
    let mut m = Map::new();
    for (k, v) in keys.iter().zip(vals) {
        let v = v.trim();
        if enabled {
            if required.contains(k) && v.is_empty() {
                return Err(t!("settings.ext_auth_required_error"));
            }
            if let Some((_, schemes)) = url_keys.iter().find(|(uk, _)| uk == k)
                && !v.is_empty()
                && !is_url(v, schemes)
            {
                return Err(t!("settings.ext_auth_url_error"));
            }
        }
        m.insert((*k).into(), json!(v));
    }
    m.insert("enabled".into(), json!(enabled));
    m.insert("auto_create_user".into(), json!(auto_create));
    m.insert(
        secret_key.into(),
        if secret.is_empty() {
            Value::Null
        } else {
            json!(secret)
        },
    );
    Ok(Value::Object(m))
}

const HTTP: &[&str] = &["http", "https"];
const LDAP_S: &[&str] = &["ldap", "ldaps"];

fn oidc_payload(vals: &[String], enabled: bool, auto: bool, secret: &str) -> Result<Value, String> {
    provider_payload(
        &OIDC_KEYS,
        vals,
        enabled,
        auto,
        "client_secret",
        secret,
        &[
            ("issuer_url", HTTP),
            ("authorize_url", HTTP),
            ("token_url", HTTP),
            ("userinfo_url", HTTP),
            ("redirect_uri", HTTP),
        ],
        &[
            "issuer_url",
            "authorize_url",
            "token_url",
            "client_id",
            "redirect_uri",
        ],
    )
}

fn ldap_payload(vals: &[String], enabled: bool, auto: bool, secret: &str) -> Result<Value, String> {
    provider_payload(
        &LDAP_KEYS,
        vals,
        enabled,
        auto,
        "bind_password",
        secret,
        &[("url", LDAP_S)],
        &["url", "base_dn", "user_filter", "username_attr"],
    )
}

#[derive(Clone, Copy)]
struct Section {
    enabled: Signal<bool>,
    auto: Signal<bool>,
    secret: Signal<String>,
    has_secret: Signal<bool>,
    vals: [Signal<String>; N],
}

impl Section {
    fn new() -> Self {
        Section {
            enabled: signal(false),
            auto: signal(false),
            secret: signal(String::new()),
            has_secret: signal(false),
            vals: [(); N].map(|_| signal(String::new())),
        }
    }

    fn load(self, p: &Provider, keys: &[&str], has_secret: bool) {
        self.enabled.set(p.enabled);
        self.auto.set(p.auto_create_user);
        self.has_secret.set(has_secret);
        self.secret.set(String::new());
        for (sig, k) in self.vals.iter().zip(keys) {
            let v = p.rest.get(*k).and_then(Value::as_str).unwrap_or_default();
            sig.set(v.to_string());
        }
    }

    fn values(self, n: usize) -> Vec<String> {
        self.vals[..n].iter().map(|s| s.get_untracked()).collect()
    }
}

#[derive(Clone, Copy)]
struct Form {
    oidc: Section,
    ldap: Section,
    busy: Signal<bool>,
    loaded: Signal<bool>,
    confirm_open: Signal<bool>,
    message: Signal<Option<(bool, String)>>,
}

impl Form {
    fn refresh(self) {
        if self.busy.get_untracked() {
            return;
        }
        let refreshing = self.loaded.get_untracked();
        self.busy.set(true);
        self.message.set(None);
        spawn(async move {
            let r: Result<ExtAuth, _> = crate::api_get_authed(API).await;
            self.busy.set(false);
            match r {
                Ok(d) => {
                    self.oidc
                        .load(&d.oidc, &OIDC_KEYS, d.oidc.has_client_secret);
                    self.ldap
                        .load(&d.ldap, &LDAP_KEYS, d.ldap.has_bind_password);
                    self.loaded.set(true);
                    if refreshing {
                        self.message
                            .set(Some((false, t!("core5_ext_auth_refreshed"))));
                    }
                }
                Err(e) => self.message.set(Some((true, e))),
            }
        });
    }

    fn save(self) {
        if self.busy.get_untracked()
            || !self.loaded.get_untracked()
            || !self.confirm_open.get_untracked()
        {
            return;
        }
        let o = &self.oidc;
        let l = &self.ldap;
        let oidc = oidc_payload(
            &o.values(OIDC_KEYS.len()),
            o.enabled.get_untracked(),
            o.auto.get_untracked(),
            &o.secret.get_untracked(),
        );
        let ldap = ldap_payload(
            &l.values(LDAP_KEYS.len()),
            l.enabled.get_untracked(),
            l.auto.get_untracked(),
            &l.secret.get_untracked(),
        );
        let (oidc, ldap) = match (oidc, ldap) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => {
                self.message.set(Some((true, e)));
                return;
            }
        };
        self.busy.set(true);
        self.message.set(None);
        spawn(async move {
            let body = json!({"oidc": oidc, "ldap": ldap});
            let r: Result<ExtAuth, _> = crate::api_put_authed(API, &body).await;
            self.busy.set(false);
            match r {
                Ok(d) => {
                    self.oidc
                        .load(&d.oidc, &OIDC_KEYS, d.oidc.has_client_secret);
                    self.ldap
                        .load(&d.ldap, &LDAP_KEYS, d.ldap.has_bind_password);
                    self.confirm_open.set(false);
                    self.message
                        .set(Some((false, t!("settings.ext_auth_saved"))));
                }
                Err(e) => self.message.set(Some((true, e))),
            }
        });
    }

    fn test_ldap(self) {
        if self.busy.get_untracked() {
            return;
        }
        let l = &self.ldap;
        let body = match ldap_payload(
            &l.values(LDAP_KEYS.len()),
            true,
            l.auto.get_untracked(),
            &l.secret.get_untracked(),
        ) {
            Ok(b) => b,
            Err(e) => {
                self.message.set(Some((true, e)));
                return;
            }
        };
        self.busy.set(true);
        self.message.set(None);
        spawn(async move {
            let r: Result<TestResult, _> = crate::api_post_authed(LDAP_TEST_API, &body).await;
            self.busy.set(false);
            match r {
                Ok(result) => {
                    let detail = if result.detail.trim().is_empty() {
                        if result.ok {
                            t!("core5_ldap_test_ok")
                        } else {
                            t!("core5_ldap_test_failed")
                        }
                    } else {
                        result.detail
                    };
                    self.message.set(Some((!result.ok, detail)));
                }
                Err(e) => self.message.set(Some((true, e))),
            }
        });
    }
}

fn check(label: String, value: Signal<bool>, busy: Signal<bool>) -> impl IntoElement {
    checkbox()
        .checked(move || value.get())
        .on_change(move |c: &bool| {
            if !busy.get_untracked() {
                value.set(*c)
            }
        })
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
                    if value.get() {
                        theme().primary
                    } else {
                        theme().input
                    }
                })
                .items_center()
                .justify_center()
                .bg(move || {
                    if value.get() {
                        theme().primary
                    } else {
                        theme().background
                    }
                })
                .child(when(
                    move || value.get(),
                    || {
                        text(t!("files_ui.check"))
                            .text_size(px(11.0))
                            .text_color(move || theme().primary_foreground)
                    },
                )),
        )
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

fn section_view(
    form: Form,
    s: Section,
    title: String,
    keys: &'static [&'static str],
    secret_label: String,
    prefix: &'static str,
) -> View {
    let mut grid = form_grid();
    for (i, k) in keys.iter().enumerate() {
        let sig = s.vals[i];
        grid = grid.child(form_cell(field_group(
            t!(&format!("settings.ext_auth_{prefix}_{k}")),
            text_field(String::new(), sig, move |v| {
                form.message.set(None);
                sig.set(v);
            })
            .readonly(move || form.busy.get()),
            None,
        )));
    }
    let secret = s.secret;
    grid = grid.child(form_cell(field_group(
        secret_label,
        password_field(String::new(), secret, move |v| {
            form.message.set(None);
            secret.set(v);
        })
        .readonly(move || form.busy.get()),
        Some(t!("settings.ext_auth_secret_hint")),
    )));
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(title)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(
                    move || {
                        if s.enabled.get() {
                            t!("core2_status_enabled")
                        } else {
                            t!("core2_status_disabled")
                        }
                    },
                    move || {
                        if s.enabled.get() {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                )),
        )
        .child(check(t!("settings.ext_auth_enabled"), s.enabled, form.busy))
        .child(grid)
        .child(check(
            t!("settings.ext_auth_auto_create"),
            s.auto,
            form.busy,
        ))
        .child(status_badge(
            move || {
                if s.has_secret.get() {
                    t!("settings.ext_auth_secret_set")
                } else {
                    t!("settings.ext_auth_secret_unset")
                }
            },
            move || {
                if s.has_secret.get() {
                    Tone::Info
                } else {
                    Tone::Muted
                }
            },
        ))
}

fn confirm_providers(form: Form) -> impl IntoElement {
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
        .child(inline_alert(t!("core5_ext_auth_save_scope"), || {
            Tone::Warning
        }))
        .child(dynamic(move || {
            form.message
                .get()
                .map(|(_, error)| inline_alert(error, || Tone::Danger))
        }));
    let footer = action_group()
        .child(button_secondary_state(t!("common.cancel"), busy, close))
        .child(danger_confirm_button(
            t!("settings.ext_auth_save"),
            t!("core5_saving"),
            busy,
            move || form.save(),
        ));
    modal_frame(
        ModalFrame::new(t!("settings.ext_auth_save"), 480.0, Rc::new(close), body).footer(footer),
    )
}

pub(super) fn ext_auth_card() -> View {
    let form = Form {
        oidc: Section::new(),
        ldap: Section::new(),
        busy: signal(false),
        loaded: signal(false),
        confirm_open: signal(false),
        message: signal(None),
    };
    form.refresh();
    card()
        .w_full()
        .child(
            text(t!("settings.ext_auth_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("core3_ext_auth_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(when(
            move || !form.loaded.get() && form.busy.get(),
            || loading_state(t!("core5_ext_auth_loading")),
        ))
        .child(when(
            move || form.loaded.get(),
            move || {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(16.0))
                    .child(section_view(
                        form,
                        form.oidc,
                        t!("settings.ext_auth_oidc"),
                        &OIDC_KEYS,
                        t!("settings.ext_auth_client_secret"),
                        "oidc",
                    ))
                    .child(section_view(
                        form,
                        form.ldap,
                        t!("settings.ext_auth_ldap"),
                        &LDAP_KEYS,
                        t!("settings.ext_auth_bind_password"),
                        "ldap",
                    ))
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
                        form.busy.get()
                    }),
                    move || form.busy.get(),
                    move || form.refresh(),
                ))
                .child(button_secondary_state(
                    t!("settings.ext_auth_ldap_test"),
                    move || form.busy.get() || !form.loaded.get(),
                    move || form.test_ldap(),
                ))
                .child(button_danger_outline(
                    t!("settings.ext_auth_save"),
                    move || form.busy.get() || !form.loaded.get(),
                    move || {
                        form.message.set(None);
                        form.confirm_open.set(true);
                    },
                )),
        )
        .child(when(
            move || form.busy.get() && form.loaded.get() && !form.confirm_open.get(),
            || status_badge(t!("infra4_processing"), || Tone::Info),
        ))
        .child(when(
            move || form.confirm_open.get(),
            move || confirm_providers(form),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oidc_vals() -> Vec<String> {
        [
            "Corp",
            "https://id.example.com",
            "https://id.example.com/a",
            "https://id.example.com/t",
            "",
            "cid",
            "https://app.example.com/cb",
            "openid profile",
            "preferred_username",
            "user",
        ]
        .map(String::from)
        .to_vec()
    }

    #[test]
    fn oidc_payload_shape_and_secret_option() {
        crate::with_page_owner(|| {
            let b = oidc_payload(&oidc_vals(), true, true, "").unwrap();
            assert!(b["client_secret"].is_null());
            assert_eq!(b["client_id"], "cid");
            assert_eq!(b["enabled"], true);
            assert_eq!(b["auto_create_user"], true);
            let b = oidc_payload(&oidc_vals(), true, false, "s3").unwrap();
            assert_eq!(b["client_secret"], "s3");
        });
    }

    #[test]
    fn oidc_validation_only_when_enabled() {
        crate::with_page_owner(|| {
            let mut v = oidc_vals();
            v[5].clear();
            assert!(oidc_payload(&v, true, false, "").is_err());
            assert!(oidc_payload(&v, false, false, "").is_ok());
            let mut v = oidc_vals();
            v[1] = "ftp://x".into();
            assert!(oidc_payload(&v, true, false, "").is_err());
        });
    }

    #[test]
    fn ldap_payload_validation() {
        crate::with_page_owner(|| {
            let mut v: Vec<String> = [
                "LDAP",
                "ldaps://ldap.example.com",
                "cn=bind",
                "dc=example,dc=com",
                "(uid={username})",
                "uid",
                "user",
            ]
            .map(String::from)
            .to_vec();
            let b = ldap_payload(&v, true, false, "pw").unwrap();
            assert_eq!(b["bind_password"], "pw");
            assert_eq!(b["url"], "ldaps://ldap.example.com");
            assert!(ldap_payload(&v, true, false, "").unwrap()["bind_password"].is_null());
            v[1] = "http://x".into();
            assert!(ldap_payload(&v, true, false, "").is_err());
        });
    }
}
