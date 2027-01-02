//! 统一应用中心：按需启用、安装、更新与操作计划确认。

mod market;

use std::{collections::BTreeMap, rc::Rc};

use market::category_label;

use nsh_base::{SelectItem, button, combobox, pagination, select, theme};
use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::app_icons;
use crate::hub_ui::{copyable_value, danger_confirmation, permitted as allowed, working_label};
use crate::icons::{Icon, ui_icon};
use crate::modules_ui::ModulesState;
use crate::ui::{
    ModalFrame, ModalTabsFrame, Tone, button_primary_state, button_secondary,
    button_secondary_state, field_group, filter_chip, inline_alert, kv_row, modal_frame,
    modal_tabs_frame, password_field, status_badge, text_field, tone_fg,
};
use crate::ui_layout::{ModuleTab, empty_state, loading_state};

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
#[serde(default)]
pub struct AppResources {
    pub min_memory_mb: u32,
    pub min_disk_mb: u32,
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
    pub resources: AppResources,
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
    driver: Signal<&'static str>,
    status: Signal<String>,
    compact: Signal<bool>,
    page: Signal<usize>,
    page_size: Signal<usize>,
    detail_tab: Signal<&'static str>,
    modal_seq: Signal<u64>,
    plan: Signal<Option<PlanView>>,
    detail: Signal<Option<Rc<AppDetailView>>>,
    plan_error: Signal<Option<String>>,
}

impl AppsInner {
    fn clear_filters(&self) {
        self.search.set(String::new());
        self.sort.set("default");
        self.category.set("");
        self.driver.set("");
        self.status.set("all".into());
        self.page.set(1);
    }
}

#[derive(Clone)]
pub struct AppsState {
    inner: Rc<AppsInner>,
}

