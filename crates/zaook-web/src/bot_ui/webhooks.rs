//! 面板内部 Webhook：仅允许当前个人会话触发已配置的巡检。
use nsh_base::{
    alert_dialog, number_input, switch, table, table_body, table_cell, table_row, theme,
};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use super::{BOTS, TRIGGERS, column, duration_label};
use crate::hub_ui::{copyable_value, muted_text, paragraph, pre_text, stamp, working_label};
use crate::ui::{
    Tone, button_danger_outline, button_primary_state, button_secondary_state, field_group,
    inline_alert, status_badge, text_field,
};
use crate::ui_layout::{
    action_group, empty_state, form_cell, form_grid, loading_state, section, table_panel, td,
    toolbar,
};

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Hook {
    id: i64,
    name: String,
    task: String,
    cooldown_secs: i64,
    enabled: bool,
    last_fired_at: Option<i64>,
    last_run_id: Option<i64>,
}

#[derive(Deserialize)]
struct Hooks {
    items: Vec<Hook>,
    bot_enabled: bool,
    can_manage: bool,
    can_run: bool,
}

#[derive(Deserialize)]
struct Receipt {
    run_id: Option<i64>,
    duplicate: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Panel {
    owner: Owner,
    pub(super) bot_id: Signal<i64>,
    revision: Signal<u64>,
    items: Signal<Vec<Hook>>,
    can_run: Signal<bool>,
    can_manage: Signal<bool>,
    bot_enabled: Signal<bool>,
    pub(super) loaded: Signal<bool>,
    pub(super) busy: Signal<bool>,
    message: Signal<Option<(String, bool)>>,
    editor: Signal<Option<Hook>>,
    confirm: Signal<Option<DialogCloser>>,
    confirm_seq: Signal<u64>,
}

impl Panel {
    pub(super) fn new() -> Self {
        let panel = Self {
            owner: Owner::current(),
            bot_id: signal(0),
            revision: signal(0),
            items: signal(Vec::new()),
            can_run: signal(false),
            can_manage: signal(false),
            bot_enabled: signal(false),
            loaded: signal(false),
            busy: signal(false),
            message: signal(None),
            editor: signal(None),
            confirm: signal_with(None, SignalEquals::Never),
            confirm_seq: signal(0),
        };
        // 离开面板时收起原生确认框，之后到达的答复不再生效。
        panel.owner.run(|| cleanup(move || panel.drop_confirm()));
        panel
    }

    pub(super) fn switch_bot(self, bot_id: i64) {
        self.revision.update(|r| *r = r.wrapping_add(1));
        self.bot_id.set(bot_id);
        self.items.set(Vec::new());
        self.can_run.set(false);
        self.can_manage.set(false);
        self.bot_enabled.set(false);
        self.loaded.set(false);
        self.busy.set(false);
        self.message.set(None);
        self.editor.set(None);
        self.drop_confirm();
    }

    pub(super) fn refresh(self) {
        self.request(self.load());
    }

    fn drop_confirm(self) {
        if let Some(closer) = self.confirm.get_untracked() {
            self.confirm.set(None);
            self.confirm_seq.set(self.confirm_seq.get_untracked() + 1);
            closer.close();
        }
    }

    fn base(self) -> String {
        format!("{BOTS}/{}/hooks", self.bot_id.get_untracked())
    }

    fn request(self, action: impl Future<Output = Result<(), String>> + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        let revision = self.revision.get_untracked();
        self.busy.set(true);
        self.message.set(None);
        crate::spawn_root(self.owner, async move {
            if let Err(error) = action.await
                && revision == self.revision.get_untracked()
            {
                self.message.set(Some((error, false)));
            }
            if revision == self.revision.get_untracked() {
                self.busy.set(false);
            }
        });
    }

    async fn load(self) -> Result<(), String> {
        let revision = self.revision.get_untracked();
        let bot_id = self.bot_id.get_untracked();
        let data: Hooks = crate::api_get_authed(&self.base()).await?;
        if revision != self.revision.get_untracked() || bot_id != self.bot_id.get_untracked() {
            return Ok(());
        }
        self.can_manage.set(data.can_manage);
        self.can_run.set(data.can_run);
        self.bot_enabled.set(data.bot_enabled);
        self.items.set(data.items);
        self.loaded.set(true);
        Ok(())
    }

