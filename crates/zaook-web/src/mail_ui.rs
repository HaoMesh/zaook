//! 邮局管理页：Postfix / Dovecot 虚拟域名与邮箱的增删改。
//!
//! 布局遵循 `docs/ui-spec.md`：`page_shell` + `toolbar` + 双表格 + `modal_frame`。

use std::rc::Rc;

use nsh_base::{alert_dialog, table, table_body, table_cell, table_head, table_header, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hub_ui::copyable_value;
use crate::icons::Icon;
use crate::ui::{
    ModalFrame, Tone, button_primary_state, button_secondary_state, field_group, icon_button,
    icon_button_danger, inline_alert, modal_frame, password_field, status_badge, text_field,
};
use crate::ui_layout::{
    ModuleTab, SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid,
    loading_state, module_tabs, page_shell, table_panel, td, td_muted, text_tooltip, th, toolbar,
};
use crate::website_ui::feedback::{chip_group, data_row, head_row, pick_chip, toggle_chip};

mod aggregator;
mod attachment_picker;

const API: &str = "/api/v1/mail";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailSubpage {
    Inbox,
    Drafts,
    Outbox,
    Sent,
    Trash,
    Accounts,
    Local,
}

pub fn mail_subpage(sub: MailSubpage) -> impl IntoElement {
    match sub {
        MailSubpage::Inbox => aggregator::mailbox_page("inbox"),
        MailSubpage::Drafts => aggregator::drafts_page(),
        MailSubpage::Outbox => aggregator::outbox_page(),
        MailSubpage::Sent => aggregator::mailbox_page("sent"),
        MailSubpage::Trash => aggregator::mailbox_page("trash"),
        MailSubpage::Accounts => aggregator::accounts_page(),
        MailSubpage::Local => local_page(),
    }
}

fn local_page() -> View {
    let state = MailState::new();
    state.load();
    page_view(state)
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct ComponentStatus {
    available: bool,
    version: String,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct MailStatus {
    openssl: ComponentStatus,
    postfix: ComponentStatus,
    dovecot: ComponentStatus,
    mail_dir: String,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct MailDomain {
    id: i64,
    domain: String,
    enabled: bool,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Mailbox {
    id: i64,
    domain_id: i64,
    domain: String,
    local_part: String,
    quota_mb: i64,
    enabled: bool,
}

impl Mailbox {
    fn address(&self) -> String {
        format!("{}@{}", self.local_part, self.domain)
    }
}

#[derive(Deserialize)]
struct MailList {
    status: MailStatus,
    domains: Vec<MailDomain>,
    mailboxes: Vec<Mailbox>,
}

type Message = Signal<Option<SharedString>>;

fn read_only() -> bool {
    crate::auth_signals().is_some_and(|auth| {
        auth.permissions
            .with(|perms| !perms.iter().any(|p| p == "*" || p == "mail.manage"))
    })
}

fn valid_domain(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 || !value.contains('.') {
        return false;
    }
    if value.starts_with('.') || value.ends_with('.') || value.contains("..") {
        return false;
    }
    value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn valid_local_part(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=64).contains(&bytes.len())
        && !value.starts_with('.')
        && !value.ends_with('.')
        && !value.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

fn valid_password(value: &str) -> bool {
    let len = value.chars().count();
    (8..=128).contains(&len) && !value.chars().any(char::is_control)
}

#[derive(Clone, Copy, PartialEq)]
struct DomainEditor {
    id: Option<i64>,
    domain: Signal<String>,
    enabled: Signal<bool>,
    error: Message,
}

impl DomainEditor {
    fn new(item: Option<&MailDomain>) -> Self {
        Self {
            id: item.map(|it| it.id),
            domain: signal(item.map(|it| it.domain.clone()).unwrap_or_default()),
            enabled: signal(item.map(|it| it.enabled).unwrap_or(true)),
            error: signal(None),
        }
    }

    fn payload(self) -> Result<Value, String> {
        let domain = self.domain.get_untracked().trim().to_ascii_lowercase();
        if !valid_domain(&domain) {
            return Err(nsh_core::t!("mail.err_domain"));
        }
        Ok(json!({"domain": domain, "enabled": self.enabled.get_untracked()}))
    }
}

#[derive(Clone, Copy, PartialEq)]
struct MailboxEditor {
    id: Option<i64>,
    domain_id: Signal<i64>,
    local_part: Signal<String>,
    password: Signal<String>,
    has_password: bool,
    quota: Signal<String>,
    enabled: Signal<bool>,
    error: Message,
}

impl MailboxEditor {
    fn new(item: Option<&Mailbox>, default_domain: Option<i64>) -> Self {
        Self {
            id: item.map(|it| it.id),
            domain_id: signal(item.map(|it| it.domain_id).or(default_domain).unwrap_or(0)),
            local_part: signal(item.map(|it| it.local_part.clone()).unwrap_or_default()),
            password: signal(String::new()),
            has_password: item.is_some(),
            quota: signal(
                item.map(|it| it.quota_mb.to_string())
                    .unwrap_or_else(|| "1024".to_string()),
            ),
            enabled: signal(item.map(|it| it.enabled).unwrap_or(true)),
            error: signal(None),
        }
    }

    fn payload(self) -> Result<Value, String> {
        let domain_id = self.domain_id.get_untracked();
        if domain_id <= 0 {
            return Err(nsh_core::t!("mail.err_domain_required"));
        }
        let local_part = self.local_part.get_untracked().trim().to_ascii_lowercase();
        if !valid_local_part(&local_part) {
            return Err(nsh_core::t!("mail.err_local_part"));
        }
        let password = self.password.get_untracked();
        if self.id.is_none() && password.is_empty() {
            return Err(nsh_core::t!("mail.err_password"));
        }
        if !password.is_empty() && !valid_password(&password) {
            return Err(nsh_core::t!("mail.err_password"));
        }
        let raw_quota = self.quota.get_untracked();
        let quota_mb = if raw_quota.trim().is_empty() {
            1024
        } else {
            raw_quota
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|q| {
                    (1..=1_048_576).contains(q) && raw_quota.bytes().all(|b| b.is_ascii_digit())
                })
                .ok_or_else(|| nsh_core::t!("mail.err_quota"))?
        };
        Ok(json!({
            "domain_id": domain_id,
            "local_part": local_part,
            "password": password,
            "quota_mb": quota_mb,
            "enabled": self.enabled.get_untracked(),
        }))
    }
}

#[derive(Clone, PartialEq)]
enum DeleteTarget {
    Domain(i64, String),
    Mailbox(i64, String),
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Domain(DomainEditor),
    Mailbox(MailboxEditor),
}

#[derive(Clone, Copy)]
struct MailState {
    domains: Signal<Vec<MailDomain>>,
    mailboxes: Signal<Vec<Mailbox>>,
    status: Signal<Option<MailStatus>>,
    loading: Signal<bool>,
    busy: Signal<bool>,
    error: Message,
    notice: Message,
    dialog: Signal<Option<Dialog>>,
    confirm: Signal<Option<DialogCloser>>,
    confirm_seq: Signal<u64>,
}

impl MailState {
    fn new() -> Self {
        Self {
            domains: signal(Vec::new()),
            mailboxes: signal(Vec::new()),
            status: signal(None),
            loading: signal(false),
            busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            confirm: signal_with(None, SignalEquals::Never),
            confirm_seq: signal(0),
        }
    }

    fn drop_confirm(self) {
        if let Some(closer) = self.confirm.get_untracked() {
            self.confirm.set(None);
            self.confirm_seq.set(self.confirm_seq.get_untracked() + 1);
            closer.close();
        }
    }

    fn load(self) {
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<MailList>(API).await {
                Ok(data) => {
                    self.status.set(Some(data.status));
                    self.domains.set(data.domains);
                    self.mailboxes.set(data.mailboxes);
                }
                Err(e) => self.error.set(Some(e.into())),
            }
            self.loading.set(false);
        });
    }

    fn edit_domain(self, item: Option<&MailDomain>) {
        self.notice.set(None);
        self.dialog
            .set(Some(Dialog::Domain(DomainEditor::new(item))));
    }

    fn edit_mailbox(self, item: Option<&Mailbox>) {
        self.notice.set(None);
        let default_domain = self.domains.get_untracked().first().map(|domain| domain.id);
        self.dialog.set(Some(Dialog::Mailbox(MailboxEditor::new(
            item,
            default_domain,
        ))));
    }

    fn submit_domain(self, ed: DomainEditor) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        ed.error.set(None);
        self.busy.set(true);
        spawn(async move {
            let result = match ed.id {
                Some(id) => {
                    crate::api_put_authed::<Value>(&format!("{API}/domains/{id}"), &body).await
                }
                None => crate::api_post_authed::<Value>(&format!("{API}/domains"), &body).await,
            };
            self.busy.set(false);
            match result {
                Ok(_) => {
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(if ed.id.is_some() {
                        nsh_core::t!("mail.domain_updated")
                    } else {
                        nsh_core::t!("mail.domain_created")
                    })));
                    self.load();
                }
                Err(e) => ed.error.set(Some(e.into())),
            }
        });
    }

    fn submit_mailbox(self, ed: MailboxEditor) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        ed.error.set(None);
        self.busy.set(true);
        spawn(async move {
            let result = match ed.id {
                Some(id) => {
                    crate::api_put_authed::<Value>(&format!("{API}/mailboxes/{id}"), &body).await
                }
                None => crate::api_post_authed::<Value>(&format!("{API}/mailboxes"), &body).await,
            };
            self.busy.set(false);
            match result {
                Ok(_) => {
                    ed.password.set(String::new());
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(if ed.id.is_some() {
                        nsh_core::t!("mail.mailbox_updated")
                    } else {
                        nsh_core::t!("mail.mailbox_created")
                    })));
                    self.load();
                }
                Err(e) => ed.error.set(Some(e.into())),
            }
        });
    }

    fn confirm_delete(self, target: DeleteTarget) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        self.busy.set(true);
        self.notice.set(None);
        self.error.set(None);
        spawn(async move {
            let (path, kind) = match &target {
                DeleteTarget::Domain(id, _) => (format!("{API}/domains/{id}"), 0),
                DeleteTarget::Mailbox(id, _) => (format!("{API}/mailboxes/{id}"), 1),
            };
            let result = crate::api_delete_ok_authed(&path).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(match kind {
                        0 => nsh_core::t!("mail.domain_deleted"),
                        _ => nsh_core::t!("mail.mailbox_deleted"),
                    })));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }
}

