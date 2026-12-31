use super::*;

const F2B_API: &str = "/api/v1/firewall/fail2ban";

#[derive(Clone, Deserialize, PartialEq)]
struct Jail {
    name: String,
    #[serde(default)]
    currently_failed: i64,
    #[serde(default)]
    total_failed: i64,
    #[serde(default)]
    currently_banned: i64,
    #[serde(default)]
    total_banned: i64,
    #[serde(default)]
    banned_ips: Vec<String>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct F2bStatus {
    available: bool,
    active: bool,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    jails: Vec<Jail>,
}

fn ban_payload(jail: &str, ip: &str) -> Result<Value, String> {
    let jail = jail.trim();
    let ip = ip.trim();
    if jail.is_empty()
        || jail.len() > 64
        || !jail
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(t!("firewall.f2b_invalid_jail"));
    }
    if ip.parse::<IpAddr>().is_err() {
        return Err(t!("firewall.f2b_invalid_ip"));
    }
    Ok(json!({"jail": jail, "ip": ip}))
}

#[derive(Clone, Copy)]
struct F2b {
    status: Signal<Option<Result<Rc<F2bStatus>, SharedString>>>,
    busy: Signal<bool>,
    notice: Signal<Option<SharedString>>,
    error: Signal<Option<SharedString>>,
    jail: Signal<String>,
    ip: Signal<String>,
}

impl F2b {
    fn load(self) {
        spawn(async move {
            let result = crate::api_get_authed::<F2bStatus>(F2B_API).await;
            self.status
                .set(Some(result.map(Rc::new).map_err(Into::into)));
        });
    }

    fn action(self, path: &'static str, body: Result<Value, String>, notice: String) {
        if self.busy.get_untracked() {
            return;
        }
        let body = match body {
            Ok(body) => body,
            Err(e) => {
                self.error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let url = format!("{F2B_API}{path}");
            let result = crate::api_post_ok_authed(&url, &body).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.notice.set(Some(notice.into()));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }
}

pub(super) fn fail2ban_tab(can_manage: impl Fn() -> bool + Copy + 'static) -> View {
    let st = F2b {
        status: signal(None),
        busy: signal(false),
        notice: signal(None),
        error: signal(None),
        jail: signal(String::new()),
        ip: signal(String::new()),
    };
    st.load();
    let disabled = move || st.busy.get() || !can_manage() || read_only();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            let data = match st.status.get() {
                None => return loading_state(t!("firewall.loading")),
                Some(Err(e)) => return error_state(e),
                Some(Ok(d)) => d,
            };
            f2b_body(st, data, disabled)
        }))
}

fn f2b_body(st: F2b, data: Rc<F2bStatus>, disabled: impl Fn() -> bool + Copy + 'static) -> View {
    let (label, tone) = if !data.available {
        (t!("firewall.unavailable"), Tone::Warning)
    } else if data.active {
        (t!("firewall.active"), Tone::Success)
    } else {
        (t!("firewall.inactive"), Tone::Danger)
    };
    let mut actions = action_group().child(button_secondary_state(
        move || {
            if st.busy.get() {
                t!("infra4_processing")
            } else {
                t!("common.refresh")
            }
        },
        move || st.busy.get(),
        move || st.load(),
    ));
    if data.available {
        actions = actions.child(button_secondary_state(
            move || {
                if st.busy.get() {
                    t!("infra4_processing")
                } else {
                    t!("firewall.f2b_reload")
                }
            },
            disabled,
            move || st.action("/reload", Ok(json!({})), t!("firewall.f2b_reloaded")),
        ));
    }
    let mut panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            action_group()
                .child(status_badge(t!("firewall.f2b_title"), || Tone::Info))
                .child(status_badge(label, move || tone)),
            actions,
        ))
        .child(inline_alert(t!("firewall.f2b_hint"), || Tone::Info));
    if !data.detail.is_empty() {
        panel = panel.child(inline_alert(data.detail.clone(), move || tone));
    }
    panel = panel
        .child(dynamic(move || match st.error.get() {
            Some(e) => inline_alert(e.to_string(), || Tone::Danger),
            None => view(),
        }))
        .child(dynamic(move || match st.notice.get() {
            Some(n) => inline_alert(n.to_string(), || Tone::Success),
            None => view(),
        }));
    if !data.available || !data.active {
        return panel;
    }
    let ban_form = form_grid()
        .child(form_cell(field_group(
            t!("firewall.f2b_jail"),
            text_field(t!("firewall.f2b_jail_example"), st.jail, move |v| {
                st.jail.set(v)
            })
            .readonly(move || st.busy.get()),
            None,
        )))
        .child(form_cell(field_group(
            t!("firewall.f2b_ip"),
            text_field(t!("firewall.f2b_ip_example"), st.ip, move |v| st.ip.set(v))
                .readonly(move || st.busy.get()),
            None,
        )));
    let ban_btn = button_primary_state(
        move || {
            if st.busy.get() {
                t!("infra4_submitting")
            } else {
                t!("firewall.f2b_ban")
            }
        },
        disabled,
        move || {
            let body = ban_payload(&st.jail.get_untracked(), &st.ip.get_untracked());
            st.action("/ban", body, t!("firewall.f2b_banned"));
        },
    );
    panel = panel.child(section(
        t!("firewall.f2b_manual_ban"),
        None,
        view()
            .w_full()
            .flex_col()
            .gap(px(SECTION_GAP))
            .child(ban_form)
            .child(action_group().child(ban_btn)),
    ));
    if data.jails.is_empty() {
        return panel.child(empty_state(
            t!("firewall.f2b_no_jails"),
            Some(t!("firewall.f2b_no_jails_desc")),
            None,
        ));
    }
    for jail in &data.jails {
        panel = panel.child(jail_view(st, jail, disabled));
    }
    panel
}

