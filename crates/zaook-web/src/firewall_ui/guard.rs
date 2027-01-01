use super::*;
use serde::Serialize;

const GUARD_API: &str = "/api/v1/firewall/docker-guard";

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    Tcp,
    Udp,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Port {
    protocol: Protocol,
    port: u16,
}

#[derive(Deserialize, PartialEq)]
pub(super) struct GuardStatus {
    available: bool,
    active: bool,
    ports: Vec<Port>,
    allowlist: Vec<String>,
    detail: String,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct GuardEditor {
    tcp: Signal<String>,
    udp: Signal<String>,
    allowlist: Signal<String>,
}

impl GuardEditor {
    fn new(status: &GuardStatus) -> Self {
        let ports = |protocol| {
            status
                .ports
                .iter()
                .filter(|p| p.protocol == protocol)
                .map(|p| p.port.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        Self {
            tcp: signal(ports(Protocol::Tcp)),
            udp: signal(ports(Protocol::Udp)),
            allowlist: signal(status.allowlist.join(", ")),
        }
    }
}

fn entries(value: &str) -> impl Iterator<Item = &str> {
    let value = value.trim();
    value
        .split(',')
        .filter(move |_| !value.is_empty())
        .map(str::trim)
}

fn payload(editor: Option<GuardEditor>) -> Result<Value, String> {
    let Some(ed) = editor else {
        return Ok(json!({"enabled":false, "ports":[], "allowlist":[], "confirm":true}));
    };
    let mut ports = std::collections::BTreeSet::new();
    for (protocol, field) in [(Protocol::Tcp, ed.tcp), (Protocol::Udp, ed.udp)] {
        for entry in entries(&field.get_untracked()) {
            let port = port_number(entry).ok_or_else(|| t!("firewall.guard_invalid_ports"))?;
            if !ports.insert(Port { protocol, port }) {
                return Err(t!("firewall.guard_invalid_ports"));
            }
        }
    }
    if ports.is_empty() {
        return Err(t!("firewall.guard_invalid_ports"));
    }
    let sources = ed.allowlist.get_untracked();
    let allowlist = entries(&sources).collect::<Vec<_>>();
    if allowlist
        .iter()
        .any(|&s| matches!(s, "" | "*") || !valid_source(s))
    {
        return Err(t!("firewall.guard_invalid_allowlist"));
    }
    Ok(json!({"enabled":true, "ports":ports, "allowlist":allowlist, "confirm":true}))
}

impl State {
    pub(super) fn load_guard(self) {
        load_resource(self.guard, GUARD_API.to_owned());
    }

    pub(super) fn submit_guard(self, editor: Option<GuardEditor>) {
        let enabled = editor.is_some();
        if self.write_disabled()
            || !self.guard.with(
                |s| matches!(s, Some(Ok(status)) if status.available && (enabled || status.active)),
            )
        {
            return;
        }
        let body = match payload(editor) {
            Ok(body) => body,
            Err(error) => {
                self.dialog_error.set(Some(error.into()));
                return;
            }
        };
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let result = crate::api_put_authed::<GuardStatus>(GUARD_API, &body).await;
            self.busy.set(false);
            match result {
                Ok(status) => {
                    let applied = status.available && status.active == enabled;
                    if applied {
                        self.close();
                        let message = if enabled {
                            t!("firewall.guard_applied")
                        } else {
                            t!("firewall.guard_disabled")
                        };
                        self.notice.set(Some(message.into()));
                    } else {
                        let detail = if status.detail.is_empty() {
                            t!("firewall.guard_mismatch")
                        } else {
                            status.detail.clone()
                        };
                        self.fail(detail);
                    }
                    self.guard.set(Some(Ok(Rc::new(status))));
                }
                Err(error) => self.fail(error),
            }
        });
    }
}

pub(super) fn guard_view(state: State) -> View {
    let status = match state.guard.get() {
        None => return loading_state(t!("firewall.loading")),
        Some(Err(error)) => return retry_error(error, move || state.load_guard()),
        Some(Ok(status)) => status,
    };
    let (label, tone) = if !status.available {
        (t!("firewall.unavailable"), Tone::Warning)
    } else if status.active {
        (t!("firewall.active"), Tone::Success)
    } else {
        (t!("firewall.inactive"), Tone::Danger)
    };
    let mut actions = action_group();
    if status.available {
        if status.active {
            actions = actions.child(button_danger_outline(
                t!("firewall.guard_disable"),
                move || state.write_disabled(),
                move || {
                    state.confirm_dialog(
                        t!("firewall.guard_disable"),
                        t!("firewall.guard_disable_warning"),
                        t!("firewall.guard_confirm_disable"),
                        move || state.submit_guard(None),
                    )
                },
            ));
        }
        let edit = if status.active {
            t!("firewall.guard_edit")
        } else {
            t!("firewall.guard_enable")
        };
        let current = status.clone();
        actions = actions.child(button_primary_state(
            edit,
            move || state.write_disabled(),
            move || state.open(Dialog::GuardApply(GuardEditor::new(&current))),
        ));
    }
    let mut panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            action_group()
                .child(status_badge(t!("firewall.guard_title"), || Tone::Info))
                .child(status_badge(label, move || tone)),
            actions,
        ))
        .child(inline_alert(t!("firewall.guard_hint"), || Tone::Info));
    if !status.detail.is_empty() {
        panel = panel.child(inline_alert(status.detail.clone(), move || tone));
    }
    // 原生确认框已关闭时，写操作失败的原因直接显示在页内。
    panel = panel.child(dynamic(move || {
        if state.dialog.with(Option::is_none) {
            state.dialog_error.get().map(error_state)
        } else {
            None
        }
    }));
    if status.active {
        let ports = chip_group().children(status.ports.iter().map(|p| {
            let protocol = match p.protocol {
                Protocol::Tcp => "tcp",
                Protocol::Udp => "udp",
            };
            status_badge(format!("{}/{protocol}", p.port), || Tone::Info)
        }));
        let sources = if status.allowlist.is_empty() {
            view().child(
                chip_group().child(status_badge(t!("firewall.guard_block_all"), || {
                    Tone::Danger
                })),
            )
        } else {
            let sources = status.allowlist.join(", ");
            copyable(
                td_mono(sources.clone()),
                t!("firewall.guard_allowlist"),
                sources,
            )
        };
        panel = panel
            .child(section(t!("firewall.guard_ports"), None, ports))
            .child(section(t!("firewall.guard_allowlist"), None, sources));
    }
    panel
}

