//! 网站管理页：Nginx 站点列表、创建 / 编辑、启停与删除。
//!
//! 布局遵循 `docs/ui-spec.md`：`page_shell` + `toolbar` + `table_panel` 系列，
//! 弹窗统一使用 `modal_frame`。

use std::collections::BTreeMap;
use std::rc::Rc;

use nsh_base::{
    PopoverEvent, SelectItem, TabElement, alert_dialog, checkbox, popover, select, tab, table,
    table_body, table_cell, table_head, table_header, tabs, theme,
};
use nsh_core::{geometry::Axis, prelude::*, t, url_scheme::HistoryBehavior};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) mod details;
pub(crate) mod feedback;

use self::feedback::{
    chip_group, copyable, danger_confirm, data_row, head_row, pick_chip, toggle_chip, with_tip,
};
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
    button_secondary_state, field_group, inline_alert, modal_frame, password_field, status_badge,
    text_field,
};
use crate::ui_layout::{
    action_group, empty_state, error_state, form_cell, form_grid, info_hover, loading_state,
    page_shell, table_panel, td, td_muted, th, toolbar,
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WebsiteItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub upstream: String,
    #[serde(default)]
    pub listen_port: u16,
    #[serde(default)]
    pub ssl_cert: String,
    #[serde(default)]
    pub ssl_key: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub settings: Option<details::Settings>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct NginxInfo {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub running: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AppStateItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub state: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RuntimeTool {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RuntimeInventory {
    #[serde(default)]
    pub php_fpm: Vec<RuntimeTool>,
    #[serde(default)]
    pub node: Vec<RuntimeTool>,
    #[serde(default)]
    pub python: Vec<RuntimeTool>,
    #[serde(default)]
    pub go: Vec<RuntimeTool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WebsiteListData {
    #[serde(default)]
    pub nginx: NginxInfo,
    #[serde(default)]
    pub items: Vec<WebsiteItem>,
    #[serde(default)]
    pub apps: Vec<AppStateItem>,
}

/// Ordered website categories shown as page-level tabs. HTML static and PHP
/// sites share the "traditional" category (BT-panel style); adding a site there
/// lets the user choose pure static or a PHP-FPM version.
pub(crate) const WEBSITE_KINDS: [&str; 6] =
    ["traditional", "node", "python", "go", "other", "proxy"];

/// 添加站点的创建方式：单个站点与每行一个域名的批量建站共用同一套表单与校验。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum CreateMode {
    #[default]
    Site,
    Batch,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct CertOption {
    pub(super) name: String,
    pub(super) path: String,
    pub(super) primary_domain: String,
    pub(super) has_key: bool,
    pub(super) status: String,
}

#[derive(Deserialize)]
struct CertInventory {
    #[serde(default)]
    items: Vec<CertOption>,
}

#[derive(Deserialize)]
struct DirEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    kind: String,
}

#[derive(Deserialize)]
struct DirListing {
    #[serde(default)]
    entries: Vec<DirEntry>,
}

/// 站项目录选择器状态：仅浏览目录，选中后回填调用方的根目录信号。
#[derive(Clone, Copy, PartialEq)]
struct DirPicker {
    path: Signal<String>,
    dirs: Signal<Vec<(String, String)>>,
    loading: Signal<bool>,
    error: Signal<Option<SharedString>>,
}

fn is_runtime_kind(kind: &str) -> bool {
    matches!(kind, "node" | "python" | "go" | "other")
}

fn is_traditional_kind(kind: &str) -> bool {
    matches!(kind, "static" | "php" | "traditional")
}

fn normalize_kind(kind: &str) -> &'static str {
    if is_traditional_kind(kind) {
        return "traditional";
    }
    WEBSITE_KINDS
        .iter()
        .copied()
        .find(|k| *k == kind)
        .unwrap_or("traditional")
}

pub(crate) fn kind_from_url(url: &str) -> Option<&'static str> {
    let fragment = url.split('#').nth(1)?.trim_start_matches('/');
    let kind = fragment.strip_prefix("website/")?;
    if is_traditional_kind(kind) {
        return Some("traditional");
    }
    WEBSITE_KINDS.iter().copied().find(|k| *k == kind)
}

/// Extracts the PHP version (e.g. "8.3") from a PHP-FPM socket path.
fn php_version_from_fpm(fpm: &str) -> Option<String> {
    let lower = fpm.to_ascii_lowercase();
    let idx = lower.rfind("php")? + 3;
    let digits: String = lower[idx..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.contains('.') && !digits.starts_with('.') && !digits.ends_with('.') {
        Some(digits)
    } else {
        None
    }
}

fn site_kind_from_parts(kind: &str, fpm: &str) -> SharedString {
    if kind == "php"
        && let Some(version) = php_version_from_fpm(fpm)
    {
        SharedString::from(format!("PHP {version}"))
    } else {
        kind_label(kind)
    }
}

fn site_kind_label(item: &WebsiteItem) -> SharedString {
    let fpm = item
        .settings
        .as_ref()
        .map(|s| s.php_fpm.as_str())
        .unwrap_or("");
    site_kind_from_parts(&item.kind, fpm)
}

/// 校验宝塔支持的域名写法：普通域名、IP、泛解析 `*.domain.com`、
/// 加端口 `www.domain.com:88` 与 IPv6 `[2001:db8::1]:88`。
pub(super) fn valid_domain_spec(spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() || spec.len() > 254 {
        return false;
    }
    let (host, port) = if let Some(rest) = spec.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return false;
        };
        let port = if tail.is_empty() {
            None
        } else {
            let Some(port) = tail.strip_prefix(':') else {
                return false;
            };
            Some(port)
        };
        (ipv6, port)
    } else if let Some((host, port)) = spec.rsplit_once(':') {
        (host, Some(port))
    } else {
        (spec, None)
    };
    if let Some(port) = port
        && !(1..=65535).contains(&port.parse::<u16>().unwrap_or(0))
    {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    let host = host.strip_prefix("*.").unwrap_or(host);
    if host.is_empty() || host.contains('*') || host.contains(':') {
        return false;
    }
    host.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    }) && host.contains('.')
}

fn domain_host(spec: &str) -> &str {
    let spec = spec.trim().trim_start_matches("*.");
    if let Some(rest) = spec.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(spec);
    }
    spec.rsplit_once(':').map(|(host, _)| host).unwrap_or(spec)
}

fn site_name_for_domain(domain: &str, index: usize, used: &mut Vec<String>) -> String {
    let mut base = domain_host(domain)
        .split('.')
        .next()
        .unwrap_or("site")
        .bytes()
        .filter(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        .map(char::from)
        .collect::<String>();
    if base.len() < 2 || base.starts_with('-') || base.ends_with('-') {
        base = format!("site{}", index + 1);
    }
    base.truncate(24);
    let base = base.trim_matches('-').to_string();
    let mut candidate = base.clone();
    let mut suffix = 2;
    while used.contains(&candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    used.push(candidate.clone());
    candidate
}

#[derive(PartialEq)]
struct SiteTarget {
    id: i64,
    name: String,
}

#[derive(PartialEq)]
enum ConfirmAction {
    Delete(Rc<SiteTarget>),
    Disable(Rc<SiteTarget>),
    Restart(Rc<SiteTarget>),
    Stop(Rc<SiteTarget>),
    Reload,
}

#[derive(Clone, Copy, PartialEq)]
struct WebsiteEditor {
    draft: details::Draft,
    pub id: Option<i64>,
    pub name: Signal<String>,
    pub domains: Signal<String>,
    pub kind: Signal<String>,
    pub root_dir: Signal<String>,
    pub upstream: Signal<String>,
    pub port: Signal<String>,
    pub ssl_cert: Signal<String>,
    pub ssl_key: Signal<String>,
    pub batch_root: Signal<String>,
    pub enabled: Signal<bool>,
    pub busy: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
}

impl WebsiteEditor {
    fn new(item: Option<&WebsiteItem>, create_kind: &str) -> Self {
        let (id, name, domains, kind, root, upstream, port, cert, key, enabled) = match item {
            Some(it) => (
                Some(it.id),
                it.name.clone(),
                it.domains.join(", "),
                it.kind.clone(),
                it.root_dir.clone(),
                it.upstream.clone(),
                it.listen_port.to_string(),
                it.ssl_cert.clone(),
                it.ssl_key.clone(),
                it.enabled,
            ),
            None => (
                None,
                String::new(),
                String::new(),
                create_kind.to_string(),
                String::new(),
                String::new(),
                "80".to_string(),
                String::new(),
                String::new(),
                true,
            ),
        };
        Self {
            draft: details::Draft::new(item.and_then(|s| s.settings.as_ref())),
            id,
            name: signal(name),
            domains: signal(domains),
            kind: signal(kind),
            root_dir: signal(root),
            upstream: signal(upstream),
            port: signal(port),
            ssl_cert: signal(cert),
            ssl_key: signal(key),
            batch_root: signal("/var/www/{name}".into()),
            enabled: signal(enabled),
            busy: signal(false),
            error: signal(None),
        }
    }

    /// 批量建站：每行一个域名，按模板生成站点名与独立根目录。
    pub(super) fn batch_specs(self) -> Result<Vec<(String, String, String)>, String> {
        let lines: Vec<String> = self
            .domains
            .get_untracked()
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        if lines.is_empty() {
            return Err(t!("website.err_domains"));
        }
        for domain in &lines {
            if !valid_domain_spec(domain) {
                return Err(t!("website.err_domain_format", domain = domain));
            }
        }
        let template = self.batch_root.get_untracked();
        let template = if template.trim().is_empty() {
            "/var/www/{name}".to_string()
        } else {
            template.trim().to_string()
        };
        let mut used = Vec::new();
        let mut specs = Vec::with_capacity(lines.len());
        for (index, domain) in lines.into_iter().enumerate() {
            let name = site_name_for_domain(&domain, index, &mut used);
            let root = template
                .replace("{name}", &name)
                .replace("{domain}", domain_host(&domain));
            if !root.starts_with('/') {
                return Err(t!("website.err_root"));
            }
            specs.push((name, root, domain));
        }
        Ok(specs)
    }

    fn payload(self) -> Result<Value, String> {
        let name = self.name.get_untracked().trim().to_ascii_lowercase();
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
        let root = self.root_dir.get_untracked();
        self.payload_for(&name, domains, &root)
    }

    fn payload_for(self, name: &str, domains: Vec<String>, root: &str) -> Result<Value, String> {
        let name = name.trim().to_ascii_lowercase();
        if !(2..=32).contains(&name.len())
            || name.starts_with('-')
            || name.ends_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(t!("website.err_name"));
        }
        for domain in &domains {
            if !valid_domain_spec(domain) {
                return Err(t!("website.err_domain_format", domain = domain));
            }
        }
        let raw = self.port.get_untracked();
        let port = if raw.trim().is_empty() {
            80
        } else {
            raw.trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| t!("website.err_port"))?
        };
        let kind = self.kind.get_untracked();
        let upstream = self.upstream.get_untracked();
        if kind != "proxy" && !root.trim().starts_with('/') {
            return Err(t!("website.err_root"));
        }
        if kind == "proxy" && (!upstream.contains(':') || upstream.contains("://")) {
            return Err(t!("website.err_upstream"));
        }
        if kind == "php" && self.draft.php_fpm_value().is_empty() {
            return Err(t!("website.err_php_fpm"));
        }
        if is_runtime_kind(&kind) {
            self.draft.validate_runtime(port)?;
        }
        self.draft.validate_auth()?;
        if !self.ssl_cert.get_untracked().trim().is_empty()
            && self.draft.force_https.get_untracked()
            && port == 80
        {
            return Err(t!("website.err_force_https_port"));
        }
        Ok(json!({
            "id":self.id.unwrap_or_default(),"name":name,"domains":domains,"kind":kind,
            "root_dir":root.trim(),"upstream":upstream.trim(),"listen_port":port,
            "ssl_cert":self.ssl_cert.get_untracked().trim(),"ssl_key":self.ssl_key.get_untracked().trim(),
            "enabled":self.enabled.get_untracked(),"settings":self.draft.payload(),
        }))
    }
}

