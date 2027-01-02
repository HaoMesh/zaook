//! 一键部署与运行模板入口：静态站点 / 反向代理 / PHP / Node / Python / Go。
//! 依赖状态取自现有网站、运行时、应用与服务接口；部署提交复用现有
//! `POST /api/v1/websites`，依赖安装复用 `POST /api/v1/apps/plans` 与 apply，
//! 不伪造成功，也不引入后端新接口。

use std::rc::Rc;

use nsh_base::{alert_dialog, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::apps_ui::{AppSummary, ApplyPlanResult, PlanView};
use crate::icons::{Icon, ui_icon};
use crate::ops_ui::ServiceListData;
use crate::pages::feedback::busy_label;
use crate::ui::{
    ModalFrame, Tone, button_primary_state, button_secondary_state, card, field_group,
    inline_alert, modal_frame, status_badge, text_field,
};
use crate::ui_layout::{
    action_group, error_state, form_cell, form_grid, loading_state, page_shell, toolbar,
};
use crate::website_ui::{NginxInfo, RuntimeInventory, RuntimeTool, WebsiteListData};

// ---------------------------------------------------------------------------
// 模板目录与依赖判定
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeployTemplate {
    pub id: &'static str,
    pub name_key: &'static str,
    pub desc_key: &'static str,
    pub kind: &'static str,
    pub requires: &'static [&'static str],
    pub default_port: &'static str,
    pub default_root: &'static str,
    pub default_upstream: &'static str,
    pub default_app_port: &'static str,
    pub default_command: &'static str,
}

pub const TEMPLATES: [DeployTemplate; 6] = [
    DeployTemplate {
        id: "static",
        name_key: "website.kind_static",
        desc_key: "deploy.tpl_static_desc",
        kind: "static",
        requires: &["nginx"],
        default_port: "80",
        default_root: "/var/www/static",
        default_upstream: "",
        default_app_port: "",
        default_command: "",
    },
    DeployTemplate {
        id: "proxy",
        name_key: "website.kind_proxy",
        desc_key: "deploy.tpl_proxy_desc",
        kind: "proxy",
        requires: &["nginx"],
        default_port: "80",
        default_root: "",
        default_upstream: "127.0.0.1:3000",
        default_app_port: "",
        default_command: "",
    },
    DeployTemplate {
        id: "php",
        name_key: "website.kind_php",
        desc_key: "deploy.tpl_php_desc",
        kind: "php",
        requires: &["nginx", "php"],
        default_port: "80",
        default_root: "/var/www/php",
        default_upstream: "",
        default_app_port: "",
        default_command: "",
    },
    DeployTemplate {
        id: "node",
        name_key: "website.kind_node",
        desc_key: "deploy.tpl_node_desc",
        kind: "node",
        requires: &["nginx", "node"],
        default_port: "80",
        default_root: "/var/www/node",
        default_upstream: "",
        default_app_port: "3000",
        default_command: "npm start",
    },
    DeployTemplate {
        id: "python",
        name_key: "website.kind_python",
        desc_key: "deploy.tpl_python_desc",
        kind: "python",
        requires: &["nginx", "python"],
        default_port: "80",
        default_root: "/var/www/python",
        default_upstream: "",
        default_app_port: "8000",
        default_command: "uvicorn main:app --host 127.0.0.1 --port 8000",
    },
    DeployTemplate {
        id: "go",
        name_key: "website.kind_go",
        desc_key: "deploy.tpl_go_desc",
        kind: "go",
        requires: &["nginx", "go"],
        default_port: "80",
        default_root: "/var/www/go",
        default_upstream: "",
        default_app_port: "8080",
        default_command: "go run .",
    },
];

/// 依赖键对应的翻译键。
pub fn dep_label(dep: &str) -> &'static str {
    match dep {
        "nginx" => "deploy.dep_nginx",
        "php" => "deploy.dep_php",
        "node" => "deploy.dep_node",
        "python" => "deploy.dep_python",
        "go" => "deploy.dep_go",
        _ => "common.unknown",
    }
}

/// 探测到的运行时展示值（版本号 / socket / 路径）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeReadiness {
    pub nginx: bool,
    pub nginx_version: String,
    pub php_fpm: String,
    pub node: String,
    pub python: String,
    pub go: String,
    pub apps: Vec<AppSummary>,
}

