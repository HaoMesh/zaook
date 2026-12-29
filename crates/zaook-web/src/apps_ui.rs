//! 统一应用中心：按需启用、安装、更新与操作计划确认。

use std::{collections::BTreeMap, rc::Rc};

use nsh_base::{SelectItem, button, select, theme};
use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::app_icons;
use crate::icons::{Icon, ui_icon};
use crate::modules_ui::ModulesState;
use crate::ui::{
    ModalFrame, Tone, button_primary, button_primary_state, button_secondary,
    button_secondary_state, field_group, filter_chip, inline_alert, kv_row, modal_frame,
    password_field, status_badge, text_field, tone_fg,
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AppHealth {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub checked_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ParameterSpec {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub min: Option<u16>,
    #[serde(default)]
    pub max: Option<u16>,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AppVariant {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub requirements: Vec<Value>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub parameter_schema: Vec<ParameterSpec>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AppSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub module_id: Option<String>,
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
    pub risk: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub page_slugs: Vec<String>,
    #[serde(default)]
    pub route_prefixes: Vec<String>,
    #[serde(default)]
    pub variants: Vec<AppVariant>,
    #[serde(default)]
    pub availability: String,
    #[serde(default)]
    pub desired_state: String,
    #[serde(default)]
    pub observed_state: String,
    #[serde(default)]
    pub ownership: String,
    #[serde(default)]
    pub health: AppHealth,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub instance_count: usize,
    #[serde(default)]
    pub primary_instance_id: Option<String>,
    #[serde(default)]
    pub available_actions: Vec<String>,
    #[serde(default)]
    pub available_versions: Vec<String>,
    #[serde(default)]
    pub update_versions: Vec<String>,
    #[serde(default)]
    pub changelog_url: String,
}

#[derive(Deserialize)]
struct AppsListData {
    #[serde(default)]
    items: Vec<AppSummary>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct CapabilityItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub detail: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct CapabilitySummary {
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub mem_total_mb: u64,
    #[serde(default)]
    pub mem_available_mb: u64,
    #[serde(default)]
    pub checked_at: i64,
    #[serde(default)]
    pub capabilities: Vec<CapabilityItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct PlanView {
    #[serde(default)]
    pub plan_id: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub variant_id: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub executable: bool,
    #[serde(default)]
    pub risk: String,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub expires_in: i64,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub digest: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ApplyPlanResult {
    #[serde(default)]
    pub operation_id: String,
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AppInstanceView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub variant_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub ownership: String,
    #[serde(default)]
    pub desired_state: String,
    #[serde(default)]
    pub observed_state: String,
    #[serde(default)]
    pub health: AppHealth,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AppDetailView {
    #[serde(default)]
    pub app: AppSummary,
    #[serde(default)]
    pub instances: Vec<AppInstanceView>,
    #[serde(default)]
    pub dependents: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub plugin_ui: Option<Value>,
    #[serde(default)]
    pub initial_config: Value,
}

struct AppsInner {
    owner: Owner,
    modules: ModulesState,
    items: Signal<Vec<AppSummary>>,
    caps: Signal<Option<CapabilitySummary>>,
    loaded: Signal<bool>,
    loading: Signal<bool>,
    load_seq: Signal<u64>,
    busy: Signal<bool>,
    error: Signal<Option<String>>,
    notice: Signal<Option<String>>,
    search: Signal<String>,
    sort: Signal<&'static str>,
    category: Signal<&'static str>,
    page: Signal<usize>,
    page_size: Signal<usize>,
    detail_tab: Signal<&'static str>,
    modal_seq: Signal<u64>,
    plan: Signal<Option<PlanView>>,
    detail: Signal<Option<Rc<AppDetailView>>>,
    plan_error: Signal<Option<String>>,
}

#[derive(Clone)]
pub struct AppsState {
    inner: Rc<AppsInner>,
}

impl AppsState {
    pub fn new(modules: ModulesState) -> Self {
        Self {
            inner: Rc::new(AppsInner {
                owner: Owner::current(),
                modules,
                items: signal(Vec::new()),
                caps: signal(None),
                loaded: signal(false),
                loading: signal(false),
                load_seq: signal(0),
                busy: signal(false),
                error: signal(None),
                notice: signal(None),
                search: signal(String::new()),
                sort: signal("default"),
                category: signal(""),
                page: signal(1usize),
                page_size: signal(10usize),
                detail_tab: signal("overview"),
                modal_seq: signal(0),
                plan: signal(None),
                detail: signal(None),
                plan_error: signal(None),
            }),
        }
    }

    pub fn reset(&self) {
        let i = &self.inner;
        i.items.set(Vec::new());
        i.caps.set(None);
        i.loaded.set(false);
        i.loading.set(false);
        i.busy.set(false);
        i.error.set(None);
        i.notice.set(None);
        i.search.set(String::new());
        i.sort.set("default");
        i.category.set("");
        i.page.set(1);
        i.page_size.set(10);
        i.detail_tab.set("overview");
        i.load_seq.update(|seq| *seq += 1);
        i.modal_seq.update(|seq| *seq += 1);
        i.plan.set(None);
        i.detail.set(None);
        i.plan_error.set(None);
    }

    pub fn load(&self) {
        let i = &self.inner;
        // 操作完成后的刷新可覆盖仍在途的旧列表请求。
        let load_seq = i.load_seq;
        let seq = load_seq.get_untracked() + 1;
        load_seq.set(seq);
        i.loading.set(true);
        i.error.set(None);

        let items = i.items;
        let caps = i.caps;
        let loaded = i.loaded;
        let loading = i.loading;
        let error = i.error;
        let token = crate::session_token();
        let csrf = crate::session_csrf();

        crate::spawn_root(i.owner, async move {
            let apps_res = crate::api_send(
                "GET",
                "/api/v1/apps?include_core=true",
                None,
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            let caps_res = crate::api_send(
                "GET",
                "/api/v1/apps/capabilities",
                None,
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            if load_seq.get_untracked() != seq {
                return;
            }
            loading.set(false);
            match apps_res {
                Ok((status, body)) => match crate::decode_api::<AppsListData>(status, &body) {
                    Ok(data) => {
                        items.set(data.items);
                        loaded.set(true);
                    }
                    Err(_) => error.set(Some(error_message(status, &body))),
                },
                Err(e) => error.set(Some(e)),
            }
            if let Ok((status, body)) = caps_res
                && let Ok(data) = crate::decode_api::<CapabilitySummary>(status, &body)
            {
                caps.set(Some(data));
            }
        });
    }

    fn request_plan(
        &self,
        app_id: String,
        action: &'static str,
        variant_id: Option<String>,
        parameters: Value,
    ) {
        let i = &self.inner;
        if i.busy.get_untracked() || i.plan.with_untracked(Option::is_some) {
            return;
        }
        let modal_seq = i.modal_seq;
        let seq = modal_seq.get_untracked() + 1;
        modal_seq.set(seq);
        i.busy.set(true);
        i.detail.set(None);
        i.plan_error.set(None);
        i.error.set(None);
        i.notice.set(None);
        let plan = i.plan;
        let busy = i.busy;
        let error = i.error;
        let token = crate::session_token();
        let csrf = crate::session_csrf();
        crate::spawn_root(i.owner, async move {
            let body = plan_payload(&app_id, action, variant_id, parameters);
            let res = crate::api_send(
                "POST",
                "/api/v1/apps/plans",
                Some(&body),
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            if modal_seq.get_untracked() != seq {
                return;
            }
            busy.set(false);
            match res {
                Ok((status, text)) => match crate::decode_api::<PlanView>(status, &text) {
                    Ok(p) => plan.set(Some(p)),
                    Err(_) => error.set(Some(error_message(status, &text))),
                },
                Err(e) => error.set(Some(e)),
            }
        });
    }

    fn confirm_plan(&self) {
        let i = &self.inner;
        if i.busy.get_untracked() {
            return;
        }
        let Some(plan) = i.plan.get_untracked().filter(|p| p.executable) else {
            return;
        };
        let modal_seq = i.modal_seq;
        let seq = modal_seq.get_untracked();
        i.busy.set(true);
        i.plan_error.set(None);
        let plan_sig = i.plan;
        let busy = i.busy;
        let notice = i.notice;
        let plan_error = i.plan_error;
        let state_reload = self.clone();
        let owner = i.owner;
        let refresh_owner = owner;
        let token = crate::session_token();
        let csrf = crate::session_csrf();
        crate::spawn_root(owner, async move {
            let path = format!("/api/v1/apps/plans/{}/apply", encode_segment(&plan.plan_id));
            let body = json!({ "digest": plan.digest, "confirmed": true });
            let res = crate::api_send(
                "POST",
                &path,
                Some(&body),
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            if modal_seq.get_untracked() != seq {
                return;
            }
            busy.set(false);
            match res {
                Ok((status, text)) => match crate::decode_api::<ApplyPlanResult>(status, &text) {
                    Ok(result) => {
                        plan_sig.set(None);
                        let label = match plan.action.as_str() {
                            "enable" => t!("apps_ui.action_enable"),
                            "disable" => t!("apps_ui.action_disable"),
                            "install" => t!("apps_ui.action_install"),
                            "uninstall" => t!("apps_ui.action_uninstall"),
                            "update" => t!("apps_ui.action_update"),
                            "deploy" => t!("apps_ui.action_deploy"),
                            "remove" => t!("apps_ui.action_remove"),
                            "start" => t!("apps_ui.action_start"),
                            "stop" => t!("apps_ui.action_stop"),
                            "restart" => t!("apps_ui.action_restart"),
                            _ => t!("apps_ui.action_enable"),
                        };
                        notice.set(Some(
                            t!(
                                "apps_ui.notice_applied",
                                action = label,
                                status = result.status
                            )
                            .to_string(),
                        ));
                        state_reload.refresh_after_change();
                        if result.status == "running" {
                            // 系统软件操作由后台任务异步完成，延迟多次刷新列表。
                            let st = state_reload.clone();
                            refresh_owner.clone().run(move || {
                                set_timeout(std::time::Duration::from_millis(1500), move || {
                                    st.refresh_after_change();
                                });
                            });
                            let st_late = state_reload.clone();
                            refresh_owner.clone().run(move || {
                                set_timeout(std::time::Duration::from_millis(5000), move || {
                                    st_late.refresh_after_change();
                                });
                            });
                            let st_later = state_reload.clone();
                            refresh_owner.run(move || {
                                set_timeout(std::time::Duration::from_millis(12000), move || {
                                    st_later.refresh_after_change();
                                });
                            });
                        }
                    }
                    Err(_) => plan_error.set(Some(error_message(status, &text))),
                },
                Err(e) => plan_error.set(Some(e)),
            }
        });
    }

    fn refresh_after_change(&self) {
        // 同步刷新侧栏与页面守卫的模块状态
        self.inner.modules.load();
        self.load();
    }

    fn open_detail(&self, app_id: String, tab: &'static str) {
        let i = &self.inner;
        if i.busy.get_untracked() || i.plan.with_untracked(Option::is_some) {
            return;
        }
        // 连续点击列表时只接受最后一次请求，不能用旧详情盖住操作计划。
        let modal_seq = i.modal_seq;
        let seq = modal_seq.get_untracked() + 1;
        modal_seq.set(seq);
        let detail = i.detail;
        let error = i.error;
        let detail_tab = i.detail_tab;
        let owner = i.owner;
        let token = crate::session_token();
        let csrf = crate::session_csrf();
        crate::spawn_root(owner, async move {
            let path = format!("/api/v1/apps/{}", encode_segment(&app_id));
            let result =
                crate::api_send("GET", &path, None, token.as_deref(), csrf.as_deref()).await;
            if modal_seq.get_untracked() != seq {
                return;
            }
            match result {
                Ok((status, text)) => match crate::decode_api::<AppDetailView>(status, &text) {
                    Ok(data) => {
                        detail_tab.set(tab);
                        detail.set(Some(Rc::new(data)));
                    }
                    Err(_) => error.set(Some(error_message(status, &text))),
                },
                Err(e) => error.set(Some(e)),
            }
        });
    }
}

fn plan_payload(
    app_id: &str,
    action: &str,
    variant_id: Option<String>,
    parameters: Value,
) -> Value {
    let mut body = json!({ "app_id": app_id, "action": action });
    if let Some(id) = variant_id {
        body["variant_id"] = Value::String(id);
    }
    if parameters.as_object().is_some_and(|map| !map.is_empty()) {
        body["parameters"] = parameters;
    }
    body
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

fn error_message(status: u16, body: &str) -> String {
    if let Ok(env) = serde_json::from_str::<crate::ApiErrorEnvelope>(body)
        && !env.error.message.trim().is_empty()
    {
        return env.error.message;
    }
    crate::decode_api_error(status, body)
}

#[allow(dead_code)]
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

fn deployment_label(driver: &str) -> String {
    match driver {
        "builtin" => t!("apps_ui.deploy_builtin"),
        "apt" => t!("apps_ui.deploy_system"),
        "docker" => t!("apps_ui.deploy_docker"),
        "plugin" => t!("apps_ui.deploy_plugin"),
        other => other.to_owned(),
    }
}

fn category_label(category: &str) -> String {
    match category {
        "core" => t!("apps_ui.cat_core"),
        "monitor" => t!("apps_ui.cat_monitor"),
        "system" => t!("apps_ui.cat_system"),
        "web" => t!("apps_ui.cat_web"),
        "database" => t!("apps_ui.cat_database"),
        "mail" => t!("apps_ui.cat_mail"),
        "security" => t!("apps_ui.cat_security"),
        "storage" => t!("apps_ui.cat_storage"),
        "network" => t!("apps_ui.cat_network"),
        "container" => t!("apps_ui.cat_container"),
        "plugin" => t!("apps_ui.cat_plugin"),
        "example" => t!("apps_ui.cat_example"),
        "" => t!("common.unknown"),
        other => other.to_owned(),
    }
}

fn health_label(status: &str) -> String {
    match status {
        "healthy" => t!("apps_ui.health_healthy"),
        "degraded" => t!("apps_ui.health_degraded"),
        "unhealthy" | "unavailable" => t!("apps_ui.health_unavailable"),
        "disabled" => t!("apps_ui.health_disabled"),
        _ => t!("common.unknown"),
    }
}

#[allow(dead_code)]
fn health_tone(status: &str) -> Tone {
    match status {
        "healthy" => Tone::Success,
        "degraded" => Tone::Warning,
        "unhealthy" | "unavailable" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn pill(label: impl IntoReactive<SharedString>) -> View {
    view()
        .flex_row()
        .items_center()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(999.0))
        .bg(move || theme().muted)
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
}

// ---------------------------------------------------------------------------
// 主页面
// ---------------------------------------------------------------------------

pub fn apps_page(state: AppsState) -> impl IntoElement {
    let inner = state.inner.clone();
    let items = inner.items;
    let caps = inner.caps;
    let loading = inner.loading;
    let error = inner.error;
    let notice = inner.notice;
    let search = inner.search;
    let sort = inner.sort;
    let category = inner.category;
    let page = inner.page;
    let page_size = inner.page_size;
    let plan = inner.plan;
    let detail = inner.detail;

    if !inner.loaded.get_untracked() && !loading.get_untracked() {
        state.load();
    }

    let refresh_state = state.clone();
    let plan_modal_state = state.clone();
    let detail_state = state.clone();
    let body_state = state.clone();

    let header = crate::ui_layout::toolbar(
        view(),
        crate::ui_layout::action_group().child(button_secondary_state(
            t!("common.refresh"),
            move || loading.get(),
            move || refresh_state.load(),
        )),
    );

    let summary_banner = dynamic(move || {
        let (total, on, plugins) = items.with(|list| {
            (
                list.len(),
                list.iter().filter(|a| app_active(a)).count(),
                list.iter().filter(|a| a.id.starts_with("plugin.")).count(),
            )
        });
        let off = total.saturating_sub(on);
        let mut text_line =
            t!("apps_ui.banner_summary", total = total, on = on, off = off).to_string();
        if plugins > 0 {
            text_line.push_str(" · ");
            text_line.push_str(&t!("apps_ui.banner_plugins", n = plugins));
        }
        view()
            .w_full()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .flex_wrap()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(move || theme().border)
            .bg(move || theme().card)
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        view()
                            .w(px(6.0))
                            .h(px(6.0))
                            .flex_none()
                            .rounded(px(999.0))
                            .bg(move || theme().primary),
                    )
                    .child(
                        text(SharedString::from(text_line))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(button_secondary(
                        t!("apps_ui.sort_cycle", label = sort_label(sort.get())).to_string(),
                        move || {
                            sort.set(match sort.get_untracked() {
                                "default" => "name",
                                "name" => "state",
                                _ => "default",
                            });
                            page.set(1);
                        },
                    )),
            )
    });

    let caps_strip = dynamic(move || {
        caps.with(|summary| {
            summary.as_ref().map(|summary| {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .children(summary.capabilities.iter().map(|cap| {
                        let tone = if cap.available {
                            Tone::Success
                        } else {
                            Tone::Muted
                        };
                        status_badge(cap_label(&cap.id), move || tone)
                    }))
            })
        })
    });

    let filters = view()
        .w_full()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            view()
                .w(move || px(240.0_f32.min((window().width.0 - 64.0).max(160.0))))
                .max_w_full()
                .child(text_field(
                    t!("apps_ui.search_placeholder"),
                    search,
                    move |v| {
                        search.set(v);
                        page.set(1);
                    },
                )),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .children(CATEGORY_TABS.iter().map(|&(val, key)| {
                    filter_chip(
                        t!(key).to_string(),
                        move || category.get() == val,
                        move || {
                            category.set(val);
                            page.set(1);
                        },
                    )
                })),
        );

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
                .child(header)
                .child(summary_banner)
                .child(caps_strip)
                .child(filters)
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
                .child(when(
                    move || loading.get() && items.with(Vec::is_empty),
                    move || {
                        text(t!("common.loading"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground)
                    },
                ))
                .child(dynamic(move || {
                    let query = search.get().trim().to_ascii_lowercase();
                    let category = category.get();
                    let sort = sort.get();
                    let size = page_size.get().max(1);
                    let requested = page.get();
                    items.with(|items| {
                        let list = filtered_items(items, &query, category, sort);
                        let total = list.len();
                        let (current, pages) = page_bounds(total, size, requested);
                        if requested != current {
                            page.set(current);
                        }
                        if total == 0 {
                            return view().w_full().py(px(16.0)).child(
                                text(t!("apps_ui.empty"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                            );
                        }
                        let start = (current - 1) * size;
                        let slice = &list[start..(start + size).min(total)];
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(8.0))
                            .child(app_table(&body_state, slice))
                            .child(pagination_bar(page, page_size, total, current, pages))
                    })
                })),
        ))
        .child(dynamic(move || {
            plan.get().map(|p| plan_modal(plan_modal_state.clone(), p))
        }))
        .child(dynamic(move || {
            detail.get().map(|d| detail_modal(detail_state.clone(), d))
        }))
}

fn filtered_items<'a>(
    items: &'a [AppSummary],
    query: &str,
    category: &str,
    sort: &str,
) -> Vec<&'a AppSummary> {
    let mut list: Vec<_> = items
        .iter()
        .filter(|a| {
            (category.is_empty() || a.category == category)
                && (query.is_empty()
                    || a.name.to_ascii_lowercase().contains(query)
                    || a.id.to_ascii_lowercase().contains(query)
                    || a.description.to_ascii_lowercase().contains(query))
        })
        .collect();
    match sort {
        "name" => list.sort_by_cached_key(|a| a.name.to_lowercase()),
        "state" => list.sort_by_key(|a| !app_active(a)),
        _ => {}
    }
    list
}

fn page_bounds(total: usize, size: usize, requested: usize) -> (usize, usize) {
    let pages = total.div_ceil(size).max(1);
    (requested.clamp(1, pages), pages)
}

fn sort_label(sort: &str) -> String {
    match sort {
        "name" => t!("apps_ui.sort_name"),
        "state" => t!("apps_ui.sort_state"),
        _ => t!("apps_ui.sort_default"),
    }
}

fn category_tone(category: &str) -> Tone {
    match category {
        "web" => Tone::Info,
        "database" => Tone::Warning,
        "security" => Tone::Danger,
        "container" => Tone::Success,
        "plugin" | "core" => Tone::Info,
        _ => Tone::Muted,
    }
}

fn panel_icon(app_id: &str) -> Option<Icon> {
    let module = app_id.strip_prefix("panel.")?;
    Some(match module {
        "overview" => Icon::Overview,
        "monitor" => Icon::Monitor,
        "processes" => Icon::Processes,
        "files" => Icon::Files,
        "terminal" => Icon::Terminal,
        "services" => Icon::Services,
        "cron" => Icon::Cron,
        "logs" => Icon::Logs,
        "syslog" => Icon::Syslog,
        "docker" => Icon::Docker,
        "network" => Icon::Network,
        "website" => Icon::Website,
        "certificate" => Icon::Shield,
        "database" => Icon::Database,
        "firewall" => Icon::Firewall,
        "ssh" => Icon::Ssh,
        "mail" => Icon::Mail,
        "ftp" => Icon::Folder,
        "backups" => Icon::FileArchive,
        "toolbox" => Icon::PackageOpen,
        "apps" => Icon::Modules,
        "settings" => Icon::Settings,
        _ => return None,
    })
}

fn category_icon(category: &str) -> Icon {
    match category {
        "web" => Icon::Website,
        "database" | "storage" => Icon::Database,
        "security" | "network" => Icon::Firewall,
        "container" => Icon::Docker,
        "mail" => Icon::Mail,
        "plugin" => Icon::Modules,
        "example" => Icon::FileCode,
        "core" | "monitor" | "system" => Icon::System,
        _ => Icon::PackageOpen,
    }
}

fn app_icon(app_id: &str, name: &str, category: &str, size: f32) -> View {
    if let Some(icon) = panel_icon(app_id) {
        return view()
            .w(px(size))
            .h(px(size))
            .flex_none()
            .child(ui_icon(icon, size).text_color(move || theme().primary));
    }
    if let Some(markup) = app_icons::brand_svg(app_id, name) {
        return view()
            .w(px(size))
            .h(px(size))
            .flex_none()
            .flex_row()
            .items_center()
            .justify_center()
            .rounded(px(size * 0.24))
            .bg(move || theme().foreground.opacity(0.12))
            .child(
                svg(ImageSrc::svg_markup(markup))
                    .w(px(size * 0.82))
                    .h(px(size * 0.82)),
            );
    }
    let tone = category_tone(category);
    view()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(size * 0.26))
        .bg(move || tone_fg(tone).opacity(0.14))
        .child(ui_icon(category_icon(category), size * 0.62).text_color(move || tone_fg(tone)))
}

fn primary_driver(app: &AppSummary) -> &str {
    // 双模应用的 enabled 仅表示 APT 状态，容器可能已经单独部署。
    if !app.enabled && app.instance_count > 0 && app.variants.iter().any(|v| v.driver == "docker") {
        return "docker";
    }
    app.variants
        .first()
        .map_or("builtin", |v| v.driver.as_str())
}

fn app_active(app: &AppSummary) -> bool {
    app.enabled || (app.instance_count > 0 && is_system_app(app))
}

fn app_status(app: &AppSummary) -> (String, Tone) {
    if app.core {
        (t!("apps_ui.state_core"), Tone::Info)
    } else if primary_driver(app) == "docker" {
        if app_active(app) {
            (t!("apps_ui.state_deployed"), Tone::Success)
        } else {
            (t!("apps_ui.state_not_deployed"), Tone::Muted)
        }
    } else if is_system_app(app) {
        if app_active(app) {
            (t!("apps_ui.state_installed"), Tone::Success)
        } else {
            (t!("apps_ui.state_not_installed"), Tone::Muted)
        }
    } else if app.enabled {
        (t!("apps_ui.state_enabled"), Tone::Success)
    } else {
        (t!("apps_ui.state_disabled"), Tone::Muted)
    }
}

fn plan_button(
    state: &AppsState,
    id: &str,
    action: &'static str,
    label: SharedString,
    primary: bool,
    variant_id: Option<String>,
    parameters: Value,
) -> nsh_base::ButtonElement {
    let s = state.clone();
    let target = id.to_string();
    let busy = state.inner.busy;
    let press = move || {
        if busy.get_untracked() {
            return;
        }
        s.request_plan(
            target.clone(),
            action,
            variant_id.clone(),
            parameters.clone(),
        );
    };
    if primary {
        button_primary_state(label, move || busy.get(), press)
    } else {
        button_secondary_state(label, move || busy.get(), press)
    }
}

fn action_has(app: &AppSummary, name: &str) -> bool {
    app.available_actions.iter().any(|a| a == name)
}

fn is_system_app(app: &AppSummary) -> bool {
    app.variants
        .iter()
        .any(|v| v.driver == "apt" || v.driver == "docker")
}

fn is_installed_system(app: &AppSummary) -> bool {
    is_system_app(app)
        && (app_active(app)
            || app.available_actions.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "uninstall" | "remove" | "start" | "stop" | "restart" | "update"
                )
            }))
}

fn can_update(app: &AppSummary) -> bool {
    action_has(app, "update")
        && app.variants.iter().any(|v| {
            // 双模摘要只有 APT 的当前版本，Docker 的标签须在详情中按实例核对。
            if (v.driver == "apt" && action_has(app, "install"))
                || (v.driver == "docker" && action_has(app, "deploy"))
            {
                return false;
            }
            let dual_docker = v.driver == "docker"
                && action_has(app, "remove")
                && app.variants.iter().any(|v| v.driver == "apt");
            app.update_versions.iter().any(|version| {
                v.versions.contains(version) && (dual_docker || version_gt(version, &app.version))
            })
        })
}

/// 列表和概览共用同一组可执行操作，只有「更新」的导航入口不同。
fn management_actions(state: &AppsState, app: &AppSummary, on_update: impl Fn() + 'static) -> View {
    let mut row = view().flex_row().items_center().flex_wrap().gap(px(6.0));
    if app.ownership == "external" {
        return row;
    }
    if can_update(app) {
        row = row.child(button_primary(t!("apps_ui.action_update"), on_update));
    }
    let actions: &[&'static str] = if is_system_app(app) {
        &["start", "restart", "stop", "uninstall", "remove"]
    } else {
        &["enable", "disable"]
    };
    for &action in actions {
        if !action_has(app, action) {
            continue;
        }
        let label = match action {
            "start" => t!("apps_ui.action_start"),
            "restart" => t!("apps_ui.action_restart"),
            "stop" => t!("apps_ui.action_stop"),
            "uninstall" => t!("apps_ui.action_uninstall"),
            "remove" => t!("apps_ui.action_remove"),
            "enable" => t!("apps_ui.action_enable"),
            _ => t!("apps_ui.action_disable"),
        };
        row = row.child(plan_button(
            state,
            &app.id,
            action,
            SharedString::from(label),
            action == "enable",
            None,
            Value::Null,
        ));
    }
    row
}

fn row_actions(state: &AppsState, app: &AppSummary) -> View {
    let s = state.clone();
    let id = app.id.clone();
    let open = move || s.open_detail(id.clone(), "overview");
    if is_system_app(app) && !is_installed_system(app) {
        return view().child(button_primary(t!("apps_ui.action_install"), open));
    }
    let s = state.clone();
    let id = app.id.clone();
    management_actions(state, app, move || s.open_detail(id.clone(), "versions"))
        .child(button_secondary(t!("apps_ui.btn_detail"), open))
}

fn app_list_row(state: &AppsState, app: &AppSummary, last: bool) -> View {
    let (status_text, status_tone) = app_status(app);
    let driver = primary_driver(app);
    let meta = format!(
        "{} · {} · {}",
        app.id,
        deployment_label(driver),
        category_label(&app.category)
    );
    let detail_state = state.clone();
    let detail_id = app.id.clone();
    let name_text = view().min_w(px(0.0)).child(
        text(SharedString::from(app.name.clone()))
            .text_size(px(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || theme().foreground)
            .truncate()
            .on_press(move || detail_state.open_detail(detail_id.clone(), "overview")),
    );
    let name_row = view()
        .w_full()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(name_text);
    let name_cell = view()
        .w(px(236.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(app_icon(&app.id, &app.name, &app.category, 32.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(2.0))
                .child(name_row)
                .child(
                    text(SharedString::from(meta))
                        .text_size(px(10.5))
                        .text_color(move || theme().muted_foreground)
                        .truncate(),
                ),
        );

    let mut desc_cell = view()
        .flex_1()
        .min_w(px(120.0))
        .flex_col()
        .gap(px(2.0))
        .child(
            view().w_full().max_h(px(34.0)).overflow_hidden().child(
                text(SharedString::from(app.description.clone()))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(move || theme().muted_foreground),
            ),
        );
    let health_message = app.health.message.trim();
    if !health_message.is_empty() {
        desc_cell = desc_cell.child(
            text(SharedString::from(health_message.to_string()))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground)
                .truncate(),
        );
    }

    let mut row = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(10.0))
        .child(name_cell)
        .child(desc_cell)
        .child(
            view()
                .w(px(84.0))
                .flex_none()
                .child(status_badge(SharedString::from(status_text), move || {
                    status_tone
                })),
        )
        .child(row_actions(state, app).min_w(px(0.0)));
    if !last {
        row = row.border_b_1().border_color(move || theme().border);
    }
    row
}

fn col_head(label: String, extra: View) -> View {
    extra.child(
        text(SharedString::from(label))
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground),
    )
}

fn app_table(state: &AppsState, list: &[&AppSummary]) -> View {
    let total = list.len();
    let mut panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(7.0))
                .border_b_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .child(col_head(
                    t!("apps_ui.col_name").to_string(),
                    view().w(px(236.0)).flex_none(),
                ))
                .child(col_head(
                    t!("apps_ui.col_desc").to_string(),
                    view().flex_1().min_w(px(120.0)),
                ))
                .child(col_head(
                    t!("apps_ui.col_status").to_string(),
                    view().w(px(84.0)).flex_none(),
                ))
                .child(col_head(
                    t!("apps_ui.col_actions").to_string(),
                    view().flex_none(),
                )),
        );
    for (index, app) in list.iter().enumerate() {
        panel = panel.child(app_list_row(state, app, index + 1 == total));
    }
    panel
}

fn cap_label(id: &str) -> String {
    match id {
        "cap.systemd" => t!("apps_ui.cap_systemd"),
        "cap.apt" => t!("apps_ui.cap_apt"),
        "cap.docker.api" => t!("apps_ui.cap_docker_api"),
        "cap.docker.compose.v2" => t!("apps_ui.cap_docker_compose"),
        other => other.to_owned(),
    }
}

const CATEGORY_TABS: [(&str, &str); 12] = [
    ("", "apps_ui.cat_all"),
    ("monitor", "apps_ui.cat_monitor"),
    ("system", "apps_ui.cat_system"),
    ("web", "apps_ui.cat_web"),
    ("database", "apps_ui.cat_database"),
    ("mail", "apps_ui.cat_mail"),
    ("security", "apps_ui.cat_security"),
    ("storage", "apps_ui.cat_storage"),
    ("network", "apps_ui.cat_network"),
    ("container", "apps_ui.cat_container"),
    ("plugin", "apps_ui.cat_plugin"),
    ("core", "apps_ui.cat_core"),
];

fn plan_modal(state: AppsState, plan: PlanView) -> impl IntoElement {
    let plan_sig = state.inner.plan;
    let busy = state.inner.busy;
    let plan_error = state.inner.plan_error;
    let confirm_state = state.clone();
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !busy.get_untracked() {
            plan_sig.set(None);
        }
    });
    let cancel_click = on_close.clone();
    let action_kind: &'static str = match plan.action.as_str() {
        "enable" => "enable",
        "disable" => "disable",
        "install" => "install",
        "uninstall" => "uninstall",
        "update" => "update",
        "deploy" => "deploy",
        "remove" => "remove",
        "start" => "start",
        "stop" => "stop",
        "restart" => "restart",
        _ => "other",
    };
    let title = match action_kind {
        "enable" => t!("apps_ui.plan_title_enable", app = plan.app_id.clone()).to_string(),
        "disable" => t!("apps_ui.plan_title_disable", app = plan.app_id.clone()).to_string(),
        "install" => t!("apps_ui.plan_title_install", app = plan.app_id.clone()).to_string(),
        "uninstall" => t!("apps_ui.plan_title_uninstall", app = plan.app_id.clone()).to_string(),
        "update" => t!("apps_ui.plan_title_update", app = plan.app_id.clone()).to_string(),
        "deploy" => t!("apps_ui.plan_title_deploy", app = plan.app_id.clone()).to_string(),
        "remove" => t!("apps_ui.plan_title_remove", app = plan.app_id.clone()).to_string(),
        "start" => t!("apps_ui.plan_title_start", app = plan.app_id.clone()).to_string(),
        "stop" => t!("apps_ui.plan_title_stop", app = plan.app_id.clone()).to_string(),
        "restart" => t!("apps_ui.plan_title_restart", app = plan.app_id.clone()).to_string(),
        _ => format!("{}: {}", t!("apps_ui.plan_confirm_title"), plan.app_id),
    };
    let plan_driver_label = deployment_label(&plan.driver);

    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(status_badge(plan_driver_label.clone(), || Tone::Info)),
        );

    if !plan.conflicts.is_empty() {
        body = body.child(
            view()
                .flex_col()
                .gap(px(4.0))
                .children(plan.conflicts.iter().map(|c| {
                    text(SharedString::from(format!("• {c}")))
                        .text_size(px(12.0))
                        .text_color(move || theme().destructive)
                })),
        );
    }
    if !plan.warnings.is_empty() {
        body = body.child(
            view()
                .flex_col()
                .gap(px(4.0))
                .children(plan.warnings.iter().map(|w| {
                    text(SharedString::from(format!("• {w}")))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground)
                })),
        );
    }
    body = body.child(
        view()
            .w_full()
            .flex_col()
            .gap(px(4.0))
            .child(
                text(t!("apps_ui.plan_steps"))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().card_foreground),
            )
            .children(plan.steps.iter().enumerate().map(|(i, step)| {
                text(SharedString::from(format!("{}. {step}", i + 1)))
                    .text_size(px(12.0))
                    .text_color(move || theme().foreground)
            })),
    );
    body = body.child(
        text(SharedString::from(format!(
            "{}: {}  ·  {}: {}",
            t!("apps_ui.plan_plan_id"),
            plan.plan_id,
            t!("apps_ui.plan_expires"),
            t!("apps_ui.plan_expires_secs", secs = plan.expires_in)
        )))
        .text_size(px(11.0))
        .text_color(move || theme().muted_foreground),
    );
    body = body.child(when(
        move || plan_error.with(Option::is_some),
        move || {
            inline_alert(
                move || plan_error.get().unwrap_or_default(),
                || Tone::Danger,
            )
        },
    ));

    let footer = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(button_secondary_state(
            t!("apps_ui.cancel"),
            move || busy.get(),
            move || cancel_click(),
        ))
        .child(button_primary_state(
            move || {
                if busy.get() {
                    t!("apps_ui.applying")
                } else {
                    match action_kind {
                        "enable" => t!("apps_ui.btn_confirm_enable"),
                        "disable" => t!("apps_ui.btn_confirm_disable"),
                        "install" => t!("apps_ui.btn_confirm_install"),
                        "uninstall" => t!("apps_ui.btn_confirm_uninstall"),
                        "update" => t!("apps_ui.btn_confirm_update"),
                        "deploy" => t!("apps_ui.btn_confirm_deploy"),
                        "remove" => t!("apps_ui.btn_confirm_remove"),
                        "start" => t!("apps_ui.btn_confirm_start"),
                        "stop" => t!("apps_ui.btn_confirm_stop"),
                        "restart" => t!("apps_ui.btn_confirm_restart"),
                        _ => t!("apps_ui.btn_confirm_enable"),
                    }
                }
            },
            move || busy.get() || !plan.executable,
            move || confirm_state.confirm_plan(),
        ));

    let body = view().flex_col().flex_1().min_h(px(0.0)).w_full().child(
        scroll()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .h(move || px(((window().height.0 - 32.0).clamp(240.0, 540.0) - 150.0).max(120.0)))
            .child(body),
    );
    modal_frame(
        ModalFrame::new(t!("apps_ui.plan_confirm_title"), 800.0, on_close, body)
            .height(540.0)
            .subtitle(SharedString::from(title))
            .footer(footer),
    )
}