/// 删除域名 / 邮箱的原生确认弹窗：只有明确选择删除才发请求。
fn delete_confirmation(state: MailState, target: DeleteTarget) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.drop_confirm();
    let (title, desc, kind_label) = match &target {
        DeleteTarget::Domain(_, name) => (
            nsh_core::t!("mail.delete_domain_title"),
            nsh_core::t!("mail.delete_domain_desc", name = name.clone()),
            nsh_core::t!("mail.domain"),
        ),
        DeleteTarget::Mailbox(_, name) => (
            nsh_core::t!("mail.delete_mailbox_title"),
            nsh_core::t!("mail.delete_mailbox_desc", name = name.clone()),
            nsh_core::t!("mail.mailboxes_title"),
        ),
    };
    let details = format!(
        "{kind_label}\n{desc}\n{}",
        nsh_core::t!("platform3_mail_delete_warning")
    );
    state.error.set(None);
    state.notice.set(None);
    let shown = alert_dialog()
        .title(title)
        .description(details)
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .destructive("delete", nsh_core::t!("common.delete"))
        .close_on_escape(true)
        .show();
    let Some(closer) = shown.closer() else {
        return;
    };
    let seq = state.confirm_seq.get_untracked() + 1;
    state.confirm_seq.set(seq);
    state.confirm.set(Some(closer));
    spawn(async move {
        let reply = shown.await;
        if state.confirm_seq.get_untracked() != seq {
            return;
        }
        state.confirm.set(None);
        if reply.is_ok_and(|answer| answer.action.as_deref() == Some("delete")) {
            state.confirm_delete(target);
        }
    });
}