impl RuntimeReadiness {
    /// 返回模板缺失的依赖键列表。
    pub fn missing(&self, template: &DeployTemplate) -> Vec<&'static str> {
        template
            .requires
            .iter()
            .copied()
            .filter(|dep| !self.ready(dep))
            .collect()
    }

    pub fn ready(&self, dep: &str) -> bool {
        match dep {
            "nginx" => self.nginx,
            "php" => !self.php_fpm.is_empty(),
            "node" => !self.node.is_empty(),
            "python" => !self.python.is_empty(),
            "go" => !self.go.is_empty(),
            _ => false,
        }
    }

    pub fn version(&self, dep: &str) -> &str {
        match dep {
            "nginx" => &self.nginx_version,
            "php" => &self.php_fpm,
            "node" => &self.node,
            "python" => &self.python,
            "go" => &self.go,
            _ => "",
        }
    }
}

fn first_tool(tools: &[RuntimeTool]) -> String {
    tools
        .first()
        .map(|tool| {
            if tool.value.is_empty() {
                tool.label.clone()
            } else {
                tool.value.clone()
            }
        })
        .unwrap_or_default()
}

/// 在软件商店清单中查找可安装该依赖的应用。
pub fn installable_app(apps: &[AppSummary], dep: &str) -> Option<AppSummary> {
    let keyword = match dep {
        "nginx" => "nginx",
        "php" => "php",
        "node" => "node",
        "python" => "python",
        "go" => "golang",
        _ => return None,
    };
    apps.iter()
        .find(|app| {
            let hay = format!(
                "{} {}",
                app.id.to_ascii_lowercase(),
                app.name.to_ascii_lowercase()
            );
            hay.contains(keyword)
                && app
                    .available_actions
                    .iter()
                    .any(|action| action == "install" || action == "deploy")
        })
        .cloned()
        .or_else(|| {
            apps.iter()
                .find(|app| {
                    let hay = format!(
                        "{} {}",
                        app.id.to_ascii_lowercase(),
                        app.name.to_ascii_lowercase()
                    );
                    hay.contains(keyword)
                })
                .cloned()
        })
}

#[derive(Deserialize)]
struct AppsResp {
    #[serde(default)]
    items: Vec<AppSummary>,
}

// ---------------------------------------------------------------------------
// 表单草稿与提交载荷（对齐 website_ui 的 POST /api/v1/websites 契约）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
struct DeployDraft {
    name: Signal<String>,
    domains: Signal<String>,
    root_dir: Signal<String>,
    port: Signal<String>,
    version: Signal<String>,
    upstream: Signal<String>,
    app_port: Signal<String>,
    app_command: Signal<String>,
    busy: Signal<bool>,
    error: Signal<Option<String>>,
}

impl DeployDraft {
    fn new(template: &DeployTemplate, readiness: &RuntimeReadiness) -> Self {
        Self {
            name: signal(template.id.to_string()),
            domains: signal("example.com".to_string()),
            root_dir: signal(template.default_root.to_string()),
            port: signal(template.default_port.to_string()),
            version: signal(match template.kind {
                "php" => readiness.php_fpm.clone(),
                "node" => readiness.node.clone(),
                "python" => readiness.python.clone(),
                "go" => readiness.go.clone(),
                _ => String::new(),
            }),
            upstream: signal(template.default_upstream.to_string()),
            app_port: signal(template.default_app_port.to_string()),
            app_command: signal(template.default_command.to_string()),
            busy: signal(false),
            error: signal(None),
        }
    }