#[derive(Clone, Copy)]
pub struct WebsiteState {
    owner: Owner,
    pub items: Signal<Vec<WebsiteItem>>,
    pub nginx: Signal<NginxInfo>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub notice: Signal<Option<SharedString>>,
    pub loaded: Signal<bool>,
    editor: Signal<Option<Rc<WebsiteItem>>>,
    // 打开中的原生确认弹窗；新请求或页面离开时用它关闭旧弹窗。
    confirm_closer: Signal<Option<DialogCloser>>,
    pub busy_id: Signal<i64>,
    pub apps: Signal<BTreeMap<i64, String>>,
    pub app_busy: Signal<i64>,
    app_feedback: Signal<Option<(SharedString, Tone)>>,
    pub runtimes: Signal<RuntimeInventory>,
    pub kind_filter: Signal<String>,
    pub visible_kinds: Signal<Vec<String>>,
    pub category_settings_open: Signal<bool>,
    pub create_mode: Signal<CreateMode>,
    pub certificates: Signal<Vec<CertOption>>,
    pub templates: Signal<Vec<(String, String)>>,
    dir_picker: Signal<Option<DirPicker>>,
    dir_target: Signal<Option<Signal<String>>>,
    pub nginx_busy: Signal<bool>,
    pub search: Signal<String>,
    pub seed_index: Signal<bool>,
    editor_tab: Signal<details::Tab>,
}

