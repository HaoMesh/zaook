//! 独立防火墙页面。刷新只读取系统状态，重载与启停都需要明确确认。
use std::{net::IpAddr, rc::Rc};

use nsh_base::{SelectEntry, SelectItem, select, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    icons::{Icon, ui_icon},
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
        field_group, icon_button, icon_button_danger, inline_alert, modal_frame, status_badge,
        text_field,
    },
    ui_layout::{
        SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid, loading_state,
        page_shell, table_head, table_panel, table_row, td, td_muted, th, toolbar,
    },
};

const API: &str = "/api/v1/firewalls";

#[derive(Deserialize, PartialEq)]
struct Status {
    backend: String,
    available: bool,
    active: bool,
    rules: Vec<Rule>,
}

#[derive(Deserialize, PartialEq)]
struct Rule {
    id: String,
    action: String,
    protocol: String,
    port: String,
    source: String,
    comment: String,
}

impl Rule {
    fn action(&self) -> (String, Tone) {
        match self.action.as_str() {
            "allow" => (t!("firewall.allow"), Tone::Success),
            "deny" | "reject" => (t!("firewall.deny"), Tone::Danger),
            "limit" => (t!("firewall.limit"), Tone::Warning),
            _ => (t!("common.unknown"), Tone::Muted),
        }
    }

    fn source(&self) -> String {
        match self.source.as_str() {
            "Anywhere" | "*" | "" => t!("firewall.any"),
            "Anywhere (v6)" => t!("firewall.any_v6"),
            s => s.to_owned(),
        }
    }

    fn destination(&self) -> String {
        if let Some(service) = self.id.strip_prefix("service:") {
            t!("firewall.service", name = service)
        } else if self.port.is_empty() {
            t!("common.unknown")
        } else {
            self.port.clone()
        }
    }
}

fn valid_port(value: &str) -> bool {
    let number = |s: &str| {
        s.parse::<u16>()
            .ok()
            .filter(|&n| n > 0 && s.bytes().all(|b| b.is_ascii_digit()))
    };
    match value.split_once(':') {
        Some((start, end)) => matches!((number(start), number(end)), (Some(a), Some(b)) if a <= b),
        None => number(value).is_some(),
    }
}

fn valid_source(value: &str) -> bool {
    if matches!(value, "" | "*") {
        return true;
    }
    let (address, prefix) = value
        .split_once('/')
        .map_or((value, None), |(a, p)| (a, Some(p)));
    let Ok(ip) = address.parse::<IpAddr>() else {
        return false;
    };
    value.len() <= 64
        && prefix.is_none_or(|s| {
            s.bytes().all(|b| b.is_ascii_digit())
                && s.parse::<u8>()
                    .is_ok_and(|n| n <= if ip.is_ipv4() { 32 } else { 128 })
        })
}

#[derive(Clone, Copy, PartialEq)]
struct Editor {
    action: Signal<SharedString>,
    protocol: Signal<SharedString>,
    port: Signal<String>,
    source: Signal<String>,
    comment: Signal<String>,
}

impl Editor {
    fn new() -> Self {
        Self {
            action: signal("allow".into()),
            protocol: signal("tcp".into()),
            port: signal(String::new()),
            source: signal(String::new()),
            comment: signal(String::new()),
        }
    }

    fn payload(self) -> Result<Value, String> {
        let port = self.port.get_untracked();
        let source = self.source.get_untracked();
        let comment = self.comment.get_untracked();
        if !valid_port(port.trim()) {
            return Err(t!("firewall.invalid_port"));
        }
        if !valid_source(source.trim()) {
            return Err(t!("firewall.invalid_source"));
        }
        if comment.contains(char::is_control) || comment.trim().chars().count() > 64 {
            return Err(t!("firewall.invalid_comment"));
        }
        Ok(json!({
            "action": self.action.get_untracked().as_ref(),
            "protocol": self.protocol.get_untracked().as_ref(),
            "port": port.trim(),
            "source": source.trim(),
            "comment": comment.trim(),
        }))
    }
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Add(Editor),
    Delete { id: String, description: String },
    Toggle(bool),
    Reload,
}