    fn save(self, id: Option<i64>, body: serde_json::Value) {
        let revision = self.revision.get_untracked();
        self.request(async move {
            let url = match id {
                Some(id) => format!("{}/{id}", self.base()),
                None => self.base(),
            };
            crate::api_post_ok_authed(&url, &body).await?;
            if self.revision.get_untracked() != revision {
                return Ok(());
            }
            self.editor.set(None);
            self.message.set(Some((t!("platform5_hook_saved"), true)));
            self.load().await
        });
    }

    fn remove(self, id: i64) {
        let revision = self.revision.get_untracked();
        self.request(async move {
            crate::api_delete_ok_authed(&format!("{}/{id}", self.base())).await?;
            if self.revision.get_untracked() != revision {
                return Ok(());
            }
            self.items
                .update(|items| items.retain(|item| item.id != id));
            self.message.set(Some((t!("platform5_hook_deleted"), true)));
            Ok(())
        });
    }

    fn run(self, id: i64) {
        let revision = self.revision.get_untracked();
        self.request(async move {
            let event_id = format!("panel-{id}-{}", crate::now_ms());
            let result: Receipt =
                crate::api_post_authed(&endpoint(id), &json!({"event_id": event_id})).await?;
            if self.revision.get_untracked() != revision {
                return Ok(());
            }
            let message = match (result.duplicate, result.run_id) {
                (false, Some(run)) => t!("platform6_hook_run", run = run),
                (true, Some(run)) => t!("platform6_hook_run_2", run = run),
                (_, None) => t!("platform6_hook_run_3"),
            };
            self.message.set(Some((message, true)));
            self.load().await
        });
    }
}

fn endpoint(id: i64) -> String {
    format!("{TRIGGERS}/hooks/{id}/run")
}

pub(super) fn panel(st: Panel, wide: Memo<bool>) -> View {
    let locked = move || st.busy.get() || st.editor.with(Option::is_some);
    let controls = action_group()
        .child(button_secondary_state(
            t!("common.refresh"),
            locked,
            move || st.request(st.load()),
        ))
        .child(when(
            move || st.can_manage.get(),
            move || {
                button_primary_state(
                    t!("platform6_hook_panel"),
                    move || locked() || st.items.with(|items| items.len() >= 10),
                    move || {
                        st.editor.set(Some(Hook {
                            id: 0,
                            name: String::new(),
                            task: String::new(),
                            enabled: true,
                            cooldown_secs: 1800,
                            last_fired_at: None,
                            last_run_id: None,
                        }));
                    },
                )
            },
        ));
    let body = column()
        .gap(px(8.0))
        .child(toolbar(
            dynamic(move || {
                if !st.loaded.get() {
                    return if st.busy.get() {
                        loading_state(t!("platform5_hook_loading"))
                    } else {
                        muted_text(t!("platform6_hook_panel_2"))
                    };
                }
                let count = st.items.with(Vec::len);
                status_badge(format!("Webhook {count} / 10"), || Tone::Info)
            }),
            controls,
        ))
        .child(muted_text(t!("platform6_hook_panel_3")))
        .child(pre_text(
            "Content-Type: application/json\n{\"event_id\":\"deploy-2026-12-31-01\"}".into(),
        ))
        .child(muted_text(t!("platform6_hook_panel_4")))
        .child(when(
            move || st.loaded.get() && !st.bot_enabled.get(),
            || inline_alert(t!("platform6_hook_panel_5"), || Tone::Warning),
        ))
        .child(when(
            move || st.loaded.get() && st.busy.get() && st.editor.with(Option::is_none),
            || status_badge(t!("infra4_processing"), || Tone::Info),
        ))
        .child(dynamic(move || {
            if st.editor.with(Option::is_some) {
                return None;
            }
            let (message, ok) = st.message.get()?;
            Some(
                inline_alert(
                    message,
                    move || if ok { Tone::Success } else { Tone::Danger },
                )
                .into_element(),
            )
        }))
        .child(dynamic(move || {
            st.editor.get().map(|hook| editor(st, hook).into_element())
        }))
        .child(when(
            move || {
                st.loaded.get() && st.items.with(Vec::is_empty) && st.editor.with(Option::is_none)
            },
            move || {
                empty_state(
                    t!("platform6_hook_panel_6"),
                    Some(t!("platform6_hook_panel_7")),
                    None,
                )
            },
        ))
        .child(when(
            move || st.items.with(|items| !items.is_empty()),
            move || {
                table_panel().child(
                    table()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .accessibility_label(t!("platform6_hook_panel_8"))
                        .child(table_body().w_full().min_w(px(0.0)).flex_col().child(each(
                            st.items,
                            |hook: &Hook| hook.id,
                            move |hook: ReadSignal<Hook>, _| {
                                dynamic(move || row(st, wide, hook.get()))
                            },
                        ))),
                )
            },
        ));
    section(
        t!("platform6_hook_panel_8"),
        Some(t!("platform6_hook_panel_9")),
        body,
    )
}

fn validate_hook_input(
    name: &str,
    task: &str,
    cooldown: Option<f64>,
) -> Result<(String, String, i64), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(nsh_core::t!("bot_ui.hook_name_invalid").to_string());
    }
    let task = task.trim();
    if task.chars().count() > 500 {
        return Err(nsh_core::t!("bot_ui.hook_task_invalid").to_string());
    }
    let seconds = cooldown
        .filter(|n| n.fract() == 0.0 && (60.0..=86400.0).contains(n))
        .map(|n| n as i64)
        .ok_or_else(|| nsh_core::t!("bot_ui.hook_cooldown_invalid").to_string())?;
    Ok((name.to_string(), task.to_string(), seconds))
}

