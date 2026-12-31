//! 阶段 6 前端：声明式模块管理中心与页面停用守卫。
#![allow(dead_code)]
//!
//! 所有状态挂载在 App 级 [`ModulesState`]（Rc 包裹 Signal 集合），
//! 侧边栏动态显隐与页面守卫订阅其模块列表；异步写 Signal 统一经 `spawn_root`。

use std::collections::BTreeSet;
use std::rc::Rc;

use nsh_base::{editor, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hub_ui::{copyable_value, danger_confirmation, working_label};
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary, button_primary_state,
    button_secondary, button_secondary_state, card, filter_chip, inline_alert, kv_row, modal,
    modal_frame, status_badge, text_field,
};
use crate::ui_layout::{empty_state, loading_state, td_muted};

// ---------------------------------------------------------------------------
// 后端 API 数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ModuleHealth {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub checked_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ModuleView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub core: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub supported_os: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub route_prefixes: Vec<String>,
    #[serde(default)]
    pub page_slugs: Vec<String>,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub health: ModuleHealth,
    #[serde(default)]
    pub updated_at: i64,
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
    loading: Signal<bool>,
    busy_ids: Signal<BTreeSet<String>>,
    error: Signal<Option<String>>,
    notice: Signal<Option<String>>,
    search: Signal<String>,
    category: Signal<&'static str>,
    detail_id: Signal<Option<String>>,
    disable_id: Signal<Option<String>>,
    disable_error: Signal<Option<String>>,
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
                loading: signal(false),
                busy_ids: signal(BTreeSet::new()),
                error: signal(None),
                notice: signal(None),
                search: signal(String::new()),
                category: signal(""),
                detail_id: signal(None),
                disable_id: signal(None),
                disable_error: signal(None),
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
        i.loading.set(false);
        i.busy_ids.set(BTreeSet::new());
        i.error.set(None);
        i.notice.set(None);
        i.search.set(String::new());
        i.category.set("");
        i.detail_id.set(None);
        i.disable_id.set(None);
        i.disable_error.set(None);
    }

    pub fn load(&self) {
        let i = &self.inner;
        let seq = i.seq.get_untracked().wrapping_add(1);
        i.seq.set(seq);
        i.loading.set(true);
        i.error.set(None);

        let items = i.items;
        let loaded = i.loaded;
        let loading = i.loading;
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
            loading.set(false);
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

    fn is_busy(&self, id: &str) -> bool {
        self.inner.busy_ids.with(|set| set.contains(id))
    }

    fn set_busy(&self, id: &str, active: bool) {
        self.inner.busy_ids.update(|set| {
            if active {
                set.insert(id.to_owned());
            } else {
                set.remove(id);
            }
        });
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

    fn update_health(&self, id: &str, health: ModuleHealth) {
        self.inner.items.update(|list| {
            if let Some(m) = list.iter_mut().find(|m| m.id == id) {
                m.health = health;
            }
        });
    }

    fn toggle_module(&self, id: String, enable: bool) {
        if self.is_busy(&id) {
            return;
        }
        self.set_busy(&id, true);
        self.inner.error.set(None);
        self.inner.notice.set(None);
        self.inner.disable_error.set(None);

        let state = self.clone();
        let error = if enable {
            self.inner.error
        } else {
            self.inner.disable_error
        };
        let op = if enable { "enable" } else { "disable" };
        let path = format!("/api/v1/modules/{}/{op}", encode_segment(&id));
        let token = crate::session_token();
        let csrf = crate::session_csrf();

        crate::spawn_root(self.inner.owner, async move {
            let result =
                crate::api_send("POST", &path, None, token.as_deref(), csrf.as_deref()).await;
            state.set_busy(&id, false);
            match result {
                Ok((status, body)) => match crate::decode_api::<ModuleView>(status, &body) {
                    Ok(updated) => {
                        let name = updated.name.clone();
                        let enabled = updated.enabled;
                        state.upsert_module(updated);
                        let msg = if enabled {
                            t!("modules_ui.notice_enabled", name = name)
                        } else {
                            t!("modules_ui.notice_disabled", name = name)
                        };
                        state.inner.notice.set(Some(msg));
                        if !enable {
                            state.inner.disable_id.set(None);
                        }
                    }
                    Err(_) => error.set(Some(decode_mapped_error(status, &body))),
                },
                Err(e) => error.set(Some(e)),
            }
        });
    }

    fn check_module(&self, id: String) {
        if self.is_busy(&id) {
            return;
        }
        self.set_busy(&id, true);
        self.inner.error.set(None);
        self.inner.notice.set(None);

        let state = self.clone();
        let path = format!("/api/v1/modules/{}/check", encode_segment(&id));
        let token = crate::session_token();
        let csrf = crate::session_csrf();

        crate::spawn_root(self.inner.owner, async move {
            let result =
                crate::api_send("POST", &path, None, token.as_deref(), csrf.as_deref()).await;
            state.set_busy(&id, false);
            match result {
                Ok((status, body)) => match crate::decode_api::<ModuleHealth>(status, &body) {
                    Ok(health) => {
                        let label = health_label(&health.status);
                        state.update_health(&id, health);
                        state
                            .inner
                            .notice
                            .set(Some(t!("modules_ui.notice_checked", status = label)));
                    }
                    Err(_) => state
                        .inner
                        .error
                        .set(Some(decode_mapped_error(status, &body))),
                },
                Err(e) => state.inner.error.set(Some(e)),
            }
        });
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

fn format_ts(ts: i64) -> String {
    if ts <= 0 {
        return t!("common.unknown");
    }
    let raw = ts as u64;
    let ms = if raw < 100_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    };
    crate::pages::format_datetime_utc8(ms)
}

fn join_or_unknown(values: &[String]) -> String {
    if values.is_empty() {
        t!("common.unknown")
    } else {
        values.join(", ")
    }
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

fn health_tone(status: &str) -> Tone {
    match status {
        "healthy" => Tone::Success,
        "degraded" => Tone::Warning,
        "unavailable" | "disabled" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn health_label(status: &str) -> String {
    match status {
        "healthy" => t!("modules_ui.health_healthy"),
        "degraded" => t!("modules_ui.health_degraded"),
        "unavailable" => t!("modules_ui.health_unavailable"),
        _ => t!("modules_ui.health_disabled"),
    }
}

fn category_label(category: &str) -> String {
    match category {
        "core" => t!("modules_ui.cat_core"),
        "ops" => t!("modules_ui.cat_ops"),
        "storage" => t!("modules_ui.cat_storage"),
        "container" => t!("modules_ui.cat_container"),
        "data" => t!("nav.section_data"),
        "example" => t!("modules_ui.cat_example"),
        "" => t!("common.unknown"),
        other => other.to_owned(),
    }
}

fn pretty_config(value: &Value) -> SharedString {
    let target = if value.is_null() {
        json!({})
    } else {
        value.clone()
    };
    SharedString::from(serde_json::to_string_pretty(&target).unwrap_or_else(|_| "{}".to_owned()))
}

// ---------------------------------------------------------------------------
// 详情与配置弹窗
// ---------------------------------------------------------------------------

fn detail_modal(state: ModulesState, mod_id: String) -> impl IntoElement {
    let initial = state
        .inner
        .items
        .with_untracked(|list| list.iter().find(|m| m.id == mod_id).cloned())
        .unwrap_or_else(|| ModuleView {
            id: mod_id.clone(),
            ..ModuleView::default()
        });

    let current: Signal<ModuleView> = signal(initial.clone());
    let draft: Signal<SharedString> = signal(pretty_config(&initial.config));
    let dirty: Signal<bool> = signal(false);
    let busy: Signal<bool> = signal(false);
    let loading = signal(true);
    let disabled = move || loading.get() || busy.get();
    let modal_error: Signal<Option<String>> = signal(None);
    let modal_notice: Signal<Option<String>> = signal(None);

    let owner = state.inner.owner;
    let detail_id = state.inner.detail_id;

    // 打开弹窗时后台拉取最新模块详情
    {
        let state_fetch = state.clone();
        let fetch_id = mod_id.clone();
        let token = crate::session_token();
        let csrf = crate::session_csrf();
        crate::spawn_root(owner, async move {
            let path = format!("/api/v1/modules/{}", encode_segment(&fetch_id));
            let result =
                crate::api_send("GET", &path, None, token.as_deref(), csrf.as_deref()).await;
            if detail_id.get_untracked().as_deref() != Some(fetch_id.as_str()) {
                return;
            }
            loading.set(false);
            match result {
                Ok((status, body)) => match crate::decode_api::<ModuleView>(status, &body) {
                    Ok(updated) => {
                        if !dirty.get_untracked() {
                            draft.set(pretty_config(&updated.config));
                        }
                        current.set(updated.clone());
                        state_fetch.upsert_module(updated);
                    }
                    Err(_) => modal_error.set(Some(decode_mapped_error(status, &body))),
                },
                Err(message) => modal_error.set(Some(message)),
            }
        });
    }

    let close = move || {
        if !busy.get_untracked() {
            detail_id.set(None);
        }
    };

    let save = {
        let state_save = state.clone();
        let save_id = mod_id.clone();
        move || {
            if busy.get_untracked() {
                return;
            }
            let raw = draft.get_untracked();
            let parsed: Value = match serde_json::from_str(raw.as_ref()) {
                Ok(v @ Value::Object(_)) => v,
                Ok(_) => {
                    modal_notice.set(None);
                    modal_error.set(Some(t!("modules_ui.err_config_not_object")));
                    return;
                }
                Err(e) => {
                    modal_notice.set(None);
                    modal_error.set(Some(t!(
                        "modules_ui.err_config_invalid_json",
                        detail = e.to_string()
                    )));
                    return;
                }
            };

            busy.set(true);
            modal_error.set(None);
            modal_notice.set(None);
            let path = format!("/api/v1/modules/{}/config", encode_segment(&save_id));
            let body = json!({ "config": parsed });
            let token = crate::session_token();
            let csrf = crate::session_csrf();
            let state_async = state_save.clone();

            crate::spawn_root(owner, async move {
                let result =
                    crate::api_send("PUT", &path, Some(&body), token.as_deref(), csrf.as_deref())
                        .await;
                busy.set(false);
                match result {
                    Ok((status, text)) => match crate::decode_api::<ModuleView>(status, &text) {
                        Ok(updated) => {
                            draft.set(pretty_config(&updated.config));
                            dirty.set(false);
                            current.set(updated.clone());
                            state_async.upsert_module(updated);
                            modal_notice.set(Some(t!("modules_ui.config_saved")));
                        }
                        Err(_) => modal_error.set(Some(decode_mapped_error(status, &text))),
                    },
                    Err(e) => modal_error.set(Some(e)),
                }
            });
        }
    };

    let check = {
        let state_check = state.clone();
        let check_id = mod_id.clone();
        move || {
            if busy.get_untracked() {
                return;
            }
            busy.set(true);
            modal_error.set(None);
            modal_notice.set(None);
            let path = format!("/api/v1/modules/{}/check", encode_segment(&check_id));
            let token = crate::session_token();
            let csrf = crate::session_csrf();
            let state_async = state_check.clone();
            let check_id_inner = check_id.clone();

            crate::spawn_root(owner, async move {
                let result =
                    crate::api_send("POST", &path, None, token.as_deref(), csrf.as_deref()).await;
                busy.set(false);
                match result {
                    Ok((status, text)) => match crate::decode_api::<ModuleHealth>(status, &text) {
                        Ok(health) => {
                            let label = health_label(&health.status);
                            current.update(|m| m.health = health.clone());
                            state_async.update_health(&check_id_inner, health);
                            modal_notice.set(Some(t!("modules_ui.notice_checked", status = label)));
                        }
                        Err(_) => modal_error.set(Some(decode_mapped_error(status, &text))),
                    },
                    Err(e) => modal_error.set(Some(e)),
                }
            });
        }
    };

    let content = view()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .bg(move || theme().card)
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
        .overflow_hidden()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .flex_wrap()
                .gap(px(12.0))
                .px(px(20.0))
                .py(px(14.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            text(move || {
                                let m = current.get();
                                if m.name.is_empty() { m.id } else { m.name }
                            })
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().card_foreground),
                        )
                        .child(
                            text(move || {
                                let m = current.get();
                                format!("{} · v{}", m.id, m.version)
                            })
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                        )
                        .child(status_badge(
                            move || {
                                if current.get().enabled {
                                    t!("modules_ui.state_enabled")
                                } else {
                                    t!("modules_ui.badge_disabled")
                                }
                            },
                            move || {
                                if current.get().enabled {
                                    Tone::Success
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            move || health_label(&current.get().health.status),
                            move || health_tone(&current.get().health.status),
                        ))
                        .child(status_badge(
                            move || category_label(&current.get().category),
                            || Tone::Info,
                        ))
                        .child(when(
                            move || current.get().core,
                            || status_badge(t!("modules_ui.badge_core"), || Tone::Info),
                        )),
                )
                .child(button_secondary_state(
                    t!("modules_ui.close"),
                    move || busy.get(),
                    close,
                )),
        )
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .min_w(px(0.0))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(12.0))
                        .p(px(20.0))
                        .child(when(
                            move || loading.get(),
                            || loading_state(t!("common.loading")),
                        ))
                        .child(
                            view()
                                .w_full()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    text(t!("modules_ui.section_meta"))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(kv_row(t!("modules_ui.field_category"), move || {
                                    category_label(&current.get().category)
                                }))
                                .child(kv_row(t!("modules_ui.field_supported_os"), move || {
                                    join_or_unknown(&current.get().supported_os)
                                }))
                                .child(kv_row(t!("modules_ui.field_permissions"), move || {
                                    join_or_unknown(&current.get().permissions)
                                }))
                                .child(kv_row(t!("modules_ui.field_route_prefixes"), move || {
                                    join_or_unknown(&current.get().route_prefixes)
                                }))
                                .child(kv_row(t!("modules_ui.field_page_slugs"), move || {
                                    join_or_unknown(&current.get().page_slugs)
                                }))
                                .child(kv_row(t!("modules_ui.field_updated_at"), move || {
                                    format_ts(current.get().updated_at)
                                })),
                        )
                        .child(
                            view()
                                .w_full()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    text(t!("modules_ui.section_health"))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(kv_row(t!("modules_ui.field_health_status"), move || {
                                    health_label(&current.get().health.status)
                                }))
                                .child(kv_row(t!("modules_ui.field_health_message"), move || {
                                    let msg = current.get().health.message;
                                    if msg.trim().is_empty() {
                                        t!("common.unknown")
                                    } else {
                                        msg
                                    }
                                }))
                                .child(kv_row(
                                    t!("modules_ui.field_health_checked_at"),
                                    move || format_ts(current.get().health.checked_at),
                                )),
                        )
                        .child(
                            view()
                                .w_full()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .w_full()
                                        .flex_wrap()
                                        .gap(px(6.0))
                                        .child(
                                            text(t!("modules_ui.section_config"))
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().card_foreground),
                                        )
                                        .child(
                                            text(t!("modules_ui.config_hint"))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                )
                                .child(
                                    view()
                                        .w_full()
                                        .h(px(220.0))
                                        .overflow_hidden()
                                        .rounded(px(8.0))
                                        .border_1()
                                        .border_color(move || theme().border)
                                        .child(
                                            editor()
                                                .w_full()
                                                .h_full()
                                                .language("json")
                                                .auto_focus(false)
                                                .line_numbers(true)
                                                .soft_wrap(false)
                                                .read_only(disabled)
                                                .value(move || draft.get())
                                                .on_change(move |v: &SharedString| {
                                                    draft.set(v.clone());
                                                    dirty.set(true);
                                                }),
                                        ),
                                )
                                .child(when(
                                    move || modal_error.with(Option::is_some),
                                    move || {
                                        inline_alert(
                                            move || modal_error.get().unwrap_or_default(),
                                            || Tone::Danger,
                                        )
                                    },
                                ))
                                .child(when(
                                    move || modal_notice.with(Option::is_some),
                                    move || {
                                        inline_alert(
                                            move || modal_notice.get().unwrap_or_default(),
                                            || Tone::Success,
                                        )
                                    },
                                )),
                        ),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .w_full()
                .flex_wrap()
                .gap(px(8.0))
                .px(px(20.0))
                .py(px(12.0))
                .border_t_1()
                .border_color(move || theme().border)
                .child(button_secondary_state(
                    t!("modules_ui.btn_check"),
                    disabled,
                    check,
                ))
                .child(button_secondary_state(
                    t!("modules_ui.close"),
                    move || busy.get(),
                    close,
                ))
                .child(button_primary_state(
                    move || {
                        if busy.get() {
                            t!("infra4_processing")
                        } else {
                            t!("modules_ui.btn_save_config")
                        }
                    },
                    disabled,
                    save,
                )),
        );

    modal(720.0, content, close)
}

// ---------------------------------------------------------------------------
// 模块卡片
// ---------------------------------------------------------------------------

fn module_card(state: ModulesState, item: ReadSignal<ModuleView>) -> impl IntoElement {
    let mod_id = item.get_untracked().id;
    let busy_ids = state.inner.busy_ids;
    let detail_id_sig = state.inner.detail_id;

    let state_enable = state.clone();
    let disable_id = state.inner.disable_id;
    let disable_error = state.inner.disable_error;
    let state_check = state.clone();

    let id_enable = mod_id.clone();
    let id_disable = mod_id.clone();
    let id_check = mod_id.clone();
    let id_detail = mod_id.clone();

    let is_busy = move || item.with(|m| busy_ids.with(|set| set.contains(&m.id)));

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .min_w(px(0.0))
                        .gap(px(8.0))
                        .child(
                            text(move || {
                                let m = item.get();
                                if m.name.is_empty() { m.id } else { m.name }
                            })
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().card_foreground),
                        )
                        .child(copyable_value(mod_id, &t!("platform5_id")))
                        .child(status_badge(
                            move || format!("v{}", item.get().version),
                            || Tone::Muted,
                        ))
                        .child(status_badge(
                            move || category_label(&item.get().category),
                            || Tone::Info,
                        ))
                        .child(when(
                            move || item.get().core,
                            || status_badge(t!("modules_ui.badge_core"), || Tone::Info),
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(status_badge(
                            move || {
                                if item.get().enabled {
                                    t!("modules_ui.state_enabled")
                                } else {
                                    t!("modules_ui.badge_disabled")
                                }
                            },
                            move || {
                                if item.get().enabled {
                                    Tone::Success
                                } else {
                                    Tone::Danger
                                }
                            },
                        ))
                        .child(status_badge(
                            move || health_label(&item.get().health.status),
                            move || health_tone(&item.get().health.status),
                        )),
                ),
        )
        .child(
            text(move || item.get().description)
                .w_full()
                .min_w(px(0.0))
                .text_size(px(13.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(when(
            move || item.with(|m| !m.dependencies.is_empty()),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(4.0))
                    .child(
                        text(t!("modules_ui.field_deps"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        text(move || item.with(|m| m.dependencies.join(", ")))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().foreground),
                    )
            },
        ))
        .child(when(
            move || item.with(|m| !m.health.message.trim().is_empty() || m.health.checked_at > 0),
            move || {
                text(move || {
                    let h = item.get().health;
                    let checked = if h.checked_at > 0 {
                        format!(" · {}", format_ts(h.checked_at))
                    } else {
                        String::new()
                    };
                    if h.message.trim().is_empty() {
                        t!("modules_ui.checked_at_only", time = format_ts(h.checked_at))
                    } else {
                        format!("{}{checked}", h.message)
                    }
                })
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground)
            },
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(when(
                    move || item.get().core,
                    move || {
                        view()
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(button_danger_outline(
                                t!("modules_ui.btn_disable"),
                                || true,
                                || {},
                            ))
                            .child(
                                text(t!("modules_ui.hint_core_locked"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                    },
                ))
                .child(when(
                    move || {
                        let m = item.get();
                        !m.core && m.enabled
                    },
                    move || {
                        let id = id_disable.clone();
                        button_danger_outline(t!("modules_ui.btn_disable"), is_busy, move || {
                            disable_error.set(None);
                            disable_id.set(Some(id.clone()));
                        })
                    },
                ))
                .child(when(
                    move || {
                        let m = item.get();
                        !m.core && !m.enabled
                    },
                    move || {
                        let s = state_enable.clone();
                        let id = id_enable.clone();
                        button_primary_state(t!("modules_ui.btn_enable"), is_busy, move || {
                            s.toggle_module(id.clone(), true)
                        })
                        .h(px(30.0))
                        .px(px(12.0))
                    },
                ))
                .child({
                    let s = state_check.clone();
                    let id = id_check.clone();
                    button_secondary_state(t!("modules_ui.btn_check"), is_busy, move || {
                        s.check_module(id.clone())
                    })
                    .h(px(30.0))
                    .px(px(10.0))
                })
                .child({
                    let id = id_detail.clone();
                    button_secondary_state(
                        t!("modules_ui.btn_detail"),
                        || false,
                        move || detail_id_sig.set(Some(id.clone())),
                    )
                    .h(px(30.0))
                    .px(px(10.0))
                })
                .child(when(is_busy, || {
                    status_badge(t!("infra4_processing"), || Tone::Info)
                })),
        )
}

fn disable_modal(state: ModulesState, id: String) -> impl IntoElement {
    let target = state.inner.disable_id;
    let busy_ids = state.inner.busy_ids;
    let error = state.inner.disable_error;
    let name = state.inner.items.with_untracked(|items| {
        items
            .iter()
            .find(|item| item.id == id)
            .map_or_else(|| id.clone(), |item| item.name.clone())
    });
    let busy = move || {
        target.with(|target| {
            target
                .as_ref()
                .is_some_and(|id| busy_ids.with(|ids| ids.contains(id)))
        })
    };
    let close = move || {
        if !busy() {
            target.set(None);
        }
    };
    let body = view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(inline_alert(
            t!("platform5_module_disable_scope", name = name),
            || Tone::Danger,
        ))
        .child(dynamic(move || {
            error.get().map(crate::ui_layout::error_state)
        }));
    let footer = crate::ui_layout::action_group()
        .child(button_secondary_state(t!("common.cancel"), busy, close))
        .child(danger_confirmation(
            t!("modules_ui.btn_disable"),
            busy,
            move || state.toggle_module(id.clone(), false),
        ));
    modal_frame(
        ModalFrame::new(
            t!("platform5_module_disable_title"),
            440.0,
            Rc::new(close),
            body,
        )
        .footer(footer),
    )
}

// ---------------------------------------------------------------------------
// 公共组件：已停用模块守卫卡片
// ---------------------------------------------------------------------------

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
    let install_open: Signal<bool> = signal(false);
    let install_busy: Signal<bool> = signal(false);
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
                .child(status_badge(t!("modules_ui.badge_disabled"), || {
                    Tone::Muted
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
                let open_modal = install_open;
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
                    .child(button_primary(
                        t!("modules_ui.btn_install_module"),
                        move || open_modal.set(true),
                    ))
            },
        ))
        .child(when(
            move || install_open.get(),
            move || {
                let st = modal_state.clone();
                let on_close: Rc<dyn Fn()> = Rc::new(move || {
                    if !install_busy.get_untracked() {
                        install_open.set(false);
                    }
                });
                let cancel = on_close.clone();
                let footer = view()
                    .flex_row()
                    .gap(px(8.0))
                    .justify_end()
                    .child(button_secondary(t!("modules_ui.close"), move || cancel()))
                    .child(button_primary_state(
                        move || {
                            if install_busy.get() {
                                t!("modules_ui.installing")
                            } else {
                                t!("modules_ui.btn_confirm_install_module")
                            }
                        },
                        move || install_busy.get(),
                        move || {
                            if install_busy.get_untracked() {
                                return;
                            }
                            let st = st.clone();
                            let slug = slug;
                            install_busy.set(true);
                            install_error.set(None);
                            st.confirm_install(slug, move |err| {
                                install_busy.set(false);
                                let ok = err.is_none();
                                install_error.set(err);
                                if ok {
                                    install_open.set(false);
                                }
                            });
                        },
                    ));
                let body = view()
                    .flex_col()
                    .gap(px(10.0))
                    .child(when(
                        move || install_error.with(Option::is_some),
                        move || {
                            inline_alert(
                                move || install_error.get().unwrap_or_default(),
                                || Tone::Danger,
                            )
                        },
                    ))
                    .child(
                        text(t!("modules_ui.install_confirm_desc"))
                            .text_size(px(13.0))
                            .text_color(move || theme().muted_foreground),
                    );
                modal_frame(
                    ModalFrame::new(
                        t!("modules_ui.install_confirm_title"),
                        480.0,
                        on_close,
                        body,
                    )
                    .height(260.0)
                    .footer(footer),
                )
                .into_element()
            },
        ))
}

// ---------------------------------------------------------------------------
// 模块管理中心页面
// ---------------------------------------------------------------------------

const CATEGORIES: [(&str, &str); 7] = [
    ("", "modules_ui.cat_all"),
    ("core", "modules_ui.cat_core"),
    ("ops", "modules_ui.cat_ops"),
    ("storage", "modules_ui.cat_storage"),
    ("container", "modules_ui.cat_container"),
    ("data", "nav.section_data"),
    ("example", "modules_ui.cat_example"),
];

pub fn modules_page(state: ModulesState) -> impl IntoElement {
    let items = state.inner.items;
    let loading = state.inner.loading;
    let error = state.inner.error;
    let notice = state.inner.notice;
    let search = state.inner.search;
    let category = state.inner.category;
    let detail_id = state.inner.detail_id;

    if !state.inner.loaded.get_untracked() && !state.inner.loading.get_untracked() {
        state.load();
    }

    let refresh_state = state.clone();
    let empty_refresh = state.clone();
    let list_state = state.clone();
    let modal_state = state.clone();
    let disable_id = state.inner.disable_id;

    let filtered_items = move || {
        let q = search.get().trim().to_ascii_lowercase();
        let cat = category.get();
        items
            .get()
            .into_iter()
            .filter(|m| {
                let cat_match = match cat {
                    "" => true,
                    "core" => m.core || m.category == "core",
                    other => m.category == other,
                };
                let q_match = q.is_empty()
                    || m.name.to_ascii_lowercase().contains(&q)
                    || m.id.to_ascii_lowercase().contains(&q)
                    || m.description.to_ascii_lowercase().contains(&q);
                cat_match && q_match
            })
            .collect::<Vec<_>>()
    };

    let summary = dynamic(move || {
        let list = items.get();
        if list.is_empty() {
            return if loading.get() {
                view().child(td_muted(t!("platform3_modules_loading_summary")))
            } else {
                view()
            };
        }
        let total = list.len();
        let enabled = list.iter().filter(|m| m.enabled).count();
        let disabled = total.saturating_sub(enabled);
        let degraded = list
            .iter()
            .filter(|m| m.health.status == "degraded")
            .count();
        let unavailable = list
            .iter()
            .filter(|m| m.health.status == "unavailable")
            .count();
        let mut row = view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(
                format!("{} {}", t!("nav.modules"), total),
                || Tone::Info,
            ))
            .child(status_badge(
                format!("{} {}", t!("modules_ui.state_enabled"), enabled),
                || Tone::Success,
            ))
            .child(status_badge(
                format!("{} {}", t!("modules_ui.badge_disabled"), disabled),
                || Tone::Danger,
            ));
        if degraded > 0 {
            row = row.child(status_badge(
                format!("{} {}", t!("modules_ui.health_degraded"), degraded),
                || Tone::Warning,
            ));
        }
        if unavailable > 0 {
            row = row.child(status_badge(
                format!("{} {}", t!("modules_ui.health_unavailable"), unavailable),
                || Tone::Danger,
            ));
        }
        row
    });

    view()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(crate::ui_layout::page_shell(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(12.0))
                .child(crate::ui_layout::toolbar(
                    summary,
                    crate::ui_layout::action_group().child(button_secondary_state(
                        working_label(t!("common.refresh"), move || loading.get()),
                        move || loading.get(),
                        move || refresh_state.load(),
                    )),
                ))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(10.0))
                        .child(
                            view()
                                .w(move || px(280.0_f32.min((window().width.0 - 64.0).max(160.0))))
                                .max_w_full()
                                .child(text_field(
                                    t!("modules_ui.search_placeholder"),
                                    search,
                                    move |v| search.set(v),
                                )),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0))
                                .children(CATEGORIES.iter().map(|&(val, label_key)| {
                                    filter_chip(
                                        t!(label_key),
                                        move || category.get() == val,
                                        move || category.set(val),
                                    )
                                })),
                        ),
                )
                .child(when(
                    move || error.with(Option::is_some),
                    move || inline_alert(move || error.get().unwrap_or_default(), || Tone::Danger),
                ))
                .child(when(
                    move || notice.with(Option::is_some),
                    move || {
                        inline_alert(move || notice.get().unwrap_or_default(), || Tone::Success)
                    },
                ))
                .child(dynamic(move || {
                    if loading.get() && items.with(Vec::is_empty) {
                        return Some(loading_state(t!("platform3_modules_loading")).into_element());
                    }
                    if error.with(Option::is_some) || !filtered_items().is_empty() {
                        return None;
                    }
                    if items.with(|list| !list.is_empty()) {
                        return Some(
                            empty_state(
                                t!("modules_ui.empty"),
                                Some(t!("platform3_modules_empty_desc")),
                                Some(
                                    button_secondary_state(
                                        t!("platform3_modules_clear_filters"),
                                        move || {
                                            search.with(|v| !v.is_empty())
                                                || category.with(|v| !v.is_empty())
                                        },
                                        move || {
                                            search.set(String::new());
                                            category.set("");
                                        },
                                    )
                                    .into_element(),
                                ),
                            )
                            .into_element(),
                        );
                    }
                    let reload = empty_refresh.clone();
                    Some(
                        empty_state(
                            t!("modules_ui.empty"),
                            Some(t!("platform3_modules_no_modules_desc")),
                            Some(
                                button_secondary_state(
                                    t!("platform3_modules_refresh"),
                                    move || loading.get(),
                                    move || reload.load(),
                                )
                                .into_element(),
                            ),
                        )
                        .into_element(),
                    )
                }))
                .child(view().w_full().flex_col().gap(px(12.0)).child(each(
                    filtered_items,
                    |m: &ModuleView| m.id.clone(),
                    move |item: ReadSignal<ModuleView>, _| module_card(list_state.clone(), item),
                ))),
        ))
        .child(dynamic(move || {
            detail_id
                .get()
                .map(|id| detail_modal(modal_state.clone(), id))
        }))
        .child(dynamic(move || {
            disable_id.get().map(|id| disable_modal(state.clone(), id))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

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
    fn ModulesSurface() -> impl IntoElement {
        let state = ModulesState::new();
        state.inner.loaded.set(true);
        state.inner.items.set(vec![
            ModuleView {
                id: "auth".into(),
                name: "核心认证".into(),
                core: true,
                enabled: true,
                version: "1.0".into(),
                ..Default::default()
            },
            ModuleView {
                id: "ops".into(),
                name: "运维模块".into(),
                category: "ops".into(),
                enabled: false,
                version: "1.0".into(),
                ..Default::default()
            },
        ]);
        view().flex_1().child(modules_page(state))
    }

    #[test]
    fn modules_page_renders_actions_and_filters() {
        let size = Size::new(Points(1280.), Points(800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<ModulesSurface>(|| ()));
        let init = core.commit().unwrap().items;
        for label in [
            "核心认证",
            "运维模块",
            "modules_ui.btn_enable",
            "modules_ui.btn_disable",
            "modules_ui.hint_core_locked",
            "modules_ui.btn_check",
            "modules_ui.btn_detail",
        ] {
            assert!(has_text(&init, label), "missing {label}");
        }
        let core_item = text_node(&init, "核心认证");
        let ops_item = text_node(&init, "运维模块");
        let mut mounted = init;
        let changed = press(&mut core, &mounted, "modules_ui.cat_ops");
        mounted.extend(changed);
        assert!(core.measure(core_item).is_none());
        assert!(core.measure(ops_item).is_some());
        let changed = press(&mut core, &mounted, "modules_ui.cat_all");
        assert!(has_text(&changed, "核心认证"));
        assert!(core.measure(ops_item).is_some());
    }

    #[component]
    fn DisabledCardSurface() -> impl IntoElement {
        let state = ModulesState::new();
        state.inner.loaded.set(true);
        view()
            .flex_1()
            .child(module_disabled_card(state, "docker", || {}))
    }

    #[test]
    fn disabled_card_install_requires_confirmation_and_can_cancel() {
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
        assert!(!has_text(&init, "modules_ui.install_confirm_title"));
        let opened = press(&mut core, &init, "modules_ui.btn_install_module");
        assert!(has_text(&opened, "modules_ui.install_confirm_title"));
        assert!(has_text(&opened, "modules_ui.btn_confirm_install_module"));
        let title = text_node(&opened, "modules_ui.install_confirm_title");
        let _closed = press(&mut core, &opened, "modules_ui.close");
        assert!(core.measure(title).is_none());
    }
}