fn jail_view(st: F2b, jail: &Jail, disabled: impl Fn() -> bool + Copy + 'static) -> View {
    let failed_now = jail.currently_failed;
    let banned_now = jail.currently_banned;
    let stats = chip_group()
        .child(status_badge(
            t!("firewall.f2b_currently_failed", n = failed_now),
            move || {
                if failed_now > 0 {
                    Tone::Warning
                } else {
                    Tone::Muted
                }
            },
        ))
        .child(status_badge(
            t!("firewall.f2b_total_failed", n = jail.total_failed),
            || Tone::Muted,
        ))
        .child(status_badge(
            t!("firewall.f2b_currently_banned", n = banned_now),
            move || {
                if banned_now > 0 {
                    Tone::Danger
                } else {
                    Tone::Muted
                }
            },
        ))
        .child(status_badge(
            t!("firewall.f2b_total_banned", n = jail.total_banned),
            || Tone::Muted,
        ));
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(stats);
    if jail.banned_ips.is_empty() {
        body = body.child(inline_alert(t!("firewall.f2b_no_banned"), || Tone::Info));
    } else {
        let rows = jail.banned_ips.iter().map(|ip| {
            let name = jail.name.clone();
            let target = ip.clone();
            table_row().child(col().child(td_mono(ip.clone()))).child(
                fixed(80.0).justify_end().child(icon_button_danger(
                    Icon::Trash2,
                    t!("firewall.f2b_unban"),
                    disabled,
                    move || {
                        st.action(
                            "/unban",
                            ban_payload(&name, &target),
                            t!("firewall.f2b_unbanned"),
                        )
                    },
                )),
            )
        });
        body = body.child(
            table_panel()
                .child(
                    table_head()
                        .child(col().child(th(t!("firewall.f2b_banned_ips"))))
                        .child(fixed(80.0).justify_end().child(th(t!("firewall.actions")))),
                )
                .child(view().w_full().flex_col().children(rows)),
        );
    }
    section(jail.name.clone(), None, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ban_payload_validates_jail_and_ip() {
        crate::with_page_owner(|| {
            assert_eq!(
                ban_payload(" sshd ", " 192.0.2.1 ").unwrap(),
                json!({"jail":"sshd","ip":"192.0.2.1"})
            );
            assert!(ban_payload("sshd", "2001:db8::1").is_ok());
            assert!(ban_payload("", "192.0.2.1").is_err());
            assert!(ban_payload("ss hd", "192.0.2.1").is_err());
            assert!(ban_payload("sshd", "host").is_err());
            assert!(ban_payload("sshd", "192.0.2.0/24").is_err());
        });
    }

    #[test]
    fn status_deserializes_with_jails() {
        let s: F2bStatus = serde_json::from_value(json!({
            "available":true,"active":true,"detail":"",
            "jails":[{"name":"sshd","currently_failed":1,"total_failed":5,
                "currently_banned":1,"total_banned":2,"banned_ips":["192.0.2.1"]}]
        }))
        .unwrap();
        assert_eq!(s.jails[0].banned_ips, vec!["192.0.2.1"]);
        assert!(s.active);
    }
}
