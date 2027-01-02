//! 安全设置扩展（P2-11）：后端已接入能力与集成入口的真实状态说明。
//!
//! 授权 IP 白名单、安全入口、TOTP、外部认证、API 密钥均为服务端真实能力；
//! 密码复杂度策略、密码过期时间、临时访问授权等当前后端无接口，明确标注
//! 「需服务端支持」，不渲染可操作的假开关。

use std::rc::Rc;

use nsh_base::{
    accordion, accordion_header, accordion_item, accordion_panel, accordion_trigger, theme,
};
use nsh_core::{prelude::*, t};
use serde::Deserialize;

use super::{feedback::busy_label, status_row::status_row};
use crate::{
    command_ui::bridge_message_tone,
    icons::{Icon, ui_icon},
    rbac_ui::can,
    ui::{Tone, button_secondary_state, card, inline_alert},
    ui_layout::{ModuleTab, action_group, loading_state, module_tabs},
};

const ACCESS_API: &str = "/api/v1/settings/access";

#[derive(Clone, Debug, Default, Deserialize)]
struct AccessSummary {
    #[serde(default)]
    allowlist: Vec<String>,
    #[serde(default)]
    entry_enabled: bool,
    #[serde(default)]
    proxied: bool,
}

#[derive(Clone, Copy)]
struct Form {
    loaded: Signal<bool>,
    busy: Signal<bool>,
    allowlist: Signal<Vec<String>>,
    entry_enabled: Signal<bool>,
    proxied: Signal<bool>,
    notice: Signal<Option<(SharedString, Tone)>>,
}

impl Form {
    fn new() -> Self {
        Self {
            loaded: signal(false),
            busy: signal(false),
            allowlist: signal(Vec::new()),
            entry_enabled: signal(false),
            proxied: signal(false),
            notice: signal(None),
        }
    }

    fn refresh(self) {
        if self.busy.get_untracked() {
            return;
        }
        let refreshing = self.loaded.get_untracked();
        self.busy.set(true);
        spawn(async move {
            let result = crate::api_get_authed::<AccessSummary>(ACCESS_API).await;
            self.busy.set(false);
            match result {
                Ok(data) => {
                    self.allowlist.set(data.allowlist);
                    self.entry_enabled.set(data.entry_enabled);
                    self.proxied.set(data.proxied);
                    self.loaded.set(true);
                    if refreshing {
                        self.notice
                            .set(Some((t!("core5_access_refreshed").into(), Tone::Success)));
                    }
                }
                Err(error) => self.notice.set(Some((error.into(), Tone::Danger))),
            }
        });
    }
}

fn jump(label: String, section: Signal<usize>, target: usize) -> Option<(String, Rc<dyn Fn()>)> {
    Some((label, Rc::new(move || section.set(target))))
}

fn accordion_block(
    expanded: Signal<Vec<SharedString>>,
    key: &'static str,
    title: String,
    content: View,
) -> impl IntoElement {
    let value = SharedString::from(key);
    let key_value = value.clone();
    let opened = move || expanded.with(|v| v.contains(&key_value));
    accordion_item()
        .value(value.clone())
        .child(
            accordion_header().child(
                accordion_trigger()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().muted.opacity(0.35))
                    .hover(|s| s.opacity(0.85))
                    .child(
                        text(title)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().foreground),
                    )
                    .child(dynamic(move || {
                        let chevron = if opened() {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        };
                        ui_icon(chevron, 14.0).text_color(move || theme().muted_foreground)
                    })),
            ),
        )
        .child(
            accordion_panel().reveal(true).child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(2.0))
                    .pt(px(6.0))
                    .child(content),
            ),
        )
}