fn page_view(state: MailState) -> View {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body_view(state)))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| match dialog {
                Dialog::Domain(ed) => domain_modal(state, ed).into_element(),
                Dialog::Mailbox(ed) => mailbox_modal(state, ed).into_element(),
            })
        }))
}

fn alerts(error: Message, notice: Message) -> impl IntoElement {
    crate::command_ui::bridge_plain(notice, crate::ui::Tone::Success);
    dynamic(move || error.get().map(error_state))
}

fn component_badge(name: String, info: ComponentStatus) -> View {
    if info.available {
        let version = info
            .version
            .split('(')
            .next()
            .unwrap_or(&info.version)
            .trim();
        let label = if version.is_empty() {
            nsh_core::t!("mail.available", name = name)
        } else if version.starts_with(&name) {
            version.to_string()
        } else {
            format!("{name} {version}")
        };
        status_badge(label, || Tone::Success)
    } else {
        status_badge(nsh_core::t!("mail.unavailable", name = name), || {
            Tone::Danger
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum LocalMailTab {
    Domains,
    Mailboxes,
}

fn domains_table(state: MailState, wide: Signal<bool>) -> View {
    table_panel().child(
        table()
            .w_full()
            .min_w(px(0.0))
            .accessibility_label(nsh_core::t!("mail.domains_title"))
            .child(when(
                move || wide.get(),
                || {
                    table_header().child(
                        head_row()
                            .child(
                                table_head()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(th(nsh_core::t!("mail.domain"))),
                            )
                            .child(
                                table_head()
                                    .w(px(84.0))
                                    .flex_none()
                                    .child(th(nsh_core::t!("mail.status"))),
                            )
                            .child(
                                table_head()
                                    .w(px(84.0))
                                    .flex_none()
                                    .child(th(nsh_core::t!("mail.mailboxes_count"))),
                            )
                            .child(
                                table_head()
                                    .w(px(110.0))
                                    .flex_none()
                                    .justify_end()
                                    .child(th(nsh_core::t!("mail.actions"))),
                            ),
                    )
                },
            ))
            .child(dynamic(move || {
                if state.loading.get() {
                    return loading_state(nsh_core::t!("mail.loading")).into_element();
                }
                state.domains.with(|items| {
                    if items.is_empty() {
                        if state.error.get().is_some() {
                            return view().into_element();
                        }
                        let action = (!read_only()).then(|| {
                            button_secondary_state(
                                nsh_core::t!("mail.create_domain"),
                                move || state.loading.get() || state.busy.get() || read_only(),
                                move || state.edit_domain(None),
                            )
                            .into_element()
                        });
                        return empty_state(
                            nsh_core::t!("mail.empty_domains"),
                            Some(nsh_core::t!("mail.empty_domains_desc")),
                            action,
                        )
                        .into_element();
                    }
                    let counts: Vec<i64> = items
                        .iter()
                        .map(|domain| {
                            state.mailboxes.with(|boxes| {
                                boxes.iter().filter(|m| m.domain_id == domain.id).count() as i64
                            })
                        })
                        .collect();
                    table_body()
                        .children(
                            items.iter().zip(counts).map(|(domain, count)| {
                                domain_row(state, domain, count, wide.get())
                            }),
                        )
                        .into_element()
                })
            })),
    )
}

fn mailboxes_table(state: MailState, wide: Signal<bool>) -> View {
    table_panel().child(
        table()
            .w_full()
            .min_w(px(0.0))
            .accessibility_label(nsh_core::t!("mail.mailboxes_title"))
            .child(when(
                move || wide.get(),
                || {
                    table_header().child(
                        head_row()
                            .child(
                                table_head()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(th(nsh_core::t!("mail.address"))),
                            )
                            .child(
                                table_head()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(th(nsh_core::t!("mail.domain"))),
                            )
                            .child(
                                table_head()
                                    .w(px(110.0))
                                    .flex_none()
                                    .child(th(nsh_core::t!("mail.quota"))),
                            )
                            .child(
                                table_head()
                                    .w(px(84.0))
                                    .flex_none()
                                    .child(th(nsh_core::t!("mail.status"))),
                            )
                            .child(
                                table_head()
                                    .w(px(110.0))
                                    .flex_none()
                                    .justify_end()
                                    .child(th(nsh_core::t!("mail.actions"))),
                            ),
                    )
                },
            ))
            .child(dynamic(move || {
                if state.loading.get() {
                    return loading_state(nsh_core::t!("mail.loading")).into_element();
                }
                state.mailboxes.with(|items| {
                    if items.is_empty() {
                        if state.error.get().is_some() {
                            return view().into_element();
                        }
                        let action = (!read_only()).then(|| {
                            button_secondary_state(
                                nsh_core::t!("mail.create_mailbox"),
                                move || {
                                    state.loading.get()
                                        || state.busy.get()
                                        || read_only()
                                        || state.domains.with(Vec::is_empty)
                                },
                                move || state.edit_mailbox(None),
                            )
                            .into_element()
                        });
                        return empty_state(
                            nsh_core::t!("mail.empty_mailboxes"),
                            Some(nsh_core::t!("mail.empty_mailboxes_desc")),
                            action,
                        )
                        .into_element();
                    }
                    table_body()
                        .children(
                            items
                                .iter()
                                .map(|item| mailbox_row(state, item, wide.get())),
                        )
                        .into_element()
                })
            })),
    )
}

fn body_view(state: MailState) -> View {
    let wide = signal(false);
    let tab = signal(LocalMailTab::Domains);
    let panel_ref = element_ref();
    let disabled = move || state.loading.get() || state.busy.get() || read_only();
    let no_domains = move || state.domains.with(|items| items.is_empty());
    let status = dynamic(move || {
        state.status.get().map(|s| {
            action_group()
                .max_w_full()
                .child(component_badge("OpenSSL".into(), s.openssl))
                .child(component_badge("Postfix".into(), s.postfix))
                .child(component_badge("Dovecot".into(), s.dovecot))
        })
    });
    let summary = dynamic(move || {
        if state.loading.get() && state.status.get().is_none() {
            return view().child(status_badge(nsh_core::t!("mail.loading"), || Tone::Info));
        }
        let domains = state.domains.with(Vec::len);
        let mailboxes = state.mailboxes.with(Vec::len);
        view()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(
                format!("{} {}", nsh_core::t!("mail.domains_title"), domains),
                || Tone::Info,
            ))
            .child(status_badge(
                format!("{} {}", nsh_core::t!("mail.mailboxes_title"), mailboxes),
                || Tone::Info,
            ))
    });
    let tab_bar = module_tabs(
        nsh_core::t!("mail.local_tabs"),
        panel_ref,
        [
            ModuleTab::new(LocalMailTab::Domains, nsh_core::t!("mail.virtual_domains"))
                .badge(move || state.domains.with(Vec::len)),
            ModuleTab::new(
                LocalMailTab::Mailboxes,
                nsh_core::t!("mail.local_mailboxes"),
            )
            .badge(move || state.mailboxes.with(Vec::len)),
        ],
        move || Some(tab.get()),
        move |next| tab.set(next),
    );

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .on_layout(move |bounds: &Bounds<Points>| {
            let next = bounds.size.width.0 >= 520.0;
            if wide.get_untracked() != next {
                wide.set(next);
            }
        })
        .child(toolbar(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status)
                .child(summary),
            action_group()
                .flex_none()
                .child(
                    icon_button(
                        Icon::Refresh,
                        nsh_core::t!("common.refresh"),
                        || false,
                        move || state.loading.get() || state.busy.get(),
                        move || state.load(),
                    )
                    .disabled(move || state.loading.get() || state.busy.get())
                    .tooltip(text_tooltip(nsh_core::t!("common.refresh"))),
                )
                .child(button_secondary_state(
                    nsh_core::t!("mail.create_domain"),
                    disabled,
                    move || state.edit_domain(None),
                ))
                .child(button_primary_state(
                    nsh_core::t!("mail.create_mailbox"),
                    move || disabled() || no_domains(),
                    move || state.edit_mailbox(None),
                )),
        ))
        .child(when(
            move || state.dialog.with(Option::is_none),
            move || alerts(state.error, state.notice),
        ))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(tab_bar)
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .role(AccessibilityRole::TabPanel)
                        .element_ref(&panel_ref)
                        .child(when(
                            move || tab.get() == LocalMailTab::Domains,
                            move || domains_table(state, wide),
                        ))
                        .child(when(
                            move || tab.get() == LocalMailTab::Mailboxes,
                            move || mailboxes_table(state, wide),
                        )),
                ),
        )
}