    fn payload(
        self,
        template: &DeployTemplate,
        readiness: &RuntimeReadiness,
    ) -> Result<Value, String> {
        let missing = readiness.missing(template);
        if !missing.is_empty() {
            let labels = missing
                .iter()
                .map(|dep| t!(dep_label(dep)))
                .collect::<Vec<_>>()
                .join("、");
            return Err(t!("deploy.hints_missing", deps = labels));
        }
        let name = self.name.get_untracked().trim().to_ascii_lowercase();
        if !(2..=32).contains(&name.len())
            || name.starts_with('-')
            || name.ends_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(t!("website.err_name"));
        }
        let domains: Vec<String> = self
            .domains
            .get_untracked()
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        if domains.is_empty() {
            return Err(t!("website.err_domains"));
        }
        let port = self
            .port
            .get_untracked()
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| t!("website.err_port"))?;
        let root = self.root_dir.get_untracked().trim().to_string();
        let upstream = self.upstream.get_untracked().trim().to_string();
        if template.kind != "proxy" && !root.starts_with('/') {
            return Err(t!("website.err_root"));
        }
        if template.kind == "proxy" && (!upstream.contains(':') || upstream.contains("://")) {
            return Err(t!("website.err_upstream"));
        }
        let version = self.version.get_untracked().trim().to_string();
        let mut settings = json!({});
        if template.kind == "php" {
            if version.is_empty() {
                return Err(t!("website.err_php_fpm"));
            }
            settings["php_fpm"] = json!(version);
        } else if matches!(template.kind, "node" | "python" | "go") {
            let app_port = self
                .app_port
                .get_untracked()
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0 && *p != port)
                .ok_or_else(|| t!("deploy.err_app_port"))?;
            let command = self.app_command.get_untracked().trim().to_string();
            if command.is_empty() {
                return Err(t!("deploy.err_version"));
            }
            settings["app"] = json!({
                "runtime": version,
                "command": command,
                "port": app_port,
                "auto_restart": true,
            });
        }
        let mut body = json!({
            "id": 0,
            "name": name,
            "domains": domains,
            "kind": template.kind,
            "root_dir": root,
            "upstream": upstream,
            "listen_port": port,
            "ssl_cert": "",
            "ssl_key": "",
            "enabled": true,
            "settings": settings,
        });
        if matches!(template.kind, "static" | "php") {
            body["seed_index"] = json!(true);
        }
        Ok(body)
    }
}

// ---------------------------------------------------------------------------
// 页面状态
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct DeployState {
    owner: Owner,
    readiness: Signal<RuntimeReadiness>,
    loading: Signal<bool>,
    loaded: Signal<bool>,
    error: Signal<Option<String>>,
    selected: Signal<Option<usize>>,
    draft: Signal<Option<DeployDraft>>,
    plan_busy: Signal<bool>,
    plan_error: Signal<Option<String>>,
    notice: Signal<Option<(Tone, String)>>,
}

impl DeployState {
    fn new() -> Self {
        let state = Self {
            owner: Owner::current(),
            readiness: signal(RuntimeReadiness::default()),
            loading: signal(false),
            loaded: signal(false),
            error: signal(None),
            selected: signal(None),
            draft: signal(None),
            plan_busy: signal(false),
            plan_error: signal(None),
            notice: signal(None),
        };
        crate::command_ui::bridge_tone_message(state.notice);
        state
    }

