//! Shared module availability for navigation and the disabled-page guard.

use std::rc::Rc;

use nsh_base::{alert_dialog, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ui::{Tone, button_primary_state, button_secondary, card, inline_alert, status_badge};

// ---------------------------------------------------------------------------
// 后端 API 数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ModuleView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub core: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub page_slugs: Vec<String>,
}

#[derive(Deserialize)]
struct ModulesListData {
    #[serde(default)]
    items: Vec<ModuleView>,
}

// ---------------------------------------------------------------------------
// 共享状态
// ---------------------------------------------------------------------------

struct ModulesInner {
    owner: Owner,
    items: Signal<Vec<ModuleView>>,
    loaded: Signal<bool>,
    error: Signal<Option<String>>,
    seq: Signal<u64>,
}

#[derive(Clone)]
pub struct ModulesState {
    inner: Rc<ModulesInner>,
}

impl ModulesState {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(ModulesInner {
                owner: Owner::current(),
                items: signal(Vec::new()),
                loaded: signal(false),
                error: signal(None),
                seq: signal(0),
            }),
        }
    }

    pub fn reset(&self) {
        let i = &self.inner;
        let next_seq = i.seq.get_untracked().wrapping_add(1);
        i.seq.set(next_seq);
        i.items.set(Vec::new());
        i.loaded.set(false);
        i.error.set(None);
    }

    pub fn load(&self) {
        let i = &self.inner;
        let seq = i.seq.get_untracked().wrapping_add(1);
        i.seq.set(seq);
        i.error.set(None);

        let items = i.items;
        let loaded = i.loaded;
        let error = i.error;
        let seq_sig = i.seq;
        let token = crate::session_token();
        let csrf = crate::session_csrf();

        crate::spawn_root(i.owner, async move {
            let result = crate::api_send(
                "GET",
                "/api/v1/modules",
                None,
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            if seq_sig.get_untracked() != seq {
                return;
            }
            match result {
                Ok((status, body)) => match crate::decode_api::<ModulesListData>(status, &body) {
                    Ok(data) => {
                        items.set(data.items);
                        loaded.set(true);
                    }
                    Err(_) => error.set(Some(decode_mapped_error(status, &body))),
                },
                Err(e) => error.set(Some(e)),
            }
        });
    }

    // 页面可以先显示，但可选服务须等模块列表确认启用后再发起请求。
    pub fn module_enabled(&self, id: &str) -> Memo<bool> {
        let items = self.inner.items;
        let loaded = self.inner.loaded;
        let id = id.to_owned();
        computed(move || {
            loaded.get()
                && items.with(|list| {
                    list.iter()
                        .find(|m| m.id == id)
                        .is_some_and(|m| m.core || m.enabled)
                })
        })
    }

    pub(crate) fn pending_view(&self) -> Option<View> {
        if self.inner.loaded.get() {
            return None;
        }
        if let Some(error) = self.inner.error.get() {
            let state = self.clone();
            return Some(
                view()
                    .flex_col()
                    .child(crate::ui_layout::error_state(error))
                    .child(button_secondary(t!("common.refresh"), move || state.load())),
            );
        }
        Some(crate::ui_layout::loading_state(t!("common.loading")))
    }

    pub fn is_page_enabled(&self, slug: &str) -> bool {
        // 实时监控、审计日志属于核心；网络与防火墙分别在合并页内守卫。
        if matches!(slug, "monitor" | "logs" | "firewall") || !self.inner.loaded.get() {
            return true;
        }
        self.inner.items.with(|items| {
            match items
                .iter()
                .find(|m| m.page_slugs.iter().any(|s| s == slug))
            {
                Some(m) if m.core => true,
                Some(m) => m.enabled,
                None => true,
            }
        })
    }

    pub fn confirm_install(&self, slug: &'static str, on_done: impl Fn(Option<String>) + 'static) {
        let app_id = match install_app_id(slug) {
            Some(id) => id,
            None => {
                on_done(Some(t!("modules_ui.err_install_unsupported").to_string()));
                return;
            }
        };
        let owner = self.inner.owner;
        let token = crate::session_token();
        let csrf = crate::session_csrf();
        let state = self.clone();
        crate::spawn_root(owner, async move {
            let plan_res = crate::api_send(
                "POST",
                "/api/v1/apps/plans",
                Some(&install_plan_payload(app_id)),
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            let (status, text) = match plan_res {
                Ok(v) => v,
                Err(e) => {
                    on_done(Some(e));
                    return;
                }
            };
            let plan: serde_json::Value =
                match crate::decode_api::<serde_json::Value>(status, &text) {
                    Ok(v) => v,
                    Err(_) => {
                        on_done(Some(decode_mapped_error(status, &text)));
                        return;
                    }
                };
            let plan_id = plan
                .get("plan_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let digest = plan
                .get("digest")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            if plan_id.is_empty() {
                on_done(Some(t!("modules_ui.err_install_unsupported").to_string()));
                return;
            }
            let path = format!("/api/v1/apps/plans/{}/apply", encode_segment(&plan_id));
            let res = crate::api_send(
                "POST",
                &path,
                Some(&json!({ "digest": digest, "confirmed": true })),
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            match res {
                Ok((status, text)) => {
                    let ok = (200..300).contains(&status);
                    state.load();
                    on_done(if ok {
                        None
                    } else {
                        Some(decode_mapped_error(status, &text))
                    });
                }
                Err(e) => on_done(Some(e)),
            }
        });
    }

    pub fn module_for_page(&self, slug: &str) -> Option<ModuleView> {
        self.inner.items.with(|items| {
            items
                .iter()
                .find(|m| m.page_slugs.iter().any(|s| s == slug))
                .cloned()
        })
    }

    fn upsert_module(&self, updated: ModuleView) {
        self.inner.items.update(|list| {
            if let Some(pos) = list.iter().position(|m| m.id == updated.id) {
                list[pos] = updated;
            } else {
                list.push(updated);
            }
        });
        self.inner.loaded.set(true);
    }
}

// ---------------------------------------------------------------------------
// 辅助函数
// ---------------------------------------------------------------------------

/// 内置面板应用在后端 `create_plan` 中仅接受 enable / disable，安装入口走 enable 计划。
fn install_plan_payload(app_id: &str) -> Value {
    json!({ "app_id": app_id, "action": "enable" })
}

fn encode_segment(raw: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn map_error_code(code: &str, message: &str) -> Option<String> {
    let base = match code {
        "module_not_found" => t!("modules_ui.err_not_found"),
        "module_disabled" => t!("modules_ui.err_disabled"),
        "module_core_locked" => t!("modules_ui.err_core_locked"),
        "module_dependency_disabled" => t!("modules_ui.err_dependency_disabled"),
        "module_has_dependents" => t!("modules_ui.err_has_dependents"),
        "module_invalid_config" => t!("modules_ui.err_invalid_config"),
        _ => return None,
    };
    let detail = message.trim();
    if detail.is_empty() || detail == base {
        Some(base)
    } else {
        Some(format!("{base}（{detail}）"))
    }
}

fn decode_mapped_error(status: u16, body: &str) -> String {
    if let Ok(env) = serde_json::from_str::<crate::ApiErrorEnvelope>(body) {
        if let Some(mapped) = map_error_code(&env.error.code, &env.error.message) {
            return mapped;
        }
        if !env.error.message.trim().is_empty() {
            return env.error.message;
        }
    }
    crate::decode_api_error(status, body)
}

fn install_app_id(slug: &str) -> Option<&'static str> {
    match slug {
        "monitor" => Some("panel.monitor"),
        "agents" | "agents/rooms" | "agents/merges" | "agents/repos" | "agents/providers"
        | "agents/settings" => Some("panel.agents"),
        "mail" | "mail/inbox" | "mail/drafts" | "mail/outbox" | "mail/sent" | "mail/trash"
        | "mail/accounts" | "mail/local" => Some("panel.mail"),
        "services" | "cron" | "processes" => Some("panel.ops"),
        "files" => Some("panel.files"),
        "terminal" => Some("panel.terminal"),
        "network" => Some("panel.network"),
        "firewall" => Some("panel.firewall"),
        "docker" => Some("panel.docker"),
        "website" => Some("panel.website"),
        "certificate" => Some("panel.certificate"),
        "database" => Some("panel.database"),
        "ssh" => Some("panel.ssh"),
        "logs" | "syslogs" => Some("panel.syslog"),
        "ftp" => Some("panel.ftp"),
        _ => None,
    }
}

pub fn module_disabled_card(
    state: ModulesState,
    slug: &'static str,
    on_re_enabled: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let owner = state.inner.owner;
    let items = state.inner.items;
    let busy: Signal<bool> = signal(false);
    let re_error: Signal<Option<String>> = signal(None);
    let install_busy: Signal<bool> = signal(false);
    // 同一时间只允许一个原生安装确认弹窗，重复点击不会弹出第二个。
    let install_asking: Signal<bool> = signal(false);
    let install_error: Signal<Option<String>> = signal(None);

    let name_state = state.clone();
    let label_state = state.clone();
    let enable_state = state.clone();
    let modal_state = state.clone();
    let has_module =
        move || items.with(|list| list.iter().any(|m| m.page_slugs.iter().any(|s| s == slug)));

    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .child(
            card()
                .w_full()
                .max_w(px(480.0))
                .items_center()
                .p(px(28.0))
                .gap(px(14.0))
                .child(when(has_module, || {
                    status_badge(t!("modules_ui.badge_disabled"), || Tone::Danger)
                }))
                .child(
                    text(move || {
                        name_state
                            .module_for_page(slug)
                            .map(|m| if m.name.is_empty() { m.id } else { m.name })
                            .unwrap_or_else(|| slug.to_owned())
                    })
                    .text_size(px(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().card_foreground),
                )
                .child(
                    text(t!("modules_ui.disabled_card_desc"))
                        .text_size(px(13.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(t!("modules_ui.disabled_card_data_safe"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(when(
                    move || re_error.with(Option::is_some),
                    move || {
                        inline_alert(move || re_error.get().unwrap_or_default(), || Tone::Danger)
                    },
                ))
                .child(button_primary_state(
                    move || {
                        if busy.get() {
                            t!("modules_ui.enabling")
                        } else {
                            t!("modules_ui.btn_re_enable")
                        }
                    },
                    move || busy.get() || !has_module(),
                    move || {
                        if busy.get_untracked() {
                            return;
                        }
                        let Some(module) = enable_state.module_for_page(slug) else {
                            return;
                        };
                        busy.set(true);
                        re_error.set(None);
                        let path = format!("/api/v1/modules/{}/enable", encode_segment(&module.id));
                        let token = crate::session_token();
                        let csrf = crate::session_csrf();
                        let state_async = enable_state.clone();
                        crate::spawn_root(owner, async move {
                            let result = crate::api_send(
                                "POST",
                                &path,
                                None,
                                token.as_deref(),
                                csrf.as_deref(),
                            )
                            .await;
                            busy.set(false);
                            match result {
                                Ok((status, text)) => {
                                    match crate::decode_api::<ModuleView>(status, &text) {
                                        Ok(updated) => {
                                            state_async.upsert_module(updated);
                                            on_re_enabled();
                                        }
                                        Err(_) => {
                                            re_error.set(Some(decode_mapped_error(status, &text)));
                                        }
                                    }
                                }
                                Err(e) => re_error.set(Some(e)),
                            }
                        });
                    },
                )),
        )
        // 未安装/停用时的安装入口：用应用安装计划直接部署，无需跳转应用中心
        .child(when(
            move || !has_module(),
            move || {
                let request_install = modal_state.clone();
                let label_state = label_state.clone();
                view()
                    .gap(px(10.0))
                    .items_center()
                    .child(status_badge(t!("modules_ui.badge_not_installed"), || {
                        Tone::Warning
                    }))
                    .child(
                        text(move || {
                            let label_state = label_state.clone();
                            t!(
                                "modules_ui.not_installed_card_desc",
                                name = label_state
                                    .module_for_page(slug)
                                    .map(|m| if m.name.is_empty() { m.id } else { m.name })
                                    .unwrap_or_else(|| slug.to_owned())
                            )
                            .to_string()
                        })
                        .text_size(px(13.0))
                        .text_color(move || theme().muted_foreground),
                    )
                    .child(button_primary_state(
                        move || {
                            if install_busy.get() {
                                t!("modules_ui.installing")
                            } else {
                                t!("modules_ui.btn_install_module")
                            }
                        },
                        move || install_busy.get() || install_asking.get(),
                        move || {
                            if install_busy.get_untracked() || install_asking.get_untracked() {
                                return;
                            }
                            install_asking.set(true);
                            let st = request_install.clone();
                            let shown = alert_dialog()
                                .title(t!("modules_ui.install_confirm_title"))
                                .description(t!("modules_ui.install_confirm_desc"))
                                .cancel("cancel", t!("modules_ui.close"))
                                .action("install", t!("modules_ui.btn_confirm_install_module"))
                                .close_on_escape(true)
                                .show();
                            crate::spawn_root(owner, async move {
                                let confirmed = shown.await.is_ok_and(|result| {
                                    result.action.as_deref() == Some("install")
                                });
                                install_asking.set(false);
                                if confirmed {
                                    install_busy.set(true);
                                    install_error.set(None);
                                    st.confirm_install(slug, move |err| {
                                        install_busy.set(false);
                                        install_error.set(err);
                                    });
                                }
                            });
                        },
                    ))
            },
        ))
        .child(when(
            move || install_error.with(Option::is_some),
            move || {
                inline_alert(
                    move || install_error.get().unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Command, Core, MountItem, PayloadValue, ROOT_ID, element::Root,
        platform::Os,
    };

    fn has_text(items: &[MountItem], needle: &str) -> bool {
        items.iter().any(|item| {
            matches!(item, MountItem::Text { text, .. } if text.text == needle || text.text.ends_with(needle))
        })
    }

    fn text_node(items: &[MountItem], label: &str) -> nsh_core::NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. }
                    if text.text == label || text.text.ends_with(label) =>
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
        let mut target = text_node(items, label);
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

    #[test]
    fn install_entry_uses_supported_builtin_plan_action() {
        assert_eq!(install_app_id("docker"), Some("panel.docker"));
        assert_eq!(install_app_id("mail/inbox"), Some("panel.mail"));
        assert_eq!(install_app_id("unknown"), None);
        assert_eq!(
            install_plan_payload("panel.docker"),
            json!({ "app_id": "panel.docker", "action": "enable" })
        );
    }

    #[test]
    fn module_error_codes_map_to_readable_messages() {
        crate::with_page_owner(|| {
            let base = t!("modules_ui.err_core_locked").to_string();
            assert_eq!(map_error_code("module_core_locked", ""), Some(base.clone()));
            assert_eq!(
                map_error_code("module_core_locked", &base),
                Some(base.clone())
            );
            assert_eq!(
                map_error_code("module_core_locked", "详情"),
                Some(format!("{base}（详情）"))
            );
            assert_eq!(
                map_error_code("module_not_found", ""),
                Some(t!("modules_ui.err_not_found").to_string())
            );
            assert_eq!(map_error_code("other_code", "原始错误"), None);
            assert_eq!(
                decode_mapped_error(
                    400,
                    r#"{"error":{"code":"module_has_dependents","message":"存在依赖"}}"#
                ),
                format!("{}（存在依赖）", t!("modules_ui.err_has_dependents"))
            );
        });
    }

    #[component]
    fn DisabledCardSurface() -> impl IntoElement {
        let state = ModulesState::new();
        state.inner.loaded.set(true);
        view()
            .flex_1()
            .child(module_disabled_card(state, "docker", || {}))
    }

    /// 本次提交里的原生弹窗请求（标题与按钮）；确认后才会发起安装计划。
    fn install_dialog(items: &[MountItem]) -> Option<(u32, nsh_core::AlertDialogRequest)> {
        items.iter().rev().find_map(|item| match item {
            MountItem::Command {
                command: Command::Dialog(request),
                ..
            } => Some((request.id, (**request).clone())),
            _ => None,
        })
    }

    fn answer_dialog(core: &mut Core<ApproxTextEngine>, id: u32, index: i32) -> Vec<MountItem> {
        core.component_event(
            ROOT_ID,
            EventKind::Dialog,
            &EventPayload::Map(vec![
                ("id", PayloadValue::Number(f64::from(id))),
                ("index", PayloadValue::Number(f64::from(index))),
            ]),
        );
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    #[test]
    fn disabled_card_install_requires_native_confirmation() {
        let size = Size::new(Points(900.), Points(700.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<DisabledCardSurface>(|| ()));
        let init = core.commit().unwrap().items;
        assert!(has_text(&init, "modules_ui.btn_install_module"));
        assert!(install_dialog(&init).is_none(), "no dialog before asking");

        let opened = press(&mut core, &init, "modules_ui.btn_install_module");
        let (id, dialog) = install_dialog(&opened).expect("native install confirmation");
        assert!(
            dialog
                .title
                .as_deref()
                .is_some_and(|title| title.ends_with("modules_ui.install_confirm_title")),
            "title: {:?}",
            dialog.title
        );
        assert!(!dialog.sheet, "a confirmation alert, not an action sheet");
        assert_eq!(dialog.buttons.len(), 2);
        assert!(dialog.buttons[0].text.ends_with("modules_ui.close"));
        assert!(
            dialog.buttons[1]
                .text
                .ends_with("modules_ui.btn_confirm_install_module")
        );

        let closed = answer_dialog(&mut core, id, 0);
        assert!(install_dialog(&closed).is_none());
        let mut started = Vec::new();
        let mut abandoned = Vec::new();
        core.take_fetches(&mut started, &mut abandoned);
        assert!(started.is_empty(), "cancelling starts no install request");
    }
}
