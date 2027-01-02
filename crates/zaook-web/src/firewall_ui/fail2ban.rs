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

#[derive(PartialEq)]
struct Confirmation {
    path: &'static str,
    body: Value,
    title: String,
    scope: String,
    notice: String,
}

/// 仍挂着的原生确认框：seq 让迟到或已撤回的回答失效。
#[derive(Clone)]
struct Handle {
    seq: u64,
    closer: DialogCloser,
}

impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
    }
}

#[derive(Clone, Copy)]
struct F2b {
    status: Signal<Option<Result<Rc<F2bStatus>, SharedString>>>,
    busy: Signal<bool>,
    notice: Signal<Option<SharedString>>,
    error: Signal<Option<SharedString>>,
    confirm: Signal<Option<Handle>>,
    confirm_seq: Signal<u64>,
    jail: Signal<String>,
    ip: Signal<String>,
}

impl F2b {
    fn load(self) {
        load_resource(self.status, F2B_API.to_owned());
    }

    /// 撤下仍挂着的原生确认框：关闭它并让它的回答失效。
    fn drop_confirm(self) {
        if let Some(handle) = self.confirm.get_untracked() {
            self.confirm.set(None);
            handle.closer.close();
        }
    }

    /// 原生确认框：确认后提交，取消、Esc 或关闭不做任何事。
    fn ask(self, target: Confirmation) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        self.drop_confirm();
        self.error.set(None);
        self.notice.set(None);
        let confirm_label = target.title.clone();
        let options = alert_dialog()
            .title(target.title.clone())
            .description(target.scope.clone())
            .cancel("cancel", t!("common.cancel"))
            .close_on_escape(true);
        let options = if target.path == "/ban" {
            options.destructive("confirm", confirm_label)
        } else {
            options.action("confirm", confirm_label)
        };
        let shown = options.show();
        let Some(closer) = shown.closer() else {
            return;
        };
        let seq = self.confirm_seq.get_untracked() + 1;
        self.confirm_seq.set(seq);
        self.confirm.set(Some(Handle { seq, closer }));
        spawn(async move {
            let approved = shown
                .await
                .is_ok_and(|reply| reply.action.as_deref() == Some("confirm"));
            if !self
                .confirm
                .with_untracked(|current| current.as_ref().is_some_and(|c| c.seq == seq))
            {
                return;
            }
            self.confirm.set(None);
            if approved {
                self.submit(target);
            }
        });
    }

    fn ask_ban(self, jail: &str, ip: &str, ban: bool) {
        self.notice.set(None);
        let body = match ban_payload(jail, ip) {
            Ok(body) => body,
            Err(e) => {
                self.error.set(Some(e.into()));
                return;
            }
        };
        let jail = jail.trim();
        let ip = ip.trim();
        let (path, title, scope, notice) = if ban {
            (
                "/ban",
                t!("firewall.f2b_ban"),
                t!("infra5_f2b_ban_scope", ip = ip, jail = jail),
                t!("firewall.f2b_banned"),
            )
        } else {
            (
                "/unban",
                t!("firewall.f2b_unban"),
                t!("infra5_f2b_unban_scope", ip = ip, jail = jail),
                t!("firewall.f2b_unbanned"),
            )
        };
        self.ask(Confirmation {
            path,
            body,
            title,
            scope,
            notice,
        });
    }

    fn submit(self, target: Confirmation) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let url = format!("{F2B_API}{}", target.path);
            let result = crate::api_post_ok_authed(&url, &target.body).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.confirm.set(None);
                    self.notice.set(Some(target.notice.clone().into()));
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
        confirm: signal(None),
        confirm_seq: signal(0),
        jail: signal(String::new()),
        ip: signal(String::new()),
    };
    crate::command_ui::bridge_plain(st.notice, crate::ui::Tone::Success);
    st.load();
    cleanup(move || st.drop_confirm());
    let disabled = move || st.busy.get() || !can_manage() || read_only();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            let data = match st.status.get() {
                None => return loading_state(t!("firewall.loading")),
                Some(Err(e)) => return retry_error(e, move || st.load()),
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
            move || {
                st.ask(Confirmation {
                    path: "/reload",
                    body: json!({}),
                    title: t!("firewall.f2b_reload"),
                    scope: t!("infra5_f2b_reload_scope"),
                    notice: t!("firewall.f2b_reloaded"),
                })
            },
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
            st.jail
                .with_untracked(|jail| st.ip.with_untracked(|ip| st.ask_ban(jail, ip, true)));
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
    let counts = [
        (
            t!("firewall.f2b_currently_failed", n = jail.currently_failed),
            jail.currently_failed,
            Tone::Warning,
        ),
        (
            t!("firewall.f2b_total_failed", n = jail.total_failed),
            jail.total_failed,
            Tone::Info,
        ),
        (
            t!("firewall.f2b_currently_banned", n = jail.currently_banned),
            jail.currently_banned,
            Tone::Danger,
        ),
        (
            t!("firewall.f2b_total_banned", n = jail.total_banned),
            jail.total_banned,
            Tone::Info,
        ),
    ];
    let stats = chip_group().children(counts.map(|(label, count, tone)| {
        status_badge(label, move || if count > 0 { tone } else { Tone::Muted })
    }));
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
            table_row()
                .min_h(px(44.0))
                .items_center()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(table_cell().flex_1().min_w(px(0.0)).child(copyable(
                    td_mono(ip.clone()),
                    t!("firewall.f2b_ip"),
                    ip.clone(),
                )))
                .child(
                    table_cell().w(px(80.0)).flex_none().justify_end().child(
                        icon_button_danger(
                            Icon::Trash2,
                            t!("firewall.f2b_unban"),
                            disabled,
                            move || st.ask_ban(&name, &target, false),
                        )
                        .disabled(disabled)
                        .tooltip(tip(t!("firewall.f2b_unban"))),
                    ),
                )
        });
        body = body.child(
            table_panel().child(
                table()
                    .accessibility_label(t!("firewall.f2b_banned_ips"))
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .child(
                        table_header()
                            .w_full()
                            .min_w(px(0.0))
                            .h(px(34.0))
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .px(px(12.0))
                            .border_b_1()
                            .border_color(move || theme().border)
                            .bg(move || theme().background)
                            .child(
                                table_head()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(th(t!("firewall.f2b_banned_ips"))),
                            )
                            .child(
                                table_head()
                                    .w(px(80.0))
                                    .flex_none()
                                    .justify_end()
                                    .child(th(t!("firewall.actions"))),
                            ),
                    )
                    .child(table_body().w_full().flex_col().children(rows)),
            ),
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