fn json_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn detail_info_box(label: String, value: String) -> View {
    view()
        .flex_1()
        .min_w(px(120.0))
        .flex_col()
        .gap(px(2.0))
        .p(px(9.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            text(SharedString::from(label))
                .text_size(px(10.5))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(SharedString::from(value))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
}

fn open_external(url: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url(url);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = url;
    }
}

/// 版本比较（与后端 docker::version_gt 一致），用于更新对话框过滤高于当前版本的选项。
fn version_gt(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut digit: Option<bool> = None;
        for ch in v.chars() {
            if matches!(ch, '.' | '-' | '_' | '+') {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                digit = None;
                continue;
            }
            let is_digit = ch.is_ascii_digit();
            if let Some(prev) = digit
                && prev != is_digit
                && !cur.is_empty()
            {
                out.push(std::mem::take(&mut cur));
            }
            digit = Some(is_digit);
            cur.push(ch);
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }
    let pa = parts(a);
    let pb = parts(b);
    for (x, y) in pa.iter().zip(pb.iter()) {
        let ord = match (x.parse::<u64>().ok(), y.parse::<u64>().ok()) {
            (Some(x), Some(y)) => x.cmp(&y),
            _ => x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()),
        };
        if ord != std::cmp::Ordering::Equal {
            return ord == std::cmp::Ordering::Greater;
        }
    }
    pa.len() > pb.len()
}