fn enabled_badge(enabled: bool) -> impl IntoElement {
    if enabled {
        status_badge(nsh_core::t!("mail.enabled"), || Tone::Success)
    } else {
        status_badge(nsh_core::t!("mail.disabled"), || Tone::Danger)
    }
}

fn domain_row(
    state: MailState,
    item: &MailDomain,
    count: i64,
    wide: bool,
) -> nsh_base::TableRowElement {
    let id = item.id;
    let name = item.domain.clone();
    let data = Rc::new(item.clone());
    let edit = data.clone();
    let disabled = move || state.busy.get() || read_only();
    let row_actions = action_group()
        .child(
            icon_button(
                Icon::Pencil,
                nsh_core::t!("mail.edit"),
                || false,
                disabled,
                move || state.edit_domain(Some(&edit)),
            )
            .disabled(disabled)
            .tooltip(text_tooltip(nsh_core::t!("mail.edit"))),
        )
        .child(
            icon_button_danger(
                Icon::Trash2,
                nsh_core::t!("mail.delete"),
                disabled,
                move || {
                    delete_confirmation(state, DeleteTarget::Domain(id, name.clone()));
                },
            )
            .disabled(disabled)
            .tooltip(text_tooltip(nsh_core::t!("mail.delete"))),
        );
    let domain = copyable_value(item.domain.clone(), &nsh_core::t!("mail.domain"));
    if wide {
        data_row()
            .child(table_cell().flex_1().min_w(px(0.0)).child(domain))
            .child(
                table_cell()
                    .w(px(84.0))
                    .flex_none()
                    .child(enabled_badge(item.enabled)),
            )
            .child(
                table_cell()
                    .w(px(84.0))
                    .flex_none()
                    .child(td(count.to_string())),
            )
            .child(
                table_cell()
                    .w(px(110.0))
                    .flex_none()
                    .justify_end()
                    .child(row_actions),
            )
    } else {
        data_row()
            .flex_col()
            .items_start()
            .child(table_cell().w_full().child(domain))
            .child(
                table_cell().w_full().child(toolbar(
                    action_group()
                        .child(enabled_badge(item.enabled))
                        .child(td_muted(nsh_core::t!(
                            "platform6_mail_domain_mailbox_count",
                            count = count
                        ))),
                    row_actions,
                )),
            )
    }
}

