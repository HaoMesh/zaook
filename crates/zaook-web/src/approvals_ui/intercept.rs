//! 审批中心的拦截规则和最近的工具调用决定。

use std::rc::Rc;

use nsh_base::{
    SelectItem, accordion, accordion_header, accordion_item, accordion_panel, accordion_trigger,
    theme,
};
use nsh_core::{prelude::*, t};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{WRITE_TOOL_PARAMS, code_block, section_heading};
use crate::{
    api_delete_ok_authed, api_get_authed, api_post_ok_authed, api_put_authed,
    hub_ui::{copyable_value, danger_confirmation, muted_text, paragraph, stamp, working_label},
    icons::Icon,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
        choice_field, field_group, icon_button, inline_alert, modal_frame, status_badge,
        text_field,
    },
    ui_layout::{
        SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid, loading_state,
        table_head, table_panel, table_row, th, toolbar,
    },
};

const RULES: &str = "/api/v1/tooling/intercept-rules";
const DECISIONS: &str = "/api/v1/tooling/gate-decisions?limit=50";

#[derive(Clone, Deserialize, PartialEq)]
struct RuleList {
    items: Vec<Rule>,
    can_manage: bool,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Rule {
    id: i64,
    created_at: i64,
    #[serde(flatten)]
    spec: RuleSpec,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct RuleSpec {
    name: String,
    kind: String,
    pattern: String,
    action: String,
    enabled: bool,
}

impl RuleSpec {
    fn validated(mut self) -> Result<Self, &'static str> {
        self.name = self.name.trim().to_owned();
        if !(1..=64).contains(&self.name.chars().count()) || self.name.chars().any(char::is_control)
        {
            return Err("intercept.invalid_name");
        }
        if !matches!(self.action.as_str(), "ask" | "deny") {
            return Err("intercept.invalid_action");
        }
        let is_write = |id: &str| WRITE_TOOL_PARAMS.iter().any(|(tool, _)| *tool == id);
        match self.kind.as_str() {
            "tool" if is_write(&self.pattern) => (),
            "argv_prefix" => {
                let tokens = serde_json::from_str::<Vec<String>>(&self.pattern)
                    .map_err(|_| "intercept.invalid_prefix")?;
                if !(1..=8).contains(&tokens.len()) || tokens.iter().any(|s| s.trim().is_empty()) {
                    return Err("intercept.invalid_prefix");
                }
                if !is_write(&tokens[0]) {
                    return Err("intercept.invalid_tool");
                }
                // Only normalize JSON syntax. Argument whitespace and position affect matching.
                self.pattern =
                    serde_json::to_string(&tokens).map_err(|_| "intercept.invalid_prefix")?;
            }
            _ => return Err("intercept.invalid_tool"),
        }
        Ok(self)
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct History {
    items: Vec<Decision>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Decision {
    id: i64,
    bot_id: i64,
    run_id: i64,
    tool_id: String,
    rule_id: Option<i64>,
    decision: String,
    decided_by: String,
    arguments_hash: String,
    created_at: i64,
}

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Edit(Option<i64>),
    Toggle(i64),
    Delete(i64),
}

#[derive(Clone, Copy)]
pub(super) struct State {
    owner: Owner,
    rules: Signal<Option<Result<RuleList, String>>>,
    history: Signal<Option<Result<History, String>>>,
    request: Signal<u64>,
    dialog: Signal<Option<Dialog>>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
    saving: Signal<bool>,
}

impl State {
    pub(super) fn new() -> Self {
        let state = Self {
            owner: Owner::current(),
            rules: signal(None),
            history: signal(None),
            request: signal(0),
            dialog: signal(None),
            error: signal(None),
            notice: signal(None),
            saving: signal(false),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        state
    }

    pub(super) fn refresh(self) {
        if self.dialog.get_untracked().is_some() {
            return;
        }
        let request = self.request.get_untracked() + 1;
        self.request.set(request);
        self.rules.set(None);
        self.history.set(None);
        crate::spawn_root(self.owner, async move {
            let result = api_get_authed(RULES).await;
            if self.request.get_untracked() == request {
                self.rules.set(Some(result));
            }
        });
        crate::spawn_root(self.owner, async move {
            let result = api_get_authed(DECISIONS).await;
            if self.request.get_untracked() == request {
                self.history.set(Some(result));
            }
        });
    }

    fn can_manage(self) -> bool {
        self.rules
            .with_untracked(|rules| matches!(rules, Some(Ok(list)) if list.can_manage))
    }

    fn show(self, dialog: Option<Dialog>) {
        if !self.saving.get_untracked() && (dialog.is_none() || self.can_manage()) {
            self.error.set(None);
            self.dialog.set(dialog);
        }
    }

    fn mutate(self, notice: String, operation: impl Future<Output = Result<(), String>> + 'static) {
        if self.saving.get_untracked() || !self.can_manage() {
            return;
        }
        self.saving.set(true);
        self.error.set(None);
        self.notice.set(None);
        crate::spawn_root(self.owner, async move {
            let result = operation.await;
            self.saving.set(false);
            match result {
                Ok(()) => {
                    self.show(None);
                    self.notice.set(Some(notice.into()));
                    self.refresh();
                }
                Err(message) => self.error.set(Some(message.into())),
            }
        });
    }

    fn save(self, id: Option<i64>, spec: RuleSpec) {
        let spec = match spec.validated() {
            Ok(spec) => spec,
            Err(key) => {
                self.error.set(Some(t!(key).into()));
                return;
            }
        };
        self.mutate(t!("platform5_rule_saved"), async move {
            let body = json!(spec);
            match id {
                Some(id) => api_put_authed::<serde_json::Value>(&format!("{RULES}/{id}"), &body)
                    .await
                    .map(|_| ()),
                None => api_post_ok_authed(RULES, &body).await,
            }
        });
    }

    pub(super) fn content(self, wide: Memo<bool>) -> View {
        column()
            .gap(px(SECTION_GAP))
            .child(toolbar(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(section_heading(t!("pages.approvals.rules")))
                    .child(dynamic(move || {
                        let mut badges = view().flex_row().flex_wrap().items_center().gap(px(6.0));
                        if let Some(Ok(list)) = self.rules.get() {
                            badges = badges.child(status_badge(
                                format!("{} {}", t!("pages.approvals.rules"), list.items.len()),
                                || Tone::Info,
                            ));
                        }
                        badges
                    })),
                action_group()
                    .child(
                        icon_button(
                            Icon::Refresh,
                            t!("intercept.refresh"),
                            || false,
                            move || {
                                self.saving.get()
                                    || self.rules.with(Option::is_none)
                                    || self.history.with(Option::is_none)
                            },
                            move || self.refresh(),
                        )
                        .disabled(move || {
                            self.saving.get()
                                || self.rules.with(Option::is_none)
                                || self.history.with(Option::is_none)
                        }),
                    )
                    .child(dynamic(move || {
                        self.rules.with(|rules| {
                            matches!(rules, Some(Ok(list)) if list.can_manage).then(|| {
                                button_primary_state(
                                    t!("intercept.new"),
                                    move || self.saving.get(),
                                    move || self.show(Some(Dialog::Edit(None))),
                                )
                            })
                        })
                    })),
            ))
            .child(muted_text(t!("intercept.description")))
            .child(dynamic(move || {
                self.notice
                    .get()
                    .map(|notice| inline_alert(notice, || Tone::Success))
            }))
            .child(dynamic(move || {
                self.rules.with(|result| match result {
                    None => loading_state(t!("common.loading")),
                    Some(Err(message)) => error_state(message.clone()),
                    Some(Ok(list)) => self.rule_table(list, wide.get()),
                })
            }))
            .child(section_heading(t!("intercept.history")))
            .child(dynamic(move || {
                self.history.with(|result| match result {
                    None => loading_state(t!("common.loading")),
                    Some(Err(message)) => error_state(message.clone()),
                    Some(Ok(history)) if history.items.is_empty() => empty_state(
                        t!("intercept.no_decisions"),
                        Some(t!("platform3_intercept_no_decisions_desc")),
                        None,
                    ),
                    Some(Ok(history)) => {
                        table_panel().children(history.items.iter().map(decision_row))
                    }
                })
            }))
    }

    fn rule_table(self, list: &RuleList, wide: bool) -> View {
        let mut body = column();
        if !list.can_manage {
            body = body.child(inline_alert(t!("intercept.read_only"), || Tone::Info));
        }
        if list.items.is_empty() {
            let action = list.can_manage.then(|| {
                button_primary_state(
                    t!("intercept.new"),
                    move || self.saving.get(),
                    move || self.show(Some(Dialog::Edit(None))),
                )
                .into_element()
            });
            return body.child(empty_state(
                t!("intercept.no_rules"),
                Some(t!("platform3_intercept_no_rules_desc")),
                action,
            ));
        }
        let mut table = table_panel();
        if wide {
            let mut head = table_head()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(th(t!("intercept.name"))),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(th(t!("intercept.pattern"))),
                )
                .child(view().w(px(105.0)).child(th(t!("intercept.effect"))));
            if list.can_manage {
                head = head.child(view().w(px(208.0)).child(th(t!("intercept.operations"))));
            }
            table = table.child(head);
        }
        for rule in &list.items {
            let id = rule.id;
            let spec = &rule.spec;
            let mut row = table_row();
            let mut title = column()
                .child(paragraph(spec.name.clone()))
                .child(muted_text(format!("#{id} · {}", stamp(rule.created_at))));
            let mut pattern = rule_pattern(spec);
            let mut badges =
                action_group()
                    .child(decision_badge(&spec.action))
                    .child(if spec.enabled {
                        status_badge(t!("intercept.enabled"), || Tone::Success)
                    } else {
                        status_badge(t!("intercept.disabled"), || Tone::Danger)
                    });
            if wide {
                title = title.flex_1();
                pattern = pattern.flex_1();
                badges = badges.w(px(105.0)).flex_col().items_start();
            } else {
                row = row.flex_col().items_start().gap(px(6.0));
            }
            row = row.child(title).child(pattern).child(badges);
            if list.can_manage {
                let busy = move || self.saving.get();
                let mut actions = action_group()
                    .max_w_full()
                    .child(button_secondary_state(
                        t!("intercept.edit"),
                        busy,
                        move || self.show(Some(Dialog::Edit(Some(id)))),
                    ))
                    .child(button_secondary_state(
                        toggle_label(spec.enabled),
                        busy,
                        move || self.show(Some(Dialog::Toggle(id))),
                    ))
                    .child(button_danger_outline(
                        t!("intercept.delete"),
                        busy,
                        move || self.show(Some(Dialog::Delete(id))),
                    ));
                if wide {
                    actions = actions.w(px(208.0));
                }
                row = row.child(actions);
            }
            table = table.child(row);
        }
        body.child(table)
    }

    pub(super) fn dialogs(self) -> impl IntoElement {
        dynamic(move || {
            let dialog = self.dialog.get()?;
            let id = match dialog {
                Dialog::Edit(None) => return Some(self.editor(None).into_element()),
                Dialog::Edit(Some(id)) | Dialog::Toggle(id) | Dialog::Delete(id) => id,
            };
            self.rules.with_untracked(|result| {
                let list = result.as_ref()?.as_ref().ok()?;
                let rule = list.items.iter().find(|rule| rule.id == id)?;
                Some(match dialog {
                    Dialog::Edit(_) => self.editor(Some(rule)).into_element(),
                    Dialog::Delete(_) | Dialog::Toggle(_) => self
                        .confirm(rule, matches!(dialog, Dialog::Delete(_)))
                        .into_element(),
                })
            })
        })
    }

    fn modal(
        self,
        title: String,
        subtitle: String,
        badge: (String, Tone),
        body: View,
        submit: impl IntoElement,
    ) -> impl IntoElement {
        let footer = action_group()
            .w_full()
            .justify_end()
            .child(button_secondary_state(
                t!("common.cancel"),
                move || self.saving.get(),
                move || self.show(None),
            ))
            .child(submit);
        modal_frame(
            ModalFrame::new(
                title,
                540.0,
                Rc::new(move || self.show(None)),
                body.child(dynamic(move || self.error.get().map(error_state))),
            )
            .badge(badge.0, badge.1)
            .subtitle(subtitle)
            .footer(footer),
        )
    }

    fn confirm(self, rule: &Rule, delete: bool) -> impl IntoElement {
        let id = rule.id;
        let spec = &rule.spec;
        let busy = move || self.saving.get();
        let (title, prompt, submit) = if delete {
            (
                t!("intercept.delete_title"),
                t!("intercept.delete_prompt"),
                danger_confirmation(t!("intercept.delete_confirm"), busy, move || {
                    self.mutate(t!("platform5_rule_deleted"), async move {
                        api_delete_ok_authed(&format!("{RULES}/{id}")).await
                    });
                })
                .into_element(),
            )
        } else {
            let enabled = spec.enabled;
            let updated = RuleSpec {
                enabled: !enabled,
                ..spec.clone()
            };
            let submit = move || self.save(Some(id), updated.clone());
            let label = toggle_label(enabled);
            if enabled {
                (
                    label.clone(),
                    t!("intercept.disable_prompt"),
                    danger_confirmation(label, busy, submit).into_element(),
                )
            } else {
                (
                    label.clone(),
                    t!("intercept.enable_prompt"),
                    button_primary_state(working_label(label, busy), busy, submit).into_element(),
                )
            }
        };
        let (badge_label, badge_tone) = if delete {
            (t!("dlginfra_badge_delete"), Tone::Danger)
        } else if spec.enabled {
            (t!("dlginfra_badge_warning"), Tone::Warning)
        } else {
            (t!("dlginfra_badge_restore"), Tone::Success)
        };
        let body = column()
            .child(paragraph(format!("#{id} · {}", spec.name)))
            .child(rule_pattern(spec))
            .child(decision_badge(&spec.action))
            .child(paragraph(prompt));
        self.modal(
            title,
            t!("platform3_intercept_confirm_desc"),
            (badge_label, badge_tone),
            body,
            submit,
        )
    }

    fn editor(self, rule: Option<&Rule>) -> impl IntoElement {
        let id = rule.map(|rule| rule.id);
        let spec = rule.map(|rule| &rule.spec);
        let name = signal(spec.map(|s| s.name.clone()).unwrap_or_default());
        let kind = signal(spec.map_or_else(|| "tool".into(), |s| s.kind.clone()));
        let tool = signal(
            spec.filter(|s| s.kind == "tool")
                .map(|s| s.pattern.clone())
                .unwrap_or_default(),
        );
        let prefix = signal(
            spec.filter(|s| s.kind == "argv_prefix")
                .map(|s| s.pattern.clone())
                .unwrap_or_default(),
        );
        let action = signal(spec.map_or_else(|| "ask".into(), |s| s.action.clone()));
        let enabled = signal(String::from(if spec.is_none_or(|s| s.enabled) {
            "on"
        } else {
            "off"
        }));
        let busy = move || self.saving.get();
        let clear = move |_: String| self.error.set(None);
        let expanded = signal(Vec::<SharedString>::new());
        let save = move || {
            if self.saving.get_untracked() {
                return;
            }
            let kind = kind.get_untracked();
            let pattern = if kind == "tool" {
                tool.get_untracked()
            } else {
                prefix.get_untracked()
            };
            self.save(
                id,
                RuleSpec {
                    name: name.get_untracked(),
                    kind,
                    pattern,
                    action: action.get_untracked(),
                    enabled: enabled.with_untracked(|v| v == "on"),
                },
            );
        };
        let body = column()
            .gap(px(SECTION_GAP))
            .child(field_group(
                t!("intercept.name"),
                text_field(t!("intercept.name_example"), name, move |s| name.set(s))
                    .on_submit(move |_: &str| save()),
                None,
            ))
            .child(choice_field(
                t!("intercept.kind"),
                kind,
                vec![
                    SelectItem::new("tool", t!("intercept.tool")),
                    SelectItem::new("argv_prefix", t!("intercept.prefix")),
                ],
                busy,
                clear,
            ))
            .child(dynamic(move || {
                if kind.with(|v| v == "tool") {
                    return choice_field(
                        t!("intercept.write_tool"),
                        tool,
                        WRITE_TOOL_PARAMS
                            .iter()
                            .map(|&(id, _)| SelectItem::new(id, id))
                            .collect(),
                        busy,
                        clear,
                    );
                }
                prefix_help(expanded, prefix, busy)
            }))
            .child(
                form_grid()
                    .child(form_cell(choice_field(
                        t!("intercept.action"),
                        action,
                        vec![
                            SelectItem::new("ask", t!("intercept.ask")),
                            SelectItem::new("deny", t!("intercept.deny")),
                        ],
                        busy,
                        clear,
                    )))
                    .child(form_cell(choice_field(
                        t!("intercept.state"),
                        enabled,
                        vec![
                            SelectItem::new("on", t!("intercept.enabled")),
                            SelectItem::new("off", t!("intercept.disabled")),
                        ],
                        busy,
                        clear,
                    ))),
            );
        let (badge_label, badge_tone) = if id.is_some() {
            (t!("dlginfra_badge_edit"), Tone::Info)
        } else {
            (t!("dlginfra_badge_create"), Tone::Info)
        };
        self.modal(
            if id.is_some() {
                t!("intercept.edit_title")
            } else {
                t!("intercept.new")
            },
            t!("intercept.description"),
            (badge_label, badge_tone),
            body,
            button_primary_state(working_label(t!("intercept.save"), busy), busy, save),
        )
    }
}

fn column() -> View {
    view().w_full().min_w(px(0.0)).flex_col().gap(px(6.0))
}

fn prefix_help(
    expanded: Signal<Vec<SharedString>>,
    prefix: Signal<String>,
    busy: impl Fn() -> bool + Copy + 'static,
) -> View {
    let open = move || expanded.with(|values| values.iter().any(|v| v == "order"));
    column()
        .child(field_group(
            t!("intercept.prefix_label"),
            text_field(t!("intercept.prefix_example"), prefix, move |s| {
                prefix.set(s)
            })
            .multiline(true)
            .h(px(76.0)),
            Some(t!("intercept.prefix_hint")),
        ))
        .child(
            accordion()
                .value(expanded)
                .disabled(busy)
                .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
                .child(
                    accordion_item()
                        .value("order")
                        .child(
                            accordion_header().child(
                                accordion_trigger()
                                    .w_full()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(theme().border)
                                    .bg(theme().background)
                                    .hover(|s| s.opacity(0.9))
                                    .child(text(move || {
                                        if open() {
                                            t!("intercept.hide_order")
                                        } else {
                                            t!("intercept.show_order")
                                        }
                                    })),
                            ),
                        )
                        .child(accordion_panel().reveal(true).child(column().children(
                            WRITE_TOOL_PARAMS.iter().map(|(id, params)| {
                                muted_text(format!("{id} · {}", params.join(" → ")))
                            }),
                        ))),
                ),
        )
}

fn toggle_label(enabled: bool) -> String {
    if enabled {
        t!("intercept.disable")
    } else {
        t!("intercept.enable")
    }
}

fn rule_pattern(spec: &RuleSpec) -> View {
    let kind = match spec.kind.as_str() {
        "tool" => t!("intercept.tool"),
        "argv_prefix" => t!("intercept.prefix"),
        other => other.to_string(),
    };
    column()
        .gap(px(3.0))
        .child(status_badge(kind, || Tone::Info))
        .child(code_block(spec.pattern.clone()))
}

fn decision_badge(decision: &str) -> View {
    match decision {
        "ask" => status_badge(t!("intercept.ask"), || Tone::Warning),
        "deny" => status_badge(t!("intercept.deny"), || Tone::Danger),
        "allow" => status_badge(t!("intercept.allow"), || Tone::Success),
        other => status_badge(other.to_owned(), || Tone::Muted),
    }
}

fn decision_row(item: &Decision) -> View {
    let (source, source_tone) = match item.decided_by.as_str() {
        "human" => (t!("intercept.human").to_string(), Tone::Info),
        "rule" => (t!("intercept.rule"), Tone::Info),
        "system" => (t!("intercept.system"), Tone::Info),
        other => (other.to_owned(), Tone::Muted),
    };
    let mut badges = action_group()
        .max_w_full()
        .child(decision_badge(&item.decision))
        .child(status_badge(source, move || source_tone));
    if let Some(id) = item.rule_id {
        badges = badges.child(muted_text(t!("intercept.rule_id", id = id)));
    }
    table_row()
        .flex_col()
        .items_start()
        .gap(px(4.0))
        .child(toolbar(
            badges,
            muted_text(format!("#{} · {}", item.id, stamp(item.created_at))),
        ))
        .child(paragraph(t!(
            "intercept.decision_target",
            bot = item.bot_id,
            run = item.run_id,
            tool = item.tool_id.as_str()
        )))
        .child(muted_text(t!("platform5_arguments_hash")))
        .child(copyable_value(
            item.arguments_hash.clone(),
            &t!("platform5_arguments_hash"),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Core, EventKind, EventPayload, MountItem, NodeId,
        element::{Environment, Root},
        geometry::{Points, Size},
        platform::Os,
    };

    fn prefix(raw: &str) -> RuleSpec {
        RuleSpec {
            name: " 限制交接 ".into(),
            kind: "argv_prefix".into(),
            pattern: raw.into(),
            action: "deny".into(),
            enabled: true,
        }
    }

    #[test]
    fn prefix_preserves_token_boundaries_spaces_and_escaping_on_the_wire() {
        let spec = prefix(r#"[ "room.handoff", "3", "4", "  a \"b\"\n" ]"#)
            .validated()
            .unwrap();
        assert_eq!(
            json!(spec),
            json!({
                "name": "限制交接", "kind": "argv_prefix", "action": "deny", "enabled": true,
                "pattern": r#"["room.handoff","3","4","  a \"b\"\n"]"#,
            })
        );
    }

    #[test]
    fn prefix_rejects_non_write_tools_and_malformed_or_blank_tokens() {
        for raw in [
            "service.restart",
            "[]",
            "{}",
            r#"["metrics.read"]"#,
            r#"["unknown"]"#,
            r#"["room.handoff",3]"#,
            r#"["room.handoff",null]"#,
            r#"["mail.send","3"," ","x"]"#,
            r#"["mail.send","1","2","3","4","5","6","7","8"]"#,
        ] {
            assert!(prefix(raw).validated().is_err(), "{raw}");
        }
        assert!(prefix(r#"["backup.create"]"#).validated().is_ok());
        assert!(
            prefix(r#"["mail.send","1","2","3","4","5","6","7"]"#)
                .validated()
                .is_ok()
        );
    }

    fn node_for(items: &[MountItem], label: &str) -> NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. }
                    if text.text == label
                        || text
                            .text
                            .split_once('.')
                            .is_some_and(|(_, key)| key == label) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"))
    }

    fn press(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<MountItem> {
        let mut target = node_for(items, label);
        while !core.listens(target, EventKind::Press) {
            target = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == target => Some(*parent),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing press target: {label}"));
        }
        core.component_event(target, EventKind::Press, &EventPayload::None);
        core.commit().map(|b| b.items).unwrap_or_default()
    }

    #[component]
    fn PrefixHelpSurface() -> impl IntoElement {
        let kind = signal("argv_prefix".to_string());
        let expanded = signal(Vec::<SharedString>::new());
        let prefix = signal(String::new());
        view()
            .child(dynamic(move || {
                if kind.with(|v| v == "tool") {
                    return muted_text("tool selected");
                }
                prefix_help(expanded, prefix, || false)
            }))
            .child(button_secondary_state(
                "switch kind",
                || false,
                move || {
                    let next = if kind.get_untracked() == "tool" {
                        "argv_prefix"
                    } else {
                        "tool"
                    };
                    kind.set(next.into());
                },
            ))
    }

    #[test]
    fn parameter_order_hint_keeps_expanded_state_across_kind_switch() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            reduce_motion: true,
            ..Default::default()
        });
        core.mount_root(&Root::new::<PrefixHelpSurface>(|| ()));
        let mut items = core.commit().unwrap().items;
        items.extend(press(&mut core, &items, "intercept.show_order"));
        assert!(
            items.iter().any(|item| matches!(item,
                MountItem::Text { text, .. } if text.text.contains("mail.send"))),
            "parameter order list should be visible"
        );
        items.extend(press(&mut core, &items, "switch kind"));
        node_for(&items, "tool selected");
        items.extend(press(&mut core, &items, "switch kind"));
        assert!(
            items.iter().any(|item| matches!(item,
                MountItem::Text { text, .. } if text.text.contains("mail.send"))),
            "expanded hint must survive a dynamic re-evaluation"
        );
        node_for(&items, "intercept.hide_order");
        let collapsed = press(&mut core, &items, "intercept.hide_order");
        assert!(
            collapsed.iter().any(|item| matches!(item,
                MountItem::Text { text, .. }
                    if text.text.split_once('.').is_some_and(|(_, key)| key == "intercept.show_order"))),
            "toggle should return to show order after collapsing"
        );
        assert!(
            !collapsed.iter().any(|item| matches!(item,
                MountItem::Text { text, .. } if text.text.contains("mail.send"))),
            "parameter order list should be hidden"
        );
    }

    #[test]
    fn tool_rule_cannot_grant_access_or_match_a_read_tool() {
        let mut spec = RuleSpec {
            kind: "tool".into(),
            ..prefix("services.list")
        };
        assert!(spec.clone().validated().is_err());
        spec.pattern = "service.restart".into();
        spec.action = "allow".into();
        assert!(spec.clone().validated().is_err());
        spec.action = "ask".into();
        spec.name = "bad\nname".into();
        assert!(spec.clone().validated().is_err());
        spec.name = "巡".repeat(65);
        assert!(spec.clone().validated().is_err());
        spec.name.pop();
        spec.enabled = false;
        assert_eq!(spec.clone().validated().unwrap(), spec);
        crate::with_page_owner(|| {
            assert_ne!(toggle_label(true), toggle_label(false));
        });
    }
}