fn pagination_bar(
    page: Signal<usize>,
    page_size: Signal<usize>,
    total: usize,
    current: usize,
    pages: usize,
) -> View {
    let mut size_chips = view().flex_row().items_center().gap(px(4.0));
    for size in [10usize, 20, 50] {
        size_chips = size_chips.child(filter_chip(
            format!("{size}"),
            move || page_size.get() == size,
            move || {
                page_size.set(size);
                page.set(1);
            },
        ));
    }
    let prev_ok = current > 1;
    let next_ok = current < pages;
    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            text(SharedString::from(
                t!(
                    "apps_ui.pagination_total",
                    total = total,
                    page = current,
                    pages = pages
                )
                .to_string(),
            ))
            .text_size(px(11.5))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(t!("apps_ui.pagination_size"))
                        .text_size(px(11.5))
                        .text_color(move || theme().muted_foreground),
                )
                .child(size_chips)
                .child(button_secondary_state(
                    t!("apps_ui.pagination_prev"),
                    move || !prev_ok,
                    move || {
                        let cur = page.get_untracked();
                        if cur > 1 {
                            page.set(cur - 1);
                        }
                    },
                ))
                .child(button_secondary_state(
                    t!("apps_ui.pagination_next"),
                    move || !next_ok,
                    move || {
                        let cur = page.get_untracked();
                        if cur < pages {
                            page.set(cur + 1);
                        }
                    },
                )),
        )
}