    fn refresh(self) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            let sites = crate::api_get_authed::<WebsiteListData>("/api/v1/websites").await;
            let runtimes =
                crate::api_get_authed::<RuntimeInventory>("/api/v1/website/runtimes").await;
            let apps = crate::api_get_authed::<AppsResp>("/api/v1/apps?include_core=true").await;
            let services = crate::api_get_authed::<ServiceListData>("/api/v1/services").await;
            let mut readiness = RuntimeReadiness::default();
            let mut errors = Vec::new();
            match sites {
                Ok(data) => {
                    let NginxInfo {
                        available,
                        version,
                        running,
                    } = data.nginx;
                    readiness.nginx = available;
                    readiness.nginx_version = if running && !version.is_empty() {
                        version
                    } else {
                        String::new()
                    };
                }
                Err(err) => errors.push(err),
            }
            match runtimes {
                Ok(data) => {
                    readiness.php_fpm = first_tool(&data.php_fpm);
                    readiness.node = first_tool(&data.node);
                    readiness.python = first_tool(&data.python);
                    readiness.go = first_tool(&data.go);
                }
                Err(err) => errors.push(err),
            }
            if let Ok(data) = apps {
                readiness.apps = data.items;
            }
            // 服务接口用于补充 Nginx 运行态；不可用时不影响其他探测结果。
            if let Ok(data) = services
                && !readiness.nginx
                && data.available
                && data
                    .items
                    .iter()
                    .any(|svc| svc.unit.starts_with("nginx") && svc.active == "active")
            {
                readiness.nginx = true;
            }
            self.loading.set(false);
            if !errors.is_empty() && !readiness.nginx && readiness.apps.is_empty() {
                self.error.set(Some(t!(
                    "deploy.catalog_load_failed",
                    err = errors.join("；")
                )));
            } else {
                self.readiness.set(readiness);
                self.loaded.set(true);
            }
        });
    }

    fn open(self, index: usize) {
        let Some(template) = TEMPLATES.get(index) else {
            return;
        };
        let readiness = self.readiness.get_untracked();
        let draft = DeployDraft::new(template, &readiness);
        self.selected.set(Some(index));
        self.draft.set(Some(draft));
    }

    fn close(self) {
        self.selected.set(None);
        self.draft.set(None);
    }

    fn submit(self) {
        let Some(index) = self.selected.get_untracked() else {
            return;
        };
        let Some(template) = TEMPLATES.get(index) else {
            return;
        };
        let Some(draft) = self.draft.get_untracked() else {
            return;
        };
        if draft.busy.get_untracked() {
            return;
        }
        let body = match draft.payload(template, &self.readiness.get_untracked()) {
            Ok(body) => body,
            Err(err) => {
                draft.error.set(Some(err));
                return;
            }
        };
        draft.busy.set(true);
        draft.error.set(None);
        crate::spawn_root(self.owner, async move {
            let result =
                crate::api_post_authed::<crate::website_ui::WebsiteItem>("/api/v1/websites", &body)
                    .await;
            draft.busy.set(false);
            match result {
                Ok(_) => {
                    self.close();
                    self.notice.set(Some((
                        Tone::Success,
                        t!("deploy.submit_ok", name = t!(template.name_key)),
                    )));
                    self.refresh();
                }
                Err(err) => draft.error.set(Some(t!("deploy.submit_failed", err = err))),
            }
        });
    }

    /// 通过现有软件商店计划接口安装缺失依赖，确认后才执行。
    fn install_dep(self, dep: &'static str) {
        let Some(app) = installable_app(&self.readiness.get_untracked().apps, dep) else {
            self.notice.set(Some((
                Tone::Warning,
                t!("deploy.no_install_app", dep = t!(dep_label(dep))),
            )));
            return;
        };
        if self.plan_busy.get_untracked() {
            return;
        }
        self.plan_busy.set(true);
        self.plan_error.set(None);
        let owner = self.owner;
        crate::spawn_root(owner, async move {
            let body = json!({"app_id": app.id, "action": "install"});
            let result = crate::api_post_authed::<PlanView>("/api/v1/apps/plans", &body).await;
            self.plan_busy.set(false);
            match result {
                Ok(plan) => self.confirm_plan(plan, dep),
                Err(err) => self
                    .plan_error
                    .set(Some(t!("deploy.install_plan_failed", err = err))),
            }
        });
    }

    fn confirm_plan(self, plan: PlanView, dep: &'static str) {
        let mut description = t!("deploy.install_plan_desc", dep = t!(dep_label(dep)));
        for step in &plan.steps {
            description.push_str("\n• ");
            description.push_str(step);
        }
        for warning in &plan.warnings {
            description.push_str("\n! ");
            description.push_str(warning);
        }
        let shown = alert_dialog()
            .title(t!("deploy.install_plan_title", dep = t!(dep_label(dep))))
            .description(description)
            .cancel("cancel", t!("common.cancel"))
            .action("confirm", t!("deploy.install_plan_confirm"))
            .close_on_escape(true)
            .show();
        if shown.closer().is_none() {
            return;
        }
        self.plan_busy.set(true);
        crate::spawn_root(self.owner, async move {
            let answer = shown.await;
            self.plan_busy.set(false);
            if !answer.is_ok_and(|a| a.action.as_deref() == Some("confirm")) {
                return;
            }
            let path = format!("/api/v1/apps/plans/{}/apply", encode_segment(&plan.plan_id));
            let body = json!({"digest": plan.digest, "confirmed": true});
            match crate::api_post_authed::<ApplyPlanResult>(&path, &body).await {
                Ok(result) => {
                    self.notice.set(Some((
                        Tone::Success,
                        t!(
                            "deploy.install_plan_started",
                            dep = t!(dep_label(dep)),
                            task = result.task_id
                        ),
                    )));
                    self.refresh();
                }
                Err(err) => self
                    .plan_error
                    .set(Some(t!("deploy.install_plan_failed", err = err))),
            }
        });
    }
}