#[derive(Clone, Copy)]
struct State {
    status: Signal<Option<Rc<Status>>>,
    loading: Signal<bool>,
    busy: Signal<bool>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
    dialog: Signal<Option<Dialog>>,
    dialog_error: Signal<Option<SharedString>>,
}

fn read_only() -> bool {
    crate::auth_signals()
        .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
}

impl State {
    fn new() -> Self {
        Self {
            status: signal(None),
            loading: signal(false),
            busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            dialog_error: signal(None),
        }
    }

    fn disabled(self) -> bool {
        self.busy.get()
            || self.loading.get()
            || read_only()
            || self
                .status
                .with(|s| s.as_ref().is_none_or(|s| !s.available))
    }

    fn load(self) {
        self.loading.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            match crate::api_get_authed::<Status>(API).await {
                Ok(data) => self.status.set(Some(Rc::new(data))),
                Err(e) => {
                    self.status.set(None);
                    self.error.set(Some(e.into()));
                }
            }
            self.loading.set(false);
        });
    }

    fn open(self, dialog: Dialog) {
        self.dialog_error.set(None);
        self.notice.set(None);
        self.dialog.set(Some(dialog));
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.dialog.set(None);
        }
    }

    fn submit(self) {
        if self.disabled() {
            return;
        }
        let Some(dialog) = self.dialog.get_untracked() else {
            return;
        };
        let (method, path, body, notice) = match dialog {
            Dialog::Add(ed) => {
                let body = match ed.payload() {
                    Ok(data) => data,
                    Err(e) => {
                        self.dialog_error.set(Some(e.into()));
                        return;
                    }
                };
                (
                    "POST",
                    format!("{API}/rules"),
                    Some(body),
                    t!("firewall.added"),
                )
            }
            Dialog::Delete { id, .. } => {
                let segment = crate::encode_segment(&id);
                (
                    "DELETE",
                    format!("{API}/rules/{segment}"),
                    None,
                    t!("firewall.deleted"),
                )
            }
            Dialog::Toggle(enabled) => (
                "POST",
                format!("{API}/toggle"),
                Some(json!({"enabled":enabled})),
                t!("firewall.toggled"),
            ),
            Dialog::Reload => (
                "POST",
                format!("{API}/reload"),
                None,
                t!("firewall.reloaded"),
            ),
        };
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let result = crate::api_request::<Status>(
                method,
                &path,
                body.as_ref(),
                crate::session_token().as_deref(),
                crate::session_csrf().as_deref(),
            )
            .await;
            self.busy.set(false);
            match result {
                Ok(data) => {
                    if data.available {
                        self.notice.set(Some(notice.into()));
                    }
                    self.status.set(Some(Rc::new(data)));
                    self.close();
                }
                Err(e) => self.dialog_error.set(Some(e.into())),
            }
        });
    }
}

pub fn firewall_page() -> impl IntoElement {
    let state = State::new();
    state.load();
    page_view(state)
}

fn page_view(state: State) -> View {
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            dynamic(move || state.status.get().map(|status| badges(&status))),
            action_group()
                .max_w_full()
                .child(icon_button(
                    Icon::Refresh,
                    t!("common.refresh"),
                    || false,
                    move || state.busy.get() || state.loading.get(),
                    move || state.load(),
                ))
                .child(button_secondary_state(
                    t!("firewall.reload"),
                    move || state.disabled() || !active(state),
                    move || state.open(Dialog::Reload),
                ))
                .child(button_secondary_state(
                    move || {
                        if active(state) {
                            t!("firewall.disable")
                        } else {
                            t!("firewall.enable")
                        }
                    },
                    move || state.disabled(),
                    move || state.open(Dialog::Toggle(!active(state))),
                ))
                .child(button_primary_state(
                    t!("firewall.add"),
                    move || {
                        state.disabled()
                            || state.status.with(|s| {
                                s.as_ref()
                                    .is_some_and(|s| s.backend == "firewalld" && !s.active)
                            })
                    },
                    move || state.open(Dialog::Add(Editor::new())),
                )),
        ))
        .child(dynamic(move || state.error.get().map(error_state)))
        .child(dynamic(move || {
            state
                .notice
                .get()
                .map(|msg| inline_alert(msg, || Tone::Success))
        }))
        .child(
            table_panel()
                .child(when(|| window().width.0 >= 680.0, header))
                .child(dynamic(move || rows(state))),
        );
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| modal(state, dialog))
        }))
}

