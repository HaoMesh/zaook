//! SSH 管理：配置表单与授权公钥共用一次读取，公钥变更不覆盖未保存的配置。

use std::rc::Rc;

use nsh_base::{SelectEntry, SelectItem, checkbox, number_input, select, tab, tabs, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::icons::{Icon, ui_icon};
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
    field_group, icon_button_danger, inline_alert, modal_frame, status_badge, text_field,
};
use crate::ui_layout::{
    PAGE_GAP, SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid,
    loading_state, page_shell, section, table_head, table_panel, table_row, td, td_mono, td_muted,
    th, toolbar,
};

use crate::website_ui::feedback::{copyable, danger_confirm, tip, with_tip};

const API: &str = "/api/v1/ssh";

#[derive(Deserialize)]
struct Settings {
    port: u16,
    permit_root_login: String,
    password_authentication: String,
    pubkey_authentication: String,
    permit_empty_passwords: String,
    max_auth_tries: u32,
    x11_forwarding: String,
}

#[derive(Clone, PartialEq, Deserialize)]
struct Service {
    active: bool,
}

#[derive(Clone, PartialEq, Deserialize)]
struct PublicKey {
    index: usize,
    key_type: String,
    bits: Option<u32>,
    fingerprint: String,
    comment: String,
}

#[derive(Clone, PartialEq, Deserialize)]
struct Info {
    available: bool,
    service: Service,
    config_path: String,
    keys_path: String,
    keys: Vec<PublicKey>,
}

#[derive(Deserialize)]
struct Overview {
    #[serde(flatten)]
    info: Info,
    settings: Settings,
}

#[derive(Deserialize)]
struct SaveResult {
    reload_ok: bool,
}

#[derive(Clone, Deserialize, PartialEq)]
struct LoginFailures {
    source: String,
    available: bool,
    total_failed: i64,
    total_success: i64,
    unique_ips: usize,
    top_ips: Vec<SshIpStat>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct SshIpStat {
    ip: String,
    failed: i64,
    success: i64,
    last_seen: String,
    #[serde(default)]
    banned: bool,
    #[serde(default)]
    pending: bool,
}

#[derive(Clone, Copy)]
struct Form {
    port: Signal<Option<f64>>,
    root: Signal<String>,
    password: Signal<String>,
    pubkey: Signal<String>,
    empty_passwords: Signal<String>,
    tries: Signal<Option<f64>>,
    x11: Signal<String>,
}

impl Form {
    fn new() -> Self {
        Self {
            port: signal(None),
            root: signal(String::new()),
            password: signal(String::new()),
            pubkey: signal(String::new()),
            empty_passwords: signal(String::new()),
            tries: signal(None),
            x11: signal(String::new()),
        }
    }

    fn fill(self, settings: Settings) {
        self.port.set(Some(settings.port.into()));
        self.root.set(settings.permit_root_login);
        self.password.set(settings.password_authentication);
        self.pubkey.set(settings.pubkey_authentication);
        self.empty_passwords.set(settings.permit_empty_passwords);
        self.tries.set(Some(settings.max_auth_tries.into()));
        self.x11.set(settings.x11_forwarding);
    }