fn mode_row(label: String, chips: View) -> View {
    view()
        .w_full()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            view().w(px(64.0)).flex_none().child(
                text(SharedString::from(label))
                    .text_size(px(11.5))
                    .text_color(move || theme().muted_foreground),
            ),
        )
        .child(chips)
}

/// 一个部署方式的版本与参数来源。安装与更新分开保存选择，切换标签不互相覆盖。
#[derive(Clone)]
struct VersionMode {
    variant_id: String,
    driver: String,
    current: String,
    versions: Vec<String>,
    schema: Vec<ParameterSpec>,
}

fn install_modes(app: &AppSummary) -> Vec<VersionMode> {
    if app.ownership == "external" {
        return Vec::new();
    }
    app.variants
        .iter()
        .filter(|v| match v.driver.as_str() {
            "apt" => action_has(app, "install"),
            "docker" => action_has(app, "deploy"),
            _ => false,
        })
        .map(|v| VersionMode {
            variant_id: v.id.clone(),
            driver: v.driver.clone(),
            current: String::new(),
            // 双模应用的 available_versions 是各方式的并集，不能拿来补空的 APT 列表。
            versions: if v.versions.is_empty() && app.variants.len() == 1 {
                app.available_versions.clone()
            } else {
                v.versions.clone()
            },
            schema: v.parameter_schema.clone(),
        })
        .collect()
}

fn update_modes(detail: &AppDetailView) -> Vec<VersionMode> {
    let app = &detail.app;
    if !is_installed_system(app) || app.ownership == "external" {
        return Vec::new();
    }
    let updatable = action_has(app, "update");
    app.variants
        .iter()
        .filter_map(|v| {
            let installed_action = match v.driver.as_str() {
                "apt" => "uninstall",
                "docker" => "remove",
                _ => return None,
            };
            let instance = detail.instances.iter().find(|i| {
                (!v.id.is_empty() && i.variant_id == v.id)
                    || (i.variant_id.is_empty() && i.driver == v.driver)
            });
            let current = if let Some(instance) = instance {
                if instance.ownership == "external" {
                    return None;
                }
                // Docker 实例的 version 为 image:tag，双模摘要中的 version 则属于 APT。
                let version = instance.version.as_str();
                if v.driver == "docker" {
                    version.rsplit(':').next().unwrap_or_default()
                } else {
                    version
                }
            } else if detail.instances.is_empty()
                && (app.variants.len() == 1 || action_has(app, installed_action))
            {
                app.version.as_str()
            } else {
                return None;
            };
            let current = if current.is_empty() {
                app.version.as_str()
            } else {
                current
            };
            let versions = app
                .update_versions
                .iter()
                .filter(|ver| updatable && v.versions.contains(ver) && version_gt(ver, current))
                .cloned()
                .collect();
            Some(VersionMode {
                variant_id: v.id.clone(),
                driver: v.driver.clone(),
                current: current.to_owned(),
                versions,
                schema: Vec::new(),
            })
        })
        .collect()
}

#[derive(Clone)]
struct ParameterForm {
    fields: Rc<BTreeMap<String, Signal<String>>>,
}

impl ParameterForm {
    fn new(modes: &[VersionMode]) -> Self {
        let mut fields = BTreeMap::new();
        for mode in modes {
            for spec in &mode.schema {
                if spec.key == "version" {
                    continue;
                }
                fields
                    .entry(spec.key.clone())
                    .or_insert_with(|| signal(spec.default.clone()));
            }
        }
        Self {
            fields: Rc::new(fields),
        }
    }

    fn reset_for(&self, schema: &[ParameterSpec]) {
        for spec in schema {
            if spec.key == "version" {
                continue;
            }
            if let Some(field) = self.fields.get(&spec.key) {
                field.set(spec.default.clone());
            }
        }
    }

    fn get(&self, key: &str) -> Option<Signal<String>> {
        self.fields.get(key).copied()
    }
}

fn param_label(spec: &ParameterSpec) -> String {
    match spec.key.as_str() {
        "version" => t!("apps_ui.param_version").to_string(),
        "port" => t!("apps_ui.param_port").to_string(),
        "domain" => t!("apps_ui.param_domain").to_string(),
        "admin_user" => t!("apps_ui.param_admin_user").to_string(),
        "admin_password" => t!("apps_ui.param_admin_password").to_string(),
        "data_dir" => t!("apps_ui.param_data_dir").to_string(),
        "timezone" => t!("apps_ui.param_timezone").to_string(),
        _ if !spec.label.is_empty() => spec.label.clone(),
        _ => spec.key.clone(),
    }
}

fn param_hint(spec: &ParameterSpec) -> String {
    match spec.key.as_str() {
        "port" => t!(
            "apps_ui.param_port_hint",
            min = spec.min.unwrap_or(1024),
            max = spec.max.unwrap_or(65535)
        )
        .to_string(),
        "domain" => t!("apps_ui.param_domain_hint").to_string(),
        "admin_user" => t!("apps_ui.param_admin_user_hint").to_string(),
        "admin_password" => t!("apps_ui.param_admin_password_hint").to_string(),
        "data_dir" => t!("apps_ui.param_data_dir_hint").to_string(),
        "timezone" => t!("apps_ui.param_timezone_hint").to_string(),
        _ if !spec.description.is_empty() => spec.description.clone(),
        _ => String::new(),
    }
}