fn active(state: State) -> bool {
    state.status.with(|s| s.as_ref().is_some_and(|s| s.active))
}

fn badges(status: &Status) -> View {
    let name = match status.backend.as_str() {
        "ufw" => t!("firewall.ufw"),
        "firewalld" => t!("firewall.firewalld"),
        _ => t!("firewall.none"),
    };
    let (label, tone) = if !status.available {
        (t!("firewall.unavailable"), Tone::Warning)
    } else if status.active {
        (t!("firewall.active"), Tone::Success)
    } else {
        (t!("firewall.inactive"), Tone::Muted)
    };
    action_group()
        .child(status_badge(name, || Tone::Info))
        .child(status_badge(label, move || tone))
}

fn fixed(width: f32) -> View {
    view().w(px(width)).flex_none()
}

fn col() -> View {
    view().flex_1().min_w(px(0.0)).flex_col()
}

fn header() -> View {
    table_head()
        .child(fixed(76.0).child(th(t!("firewall.action"))))
        .child(fixed(62.0).child(th(t!("firewall.protocol"))))
        .child(col().child(th(t!("firewall.port"))))
        .child(col().child(th(t!("firewall.source"))))
        .child(col().child(th(t!("firewall.comment"))))
        .child(fixed(48.0).justify_end().child(th(t!("firewall.actions"))))
}

fn rows(state: State) -> View {
    if state.loading.get() {
        return loading_state(t!("firewall.loading"));
    }
    let Some(status) = state.status.get() else {
        return view();
    };
    if !status.available {
        return empty_state(t!("firewall.none"), Some(t!("firewall.no_backend")), None);
    }
    if !status.active {
        let hint = if status.backend == "ufw" {
            t!("firewall.ufw_inactive")
        } else {
            t!("firewall.firewalld_inactive")
        };
        return empty_state(t!("firewall.inactive"), Some(hint), None);
    }
    if status.rules.is_empty() {
        return empty_state(t!("firewall.empty"), Some(t!("firewall.empty_hint")), None);
    }
    let narrow = window().width.0 < 680.0;
    view()
        .w_full()
        .flex_col()
        .children(status.rules.iter().map(|rule| row(state, rule, narrow)))
}

fn row(state: State, rule: &Rule, narrow: bool) -> View {
    let (label, tone) = rule.action();
    let protocol = if rule.protocol.is_empty() {
        t!("common.unknown")
    } else {
        rule.protocol.to_ascii_uppercase()
    };
    let destination = rule.destination();
    let source = rule.source();
    let comment = if rule.comment.is_empty() {
        t!("common.unknown")
    } else {
        rule.comment.clone()
    };
    let id = rule.id.clone();
    let missing = id.is_empty();
    let description = format!("{id} · {label} · {protocol} · {destination} · {source} · {comment}");
    let delete = fixed(48.0).justify_end().child(icon_button_danger(
        Icon::Trash2,
        t!("firewall.delete"),
        move || missing || state.disabled(),
        move || {
            state.open(Dialog::Delete {
                id: id.clone(),
                description: description.clone(),
            })
        },
    ));
    let badge = status_badge(label, move || tone);
    if narrow {
        return table_row()
            .flex_wrap()
            .child(
                col()
                    .min_w(px(120.0))
                    .gap(px(4.0))
                    .child(
                        action_group()
                            .child(badge)
                            .child(td(protocol))
                            .child(td(destination)),
                    )
                    .child(td_muted(source))
                    .child(td_muted(comment)),
            )
            .child(delete);
    }
    table_row()
        .child(fixed(76.0).child(badge))
        .child(fixed(62.0).child(td(protocol)))
        .child(col().child(td(destination)))
        .child(col().child(td_muted(source)))
        .child(col().child(td_muted(comment)))
        .child(delete)
}