    fn payload(self) -> Result<Value, String> {
        let integer = |field: Signal<Option<f64>>, max| {
            field
                .get_untracked()
                .filter(|n| n.fract() == 0.0 && (1.0..=max).contains(n))
                .map(|n| n as u32)
        };
        let port = integer(self.port, 65535.0).ok_or_else(|| t!("ssh.err_port"))?;
        let tries = integer(self.tries, 100.0).ok_or_else(|| t!("ssh.err_tries"))?;
        Ok(json!({
            "port": port,
            "permit_root_login": self.root.get_untracked(),
            "password_authentication": self.password.get_untracked(),
            "pubkey_authentication": self.pubkey.get_untracked(),
            "permit_empty_passwords": self.empty_passwords.get_untracked(),
            "max_auth_tries": tries,
            "x11_forwarding": self.x11.get_untracked(),
        }))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Add,
    Remove(usize),
    Ban,
    SaveSettings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageTab {
    Login,
    Settings,
    Keys,
}

#[derive(Clone, Copy)]
struct SshState {
    tab: Signal<PageTab>,
    info: Signal<Option<Info>>,
    form: Form,
    failures: Signal<Option<LoginFailures>>,
    login_loading: Signal<bool>,
    login_error: Signal<Option<String>>,
    login_notice: Signal<Option<String>>,
    keys_notice: Signal<Option<String>>,
    ban_target: Signal<String>,
    ban_confirm: Signal<bool>,
    loading: Signal<bool>,
    busy: Signal<bool>,
    load_error: Signal<Option<String>>,
    feedback: Signal<Option<(String, Tone)>>,
    dialog: Signal<Option<Dialog>>,
    draft: Signal<String>,
    dialog_error: Signal<Option<String>>,
}

impl SshState {
    fn new() -> Self {
        let state = Self {
            tab: signal(PageTab::Login),
            info: signal(None),
            form: Form::new(),
            failures: signal(None),
            login_loading: signal(false),
            login_error: signal(None),
            login_notice: signal(None),
            keys_notice: signal(None),
            ban_target: signal(String::new()),
            ban_confirm: signal(false),
            loading: signal(false),
            busy: signal(false),
            load_error: signal(None),
            feedback: signal(None),
            dialog: signal(None),
            draft: signal(String::new()),
            dialog_error: signal(None),
        };
        crate::command_ui::bridge_plain(state.login_notice, Tone::Success);
        crate::command_ui::bridge_plain(state.keys_notice, Tone::Success);
        crate::command_ui::bridge_message_tone(state.feedback);
        state
    }

    fn disabled(self) -> bool {
        self.busy.get()
            || self.loading.get()
            || self.load_error.with(Option::is_some)
            || crate::auth_signals()
                .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
    }

    fn populate(self, data: Overview, reset_form: bool) {
        if reset_form {
            self.form.fill(data.settings);
        }
        self.info.set(Some(data.info));
    }

    fn load(self, reset_form: bool) {
        if self.loading.get_untracked() || self.busy.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.load_error.set(None);
        if reset_form {
            self.feedback.set(None);
        }
        spawn(async move {
            match crate::api_get_authed::<Overview>(API).await {
                Ok(data) => self.populate(data, reset_form),
                Err(e) => self.load_error.set(Some(e)),
            }
            self.loading.set(false);
        });
        self.load_login_failures();
    }

    fn load_login_failures(self) {
        if self.login_loading.get_untracked() {
            return;
        }
        self.login_loading.set(true);
        self.login_error.set(None);
        spawn(async move {
            match crate::api_get_authed::<LoginFailures>("/api/v1/ssh/login-failures").await {
                Ok(data) => self.failures.set(Some(data)),
                Err(e) => self.login_error.set(Some(e)),
            }
            self.login_loading.set(false);
        });
    }

    fn open_ban(self, ip: String) {
        self.login_notice.set(None);
        self.dialog_error.set(None);
        self.ban_target.set(ip);
        self.ban_confirm.set(false);
        self.dialog.set(Some(Dialog::Ban));
    }

    fn submit_ban(self) {
        if self.disabled() || self.busy.get() {
            return;
        }
        let ip = self.ban_target.get_untracked();
        let failed = self
            .failures
            .with(|data| {
                data.as_ref().and_then(|d| {
                    d.top_ips
                        .iter()
                        .find(|item| item.ip == ip)
                        .map(|item| item.failed)
                })
            })
            .unwrap_or(1);
        let body = json!({
            "ip": ip,
            "source": "ssh",
            "reason": t!("infra6_ssh_ban_reason", failed = failed),
            "failed_count": failed,
            "confirm": self.ban_confirm.get_untracked(),
        });
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let result = crate::api_post_authed::<Value>("/api/v1/firewall/ip-bans", &body).await;
            self.busy.set(false);
            match result {
                Ok(reply) => {
                    let applied = reply["dry_run"].as_bool() == Some(false);
                    self.close();
                    self.login_notice.set(Some(if applied {
                        t!("ssh.login_ban_applied")
                    } else {
                        t!("ssh.login_ban_ok")
                    }));
                    self.load_login_failures();
                }
                Err(e) => self.dialog_error.set(Some(e)),
            }
        });
    }

    fn ask_save(self) {
        if self.disabled() {
            return;
        }
        if let Err(error) = self.form.payload() {
            self.feedback.set(Some((error, Tone::Danger)));
            return;
        }
        self.feedback.set(None);
        self.dialog_error.set(None);
        self.dialog.set(Some(Dialog::SaveSettings));
    }