fn mailbox_row(state: MailState, item: &Mailbox, wide: bool) -> nsh_base::TableRowElement {
    let id = item.id;
    let name = item.address();
    let data = Rc::new(item.clone());
    let edit = data.clone();
    let disabled = move || state.busy.get() || read_only();
    let row_actions = action_group()
        .child(
            icon_button(
                Icon::Pencil,
                nsh_core::t!("mail.edit"),
                || false,
                disabled,
                move || state.edit_mailbox(Some(&edit)),
            )
            .disabled(disabled)
            .tooltip(text_tooltip(nsh_core::t!("mail.edit"))),
        )
        .child(
            icon_button_danger(
                Icon::Trash2,
                nsh_core::t!("mail.delete"),
                disabled,
                move || {
                    delete_confirmation(state, DeleteTarget::Mailbox(id, name.clone()));
                },
            )
            .disabled(disabled)
            .tooltip(text_tooltip(nsh_core::t!("mail.delete"))),
        );
    let email = copyable_value(item.address(), &nsh_core::t!("platform5_email_address"));
    let quota = td(format!("{} MB", item.quota_mb));
    if wide {
        data_row()
            .child(table_cell().flex_1().min_w(px(0.0)).child(email))
            .child(
                table_cell()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(td_muted(item.domain.clone())),
            )
            .child(table_cell().w(px(110.0)).flex_none().child(quota))
            .child(
                table_cell()
                    .w(px(84.0))
                    .flex_none()
                    .child(enabled_badge(item.enabled)),
            )
            .child(
                table_cell()
                    .w(px(110.0))
                    .flex_none()
                    .justify_end()
                    .child(row_actions),
            )
    } else {
        data_row()
            .flex_col()
            .items_start()
            .child(table_cell().w_full().child(email))
            .child(
                table_cell().w_full().child(toolbar(
                    action_group()
                        .child(enabled_badge(item.enabled))
                        .child(quota),
                    row_actions,
                )),
            )
    }
}