fn encode_segment(raw: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 视图
// ---------------------------------------------------------------------------

/// 一键部署独立页面入口：供主整合方接入侧栏或软件商店。
#[allow(dead_code)]
pub fn deploy_page() -> View {
    let st = DeployState::new();
    st.refresh();
    page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(toolbar(
                status_badge(t!("deploy.title"), || Tone::Info),
                action_group().child(button_secondary_state(
                    t!("common.refresh"),
                    move || st.loading.get(),
                    move || st.refresh(),
                )),
            ))
            .child(render_catalog(st)),
    )
}

/// 一键部署弹窗入口：供软件商店等页面直接拉起。
pub fn deploy_dialog(on_close: Rc<dyn Fn()>) -> impl IntoElement {
    let st = DeployState::new();
    st.refresh();
    let close = Rc::new(move || {
        st.close();
        on_close();
    });
    modal_frame(
        ModalFrame::new(t!("deploy.title"), 720.0, close, render_catalog(st))
            .subtitle(t!("deploy.subtitle")),
    )
}

fn render_catalog(st: DeployState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(when(
            move || st.error.get().is_some(),
            move || {
                let sig = st.error;
                error_state(move || sig.get().unwrap_or_default())
            },
        ))
        .child(when(
            move || st.plan_error.get().is_some(),
            move || {
                let sig = st.plan_error;
                inline_alert(move || sig.get().unwrap_or_default(), || Tone::Danger)
            },
        ))
        .child(when(
            move || st.loading.get() && !st.loaded.get(),
            move || loading_state(t!("website.loading")),
        ))
        .child(when(
            move || st.loaded.get() && st.plan_busy.get(),
            || status_badge(t!("infra4_processing"), || Tone::Info),
        ))
        .child(when(
            move || st.loaded.get(),
            move || {
                let readiness = st.readiness.get();
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .children(TEMPLATES.iter().enumerate().map(move |(index, template)| {
                        render_template_card(st, index, template, &readiness)
                    }))
            },
        ))
        .child(when(
            move || st.selected.get().is_some(),
            move || render_template_modal(st),
        ))
}

fn render_template_card(
    st: DeployState,
    index: usize,
    template: &DeployTemplate,
    readiness: &RuntimeReadiness,
) -> View {
    let first_missing = readiness.missing(template).first().copied();
    let dep_labels = template
        .requires
        .iter()
        .map(|dep| format!("{} ({})", t!(dep_label(dep)), readiness.version(dep)))
        .collect::<Vec<_>>()
        .join(" · ");

    card().p(px(12.0)).child(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .flex_wrap()
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(ui_icon(Icon::Modules, 16.0))
                            .child(
                                text(t!(template.name_key))
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().foreground),
                            )
                            .child(status_badge(
                                if first_missing.is_none() {
                                    t!("deploy.dep_ready")
                                } else {
                                    t!("deploy.dep_missing")
                                },
                                move || {
                                    if first_missing.is_none() {
                                        Tone::Success
                                    } else {
                                        Tone::Warning
                                    }
                                },
                            )),
                    )
                    .child(
                        text(t!(template.desc_key))
                            .text_size(px(11.5))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        text(format!("{}：{dep_labels}", t!("deploy.dep_status")))
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
                    ),
            )
            .child(
                action_group()
                    .child(when(
                        move || first_missing.is_some(),
                        move || {
                            button_secondary_state(
                                t!("deploy.install"),
                                move || st.plan_busy.get(),
                                move || st.install_dep(first_missing.unwrap_or("nginx")),
                            )
                        },
                    ))
                    .child(button_primary_state(
                        t!("deploy.deploy_btn"),
                        || false,
                        move || st.open(index),
                    )),
            ),
    )
}

