//! 面板入口与访问设置（P2-12）：面板端口、安全入口、绑定域名、面板 SSL、
//! API 接口、菜单隐藏、开发者模式的合并分组，按真实后端能力接线。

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
    rbac_ui::{ApiKeyListData, can},
    ui::{Tone, button_secondary_state, card, inline_alert},
    ui_layout::{ModuleTab, action_group, loading_state, module_tabs},
};

const ACCESS_API: &str = "/api/v1/settings/access";
const API_KEYS_API: &str = "/api/v1/api-keys";

#[derive(Clone, Debug, Default, Deserialize)]
struct AccessSummary {
    #[serde(default)]
    entry_enabled: bool,
    #[serde(default)]
    allowlist: Vec<String>,
}

#[derive(Clone, Copy)]
struct Form {
    loaded: Signal<bool>,
    busy: Signal<bool>,
    entry_enabled: Signal<bool>,
    allowlist_count: Signal<usize>,
    api_key_count: Signal<usize>,
    notice: Signal<Option<(SharedString, Tone)>>,
}

impl Form {
    fn new() -> Self {
        Self {
            loaded: signal(false),
            busy: signal(false),
            entry_enabled: signal(false),
            allowlist_count: signal(0),
            api_key_count: signal(0),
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
            let access = crate::api_get_authed::<AccessSummary>(ACCESS_API).await;
            let keys = crate::api_get_authed::<ApiKeyListData>(API_KEYS_API).await;
            self.busy.set(false);
            match (access, keys) {
                (Ok(a), Ok(k)) => {
                    self.entry_enabled.set(a.entry_enabled);
                    self.allowlist_count.set(a.allowlist.len());
                    self.api_key_count.set(k.items.len());
                    self.loaded.set(true);
                    if refreshing {
                        self.notice
                            .set(Some((t!("core5_access_refreshed").into(), Tone::Success)));
                    }
                }
                (Err(e), _) | (_, Err(e)) => self.notice.set(Some((e.into(), Tone::Danger))),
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

/// 面板入口与访问设置卡片。
pub(super) fn entry_card(section: Signal<usize>, permissions: Signal<Vec<String>>) -> View {
    let form = Form::new();
    bridge_message_tone(form.notice);
    form.refresh();

    let tab = signal(0_usize);
    let panel_ref = element_ref();
    let expanded = signal(vec![SharedString::from("entry")]);

    let tabs_list = module_tabs(
        t!("panel_entry.title"),
        panel_ref,
        [
            ModuleTab::new(0_usize, t!("panel_entry.tab_ready")),
            ModuleTab::new(1_usize, t!("panel_entry.tab_pending")),
        ],
        move || Some(tab.get()),
        move |next| tab.set(next),
    );

    let content = dynamic(move || match tab.get() {
        0 => accordion()
            .multiple(true)
            .value(expanded)
            .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
            .child(accordion_block(
                expanded,
                "entry",
                t!("panel_entry.entry"),
                view()
                    .w_full()
                    .flex_col()
                    .child(when(
                        move || form.busy.get() && !form.loaded.get(),
                        move || loading_state(t!("core3_access_loading")),
                    ))
                    .child(when(
                        move || form.loaded.get(),
                        move || {
                            let state = if form.entry_enabled.get_untracked() {
                                t!("security.access_entry_on")
                            } else {
                                t!("security.access_entry_off")
                            };
                            status_row(
                                t!("panel_entry.entry"),
                                t!("panel_entry.support_badge"),
                                Tone::Success,
                                t!("panel_entry.entry_state", state = state),
                                jump(t!("panel_entry.entry_manage"), section, 10),
                            )
                        },
                    )),
            ))
            .child(accordion_block(
                expanded,
                "api",
                t!("panel_entry.api"),
                view().w_full().flex_col().child(status_row(
                    t!("panel_entry.api"),
                    t!("panel_entry.support_badge"),
                    Tone::Success,
                    t!(
                        "panel_entry.api_keys_count",
                        count = form.api_key_count.get()
                    ),
                    can(permissions, "users.manage")()
                        .then(|| jump(t!("panel_entry.api_manage"), section, 6))
                        .flatten(),
                )),
            ))
            .into_element(),
        _ => view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(4.0))
            .child(inline_alert(t!("panel_entry.pending_desc"), || Tone::Info))
            .child(status_row(
                t!("panel_entry.port"),
                t!("panel_entry.unsupported_badge"),
                Tone::Muted,
                t!("panel_entry.port_desc"),
                None,
            ))
            .child(status_row(
                t!("panel_entry.domain"),
                t!("panel_entry.unsupported_badge"),
                Tone::Muted,
                t!("panel_entry.domain_desc"),
                None,
            ))
            .child(status_row(
                t!("panel_entry.ssl"),
                t!("panel_entry.unsupported_badge"),
                Tone::Muted,
                t!("panel_entry.ssl_desc"),
                None,
            ))
            .child(status_row(
                t!("panel_entry.menu_hide"),
                t!("panel_entry.unsupported_badge"),
                Tone::Muted,
                t!("panel_entry.menu_hide_desc"),
                None,
            ))
            .child(status_row(
                t!("panel_entry.developer"),
                t!("panel_entry.unsupported_badge"),
                Tone::Muted,
                t!("panel_entry.developer_desc"),
                None,
            ))
            .into_element(),
    });

    card()
        .w_full()
        .child(
            text(t!("panel_entry.title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("panel_entry.desc"))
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