impl AppsState {
    pub fn new(modules: ModulesState) -> Self {
        let state = Self {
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
                driver: signal(""),
                status: signal("all".into()),
                compact: signal(false),
                page: signal(1usize),
                page_size: signal(10usize),
                detail_tab: signal("overview"),
                modal_seq: signal(0),
                plan: signal(None),
                detail: signal(None),
                plan_error: signal(None),
            }),
        };
        crate::command_ui::bridge_plain(state.inner.notice, Tone::Success);
        state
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
        i.clear_filters();
        i.compact.set(false);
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
        });
        // 能力探测与目录独立，慢请求不应阻塞首屏或覆盖后续刷新。
        let token = crate::session_token();
        let csrf = crate::session_csrf();
        crate::spawn_root(i.owner, async move {
            let res = crate::api_send(
                "GET",
                "/api/v1/apps/capabilities",
                None,
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            if load_seq.get_untracked() == seq {
                caps.set(res.ok().and_then(|(status, body)| {
                    crate::decode_api::<CapabilitySummary>(status, &body).ok()
                }));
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
        let detail = i.detail;
        i.plan_error.set(None);
        i.error.set(None);
        i.notice.set(None);
        let plan = i.plan;
        let busy = i.busy;
        let error = if detail.with_untracked(Option::is_some) {
            i.plan_error
        } else {
            i.error
        };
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
                    Ok(p) => {
                        detail.set(None);
                        plan.set(Some(p));
                    }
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
        let modal_seq = i.modal_seq;
        let seq = modal_seq.get_untracked() + 1;
        modal_seq.set(seq);
        i.plan_error.set(None);
        i.error.set(None);
        let busy = i.busy;
        busy.set(true);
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
            busy.set(false);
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

fn deployment_label(driver: &str) -> String {
    match driver {
        "builtin" => t!("apps_ui.deploy_builtin"),
        "apt" => t!("apps_ui.deploy_system"),
        "docker" => t!("apps_ui.deploy_docker"),
        "plugin" => t!("apps_ui.deploy_plugin"),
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

fn health_tone(status: &str) -> Tone {
    match status {
        "healthy" => Tone::Success,
        "degraded" => Tone::Warning,
        "unhealthy" | "unavailable" | "disabled" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn state_tone(state: &str) -> Tone {
    match state {
        "running" | "enabled" | "installed" => Tone::Success,
        "stopped" => Tone::Warning,
        "disabled" => Tone::Danger,
        _ => Tone::Muted,
    }
}

// ---------------------------------------------------------------------------
// 主页面
// ---------------------------------------------------------------------------

pub fn apps_page(state: AppsState) -> impl IntoElement {
    let inner = &state.inner;
    if !inner.loaded.get_untracked() && !inner.loading.get_untracked() {
        state.load();
    }
    let plan = inner.plan;
    let detail = inner.detail;
    let plan_state = state.clone();
    view()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(crate::ui_layout::page_shell(market::body(state.clone())))
        .child(dynamic(move || {
            plan.get().map(|p| plan_modal(plan_state.clone(), p))
        }))
        .child(dynamic(move || {
            detail.get().map(|d| detail_modal(state.clone(), d))
        }))
}

fn page_bounds(total: usize, size: usize, requested: usize) -> (usize, usize) {
    let pages = total.div_ceil(size).max(1);
    (requested.clamp(1, pages), pages)
}

/// 同一份过滤快照与受控页码：视图只读有效页，夹取在受控状态流里完成。
#[derive(Clone, Copy)]
struct PageState {
    filter: Memo<Vec<Rc<AppSummary>>>,
    page: Signal<usize>,
    page_size: Signal<usize>,
    total: Memo<usize>,
    current: Memo<usize>,
    pages: Memo<usize>,
}

impl PageState {
    fn new(
        filter: Memo<Vec<Rc<AppSummary>>>,
        page: Signal<usize>,
        page_size: Signal<usize>,
    ) -> Self {
        let total = computed(move || filter.get().len());
        let pages = computed(move || page_bounds(total.get(), page_size.get().max(1), 1).1);
        let current =
            computed(move || page_bounds(total.get(), page_size.get().max(1), page.get()).0);
        let clamp = page;
        effect(move || {
            let total = filter.get().len();
            let size = page_size.get().max(1);
            let (valid, _) = page_bounds(total, size, clamp.get_untracked());
            if valid != clamp.get_untracked() {
                clamp.set(valid);
            }
        });
        Self {
            filter,
            page,
            page_size,
            total,
            current,
            pages,
        }
    }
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
        "auth" => Icon::Shield,
        "audit" | "logs" => Icon::Logs,
        "ops" | "processes" => Icon::Processes,
        "files" => Icon::Files,
        "terminal" => Icon::Terminal,
        "services" => Icon::Services,
        "cron" => Icon::Cron,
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
        "example" | "development" => Icon::FileCode,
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
        let dark_tile = app_id == "docker.mailpit";
        return view()
            .w(px(size))
            .h(px(size))
            .flex_none()
            .flex_row()
            .items_center()
            .justify_center()
            .rounded(px(size * 0.24))
            .bg(move || {
                if dark_tile {
                    nsh_core::element::AdaptiveColor::rgb(0x2d4a5f, 0x2d4a5f)
                } else {
                    theme().foreground.opacity(0.09)
                }
            })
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

fn delivery_names(app: &AppSummary) -> String {
    app.variants
        .iter()
        .map(|v| match v.driver.as_str() {
            "docker" => "Docker".to_owned(),
            "apt" => "APT".to_owned(),
            driver => deployment_label(driver),
        })
        .collect::<Vec<_>>()
        .join(" / ")
}

fn primary_driver(app: &AppSummary) -> &str {
    // 后端将仅有容器实例的双模应用也置为 enabled，主实例 ID 才能区分来源。
    if app
        .primary_instance_id
        .as_deref()
        .is_some_and(|id| id.starts_with("docker:"))
    {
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
    } else if is_system_app(app) && app.observed_state == "stopped" {
        (t!("apps_ui.state_stopped"), Tone::Warning)
    } else if app_active(app)
        && matches!(
            app.health.status.as_str(),
            "unhealthy" | "degraded" | "unavailable"
        )
    {
        (
            health_label(&app.health.status),
            health_tone(&app.health.status),
        )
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
        (t!("apps_ui.state_disabled"), Tone::Danger)
    }
}

fn plan_button(
    state: &AppsState,
    id: &str,
    action: &'static str,
    label: SharedString,
    primary: bool,
    picker: Option<VersionPicker>,
) -> nsh_base::ButtonElement {
    let s = state.clone();
    let target = id.to_string();
    let busy = state.inner.busy;
    let press = move || {
        if busy.get_untracked() {
            return;
        }
        // 点击时取当前值。渲染按钮时读取会让计划忽略之后输入的端口和密码。
        let variant = picker
            .as_ref()
            .and_then(|p| p.selected())
            .map(|(m, _)| m.variant_id.clone());
        let parameters = picker
            .as_ref()
            .map_or(Value::Null, VersionPicker::parameters);
        s.request_plan(target.clone(), action, variant, parameters);
    };
    if matches!(
        action,
        "uninstall" | "remove" | "disable" | "stop" | "restart"
    ) {
        crate::ui::button_danger_outline(label, move || busy.get(), press)
    } else if primary {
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
    app.ownership != "external"
        && action_has(app, "update")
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

fn management_actions(state: &AppsState, app: &AppSummary, on_update: impl Fn() + 'static) -> View {
    let mut row = view()
        .max_w_full()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0));
    if can_update(app) {
        let busy = state.inner.busy;
        row = row.child(button_primary_state(
            t!("apps_ui.action_update"),
            move || busy.get(),
            on_update,
        ));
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
        ));
    }
    row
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
    let impact = match action_kind {
        "uninstall" | "remove" => Some(t!("platform5_app_remove_scope")),
        "stop" | "restart" | "disable" => Some(t!("platform5_app_interrupt_scope")),
        _ => None,
    };
    let disruptive = impact.is_some();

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
                .child(status_badge(plan_driver_label, || Tone::Info))
                .child(if plan.executable {
                    status_badge(t!("apps_ui.plan_ready"), || Tone::Success)
                } else {
                    status_badge(t!("apps_ui.plan_blocked"), || Tone::Danger)
                }),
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

    if let Some(impact) = impact {
        body = body.child(inline_alert(impact, || Tone::Danger));
    }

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
    body = body
        .child(field_group(
            t!("apps_ui.plan_plan_id"),
            copyable_value(plan.plan_id, &t!("apps_ui.plan_plan_id")),
            None,
        ))
        .child(
            text(t!("apps_ui.plan_expires_secs", secs = plan.expires_in))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    let confirm_label = match action_kind {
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
    };
    let mut footer = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(button_secondary_state(
            t!("apps_ui.cancel"),
            move || busy.get(),
            move || cancel_click(),
        ));
    if disruptive && plan.executable {
        footer = footer.child(danger_confirmation(
            confirm_label,
            move || busy.get(),
            move || confirm_state.confirm_plan(),
        ));
    } else {
        footer = footer.child(button_primary_state(
            move || {
                if busy.get() {
                    t!("apps_ui.applying")
                } else {
                    confirm_label.clone()
                }
            },
            move || busy.get() || !plan.executable,
            move || confirm_state.confirm_plan(),
        ));
    }

    let body = view().flex_col().flex_1().min_h(px(0.0)).w_full().child(
        scroll()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .h(move || px(((window().height.0 - 32.0).clamp(240.0, 540.0) - 150.0).max(120.0)))
            .child(body),
    );
    let (badge_label, badge_tone) = if disruptive {
        (t!("chrome2_command_danger"), Tone::Danger)
    } else {
        (t!("dlginfra_badge_warning"), Tone::Warning)
    };
    modal_frame(
        ModalFrame::new(t!("apps_ui.plan_confirm_title"), 800.0, on_close, body)
            .badge(badge_label, badge_tone)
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
            text(SharedString::from(value.clone()))
                .max_w_full()
                .truncate()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground)
                .tooltip(text(SharedString::from(value))),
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

fn pagination_bar(state: PageState) -> View {
    let page = state.page;
    let page_size = state.page_size;
    let total = state.total;
    let current = state.current;
    let pages = state.pages;
    let compact = signal(false);
    let entries = [10usize, 20, 50]
        .into_iter()
        .map(|size| SelectItem::new(size.to_string(), size.to_string()))
        .collect::<Vec<_>>();
    let trigger = view()
        .h(px(28.0))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().card)
        .child(
            text(move || page_size.get().to_string())
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
        .child(ui_icon(Icon::ChevronDown, 13.0).text_color(move || theme().muted_foreground));
    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .on_layout(move |bounds: &Bounds<Points>| compact.set(bounds.size.width.0 < 460.0))
        .child(
            text(move || {
                t!(
                    "apps_ui.pagination_total",
                    total = total.get(),
                    page = current.get(),
                    pages = pages.get()
                )
            })
            .text_size(px(11.5))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .max_w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(t!("apps_ui.pagination_size"))
                        .text_size(px(11.5))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    view().w(px(72.0)).child(
                        select()
                            .w_full()
                            .items(entries)
                            .accessibility_label(t!("apps_ui.pagination_size"))
                            .trigger(trigger)
                            .popup_class("rounded-md border border-border bg-card p-1")
                            .item_class(
                                "rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted",
                            )
                            .value(move || page_size.get().to_string())
                            .on_change(move |option: &Option<SharedString>| {
                                if let Some(next) = option
                                    && let Ok(size) = next.parse::<usize>()
                                {
                                    page_size.set(size);
                                    page.set(1);
                                }
                            }),
                    ),
                )
                .child(
                    pagination()
                        .compact(compact)
                        .visible_pages(5)
                        .page(move || current.get() as u32)
                        .total_pages(move || pages.get() as u32)
                        .accessibility_label(t!("apps_ui.pagination_label"))
                        .previous_accessibility_label(t!("apps_ui.pagination_prev"))
                        .next_accessibility_label(t!("apps_ui.pagination_next"))
                        .item_class(
                            "flex items-center justify-center h-6 min-w-6 rounded-md px-1.5 text-xs text-foreground hover:bg-accent focus:bg-accent selected:bg-muted disabled:opacity-40",
                        )
                        .on_change(move |p: &u32| page.set(*p as usize))
                        .flex_wrap()
                        .max_w_full()
                        .child(
                            text(move || format!("{} / {}", current.get(), pages.get()))
                                .text_size(px(11.5))
                                .text_color(move || theme().muted_foreground),
                        )
                        .flex_none(),
                ),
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
        "port" if !spec.label.is_empty() => spec.label.clone(),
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
        "port" | "smtp_port" => t!(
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
    let trigger = ui_icon(Icon::ChevronDown, 15.0).text_color(move || theme().muted_foreground);
    combobox()
        .w_full()
        .accessibility_label(label)
        .items(items)
        .input_class(
            "h-8 min-w-0 flex-1 rounded-md border border-input bg-background px-2.5 text-sm text-foreground placeholder:text-muted-foreground focus:border-primary",
        )
        .trigger_button(trigger)
        .popup_class("rounded-md border border-border bg-card p-1")
        .item_class("rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted")
        .value(move || Some(vec![SharedString::from(value.get())]))
        .on_change(move |selected: &Vec<SharedString>| {
            if let Some(selected) = selected.first() {
                value.set(selected.to_string());
            }
        })
}

#[derive(Clone)]
struct VersionPicker {
    modes: Rc<[VersionMode]>,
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
            modes: modes.into(),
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
        let Some(mode) = self.modes.get(index) else {
            return view();
        };
        let mut controls = view().w_full().flex_col().gap(px(8.0));
        if self.modes.len() > 1 {
            let mut chips = view()
                .max_w_full()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0));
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
            let mut chips = view()
                .max_w_full()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0));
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
            t!("apps_ui.btn_update_now", version = format_version(version)),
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
        Some(picker.clone()),
    ))
}

fn format_version(version: &str) -> String {
    match version.as_bytes().first() {
        None => "—".into(),
        Some(b'0'..=b'9') => format!("v{version}"),
        _ => version.to_owned(),
    }
}

fn install_requirements(state: &AppsState, app: &AppSummary, picker: &VersionPicker) -> View {
    let Some((mode, _)) = picker.selected() else {
        return view();
    };
    let Some(variant) = app.variants.iter().find(|v| v.id == mode.variant_id) else {
        return view();
    };
    let resources = &variant.resources;
    let mut row = view().w_full().flex_col().gap(px(6.0));
    if resources.min_memory_mb > 0 || resources.min_disk_mb > 0 {
        row = row.child(
            text(t!(
                "apps_ui.resources",
                memory = resources.min_memory_mb,
                disk = resources.min_disk_mb
            ))
            .text_size(px(11.5))
            .text_color(move || theme().muted_foreground),
        );
    }
    let missing = state.inner.caps.with(|caps| {
        let mut missing = Vec::new();
        if let Some(caps) = caps {
            for req in &variant.requirements {
                if req["kind"] == "capability"
                    && let Some(id) = req["id"].as_str()
                    && caps
                        .capabilities
                        .iter()
                        .any(|cap| cap.id == id && !cap.available)
                {
                    missing.push(cap_label(id));
                }
            }
        }
        missing
    });
    if !missing.is_empty() {
        row = row.child(inline_alert(
            t!("apps_ui.missing_caps", names = missing.join("、")),
            || Tone::Warning,
        ));
    }
    row
}

fn detail_overview_tab(state: &AppsState, detail: &AppDetailView, install: &VersionPicker) -> View {
    let app = &detail.app;
    let version_text = format_version(&app.version);
    let manage = allowed("apps.manage");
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

    if !manage {
        body = body.child(inline_alert(t!("apps_ui.read_only"), || Tone::Info));
    }
    if manage && !install.modes.is_empty() {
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
                .child(install_requirements(state, app, install))
                .child(install.parameter_form())
                .child(version_action(state, app, install)),
        );
    }
    if manage
        && app.ownership != "external"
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
            let state_text = state_label(&inst.observed_state);
            let state_tone_value = state_tone(&inst.observed_state);
            let health_text = health_label(&inst.health.status);
            let health_tone_value = health_tone(&inst.health.status);
            col = col.child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        text(SharedString::from(format!(
                            "{} · {}",
                            inst.display_name, inst.variant_id
                        )))
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground),
                    )
                    .child(status_badge(state_text, move || state_tone_value))
                    .child(status_badge(health_text, move || health_tone_value)),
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
    if !detail.dependencies.is_empty() && !is_system_app(app) {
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
        body = body.child(empty_state(
            t!("apps_ui.detail_config_empty"),
            Some(t!("platform3_apps_config_empty_desc")),
            None,
        ));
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
    let current_text = format_version(current);
    let latest_text = selected
        .and_then(|(mode, _)| mode.versions.first())
        .map(|v| format_version(v))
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
    if !allowed("apps.manage") {
        return body.child(inline_alert(t!("apps_ui.read_only"), || Tone::Info));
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
    let busy = state.inner.busy;
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !busy.get_untracked() {
            detail_sig.set(None);
        }
    });

    let app = &detail.app;
    let title = SharedString::from(app.name.clone());
    let (status_text, status_tone) = app_status(app);
    let category_text = category_label(&app.category);
    let delivery_text = delivery_names(app);
    let version = (!app.version.is_empty()).then(|| format_version(&app.version));
    let app_id = app.id.clone();

    let nav_header = {
        let app_id = app.id.clone();
        let app_name = app.name.clone();
        let category = app.category.clone();
        let category_text = category_text.clone();
        let status_text = status_text.clone();
        let delivery_text = delivery_text.clone();
        move || {
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(6.0))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(app_icon(&app_id, &app_name, &category, 28.0))
                        .child(status_badge(
                            SharedString::from(status_text.clone()),
                            move || status_tone,
                        )),
                )
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(status_badge(
                            SharedString::from(category_text.clone()),
                            || Tone::Info,
                        ))
                        .child(status_badge(
                            SharedString::from(delivery_text.clone()),
                            || Tone::Info,
                        )),
                )
        }
    };

    let detail_for_tabs = Rc::clone(&detail);
    let tabs = move || {
        let mut entries = vec![
            ModuleTab::new("overview", t!("apps_ui.tab_overview")),
            ModuleTab::new("config", t!("apps_ui.tab_config")),
            ModuleTab::new("versions", t!("apps_ui.tab_versions")),
        ];
        if detail_for_tabs.plugin_ui.is_some() {
            entries.push(ModuleTab::new("plugin", t!("apps_ui.tab_plugin")));
        }
        entries
    };

    let mut modes = install_modes(app);
    let driver = state.inner.driver.get_untracked();
    if let Some(index) = modes.iter().position(|m| m.driver == driver) {
        modes.swap(0, index);
    }
    let install = VersionPicker::new(modes, false);
    let update = VersionPicker::new(update_modes(&detail), true);
    let plan_error = state.inner.plan_error;
    let panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .child(dynamic(move || {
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
        }));

    let panel_header = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(copyable_value(app_id, &t!("platform5_id")))
        .child(when(
            move || busy.get(),
            || loading_state(t!("infra4_processing")),
        ))
        .child(when(
            move || plan_error.with(Option::is_some),
            move || {
                inline_alert(
                    move || plan_error.get().unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ));

    let frame = ModalTabsFrame::new(
        title,
        820.0,
        560.0,
        on_close,
        tabs,
        move || Some(detail_tab.get()),
        move |next| detail_tab.set(next),
        panel,
    )
    .nav_header(nav_header)
    .panel_header(panel_header);
    modal_tabs_frame(match version {
        Some(version) => frame.subtitle(version),
        None => frame,
    })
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
        "running" => t!("apps_ui.state_running"),
        "stopped" => t!("apps_ui.state_stopped"),
        "installed" => t!("apps_ui.state_installed"),
        "missing" => t!("apps_ui.state_not_installed"),
        "unknown" => t!("common.unknown"),
        other => other.to_owned(),
    }
}

