//! 首次上线检查清单：每项由真实 API/浏览器状态核验，进度通过 NSH Storage 持久化。
use nsh_base::{progress, theme};
use nsh_core::{prelude::*, storage::Storage};
use serde_json::Value;

use crate::{
    api_get_authed,
    icons::{Icon, ui_icon},
    ui::{Tone, button_secondary_state, card, inline_alert, status_badge, tone_fg},
};

const STORAGE_KEY: &str = "zaook.setup_checklist";
const DISMISSED_KEY: &str = "zaook.setup_checklist.dismissed";

#[derive(Clone, Copy)]
pub(crate) enum SetupJump {
    Access,
    Backups,
    Notifications,
    Apps,
}

#[derive(Clone, Copy)]
struct SetupItem {
    title: &'static str,
    hint: &'static str,
    endpoint: &'static str,
    target: SetupJump,
}

const ITEMS: [SetupItem; 4] = [
    SetupItem {
        title: "setup.https",
        hint: "setup.https_hint",
        endpoint: "/api/v1/settings/access",
        target: SetupJump::Access,
    },
    SetupItem {
        title: "setup.backup",
        hint: "setup.backup_hint",
        endpoint: "/api/v1/backups",
        target: SetupJump::Backups,
    },
    SetupItem {
        title: "setup.notify",
        hint: "setup.notify_hint",
        endpoint: "/api/v1/system/metrics/alerts/notify",
        target: SetupJump::Notifications,
    },
    SetupItem {
        title: "setup.apps",
        hint: "setup.apps_hint",
        endpoint: "/api/v1/apps/instances",
        target: SetupJump::Apps,
    },
];
const ALL_DONE: u8 = (1 << ITEMS.len()) - 1;

impl SetupItem {
    async fn check(self) -> Option<bool> {
        let response = api_get_authed::<Value>(self.endpoint).await;
        // HTTPS 本身足以确认此项，即使读取可信代理状态失败。
        #[cfg(target_arch = "wasm32")]
        if matches!(self.target, SetupJump::Access)
            && web_sys::window()
                .and_then(|window| window.location().protocol().ok())
                .as_deref()
                == Some("https:")
        {
            return Some(true);
        }
        let data = response.ok()?;
        match self.target {
            SetupJump::Access => data["proxied"].as_bool(),
            SetupJump::Backups => data["items"]
                .as_array()
                .map(|items| items.iter().any(|item| item["status"] == "completed")),
            SetupJump::Notifications => data["config"]["channels"]
                .as_array()
                .map(|channels| !channels.is_empty()),
            SetupJump::Apps => data["items"].as_array().map(|items| !items.is_empty()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SetupChecklist {
    owner: Owner,
    done: Signal<u8>,
    busy: Signal<bool>,
    failed: Signal<u8>,
    dismissed: Signal<bool>,
    checked: Signal<bool>,
}

impl SetupChecklist {
    pub(crate) fn new() -> Self {
        let saved = Storage::get_item(STORAGE_KEY)
            .and_then(|raw| raw.trim().parse::<u8>().ok())
            .unwrap_or(0);
        Self {
            owner: Owner::current(),
            done: signal(saved & ALL_DONE),
            busy: signal(false),
            failed: signal(0),
            dismissed: signal(Storage::get_item(DISMISSED_KEY).as_deref() == Some("1")),
            checked: signal(false),
        }
    }

    fn set_dismissed(self, dismissed: bool) {
        let _ = Storage::set_item(DISMISSED_KEY, if dismissed { "1" } else { "0" });
        self.dismissed.set(dismissed);
    }

    fn check(self, silent: bool) {
        if self.busy.get_untracked() {
            return;
        }
        self.checked.set(true);
        self.busy.set(true);
        self.failed.set(0);
        crate::spawn_root(self.owner, async move {
            let checks = ITEMS.map(|item| spawn(item.check()));
            let previous = self.done.get_untracked();
            let mut done = previous;
            let mut failed = 0;
            for (index, check) in checks.into_iter().enumerate() {
                let mask = 1 << index;
                match check.await {
                    Some(true) => done |= mask,
                    Some(false) => done &= !mask,
                    None => failed |= mask,
                }
            }
            if done != previous {
                let _ = Storage::set_item(STORAGE_KEY, done.to_string());
            }
            batch(|| {
                self.done.set(done);
                self.failed.set(if silent { 0 } else { failed });
                self.busy.set(false);
            });
        });
    }

    pub(crate) fn view(
        self,
        wide: Memo<bool>,
        on_jump: impl Fn(SetupJump) + Clone + 'static,
    ) -> impl IntoElement {
        let expanded = move || !self.dismissed.get();
        effect(move || {
            if expanded() && !self.checked.get_untracked() {
                self.check(true);
            }
        });

        let count = move || self.done.get().count_ones();
        let complete = move || self.done.get() == ALL_DONE;
        let progress_label = move || t!("setup.progress", done = count(), total = ITEMS.len());
        let toggle_label = move || {
            if !expanded() {
                t!("setup.reopen")
            } else if complete() {
                t!("setup.collapse_complete")
            } else {
                t!("setup.dismiss")
            }
        };

        card()
            .w_full()
            .py(move || if expanded() { px(12.0) } else { px(8.0) })
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .min_w(px(0.0))
                    .gap(px(8.0))
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .flex_grow(1.0)
                            .items_center()
                            .min_w(px(0.0))
                            .gap(px(8.0))
                            .style_when(expanded, |s| s.justify_between())
                            .child(
                                text(t!("setup.title"))
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().card_foreground),
                            )
                            .child(status_badge(progress_label, move || {
                                if complete() {
                                    Tone::Success
                                } else if count() == 0 {
                                    Tone::Muted
                                } else {
                                    Tone::Info
                                }
                            })),
                    )
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .min_w(px(0.0))
                            .gap(px(6.0))
                            .child(when(expanded, move || {
                                button_secondary_state(
                                    move || {
                                        if self.busy.get() {
                                            t!("setup.checking")
                                        } else {
                                            t!("setup.check")
                                        }
                                    },
                                    move || self.busy.get(),
                                    move || self.check(false),
                                )
                                .busy(move || self.busy.get())
                                .flex_row_reverse()
                                .gap(px(6.0))
                                .border(px(0.0))
                                .focus_visible(|s| s.ring(px(2.0)).ring_color(move || theme().ring))
                                .child(ui_icon(Icon::Refresh, 14.0))
                            }))
                            .child(
                                button_secondary_state(
                                    toggle_label,
                                    || false,
                                    move || {
                                        self.set_dismissed(!self.dismissed.get_untracked());
                                    },
                                )
                                .expanded(move || Some(expanded()))
                                .focus_visible(|s| {
                                    s.ring(px(2.0)).ring_color(move || theme().ring)
                                }),
                            ),
                    ),
            )
            .child(when(expanded, move || {
                view()
                    .min_w(px(0.0))
                    .gap(px(10.0))
                    .child(
                        progress()
                            .value(move || 100.0 * count() as f32 / ITEMS.len() as f32)
                            .accessibility_label(move || Some(progress_label().into()))
                            .track_style(|s| {
                                s.w_full()
                                    .h(px(4.0))
                                    .rounded_full()
                                    .bg(theme().muted)
                                    .overflow_hidden()
                            })
                            .indicator_class("motion-safe:transition-all")
                            .indicator_style(move |s| {
                                s.h_full().rounded_full().bg(if complete() {
                                    tone_fg(Tone::Success)
                                } else {
                                    theme().primary
                                })
                            }),
                    )
                    .child(when(
                        move || complete() && self.failed.get() == 0,
                        || inline_alert(t!("setup.complete"), || Tone::Success),
                    ))
                    .child(when(
                        move || self.failed.get() != 0,
                        move || inline_alert(move || self.failure_label(), || Tone::Warning),
                    ))
                    .child(
                        view()
                            .grid()
                            .grid_cols(move || if wide.get() { 2_u16 } else { 1 })
                            .style_when(wide, |s| s.grid_rows(2_u16))
                            .items_stretch()
                            .min_w(px(0.0))
                            .gap(px(8.0))
                            .children(
                                ITEMS.into_iter().enumerate().map(|(index, item)| {
                                    self.item_card(index, item, on_jump.clone())
                                }),
                            ),
                    )
            }))
    }