fn enabled_chips(enabled: Signal<bool>, state: MailState) -> View {
    view().child(
        chip_group()
            .child(toggle_chip(
                nsh_core::t!("mail.enabled"),
                move || enabled.get(),
                move |next| {
                    if next && !state.busy.get_untracked() {
                        enabled.set(true);
                    }
                },
            ))
            .child(toggle_chip(
                nsh_core::t!("mail.disabled"),
                move || !enabled.get(),
                move |next| {
                    if next && !state.busy.get_untracked() {
                        enabled.set(false);
                    }
                },
            )),
    )
}

fn domain_modal(state: MailState, ed: DomainEditor) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(None);
        }
    });
    let cancel = on_close.clone();
    let editing = ed.id.is_some();
    let title = if editing {
        nsh_core::t!("mail.edit_domain")
    } else {
        nsh_core::t!("mail.create_domain")
    };
    let (badge_label, badge_tone) = if editing {
        (nsh_core::t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (nsh_core::t!("dlginfra_badge_create"), Tone::Info)
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            action_group()
                .child(status_badge(nsh_core::t!("mail.domain"), || Tone::Info))
                .child(dynamic(move || {
                    Some(enabled_badge(ed.enabled.get()).into_element())
                })),
        )
        .child(field_group(
            nsh_core::t!("mail.domain"),
            text_field(nsh_core::t!("mail.domain_hint"), ed.domain, move |v| {
                ed.domain.set(v)
            })
            .on_submit(move |_: &str| state.submit_domain(ed)),
            Some(nsh_core::t!("mail.domain_help")),
        ))
        .child(field_group(
            nsh_core::t!("mail.status"),
            enabled_chips(ed.enabled, state),
            None,
        ))
        .child(dynamic(move || {
            ed.error.get().map(|msg| inline_alert(msg, || Tone::Danger))
        }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || cancel(),
        ))
        .child(button_primary_state(
            move || {
                if state.busy.get() {
                    nsh_core::t!("mail.saving")
                } else {
                    nsh_core::t!("mail.save")
                }
            },
            move || state.busy.get() || read_only(),
            move || state.submit_domain(ed),
        ));
    modal_frame(
        ModalFrame::new(title, 520.0, on_close, body)
            .badge(badge_label, badge_tone)
            .subtitle(nsh_core::t!("platform3_mail_domain_dialog_desc"))
            .footer(footer),
    )
}