    fn save(self) {
        if self.disabled() {
            return;
        }
        let body = match self.form.payload() {
            Ok(body) => body,
            Err(e) => {
                self.dialog_error.set(Some(e));
                return;
            }
        };
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let result =
                crate::api_put_authed::<SaveResult>(&format!("{API}/settings"), &body).await;
            self.busy.set(false);
            match result {
                Ok(saved) => {
                    self.close();
                    self.feedback.set(Some(if saved.reload_ok {
                        (t!("ssh.saved"), Tone::Success)
                    } else {
                        (t!("ssh.reload_failed"), Tone::Warning)
                    }));
                    self.load(false);
                }
                Err(e) => self.dialog_error.set(Some(e)),
            }
        });
    }

    fn open(self, dialog: Dialog) {
        self.keys_notice.set(None);
        self.dialog_error.set(None);
        self.draft.set(String::new());
        self.dialog.set(Some(dialog));
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.dialog.set(None);
            self.draft.set(String::new());
            self.ban_target.set(String::new());
        }
    }

    fn submit_key(self, dialog: Dialog) {
        if self.disabled() {
            return;
        }
        if dialog == Dialog::Add && !self.draft.with(|key| valid_line(key)) {
            self.dialog_error.set(Some(t!("ssh.err_key")));
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let result = match dialog {
                Dialog::Add => {
                    let body = json!({"key": self.draft.get_untracked()});
                    crate::api_post_ok_authed(&format!("{API}/keys"), &body)
                        .await
                        .map(|()| t!("ssh.added"))
                }
                Dialog::Remove(index) => {
                    crate::api_delete_ok_authed(&format!("{API}/keys/{index}"))
                        .await
                        .map(|()| t!("ssh.removed"))
                }
                Dialog::Ban | Dialog::SaveSettings => unreachable!("not a public-key action"),
            };
            self.busy.set(false);
            match result {
                Ok(message) => {
                    self.close();
                    self.keys_notice.set(Some(message));
                    self.load(false);
                }
                Err(e) => self.dialog_error.set(Some(e)),
            }
        });
    }
}

fn valid_line(key: &str) -> bool {
    key.len() <= 4096
        && !key.chars().any(char::is_control)
        && ["ssh-", "ecdsa-", "sk-ssh-", "sk-ecdsa-"]
            .iter()
            .any(|prefix| key.starts_with(prefix))
        && key.split_whitespace().nth(1).is_some()
}

pub fn ssh_page() -> impl IntoElement {
    let state = SshState::new();
    state.load(true);
    page_view(state)
}

fn ssh_page_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    badge: View,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    tab()
        .selected(selected)
        .accessibility_label(label.clone())
        .on_press(move |_: &()| on_press())
        .h(px(28.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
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
        .hover(|s| s.opacity(0.9))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
        .child(badge)
}

fn page_view(state: SshState) -> impl IntoElement {
    let current = state.tab;
    let header = dynamic(move || {
        state.info.with(|info| {
            info.as_ref().map(|info| {
                let (label, tone) = if !info.available {
                    (t!("ssh.unavailable"), Tone::Warning)
                } else if info.service.active {
                    (t!("ssh.active"), Tone::Success)
                } else {
                    (t!("ssh.inactive"), Tone::Danger)
                };
                action_group()
                    .max_w_full()
                    .child(status_badge(label, move || tone))
                    .child(copyable(
                        td_muted(info.config_path.clone()),
                        t!("infra5_ssh_config_path"),
                        info.config_path.clone(),
                    ))
            })
        })
    });
    let failures = state.failures;
    let info = state.info;
    let login_badge = status_badge(
        move || {
            failures
                .with(|f| f.as_ref().map(|data| data.total_failed.max(0).to_string()))
                .unwrap_or_default()
        },
        move || {
            if failures.with(|f| f.as_ref().is_some_and(|data| data.total_failed > 0)) {
                Tone::Danger
            } else {
                Tone::Muted
            }
        },
    );
    let keys_badge = status_badge(
        move || {
            info.with(|i| {
                i.as_ref()
                    .map(|i| i.keys.len().to_string())
                    .unwrap_or_default()
            })
        },
        || Tone::Info,
    );
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(PAGE_GAP))
        .child(toolbar(
            header,
            action_group().child(button_secondary_state(
                move || {
                    if state.loading.get() {
                        t!("ssh.loading")
                    } else {
                        t!("common.refresh")
                    }
                },
                move || state.busy.get() || state.loading.get(),
                move || state.load(true),
            )),
        ))
        .child(
            tabs()
                .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                .accessibility_label(t!("ssh.settings"))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(ssh_page_tab(
                    t!("ssh.tab_login"),
                    move || current.get() == PageTab::Login,
                    login_badge,
                    move || current.set(PageTab::Login),
                ))
                .child(ssh_page_tab(
                    t!("ssh.tab_settings"),
                    move || current.get() == PageTab::Settings,
                    protection_badge(state),
                    move || current.set(PageTab::Settings),
                ))
                .child(ssh_page_tab(
                    t!("ssh.tab_keys"),
                    move || current.get() == PageTab::Keys,
                    keys_badge,
                    move || current.set(PageTab::Keys),
                )),
        )
        .child(dynamic(move || match current.get() {
            PageTab::Login => login_stats_section(state).into_element(),
            PageTab::Settings => when(
                move || state.info.with(Option::is_some),
                move || settings_section(state),
            )
            .into_element(),
            PageTab::Keys => keys_section(state).into_element(),
        }));
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| key_modal(state, dialog))
        }))
}

