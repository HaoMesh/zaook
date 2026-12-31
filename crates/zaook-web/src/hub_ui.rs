//! Shared hub DTOs and small display helpers used by Bot, Connector,
//! Approval, Connection and Health pages.
use nsh_base::theme;
use nsh_core::{prelude::*, t};
use serde::Deserialize;

use crate::{
    icons::Icon,
    pages::format_datetime_utc8,
    ui::{Tone, button_danger, button_secondary_state, icon_button, inline_alert},
    ui_layout::{BODY_SIZE, td_mono, td_muted, text_tooltip},
};

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Param {
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Tool {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub connector: String,
    #[serde(default)]
    pub classification: String,
    #[serde(default)]
    pub approval: String,
    #[serde(default)]
    pub permission: String,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub parameters: Vec<Param>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Connector {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub tools: Vec<Tool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Skill {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default_tools: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct ConnectionChoice {
    pub id: i64,
    pub name: String,
    pub kind: String,
}

pub(crate) fn permitted(permission: &str) -> bool {
    crate::auth_signals().is_none_or(|auth| {
        auth.permissions
            .with(|list| list.iter().any(|p| p == "*" || p == permission))
    })
}

pub(crate) fn visible(slug: &str) -> bool {
    match slug {
        "events" | "bots" | "connectors" | "approvals" => permitted("bots.read"),
        "channels" | "connections" => permitted("connections.read"),
        "resources" | "health-center" => permitted("system.read"),
        _ => true,
    }
}

pub(crate) fn is_write(tool: &Tool) -> bool {
    matches!(tool.classification.as_str(), "write" | "sensitive_write")
}

pub(crate) fn classification_view(class: &str) -> (String, Tone) {
    match class {
        "read" => (t!("platform6_read_only"), Tone::Info),
        "write" => (t!("platform6_write"), Tone::Warning),
        "sensitive_write" => (t!("platform6_sensitive_write"), Tone::Danger),
        _ => (t!("platform6_unknown_risk"), Tone::Muted),
    }
}

pub(crate) fn run_status(status: &str) -> (String, Tone) {
    match status {
        "queued" => (t!("platform6_status_queued"), Tone::Warning),
        "running" => (t!("platform6_status_running"), Tone::Success),
        "waiting_approval" => (t!("platform6_status_waiting_approval"), Tone::Warning),
        "succeeded" => (t!("platform6_status_completed"), Tone::Success),
        "failed" => (t!("platform6_status_failed"), Tone::Danger),
        "cancelled" => (t!("platform6_status_canceled"), Tone::Muted),
        "needs_attention" => (t!("platform6_status_attention"), Tone::Warning),
        _ => (t!("platform6_status_unknown"), Tone::Muted),
    }
}

pub(crate) fn approval_status(status: &str) -> (String, Tone) {
    match status {
        "pending" => (t!("platform6_status_pending"), Tone::Warning),
        "approved" => (t!("platform6_status_approved"), Tone::Success),
        "denied" => (t!("platform6_status_denied"), Tone::Danger),
        "expired" => (t!("platform6_status_expired"), Tone::Danger),
        _ => (t!("platform6_status_unknown"), Tone::Muted),
    }
}

pub(crate) fn stamp(ts: i64) -> String {
    if ts <= 0 {
        return t!("platform6_hub_stamp");
    }
    format_datetime_utc8(ts.saturating_mul(1000) as u64)
}

pub(crate) fn clip(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

pub(crate) fn working_label(
    label: impl Into<SharedString>,
    busy: impl Fn() -> bool + Copy + 'static,
) -> impl Fn() -> SharedString {
    let label = label.into();
    move || {
        if busy() {
            t!("infra4_processing").into()
        } else {
            label.clone()
        }
    }
}

pub(crate) fn danger_confirmation(
    label: impl Into<SharedString>,
    busy: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    let label = label.into();
    dynamic(move || {
        if busy() {
            button_secondary_state(t!("infra4_processing"), || true, || {}).into_element()
        } else {
            button_danger(label.clone(), press.clone()).into_element()
        }
    })
}

pub(crate) fn copyable_value(value: impl Into<SharedString>, label: &str) -> View {
    let value = value.into();
    if value.trim().is_empty() {
        return view().child(td_muted("—"));
    }
    let owner = Owner::current();
    let result = signal(None::<Result<(), String>>);
    let label = t!("platform5_copy_value", label = label);
    let copy = value.clone();
    view()
        .min_w(px(0.0))
        .max_w_full()
        .flex_col()
        .gap(px(4.0))
        .child(
            view()
                .min_w(px(0.0))
                .max_w_full()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    view()
                        .min_w(px(0.0))
                        .tooltip(text_tooltip(value.clone()))
                        .child(td_mono(value)),
                )
                .child(
                    icon_button(
                        Icon::Copy,
                        label.clone(),
                        || false,
                        || false,
                        move || {
                            crate::files_ui::copy_text(owner, &copy, move |tone, msg| {
                                result.set(Some(if tone == Tone::Success {
                                    Ok(())
                                } else {
                                    Err(msg)
                                }));
                            });
                        },
                    )
                    .tooltip(text_tooltip(label)),
                ),
        )
        .child(dynamic(move || {
            result.with(|result| match result {
                None => None,
                Some(Ok(())) => Some(inline_alert(t!("platform5_copy_requested"), || {
                    Tone::Success
                })),
                Some(Err(reason)) => Some(inline_alert(reason.clone(), || Tone::Danger)),
            })
        }))
}

/// Render long or untrusted text as wrapped fixed-width body lines.
pub(crate) fn pre_text(value: String) -> View {
    let lines: Vec<View> = value
        .lines()
        .map(|line| {
            let line = if line.is_empty() {
                " ".to_string()
            } else {
                line.to_string()
            };
            view().w_full().min_w(px(0.0)).child(
                text(line)
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px(BODY_SIZE))
                    .text_color(move || theme().foreground),
            )
        })
        .collect();
    view().w_full().min_w(px(0.0)).flex_col().children(lines)
}

pub(crate) fn paragraph(value: impl IntoReactive<SharedString> + 'static) -> View {
    view().w_full().min_w(px(0.0)).child(
        text(value)
            .w_full()
            .min_w(px(0.0))
            .text_size(px(BODY_SIZE))
            .text_color(move || theme().foreground),
    )
}

pub(crate) fn muted_text(value: impl IntoReactive<SharedString> + 'static) -> View {
    view().w_full().min_w(px(0.0)).child(
        text(value)
            .w_full()
            .min_w(px(0.0))
            .text_size(px(BODY_SIZE))
            .text_color(move || theme().muted_foreground),
    )
}

#[cfg(test)]
pub(crate) mod test_locale {
    use std::cell::Cell;
    use std::collections::HashMap;

    use nsh_core::{
        ApproxTextEngine, Core, Points, Size,
        element::{Environment, Root},
        i18n::Translations,
        platform::{Locale, Os},
        prelude::*,
    };

    pub(crate) fn core(size: Size<Points>) -> Core<ApproxTextEngine> {
        // The isolated Rust test roots do not receive the packaged locale.
        // UI captions use quoted scalars in the locale file.
        let mut sections = Vec::new();
        let mut messages = HashMap::new();
        for line in include_str!("../locales/zh-CN.yml").lines() {
            let trimmed = line.trim_start();
            let Some((key, value)) = trimmed.split_once(':') else {
                continue;
            };
            if key.starts_with('#') {
                continue;
            }
            sections.truncate((line.len() - trimmed.len()) / 2);
            if value.is_empty() {
                sections.push(key);
            } else if let Ok(value) = serde_json::from_str::<String>(value.trim()) {
                let key = sections
                    .iter()
                    .copied()
                    .chain([key])
                    .collect::<Vec<_>>()
                    .join(".");
                messages.insert(key, value);
            }
        }
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            locale: Locale::parse("zh-CN").unwrap(),
            ..Default::default()
        });
        core.set_translations(Translations::from_map(HashMap::from([(
            "zh-CN".to_owned(),
            messages,
        )])));
        core
    }

    thread_local! {
        static CURRENT: Cell<Option<fn()>> = Cell::new(None);
    }

    #[component]
    fn LocalizedTest() -> impl IntoElement {
        CURRENT.with(|test| {
            if let Some(test) = test.get() {
                test();
            }
        });
        view()
    }

    pub(crate) fn run(test: fn()) {
        CURRENT.with(|slot| slot.set(Some(test)));
        core(Size::new(Points(800.0), Points(600.0)))
            .mount_root(&Root::new::<LocalizedTest>(|| ()));
    }
}