pub(super) fn editor(state: State, ed: GuardEditor) -> View {
    let field = move |hint, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v)).readonly(move || state.busy.get())
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(inline_alert(t!("firewall.guard_ports_hint"), || Tone::Info))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("firewall.guard_tcp"),
                    field(t!("firewall.guard_ports_example"), ed.tcp),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("firewall.guard_udp"),
                    field(t!("firewall.guard_ports_example"), ed.udp),
                    None,
                ))),
        )
        .child(field_group(
            t!("firewall.guard_allowlist"),
            field(t!("firewall.guard_allowlist_example"), ed.allowlist),
            Some(t!("firewall.guard_allowlist_hint")),
        ))
        .child(inline_alert(t!("firewall.guard_warning"), || Tone::Warning))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_prefills_both_protocols_and_requires_explicit_mode() {
        crate::with_page_owner(|| {
            let status: GuardStatus = serde_json::from_value(json!({
                "available":true,"active":true,
                "ports":[{"port":53,"protocol":"tcp"},{"port":53,"protocol":"udp"}],
                "allowlist":["192.0.2.1", "2001:db8::/64"], "detail":""
            }))
            .unwrap();
            let ed = GuardEditor::new(&status);
            assert_eq!(
                payload(Some(ed)).unwrap(),
                json!({
                    "enabled":true, "ports":status.ports, "allowlist":status.allowlist, "confirm":true
                })
            );
            ed.udp.set(" 1, 65535 ".into());
            ed.tcp.set(String::new());
            ed.allowlist.set(" ".into());
            assert_eq!(
                payload(Some(ed)).unwrap(),
                json!({
                    "enabled":true, "ports":[{"port":1,"protocol":"udp"},{"port":65535,"protocol":"udp"}],
                    "allowlist":[], "confirm":true
                })
            );
            assert_eq!(
                payload(None).unwrap(),
                json!({
                    "enabled":false, "ports":[], "allowlist":[], "confirm":true
                })
            );
        });
    }

    #[test]
    fn guard_rejects_invalid_entries_instead_of_dropping_them() {
        crate::with_page_owner(|| {
            let ed = GuardEditor {
                tcp: signal(String::new()),
                udp: signal(String::new()),
                allowlist: signal(String::new()),
            };
            for ports in ["", "0", "65536", "+53", "80:81", "443,", "53,053", "1,,2"] {
                ed.tcp.set(ports.into());
                assert!(payload(Some(ed)).is_err(), "{ports}");
            }
            ed.tcp.set("80".into());
            for source in ["*", ",", "192.0.2.1,", "192.0.2.1/33", "::/129", "host"] {
                ed.allowlist.set(source.into());
                assert!(payload(Some(ed)).is_err(), "{source}");
            }
        });
    }
}