fn choice(
    state: State,
    label: String,
    value: Signal<SharedString>,
    options: [(&'static str, String); 2],
) -> View {
    let items = options
        .iter()
        .map(|(key, title)| SelectItem::new(*key, title.clone()))
        .collect::<Vec<_>>();
    let trigger = view()
        .w_full()
        .h(px(32.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_between()
        .bg(move || theme().background)
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .child(td(move || {
            let index = usize::from(value.get().as_ref() == options[1].0);
            options[index].1.clone()
        }))
        .child(ui_icon(Icon::ChevronDown, 15.0).text_color(move || theme().muted_foreground));
    field_group(
        label.clone(),
        select()
            .w_full()
            .items(items)
            .value(move || Some(value.get()))
            .accessibility_label(label)
            .disabled(move || state.busy.get())
            .trigger(trigger)
            .render_item(|item: &SelectEntry| {
                view()
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .items_center()
                    .bg(move || theme().card)
                    .hover(|s| s.bg(move || theme().accent))
                    .child(td(item.title.clone()))
            })
            .on_change(move |v: &Option<SharedString>| {
                if let Some(v) = v {
                    value.set(v.clone());
                }
            }),
        None,
    )
}

fn editor(state: State, ed: Editor) -> View {
    let input = move |hint, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v))
            .readonly(move || state.busy.get())
            .on_submit(move |_: &str| state.submit())
    };
    let comment_hint = if state
        .status
        .with(|s| s.as_ref().is_some_and(|s| s.backend == "firewalld"))
    {
        t!("firewall.audit_only")
    } else {
        t!("firewall.comment_hint")
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            form_grid()
                .child(form_cell(choice(
                    state,
                    t!("firewall.action"),
                    ed.action,
                    [
                        ("allow", t!("firewall.allow")),
                        ("deny", t!("firewall.deny")),
                    ],
                )))
                .child(form_cell(choice(
                    state,
                    t!("firewall.protocol"),
                    ed.protocol,
                    [("tcp", t!("firewall.tcp")), ("udp", t!("firewall.udp"))],
                ))),
        )
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("firewall.port"),
                    input(t!("firewall.port_example"), ed.port),
                    Some(t!("firewall.port_hint")),
                )))
                .child(form_cell(field_group(
                    t!("firewall.source"),
                    input(t!("firewall.source_example"), ed.source),
                    Some(t!("firewall.source_hint")),
                ))),
        )
        .child(field_group(
            t!("firewall.comment"),
            input(t!("firewall.comment_example"), ed.comment),
            Some(comment_hint),
        ))
}