fn plugin_ui_panel(plugin_id: &str, ui: &Value) -> View {
    let owner = Owner::current();
    let msg: Signal<Option<(String, Tone)>> = signal(None);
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
    if allowed("apps.plugin.manage")
        && let Some(buttons) = ui.get("buttons").and_then(Value::as_array)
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
                working_label(label, move || busy.get()),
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
                                    msg.set(Some((message, Tone::Success)));
                                }
                                Err(_) => {
                                    msg.set(Some((error_message(status, &text), Tone::Danger)))
                                }
                            },
                            Err(e) => msg.set(Some((e, Tone::Danger))),
                        }
                    });
                },
            ));
        }
        panel = panel.child(row);
    }
    panel = panel.child(dynamic(move || {
        msg.get()
            .map(|(message, tone)| inline_alert(message, move || tone))
    }));
    panel
}

#[cfg(test)]
mod tests {
    use super::*;
    use market::filtered_items;

    use nsh_core::{
        AccessibilityCurrent, AccessibilityRole, ApproxTextEngine, Core, MountItem, NodeId,
        ViewKind, ViewProps,
        element::{JsEvent, Root},
        platform::Os,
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
    fn version_picker_controls_tolerate_empty_and_stale_selections() {
        crate::with_page_owner(|| {
            let empty = VersionPicker::new(Vec::new(), false);
            assert!(empty.selected().is_none());
            assert!(empty.parameters().is_null());
            let _ = empty.controls();

            let app = parameter_app();
            let picker = VersionPicker::new(install_modes(&app), false);
            picker.selection.set((5, 9));
            assert!(picker.selected().is_none());
            assert!(picker.parameters().is_null());
            let _ = picker.controls();
        });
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
        // 5 个文本字段与时区可搜索组合框的输入。
        assert_eq!(inputs.len(), 6);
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
        assert!(init.iter().any(|item| matches!(
            item,
            MountItem::InputValue { text, .. } if text == "UTC"
        )));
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
        let timezone = *inputs
            .iter()
            .find(|id| {
                init.iter().any(|item| {
                    matches!(
                        item,
                        MountItem::ViewProps { id: view_id, props }
                            if view_id == *id
                                && props.accessibility.role == AccessibilityRole::Combobox
                                && label_matches(
                                    props.accessibility.label.as_deref(),
                                    "apps_ui.param_timezone"
                                )
                    )
                })
            })
            .expect("timezone combobox");
        core.component_event(
            timezone,
            EventKind::ChangeText,
            &EventPayload::Text {
                text: "Shanghai".into(),
                count: 1,
            },
        );
        let searched = core.commit().unwrap().items;
        assert!(searched.iter().any(|item| matches!(
            item,
            MountItem::ViewProps { props, .. }
                if props.accessibility.role == AccessibilityRole::Option
                    && props
                        .accessibility
                        .label
                        .as_deref()
                        .is_some_and(|label| label.contains("Asia/Shanghai"))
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
            filtered_items(&items, "sys.", "web", "", "all", "name")[0].name,
            "Dual"
        );
        assert!(filtered_items(&items, "alpha", "web", "", "all", "name").is_empty());
        assert_eq!(
            filtered_items(&items, "", "", "", "all", "state")[0].name,
            "Dual"
        );
        assert_eq!(
            filtered_items(&items, "", "", "", "all", "name")[0].name,
            "Alpha"
        );
    }

    #[test]
    fn catalog_search_intersects_terms_sources_states_and_categories() {
        crate::with_page_owner(|| {
            let mut dual = dual_app();
            dual.tags = vec!["反代".into()];
            dual.category = "web".into();
            dual.enabled = true;
            dual.primary_instance_id = Some("docker:dual:default".into());
            dual.instance_count = 1;
            dual.observed_state = "stopped".into();
            assert_eq!(primary_driver(&dual), "docker");
            let items = [dual, parameter_app()];
            for source in ["apt", "docker"] {
                let matches = filtered_items(
                    &items,
                    "  反代  DUAL ",
                    "web",
                    source,
                    "attention",
                    "default",
                );
                assert_eq!(
                    matches
                        .iter()
                        .map(|item| item.id.as_str())
                        .collect::<Vec<_>>(),
                    ["sys.dual"]
                );
            }
            assert!(filtered_items(&items, "反代", "", "builtin", "all", "default").is_empty());
            assert!(filtered_items(&items, "", "", "apt", "inactive", "default").is_empty());
            assert_eq!(
                filtered_items(&items, "", "", "docker", "inactive", "default")[0].name,
                "WordPress"
            );
            assert_eq!(format_version("v1.35.1"), "v1.35.1");
        });
    }

    thread_local! {
        static SET_SIZE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    #[component]
    fn ListSurface() -> impl IntoElement {
        let state = AppsState::new(ModulesState::new());
        let size_state = state.clone();
        let items = state.inner.items;
        state.inner.loaded.set(true);
        items.set(
            (0..51)
                .map(|i| AppSummary {
                    name: format!("sample-{i:02}"),
                    category: if i % 2 == 0 { "web" } else { "system" }.into(),
                    variants: vec![
                        AppVariant {
                            id: "apt".into(),
                            driver: "apt".into(),
                            ..Default::default()
                        },
                        AppVariant {
                            id: "docker".into(),
                            driver: "docker".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                })
                .collect(),
        );
        view()
            .flex_1()
            .flex_col()
            .child(apps_page(state))
            .child(button_secondary("set-size".to_string(), move || {
                if let Some(size) = SET_SIZE.with(|cell| cell.get()) {
                    size_state.inner.page_size.set(size);
                    size_state.inner.page.set(1);
                }
            }))
            .child(text("shrink").on_press(move || items.update(|list| list.truncate(12))))
    }

    #[test]
    fn changing_size_filters_and_sort_resets_the_visible_page() {
        let size = Size::new(Points(1280.), Points(6000.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_content_culling(false);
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
        for (action, first) in [
            ("next", "sample-10"),
            ("prev", "sample-00"),
            ("next", "sample-10"),
            ("size:20", "sample-00"),
            ("next", "sample-20"),
            ("set_size:50", "sample-00"),
            ("next", "sample-50"),
            ("set_size:10", "sample-00"),
            ("next", "sample-10"),
            ("apps_ui.sort_cycle", "sample-00"),
            ("next", "sample-10"),
            ("apps_ui.cat_web", "sample-00"),
            ("next", "sample-20"),
            ("apps_ui.source_docker", "sample-00"),
            ("next", "sample-20"),
            ("shrink", "sample-00"),
        ] {
            let changed = if let Some(size) = action.strip_prefix("set_size:") {
                SET_SIZE.with(|cell| cell.set(Some(size.parse().unwrap())));
                press(&mut core, &mounted, "set-size")
            } else if let Some(size) = action.strip_prefix("size:") {
                press_size(&mut core, &mounted, size)
            } else if matches!(action, "next" | "prev") {
                let label = if action == "next" {
                    "apps_ui.pagination_next"
                } else {
                    "apps_ui.pagination_prev"
                };
                press_view(&mut core, &mounted, AccessibilityRole::Button, label)
            } else if action.starts_with("apps_ui.cat_") {
                press_chip(&mut core, &mounted, action)
            } else if action == "apps_ui.source_docker" {
                select_source(&mut core, &mounted, action)
            } else {
                press(&mut core, &mounted, action)
            };
            node_for(&changed, first);
            mounted.extend(changed);
        }
        let changed = press(&mut core, &mounted, "apps_ui.cat_all");
        mounted.extend(changed);
        let changed = press_view(
            &mut core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_next",
        );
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

    #[test]
    fn native_pagination_keyboard_pages_and_single_page() {
        let size = Size::new(Points(1280.), Points(4800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<ListSurface>(|| ()));
        let mut mounted = core.commit().unwrap().items;
        assert!(mounted.iter().any(|item| matches!(item,
            MountItem::ViewProps { props, .. }
                if props.accessibility.role == AccessibilityRole::Navigation
                    && label_matches(props.accessibility.label.as_deref(), "apps_ui.pagination_label")
        )));
        assert!(mounted.iter().any(|item| matches!(item,
            MountItem::ViewProps { props, .. }
                if matches!(
                    props.accessibility.role,
                    AccessibilityRole::Combobox | AccessibilityRole::Radiogroup
                )
                    && label_matches(props.accessibility.label.as_deref(), "apps_ui.source_filter_label")
        )));
        assert!(view_disabled(
            &core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_prev"
        ));
        assert!(!view_disabled(
            &core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_next"
        ));

        // 键盘焦点 + Enter/Space 激活：直接跳到第 4 页，读屏标识落在当前页。
        let fourth = button_for_text(&core, &mounted, "4");
        core.component_event(fourth, EventKind::Focus, &EventPayload::None);
        core.component_event(fourth, EventKind::Press, &EventPayload::None);
        let changed = core.commit().unwrap().items;
        node_for(&changed, "sample-30");
        mounted.extend(changed);
        assert_eq!(
            props_of(&mounted, button_for_text(&core, &mounted, "4"))
                .accessibility
                .state
                .current,
            Some(AccessibilityCurrent::Page)
        );

        let next = press_view(
            &mut core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_next",
        );
        node_for(&next, "sample-40");
        mounted.extend(next);
        let last = press(&mut core, &mounted, "6");
        node_for(&last, "sample-50");
        mounted.extend(last);
        assert!(view_disabled(
            &core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_next"
        ));
        let back = press_view(
            &mut core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_prev",
        );
        node_for(&back, "sample-40");
        mounted.extend(back);

        // 只有一页：夹到第 1 页且前后按钮均不可用，无短暂空白。
        let size = press_size(&mut core, &mounted, "50");
        node_for(&size, "sample-00");
        mounted.extend(size);
        let shrunk = press(&mut core, &mounted, "shrink");
        node_for(&shrunk, "sample-00");
        mounted.extend(shrunk);
        assert!(view_disabled(
            &core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_prev"
        ));
        assert!(view_disabled(
            &core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_next"
        ));
        node_for(&mounted, "1 / 1");
        // 只检查每个视图最新的可访问状态，忽略此前分页累计的历史属性。
        let mut current_props = std::collections::HashMap::new();
        for item in &mounted {
            if let MountItem::ViewProps { id, props } = item {
                current_props.insert(*id, props.as_ref().clone());
            }
        }
        assert!(!current_props.values().any(|props| {
            props.accessibility.role == AccessibilityRole::Button
                && props.accessibility.state.current == Some(AccessibilityCurrent::Page)
        }));
    }

    #[test]
    fn narrow_market_keeps_native_controls_and_the_same_slice() {
        let size = Size::new(Points(390.), Points(4800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<ListSurface>(|| ()));
        let mut mounted = core.commit().unwrap().items;
        node_for(&mounted, "sample-00");
        settle(&mut core, &mut mounted);
        let source_filter = mounted
            .iter()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props, .. }
                    if core.measure(*id).is_some()
                        && matches!(
                            props.accessibility.role,
                            AccessibilityRole::Combobox | AccessibilityRole::Radiogroup
                        )
                        && label_matches(
                            props.accessibility.label.as_deref(),
                            "apps_ui.source_filter_label",
                        ) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("missing narrow control: apps_ui.source_filter_label");
        let measured = core.measure(source_filter).unwrap();
        assert!(
            measured.page.x.0 + measured.frame.size.width.0 <= size.width.0,
            "apps_ui.source_filter_label"
        );
        for (role, label) in [
            (AccessibilityRole::Navigation, "apps_ui.pagination_label"),
            (AccessibilityRole::Button, "apps_ui.pagination_prev"),
            (AccessibilityRole::Button, "apps_ui.pagination_next"),
            (AccessibilityRole::Combobox, "apps_ui.pagination_size"),
        ] {
            let id = mounted
                .iter()
                .find_map(|item| match item {
                    MountItem::ViewProps { id, props, .. }
                        if core.measure(*id).is_some()
                            && props.accessibility.role == role
                            && label_matches(props.accessibility.label.as_deref(), label) =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing narrow control: {label}"));
            let measured = core.measure(id).unwrap();
            assert!(
                measured.page.x.0 + measured.frame.size.width.0 <= size.width.0,
                "{label}"
            );
        }
        // 同一筛选结果：切换紧凑列表只改排版。
        let list = press_view(
            &mut core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.list_view",
        );
        node_for(&list, "sample-00");
        mounted.extend(list);
        let next = press_view(
            &mut core,
            &mounted,
            AccessibilityRole::Button,
            "apps_ui.pagination_next",
        );
        node_for(&next, "sample-10");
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

    /// Deliver layout callbacks between commits so container-responsive
    /// controls (Pagination compact mode, Select popups) settle like a browser.
    fn settle(core: &mut Core<ApproxTextEngine>, mounted: &mut Vec<MountItem>) {
        let mut events = Vec::new();
        for _ in 0..8 {
            core.take_events(&mut events);
            if events.is_empty() {
                break;
            }
            for event in events.drain(..) {
                match event {
                    JsEvent::Event(id, kind, payload) => {
                        core.component_event(id, kind, &payload);
                    }
                    JsEvent::LayoutListener {
                        host,
                        id,
                        listener,
                        frame,
                    } => core.component_layout(host, id, &listener, frame),
                    _ => {}
                }
            }
            mounted.extend(core.commit().map(|b| b.items).unwrap_or_default());
        }
    }

    /// 独立挂载的 Root 不经过 NSH 打包，`t!` 的文案是 `<locale>.<key>`。
    fn label_matches(label: Option<&str>, key: &str) -> bool {
        label.is_some_and(|value| {
            value == key
                || value
                    .split_once('.')
                    .is_some_and(|(_, suffix)| suffix == key)
        })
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

    fn press_view(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        role: AccessibilityRole,
        label: &str,
    ) -> Vec<MountItem> {
        let target = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props, .. }
                    if core.measure(*id).is_some()
                        && props.accessibility.role == role
                        && label_matches(props.accessibility.label.as_deref(), label)
                        && core.listens(*id, EventKind::Press) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {role:?} press target: {label}"));
        core.component_event(target, EventKind::Press, &EventPayload::None);
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    fn press_size(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        size: &str,
    ) -> Vec<MountItem> {
        let mut mounted = items.to_vec();
        let has_options = |items: &[MountItem]| {
            items.iter().any(|item| {
                matches!(item, MountItem::ViewProps { props, .. }
                    if props.accessibility.role == AccessibilityRole::Option)
            })
        };
        let opened = press_view(
            core,
            &mounted,
            AccessibilityRole::Combobox,
            "apps_ui.pagination_size",
        );
        let open = has_options(&opened);
        mounted.extend(opened);
        if !open {
            // A previous selection can leave the popup open; the next press toggles it.
            let reopened = press_view(
                core,
                &mounted,
                AccessibilityRole::Combobox,
                "apps_ui.pagination_size",
            );
            mounted.extend(reopened);
        }
        let chosen = press_view(core, &mounted, AccessibilityRole::Option, size);
        core.run_component_tasks();
        chosen
    }

    /// 来源筛选按当前形态操作：可搜索 combobox 展开选项后按可访问名称选择，
    /// 短选项 radio group 则直接点击对应项。
    fn select_source(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<MountItem> {
        let combobox = items.iter().rev().find_map(|item| match item {
            MountItem::ViewProps { id, props, .. }
                if core.measure(*id).is_some()
                    && props.accessibility.role == AccessibilityRole::Combobox
                    && label_matches(
                        props.accessibility.label.as_deref(),
                        "apps_ui.source_filter_label",
                    )
                    && core.listens(*id, EventKind::Press) =>
            {
                Some(*id)
            }
            _ => None,
        });
        if combobox.is_none() {
            return press(core, items, label);
        }
        let opened = press_view(
            core,
            items,
            AccessibilityRole::Combobox,
            "apps_ui.source_filter_label",
        );
        let chosen = press_option(core, &opened, label);
        let mut out = opened;
        out.extend(chosen);
        out
    }

    fn press_option(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<MountItem> {
        let matches = |text: &str| {
            text == label
                || text.split_once('.').is_some_and(|(_, key)| key == label)
                || text.contains(label)
        };
        let target = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props, .. }
                    if core.measure(*id).is_some()
                        && props.accessibility.role == AccessibilityRole::Option
                        && props.accessibility.label.as_deref().is_some_and(matches)
                        && core.listens(*id, EventKind::Press) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing Option target: {label}"));
        core.component_event(target, EventKind::Press, &EventPayload::None);
        core.run_component_tasks();
        core.commit().map(|b| b.items).unwrap_or_default()
    }

    fn props_of(items: &[MountItem], id: NodeId) -> ViewProps {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::ViewProps {
                    id: found, props, ..
                } if *found == id => Some(props.as_ref().clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing view props: {id:?}"))
    }

    fn view_disabled(
        core: &Core<ApproxTextEngine>,
        items: &[MountItem],
        role: AccessibilityRole,
        label: &str,
    ) -> bool {
        let id = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props, .. }
                    if core.measure(*id).is_some()
                        && props.accessibility.role == role
                        && label_matches(props.accessibility.label.as_deref(), label) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {role:?} view: {label}"));
        let props = props_of(items, id);
        props.disabled || props.accessibility.state.disabled
    }

    fn button_for_text(core: &Core<ApproxTextEngine>, items: &[MountItem], label: &str) -> NodeId {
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
        target
    }

    /// 卡片分类徽章与筛选芯片共用同一文案，按文档顺序定位先出现的芯片。
    fn press_chip(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<MountItem> {
        let matches =
            |text: &str| text == label || text.split_once('.').is_some_and(|(_, key)| key == label);
        let mut target = None;
        for item in items {
            let MountItem::Text { id, text, .. } = item else {
                continue;
            };
            if !matches(&text.text) {
                continue;
            }
            let mut node = *id;
            while !core.listens(node, EventKind::Press) {
                let Some(parent) = items.iter().rev().find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                }) else {
                    break;
                };
                node = parent;
            }
            if core.listens(node, EventKind::Press) && core.measure(node).is_some() {
                target = Some(node);
                break;
            }
        }
        let target = target.unwrap_or_else(|| panic!("missing chip press target: {label}"));
        core.component_event(target, EventKind::Press, &EventPayload::None);
        core.commit().map(|b| b.items).unwrap_or_default()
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
        let card_size = Size::new(Points(820.), Points(560.));
        let plan_size = Size::new(Points(800.), Points(540.));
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
                |item| matches!(item, MountItem::Frame {frame, ..} if frame.size == plan_size)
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