fn editor(st: Panel, hook: Hook) -> View {
    let id = (hook.id != 0).then_some(hook.id);
    let name = signal(hook.name);
    let task = signal(hook.task);
    let cooldown = signal(Some(hook.cooldown_secs as f64));
    let enabled = signal(hook.enabled);
    let busy = move || st.busy.get();
    let submit = move || {
        if st.busy.get_untracked() {
            return;
        }
        let input = validate_hook_input(
            &name.get_untracked(),
            &task.get_untracked(),
            cooldown.get_untracked(),
        );
        let (name, task, seconds) = match input {
            Ok(value) => value,
            Err(error) => {
                st.message.set(Some((error, false)));
                return;
            }
        };
        st.save(id, json!({"name": name, "task": task, "enabled": enabled.get_untracked(), "cooldown_secs": seconds}));
    };
    column()
        .gap(px(8.0))
        .child(dynamic(move || {
            st.message
                .get()
                .and_then(|(message, ok)| (!ok).then(|| inline_alert(message, || Tone::Danger)))
        }))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("platform6_hook_editor"),
                    text_field(t!("platform6_hook_editor_2"), name, move |s| name.set(s))
                        .on_submit(move |_: &str| submit()),
                    Some(t!("platform6_hook_editor_3")),
                )))
                .child(form_cell(field_group(
                    t!("platform6_hook_editor_4"),
                    number_input()
                        .w_full()
                        .h(px(32.0))
                        .app_class(
                            "flex-row items-center rounded-md border border-input bg-background disabled:opacity-50",
                        )
                        .input_class("flex-1 text-center text-foreground text-sm")
                        .input_style(|s| s.h(px(30.0)))
                        .accessibility_label(t!("platform6_hook_editor_4"))
                        .step(60.0)
                        .decrement_button(td("−"))
                        .increment_button(td("+"))
                        .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
                        .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
                        .disabled(busy)
                        .value(move || cooldown.get())
                        .on_change(move |value: &Option<f64>| cooldown.set(*value)),
                    Some(t!("platform6_hook_editor_5")),
                ))),
        )
        .child(field_group(
            t!("platform6_hook_editor_6"),
            text_field(t!("platform6_hook_editor_7"), task, move |s| task.set(s))
                .multiline(true)
                .h(px(68.0)),
            Some(t!("platform6_hook_editor_8")),
        ))
        .child(
            switch()
                .checked(move || enabled.get())
                .disabled(busy)
                .accessibility_label(t!("platform6_hook_editor_9"))
                .track_class("w-10 h-6 rounded-full bg-input checked:bg-primary transition-colors")
                .thumb_class(
                    "w-5 h-5 rounded-full bg-background checked:translate-x-4 transition-transform",
                )
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .on_change(move |on: &bool| enabled.set(*on))
                .child(
                    text(t!("platform6_hook_editor_9"))
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground),
                ),
        )
        .child(
            action_group()
                .child(button_primary_state(
                    working_label(
                        if id.is_some() {
                            t!("platform6_bot_memory_editor_3")
                        } else {
                            t!("platform6_hook_editor_10")
                        },
                        busy,
                    ),
                    move || busy() || name.with(|s| s.trim().is_empty()),
                    submit,
                ))
                .child(button_secondary_state(
                    t!("common.cancel"),
                    busy,
                    move || {
                        st.editor.set(None);
                        st.message.set(None);
                    },
                )),
        )
}