fn param_select_field(
    label: String,
    value: Signal<String>,
    options: Vec<String>,
) -> impl IntoElement {
    let items: Vec<SelectItem> = options
        .into_iter()
        .map(|option| SelectItem::new(option.clone(), option))
        .collect();
    let titles = items.clone();
    let trigger = view()
        .w_full()
        .h(px(32.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_between()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .child(
            text(move || {
                let current = value.get();
                titles
                    .iter()
                    .find(|item| item.value.as_ref() == current.as_str())
                    .map(|item| item.title.clone())
                    .unwrap_or_else(|| SharedString::from(current))
            })
            .text_size(px(13.0))
            .text_color(move || theme().foreground),
        )
        .child(ui_icon(Icon::ChevronDown, 15.0).text_color(move || theme().muted_foreground));
    select()
        .w_full()
        .accessibility_label(label)
        .items(items)
        .trigger(trigger)
        .popup_class("rounded-md border border-border bg-card p-1")
        .item_class("rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted")
        .value(move || value.get())
        .on_change(move |selected: &Option<SharedString>| {
            if let Some(selected) = selected {
                value.set(selected.to_string());
            }
        })
}

struct VersionPicker {
    modes: Vec<VersionMode>,
    update: bool,
    // 模式与版本索引一次写入，渲染和生成计划共用同一份只读选项。
    selection: Signal<(usize, usize)>,
    form: ParameterForm,
}

impl VersionPicker {
    fn new(modes: Vec<VersionMode>, update: bool) -> Self {
        let mode = if update {
            modes
                .iter()
                .position(|m| !m.versions.is_empty())
                .unwrap_or(0)
        } else {
            0
        };
        let form = ParameterForm::new(&modes);
        if let Some(selected) = modes.get(mode) {
            form.reset_for(&selected.schema);
        }
        Self {
            modes,
            update,
            selection: signal((mode, 0)),
            form,
        }
    }

    fn selected(&self) -> Option<(&VersionMode, Option<&str>)> {
        let (index, version) = self.selection.get();
        let mode = self.modes.get(index)?;
        Some((mode, mode.versions.get(version).map(String::as_str)))
    }

    fn parameters(&self) -> Value {
        let Some((mode, version)) = self.selected() else {
            return Value::Null;
        };
        let mut map = serde_json::Map::new();
        if !self.update {
            for spec in &mode.schema {
                if spec.key == "version" {
                    continue;
                }
                let Some(field) = self.form.get(&spec.key) else {
                    continue;
                };
                let value = field.get_untracked();
                if !value.is_empty() || spec.required {
                    map.insert(spec.key.clone(), Value::String(value));
                }
            }
        }
        let versioned =
            mode.driver == "docker" || mode.schema.iter().any(|spec| spec.key == "version");
        if versioned && let Some(version) = version {
            map.insert("version".to_string(), Value::String(version.to_owned()));
        }
        if map.is_empty() {
            Value::Null
        } else {
            Value::Object(map)
        }
    }

    fn parameter_form(&self) -> View {
        if self.update {
            return view();
        }
        let Some((mode, _)) = self.selected() else {
            return view();
        };
        let specs: Vec<ParameterSpec> = mode
            .schema
            .iter()
            .filter(|spec| spec.key != "version")
            .cloned()
            .collect();
        if specs.is_empty() {
            return view();
        }
        let mut grid = view()
            .w_full()
            .flex_row()
            .flex_wrap()
            .items_start()
            .gap(px(8.0));
        for spec in specs {
            let Some(field) = self.form.get(&spec.key) else {
                continue;
            };
            let label = param_label(&spec);
            let hint = param_hint(&spec);
            let placeholder = t!("apps_ui.param_placeholder", label = label.clone()).to_string();
            let control: AnyElement = match spec.kind.as_str() {
                "password" => {
                    password_field(placeholder, field, move |value| field.set(value)).into_element()
                }
                "select" => {
                    param_select_field(label.clone(), field, spec.options.clone()).into_element()
                }
                _ => text_field(placeholder, field, move |value| field.set(value)).into_element(),
            };
            let display_label = if spec.required {
                format!("{label} *")
            } else {
                label
            };
            grid = grid.child(view().w(px(320.0)).max_w_full().child(field_group(
                display_label,
                control,
                (!hint.is_empty()).then_some(hint),
            )));
        }
        view()
            .w_full()
            .flex_col()
            .gap(px(6.0))
            .child(
                text(t!("apps_ui.install_params"))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().card_foreground),
            )
            .child(grid)
    }

    fn controls(&self) -> View {
        let update = self.update;
        let selection = self.selection;
        let (index, version) = selection.get();
        let mode = &self.modes[index];
        let mut controls = view().w_full().flex_col().gap(px(8.0));
        if self.modes.len() > 1 {
            let mut chips = view().flex_row().items_center().flex_wrap().gap(px(6.0));
            for (i, other) in self.modes.iter().enumerate() {
                let next = if update {
                    mode.versions
                        .get(version)
                        .and_then(|v| other.versions.iter().position(|candidate| candidate == v))
                        .unwrap_or(0)
                } else {
                    0
                };
                let form = self.form.clone();
                let target_schema = other.schema.clone();
                chips = chips.child(filter_chip(
                    deployment_label(&other.driver),
                    move || index == i,
                    move || {
                        if index != i {
                            selection.set((i, next));
                            form.reset_for(&target_schema);
                        }
                    },
                ));
            }
            controls = controls.child(mode_row(t!("apps_ui.install_mode"), chips));
        }
        if !mode.versions.is_empty() {
            let mut chips = view().flex_row().items_center().flex_wrap().gap(px(6.0));
            for (i, ver) in mode.versions.iter().enumerate() {
                chips = chips.child(filter_chip(
                    ver.clone(),
                    move || version == i,
                    move || selection.set((index, i)),
                ));
            }
            controls = if update {
                controls
                    .child(
                        text(t!("apps_ui.versions_select_update"))
                            .text_size(px(11.5))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(chips)
            } else {
                controls.child(mode_row(t!("apps_ui.install_version"), chips))
            };
        }
        controls
    }
}

fn version_action(state: &AppsState, app: &AppSummary, picker: &VersionPicker) -> View {
    let Some((mode, version)) = picker.selected() else {
        return view();
    };
    let (action, label) = if picker.update {
        let Some(version) = version else {
            return view();
        };
        (
            "update",
            t!("apps_ui.btn_update_now", version = format!("v{version}")),
        )
    } else if mode.driver == "docker" {
        ("deploy", t!("apps_ui.btn_deploy_now"))
    } else {
        ("install", t!("apps_ui.btn_install_now"))
    };
    view().w_full().flex_row().justify_end().child(plan_button(
        state,
        &app.id,
        action,
        SharedString::from(label),
        true,
        Some(mode.variant_id.clone()),
        picker.parameters(),
    ))
}

fn detail_overview_tab(state: &AppsState, detail: &AppDetailView, install: &VersionPicker) -> View {
    let app = &detail.app;
    let version_text = if app.version.is_empty() {
        "—".to_string()
    } else {
        format!("v{}", app.version)
    };
    let mut body = view().w_full().flex_col().gap(px(10.0));
    body = body.child(
        text(SharedString::from(app.description.clone()))
            .text_size(px(12.5))
            .line_height(px(19.0))
            .text_color(move || theme().muted_foreground),
    );
    if app.ownership == "external" {
        body = body.child(inline_alert(
            SharedString::from(t!("apps_ui.detail_warn_external")),
            || Tone::Warning,
        ));
    }
    body = body.child(
        view()
            .w_full()
            .flex_row()
            .items_stretch()
            .flex_wrap()
            .gap(px(8.0))
            .child(detail_info_box(
                t!("apps_ui.field_version").to_string(),
                version_text,
            ))
            .child(detail_info_box(
                t!("apps_ui.field_category").to_string(),
                category_label(&app.category),
            ))
            .child(detail_info_box(
                t!("apps_ui.field_owner").to_string(),
                ownership_label(&app.ownership),
            )),
    );

    if !install.modes.is_empty() {
        body = body.child(
            view()
                .w_full()
                .flex_col()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .child(
                    text(t!("apps_ui.install_section"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(install.controls())
                .child(install.parameter_form())
                .child(version_action(state, app, install)),
        );
    }
    if app.ownership != "external"
        && (is_installed_system(app) || action_has(app, "enable") || action_has(app, "disable"))
    {
        let tab = state.inner.detail_tab;
        body = body.child(
            view()
                .w_full()
                .flex_row()
                .justify_end()
                .child(management_actions(state, app, move || tab.set("versions"))),
        );
    }

    if !detail.instances.is_empty() {
        let mut col = view().w_full().flex_col().gap(px(4.0));
        for inst in &detail.instances {
            col = col.child(
                text(SharedString::from(format!(
                    "{} · {} · {} / {}",
                    inst.display_name,
                    inst.variant_id,
                    state_label(&inst.observed_state),
                    health_label(&inst.health.status)
                )))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
            );
        }
        body = body.child(
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .child(
                    text(t!("apps_ui.section_instances"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(col),
        );
    }
    if !detail.dependencies.is_empty() {
        body = body.child(
            view()
                .w_full()
                .flex_row()
                .items_start()
                .gap(px(6.0))
                .child(
                    text(t!("apps_ui.field_dependencies"))
                        .text_size(px(11.5))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(SharedString::from(detail.dependencies.join(", ")))
                        .text_size(px(11.5))
                        .text_color(move || theme().foreground),
                ),
        );
    }
    if !detail.dependents.is_empty() {
        body = body.child(
            view()
                .w_full()
                .flex_row()
                .items_start()
                .gap(px(6.0))
                .child(
                    text(t!("apps_ui.field_dependents"))
                        .text_size(px(11.5))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(SharedString::from(detail.dependents.join(", ")))
                        .text_size(px(11.5))
                        .text_color(move || theme().foreground),
                ),
        );
    }
    body
}

fn detail_config_tab(detail: &AppDetailView) -> View {
    let cfg = &detail.initial_config;
    let entries: Vec<(String, String)> = cfg
        .get("entries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    Some((
                        e.get("label")?.as_str()?.to_string(),
                        e.get("value")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let raw_json = cfg
        .get("config_json")
        .filter(|v| !v.is_null())
        .map(json_pretty);
    let mut body = view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(
            text(t!("apps_ui.detail_initial_config"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("apps_ui.detail_initial_config_hint"))
                .text_size(px(11.5))
                .text_color(move || theme().muted_foreground),
        );
    if entries.is_empty() && raw_json.is_none() {
        body = body.child(
            text(t!("apps_ui.detail_config_empty"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );
        return body;
    }
    if !entries.is_empty() {
        let mut grid = view()
            .w_full()
            .flex_row()
            .flex_wrap()
            .items_start()
            .gap(px(8.0));
        for (label, value) in entries {
            grid = grid.child(
                view()
                    .w(px(230.0))
                    .max_w_full()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().background)
                    .child(
                        text(SharedString::from(label))
                            .text_size(px(10.5))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        text(SharedString::from(value))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().foreground),
                    ),
            );
        }
        body = body.child(grid);
    }
    if let Some(pretty) = raw_json {
        body = body.child(
            view()
                .w_full()
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(t!("apps_ui.detail_config_raw"))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    view()
                        .w_full()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(move || theme().background)
                        .p(px(10.0))
                        .child(
                            text(SharedString::from(pretty))
                                .max_w_full()
                                .text_size(px(11.0))
                                .line_height(px(16.0))
                                .text_color(move || theme().foreground),
                        ),
                ),
        );
    }
    body
}

fn detail_versions_tab(state: &AppsState, app: &AppSummary, picker: &VersionPicker) -> View {
    let detail_tab = state.inner.detail_tab;
    let selected = picker.selected();
    let current = selected.map_or(app.version.as_str(), |(mode, _)| mode.current.as_str());
    let current_text = if current.is_empty() {
        "—".to_string()
    } else {
        format!("v{current}")
    };
    let latest_text = selected
        .and_then(|(mode, _)| mode.versions.first())
        .map(|v| format!("v{v}"))
        .unwrap_or_else(|| current_text.clone());
    let mut body = view().w_full().flex_col().gap(px(10.0));
    body = body.child(
        view()
            .w_full()
            .flex_row()
            .items_stretch()
            .flex_wrap()
            .gap(px(8.0))
            .child(detail_info_box(
                t!("apps_ui.versions_current").to_string(),
                current_text,
            ))
            .child(detail_info_box(
                t!("apps_ui.versions_latest").to_string(),
                latest_text,
            )),
    );
    if !app.changelog_url.is_empty() {
        let url = app.changelog_url.clone();
        let url_show = url.clone();
        body = body.child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w(px(0.0))
                        .flex_1()
                        .child(
                            text(t!("apps_ui.versions_changelog"))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(
                            text(SharedString::from(url_show))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground)
                                .truncate(),
                        ),
                )
                .child(button_secondary(
                    t!("apps_ui.versions_open_changelog").to_string(),
                    move || open_external(&url),
                )),
        );
    }
    if picker.update {
        if app.ownership == "external" {
            body = body.child(inline_alert(t!("apps_ui.detail_warn_external"), || {
                Tone::Warning
            }));
        } else {
            if selected.is_some() {
                body = body.child(picker.controls());
            }
            if matches!(selected, Some((_, Some(_)))) {
                body = body.child(version_action(state, app, picker));
            } else {
                body = body.child(
                    text(t!("apps_ui.versions_up_to_date"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                );
            }
        }
    } else if selected.is_some() {
        body = body
            .child(picker.controls())
            .child(
                text(t!("apps_ui.versions_install_hint"))
                    .text_size(px(11.5))
                    .text_color(move || theme().muted_foreground),
            )
            .child(
                view()
                    .w_full()
                    .flex_row()
                    .justify_end()
                    .child(button_secondary(
                        t!("apps_ui.versions_go_install"),
                        move || detail_tab.set("overview"),
                    )),
            );
    } else {
        body = body.child(
            text(t!("apps_ui.versions_none"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    body
}

fn detail_modal(state: AppsState, detail: Rc<AppDetailView>) -> impl IntoElement {
    let detail_sig = state.inner.detail;
    let detail_tab = state.inner.detail_tab;
    let on_close: Rc<dyn Fn()> = Rc::new(move || detail_sig.set(None));

    let app = &detail.app;
    let title = SharedString::from(app.name.clone());
    let (status_text, status_tone) = app_status(app);
    let version_text = if app.version.is_empty() {
        "—".to_string()
    } else {
        format!("v{}", app.version)
    };
    let subtitle = format!("{} · {}", app.id, version_text);

    let header = view()
        .w_full()
        .flex_none()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(app_icon(&app.id, &app.name, &app.category, 28.0))
        .child(
            text(SharedString::from(category_label(&app.category)))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(status_badge(SharedString::from(status_text), move || {
            status_tone
        }))
        .child(pill(SharedString::from(deployment_label(primary_driver(
            app,
        )))));

    let mut tabs: Vec<(&'static str, String)> = vec![
        ("overview", t!("apps_ui.tab_overview").to_string()),
        ("config", t!("apps_ui.tab_config").to_string()),
        ("versions", t!("apps_ui.tab_versions").to_string()),
    ];
    if detail.plugin_ui.is_some() {
        tabs.push(("plugin", t!("apps_ui.tab_plugin").to_string()));
    }
    let mut sidebar = view()
        .w(px(132.0))
        .flex_none()
        .flex_col()
        .gap(px(2.0))
        .p(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background);
    for (key, label) in tabs {
        sidebar = sidebar.child(
            button()
                .w_full()
                .h(px(30.0))
                .px(px(10.0))
                .flex_row()
                .items_center()
                .rounded(px(6.0))
                .bg(move || {
                    if detail_tab.get() == key {
                        theme().primary.opacity(0.14)
                    } else {
                        theme().background
                    }
                })
                .hover(|s| s.opacity(0.9))
                .on_press(move || detail_tab.set(key))
                .child(
                    text(SharedString::from(label))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if detail_tab.get() == key {
                                theme().primary
                            } else {
                                theme().muted_foreground
                            }
                        }),
                ),
        );
    }

    let install = VersionPicker::new(install_modes(app), false);
    let update = VersionPicker::new(update_modes(&detail), true);
    let content = dynamic(move || {
        let app = &detail.app;
        let tab = detail_tab.get();
        match tab {
            "config" => detail_config_tab(&detail),
            "versions" => {
                let picker = if is_installed_system(app) {
                    &update
                } else {
                    &install
                };
                detail_versions_tab(&state, app, picker)
            }
            "plugin" => detail.plugin_ui.as_ref().map_or_else(view, |ui| {
                plugin_ui_panel(app.id.strip_prefix("plugin.").unwrap_or_default(), ui)
            }),
            _ => detail_overview_tab(&state, &detail, &install),
        }
    });

    let body = view()
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(header)
        .child(
            view()
                .w_full()
                .flex_1()
                .min_h(px(0.0))
                .flex_row()
                .items_stretch()
                .gap(px(12.0))
                .child(sidebar)
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .flex_col()
                        .child(
                            scroll()
                                .flex_1()
                                .min_h(px(0.0))
                                .w_full()
                                .h(move || {
                                    px(((window().height.0 - 32.0).clamp(240.0, 540.0) - 132.0)
                                        .max(120.0))
                                })
                                .child(view().w_full().min_w(px(0.0)).flex_col().child(content)),
                        ),
                ),
        );

    modal_frame(
        ModalFrame::new(title, 800.0, on_close, body)
            .height(540.0)
            .subtitle(SharedString::from(subtitle)),
    )
}

fn ownership_label(owner: &str) -> String {
    match owner {
        "builtin" => t!("apps_ui.owner_builtin"),
        "managed" => t!("apps_ui.owner_managed"),
        "external" => t!("apps_ui.owner_external"),
        "adopted" => t!("apps_ui.owner_adopted"),
        other => other.to_owned(),
    }
}

fn state_label(state: &str) -> String {
    match state {
        "enabled" => t!("apps_ui.state_enabled"),
        "disabled" => t!("apps_ui.state_disabled"),
        "running" => t!("apps_ui.state_enabled"),
        "stopped" => t!("apps_ui.state_disabled"),
        "installed" => t!("apps_ui.state_enabled"),
        other => other.to_owned(),
    }
}

#[allow(dead_code)]
fn join_or_unknown(values: &[String]) -> String {
    if values.is_empty() {
        t!("common.unknown")
    } else {
        values.join(", ")
    }
}

fn plugin_ui_panel(plugin_id: &str, ui: &Value) -> View {
    let owner = Owner::current();
    let msg: Signal<Option<String>> = signal(None);
    let busy: Signal<bool> = signal(false);
    let mut panel = view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background);
    if let Some(title) = ui.get("title").and_then(Value::as_str) {
        panel = panel.child(
            text(SharedString::from(format!(
                "{} · {}",
                t!("apps_ui.plugin_ui"),
                title
            )))
            .text_size(px(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || theme().card_foreground),
        );
    }
    if let Some(sections) = ui.get("sections").and_then(Value::as_array) {
        for sec in sections {
            let kind = sec.get("kind").and_then(Value::as_str).unwrap_or("");
            let stitle = sec
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            match kind {
                "text" => {
                    let body = sec
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let mut block = view().flex_col().gap(px(3.0));
                    if !stitle.is_empty() {
                        block = block.child(
                            text(SharedString::from(stitle))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        );
                    }
                    block = block.child(
                        text(SharedString::from(body))
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(move || theme().muted_foreground),
                    );
                    panel = panel.child(block);
                }
                "kv" => {
                    let mut block = view().w_full().flex_col();
                    if let Some(items) = sec.get("items").and_then(Value::as_array) {
                        for item in items {
                            let label = item
                                .get("label")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let value = item
                                .get("value")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            block = block
                                .child(kv_row(label, move || SharedString::from(value.clone())));
                        }
                    }
                    panel = panel.child(block);
                }
                _ => {}
            }
        }
    }
    if let Some(buttons) = ui.get("buttons").and_then(Value::as_array)
        && !buttons.is_empty()
    {
        let mut row = view().flex_row().flex_wrap().gap(px(8.0));
        for button in buttons {
            let label = button
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let action = button
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if label.is_empty() || action.is_empty() {
                continue;
            }
            let pid = plugin_id.to_owned();
            row = row.child(button_secondary_state(
                SharedString::from(label),
                move || busy.get(),
                move || {
                    if busy.get_untracked() {
                        return;
                    }
                    busy.set(true);
                    msg.set(None);
                    let path = format!("/api/v1/apps/plugins/{}/invoke", encode_segment(&pid));
                    let body = json!({ "action": action, "params": {} });
                    let token = crate::session_token();
                    let csrf = crate::session_csrf();
                    crate::spawn_root(owner, async move {
                        let res = crate::api_send(
                            "POST",
                            &path,
                            Some(&body),
                            token.as_deref(),
                            csrf.as_deref(),
                        )
                        .await;
                        busy.set(false);
                        match res {
                            Ok((status, text)) => match crate::decode_api::<Value>(status, &text) {
                                Ok(data) => {
                                    let message = data
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .map(str::to_string)
                                        .unwrap_or_else(|| {
                                            t!("apps_ui.plugin_action_done").to_string()
                                        });
                                    msg.set(Some(message));
                                }
                                Err(_) => msg.set(Some(error_message(status, &text))),
                            },
                            Err(e) => msg.set(Some(e)),
                        }
                    });
                },
            ));
        }
        panel = panel.child(row);
    }
    panel = panel.child(when(
        move || msg.with(Option::is_some),
        move || inline_alert(move || msg.get().unwrap_or_default(), || Tone::Info),
    ));
    panel
}

#[cfg(test)]
mod tests {
    use super::*;

    use nsh_core::{
        ApproxTextEngine, Core, MountItem, NodeId, ViewKind, element::Root, platform::Os,
    };

    fn dual_app() -> AppSummary {
        serde_json::from_value(json!({
            "id": "sys.dual",
            "name": "Dual",
            "variants": [
                {"id":"pkg","driver":"apt","versions":["2.0","1.9"]},
                {"id":"image","driver":"docker","versions":["1.9","1.8","1.7"]}
            ],
            "available_actions":["install","deploy"],
            "available_versions":["2.0","1.9","1.8","1.7"]
        }))
        .unwrap()
    }

    #[test]
    fn install_never_borrows_another_variants_versions() {
        let mut app = dual_app();
        let modes = install_modes(&app);
        assert_eq!(modes[0].versions, ["2.0", "1.9"]);
        assert_eq!(modes[1].versions, ["1.9", "1.8", "1.7"]);
        assert_eq!(
            plan_payload(
                &app.id,
                "deploy",
                Some(modes[1].variant_id.clone()),
                json!({"version": modes[1].versions[1].clone()})
            ),
            json!({"app_id":"sys.dual","action":"deploy","variant_id":"image","parameters":{"version":"1.8"}})
        );
        app.variants[0].versions.clear();
        assert!(install_modes(&app)[0].versions.is_empty());
        app.ownership = "external".into();
        app.enabled = true;
        assert!(is_installed_system(&app));
        assert!(install_modes(&app).is_empty());
    }

    fn parameter_app() -> AppSummary {
        serde_json::from_value(json!({
            "id": "docker.wordpress",
            "name": "WordPress",
            "variants": [{
                "id": "docker",
                "driver": "docker",
                "versions": ["6.9-php8.3-apache", "6.8-php8.3-apache"],
                "parameter_schema": [
                    {"key":"version","default":"6.9-php8.3-apache","label":"镜像版本","description":"","required":true,"kind":"select","options":["6.9-php8.3-apache","6.8-php8.3-apache"]},
                    {"key":"port","default":"8090","label":"访问端口","description":"","required":true,"kind":"port","min":1024,"max":65535},
                    {"key":"domain","default":"","label":"访问域名","description":"","required":false,"kind":"text"},
                    {"key":"admin_user","default":"wordpress","label":"管理员账号","description":"","required":true,"kind":"text"},
                    {"key":"admin_password","default":"","label":"管理员密码","description":"","required":false,"kind":"password"},
                    {"key":"data_dir","default":"./data","label":"数据目录","description":"","required":true,"kind":"text"},
                    {"key":"timezone","default":"UTC","label":"时区","description":"","required":false,"kind":"select","options":["UTC","Asia/Shanghai"]}
                ]
            }],
            "available_actions": ["deploy"],
            "available_versions": ["6.9-php8.3-apache", "6.8-php8.3-apache"]
        }))
        .unwrap()
    }

    #[test]
    fn parameter_form_builds_submission_payload() {
        crate::with_page_owner(|| {
            let app = parameter_app();
            let modes = install_modes(&app);
            assert_eq!(modes.len(), 1);
            assert_eq!(modes[0].schema.len(), 7);
            let picker = VersionPicker::new(modes, false);
            picker.form.get("port").unwrap().set("8099".into());
            picker
                .form
                .get("domain")
                .unwrap()
                .set("blog.example.com".into());
            picker
                .form
                .get("admin_password")
                .unwrap()
                .set("Str0ng-pass!".into());
            picker
                .form
                .get("timezone")
                .unwrap()
                .set("Asia/Shanghai".into());
            let parameters = picker.parameters();
            assert_eq!(parameters["version"], "6.9-php8.3-apache");
            assert_eq!(parameters["port"], "8099");
            assert_eq!(parameters["domain"], "blog.example.com");
            assert_eq!(parameters["admin_user"], "wordpress");
            assert_eq!(parameters["admin_password"], "Str0ng-pass!");
            assert_eq!(parameters["data_dir"], "./data");
            assert_eq!(parameters["timezone"], "Asia/Shanghai");
            let payload = plan_payload(&app.id, "deploy", Some("docker".to_string()), parameters);
            assert_eq!(payload["app_id"], "docker.wordpress");
            assert_eq!(payload["action"], "deploy");
            assert_eq!(payload["parameters"]["port"], "8099");
            picker.selection.set((0, 1));
            assert_eq!(picker.parameters()["version"], "6.8-php8.3-apache");
            assert_eq!(picker.parameters()["port"], "8099");
        });
    }

    #[component]
    fn ParameterSurface() -> impl IntoElement {
        let state = AppsState::new(ModulesState::new());
        let detail = state.inner.detail;
        detail.set(Some(Rc::new(AppDetailView {
            app: parameter_app(),
            ..Default::default()
        })));
        let s = state.clone();
        view().flex_1().child(dynamic(move || {
            detail.get().map(|d| detail_modal(s.clone(), d))
        }))
    }

    #[test]
    fn parameter_form_renders_fields_and_updates_values() {
        let size = Size::new(Points(1280.), Points(800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<ParameterSurface>(|| ()));
        let init = core.commit().unwrap().items;
        let has_text = |items: &[MountItem], key: &str| {
            items
                .iter()
                .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)))
        };
        for key in [
            "apps_ui.install_params",
            "apps_ui.param_port",
            "apps_ui.param_domain",
            "apps_ui.param_admin_password",
            "apps_ui.param_timezone",
            "apps_ui.btn_deploy_now",
        ] {
            assert!(has_text(&init, key), "missing {key}");
        }
        let inputs: Vec<NodeId> = init
            .iter()
            .filter_map(|item| match item {
                MountItem::Create { id, .. } if core.listens(*id, EventKind::ChangeText) => {
                    Some(*id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(inputs.len(), 5);
        let secure_id = init
            .iter()
            .find_map(|item| match item {
                MountItem::Input { id, config } if config.secure => Some(*id),
                _ => None,
            })
            .expect("password input");
        let filled: Vec<NodeId> = init
            .iter()
            .filter_map(|item| match item {
                MountItem::InputValue { id, text, .. } if !text.is_empty() => Some(*id),
                _ => None,
            })
            .collect();
        let port_input = *inputs
            .iter()
            .find(|id| {
                filled.contains(*id)
                    && init.iter().any(|item| {
                        matches!(
                            item,
                            MountItem::InputValue { id: input_id, text, .. }
                                if input_id == *id && text == "8090"
                        )
                    })
            })
            .unwrap();
        let domain_input = *inputs
            .iter()
            .find(|id| !filled.contains(*id) && **id != secure_id)
            .unwrap();
        assert!(has_text(&init, "UTC"));
        core.component_event(
            port_input,
            EventKind::ChangeText,
            &EventPayload::Text {
                text: "8099".into(),
                count: 1,
            },
        );
        core.component_event(
            domain_input,
            EventKind::ChangeText,
            &EventPayload::Text {
                text: "blog.example.com".into(),
                count: 1,
            },
        );
        let changed = core.commit().unwrap().items;
        assert!(changed.iter().any(|item| matches!(
            item,
            MountItem::InputValue { id, text, .. } if *id == port_input && text == "8099"
        )));
        assert!(changed.iter().any(|item| matches!(
            item,
            MountItem::InputValue { id, text, .. } if *id == domain_input && text == "blog.example.com"
        )));
    }

    #[test]
    fn updates_intersect_the_installed_variants_and_compare_each_current_version() {
        let mut detail = AppDetailView {
            app: dual_app(),
            instances: serde_json::from_value(json!([
                {"variant_id":"pkg","driver":"apt","version":"2.0"},
                {"variant_id":"image","driver":"docker","version":"repo/app:1.8"}
            ]))
            .unwrap(),
            ..Default::default()
        };
        detail.app.available_actions = vec!["uninstall".into(), "remove".into(), "update".into()];
        detail.app.version = "2.0".into();
        detail.app.update_versions = vec![
            "3.0".into(),
            "2.0".into(),
            "1.9".into(),
            "1.8".into(),
            "1.7".into(),
        ];
        let modes = update_modes(&detail);
        assert!(modes[0].versions.is_empty());
        assert_eq!(modes[1].versions, ["1.9"]);
        detail.instances.remove(0);
        detail.app.variants[1].versions.clear();
        let modes = update_modes(&detail);
        assert_eq!(modes.len(), 1);
        assert!(modes[0].versions.is_empty());
    }

    #[test]
    fn filtered_pages_clamp_after_refresh_including_empty_results() {
        for (size, pages) in [(10, 6), (20, 3), (50, 2)] {
            assert_eq!(page_bounds(51, size, 0), (1, pages));
            assert_eq!(page_bounds(51, size, 9), (pages, pages));
            assert_eq!(
                page_bounds(50, size, pages),
                (50_usize.div_ceil(size), 50_usize.div_ceil(size))
            );
            assert_eq!(page_bounds(0, size, pages), (1, 1));
        }
        let mut dual = dual_app();
        dual.category = "web".into();
        dual.instance_count = 1;
        let items = [
            AppSummary {
                name: "Alpha".into(),
                ..Default::default()
            },
            dual,
        ];
        assert_eq!(
            filtered_items(&items, "sys.", "web", "name")[0].name,
            "Dual"
        );
        assert!(filtered_items(&items, "alpha", "web", "name").is_empty());
        assert_eq!(filtered_items(&items, "", "", "state")[0].name, "Dual");
        assert_eq!(filtered_items(&items, "", "", "name")[0].name, "Alpha");
    }

    #[component]
    fn ListSurface() -> impl IntoElement {
        let state = AppsState::new(ModulesState::new());
        let items = state.inner.items;
        state.inner.loaded.set(true);
        items.set(
            (0..51)
                .map(|i| AppSummary {
                    name: format!("sample-{i:02}"),
                    category: if i % 2 == 0 { "web" } else { "system" }.into(),
                    ..Default::default()
                })
                .collect(),
        );
        view()
            .flex_1()
            .flex_col()
            .child(apps_page(state))
            .child(text("shrink").on_press(move || items.update(|list| list.truncate(12))))
    }

    #[test]
    fn changing_size_filters_and_sort_resets_the_visible_page() {
        let size = Size::new(Points(1280.), Points(4800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<ListSurface>(|| ()));
        let mut mounted = core.commit().unwrap().items;
        let input = mounted
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. } if core.listens(*id, EventKind::ChangeText) => {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        for (button, first) in [
            ("apps_ui.pagination_next", "sample-10"),
            ("apps_ui.pagination_prev", "sample-00"),
            ("apps_ui.pagination_next", "sample-10"),
            ("20", "sample-00"),
            ("apps_ui.pagination_next", "sample-20"),
            ("50", "sample-00"),
            ("apps_ui.pagination_next", "sample-50"),
            ("10", "sample-00"),
            ("apps_ui.pagination_next", "sample-10"),
            ("apps_ui.sort_cycle", "sample-00"),
            ("apps_ui.pagination_next", "sample-10"),
            ("apps_ui.cat_web", "sample-00"),
            ("apps_ui.pagination_next", "sample-20"),
            ("shrink", "sample-00"),
        ] {
            let changed = press(&mut core, &mounted, button);
            node_for(&changed, first);
            mounted.extend(changed);
        }
        let changed = press(&mut core, &mounted, "apps_ui.cat_all");
        mounted.extend(changed);
        let changed = press(&mut core, &mounted, "apps_ui.pagination_next");
        node_for(&changed, "sample-10");
        core.component_event(
            input,
            EventKind::ChangeText,
            &EventPayload::Text {
                text: "SAMPLE-0".into(),
                count: 1,
            },
        );
        node_for(&core.commit().unwrap().items, "sample-00");
    }

    #[component]
    fn DialogSurface() -> impl IntoElement {
        let state = AppsState::new(ModulesState::new());
        let detail = state.inner.detail;
        let plan = state.inner.plan;
        let busy = state.inner.busy;
        detail.set(Some(Rc::new(AppDetailView {
            app: dual_app(),
            initial_config: json!({"config_json": vec!["config"; 80]}),
            plugin_ui: Some(json!({"sections":[{"kind":"text","text":"plugin\n".repeat(80)}]})),
            ..Default::default()
        })));
        let s = state.clone();
        view()
            .flex_1()
            .child(dynamic(move || {
                detail.get().map(|d| detail_modal(s.clone(), d))
            }))
            .child(dynamic(move || {
                plan.get().map(|p| plan_modal(state.clone(), p))
            }))
            .child(text("installed").on_press(move || {
                let mut app = dual_app();
                app.version = "2.0".into();
                app.enabled = true;
                app.available_actions = vec!["update".into(), "uninstall".into(), "remove".into()];
                app.update_versions = vec!["2.0".into(), "1.9".into(), "1.8".into()];
                detail.set(Some(Rc::new(AppDetailView {
                    app,
                    instances: serde_json::from_value(json!([
                        {"variant_id":"pkg","driver":"apt","version":"2.0"},
                        {"variant_id":"image","driver":"docker","version":"repo/app:1.7"}
                    ]))
                    .unwrap(),
                    ..Default::default()
                })));
            }))
            .child(text("open plan").on_press(move || {
                plan.set(Some(PlanView {
                    action: "deploy".into(),
                    executable: true,
                    steps: vec!["step".into(); 80],
                    ..Default::default()
                }))
            }))
            .child(text("short plan").on_press(move || {
                plan.set(Some(PlanView {
                    action: "deploy".into(),
                    executable: true,
                    steps: vec!["step".into()],
                    ..Default::default()
                }))
            }))
            .child(text("toggle busy").on_press(move || busy.update(|v| *v = !*v)))
    }

    // 独立挂载的 Root 不经过 NSH 打包，翻译文本为「区域.翻译键」。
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

    #[test]
    fn update_switches_to_the_installed_version_and_resets_invalid_choices() {
        let size = Size::new(Points(720.), Points(490.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<DialogSurface>(|| ()));
        let init = core.commit().unwrap().items;
        assert!(init.iter().any(|item| matches!(item,
            MountItem::Frame {frame,..} if frame.size == Size::new(Points(688.), Points(458.))
        )));
        press(&mut core, &init, "common.close");
        let installed = press(&mut core, &init, "installed");
        node_for(&installed, "apps_ui.action_uninstall");
        node_for(&installed, "apps_ui.action_remove");
        let mut versions = press(&mut core, &installed, "apps_ui.action_update");
        node_for(&versions, "v1.7");
        node_for(&versions, "apps_ui.btn_update_now");
        let changed = press(&mut core, &versions, "1.8");
        versions.extend(changed);
        let apt = press(&mut core, &versions, "apps_ui.deploy_system");
        node_for(&apt, "v2.0");
        node_for(&apt, "apps_ui.versions_up_to_date");
        versions.extend(apt);
        let docker = press(&mut core, &versions, "apps_ui.deploy_docker");
        node_for(&docker, "1.9");
        node_for(&docker, "apps_ui.btn_update_now");
        let backdrop = installed
            .iter()
            .find_map(|item| match item {
                MountItem::Frame { id, frame }
                    if frame.size == size && core.listens(*id, EventKind::Press) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        core.component_event(backdrop, EventKind::Press, &EventPayload::None);
        core.commit();
        assert!(core.measure(backdrop).is_none());
    }

    #[test]
    fn dialog_tabs_keep_the_card_and_scroll_only_the_content() {
        let size = Size::new(Points(1280.), Points(800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<DialogSurface>(|| ()));
        let init = core.commit().unwrap().items;
        let card_size = Size::new(Points(800.), Points(540.));
        let card = init
            .iter()
            .find_map(|item| match item {
                MountItem::Frame { id, frame } if frame.size == card_size => Some(*id),
                _ => None,
            })
            .expect("fixed detail card");
        assert_eq!(
            init.iter()
                .filter(|item| {
                    matches!(item, MountItem::Text {text, ..} if text.text.ends_with("common.close"))
                })
                .count(),
            1
        );
        let sidebar = node_for(&init, "apps_ui.tab_overview");
        let origin = core.measure(sidebar).unwrap().page;
        let docker = press(&mut core, &init, "apps_ui.deploy_docker");
        node_for(&docker, "apps_ui.btn_deploy_now");
        node_for(&docker, "1.7");
        for tab in ["apps_ui.tab_config", "apps_ui.tab_plugin"] {
            let changed = press(&mut core, &init, tab);
            assert_eq!(core.measure(card).unwrap().frame.size, card_size);
            assert_eq!(core.measure(sidebar).unwrap().page, origin);
            assert!(changed.iter().any(|item| matches!(item,
                MountItem::ScrollContent {id, size} if size.height.0 > core.measure(*id).unwrap().frame.size.height.0
            )));
        }
        let versions = press(&mut core, &init, "apps_ui.tab_versions");
        node_for(&versions, "apps_ui.versions_go_install");
        let overview = press(&mut core, &versions, "apps_ui.versions_go_install");
        node_for(&overview, "apps_ui.btn_deploy_now");
        press(&mut core, &init, "common.close");
        assert!(core.measure(card).is_none());

        let plan = press(&mut core, &init, "open plan");
        let modal = plan
            .iter()
            .find_map(|item| match item {
                MountItem::Create {
                    id,
                    kind: ViewKind::Modal,
                } => Some(*id),
                _ => None,
            })
            .unwrap();
        assert!(
            plan.iter().any(
                |item| matches!(item, MountItem::Frame {frame, ..} if frame.size == card_size)
            )
        );
        let cancel = node_for(&plan, "apps_ui.cancel");
        let footer_y = core.measure(cancel).unwrap().page.y;
        assert!(plan.iter().any(|item| matches!(item,
            MountItem::ScrollContent {id, size} if size.height.0 > core.measure(*id).unwrap().frame.size.height.0
        )));
        let backdrop = plan
            .iter()
            .find_map(|item| match item {
                MountItem::Frame { id, frame }
                    if frame.size == size && core.listens(*id, EventKind::Press) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("plan backdrop");
        let applying = press(&mut core, &init, "toggle busy");
        node_for(&applying, "apps_ui.applying");
        press(&mut core, &plan, "common.close");
        core.component_event(backdrop, EventKind::Press, &EventPayload::None);
        core.component_event(modal, EventKind::RequestClose, &EventPayload::None);
        core.commit();
        // 确认文案变为「执行中」时宽度会改变，但操作区仍贴底。
        assert_eq!(core.measure(cancel).unwrap().page.y, footer_y);
        press(&mut core, &init, "toggle busy");
        press(&mut core, &plan, "apps_ui.cancel");
        assert!(core.measure(cancel).is_none());
        let short = press(&mut core, &init, "short plan");
        let cancel = node_for(&short, "apps_ui.cancel");
        assert_eq!(core.measure(cancel).unwrap().page.y, footer_y);
        let modal = short
            .iter()
            .find_map(|item| match item {
                MountItem::Create {
                    id,
                    kind: ViewKind::Modal,
                } => Some(*id),
                _ => None,
            })
            .unwrap();
        core.component_event(modal, EventKind::RequestClose, &EventPayload::None);
        core.commit();
        assert!(core.measure(cancel).is_none());
    }

    #[test]
    fn deployment_labels_are_stable() {
        crate::with_page_owner(|| {
            assert_eq!(
                deployment_label("builtin"),
                nsh_core::t!("apps_ui.deploy_builtin").to_string()
            );
            assert_eq!(
                deployment_label("apt"),
                nsh_core::t!("apps_ui.deploy_system").to_string()
            );
            assert_eq!(
                deployment_label("docker"),
                nsh_core::t!("apps_ui.deploy_docker").to_string()
            );
            assert_eq!(
                deployment_label("plugin"),
                nsh_core::t!("apps_ui.deploy_plugin").to_string()
            );
        });
    }

    #[test]
    fn app_detail_parses_initial_config() {
        let detail: AppDetailView = serde_json::from_str(
            r#"{"app":{"id":"sys.nginx","name":"Nginx","description":"d","category":"web","version":"","risk":"high",
                "variants":[{"id":"apt","driver":"apt"}],"availability":"supported","desired_state":"absent",
                "observed_state":"missing","ownership":"managed","health":{"status":"disabled"},"enabled":false,
                "instance_count":0,"available_actions":["install"]},
                "instances":[],"dependents":[],"dependencies":["cap.apt"],
                "initial_config":{"driver":"apt","entries":[{"label":"软件包","value":"nginx"}],"config_json":{"package":"nginx"}}}"#,
        )
        .unwrap();
        assert_eq!(detail.initial_config["driver"], "apt");
        assert_eq!(detail.initial_config["entries"][0]["value"], "nginx");
        assert_eq!(detail.initial_config["config_json"]["package"], "nginx");
        assert!(detail.plugin_ui.is_none());
    }

    #[test]
    fn app_summary_deserializes_backend_flattened_payload() {
        let raw = r#"{
            "id":"panel.monitor","module_id":"monitor","name":"系统监控","description":"x",
            "category":"monitor","version":"0.1.2","core":false,"risk":"low",
            "tags":["builtin"],"page_slugs":["monitor"],"route_prefixes":["/system/metrics"],
            "variants":[{"id":"builtin","driver":"builtin","requirements":[],"permissions":["metrics.read"]}],
            "availability":"supported","desired_state":"absent","observed_state":"disabled",
            "ownership":"builtin","health":{"status":"disabled","message":"模块已停用","checked_at":1},
            "enabled":false,"instance_count":0,"primary_instance_id":"builtin:monitor",
            "available_actions":["enable"]
        }"#;
        let app: AppSummary = serde_json::from_str(raw).unwrap();
        assert_eq!(app.id, "panel.monitor");
        assert!(!app.enabled);
        assert_eq!(app.variants[0].driver, "builtin");
        assert_eq!(app.health.status, "disabled");
        assert_eq!(app.available_actions, vec!["enable"]);
    }

    #[test]
    fn plan_payload_deserializes_and_versions_compare() {
        let plan: PlanView = serde_json::from_str(
            r#"{"plan_id":"plan_1","app_id":"panel.docker","variant_id":"builtin","driver":"builtin",
                "action":"enable","executable":true,"risk":"critical","expires_at":1,"expires_in":300,
                "steps":["a","b"],"warnings":["w"],"conflicts":[],"digest":"abc"}"#,
        )
        .unwrap();
        assert!(plan.executable);
        assert_eq!(plan.steps.len(), 2);
        assert!(version_gt("1.27-alpine", "1.26-alpine"));
        assert!(!version_gt("1.26-alpine", "1.27-alpine"));
        assert!(version_gt("8.4", "8.0"));
        assert!(!version_gt("8.4", "8.4"));
        assert!(!version_gt("1", "1.23.16"));
    }
}
