//! 首次上线检查清单：每项由真实 API/浏览器状态核验，进度通过 NSH Storage 持久化。
use nsh_base::theme;
use nsh_core::{prelude::*, storage::Storage, url_scheme::HistoryBehavior};

use crate::{
    api_get_authed,
    ui::{Tone, button_primary_state, button_secondary_state, card, status_badge},
    ui_layout::action_group,
};

const STORAGE_KEY: &str = "zaook.setup_checklist";
const ITEMS: [(&str, &str, u8); 4] = [
    ("setup.https", "#/settings", 1),
    ("setup.backup", "#/backups", 2),
    ("setup.notify", "#/settings", 4),
    ("setup.apps", "#/apps", 8),
];

#[derive(Clone, Copy)]
pub(crate) struct SetupChecklist {
    done: Signal<u8>,
    busy: Signal<bool>,
    error: Signal<Option<SharedString>>,
    dismissed: Signal<bool>,
}

impl SetupChecklist {
    pub(crate) fn new() -> Self {
        let saved = Storage::get_item(STORAGE_KEY)
            .and_then(|raw| raw.trim().parse::<u8>().ok())
            .unwrap_or(0);
        Self {
            done: signal(saved),
            busy: signal(false),
            error: signal(None),
            dismissed: signal(saved == 15),
        }
    }

    fn persist(self, bits: u8) {
        let _ = Storage::set_item(STORAGE_KEY, bits.to_string());
        self.done.set(bits);
        if bits == 15 {
            self.dismissed.set(true);
        }
    }

    pub(crate) fn check(self) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        let owner = Owner::current();
        owner.run(move || {
            crate::spawn_root(owner, async move {
                let mut bits = 0u8;
                let mut errors = Vec::new();
                #[cfg(target_arch = "wasm32")]
                {
                    let secure = web_sys::window()
                        .and_then(|w| w.location().protocol().ok())
                        .as_deref()
                        == Some("https:");
                    if secure {
                        bits |= 1;
                    }
                }
                match api_get_authed::<serde_json::Value>("/api/v1/backups").await {
                    Ok(value) => {
                        if value["data"]["items"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|i| i["status"] == "completed"))
                        {
                            bits |= 2;
                        }
                    }
                    Err(e) => errors.push(e),
                }
                match api_get_authed::<serde_json::Value>("/api/v1/system/metrics/alerts/notify")
                    .await
                {
                    Ok(value) => {
                        if value["data"]["config"]["channels"]
                            .as_array()
                            .is_some_and(|c| !c.is_empty())
                        {
                            bits |= 4;
                        }
                    }
                    Err(e) => errors.push(e),
                }
                match api_get_authed::<serde_json::Value>("/api/v1/apps/instances").await {
                    Ok(value) => {
                        if value["data"]["items"]
                            .as_array()
                            .is_some_and(|items| !items.is_empty())
                        {
                            bits |= 8;
                        }
                    }
                    Err(e) => errors.push(e),
                }
                let done = self.done.get_untracked();
                self.persist(done | bits);
                if !errors.is_empty() {
                    self.error.set(Some(SharedString::from(errors.join("；"))));
                }
                self.busy.set(false);
            });
        });
    }

    pub(crate) fn view(self) -> impl IntoElement {
        let dismissed = self.dismissed;
        dynamic(move || {
            if dismissed.get() {
                return button_secondary_state(
                    t!("setup.reopen"),
                    || false,
                    move || {
                        dismissed.set(false);
                    },
                )
                .into_element();
            }
            let done = self.done.get();
            let rows = ITEMS.iter().map(|&(label, route, mask)| {
                let ok = done & mask != 0;
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(status_badge(t!(label), move || {
                        if ok { Tone::Success } else { Tone::Muted }
                    }))
                    .child(button_secondary_state(
                        if ok { t!("setup.done") } else { t!("setup.go") },
                        || false,
                        move || {
                            let _ = set_app_url_with(route, HistoryBehavior::Push);
                        },
                    ))
                    .into_element()
            });
            card()
                .w_full()
                .flex_col()
                .gap(px(10.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            text(t!("setup.title"))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(status_badge(
                            t!("setup.progress", done = done.count_ones(), total = 4),
                            || Tone::Info,
                        )),
                )
                .child(view().flex_col().gap(px(6.0)).children(rows))
                .child(when(
                    move || self.error.with(|e| e.is_some()),
                    move || {
                        text(move || self.error.with(|e| e.clone().unwrap_or_default()))
                            .text_size(px(11.0))
                            .text_color(move || theme().destructive)
                    },
                ))
                .child(
                    action_group()
                        .child(button_primary_state(
                            t!("setup.check"),
                            move || self.busy.get(),
                            move || self.check(),
                        ))
                        .child(button_secondary_state(
                            t!("setup.dismiss"),
                            || false,
                            move || dismissed.set(true),
                        )),
                )
                .into_element()
        })
    }
}