fn protection_badge(state: SshState) -> View {
    let form = state.form;
    status_badge(t!("ssh.protection_summary"), move || {
        let risk = form.password.with(|v| v == "yes")
            || form.root.with(|v| v == "yes")
            || form.empty_passwords.with(|v| v == "yes")
            || form.x11.with(|v| v == "yes");
        if risk { Tone::Warning } else { Tone::Success }
    })
}

fn keys_section(state: SshState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            state.info.with(|info| {
                info.as_ref().map(|info| {
                    toolbar(
                        action_group()
                            .max_w_full()
                            .child(
                                text(t!("ssh.keys"))
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().foreground),
                            )
                            .child(status_badge(
                                t!("infra2_ssh_key_count", count = info.keys.len()),
                                || Tone::Info,
                            ))
                            .child(copyable(
                                td_muted(info.keys_path.clone()),
                                t!("infra5_ssh_keys_path"),
                                info.keys_path.clone(),
                            )),
                        action_group().child(button_primary_state(
                            t!("ssh.add"),
                            move || state.disabled(),
                            move || state.open(Dialog::Add),
                        )),
                    )
                })
            })
        }))
        .child(table_panel().child(dynamic(move || {
            if state.loading.get() {
                return loading_state(t!("ssh.loading"));
            }
            if let Some(error) = state.load_error.get() {
                return error_state(error);
            }
            state.info.with(|info| {
                let Some(info) = info else { return view() };
                if info.keys.is_empty() {
                    return empty_state(
                        t!("ssh.empty"),
                        Some(t!("ssh.empty_desc")),
                        Some(
                            button_primary_state(
                                t!("ssh.add"),
                                move || state.disabled(),
                                move || state.open(Dialog::Add),
                            )
                            .into_element(),
                        ),
                    );
                }
                let narrow = window().width.0 < 680.0;
                view()
                    .w_full()
                    .flex_col()
                    .child((!narrow).then(key_header))
                    .children(info.keys.iter().map(|key| key_row(state, key, narrow)))
            })
        })))
}

fn login_stats_section(state: SshState) -> View {
    let retry = move || {
        button_secondary_state(
            move || {
                if state.login_loading.get() {
                    t!("infra5_ssh_login_loading")
                } else {
                    t!("common.refresh")
                }
            },
            move || state.login_loading.get() || state.busy.get(),
            move || state.load_login_failures(),
        )
    };
    let content = dynamic(move || {
        if state.login_loading.get() && state.failures.with(Option::is_none) {
            return loading_state(t!("infra5_ssh_login_loading"));
        }
        if let Some(error) = state.login_error.get() {
            return view()
                .flex_col()
                .items_start()
                .gap(px(8.0))
                .child(error_state(error))
                .child(retry());
        }
        let Some(data) = state.failures.get() else {
            return empty_state(
                t!("infra3_ssh_login_empty_title"),
                Some(t!("infra3_ssh_login_empty_desc")),
                Some(retry().into_element()),
            );
        };
        let mut summary = action_group()
            .w_full()
            .child(status_badge(
                format!("{} {}", t!("ssh.login_failed_count"), data.total_failed),
                || Tone::Danger,
            ))
            .child(status_badge(
                format!("{} {}", t!("ssh.login_success_count"), data.total_success),
                || Tone::Success,
            ))
            .child(status_badge(
                format!("{} {}", t!("ssh.login_unique_ips"), data.unique_ips),
                || Tone::Info,
            ));
        if !data.source.is_empty() {
            summary = summary
                .child(td_muted(t!("ssh.login_source")))
                .child(copyable(
                    status_badge(data.source.clone(), || Tone::Info),
                    t!("ssh.login_source"),
                    data.source.clone(),
                ));
        }
        if data.top_ips.is_empty() {
            return view()
                .w_full()
                .flex_col()
                .gap(px(SECTION_GAP))
                .child(summary)
                .child(empty_state(
                    t!("infra3_ssh_login_empty_title"),
                    Some(t!("infra3_ssh_login_empty_desc")),
                    Some(retry().into_element()),
                ));
        }
        let narrow = window().width.0 < 760.0;
        view()
            .w_full()
            .flex_col()
            .gap(px(SECTION_GAP))
            .child(summary)
            .child(
                table_panel()
                    .child(when(move || !narrow, login_header))
                    .children(
                        data.top_ips
                            .iter()
                            .map(|item| login_row(state, item, narrow)),
                    ),
            )
    });
    section(
        t!("ssh.login_stats"),
        Some(t!("ssh.login_stats_hint")),
        content,
    )
}

fn login_header() -> View {
    table_head()
        .child(fixed(140.0).child(th(t!("ssh.login_top_ips"))))
        .child(fixed(64.0).child(th(t!("ssh.login_failed_count"))))
        .child(fixed(64.0).child(th(t!("ssh.login_success_count"))))
        .child(fixed(140.0).child(th(t!("ssh.login_last_seen"))))
        .child(fixed(96.0).child(th(t!("ssh.login_status"))))
        .child(fixed(96.0).justify_end().child(th(t!("ssh.actions"))))
}

