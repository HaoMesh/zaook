//! 面板内部 Webhook：仅允许当前个人会话触发已配置的巡检。
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use super::{BOTS, TRIGGERS, check_row, column, duration_label};
use crate::hub_ui::{
    copyable_value, danger_confirmation, muted_text, paragraph, pre_text, stamp, working_label,
};
use crate::ui::{
    Tone, button_danger_outline, button_primary_state, button_secondary_state, field_group,
    inline_alert, status_badge, text_field,
};
use crate::ui_layout::{
    action_group, empty_state, form_cell, form_grid, loading_state, section, table_panel,
    table_row, toolbar,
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
    deleting: Signal<Option<i64>>,
}

impl Panel {
    pub(super) fn new() -> Self {
        Self {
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
            deleting: signal(None),
        }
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
        self.deleting.set(None);
    }

    pub(super) fn refresh(self) {
        self.request(self.load());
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
            self.deleting.set(None);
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
                (false, Some(run)) => format!("已发起运行 #{run}，请在工作台刷新会话查看结果。"),
                (true, Some(run)) => format!("该事件已发起运行 #{run}，未重复执行。"),
                (_, None) => "事件已登记，未重复执行。请刷新查看运行记录。".to_string(),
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
    let locked =
        move || st.busy.get() || st.editor.with(Option::is_some) || st.deleting.get().is_some();
    let controls = action_group()
        .child(button_secondary_state("刷新", locked, move || {
            st.request(st.load())
        }))
        .child(when(
            move || st.can_manage.get(),
            move || {
                button_primary_state(
                    "新建 Webhook",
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
    let body = column().gap(px(8.0))
        .child(toolbar(dynamic(move || {
            if !st.loaded.get() {
                return if st.busy.get() {
                    loading_state(t!("platform5_hook_loading"))
                } else {
                    muted_text("尚未加载 Webhook 列表，请点击刷新。")
                };
            }
            let count = st.items.with(Vec::len);
            status_badge(format!("Webhook {count} / 10"), || Tone::Info)
        }), controls))
        .child(muted_text("使用本人的面板会话和 bots.run 权限。Cookie 请求需带 X-CSRF-Token；也可用个人会话 Bearer，不接受 API 密钥。"))
        .child(pre_text("Content-Type: application/json\n{\"event_id\":\"deploy-2026-12-31-01\"}".into()))
        .child(muted_text("仅提交 event_id（1–128 位英文字母、数字或 . _ : -），请求体不超过 1024 字节。同一 Webhook 的同一编号不会重复执行。试运行会真实执行并进入冷却。"))
        .child(when(move || st.loaded.get() && !st.bot_enabled.get(), || inline_alert("Bot 已停用，请先启用 Bot 再触发。", || Tone::Warning)))
        .child(when(move || st.loaded.get() && st.busy.get() && st.editor.with(Option::is_none) && st.deleting.with(Option::is_none), || status_badge(t!("infra4_processing"), || Tone::Info)))
        .child(dynamic(move || {
            if st.editor.with(Option::is_some) || st.deleting.with(Option::is_some) {
                return None;
            }
            let (message, ok) = st.message.get()?;
            Some(inline_alert(message, move || if ok { Tone::Success } else { Tone::Danger }).into_element())
        }))
        .child(dynamic(move || st.editor.get().map(|hook| editor(st, hook).into_element())))
        .child(when(
            move || {
                st.loaded.get()
                    && st.items.with(Vec::is_empty)
                    && st.editor.with(Option::is_none)
            },
            move || {
                empty_state(
                    "尚未配置 Webhook",
                    Some("创建后即可查看专属触发端点，并配置冷却时间与固定任务。".into()),
                    None,
                )
            },
        ))
        .child(when(move || st.items.with(|items| !items.is_empty()), move || {
            table_panel().child(each(st.items, |hook: &Hook| hook.id, move |hook: ReadSignal<Hook>, _| {
                dynamic(move || row(st, wide, hook.get()))
            }))
        }));
    section("内部 Webhook", Some("仅运行此 Bot 已绑定、当前账号有权使用的只读工具。事件编号只用于去重，不进入任务或模型。".into()), body)
}

fn validate_hook_input(
    name: &str,
    task: &str,
    cooldown: &str,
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
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| (60..=86400).contains(n))
        .ok_or_else(|| nsh_core::t!("bot_ui.hook_cooldown_invalid").to_string())?;
    Ok((name.to_string(), task.to_string(), seconds))
}

fn editor(st: Panel, hook: Hook) -> View {
    let id = (hook.id != 0).then_some(hook.id);
    let name = signal(hook.name);
    let task = signal(hook.task);
    let cooldown = signal(hook.cooldown_secs.to_string());
    let enabled = signal(hook.enabled);
    let busy = move || st.busy.get();
    let submit = move || {
        if st.busy.get_untracked() {
            return;
        }
        let input = validate_hook_input(
            &name.get_untracked(),
            &task.get_untracked(),
            &cooldown.get_untracked(),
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
                    "名称".into(),
                    text_field("例如：部署后巡检".into(), name, move |s| {
                        name.set(s)
                    })
                    .on_submit(move |_: &str| submit()),
                    Some("最多 64 字，同一 Bot 内不可重复。".into()),
                )))
                .child(form_cell(field_group(
                    "冷却时间（秒）".into(),
                    text_field("1800".into(), cooldown, move |s| cooldown.set(s)),
                    Some("60–86400 秒。".into()),
                ))),
        )
        .child(field_group(
            "固定任务（可选）".into(),
            text_field("例如：总结当前健康状态".into(), task, move |s| {
                task.set(s)
            })
            .multiline(true)
            .h(px(68.0)),
            Some("最多 500 字。留空时按 Webhook 名称发起巡检。".into()),
        ))
        .child(check_row(
            "启用 Webhook",
            move || enabled.get(),
            busy,
            move |on| enabled.set(on),
        ))
        .child(
            action_group()
                .child(button_primary_state(
                    working_label(
                        if id.is_some() {
                            "保存修改"
                        } else {
                            "创建 Webhook"
                        },
                        busy,
                    ),
                    move || busy() || name.with(|s| s.trim().is_empty()),
                    submit,
                ))
                .child(button_secondary_state("取消", busy, move || {
                    st.editor.set(None);
                    st.message.set(None);
                })),
        )
}

fn row(st: Panel, wide: Memo<bool>, hook: Hook) -> View {
    let id = hook.id;
    let enabled = hook.enabled;
    let last = match (hook.last_fired_at, hook.last_run_id) {
        (Some(at), Some(run)) => format!("上次触发 {} · 运行 #{run}", stamp(at)),
        (Some(at), None) => format!("{} 已登记事件，尚无运行编号", stamp(at)),
        _ => "尚未触发".into(),
    };
    let mut info = column()
        .gap(px(4.0))
        .child(
            action_group()
                .child(paragraph(hook.name.clone()))
                .child(status_badge(
                    if enabled { "已启用" } else { "已停用" },
                    move || if enabled { Tone::Success } else { Tone::Danger },
                )),
        )
        .child(copyable_value(endpoint(id), &t!("platform5_hook_endpoint")))
        .child(muted_text(format!(
            "冷却 {} · {last}",
            duration_label(hook.cooldown_secs)
        )));
    if !hook.task.is_empty() {
        info = info.child(muted_text(format!("固定任务：{}", hook.task)));
    }
    let busy = move || st.busy.get();
    let locked = move || busy() || st.editor.with(Option::is_some) || st.deleting.get().is_some();
    let mut actions = action_group().max_w_full().child(button_secondary_state(
        "试运行",
        move || locked() || !enabled || !st.can_run.get() || !st.bot_enabled.get(),
        move || st.run(id),
    ));
    if st.can_manage.get() {
        if st.deleting.get() == Some(id) {
            info = info
                .child(inline_alert(
                    t!("platform5_hook_delete_scope", name = hook.name.as_str()),
                    || Tone::Danger,
                ))
                .child(dynamic(move || {
                    st.message.get().and_then(|(message, ok)| {
                        (!ok).then(|| inline_alert(message, || Tone::Danger))
                    })
                }));
            actions = actions
                .child(button_secondary_state("取消", busy, move || {
                    st.deleting.set(None);
                    st.message.set(None);
                }))
                .child(danger_confirmation("确认删除", busy, move || {
                    st.remove(id)
                }));
        } else {
            actions = actions
                .child(button_secondary_state(
                    "编辑 / 启停",
                    locked,
                    move || {
                        st.message.set(None);
                        st.editor.set(Some(hook.clone()));
                    },
                ))
                .child(button_danger_outline("删除", locked, move || {
                    st.message.set(None);
                    st.deleting.set(Some(id));
                }));
        }
    }
    if wide.get() {
        table_row().child(toolbar(info, actions))
    } else {
        table_row().child(column().gap(px(6.0)).child(info).child(actions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_form_validates_name_task_and_cooldown_against_backend_limits() {
        crate::with_page_owner(|| {
            assert_eq!(
                validate_hook_input(" 部署后巡检 ", " 总结健康状态 ", " 1800 "),
                Ok(("部署后巡检".into(), "总结健康状态".into(), 1800))
            );
            assert_eq!(
                validate_hook_input("ok", "", "60"),
                Ok(("ok".into(), String::new(), 60))
            );
            assert_eq!(
                validate_hook_input("ok", "", "86400"),
                Ok(("ok".into(), String::new(), 86400))
            );
            assert!(validate_hook_input("", "", "60").is_err());
            assert!(validate_hook_input(&"a".repeat(65), "", "60").is_err());
            assert!(validate_hook_input("a\0b", "", "60").is_err());
            assert!(validate_hook_input("ok", &"x".repeat(501), "60").is_err());
            for bad in ["", "59", "86401", "-1", "1800.5", "1e3"] {
                assert!(validate_hook_input("ok", "", bad).is_err(), "{bad:?}");
            }
        });
    }
}