fn modal(state: State, dialog: Dialog) -> impl IntoElement {
    let close = Rc::new(move || state.close());
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP));
    let (title, submit, width, danger) = match dialog {
        Dialog::Add(ed) => {
            body = body.child(editor(state, ed));
            (t!("firewall.add"), t!("firewall.save"), 600.0, false)
        }
        Dialog::Delete { description, .. } => {
            body = body
                .child(inline_alert(t!("firewall.delete_warning"), || {
                    Tone::Warning
                }))
                .child(
                    text(description)
                        .text_size(px(13.0))
                        .text_color(move || theme().foreground),
                );
            (
                t!("firewall.delete"),
                t!("firewall.confirm_delete"),
                480.0,
                true,
            )
        }
        Dialog::Toggle(enabled) => {
            let (label, warning) = if enabled {
                (t!("firewall.enable"), t!("firewall.enable_warning"))
            } else {
                (t!("firewall.disable"), t!("firewall.disable_warning"))
            };
            body = body.child(inline_alert(warning, || Tone::Warning));
            (label.clone(), label, 480.0, true)
        }
        Dialog::Reload => {
            body = body.child(inline_alert(t!("firewall.reload_warning"), || {
                Tone::Warning
            }));
            (t!("firewall.reload"), t!("firewall.reload"), 480.0, false)
        }
    };
    body = body.child(dynamic(move || state.dialog_error.get().map(error_state)));
    let disabled = move || state.busy.get();
    let label = move || {
        if state.busy.get() {
            t!("firewall.submitting")
        } else {
            submit.clone()
        }
    };
    let press = move || state.submit();
    let confirm = if danger {
        button_danger_outline(label, disabled, press)
    } else {
        button_primary_state(label, disabled, press)
    };
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            t!("common.cancel"),
            disabled,
            move || state.close(),
        ))
        .child(confirm);
    modal_frame(ModalFrame::new(title, width, close, body).footer(footer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[test]
    fn editor_validates_and_trims_payload_before_submit() {
        crate::with_page_owner(|| {
            let ed = Editor::new();
            for port in [
                "", "0", "+1", "65536", "1:0", "2:1", "1:65536", "1:2:3", "22,80",
            ] {
                ed.port.set(port.into());
                assert!(ed.payload().is_err());
            }
            for port in ["1", "65535", "80:80", " 8000:9000 "] {
                ed.port.set(port.into());
                assert!(ed.payload().is_ok());
            }
            for source in ["host", "127.0.0.1/33", "::/129", "10.0.0.1/+1", "*/0"] {
                ed.source.set(source.into());
                assert!(ed.payload().is_err());
            }
            for source in [
                "*",
                "0.0.0.0/0",
                "10.0.0.1/32",
                "::1/128",
                " 2001:db8::/64 ",
            ] {
                ed.source.set(source.into());
                assert!(ed.payload().is_ok());
            }
            ed.action.set("deny".into());
            ed.protocol.set("udp".into());
            ed.comment.set(" 测试 ".into());
            assert_eq!(
                ed.payload().unwrap(),
                json!({"action":"deny","protocol":"udp","port":"8000:9000","source":"2001:db8::/64","comment":"测试"})
            );
            ed.comment.set("界".repeat(64));
            assert!(ed.payload().is_ok());
            ed.comment.set("界".repeat(65));
            assert!(ed.payload().is_err());
            ed.comment.set("test\n".into());
            assert!(ed.payload().is_err());
        });
    }

    #[component]
    fn FirewallSurface() -> impl IntoElement {
        let state = State::new();
        state.status.set(Some(Rc::new(Status {
            backend: "ufw".into(),
            available: true,
            active: true,
            rules: vec![Rule {
                id: "7".into(),
                action: "allow".into(),
                protocol: "tcp".into(),
                port: "443".into(),
                source: "10.0.0.0/8".into(),
                comment: "Private HTTPS".into(),
            }],
        })));
        page_view(state)
    }

    #[test]
    fn rendered_rules_and_editor_work_at_desktop_and_mobile_widths() {
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<FirewallSurface>(|| ()));
            let mut mounted = core.commit().unwrap().items;
            let has = |items: &[MountItem], key: &str| {
                items.iter().any(
                    |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
                )
            };
            for label in [
                "TCP",
                "443",
                "10.0.0.0/8",
                "Private HTTPS",
                "firewall.disable",
            ] {
                assert!(has(&mounted, label), "missing {label}");
            }
            for (button, expected) in [
                ("firewall.add", "firewall.source_hint"),
                ("firewall.save", "firewall.invalid_port"),
            ] {
                let mut node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Text { id, text, .. } if text.text.ends_with(button) => {
                            Some(*id)
                        }
                        _ => None,
                    })
                    .unwrap();
                while !core.listens(node, EventKind::Press) {
                    node = mounted
                        .iter()
                        .rev()
                        .find_map(|item| match item {
                            MountItem::Insert { parent, child, .. } if *child == node => {
                                Some(*parent)
                            }
                            _ => None,
                        })
                        .unwrap();
                }
                core.component_event(node, EventKind::Press, &EventPayload::None);
                let changes = core.commit().unwrap().items;
                assert!(has(&changes, expected), "missing {expected}");
                mounted.extend(changes);
            }
        }
    }
}