fn login_row(state: SshState, item: &SshIpStat, narrow: bool) -> View {
    let ip = item.ip.clone();
    let (label, tone) = if item.banned {
        (t!("ssh.login_banned"), Tone::Danger)
    } else if item.pending {
        (t!("ssh.login_pending"), Tone::Warning)
    } else {
        (t!("ssh.login_normal"), Tone::Success)
    };
    let blocked = item.banned || item.pending;
    let ip_action = ip.clone();
    let action = fixed(96.0).justify_end().child(button_danger_outline(
        t!("ssh.login_ban"),
        move || blocked || state.disabled(),
        move || state.open_ban(ip_action.clone()),
    ));
    let failed = item.failed.to_string();
    let success = item.success.to_string();
    let last = if item.last_seen.is_empty() {
        t!("common.unknown")
    } else {
        item.last_seen.clone()
    };
    let ip = copyable(td_mono(ip.clone()), t!("ssh.login_top_ips"), ip);
    let last_seen = with_tip(td_muted(last.clone()), last);
    if narrow {
        return table_row()
            .flex_wrap()
            .child(
                col()
                    .min_w(px(140.0))
                    .gap(px(4.0))
                    .child(
                        action_group()
                            .child(ip)
                            .child(status_badge(label, move || tone))
                            .child(td_muted(format!("{failed} / {success}"))),
                    )
                    .child(last_seen),
            )
            .child(action);
    }
    table_row()
        .child(fixed(140.0).child(ip))
        .child(fixed(64.0).child(td_muted(failed)))
        .child(fixed(64.0).child(td_muted(success)))
        .child(fixed(140.0).child(last_seen))
        .child(fixed(96.0).child(status_badge(label, move || tone)))
        .child(action)
}

fn login_policy_badge(label: SharedString, value: &str) -> View {
    let tone = match value {
        "yes" => Tone::Success,
        "no" => Tone::Danger,
        "prohibit-password" | "forced-commands-only" => Tone::Warning,
        _ => Tone::Muted,
    };
    status_badge(label, move || tone)
}

fn settings_section(state: SshState) -> View {
    let form = state.form;
    let number = move |label: String, value: Signal<Option<f64>>, max: f64| {
        form_cell(field_group(label.clone(),
            number_input()
                .w_full().h(px(32.0))
                .app_class("flex-row items-center rounded-md border border-input bg-background disabled:opacity-50")
                .input_class("flex-1 text-center text-foreground text-sm")
                .input_style(|s| s.h(px(30.0)))
                .accessibility_label(label)
                .min(Some(1.0)).max(Some(max)).step(1.0)
                .decrement_button(td("−")).increment_button(td("+"))
                .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
                .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
                .disabled(move || state.disabled())
                .value(move || value.get())
                .on_change(move |v: &Option<f64>| value.set(*v))
                .on_submit(move |_: &Option<f64>| state.ask_save()),
            None))
    };
    let choice = move |label: String, value: Signal<String>, root: bool| {
        let mut items = vec![
            SelectItem::new("yes", t!("ssh.allow")),
            SelectItem::new("no", t!("ssh.deny")),
        ];
        if root {
            items.push(SelectItem::new("prohibit-password", t!("ssh.prohibit")));
            items.push(SelectItem::new("forced-commands-only", t!("ssh.forced")));
        }
        let titles = items.clone();
        let trigger = view()
            .w_full()
            .h(px(32.0))
            .px(px(10.0))
            .flex_row()
            .items_center()
            .rounded(px(6.0))
            .border_1()
            .border_color(move || theme().input)
            .bg(move || theme().background)
            .child(col().items_start().child(dynamic(move || {
                value.with(|v| {
                    let label = titles
                        .iter()
                        .find(|item| item.value.as_ref() == v.as_str())
                        .map(|item| item.title.clone())
                        .unwrap_or_else(|| t!("common.unknown").into());
                    login_policy_badge(label, v)
                })
            })))
            .child(ui_icon(Icon::ChevronDown, 15.0));
        form_cell(field_group(
            label.clone(),
            select()
                .w_full()
                .accessibility_label(label)
                .items(items)
                .trigger(trigger)
                .app_class("disabled:opacity-50")
                .popup_class("rounded-md border border-border bg-card p-1")
                .item_class(
                    "rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted",
                )
                .render_item(|entry: &SelectEntry| {
                    login_policy_badge(entry.title.clone(), &entry.value)
                })
                .disabled(move || state.disabled())
                .value(move || value.get())
                .on_change(move |selected: &Option<SharedString>| {
                    if let Some(selected) = selected {
                        value.set(selected.to_string());
                    }
                }),
            None,
        ))
    };
    let fields = form_grid()
        .child(number(t!("ssh.port"), form.port, 65535.0))
        .child(choice(t!("ssh.root"), form.root, true))
        .child(choice(t!("ssh.password"), form.password, false))
        .child(choice(t!("ssh.pubkey"), form.pubkey, false))
        .child(choice(
            t!("ssh.empty_passwords"),
            form.empty_passwords,
            false,
        ))
        .child(number(t!("ssh.tries"), form.tries, 100.0))
        .child(choice(t!("ssh.x11"), form.x11, false));
    section(
        t!("ssh.settings"),
        Some(t!("ssh.caution")),
        view()
            .w_full()
            .flex_col()
            .gap(px(SECTION_GAP))
            .child(risk_badges(form))
            .child(fields)
            .child(
                action_group()
                    .w_full()
                    .justify_end()
                    .child(button_primary_state(
                        move || {
                            if state.busy.get() && state.dialog.get().is_none() {
                                t!("ssh.saving")
                            } else {
                                t!("ssh.save")
                            }
                        },
                        move || state.disabled(),
                        move || state.ask_save(),
                    )),
            ),
    )
}