fn render_template_modal(st: DeployState) -> impl IntoElement {
    let Some(index) = st.selected.get_untracked() else {
        return view().into_element();
    };
    let Some(template) = TEMPLATES.get(index) else {
        return view().into_element();
    };
    let Some(draft) = st.draft.get_untracked() else {
        return view().into_element();
    };
    let readiness = st.readiness.get_untracked();
    let missing = readiness.missing(template);
    let first_missing = missing.first().copied();
    let missing_labels = missing
        .iter()
        .map(|dep| t!(dep_label(dep)))
        .collect::<Vec<_>>()
        .join("、");
    let close = Rc::new(move || st.close());

    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(inline_alert(t!("deploy.template_install_hint"), || {
            Tone::Info
        }));
    if first_missing.is_some() {
        body = body.child(inline_alert(
            t!("deploy.hints_missing", deps = missing_labels),
            || Tone::Danger,
        ));
    }
    body = body
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("deploy.field_name"),
                    text_field(t!("website.field_name_placeholder"), draft.name, move |v| {
                        draft.name.set(v)
                    }),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("deploy.field_domains"),
                    text_field(
                        t!("website.field_domains_placeholder"),
                        draft.domains,
                        move |v| draft.domains.set(v),
                    ),
                    Some(t!("website.field_domains_hint")),
                ))),
        )
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("deploy.field_root"),
                    text_field(
                        t!("website.field_root_placeholder"),
                        draft.root_dir,
                        move |v| draft.root_dir.set(v),
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("deploy.field_port"),
                    text_field(t!("website.field_port_placeholder"), draft.port, move |v| {
                        draft.port.set(v)
                    }),
                    None,
                ))),
        );

    if matches!(template.kind, "php" | "node" | "python" | "go") {
        let options = match template.kind {
            "php" => readiness.php_fpm.clone(),
            "node" => readiness.node.clone(),
            "python" => readiness.python.clone(),
            "go" => readiness.go.clone(),
            _ => String::new(),
        };
        body = body.child(field_group(
            t!("deploy.field_version"),
            text_field(options.clone(), draft.version, move |v| {
                draft.version.set(v)
            }),
            Some(options),
        ));
    }
    if template.kind == "proxy" {
        body = body.child(field_group(
            t!("deploy.field_upstream"),
            text_field(
                t!("website.field_upstream_placeholder"),
                draft.upstream,
                move |v| draft.upstream.set(v),
            ),
            Some(t!("deploy.upstream_hint")),
        ));
    }
    if matches!(template.kind, "node" | "python" | "go") {
        body = body.child(
            form_grid()
                .child(form_cell(field_group(
                    t!("deploy.field_app_port"),
                    text_field(
                        template.default_app_port.to_string(),
                        draft.app_port,
                        move |v| draft.app_port.set(v),
                    ),
                    Some(t!("website.field_app_port_hint")),
                )))
                .child(form_cell(field_group(
                    t!("deploy.field_app_command"),
                    text_field(
                        template.default_command.to_string(),
                        draft.app_command,
                        move |v| draft.app_command.set(v),
                    ),
                    None,
                ))),
        );
    }
    body = body.child(when(
        move || draft.error.get().is_some(),
        move || {
            let sig = draft.error;
            inline_alert(move || sig.get().unwrap_or_default(), || Tone::Danger)
        },
    ));

    let footer = action_group()
        .child(button_secondary_state(
            t!("common.cancel"),
            || false,
            move || st.close(),
        ))
        .child(when(
            move || first_missing.is_some(),
            move || {
                button_secondary_state(
                    t!("deploy.install"),
                    move || st.plan_busy.get(),
                    move || st.install_dep(first_missing.unwrap_or("nginx")),
                )
            },
        ))
        .child(when(
            move || first_missing.is_some(),
            move || {
                button_secondary_state(t!("deploy.go_apps"), || false, || crate::navigate("apps"))
            },
        ))
        .child(when(
            move || first_missing == Some("nginx"),
            || {
                button_secondary_state(
                    t!("deploy.go_services"),
                    || false,
                    || crate::navigate("services"),
                )
            },
        ))
        .child(button_primary_state(
            busy_label(
                t!("deploy.deploy_btn"),
                t!("infra4_processing"),
                move || draft.busy.get(),
            ),
            move || draft.busy.get() || first_missing.is_some(),
            move || st.submit(),
        ));

    modal_frame(
        ModalFrame::new(
            t!("deploy.template_detail", name = t!(template.name_key)),
            560.0,
            close,
            body,
        )
        .subtitle(t!(template.desc_key))
        .footer(footer),
    )
    .into_element()
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_readiness() -> RuntimeReadiness {
        RuntimeReadiness {
            nginx: true,
            nginx_version: "1.24.0".into(),
            php_fpm: "unix:/run/php/php8.3-fpm.sock".into(),
            node: "v20".into(),
            python: "3.12".into(),
            go: "1.22".into(),
            ..Default::default()
        }
    }

    #[test]
    fn test_missing_deps_by_template() {
        let readiness = RuntimeReadiness {
            nginx: true,
            ..Default::default()
        };
        assert!(readiness.missing(&TEMPLATES[0]).is_empty());
        assert!(readiness.missing(&TEMPLATES[1]).is_empty());
        assert_eq!(readiness.missing(&TEMPLATES[2]), vec!["php"]);
        assert_eq!(readiness.missing(&TEMPLATES[3]), vec!["node"]);
        assert_eq!(readiness.missing(&TEMPLATES[4]), vec!["python"]);
        assert_eq!(readiness.missing(&TEMPLATES[5]), vec!["go"]);
        assert_eq!(ready_readiness().missing(&TEMPLATES[3]), Vec::<&str>::new());
    }

    #[test]
    fn test_payload_for_static_proxy_php_and_runtime() {
        crate::with_page_owner(|| {
            let st = ready_readiness();
            let static_draft = DeployDraft::new(&TEMPLATES[0], &st);
            let body = static_draft.payload(&TEMPLATES[0], &st).unwrap();
            assert_eq!(body["kind"], "static");
            assert_eq!(body["listen_port"], 80);
            assert_eq!(body["seed_index"], true);

            let proxy_draft = DeployDraft::new(&TEMPLATES[1], &st);
            let body = proxy_draft.payload(&TEMPLATES[1], &st).unwrap();
            assert_eq!(body["upstream"], "127.0.0.1:3000");
            assert_eq!(body["root_dir"], "");

            let php_draft = DeployDraft::new(&TEMPLATES[2], &st);
            let body = php_draft.payload(&TEMPLATES[2], &st).unwrap();
            assert_eq!(body["settings"]["php_fpm"], "unix:/run/php/php8.3-fpm.sock");

            let node_draft = DeployDraft::new(&TEMPLATES[3], &st);
            let body = node_draft.payload(&TEMPLATES[3], &st).unwrap();
            assert_eq!(body["settings"]["app"]["port"], 3000);
            assert_eq!(body["settings"]["app"]["command"], "npm start");
        });
    }

    #[test]
    fn test_payload_rejects_missing_dep_and_invalid_fields() {
        crate::with_page_owner(|| {
            let partial = RuntimeReadiness {
                nginx: true,
                ..Default::default()
            };
            let php_draft = DeployDraft::new(&TEMPLATES[2], &partial);
            assert!(php_draft.payload(&TEMPLATES[2], &partial).is_err());

            let st = ready_readiness();
            let proxy_draft = DeployDraft::new(&TEMPLATES[1], &st);
            proxy_draft.upstream.set("https://example.com".into());
            assert!(proxy_draft.payload(&TEMPLATES[1], &st).is_err());

            let node_draft = DeployDraft::new(&TEMPLATES[3], &st);
            node_draft.app_port.set("80".into());
            assert!(node_draft.payload(&TEMPLATES[3], &st).is_err());
        });
    }

    #[test]
    fn test_installable_app_matches_by_keyword() {
        let apps = vec![AppSummary {
            id: "app.nginx".into(),
            name: "Nginx".into(),
            available_actions: vec!["install".into()],
            ..Default::default()
        }];
        assert_eq!(
            installable_app(&apps, "nginx").map(|app| app.id),
            Some("app.nginx".into())
        );
        assert!(installable_app(&apps, "python").is_none());
    }
}