fn row(st: Panel, wide: Memo<bool>, hook: Hook) -> impl IntoElement {
    let id = hook.id;
    let enabled = hook.enabled;
    let last = match (hook.last_fired_at, hook.last_run_id) {
        (Some(at), Some(run)) => t!("platform6_hook_row", time = stamp(at), run = run),
        (Some(at), None) => t!("platform6_hook_row_2", time = stamp(at)),
        _ => t!("platform6_bot_trigger_row"),
    };
    let mut info = column()
        .gap(px(4.0))
        .child(
            action_group()
                .child(paragraph(hook.name.clone()))
                .child(status_badge(
                    if enabled {
                        t!("intercept.enabled")
                    } else {
                        t!("intercept.disabled")
                    },
                    move || if enabled { Tone::Success } else { Tone::Danger },
                )),
        )
        .child(copyable_value(endpoint(id), &t!("platform5_hook_endpoint")))
        .child(muted_text(t!(
            "platform6_hook_row_3",
            value = duration_label(hook.cooldown_secs),
            last = last
        )));
    if !hook.task.is_empty() {
        info = info.child(muted_text(t!("platform6_hook_row_4", task = hook.task)));
    }
    let busy = move || st.busy.get();
    let locked = move || busy() || st.editor.with(Option::is_some);
    let mut actions = action_group().max_w_full().child(button_secondary_state(
        t!("platform6_hook_row_5"),
        move || locked() || !enabled || !st.can_run.get() || !st.bot_enabled.get(),
        move || st.run(id),
    ));
    if st.can_manage.get() {
        let delete_hook = hook.clone();
        actions = actions
            .child(button_secondary_state(
                t!("platform6_hook_row_6"),
                locked,
                move || {
                    st.message.set(None);
                    st.editor.set(Some(hook.clone()));
                },
            ))
            .child(button_danger_outline(
                t!("common.delete"),
                locked,
                move || {
                    st.message.set(None);
                    confirm_delete(st, delete_hook.clone());
                },
            ));
    }
    let mut row = table_row();
    row = if wide.get() {
        row.child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(toolbar(info, actions)),
        )
    } else {
        row.child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(column().gap(px(6.0)).child(info).child(actions)),
        )
    };
    row
}

/// 删除 Webhook：原生确认框承接，只有明确选择删除才发请求。
fn confirm_delete(st: Panel, hook: Hook) {
    if st.busy.get_untracked() {
        return;
    }
    st.drop_confirm();
    let revision = st.revision.get_untracked();
    let id = hook.id;
    let shown = alert_dialog()
        .description(t!("platform5_hook_delete_scope", name = hook.name))
        .cancel("cancel", t!("common.cancel"))
        .destructive("delete", t!("intercept.delete_confirm"))
        .close_on_escape(true)
        .show();
    let Some(closer) = shown.closer() else {
        return;
    };
    let seq = st.confirm_seq.get_untracked() + 1;
    st.confirm_seq.set(seq);
    st.confirm.set(Some(closer));
    crate::spawn_root(st.owner, async move {
        let reply = shown.await;
        if st.confirm_seq.get_untracked() != seq {
            return;
        }
        st.confirm.set(None);
        if revision == st.revision.get_untracked()
            && reply.is_ok_and(|answer| answer.action.as_deref() == Some("delete"))
        {
            st.remove(id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_form_validates_name_task_and_cooldown_against_backend_limits() {
        crate::with_page_owner(|| {
            assert_eq!(
                validate_hook_input(" 部署后巡检 ", " 总结健康状态 ", Some(1800.0)),
                Ok(("部署后巡检".into(), "总结健康状态".into(), 1800))
            );
            assert_eq!(
                validate_hook_input("ok", "", Some(60.0)),
                Ok(("ok".into(), String::new(), 60))
            );
            assert_eq!(
                validate_hook_input("ok", "", Some(86_400.0)),
                Ok(("ok".into(), String::new(), 86400))
            );
            assert!(validate_hook_input("", "", Some(60.0)).is_err());
            assert!(validate_hook_input(&"a".repeat(65), "", Some(60.0)).is_err());
            assert!(validate_hook_input("a\0b", "", Some(60.0)).is_err());
            assert!(validate_hook_input("ok", &"x".repeat(501), Some(60.0)).is_err());
            for bad in [None, Some(59.0), Some(86_401.0), Some(-1.0), Some(1800.5)] {
                assert!(validate_hook_input("ok", "", bad).is_err(), "{bad:?}");
            }
        });
    }
}