/// 登录防护关键项的语义状态徽章：密码 / Root / 空密码 / 公钥 / X11 / 端口。
fn risk_badges(form: Form) -> View {
    let policy_badge = |label: String, value: Signal<String>, safe: &'static str, risk: Tone| {
        status_badge(label, move || match value.get().as_str() {
            v if v == safe => Tone::Success,
            "no" if safe != "no" => Tone::Success,
            "yes" if safe == "no" => risk,
            "yes" => Tone::Warning,
            _ => Tone::Muted,
        })
    };
    action_group()
        .max_w_full()
        .child(status_badge(t!("ssh.port"), move || {
            if form.port.with(|p| p.is_some_and(|n| n == 22.0)) {
                Tone::Warning
            } else {
                Tone::Info
            }
        }))
        .child(policy_badge(
            t!("ssh.root"),
            form.root,
            "prohibit-password",
            Tone::Danger,
        ))
        .child(policy_badge(
            t!("ssh.password"),
            form.password,
            "no",
            Tone::Warning,
        ))
        .child(policy_badge(
            t!("ssh.pubkey"),
            form.pubkey,
            "yes",
            Tone::Warning,
        ))
        .child(policy_badge(
            t!("ssh.empty_passwords"),
            form.empty_passwords,
            "no",
            Tone::Danger,
        ))
        .child(policy_badge(t!("ssh.x11"), form.x11, "no", Tone::Warning))
}

fn col() -> View {
    view().flex_1().min_w(px(0.0)).flex_col()
}

fn fixed(width: f32) -> View {
    view().w(px(width)).flex_none()
}

fn key_header() -> View {
    table_head()
        .child(fixed(130.0).child(th(t!("ssh.key_type"))))
        .child(fixed(54.0).child(th(t!("ssh.bits"))))
        .child(col().child(th(t!("ssh.fingerprint"))))
        .child(fixed(136.0).child(th(t!("ssh.comment"))))
        .child(fixed(48.0).items_end().child(th(t!("ssh.actions"))))
}

fn key_row(state: SshState, key: &PublicKey, narrow: bool) -> View {
    let index = key.index;
    let disabled = move || state.disabled();
    let actions = fixed(48.0).items_end().child(
        icon_button_danger(Icon::Trash2, t!("ssh.remove"), disabled, move || {
            state.open(Dialog::Remove(index))
        })
        .disabled(disabled)
        .tooltip(tip(t!("ssh.remove"))),
    );
    let bits = key
        .bits
        .map(|n| n.to_string())
        .unwrap_or_else(|| t!("common.unknown"));
    let fingerprint_label = if key.fingerprint.is_empty() {
        t!("common.unknown")
    } else {
        key.fingerprint.clone()
    };
    let fingerprint = copyable(
        td_mono(fingerprint_label),
        t!("ssh.fingerprint"),
        key.fingerprint.clone(),
    );
    let comment = key.comment.clone();
    if narrow {
        return table_row()
            .child(
                col()
                    .gap(px(4.0))
                    .child(
                        action_group()
                            .child(status_badge(key.key_type.clone(), || Tone::Info))
                            .child(td_muted(bits)),
                    )
                    .child(fingerprint)
                    .child(with_tip(td(comment.clone()), comment)),
            )
            .child(actions);
    }
    table_row()
        .child(fixed(130.0).child(status_badge(key.key_type.clone(), || Tone::Info)))
        .child(fixed(54.0).child(td_muted(bits)))
        .child(col().child(fingerprint))
        .child(fixed(136.0).child(with_tip(td_muted(comment.clone()), comment)))
        .child(actions)
}