/// 安全设置卡片：真实能力状态 + 集成入口 + 需服务端支持清单。
pub(super) fn security_card(section: Signal<usize>, permissions: Signal<Vec<String>>) -> View {
    let form = Form::new();
    bridge_message_tone(form.notice);
    form.refresh();

    let tab = signal(0_usize);
    let panel_ref = element_ref();
    let expanded = signal(vec![SharedString::from("login")]);

    let access_desc = move || {
        let list = form.allowlist.get();
        let base = if list.is_empty() {
            t!("security.access_unlimited")
        } else {
            t!("security.access_allowlist", list = list.join(", "))
        };
        let entry = if form.entry_enabled.get_untracked() {
            t!("security.access_entry_on")
        } else {
            t!("security.access_entry_off")
        };
        format!("{base} · {entry}")
    };

    let tabs_list = module_tabs(
        t!("security.title"),
        panel_ref,
        [
            ModuleTab::new(0_usize, t!("security.tab_server")),
            ModuleTab::new(1_usize, t!("security.tab_integration")),
            ModuleTab::new(2_usize, t!("security.tab_pending")),
        ],
        move || Some(tab.get()),
        move |next| tab.set(next),
    );

    let content = dynamic(move || match tab.get() {
        0 => view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(4.0))
            .child(when(
                move || form.busy.get() && !form.loaded.get(),
                move || loading_state(t!("core3_access_loading")),
            ))
            .child(when(
                move || form.loaded.get(),
                move || {
                    status_row(
                        t!("security.access_status"),
                        t!("security.enabled"),
                        Tone::Success,
                        access_desc(),
                        jump(t!("security.access_edit"), section, 10),
                    )
                },
            ))
            .child(status_row(
                t!("security.totp_title"),
                t!("security.enabled"),
                Tone::Success,
                t!("security.totp_desc"),
                jump(t!("security.totp_manage"), section, 3),
            ))
            .child(status_row(
                t!("security.ext_auth_title"),
                t!("security.enabled"),
                Tone::Success,
                t!("security.ext_auth_desc"),
                jump(t!("security.ext_auth_manage"), section, 12),
            ))
            .child(status_row(
                t!("security.api_keys_title"),
                t!("security.enabled"),
                Tone::Success,
                t!("security.api_keys_desc"),
                can(permissions, "users.manage")()
                    .then(|| jump(t!("security.api_keys_manage"), section, 6))
                    .flatten(),
            ))
            .child(status_row(
                t!("settings.sessions_title"),
                t!("security.enabled"),
                Tone::Success,
                t!("settings.sessions_desc"),
                jump(t!("settings.sessions_title"), section, 7),
            ))
            .into_element(),
        1 => accordion()
            .multiple(true)
            .value(expanded)
            .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
            .child(accordion_block(
                expanded,
                "login",
                t!("security.tab_server"),
                view().flex_col().child(status_row(
                    t!("security.ext_auth_title"),
                    t!("security.enabled"),
                    Tone::Success,
                    t!("security.ext_auth_desc"),
                    jump(t!("security.ext_auth_manage"), section, 12),
                )),
            ))
            .child(accordion_block(
                expanded,
                "integrations",
                t!("security.tab_integration"),
                view()
                    .flex_col()
                    .child(status_row(
                        t!("security.passkey"),
                        t!("security.unsupported"),
                        Tone::Muted,
                        t!("security.passkey_desc"),
                        None,
                    ))
                    .child(status_row(
                        t!("security.wechat"),
                        t!("security.unsupported"),
                        Tone::Muted,
                        t!("security.wechat_desc"),
                        jump(t!("security.ext_auth_manage"), section, 12),
                    ))
                    .child(status_row(
                        t!("security.mtls"),
                        t!("security.unsupported"),
                        Tone::Muted,
                        t!("security.mtls_desc"),
                        None,
                    )),
            ))
            .child(accordion_block(
                expanded,
                "transport",
                t!("security.ssl"),
                view()
                    .flex_col()
                    .child(status_row(
                        t!("security.basic_auth"),
                        t!("security.unsupported"),
                        Tone::Muted,
                        t!("security.basic_auth_desc"),
                        None,
                    ))
                    .child(status_row(
                        t!("security.no_port"),
                        t!("security.unsupported"),
                        Tone::Muted,
                        t!("security.no_port_desc"),
                        None,
                    ))
                    .child(status_row(
                        t!("security.ssl"),
                        t!("security.unsupported"),
                        Tone::Muted,
                        t!("security.ssl_desc"),
                        None,
                    ))
                    .child(status_row(
                        t!("security.security_alerts"),
                        t!("security.unsupported"),
                        Tone::Muted,
                        t!("security.security_alerts_desc"),
                        None,
                    )),
            ))
            .into_element(),
        _ => view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(4.0))
            .child(inline_alert(t!("security.pending_desc"), || Tone::Info))
            .child(status_row(
                t!("security.password_complexity"),
                t!("security.unsupported"),
                Tone::Muted,
                t!("security.password_complexity_desc"),
                None,
            ))
            .child(status_row(
                t!("security.password_expiry"),
                t!("security.unsupported"),
                Tone::Muted,
                t!("security.password_expiry_desc"),
                None,
            ))
            .child(status_row(
                t!("security.temp_access"),
                t!("security.unsupported"),
                Tone::Muted,
                t!("security.temp_access_desc"),
                None,
            ))
            .child(status_row(
                t!("security.unauth_status"),
                t!("security.unsupported"),
                Tone::Muted,
                t!("security.unauth_status_desc"),
                None,
            ))
            .child(status_row(
                t!("security.panel_alerts"),
                t!("security.unsupported"),
                Tone::Muted,
                t!("security.panel_alerts_desc"),
                None,
            ))
            .into_element(),
    });

    card()
        .w_full()
        .child(
            text(t!("security.title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("security.desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(tabs_list)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .role(AccessibilityRole::TabPanel)
                .element_ref(&panel_ref)
                .child(content),
        )
        .child(action_group().child(button_secondary_state(
            busy_label(t!("common.refresh"), t!("core5_refreshing"), move || {
                form.busy.get()
            }),
            move || form.busy.get(),
            move || form.refresh(),
        )))
}