fn mailbox_modal(state: MailState, ed: MailboxEditor) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            ed.password.set(String::new());
            state.dialog.set(None);
        }
    });
    let cancel = on_close.clone();
    let editing = ed.id.is_some();
    let title = if editing {
        nsh_core::t!("mail.edit_mailbox")
    } else {
        nsh_core::t!("mail.create_mailbox")
    };
    let (badge_label, badge_tone) = if editing {
        (nsh_core::t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (nsh_core::t!("dlginfra_badge_create"), Tone::Info)
    };
    let domains = dynamic(move || {
        let items = state.domains.get();
        if items.is_empty() {
            return view().child(td_muted(nsh_core::t!("mail.no_domains_hint")));
        }
        view().child(chip_group().children(items.into_iter().map(|domain| {
            let id = domain.id;
            pick_chip(
                domain.domain.clone(),
                move || ed.domain_id.get() == id,
                move || {
                    if !state.busy.get_untracked() {
                        ed.domain_id.set(id);
                    }
                },
            )
        })))
    });
    let password_hint = if ed.has_password {
        nsh_core::t!("mail.keep_password")
    } else {
        nsh_core::t!("mail.password_hint")
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            action_group()
                .child(status_badge(nsh_core::t!("mail.mailboxes_title"), || {
                    Tone::Info
                }))
                .child(dynamic(move || {
                    Some(enabled_badge(ed.enabled.get()).into_element())
                })),
        )
        .child(field_group(nsh_core::t!("mail.domain"), domains, None))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("mail.local_part"),
                    text_field(
                        nsh_core::t!("mail.local_part_hint"),
                        ed.local_part,
                        move |v| ed.local_part.set(v),
                    )
                    .on_submit(move |_: &str| state.submit_mailbox(ed)),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("mail.quota"),
                    text_field(nsh_core::t!("mail.quota_hint"), ed.quota, move |v| {
                        ed.quota.set(v)
                    })
                    .on_submit(move |_: &str| state.submit_mailbox(ed)),
                    None,
                ))),
        )
        .child(field_group(
            nsh_core::t!("mail.password"),
            password_field(password_hint, ed.password, move |v| ed.password.set(v))
                .on_submit(move |_: &str| state.submit_mailbox(ed)),
            Some(nsh_core::t!("mail.password_help")),
        ))
        .child(field_group(
            nsh_core::t!("mail.status"),
            enabled_chips(ed.enabled, state),
            None,
        ))
        .child(dynamic(move || {
            ed.error.get().map(|msg| inline_alert(msg, || Tone::Danger))
        }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || cancel(),
        ))
        .child(button_primary_state(
            move || {
                if state.busy.get() {
                    nsh_core::t!("mail.saving")
                } else {
                    nsh_core::t!("mail.save")
                }
            },
            move || state.busy.get() || read_only(),
            move || state.submit_mailbox(ed),
        ));
    modal_frame(
        ModalFrame::new(title, 600.0, on_close, body)
            .badge(badge_label, badge_tone)
            .subtitle(nsh_core::t!("platform3_mail_mailbox_dialog_desc"))
            .footer(footer),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[test]
    fn editors_validate_and_normalize_inputs() {
        crate::with_page_owner(|| {
            let ed = DomainEditor::new(None);
            assert!(ed.payload().is_err());
            ed.domain.set(" Bad_Domain ".into());
            assert!(ed.payload().is_err());
            ed.domain.set(" Example.COM ".into());
            assert_eq!(
                ed.payload().unwrap(),
                json!({"domain": "example.com", "enabled": true})
            );

            let mb = MailboxEditor::new(None, None);
            mb.local_part.set("Alice".into());
            mb.password.set("secret-pass".into());
            assert!(mb.payload().is_err());
            mb.domain_id.set(3);
            let body = mb.payload().unwrap();
            assert_eq!(body["local_part"], "alice");
            assert_eq!(body["domain_id"], 3);
            assert_eq!(body["quota_mb"], 1024);
            assert_eq!(body["password"], "secret-pass");

            mb.password.set("short".into());
            assert!(mb.payload().is_err());
            mb.password.set("secret-pass".into());
            for quota in ["0", "1048577", "-1", "1.5", "abc"] {
                mb.quota.set(quota.into());
                assert!(mb.payload().is_err(), "quota {quota}");
            }
            mb.quota.set("2048".into());
            assert_eq!(mb.payload().unwrap()["quota_mb"], 2048);
            mb.local_part.set("a..b".into());
            assert!(mb.payload().is_err());
        });
    }

    #[test]
    fn editing_mailbox_keeps_password_blank_and_defaults_quota() {
        crate::with_page_owner(|| {
            let item: Mailbox = serde_json::from_value(json!({
                "id": 5, "domain_id": 2, "domain": "example.com",
                "local_part": "alice", "quota_mb": 512, "enabled": true
            }))
            .unwrap();
            assert_eq!(item.address(), "alice@example.com");
            let ed = MailboxEditor::new(Some(&item), Some(9));
            assert_eq!(ed.domain_id.get_untracked(), 2);
            let body = ed.payload().unwrap();
            assert_eq!(body["password"], "");
            assert_eq!(body["quota_mb"], 512);
            assert_eq!(body["domain_id"], 2);
            let fresh = MailboxEditor::new(None, Some(9));
            assert_eq!(fresh.domain_id.get_untracked(), 9);
            assert!(!fresh.has_password);
            for name in ["bad_domain", "-a.com", "a..b.com", "a.com ", "single"] {
                assert!(!valid_domain(name));
            }
            assert!(valid_domain("mail.example.com"));
            assert!(valid_local_part("a.b+c_d"));
        });
    }

    #[component]
    fn MailSurface() -> impl IntoElement {
        let state = MailState::new();
        state.status.set(Some(MailStatus::default()));
        state.domains.set(vec![MailDomain {
            id: 1,
            domain: "example.com".into(),
            enabled: true,
        }]);
        state.mailboxes.set(vec![Mailbox {
            id: 1,
            domain_id: 1,
            domain: "example.com".into(),
            local_part: "alice".into(),
            quota_mb: 1024,
            enabled: true,
        }]);
        page_view(state)
    }

    #[test]
    fn rendered_tables_open_domain_and_mailbox_editors() {
        let size = Size::new(Points(360.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<MailSurface>(|| ()));
        let mut mounted = core.commit().unwrap().items;
        let has = |items: &[MountItem], key: &str| {
            items.iter().any(
                |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
            )
        };
        assert!(has(&mounted, "example.com") && has(&mounted, "alice@example.com"));
        for (button, expected) in [
            ("mail.create_domain", "mail.domain_help"),
            ("mail.create_mailbox", "mail.password_help"),
        ] {
            let mut node = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.ends_with(button) => Some(*id),
                    _ => None,
                })
                .unwrap();
            while !core.listens(node, EventKind::Press) {
                node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })
                    .unwrap();
            }
            core.component_event(node, EventKind::Press, &EventPayload::None);
            let changes = core.commit().unwrap().items;
            assert!(has(&changes, expected), "missing {expected}");
            mounted.extend(changes);
            // 关闭弹窗，避免影响下一次点击。
            let mut close = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.ends_with("common.close") => {
                        Some(*id)
                    }
                    _ => None,
                })
                .unwrap();
            while !core.listens(close, EventKind::Press) {
                close = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == close => Some(*parent),
                        _ => None,
                    })
                    .unwrap();
            }
            core.component_event(close, EventKind::Press, &EventPayload::None);
            let changes = core.commit().unwrap().items;
            mounted.extend(changes);
        }
    }
}