impl WebsiteState {
    pub fn new() -> Self {
        let state = Self {
            owner: Owner::current(),
            items: signal(Vec::new()),
            nginx: signal(NginxInfo::default()),
            loading: signal(false),
            error: signal(None),
            notice: signal(None),
            loaded: signal(false),
            editor: signal(None),
            confirm_closer: signal_with(None, SignalEquals::Never),
            busy_id: signal(0),
            apps: signal(BTreeMap::new()),
            app_busy: signal(0),
            app_feedback: signal(None),
            runtimes: signal(RuntimeInventory::default()),
            kind_filter: signal("traditional".to_string()),
            visible_kinds: signal(WEBSITE_KINDS.iter().map(|k| (*k).to_string()).collect()),
            category_settings_open: signal(false),
            create_mode: signal(CreateMode::Site),
            certificates: signal(Vec::new()),
            templates: signal(Vec::new()),
            dir_picker: signal(None),
            dir_target: signal(None),
            nginx_busy: signal(false),
            search: signal(String::new()),
            seed_index: signal(true),
            editor_tab: signal(details::Tab::Basic),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        crate::command_ui::bridge_message_tone(state.app_feedback);
        state
    }

    fn page_busy(self) -> bool {
        self.loading.get()
            || self.busy_id.get() != 0
            || self.app_busy.get() != 0
            || self.nginx_busy.get()
    }

    fn nginx_action(self, action: &'static str) {
        if self.nginx_busy.get_untracked() {
            return;
        }
        self.nginx_busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        crate::spawn_root(self.owner, async move {
            let path = format!("/api/v1/website/nginx/{action}");
            let res: Result<Value, String> = crate::api_post_authed(&path, &json!({})).await;
            self.nginx_busy.set(false);
            match res {
                Ok(body) => {
                    let message = body["message"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| t!("website.nginx_action_ok").to_string());
                    self.notice.set(Some(SharedString::from(message)));
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn select_kind(self, kind: &'static str) {
        if self.kind_filter.get_untracked() == kind {
            return;
        }
        self.kind_filter.set(kind.to_string());
        self.notice.set(None);
        self.error.set(None);
        let _ = set_app_url_with(format!("#/website/{kind}"), HistoryBehavior::Replace);
    }

    fn load_runtimes(self) {
        crate::spawn_root(self.owner, async move {
            if let Ok(data) =
                crate::api_get_authed::<RuntimeInventory>("/api/v1/website/runtimes").await
            {
                self.runtimes.set(data);
            }
        });
    }

    fn load_certificates(self) {
        crate::spawn_root(self.owner, async move {
            if let Ok(data) = crate::api_get_authed::<CertInventory>("/api/v1/certificates").await {
                self.certificates.set(data.items);
            }
        });
    }

    fn load_templates(self) {
        crate::spawn_root(self.owner, async move {
            if let Ok(data) =
                crate::api_get_authed::<Vec<(String, String)>>("/api/v1/website/templates").await
            {
                self.templates.set(data);
            }
        });
    }

    pub(super) fn toggle_visible_kind(self, kind: &'static str) {
        let current = self.visible_kinds.get_untracked();
        let next = if let Some(index) = current.iter().position(|k| k == kind) {
            if current.len() <= 1 {
                return;
            }
            let mut list = current;
            list.remove(index);
            list
        } else {
            WEBSITE_KINDS
                .iter()
                .copied()
                .filter(|k| current.iter().any(|shown| shown == k) || *k == kind)
                .map(str::to_string)
                .collect()
        };
        if !next.contains(&self.kind_filter.get_untracked())
            && let Some(first) = next.first()
        {
            self.kind_filter.set(first.clone());
        }
        self.visible_kinds.set(next);
    }

    pub(super) fn open_dir_picker(self, target: Signal<String>) {
        let start = target.get_untracked();
        let initial = if start.trim().starts_with('/') {
            start.trim().to_string()
        } else {
            "/var/www".to_string()
        };
        let picker = DirPicker {
            path: signal(initial),
            dirs: signal(Vec::new()),
            loading: signal(false),
            error: signal(None),
        };
        self.dir_target.set(Some(target));
        self.dir_picker.set(Some(picker));
        picker.load();
    }

    pub(super) fn pick_dir(self, path: String) {
        if let Some(target) = self.dir_target.get_untracked() {
            let value = if self.create_mode.get_untracked() == CreateMode::Batch {
                format!("{}/{{name}}", path.trim_end_matches('/'))
            } else {
                path
            };
            target.set(value);
        }
        self.dir_picker.set(None);
        self.dir_target.set(None);
    }

    pub(super) fn app_action(self, id: i64, action: &'static str) {
        if self.app_busy.get_untracked() != 0 {
            return;
        }
        self.app_busy.set(id);
        self.notice.set(None);
        self.app_feedback.set(None);
        let confirmed = action != "start";
        crate::spawn_root(self.owner, async move {
            let path = format!("/api/v1/websites/{id}/app/{action}");
            let res: Result<AppStateItem, String> =
                crate::api_post_authed::<AppStateItem>(&path, &json!({})).await;
            self.app_busy.set(0);
            match res {
                Ok(item) => {
                    self.apps.update(|map| {
                        map.insert(id, item.state);
                    });
                    let key = match action {
                        "start" => "website.app_started_toast",
                        "stop" => "website.app_stopped_toast",
                        _ => "website.app_restarted_toast",
                    };
                    let message = SharedString::from(t!(key));
                    self.app_feedback
                        .set(Some((message.clone(), Tone::Success)));
                    self.notice.set(Some(message));
                }
                Err(e) if confirmed => self.error.set(Some(e.into())),
                Err(e) => self.app_feedback.set(Some((e.into(), Tone::Danger))),
            }
        });
    }

    pub fn load(self) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<WebsiteListData>("/api/v1/websites").await {
                Ok(data) => {
                    self.nginx.set(data.nginx);
                    self.items.set(data.items);
                    self.apps.set(
                        data.apps
                            .into_iter()
                            .map(|item| (item.id, item.state))
                            .collect(),
                    );
                    self.loaded.set(true);
                }
                Err(e) => self.error.set(Some(SharedString::from(e))),
            }
            self.loading.set(false);
        });
    }

    fn open_create(self) {
        self.notice.set(None);
        self.editor_tab.set(details::Tab::Basic);
        self.load_runtimes();
        let category = normalize_kind(&self.kind_filter.get_untracked());
        let kind = if category == "traditional" {
            "static"
        } else {
            category
        }
        .to_string();
        self.editor.set(Some(Rc::new(WebsiteItem {
            kind,
            ..WebsiteItem::default()
        })));
    }

    fn open_edit(self, item: Rc<WebsiteItem>) {
        self.notice.set(None);
        self.app_feedback.set(None);
        self.editor_tab.set(details::Tab::Basic);
        self.load_runtimes();
        self.editor.set(Some(item));
    }

    fn open_logs(self, item: Rc<WebsiteItem>) {
        self.notice.set(None);
        self.app_feedback.set(None);
        self.editor_tab.set(details::Tab::Logs);
        self.editor.set(Some(item));
    }

    /// 危险操作走原生 `AlertDialog`：只有明确的确认回答才会发请求。
    fn ask_confirm(self, action: ConfirmAction) {
        let (title, label, description) = confirm_text(&action);
        // 覆盖仍在屏幕上的旧确认，避免两个弹窗争同一个动作。
        if let Some(previous) = self.confirm_closer.get_untracked() {
            previous.close();
            self.confirm_closer.set(None);
        }
        let destructive = matches!(action, ConfirmAction::Delete(_) | ConfirmAction::Disable(_));
        let options = alert_dialog()
            .title(title)
            .description(description)
            .cancel("cancel", t!("common.cancel"))
            .close_on_escape(true);
        let shown = if destructive {
            options.destructive("confirm", label)
        } else {
            options.action("confirm", label)
        }
        .show();
        let Some(closer) = shown.closer() else {
            return;
        };
        self.confirm_closer.set(Some(closer));
        crate::spawn_root(self.owner, async move {
            let confirmed = shown
                .await
                .is_ok_and(|answer| answer.action.as_deref() == Some("confirm"));
            self.confirm_closer.set(None);
            if !confirmed {
                return;
            }
            match action {
                ConfirmAction::Delete(target) => self.confirm_delete(target.id),
                ConfirmAction::Disable(target) => self.toggle(target.id, false),
                ConfirmAction::Restart(target) => self.app_action(target.id, "restart"),
                ConfirmAction::Stop(target) => self.app_action(target.id, "stop"),
                ConfirmAction::Reload => self.nginx_action("reload"),
            }
        });
    }

    fn toggle(self, id: i64, enable: bool) {
        if self.busy_id.get_untracked() != 0 {
            return;
        }
        self.busy_id.set(id);
        self.notice.set(None);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            let path = format!(
                "/api/v1/websites/{id}/{}",
                if enable { "enable" } else { "disable" }
            );
            let res: Result<WebsiteItem, String> =
                crate::api_post_authed::<WebsiteItem>(&path, &json!({})).await;
            self.busy_id.set(0);
            match res {
                Ok(_) => {
                    self.notice.set(Some(SharedString::from(if enable {
                        nsh_core::t!("website.enabled_toast")
                    } else {
                        nsh_core::t!("website.disabled_toast")
                    })));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn confirm_delete(self, id: i64) {
        if self.busy_id.get_untracked() != 0 {
            return;
        }
        self.busy_id.set(id);
        self.notice.set(None);
        crate::spawn_root(self.owner, async move {
            let path = format!("/api/v1/websites/{id}");
            let res = crate::api_delete_ok_authed(&path).await;
            self.busy_id.set(0);
            match res {
                Ok(()) => {
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "website.deleted_toast"
                    ))));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn submit(self, ed: WebsiteEditor) {
        if ed.busy.get_untracked() {
            return;
        }
        if ed.id.is_none() && self.create_mode.get_untracked() == CreateMode::Batch {
            self.submit_batch(ed);
            return;
        }
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        let mut body = body;
        if ed.id.is_none() {
            body["seed_index"] = json!(self.seed_index.get_untracked());
        }
        ed.busy.set(true);
        ed.error.set(None);
        let id = ed.id;
        crate::spawn_root(self.owner, async move {
            let res: Result<WebsiteItem, String> = match id {
                Some(id) => {
                    crate::api_put_authed::<WebsiteItem>(
                        &format!("/api/v1/website/{id}/config"),
                        &body,
                    )
                    .await
                }
                None => crate::api_post_authed::<WebsiteItem>("/api/v1/websites", &body).await,
            };
            ed.busy.set(false);
            match res {
                Ok(_) => {
                    self.editor.set(None);
                    self.notice.set(Some(SharedString::from(if id.is_some() {
                        nsh_core::t!("website.updated")
                    } else {
                        nsh_core::t!("website.created")
                    })));
                    self.load();
                }
                Err(e) => ed.error.set(Some(SharedString::from(e))),
            }
        });
    }

    /// 批量建站复用同一套单站配置校验，逐行创建并通过 Toast 汇总结果。
    fn submit_batch(self, ed: WebsiteEditor) {
        let specs = match ed.batch_specs().and_then(|specs| {
            for (name, root, domain) in &specs {
                ed.payload_for(name, vec![domain.clone()], root)?;
            }
            Ok(specs)
        }) {
            Ok(specs) => specs,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        ed.busy.set(true);
        ed.error.set(None);
        let seed_index = self.seed_index.get_untracked();
        crate::spawn_root(self.owner, async move {
            let mut ok = 0usize;
            let mut failures = Vec::new();
            for (name, root, domain) in specs {
                let mut body = match ed.payload_for(&name, vec![domain.clone()], &root) {
                    Ok(body) => body,
                    Err(e) => {
                        failures.push(format!("{domain}: {e}"));
                        continue;
                    }
                };
                body["seed_index"] = json!(seed_index);
                match crate::api_post_authed::<WebsiteItem>("/api/v1/websites", &body).await {
                    Ok(_) => ok += 1,
                    Err(e) => failures.push(format!("{domain}: {e}")),
                }
            }
            ed.busy.set(false);
            let message = SharedString::from(t!(
                "website.batch_created_toast",
                ok = ok,
                failed = failures.len()
            ));
            self.notice.set(Some(message.clone()));
            if failures.is_empty() {
                self.editor.set(None);
            } else {
                ed.error.set(Some(message));
            }
            self.load();
        });
    }
}

impl Default for WebsiteState {
    fn default() -> Self {
        Self::new()
    }
}

impl DirPicker {
    fn load(self) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        let path = self.path.get_untracked();
        let owner = Owner::current();
        crate::spawn_root(owner, async move {
            let endpoint = format!(
                "/api/v1/files/list?path={}&page=1&page_size=200&sort=name&order=asc&q=&ext=&show_hidden=false",
                crate::encode_segment(&path)
            );
            match crate::api_get_authed::<DirListing>(&endpoint).await {
                Ok(listing) => {
                    let mut dirs = listing
                        .entries
                        .into_iter()
                        .filter(|e| e.kind == "dir")
                        .map(|e| (e.name, e.path))
                        .collect::<Vec<_>>();
                    dirs.sort_by(|a, b| a.0.cmp(&b.0));
                    self.dirs.set(dirs);
                }
                Err(e) => self.error.set(Some(e.into())),
            }
            self.loading.set(false);
        });
    }
}

fn parent_dir(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let (parent, _) = trimmed.rsplit_once('/')?;
    if parent.is_empty() {
        (parent != trimmed).then(|| "/".to_string())
    } else {
        Some(parent.to_string())
    }
}

fn kind_label(kind: &str) -> SharedString {
    let key = match kind {
        "traditional" => "website.kind_traditional",
        "static" => "website.kind_static",
        "php" => "website.kind_php",
        "proxy" => "website.kind_proxy",
        "node" => "website.kind_node",
        "python" => "website.kind_python",
        "go" => "website.kind_go",
        "other" => "website.kind_other",
        _ => "common.unknown",
    };
    SharedString::from(nsh_core::t!(key))
}

fn site_url(item: &WebsiteItem) -> Option<String> {
    let domain = item.domains.first()?.trim();
    if domain.is_empty() || domain.contains('*') {
        return None;
    }
    let https = !item.ssl_cert.is_empty();
    let scheme = if https { "https" } else { "http" };
    let default_port = if https { 443 } else { 80 };
    if item.listen_port == 0 || item.listen_port == default_port {
        Some(format!("{scheme}://{domain}"))
    } else {
        Some(format!("{scheme}://{domain}:{}", item.listen_port))
    }
}

fn open_files_at(path: String) {
    crate::files_ui::set_pending_path(path);
    crate::request_page(crate::Page::Files);
}

fn open_url(url: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(url, "_blank");
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = url;
    }
}

fn kind_description(kind: &str) -> SharedString {
    let key = match normalize_kind(kind) {
        "traditional" => "website.kind_desc_traditional",
        "proxy" => "website.kind_desc_proxy",
        "node" => "website.kind_desc_node",
        "python" => "website.kind_desc_python",
        "go" => "website.kind_desc_go",
        "other" => "website.kind_desc_other",
        _ => "website.kind_desc_static",
    };
    SharedString::from(nsh_core::t!(key))
}

/// 单个站点类型页签：选中态仍由 `kind_filter` 持有，按下走 `select_kind` 的切换副作用。
fn kind_tab(state: WebsiteState, kind: &'static str, count: usize) -> TabElement {
    let active = state.kind_filter;
    let label = if count > 0 {
        format!("{} ({count})", kind_label(kind))
    } else {
        kind_label(kind).to_string()
    };
    tab()
        .selected(move || active.get() == kind)
        .accessibility_label(label.clone())
        .on_press(move |_: &()| state.select_kind(kind))
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if active.get() == kind {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if active.get() == kind {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active.get() == kind {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn kind_tabs(state: WebsiteState) -> View {
    let active = state.kind_filter;
    let items = state.items;
    let visible = state.visible_kinds;
    let settings_open = state.category_settings_open;
    let settings_state = state;
    let category_settings = popover()
        .open(move || Some(settings_open.get()))
        .on_open_change(move |event: &PopoverEvent| {
            if let PopoverEvent::OpenChange(open, _) = event {
                settings_open.set(*open);
            }
        })
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(Points(6.0))
        .margin(Points(8.0))
        .trigger(button_secondary(
            t!("website.category_settings"),
            move || {
                let _ = settings_open.get();
            },
        ))
        .child(
            view()
                .w(px(236.0))
                .flex_col()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(10.0))
                .bg(move || theme().popover)
                .border_1()
                .border_color(move || theme().border)
                .child(
                    text(t!("website.category_settings_hint"))
                        .text_size(px(11.5))
                        .text_color(|| theme().muted_foreground),
                )
                .children(WEBSITE_KINDS.into_iter().map(move |kind| {
                    let st = settings_state;
                    let shown = move || visible.with(|list| list.iter().any(|k| k == kind));
                    let box_shown = shown;
                    let text_shown = shown;
                    checkbox()
                        .checked(shown)
                        .on_change(move |_: &bool| st.toggle_visible_kind(kind))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            view()
                                .w(px(16.0))
                                .h(px(16.0))
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(move || {
                                    if box_shown() {
                                        theme().primary
                                    } else {
                                        theme().input
                                    }
                                })
                                .bg(move || {
                                    if box_shown() {
                                        theme().primary
                                    } else {
                                        theme().background
                                    }
                                })
                                .child(
                                    text("✓")
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(move || theme().primary_foreground)
                                        .opacity(
                                            move || if text_shown() { 1.0_f32 } else { 0.0_f32 },
                                        ),
                                ),
                        )
                        .child(text(kind_label(kind)).text_size(px(12.5)))
                })),
        );
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(dynamic(move || {
                    let list = items.get();
                    let shown = visible.get();
                    tabs()
                        .orientation(Some(Axis::Horizontal))
                        .accessibility_label(t!("website.field_kind"))
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(
                            WEBSITE_KINDS
                                .iter()
                                .copied()
                                .filter(move |kind| shown.iter().any(|k| k == *kind))
                                .map(move |kind| {
                                    let count = list
                                        .iter()
                                        .filter(|item| normalize_kind(&item.kind) == kind)
                                        .count();
                                    kind_tab(state, kind, count)
                                }),
                        )
                }))
                .child(category_settings),
        )
        .child(dynamic(move || {
            text(kind_description(&active.get()))
                .w_full()
                .text_size(px(12.0))
                .text_color(|| theme().muted_foreground)
        }))
}

fn app_state_label(state: &str) -> SharedString {
    let key = match state {
        "active" => "website.app_state_active",
        "inactive" => "website.app_state_inactive",
        "failed" => "website.app_state_failed",
        "activating" | "deactivating" | "reloading" => "website.app_state_pending",
        "unavailable" => "website.app_state_unavailable",
        _ => "website.app_state_unknown",
    };
    SharedString::from(nsh_core::t!(key))
}

fn app_state_tone(state: &str) -> Tone {
    match state {
        "active" => Tone::Success,
        "failed" => Tone::Danger,
        "inactive" => Tone::Danger,
        "activating" | "deactivating" | "reloading" | "unavailable" => Tone::Warning,
        _ => Tone::Muted,
    }
}

fn runtime_placeholder(kind: &str) -> String {
    match kind {
        "node" => "/usr/bin/node".into(),
        "python" => "/usr/bin/python3".into(),
        "go" => "/usr/bin/go".into(),
        _ => t!("infra6_website_runtime_placeholder"),
    }
}

fn command_placeholder(kind: &str) -> &'static str {
    match kind {
        "node" => "npm start / node server.js",
        "python" => "uvicorn main:app --host 127.0.0.1 --port 3000",
        "go" => "go run .",
        "other" => "/usr/local/bin/my-service --port 3000",
        _ => "npm start",
    }
}

fn runtime_presets(kind: &str) -> Vec<(&'static str, &'static str)> {
    match kind {
        "node" => vec![
            ("npm start", "npm start"),
            ("npm run dev", "npm run dev"),
            ("node server.js", "node server.js"),
        ],
        "python" => vec![
            ("uvicorn", "uvicorn main:app --host 127.0.0.1 --port {port}"),
            ("flask", "flask run --host 127.0.0.1 --port {port}"),
            ("python3 app.py", "python3 app.py"),
        ],
        "go" => vec![("go run .", "go run ."), ("./main", "./main")],
        _ => Vec::new(),
    }
}

fn runtime_tools(state: WebsiteState, kind: &str) -> Vec<RuntimeTool> {
    let inventory = state.runtimes.get();
    match kind {
        "node" => inventory.node,
        "python" => inventory.python,
        "go" => inventory.go,
        "php" => inventory.php_fpm,
        _ => Vec::new(),
    }
}

fn text_input(label: String, placeholder: String, value: Signal<String>) -> View {
    form_cell(field_group(
        label,
        text_field(placeholder, value, move |v| value.set(v)),
        None,
    ))
}

fn text_input_hint(
    label: String,
    placeholder: String,
    value: Signal<String>,
    hint: String,
) -> View {
    form_cell(field_group(
        label,
        text_field(placeholder, value, move |v| value.set(v)),
        Some(hint),
    ))
}

pub fn website_page() -> impl IntoElement {
    let state = WebsiteState::new();
    crate::spawn_root(state.owner, async move {
        if let Some(kind) = app_url().await.as_deref().and_then(kind_from_url) {
            state.kind_filter.set(kind.to_string());
        }
    });
    state.load();
    state.load_runtimes();
    state.load_certificates();
    state.load_templates();
    page_view(state)
}

fn page_view(state: WebsiteState) -> impl IntoElement {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body_view(state)))
        .child(dynamic(move || {
            state.editor.get().map(|item| {
                let ed = WebsiteEditor::new((item.id != 0).then_some(item.as_ref()), &item.kind);
                editor_modal(state, ed)
            })
        }))
        .child(dynamic(move || {
            state
                .dir_picker
                .get()
                .map(|picker| dir_picker_modal(state, picker))
        }))
}

fn body_view(state: WebsiteState) -> View {
    let items = state.items;
    let loading = state.loading;
    let error = state.error;
    let loaded = state.loaded;
    let busy = move || state.page_busy();

    let nginx_strip = dynamic(move || {
        if !loaded.get() {
            return view();
        }
        let info = state.nginx.get();
        if info.available {
            let version = format!("Nginx {}", info.version);
            let running = info.running;
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(status_badge(version, || Tone::Info))
                .child(status_badge(
                    if running {
                        nsh_core::t!("website.nginx_running")
                    } else {
                        nsh_core::t!("website.nginx_stopped")
                    },
                    move || if running { Tone::Success } else { Tone::Danger },
                ))
        } else {
            inline_alert(
                SharedString::from(nsh_core::t!("website.nginx_missing")),
                || Tone::Warning,
            )
        }
    });

    let summary = dynamic(move || {
        let items = state.items.get();
        let enabled = items.iter().filter(|item| item.enabled).count();
        let disabled = items.len().saturating_sub(enabled);
        let waf_on = items
            .iter()
            .filter(|item| {
                item.settings
                    .as_ref()
                    .is_some_and(|settings| settings.waf.enabled)
            })
            .count();
        action_group()
            .child(status_badge(
                t!("infra3_website_total", count = items.len()),
                || Tone::Info,
            ))
            .child(status_badge(
                format!("{} {enabled}", t!("website.status_enabled")),
                move || {
                    if enabled > 0 {
                        Tone::Success
                    } else {
                        Tone::Muted
                    }
                },
            ))
            .child(status_badge(
                format!("{} {disabled}", t!("website.status_disabled")),
                move || {
                    if disabled > 0 {
                        Tone::Danger
                    } else {
                        Tone::Muted
                    }
                },
            ))
            .child(status_badge(
                format!("{} {waf_on}", t!("infra2_waf_on")),
                move || {
                    if waf_on > 0 {
                        Tone::Success
                    } else {
                        Tone::Muted
                    }
                },
            ))
    });

    let compact = computed(|| window().width.0 < 1240.0);
    let header = when(
        move || !compact.get(),
        move || {
            table_header().child(
                head_row()
                    .child(
                        table_head()
                            .w(px(200.0))
                            .flex_none()
                            .child(th(nsh_core::t!("website.col_name"))),
                    )
                    .child(
                        table_head()
                            .flex_1()
                            .min_w(px(160.0))
                            .child(th(nsh_core::t!("website.col_domains"))),
                    )
                    .child(
                        table_head()
                            .w(px(96.0))
                            .flex_none()
                            .child(th(nsh_core::t!("website.col_listen"))),
                    )
                    .child(
                        table_head()
                            .w(px(124.0))
                            .flex_none()
                            .child(th(nsh_core::t!("website.col_status"))),
                    )
                    .child(
                        table_head()
                            .w(px(380.0))
                            .flex_none()
                            .child(th(nsh_core::t!("website.col_actions"))),
                    ),
            )
        },
    );

    let rows = dynamic(move || {
        let kind = state.kind_filter.get();
        let keyword = state.search.get().trim().to_ascii_lowercase();
        let all = items.get();
        let list: Vec<WebsiteItem> = all
            .into_iter()
            .filter(|item| {
                normalize_kind(&item.kind) == kind
                    && (keyword.is_empty()
                        || item.name.to_lowercase().contains(&keyword)
                        || item
                            .domains
                            .iter()
                            .any(|d| d.to_lowercase().contains(&keyword))
                        || item.root_dir.to_lowercase().contains(&keyword))
            })
            .collect();
        if list.is_empty() {
            if loading.get() {
                return loading_state(nsh_core::t!("website.loading"));
            }
            if loaded.get() {
                if !keyword.is_empty() {
                    return empty_state(
                        nsh_core::t!("website.search_empty_title"),
                        Some(nsh_core::t!("website.search_empty_desc").to_string()),
                        Some(
                            button_secondary(t!("infra3_website_clear_search"), move || {
                                state.search.set(String::new());
                            })
                            .into_element(),
                        ),
                    );
                }
                return empty_state(
                    nsh_core::t!("website.empty_title_kind", kind = kind_label(&kind)),
                    Some(nsh_core::t!("website.empty_desc_kind").to_string()),
                    Some(
                        button_primary_state(
                            nsh_core::t!("website.create_for_kind", kind = kind_label(&kind)),
                            busy,
                            move || state.open_create(),
                        )
                        .into_element(),
                    ),
                );
            }
            return view()
                .py(px(12.0))
                .items_center()
                .child(button_secondary_state(
                    t!("common.refresh"),
                    busy,
                    move || state.load(),
                ));
        }
        let apps = state.apps.get();
        view().w_full().min_w(px(0.0)).flex_col().child(
            table_body()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .children(list.into_iter().map(|item| {
                    let app_state = apps.get(&item.id).cloned();
                    site_row(state, item, compact.get(), app_state)
                })),
        )
    });
    let table = table_panel().child(
        table()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .child(header)
            .child(rows),
    );

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(kind_tabs(state))
        .child(summary)
        .child(nginx_strip)
        .child(toolbar(
            text_field(t!("website.search_placeholder"), state.search, move |v| {
                state.search.set(v)
            })
            .w(px(210.0))
            .max_w_full(),
            action_group()
                .max_w_full()
                .child(button_secondary_state(
                    move || {
                        if state.nginx_busy.get() {
                            t!("infra4_processing")
                        } else {
                            t!("website.nginx_test_btn")
                        }
                    },
                    busy,
                    move || state.nginx_action("test"),
                ))
                .child(button_secondary_state(
                    move || {
                        if state.nginx_busy.get() {
                            t!("infra4_processing")
                        } else {
                            t!("website.nginx_reload_btn")
                        }
                    },
                    busy,
                    move || state.ask_confirm(ConfirmAction::Reload),
                ))
                .child(button_secondary_state(
                    move || {
                        if loading.get() {
                            t!("website.loading")
                        } else {
                            t!("common.refresh")
                        }
                    },
                    busy,
                    move || state.load(),
                ))
                .child(button_primary_state(
                    move || {
                        t!(
                            "website.create_for_kind",
                            kind = kind_label(&state.kind_filter.get())
                        )
                    },
                    busy,
                    move || state.open_create(),
                )),
        ))
        .child(when(
            move || error.get().is_some(),
            move || error_state(move || error.get().map(|e| e.to_string()).unwrap_or_default()),
        ))
        .child(table)
}

fn site_row(
    state: WebsiteState,
    item: WebsiteItem,
    compact: bool,
    app_state: Option<String>,
) -> impl IntoElement {
    let item = Rc::new(item);
    let id = item.id;
    let enabled = item.enabled;
    let runtime = is_runtime_kind(&item.kind);
    let edit_item = item.clone();
    let logs_item = item.clone();
    let target = Rc::new(SiteTarget {
        id,
        name: item.name.clone(),
    });
    let mut actions = action_group();
    if enabled && let Some(url) = site_url(&item) {
        actions = actions.child(button_secondary(t!("website.btn_visit"), move || {
            open_url(&url)
        }));
    }
    let site_busy = move || state.page_busy();
    actions = actions.child(button_secondary_state(
        t!("website.btn_logs"),
        site_busy,
        move || state.open_logs(logs_item.clone()),
    ));
    if !item.root_dir.is_empty() && normalize_kind(&item.kind) != "proxy" {
        let dir = item.root_dir.clone();
        actions = actions.child(button_secondary(t!("website.btn_files"), move || {
            open_files_at(dir.clone())
        }));
    }
    let toggle_label = move || {
        if state.busy_id.get() == id {
            t!("infra4_processing")
        } else if enabled {
            t!("website.btn_disable")
        } else {
            t!("website.btn_enable")
        }
    };
    if enabled {
        let disable_target = target.clone();
        actions = actions.child(button_danger_outline(toggle_label, site_busy, move || {
            state.ask_confirm(ConfirmAction::Disable(disable_target.clone()));
        }));
    } else {
        actions = actions.child(button_secondary_state(toggle_label, site_busy, move || {
            state.toggle(id, true);
        }));
    }
    if runtime && enabled {
        let restart_target = target.clone();
        actions = actions.child(button_secondary_state(
            move || {
                if state.app_busy.get() == id {
                    t!("infra4_processing")
                } else {
                    t!("website.app_restart")
                }
            },
            site_busy,
            move || state.ask_confirm(ConfirmAction::Restart(restart_target.clone())),
        ));
    }
    let actions = actions
        .child(button_secondary_state(
            t!("website.btn_edit"),
            site_busy,
            move || state.open_edit(edit_item.clone()),
        ))
        .child(button_danger_outline(
            t!("website.btn_delete"),
            site_busy,
            move || state.ask_confirm(ConfirmAction::Delete(target.clone())),
        ));
    let status = status_badge(
        if enabled {
            t!("website.status_enabled")
        } else {
            t!("website.status_disabled")
        },
        move || if enabled { Tone::Success } else { Tone::Danger },
    );
    let app_badge = (app_state.is_some() || (runtime && enabled)).then(|| {
        let state = app_state.as_deref().unwrap_or("unknown");
        let tone = app_state_tone(state);
        status_badge(app_state_label(state), move || tone)
    });
    let domains = item.domains.join(", ");
    let root_hint = match item.kind.as_str() {
        "proxy" => format!("→ {}", item.upstream),
        kind if is_runtime_kind(kind) => format!(
            "{} → 127.0.0.1:{}",
            item.root_dir,
            item.settings
                .as_ref()
                .map(|s| s.app.port)
                .unwrap_or_default()
        ),
        _ => item.root_dir.clone(),
    };
    let location = if item.kind == "proxy" {
        copyable(
            td_muted(root_hint),
            t!("website.field_upstream"),
            item.upstream.clone(),
        )
    } else {
        copyable(
            td_muted(root_hint),
            t!("website.field_root"),
            item.root_dir.clone(),
        )
    };
    let domains_display = if domains.is_empty() {
        "—"
    } else {
        domains.as_str()
    };
    let known_kind = is_traditional_kind(&item.kind) || WEBSITE_KINDS.contains(&item.kind.as_str());
    let kind_badge = status_badge(site_kind_label(&item), move || {
        if known_kind { Tone::Info } else { Tone::Muted }
    });
    let waf_badge = item
        .settings
        .as_ref()
        .is_some_and(|settings| settings.waf.enabled)
        .then(|| status_badge(t!("infra2_waf_on"), || Tone::Success));
    if compact {
        let mut badges = action_group().child(status).child(kind_badge);
        if let Some(badge) = app_badge {
            badges = badges.child(badge);
        }
        if let Some(badge) = waf_badge {
            badges = badges.child(badge);
        }
        let domains_line = format!("{} · :{}", domains_display, item.listen_port);
        return data_row()
            .flex_col()
            .items_start()
            .gap(px(6.0))
            .child(
                action_group()
                    .child(with_tip(td(item.name.clone()), item.name.clone()))
                    .child(badges),
            )
            .child(copyable(
                td_muted(domains_line),
                t!("website.col_domains"),
                domains,
            ))
            .child(location)
            .child(actions);
    }
    let name_col = table_cell()
        .w(px(200.0))
        .flex_none()
        .flex_col()
        .gap(px(2.0))
        .child(with_tip(td(item.name.clone()), item.name.clone()))
        .child(location);
    let mut status_col = table_cell()
        .w(px(124.0))
        .flex_none()
        .flex_col()
        .gap(px(4.0))
        .child(status)
        .child(kind_badge);
    if let Some(badge) = app_badge {
        status_col = status_col.child(badge);
    }
    if let Some(badge) = waf_badge {
        status_col = status_col.child(badge);
    }

    data_row()
        .child(name_col)
        .child(table_cell().flex_1().min_w(px(160.0)).child(copyable(
            td(domains_display.to_string()),
            t!("website.col_domains"),
            domains,
        )))
        .child(
            table_cell()
                .w(px(96.0))
                .flex_none()
                .child(td(format!(":{}", item.listen_port))),
        )
        .child(status_col)
        .child(table_cell().w(px(380.0)).flex_none().child(actions))
}

fn editor_modal(state: WebsiteState, ed: WebsiteEditor) -> impl IntoElement {
    let busy = ed.busy;
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !busy.get_untracked() {
            state.editor.set(None);
        }
    });
    let cancel_btn = on_close.clone();
    let kind = site_kind_from_parts(&ed.kind.get_untracked(), &ed.draft.php_fpm_value());
    let title = if ed.id.is_some() {
        t!(
            "website.editor_edit_title",
            kind = kind,
            name = ed.name.get_untracked()
        )
        .to_string()
    } else {
        t!("website.editor_create_title", kind = kind).to_string()
    };
    let (badge_label, badge_tone) = if ed.id.is_some() {
        (t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (t!("dlginfra_badge_create"), Tone::Info)
    };

    let footer = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(dynamic(move || ed.error.get().map(error_state)))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary_state(
                    t!("common.cancel"),
                    move || busy.get(),
                    move || cancel_btn(),
                ))
                .child(button_primary_state(
                    move || {
                        if busy.get() {
                            t!("website.saving")
                        } else if ed.id.is_some() {
                            t!("website.btn_save")
                        } else if state.create_mode.get() == CreateMode::Batch {
                            t!("website.create_mode_batch")
                        } else {
                            t!("website.btn_create")
                        }
                    },
                    move || busy.get(),
                    move || state.submit(ed),
                )),
        );
    modal_frame(
        ModalFrame::new(
            title,
            820.0,
            on_close,
            details::editor_tabs(state, ed, state.editor_tab.get_untracked()),
        )
        .badge(badge_label, badge_tone)
        .subtitle(t!("website.editor_hint"))
        .footer(footer),
    )
}

fn creation_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> TabElement {
    tab()
        .selected(selected)
        .accessibility_label(label.clone())
        .on_press(move |_: &()| on_press())
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if selected() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

/// 根目录输入与原生目录选择器：批量建站时改为根目录模板，均来自文件模块浏览结果。
fn root_dir_field(state: WebsiteState, ed: WebsiteEditor, label: String) -> View {
    let batch = move || ed.id.is_none() && state.create_mode.get() == CreateMode::Batch;
    form_cell(field_group(
        label,
        view()
            .w_full()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(dynamic(move || {
                if batch() {
                    text_field("/var/www/{name}".into(), ed.batch_root, move |v| {
                        ed.batch_root.set(v)
                    })
                } else {
                    text_field(
                        t!("website.field_root_placeholder"),
                        ed.root_dir,
                        move |v| ed.root_dir.set(v),
                    )
                }
            }))
            .child(button_secondary_state(
                t!("website.dir_picker"),
                move || ed.busy.get(),
                move || {
                    if batch() {
                        state.open_dir_picker(ed.batch_root)
                    } else {
                        state.open_dir_picker(ed.root_dir)
                    }
                },
            )),
        None,
    ))
}

/// 从证书中心已签发证书中选择 PEM 路径；私钥路径仍需确认后填写。
fn certificate_select(state: WebsiteState, ed: WebsiteEditor) -> impl IntoElement {
    let certificates = state.certificates;
    dynamic(move || {
        let mut items = vec![SelectItem::new(String::new(), t!("website.no_certificate"))];
        items.extend(
            certificates
                .get()
                .into_iter()
                .filter(|c| c.has_key && !c.path.is_empty())
                .map(|cert| {
                    let title = if cert.primary_domain.is_empty() {
                        cert.name.clone()
                    } else {
                        format!("{} · {}", cert.name, cert.primary_domain)
                    };
                    SelectItem::new(cert.path.clone(), title)
                }),
        );
        let titles = items.clone();
        field_group(
            t!("website.select_certificate"),
            select()
                .w_full()
                .accessibility_label(t!("website.select_certificate"))
                .items(items)
                .trigger(
                    view()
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
                        .child(td(move || {
                            let current = ed.ssl_cert.get();
                            if current.trim().is_empty() {
                                SharedString::from(t!("website.no_certificate"))
                            } else {
                                titles
                                    .iter()
                                    .find(|item| item.value.as_ref() == current.as_str())
                                    .map(|item| item.title.clone())
                                    .unwrap_or_else(|| SharedString::from(current))
                            }
                        }))
                        .child(crate::icons::ui_icon(crate::icons::Icon::ChevronDown, 15.0)),
                )
                .app_class("disabled:opacity-50")
                .popup_class("rounded-md border border-border bg-card p-1")
                .item_class(
                    "rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted",
                )
                .disabled(move || ed.busy.get())
                .value(move || ed.ssl_cert.get())
                .on_change(move |selected: &Option<SharedString>| {
                    if let Some(path) = selected {
                        ed.ssl_cert.set(path.to_string());
                    }
                }),
            Some(t!("website.select_certificate_hint")),
        )
    })
}

fn dir_picker_modal(state: WebsiteState, picker: DirPicker) -> impl IntoElement {
    let path = picker.path;
    let current = path.get_untracked();
    let on_close: Rc<dyn Fn()> = Rc::new(move || state.dir_picker.set(None));
    let cancel = on_close.clone();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(toolbar(
            copyable(
                crate::ui_layout::td_mono(current.clone()),
                t!("website.dir_picker_title"),
                current.clone(),
            ),
            action_group().child(dynamic(move || {
                parent_dir(&path.get()).map(|parent| {
                    button_secondary(t!("website.dir_up"), move || {
                        path.set(parent.clone());
                        picker.load();
                    })
                })
            })),
        ))
        .child(inline_alert(t!("website.dir_picker_hint"), || Tone::Info))
        .child(dynamic(move || {
            if picker.loading.get() {
                return loading_state(t!("website.loading"));
            }
            if let Some(error) = picker.error.get() {
                return error_state(error);
            }
            let dirs = picker.dirs.get();
            if dirs.is_empty() {
                return empty_state(t!("website.dir_empty"), None, None);
            }
            view()
                .w_full()
                .flex_col()
                .gap(px(4.0))
                .children(dirs.into_iter().map(|(name, dir)| {
                    let go = dir.clone();
                    button_secondary(name, move || {
                        path.set(go.clone());
                        picker.load();
                    })
                }))
        }));
    modal_frame(
        ModalFrame::new(t!("website.dir_picker_title"), 560.0, on_close, body).footer(
            view()
                .w_full()
                .flex_row()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary(t!("common.cancel"), move || cancel()))
                .child(button_secondary_state(
                    t!("website.dir_picker"),
                    move || picker.loading.get(),
                    move || state.pick_dir(path.get_untracked()),
                )),
        ),
    )
}

fn basic_tab(state: WebsiteState, ed: WebsiteEditor) -> View {
    let draft = ed.draft;
    let mode = state.create_mode;
    let is_create = ed.id.is_none();
    let mut form = view().w_full().min_w(px(0.0)).flex_col().gap(px(12.0));

    if is_create {
        form = form.child(
            tabs()
                .orientation(Some(Axis::Horizontal))
                .accessibility_label(t!("website.create_mode_site"))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(creation_tab(
                    t!("website.create_mode_site"),
                    move || mode.get() == CreateMode::Site,
                    move || mode.set(CreateMode::Site),
                ))
                .child(creation_tab(
                    t!("website.create_mode_batch"),
                    move || mode.get() == CreateMode::Batch,
                    move || mode.set(CreateMode::Batch),
                )),
        );
    }

    form = form
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("website.field_kind"))
                        .text_size(px(12.0))
                        .text_color(|| theme().muted_foreground),
                )
                .child(status_badge(
                    move || site_kind_from_parts(&ed.kind.get(), &draft.php_fpm_value()),
                    || Tone::Info,
                ))
                .child(
                    text(move || kind_description(&ed.kind.get()))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .text_color(|| theme().muted_foreground),
                ),
        )
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("website.field_name"),
                    text_field(t!("website.field_name_placeholder"), ed.name, move |v| {
                        ed.name.set(v)
                    })
                    .readonly(move || ed.busy.get())
                    .on_submit(move |_: &str| state.submit(ed)),
                    None,
                )))
                .child(text_input(
                    t!("website.field_port"),
                    t!("website.field_port_placeholder"),
                    ed.port,
                )),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    text(t!("website.field_domains"))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(info_hover(
                    status_badge(t!("website.domain_format_details"), || Tone::Info),
                    view()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            text(t!("website.domain_format_details"))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(text("example.com").text_size(px(11.5)))
                        .child(text("*.example.com").text_size(px(11.5)))
                        .child(text("www.example.com:88").text_size(px(11.5)))
                        .child(text("[2001:db8::1]:88").text_size(px(11.5)))
                        .child(text("192.168.1.10").text_size(px(11.5))),
                )),
        )
        .child(
            text_field(
                t!("website.field_domains_placeholder"),
                ed.domains,
                move |v| ed.domains.set(v),
            )
            .multiline(true)
            .h(px(72.0))
            .readonly(move || ed.busy.get())
            .on_submit(move |_: &str| state.submit(ed)),
        )
        .child(
            text(move || {
                if mode.get() == CreateMode::Batch {
                    t!("website.batch_domain_hint")
                } else {
                    t!("website.field_domains_hint")
                }
            })
            .w_full()
            .text_size(px(11.0))
            .text_color(|| theme().muted_foreground),
        );

    if is_create {
        let kinds = ["static", "php", "node", "python", "go", "other", "proxy"];
        let items = kinds
            .iter()
            .map(|k| SelectItem::new((*k).to_string(), kind_label(k).to_string()))
            .collect::<Vec<_>>();
        let st_kind = state;
        let draft_kind = draft;
        form = form.child(crate::ui::choice_field(
            t!("website.field_kind"),
            ed.kind,
            items,
            move || ed.busy.get(),
            move |selected: String| {
                if selected == "php"
                    && draft_kind.php_fpm_value().is_empty()
                    && let Some(first) = runtime_tools(st_kind, "php").into_iter().next()
                {
                    draft_kind.php_fpm.set(first.value);
                }
            },
        ));
        let templates = state.templates;
        let draft_tpl = draft;
        form = form.child(when(
            move || !templates.get().is_empty(),
            move || {
                let list = templates.get();
                field_group(
                    t!("website.template"),
                    chip_group().children(list.into_iter().map(|(key, rule)| {
                        let rule_value = rule;
                        let key_cmp = key.clone();
                        let key_set = key.clone();
                        pick_chip(
                            key.clone(),
                            move || draft_tpl.template.get() == key_cmp,
                            move || {
                                draft_tpl.template.set(key_set.clone());
                                draft_tpl.rewrite.set(rule_value.clone());
                            },
                        )
                    })),
                    Some(t!("website.template_add_hint")),
                )
            },
        ));
    }

    form = form.child(when(
        move || is_create && mode.get() == CreateMode::Batch,
        move || inline_alert(t!("website.batch_root_hint"), || Tone::Info),
    ));

    form = form.child(dynamic(move || match ed.kind.get().as_str() {
        "proxy" => view().child(text_input(
            t!("website.field_upstream"),
            t!("website.field_upstream_placeholder"),
            ed.upstream,
        )),
        "static" => view().child(root_dir_field(state, ed, t!("website.field_root"))),
        "php" => {
            let options = runtime_tools(state, "php");
            let mut col = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(root_dir_field(state, ed, t!("website.field_root")));
            if !options.is_empty() {
                col = col.child(field_group(
                    t!("website.php_fpm_detected"),
                    chip_group().children(options.into_iter().map(|option| {
                        let active_value = option.value.clone();
                        let set_value = option.value;
                        pick_chip(
                            option.label,
                            move || draft.php_fpm.get() == active_value,
                            move || draft.php_fpm.set(set_value.clone()),
                        )
                    })),
                    Some(t!("website.php_version_hint")),
                ));
            }
            let presets = [
                ("PHP 8.3", "unix:/run/php/php8.3-fpm.sock"),
                ("PHP 8.2", "unix:/run/php/php8.2-fpm.sock"),
                ("PHP 8.1", "unix:/run/php/php8.1-fpm.sock"),
                ("PHP 7.4", "unix:/run/php/php7.4-fpm.sock"),
            ];
            col = col
                .child(field_group(
                    t!("website.php_version_presets"),
                    chip_group().children(presets.into_iter().map(move |(label, value)| {
                        pick_chip(
                            label.to_string(),
                            move || draft.php_fpm.get() == value,
                            move || draft.php_fpm.set(value.into()),
                        )
                    })),
                    Some(t!("website.php_version_preset_hint")),
                ))
                .child(field_group(
                    t!("website.field_php_fpm"),
                    text_field(
                        "unix:/run/php/php8.3-fpm.sock".into(),
                        draft.php_fpm,
                        move |v| draft.php_fpm.set(v),
                    ),
                    Some(t!("website.field_php_fpm_hint")),
                ));
            col
        }
        kind if is_runtime_kind(kind) => {
            let tools = runtime_tools(state, kind);
            let presets = runtime_presets(kind);
            let mut col = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(
                    form_grid()
                        .child(root_dir_field(state, ed, t!("website.field_project_dir")))
                        .child(text_input_hint(
                            t!("website.field_app_port"),
                            "3000".into(),
                            draft.app_port,
                            t!("website.field_app_port_hint"),
                        )),
                );
            if !tools.is_empty() {
                col = col.child(field_group(
                    t!("website.runtime_detected"),
                    chip_group().children(tools.into_iter().map(|tool| {
                        let active_value = tool.value.clone();
                        let set_value = tool.value;
                        pick_chip(
                            tool.label,
                            move || draft.app_runtime.get() == active_value,
                            move || draft.app_runtime.set(set_value.clone()),
                        )
                    })),
                    None,
                ));
            }
            col = col
                .child(text_input_hint(
                    t!("website.field_app_runtime"),
                    runtime_placeholder(kind),
                    draft.app_runtime,
                    t!("website.field_app_runtime_hint"),
                ))
                .child(field_group(
                    t!("website.field_app_command"),
                    text_field(
                        command_placeholder(kind).into(),
                        draft.app_command,
                        move |v| draft.app_command.set(v),
                    )
                    .multiline(true)
                    .h(px(64.0)),
                    Some(t!("website.field_app_command_hint")),
                ));
            if !presets.is_empty() {
                let port = draft.app_port.get_untracked();
                let port = if port.trim().is_empty() {
                    "3000".to_string()
                } else {
                    port.trim().to_string()
                };
                col = col.child(field_group(
                    t!("website.app_presets"),
                    chip_group().children(presets.into_iter().map(move |(label, template)| {
                        let command = template.replace("{port}", &port);
                        button_secondary(label.to_string(), move || {
                            draft.app_command.set(command.clone())
                        })
                    })),
                    None,
                ));
            }
            col.child(field_group(
                t!("website.field_app_env"),
                text_field("NODE_ENV=production".into(), draft.app_env, move |v| {
                    draft.app_env.set(v)
                })
                .multiline(true)
                .h(px(84.0)),
                Some(t!("website.field_app_env_hint")),
            ))
            .child(chip_group().child(toggle_chip(
                t!("website.field_app_auto_restart"),
                move || draft.app_auto_restart.get(),
                move |on: bool| draft.app_auto_restart.set(on),
            )))
        }
        _ => view(),
    }));

    form = form
        .child(inline_alert(t!("website.ftp_db_hint"), || Tone::Info))
        .child(
            action_group()
                .child(button_secondary(t!("website.btn_manage_ftp"), || {
                    crate::request_page(crate::Page::Ftp);
                }))
                .child(button_secondary(t!("website.btn_manage_database"), || {
                    crate::request_page(crate::Page::Database);
                })),
        )
        .child(when(
            move || is_create && is_traditional_kind(&ed.kind.get()),
            move || {
                chip_group().child(toggle_chip(
                    t!("website.seed_index"),
                    move || state.seed_index.get(),
                    move |on: bool| state.seed_index.set(on),
                ))
            },
        ))
        .child(chip_group().child(toggle_chip(
            t!("website.field_enabled"),
            move || ed.enabled.get(),
            move |on: bool| ed.enabled.set(on),
        )));
    form
}