fn key_modal(state: SshState, dialog: Dialog) -> impl IntoElement {
    let close: Rc<dyn Fn()> = Rc::new(move || state.close());
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP));
    let mut footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            t!("common.cancel"),
            move || state.busy.get(),
            move || state.close(),
        ));
    let (badge_label, badge_tone) = match dialog {
        Dialog::Add => (t!("dlginfra_badge_create"), Tone::Info),
        Dialog::Remove(_) => (t!("dlginfra_badge_delete"), Tone::Danger),
        Dialog::Ban => (t!("dlginfra_badge_warning"), Tone::Warning),
        Dialog::SaveSettings => (t!("dlginfra_badge_config"), Tone::Info),
    };
    let title = match dialog {
        Dialog::Add => {
            body = body.child(field_group(
                t!("ssh.key"),
                text_field(t!("ssh.key_placeholder"), state.draft, move |v| {
                    state.draft.set(v)
                })
                .multiline(true)
                .h(px(112.0))
                .readonly(move || state.busy.get()),
                Some(t!("ssh.key_hint")),
            ));
            footer = footer.child(button_primary_state(
                move || {
                    if state.busy.get() {
                        t!("infra4_ssh_adding")
                    } else {
                        t!("ssh.add")
                    }
                },
                move || state.disabled(),
                move || state.submit_key(dialog),
            ));
            t!("ssh.add")
        }
        Dialog::Ban => {
            let ip = state.ban_target.with(|v| v.clone());
            body = body
                .child(inline_alert(t!("ssh.login_ban_hint"), || Tone::Warning))
                .child(copyable(td_mono(ip.clone()), t!("ssh.login_top_ips"), ip))
                .child(
                    checkbox()
                        .accessibility_label(t!("ssh.login_ban_confirm"))
                        .disabled(move || state.busy.get())
                        .checked(move || state.ban_confirm.get())
                        .on_change(move |checked: &bool| state.ban_confirm.set(*checked))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text(t!("ssh.login_ban_confirm"))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        ),
                );
            footer = footer.child(dynamic(move || {
                let disabled = move || state.disabled();
                if state.ban_confirm.get() {
                    danger_confirm(
                        move || {
                            if state.busy.get() {
                                t!("infra4_ssh_banning")
                            } else {
                                t!("ssh.login_ban")
                            }
                        },
                        disabled,
                        move || state.submit_ban(),
                    )
                } else {
                    button_primary_state(
                        move || {
                            if state.busy.get() {
                                t!("infra4_creating")
                            } else {
                                t!("ssh.login_ban_dry_run")
                            }
                        },
                        disabled,
                        move || state.submit_ban(),
                    )
                    .into_element()
                }
            }));
            t!("ssh.login_ban_title")
        }
        Dialog::SaveSettings => {
            body = body.child(inline_alert(t!("infra5_ssh_save_scope"), || Tone::Warning));
            footer = footer.child(danger_confirm(
                move || {
                    if state.busy.get() {
                        t!("ssh.saving")
                    } else {
                        t!("ssh.save")
                    }
                },
                move || state.disabled(),
                move || state.save(),
            ));
            t!("infra5_ssh_save_title")
        }
        Dialog::Remove(index) => {
            body = body.child(
                text(t!("ssh.confirm", line = index + 1))
                    .text_size(px(13.0))
                    .text_color(move || theme().foreground),
            );
            body = body.child(state.info.with(|info| {
                info.as_ref()?
                    .keys
                    .iter()
                    .find(|key| key.index == index)
                    .map(|key| {
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                action_group()
                                    .child(status_badge(key.key_type.clone(), || Tone::Info))
                                    .child(td(key.comment.clone())),
                            )
                            .child(copyable(
                                td_mono(key.fingerprint.clone()),
                                t!("ssh.fingerprint"),
                                key.fingerprint.clone(),
                            ))
                    })
            }));
            footer = footer.child(danger_confirm(
                move || {
                    if state.busy.get() {
                        t!("infra4_deleting")
                    } else {
                        t!("ssh.remove")
                    }
                },
                move || state.disabled(),
                move || state.submit_key(dialog),
            ));
            t!("ssh.remove")
        }
    };
    body = body.child(dynamic(move || state.dialog_error.get().map(error_state)));
    modal_frame(
        ModalFrame::new(title, 540.0, close, body)
            .badge(badge_label, badge_tone)
            .footer(footer),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    fn overview() -> Overview {
        serde_json::from_value(json!({
            "available":true, "service":{"name":"sshd", "state":"active", "active":true},
            "config_path":"/test/sshd_config", "keys_path":"/test/authorized_keys",
            "settings":{
                "port":22, "permit_root_login":"prohibit-password", "password_authentication":"yes",
                "pubkey_authentication":"yes", "permit_empty_passwords":"no", "max_auth_tries":6, "x11_forwarding":"no"
            },
            "keys":[{"index":3, "key_type":"ssh-ed25519", "bits":256, "fingerprint":"SHA256:example", "comment":"alice"}]
        })).unwrap()
    }

    #[test]
    fn key_reload_preserves_edits_and_settings_require_integer_ranges() {
        crate::with_page_owner(|| {
            let state = SshState::new();
            state.populate(overview(), true);
            let form = state.form;
            form.root.set("forced-commands-only".into());
            form.port.set(Some(65535.0));
            form.tries.set(Some(100.0));
            state.populate(overview(), false);
            assert_eq!(
                form.payload().unwrap(),
                json!({
                    "port":65535,"permit_root_login":"forced-commands-only","password_authentication":"yes",
                    "pubkey_authentication":"yes","permit_empty_passwords":"no","max_auth_tries":100,"x11_forwarding":"no"
                })
            );
            for value in [None, Some(0.0), Some(1.5), Some(65536.0)] {
                form.port.set(value);
                assert!(form.payload().is_err());
            }
            form.port.set(Some(1.0));
            for value in [None, Some(0.0), Some(1.5), Some(101.0)] {
                form.tries.set(value);
                assert!(form.payload().is_err());
            }
            form.tries.set(Some(1.0));
            assert!(form.payload().is_ok());
        });
    }

    #[test]
    fn reject_multiline_or_private_key_before_post() {
        assert!(valid_line("ssh-ed25519 YQ== laptop"));
        for line in [
            "ssh-rsa",
            "ssh-rsa YQ==\n",
            "ssh-rsa YQ==\rX",
            "ssh-rsa YQ==\t",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
        ] {
            assert!(!valid_line(line));
        }
    }

    #[component]
    fn SshSurface() -> impl IntoElement {
        let state = SshState::new();
        state.populate(overview(), true);
        page_view(state)
    }

    #[component]
    fn SshLoginSurface() -> impl IntoElement {
        let state = SshState::new();
        state.populate(overview(), true);
        state.failures.set(Some(LoginFailures {
            source: "/var/log/auth.log".into(),
            available: true,
            total_failed: 12,
            total_success: 2,
            unique_ips: 1,
            top_ips: vec![SshIpStat {
                ip: "198.51.100.7".into(),
                failed: 12,
                success: 0,
                last_seen: "Dec 29 10:00".into(),
                banned: false,
                pending: false,
            }],
        }));
        page_view(state)
    }

    #[test]
    fn rendered_login_stats_show_ban_linkage_and_open_ban_modal() {
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(900.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<SshLoginSurface>(|| ()));
            let mounted = core.commit().unwrap().items;
            let has = |items: &[MountItem], key: &str| {
                items.iter().any(
                    |item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)),
                )
            };
            for key in [
                "ssh.login_stats",
                "198.51.100.7",
                "Dec 29 10:00",
                "/var/log/auth.log",
                "ssh.login_ban",
            ] {
                assert!(has(&mounted, key), "missing {key}");
            }
            let mut node = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.ends_with("ssh.login_ban") => {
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
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })
                    .unwrap();
            }
            core.component_event(node, EventKind::Press, &EventPayload::None);
            let changes = core.commit().unwrap().items;
            for key in ["ssh.login_ban_hint", "ssh.login_ban_confirm"] {
                assert!(has(&changes, key), "missing {key}");
            }
        }
    }

    #[test]
    fn rendered_ssh_page_opens_key_modal_and_shows_validation() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<SshSurface>(|| ()));
        let mut mounted = core.commit().unwrap().items;
        let has = |items: &[MountItem], key: &str| {
            items.iter().any(
                |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
            )
        };
        for key in ["ssh.active", "/test/sshd_config"] {
            assert!(has(&mounted, key), "missing {key}");
        }
        let press = |core: &mut Core<ApproxTextEngine>, mounted: &[MountItem], label: &str| {
            let mut node = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.ends_with(label) => Some(*id),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"));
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
            core.commit().unwrap().items
        };
        mounted.extend(press(&mut core, &mounted, "ssh.tab_settings"));
        for key in ["ssh.prohibit", "ssh.save"] {
            assert!(has(&mounted, key), "missing {key}");
        }
        mounted.extend(press(&mut core, &mounted, "ssh.tab_keys"));
        for key in ["SHA256:example", "alice"] {
            assert!(has(&mounted, key), "missing {key}");
        }
        for expected in ["ssh.key_hint", "ssh.err_key"] {
            let changes = press(&mut core, &mounted, "ssh.add");
            assert!(has(&changes, expected), "missing {expected}");
            mounted.extend(changes);
        }
    }
}