    fn failure_label(self) -> String {
        let failed = self.failed.get();
        let items = ITEMS
            .iter()
            .enumerate()
            .filter(|(index, _)| failed & (1 << *index) != 0)
            .map(|(_, item)| t!(item.title))
            .collect::<Vec<_>>()
            .join("、");
        t!("setup.check_error", items = items)
    }

    fn item_card(
        self,
        index: usize,
        item: SetupItem,
        on_jump: impl Fn(SetupJump) + 'static,
    ) -> View {
        let ready = move || self.done.get() & (1 << index) != 0;
        let action_label = move || {
            if ready() {
                t!("setup.view")
            } else {
                t!("setup.go")
            }
        };
        card()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(8.0))
            .bg(move || theme().muted.opacity(0.35))
            .child(
                view()
                    .flex_row()
                    .flex_grow(1.0)
                    .min_w(px(0.0))
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        view()
                            .w(px(24.0))
                            .h(px(24.0))
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .border_1()
                            .border_color(move || {
                                if ready() {
                                    tone_fg(Tone::Success).opacity(0.25)
                                } else {
                                    theme().border
                                }
                            })
                            .style_when(ready, |s| {
                                s.bg(move || tone_fg(Tone::Success).opacity(0.14))
                            })
                            .child(
                                when(ready, || {
                                    ui_icon(Icon::Check, 14.0)
                                        .text_color(move || tone_fg(Tone::Success))
                                })
                                .otherwise(move || {
                                    text((index + 1).to_string())
                                        .text_size(px(12.0))
                                        .text_color(move || theme().muted_foreground)
                                }),
                            ),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(2.0))
                            .child(
                                text(t!(item.title))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().card_foreground),
                            )
                            .child(
                                text(t!(item.hint))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    ),
            )
            .child(
                view()
                    .ms(auto())
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(when(ready, || {
                        status_badge(t!("setup.done"), || Tone::Success)
                    }))
                    .child(
                        button_secondary_state(
                            action_label,
                            || false,
                            move || on_jump(item.target),
                        )
                        .accessibility_label(move || {
                            Some(
                                t!(
                                    "setup.item_action",
                                    action = action_label(),
                                    item = t!(item.title)
                                )
                                .into(),
                            )
                        })
                        .style_when(ready, |s| {
                            s.border(px(0.0))
                                .bg(move || theme().background.opacity(0.0))
                        })
                        .focus_visible(|s| s.ring(px(2.0)).ring_color(move || theme().ring)),
                    ),
            )
    }
}