/// 危险操作确认的标题、确认按钮与说明。
fn confirm_text(action: &ConfirmAction) -> (String, String, String) {
    match action {
        ConfirmAction::Delete(target) => (
            t!("website.delete_title"),
            t!("website.btn_confirm_delete"),
            t!("website.delete_desc", name = target.name),
        ),
        ConfirmAction::Disable(target) => (
            t!("website.btn_disable"),
            t!("website.btn_disable"),
            t!("infra5_website_disable_scope", name = target.name),
        ),
        ConfirmAction::Restart(target) => (
            t!("website.app_restart"),
            t!("website.app_restart"),
            t!("infra5_website_restart_scope", name = target.name),
        ),
        ConfirmAction::Stop(target) => (
            t!("website.app_stop"),
            t!("website.app_stop"),
            t!("infra5_website_stop_scope", name = target.name),
        ),
        ConfirmAction::Reload => (
            t!("website.nginx_reload_btn"),
            t!("website.nginx_reload_btn"),
            t!("infra5_website_reload_scope"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[component]
    fn WebsiteSurface() -> impl IntoElement {
        let state = WebsiteState::new();
        state.items.set(vec![
            WebsiteItem {
                id: 7,
                name: "demo".into(),
                domains: vec!["demo.test".into()],
                root_dir: "/srv/www".into(),
                listen_port: 80,
                kind: "static".into(),
                ..WebsiteItem::default()
            },
            WebsiteItem {
                id: 8,
                name: "api".into(),
                domains: vec!["api.test".into()],
                root_dir: "/srv/api".into(),
                listen_port: 80,
                kind: "node".into(),
                enabled: true,
                settings: Some(
                    serde_json::from_value(json!({
                        "app":{"runtime":"node","command":"npm start","port":3000,"env":"","auto_restart":true}
                    }))
                    .unwrap(),
                ),
                ..WebsiteItem::default()
            },
        ]);
        state.apps.set(BTreeMap::from([(8, "active".to_string())]));
        page_view(state)
    }

    #[test]
    fn detail_tabs_and_rule_controls_work_at_both_widths() {
        for width in [390.0, 1366.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<WebsiteSurface>(|| ()));
            let mut mounted = core.commit().unwrap().items;
            for (button, expected) in [
                ("website.kind_node", "website.kind_desc_node"),
                ("website.btn_edit", "website.field_domains"),
                ("website.tab_ssl", "website.field_ssl_cert"),
                ("website.app_tab", "website.app_restart"),
                ("website.rewrite", "website.rewrite_rule"),
                ("website.tab_proxy", "website.proxy_add"),
                ("website.proxy_add", "website.host"),
                ("website.redirect_add", "302"),
                ("website.logs", "website.access_switch"),
                ("website.tab_security", "website.opt_gzip"),
                ("website.tab_dir_auth", "website.auth_enable"),
                ("website.auth_enable", "website.auth_username"),
                ("website.basic", "website.field_name"),
            ] {
                let mut node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Text { id, text, .. } if text.text.contains(button) => Some(*id),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {button} at {width}"));
                while !core.listens(node, EventKind::Press) {
                    node = mounted
                        .iter()
                        .rev()
                        .find_map(|item| match item {
                            MountItem::Insert { parent, child, .. } if *child == node => {
                                Some(*parent)
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("no parent for {button} at {width}"));
                }
                core.component_event(node, EventKind::Press, &EventPayload::None);
                let changes = core
                    .commit()
                    .unwrap_or_else(|| panic!("no changes after {button} at {width}"))
                    .items;
                assert!(changes.iter().any(|item|matches!(item,MountItem::Text{text,..} if text.text.contains(expected))),"{button} -> {expected} at {width}");
                if button == "website.rewrite" {
                    for label in ["website.deny_code", "website.protect"] {
                        assert!(
                            changes.iter().any(|item| matches!(
                                item,
                                MountItem::Text { text, .. } if text.text.contains(label)
                            )),
                            "{label} at {width}"
                        );
                    }
                }
                if button == "website.tab_dir_auth" {
                    for label in [
                        "website.access_title",
                        "website.access_allow",
                        "website.access_deny",
                        "website.access_hint",
                    ] {
                        assert!(
                            changes.iter().any(|item| matches!(
                                item,
                                MountItem::Text { text, .. } if text.text.contains(label)
                            )),
                            "{label} at {width}"
                        );
                    }
                }
                mounted.extend(changes);
            }
        }
    }

    #[test]
    fn waf_self_test_card_and_blocked_badge_render_in_tall_modal() {
        let size = Size::new(Points(1366.0), Points(3200.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<WebsiteSurface>(|| ()));
        let mut mounted = core.commit().unwrap().items;
        for (button, labels) in [
            ("website.btn_edit", vec!["website.basic"]),
            (
                "website.tab_security",
                vec![
                    "website.waf_title",
                    "website.waf_test_title",
                    "website.waf_test_method",
                    "website.waf_test_uri",
                    "website.waf_test_query",
                    "website.waf_test_ua",
                    "website.waf_test_btn",
                ],
            ),
            ("website.logs", vec!["website.waf_blocked_hits"]),
        ] {
            let mut node = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.contains(button) => Some(*id),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {button}"));
            while !core.listens(node, EventKind::Press) {
                node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("no parent for {button}"));
            }
            core.component_event(node, EventKind::Press, &EventPayload::None);
            let changes = core.commit().unwrap().items;
            for label in labels {
                assert!(
                    changes.iter().any(|item| matches!(
                        item,
                        MountItem::Text { text, .. } if text.text.contains(label)
                    )),
                    "{label} after {button}"
                );
            }
            mounted.extend(changes);
        }
    }

    #[test]
    fn runtime_payload_validation_matches_server_contract() {
        crate::with_page_owner(|| {
            let item = WebsiteItem {
                id: 9,
                name: "api".into(),
                domains: vec!["api.test".into()],
                kind: "node".into(),
                root_dir: "/srv/api".into(),
                listen_port: 80,
                enabled: true,
                ..WebsiteItem::default()
            };
            let ed = WebsiteEditor::new(Some(&item), "node");
            assert!(ed.payload().is_err(), "command required");
            ed.draft.app_command.set("npm start".into());
            ed.draft.app_port.set("80".into());
            assert!(
                ed.payload().is_err(),
                "app port must differ from listen port"
            );
            ed.draft.app_port.set("3000".into());
            let body = ed.payload().unwrap();
            assert_eq!(body["kind"], "node");
            assert_eq!(body["settings"]["app"]["command"], "npm start");
            assert_eq!(body["settings"]["app"]["port"], 3000);
            ed.draft.app_env.set("BAD LINE".into());
            assert!(ed.payload().is_err(), "env must be KEY=VALUE");
            ed.draft.app_env.set("NODE_ENV=production".into());
            assert!(ed.payload().is_ok());
            ed.kind.set("php".into());
            assert!(ed.payload().is_err(), "php requires php_fpm");
            ed.draft.php_fpm.set("unix:/run/php/php8.3-fpm.sock".into());
            assert!(ed.payload().is_ok());
            ed.kind.set("proxy".into());
            assert!(ed.payload().is_err(), "proxy requires upstream");
            ed.upstream.set("127.0.0.1:8080".into());
            assert!(ed.payload().is_ok());
            let kind = kind_label("node");
            assert_eq!(
                kind.to_string(),
                nsh_core::t!("website.kind_node").to_string()
            );
        });
    }

    #[test]
    fn site_url_respects_scheme_port_and_wildcards() {
        let base = WebsiteItem {
            domains: vec!["blog.test".into()],
            listen_port: 80,
            ..WebsiteItem::default()
        };
        assert_eq!(site_url(&base).as_deref(), Some("http://blog.test"));
        assert_eq!(
            site_url(&WebsiteItem {
                listen_port: 18100,
                ..base.clone()
            })
            .as_deref(),
            Some("http://blog.test:18100")
        );
        assert_eq!(
            site_url(&WebsiteItem {
                ssl_cert: "/etc/ssl/fullchain.pem".into(),
                listen_port: 443,
                ..base.clone()
            })
            .as_deref(),
            Some("https://blog.test")
        );
        assert_eq!(
            site_url(&WebsiteItem {
                domains: vec!["*.test".into()],
                ..base
            }),
            None
        );
    }

    #[test]
    fn kind_routes_and_create_defaults_are_scoped_per_category() {
        assert_eq!(
            php_version_from_fpm("unix:/run/php/php8.3-fpm.sock"),
            Some("8.3".into())
        );
        assert_eq!(php_version_from_fpm("unix:/run/php/php-fpm.sock"), None);
        assert_eq!(kind_from_url("#/website/traditional"), Some("traditional"));
        assert_eq!(kind_from_url("#/website/static"), Some("traditional"));
        assert_eq!(kind_from_url("#/website/php"), Some("traditional"));
        assert_eq!(kind_from_url("#/website/python"), Some("python"));
        assert_eq!(kind_from_url("#/website/proxy"), Some("proxy"));
        assert_eq!(kind_from_url("#/website/all"), None);
        assert_eq!(kind_from_url("#/overview"), None);
        crate::with_page_owner(|| {
            let state = WebsiteState::new();
            state.items.set(vec![
                WebsiteItem {
                    id: 1,
                    name: "site".into(),
                    kind: "static".into(),
                    ..WebsiteItem::default()
                },
                WebsiteItem {
                    id: 2,
                    name: "api".into(),
                    kind: "node".into(),
                    ..WebsiteItem::default()
                },
            ]);
            state.kind_filter.set("traditional".into());
            state.open_create();
            let item = state.editor.get_untracked().unwrap();
            assert_eq!(item.kind, "static");
            let ed = WebsiteEditor::new(None, &item.kind);
            assert_eq!(ed.kind.get_untracked(), "static");
            ed.kind.set("php".into());
            assert!(ed.payload().is_err(), "php requires php_fpm");
            ed.name.set("blog".into());
            ed.domains.set("blog.test".into());
            ed.root_dir.set("/srv/blog".into());
            ed.draft.php_fpm.set("unix:/run/php/php8.3-fpm.sock".into());
            let body = ed.payload().unwrap();
            assert_eq!(body["kind"], "php");
            assert_eq!(body["settings"]["php_fpm"], "unix:/run/php/php8.3-fpm.sock");

            state.kind_filter.set("python".into());
            state.open_create();
            let item = state.editor.get_untracked().unwrap();
            assert_eq!(item.kind, "python");
            let ed = WebsiteEditor::new(None, &item.kind);
            assert_eq!(ed.kind.get_untracked(), "python");
            let body = ed.payload();
            assert!(body.is_err(), "python needs command and app port");
            ed.name.set("worker".into());
            ed.domains.set("worker.test".into());
            ed.root_dir.set("/srv/worker".into());
            ed.draft.app_command.set("uvicorn main:app".into());
            ed.draft.app_port.set("8000".into());
            let body = ed.payload().unwrap();
            assert_eq!(body["kind"], "python");
            assert_eq!(body["settings"]["app"]["port"], 8000);
        });
    }

    #[test]
    fn auth_payload_is_write_only_and_validated() {
        crate::with_page_owner(|| {
            let item = WebsiteItem {
                id: 12,
                name: "secure".into(),
                domains: vec!["secure.test".into()],
                kind: "static".into(),
                root_dir: "/srv/secure".into(),
                listen_port: 80,
                enabled: true,
                settings: Some(
                    serde_json::from_value(json!({
                        "auth":{"enabled":true,"username":"webmaster","password_hash":"$apr1$abcdefgh$7baUNtevkba5QtA8nxLi2/"}
                    }))
                    .unwrap(),
                ),
                ..WebsiteItem::default()
            };
            let ed = WebsiteEditor::new(Some(&item), "static");
            let body = ed.payload().unwrap();
            assert_eq!(
                body["settings"]["auth"],
                json!({
                    "enabled":true,"username":"webmaster","password":""
                })
            );
            assert!(body["settings"]["auth"].get("password_hash").is_none());
            ed.draft.auth_password.set("1234".into());
            assert!(ed.payload().is_err(), "short password rejected");
            ed.draft.auth_password.set("long-enough-pass".into());
            assert_eq!(
                ed.payload().unwrap()["settings"]["auth"]["password"],
                "long-enough-pass"
            );
            ed.draft.auth_username.set(String::new());
            assert!(ed.payload().is_err(), "username required");
        });
    }

    #[test]
    fn domain_formats_and_batch_specs_cover_bt_panel_cases() {
        for valid in [
            "example.com",
            "*.example.com",
            "www.example.com:88",
            "[2001:db8::1]:88",
            "192.168.1.10",
            "[2001:db8::1]",
        ] {
            assert!(valid_domain_spec(valid), "should accept {valid}");
        }
        for invalid in [
            "not a domain",
            "sub.*.example.com",
            "*example.com",
            "example.com:0",
            "example.com:99999",
            "2001:db8::1",
            "[2001:db8::1]bad",
            "-bad.example.com",
            "localhost",
        ] {
            assert!(!valid_domain_spec(invalid), "should reject {invalid}");
        }
        crate::with_page_owner(|| {
            let ed = WebsiteEditor::new(None, "static");
            ed.domains.set(
                "blog.example.com\nshop.example.com:88\n*.wild.example.com\nshop.example.com"
                    .into(),
            );
            let specs = ed.batch_specs().unwrap();
            assert_eq!(specs.len(), 4);
            assert_eq!(
                specs[0],
                (
                    "blog".into(),
                    "/var/www/blog".into(),
                    "blog.example.com".into()
                )
            );
            assert_eq!(
                specs[1],
                (
                    "shop".into(),
                    "/var/www/shop".into(),
                    "shop.example.com:88".into()
                )
            );
            assert_eq!(
                specs[2],
                (
                    "wild".into(),
                    "/var/www/wild".into(),
                    "*.wild.example.com".into()
                )
            );
            assert_eq!(specs[3].0, "shop-2");
            ed.batch_root.set("/srv/sites/{name}".into());
            assert_eq!(ed.batch_specs().unwrap()[0].1, "/srv/sites/blog");
            ed.domains.set("blog.example.com\nbad..domain".into());
            assert!(ed.batch_specs().is_err());
            ed.domains.set("blog.example.com".into());
            ed.batch_root.set("relative/{name}".into());
            assert!(ed.batch_specs().is_err());
        });
    }
}
