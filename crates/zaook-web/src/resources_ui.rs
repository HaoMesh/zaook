//! Local inventory, activity reports, and remote SSH servers share one page;
//! only load the visible tab.
use std::{collections::BTreeSet, rc::Rc};

use nsh_base::{checkbox, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    hub_ui::{muted_text, paragraph, stamp},
    icons::{Icon, ui_icon},
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
        field_group, filter_chip, icon_button, icon_button_danger, inline_alert, kv_row,
        modal_frame, status_badge, text_field,
    },
    ui_layout::{
        PAGE_GAP, SECTION_GAP, action_group, chip_group, empty_state, error_state, form_cell,
        form_grid, loading_state, page_shell, pagination_bar, section, table_head, table_panel,
        table_row, td, td_mono, td_muted, th, toolbar,
    },
};

const API: &str = "/api/v1/health-center";
const SERVERS_API: &str = "/api/v1/servers";
const PAGE_SIZE: usize = 24;
const MAX_KEY_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Inventory,
    Report,
    Servers,
}

impl Tab {
    fn is_inventory(self) -> bool {
        self == Self::Inventory
    }

    fn is_report(self) -> bool {
        self == Self::Report
    }

    fn is_servers(self) -> bool {
        self == Self::Servers
    }
}

#[derive(Deserialize, PartialEq)]
struct Resource {
    kind: String,
    id: String,
    name: String,
    detail: String,
    status: String,
}

#[derive(Deserialize, PartialEq)]
struct Inventory {
    items: Vec<Resource>,
    limited: Vec<String>,
    docker_unavailable: bool,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Digest {
    date: String,
    lines: Vec<Line>,
    subscribed: Option<bool>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Line {
    kind: String,
    detail: String,
    attention: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct InspectionData {
    hostname: Option<String>,
    kernel: Option<String>,
    uptime_secs: Option<u64>,
    load1: Option<f64>,
    load5: Option<f64>,
    load15: Option<f64>,
    mem_total_bytes: Option<u64>,
    mem_available_bytes: Option<u64>,
    disk_total_bytes: Option<u64>,
    disk_free_bytes: Option<u64>,
    cpus: Option<u32>,
    systemd_state: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct InspectionItem {
    id: i64,
    server_id: i64,
    status: String,
    data: Option<InspectionData>,
    #[serde(default)]
    data_json: String,
    #[serde(default)]
    error: String,
    created_at: i64,
}

#[derive(Deserialize)]
struct InspectionListData {
    items: Vec<InspectionItem>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct ServerItem {
    id: i64,
    name: String,
    host: String,
    port: u16,
    username: String,
    #[serde(default)]
    auth_kind: String,
    #[serde(default)]
    group_name: String,
    enabled: bool,
    #[serde(default)]
    has_key: bool,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    last_check_at: Option<i64>,
    #[serde(default)]
    last_status: String,
    #[serde(default)]
    last_detail: String,
    latest_inspection: Option<InspectionItem>,
}

#[derive(Deserialize)]
struct ServerListData {
    items: Vec<ServerItem>,
    can_manage: bool,
}

#[derive(Deserialize)]
struct TestResult {
    name: String,
    ok: bool,
    detail: String,
}

#[derive(Deserialize)]
struct InspectAllResult {
    total: usize,
    ok: usize,
    error: usize,
}

#[derive(Debug, PartialEq)]
struct ServerFormPayload {
    name: String,
    host: String,
    port: u16,
    username: String,
    group_name: String,
    private_key: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum ServerDialog {
    Create,
    Edit(i64),
    Delete(i64),
}

// ---------------------------------------------------------------------------
// Pure display & validation helpers
// ---------------------------------------------------------------------------

fn target(kind: &str) -> (&'static str, &'static str, Icon) {
    match kind {
        "website" => ("网站", "website", Icon::Website),
        "app" => ("应用", "apps", Icon::Modules),
        "database" => ("数据库", "database", Icon::Database),
        "certificate" => ("证书", "certificate", Icon::Shield),
        "container" => ("容器", "docker", Icon::Docker),
        "mail" => ("邮箱", "mail/accounts", Icon::Mail),
        "bot" => ("运维 Bot", "bots", Icon::Processes),
        "backup" => ("备份", "backups", Icon::HardDrive),
        "connection" => ("服务账号", "connections", Icon::Link),
        "alerts" => ("告警", "monitor", Icon::Bell),
        "metrics" => ("资源用量", "monitor", Icon::Monitor),
        _ => ("本机", "overview", Icon::System),
    }
}

fn state_label(status: &str) -> (&'static str, Tone) {
    match status {
        "online" => ("在线", Tone::Success),
        "enabled" => ("已启用", Tone::Info),
        "disabled" => ("已停用", Tone::Muted),
        "registered" => ("已登记", Tone::Muted),
        "valid" => ("有效期内", Tone::Success),
        "synced" => ("已同步", Tone::Success),
        "ok" => ("正常", Tone::Success),
        "running" => ("运行中", Tone::Success),
        "created" => ("已创建", Tone::Info),
        "exited" | "paused" => ("已停止", Tone::Muted),
        "completed" => ("已完成", Tone::Success),
        "critical" | "failed" | "dead" | "error" => ("异常", Tone::Danger),
        "warning" | "restarting" => ("需关注", Tone::Warning),
        "unknown" => ("未知", Tone::Muted),
        _ => ("未核实", Tone::Muted),
    }
}

fn server_status_tone(status: &str) -> (&'static str, Tone) {
    match status {
        "ok" => ("正常", Tone::Success),
        "error" => ("异常", Tone::Danger),
        _ => ("未知", Tone::Muted),
    }
}

fn humanize_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    format!("{val:.1} {}", UNITS[idx])
}

fn humanize_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时 {mins} 分")
    } else if hours > 0 {
        format!("{hours} 小时 {mins} 分")
    } else if mins > 0 {
        format!("{mins} 分钟")
    } else {
        format!("{rem} 秒")
    }
}

fn collect_groups(servers: &[ServerItem]) -> Vec<String> {
    let set: BTreeSet<String> = servers
        .iter()
        .map(|s| s.group_name.trim().to_string())
        .filter(|g| !g.is_empty())
        .collect();
    set.into_iter().collect()
}

fn filter_servers<'a>(servers: &'a [ServerItem], group: &str) -> Vec<&'a ServerItem> {
    if group.is_empty() {
        servers.iter().collect()
    } else {
        servers
            .iter()
            .filter(|s| s.group_name.trim() == group)
            .collect()
    }
}

fn parse_inspection_data(item: &InspectionItem) -> Option<InspectionData> {
    if let Some(data) = &item.data {
        return Some(data.clone());
    }
    let trimmed = item.data_json.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return None;
    }
    serde_json::from_str::<InspectionData>(trimmed).ok()
}

fn validate_key_text(raw: &str) -> bool {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() || trimmed.len() + 1 > MAX_KEY_BYTES || trimmed.as_bytes().contains(&0) {
        return false;
    }
    trimmed.contains("-----BEGIN ")
        && trimmed.contains("PRIVATE KEY-----")
        && trimmed.contains("-----END ")
}

fn valid_username_text(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'_' | b'.' | b'-'))
}

fn valid_host_text(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('-') || !host.is_ascii() {
        return false;
    }
    if host
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn validate_server_form(
    name: &str,
    host: &str,
    port_str: &str,
    username: &str,
    group_name: &str,
    private_key: &str,
    is_edit: bool,
) -> Result<ServerFormPayload, &'static str> {
    let name = name.trim();
    if !(1..=64).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err("servers_ui.err_name_required");
    }
    let host = host.trim();
    if !valid_host_text(host) {
        return Err("servers_ui.err_host_required");
    }
    let port_trim = port_str.trim();
    let port: u16 = if port_trim.is_empty() {
        22
    } else {
        port_trim
            .parse::<u16>()
            .ok()
            .filter(|p| *p >= 1)
            .ok_or("servers_ui.err_port_invalid")?
    };
    if !valid_username_text(username) {
        return Err("servers_ui.err_username_invalid");
    }
    let group = group_name.trim();
    if group.chars().count() > 64 || group.chars().any(char::is_control) {
        return Err("servers_ui.err_group_too_long");
    }
    let key_trimmed = private_key.trim();
    let key_opt = if key_trimmed.is_empty() {
        if !is_edit {
            return Err("servers_ui.err_key_required");
        }
        None
    } else {
        if !validate_key_text(private_key) {
            return Err("servers_ui.err_key_invalid");
        }
        Some(private_key.to_string())
    };
    Ok(ServerFormPayload {
        name: name.to_string(),
        host: host.to_string(),
        port,
        username: username.to_string(),
        group_name: group.to_string(),
        private_key: key_opt,
    })
}

fn format_used_total(total: Option<u64>, avail: Option<u64>) -> String {
    match (total, avail) {
        (Some(t), Some(a)) => {
            let used = t.saturating_sub(a);
            format!(
                "{} / {}（可用 {}）",
                humanize_bytes(used),
                humanize_bytes(t),
                humanize_bytes(a)
            )
        }
        (Some(t), None) => format!("总计 {}", humanize_bytes(t)),
        (None, Some(a)) => format!("可用 {}", humanize_bytes(a)),
        (None, None) => "—".into(),
    }
}

// ---------------------------------------------------------------------------
// Shared inventory/report row helpers
// ---------------------------------------------------------------------------

fn row_with_target(
    target_info: (&'static str, &'static str, Icon),
    title: String,
    detail: String,
    status: Option<(&'static str, Tone)>,
) -> View {
    let (label, slug, icon) = target_info;
    let mut actions = action_group();
    if let Some((text, tone)) = status {
        actions = actions.child(status_badge(text, move || tone));
    }
    let body = view()
        .flex_1()
        .min_w(px(122.0))
        .flex_col()
        .gap(px(3.0))
        .child(paragraph(title))
        .child(muted_text(detail));
    table_row()
        .flex_wrap()
        .child(ui_icon(icon, 17.0).text_color(move || theme().muted_foreground))
        .child(body)
        .child(actions.child(icon_button(
            Icon::ChevronRight,
            format!("打开{label}"),
            || false,
            || false,
            move || crate::navigate(slug),
        )))
}

fn row(kind: &str, title: String, detail: String, status: Option<(&'static str, Tone)>) -> View {
    row_with_target(target(kind), title, detail, status)
}

fn resource_row(item: &Resource) -> View {
    let target_info = if item.kind == "server" && item.id != "local" {
        ("服务器", "resources", Icon::Services)
    } else {
        target(&item.kind)
    };
    let kind = target_info.0;
    let detail = &item.detail;
    let status = state_label(&item.status);
    row_with_target(
        target_info,
        item.name.clone(),
        format!("{kind} · {} · {detail}", item.id),
        Some(status),
    )
}

// ---------------------------------------------------------------------------
// Page state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ServerForm {
    name: Signal<String>,
    host: Signal<String>,
    port: Signal<String>,
    username: Signal<String>,
    group_name: Signal<String>,
    enabled: Signal<bool>,
    private_key: Signal<String>,
}

impl ServerForm {
    fn new() -> Self {
        Self {
            name: signal(String::new()),
            host: signal(String::new()),
            port: signal("22".into()),
            username: signal("root".into()),
            group_name: signal(String::new()),
            enabled: signal(true),
            private_key: signal(String::new()),
        }
    }

    fn reset_create(self) {
        self.name.set(String::new());
        self.host.set(String::new());
        self.port.set("22".into());
        self.username.set("root".into());
        self.group_name.set(String::new());
        self.enabled.set(true);
        self.private_key.set(String::new());
    }

    fn fill_from(self, item: &ServerItem) {
        self.name.set(item.name.clone());
        self.host.set(item.host.clone());
        self.port.set(item.port.to_string());
        self.username.set(item.username.clone());
        self.group_name.set(item.group_name.clone());
        self.enabled.set(item.enabled);
        self.private_key.set(String::new());
    }
}

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    tab: Signal<Tab>,
    days_ago: Signal<u8>,
    query: Signal<String>,
    filter: Signal<String>,
    page: Signal<usize>,
    pending: Signal<bool>,
    error: Signal<Option<SharedString>>,
    inventory: Signal<Option<Inventory>>,
    digest: Signal<Option<Digest>>,
    // Servers tab state
    servers: Signal<Vec<ServerItem>>,
    servers_loaded: Signal<bool>,
    can_manage_servers: Signal<bool>,
    group_filter: Signal<String>,
    notice: Signal<Option<(SharedString, Tone)>>,
    selected_server: Signal<Option<i64>>,
    inspections: Signal<Vec<InspectionItem>>,
    inspections_loading: Signal<bool>,
    dialog: Signal<Option<ServerDialog>>,
    dialog_error: Signal<Option<SharedString>>,
    form: ServerForm,
}

impl State {
    fn load_inventory_or_report(self, tab: Tab, days: u8) {
        if self.pending.get_untracked() {
            return;
        }
        self.tab.set(tab);
        self.days_ago.set(days);
        self.pending.set(true);
        self.error.set(None);
        self.notice.set(None);
        self.page.set(0);
        self.filter.set(String::new());
        self.inventory.set(None);
        self.digest.set(None);
        crate::spawn_root(self.owner, async move {
            let result = if tab.is_report() {
                crate::api_get_authed(&format!("{API}/daily?days_ago={days}"))
                    .await
                    .map(|data| self.digest.set(Some(data)))
            } else {
                let q = self
                    .query
                    .with_untracked(|s| crate::encode_segment(s.trim()));
                crate::api_get_authed(&format!("{API}/resources?q={q}"))
                    .await
                    .map(|data| self.inventory.set(Some(data)))
            };
            if let Err(err) = result {
                self.error.set(Some(err.into()));
            }
            self.pending.set(false);
        });
    }

    fn load_servers(self) {
        if self.pending.get_untracked() {
            return;
        }
        self.tab.set(Tab::Servers);
        self.pending.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<ServerListData>(SERVERS_API).await {
                Ok(data) => {
                    self.can_manage_servers.set(data.can_manage);
                    let selected = self.selected_server.get_untracked();
                    if let Some(sid) = selected
                        && !data.items.iter().any(|s| s.id == sid)
                    {
                        self.selected_server.set(None);
                        self.inspections.set(Vec::new());
                    }
                    self.servers.set(data.items);
                    self.servers_loaded.set(true);
                }
                Err(err) => self.error.set(Some(err.into())),
            }
            self.pending.set(false);
        });
    }

    fn load_inspections(self, server_id: i64) {
        self.selected_server.set(Some(server_id));
        self.inspections_loading.set(true);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<InspectionListData>(&format!(
                "{SERVERS_API}/{server_id}/inspections"
            ))
            .await
            {
                Ok(data) => {
                    if self.selected_server.get_untracked() == Some(server_id) {
                        self.inspections.set(data.items);
                    }
                }
                Err(err) => self.error.set(Some(err.into())),
            }
            self.inspections_loading.set(false);
        });
    }

    fn subscribe(self, enabled: bool) {
        if self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            let result = crate::api_put_authed::<serde_json::Value>(
                "/api/v1/events/daily-subscription",
                &json!({"enabled":enabled}),
            )
            .await;
            match result {
                Ok(_) => self.digest.update(|digest| {
                    if let Some(value) = digest {
                        value.subscribed = Some(enabled);
                    }
                }),
                Err(err) => self.error.set(Some(err.into())),
            }
            self.pending.set(false);
        });
    }

    fn open_create(self) {
        self.dialog_error.set(None);
        self.form.reset_create();
        self.dialog.set(Some(ServerDialog::Create));
    }

    fn open_edit(self, item: &ServerItem) {
        self.dialog_error.set(None);
        self.form.fill_from(item);
        self.dialog.set(Some(ServerDialog::Edit(item.id)));
    }

    fn close_dialog(self) {
        if !self.pending.get_untracked() {
            self.dialog.set(None);
            self.dialog_error.set(None);
        }
    }

    fn submit_form(self, edit_id: Option<i64>) {
        if self.pending.get_untracked() {
            return;
        }
        let validated = validate_server_form(
            &self.form.name.get_untracked(),
            &self.form.host.get_untracked(),
            &self.form.port.get_untracked(),
            &self.form.username.get_untracked(),
            &self.form.group_name.get_untracked(),
            &self.form.private_key.get_untracked(),
            edit_id.is_some(),
        );
        let payload = match validated {
            Ok(p) => p,
            Err(key) => {
                self.dialog_error.set(Some(t!(key).into()));
                return;
            }
        };
        let mut body = json!({
            "name": payload.name,
            "host": payload.host,
            "port": payload.port,
            "username": payload.username,
            "group_name": payload.group_name,
            "enabled": self.form.enabled.get_untracked(),
        });
        if let Some(key) = payload.private_key {
            body["private_key"] = Value::String(key);
        }
        self.pending.set(true);
        self.dialog_error.set(None);
        crate::spawn_root(self.owner, async move {
            let result: Result<ServerItem, String> = match edit_id {
                None => crate::api_post_authed(SERVERS_API, &body).await,
                Some(id) => crate::api_put_authed(&format!("{SERVERS_API}/{id}"), &body).await,
            };
            self.pending.set(false);
            match result {
                Ok(saved) => {
                    let msg = if edit_id.is_none() {
                        t!("servers_ui.notice_created", name = saved.name.as_str())
                    } else {
                        t!("servers_ui.notice_updated", name = saved.name.as_str())
                    };
                    self.dialog.set(None);
                    self.notice.set(Some((msg.into(), Tone::Success)));
                    self.load_servers();
                }
                Err(err) => self.dialog_error.set(Some(err.into())),
            }
        });
    }

    fn confirm_delete(self, id: i64, name: String) {
        if self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        self.dialog_error.set(None);
        crate::spawn_root(self.owner, async move {
            let res = crate::api_delete_ok_authed(&format!("{SERVERS_API}/{id}")).await;
            self.pending.set(false);
            match res {
                Ok(()) => {
                    self.dialog.set(None);
                    if self.selected_server.get_untracked() == Some(id) {
                        self.selected_server.set(None);
                        self.inspections.set(Vec::new());
                    }
                    self.notice.set(Some((
                        t!("servers_ui.notice_deleted", name = name.as_str()).into(),
                        Tone::Success,
                    )));
                    self.load_servers();
                }
                Err(err) => self.dialog_error.set(Some(err.into())),
            }
        });
    }

    fn test_server(self, id: i64) {
        if self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        self.error.set(None);
        self.notice.set(None);
        crate::spawn_root(self.owner, async move {
            let res = crate::api_post_authed::<TestResult>(
                &format!("{SERVERS_API}/{id}/test"),
                &json!({}),
            )
            .await;
            self.pending.set(false);
            match res {
                Ok(result) => {
                    let notice = if result.ok {
                        (
                            t!("servers_ui.notice_test_ok", name = result.name.as_str()).into(),
                            Tone::Success,
                        )
                    } else {
                        (
                            t!(
                                "servers_ui.notice_test_fail",
                                name = result.name.as_str(),
                                detail = result.detail.as_str()
                            )
                            .into(),
                            Tone::Danger,
                        )
                    };
                    self.notice.set(Some(notice));
                    self.load_servers();
                }
                Err(err) => self.error.set(Some(err.into())),
            }
        });
    }

    fn inspect_server(self, id: i64, name: String) {
        if self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        self.error.set(None);
        self.notice.set(None);
        self.selected_server.set(Some(id));
        crate::spawn_root(self.owner, async move {
            let res = crate::api_post_authed::<InspectionItem>(
                &format!("{SERVERS_API}/{id}/inspect"),
                &json!({}),
            )
            .await;
            self.pending.set(false);
            match res {
                Ok(ins) => {
                    let notice = if ins.status == "ok" {
                        (
                            t!("servers_ui.notice_inspect_ok", name = name.as_str()).into(),
                            Tone::Success,
                        )
                    } else {
                        (
                            t!(
                                "servers_ui.notice_inspect_fail",
                                name = name.as_str(),
                                detail = ins.error.as_str()
                            )
                            .into(),
                            Tone::Danger,
                        )
                    };
                    self.notice.set(Some(notice));
                    self.load_inspections(id);
                    self.load_servers();
                }
                Err(err) => self.error.set(Some(err.into())),
            }
        });
    }

    fn inspect_all_servers(self) {
        if self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        self.error.set(None);
        self.notice.set(None);
        crate::spawn_root(self.owner, async move {
            let res = crate::api_post_authed::<InspectAllResult>(
                &format!("{SERVERS_API}/inspect-all"),
                &json!({}),
            )
            .await;
            self.pending.set(false);
            match res {
                Ok(result) => {
                    let tone = if result.error == 0 {
                        Tone::Success
                    } else {
                        Tone::Warning
                    };
                    self.notice.set(Some((
                        t!(
                            "servers_ui.notice_inspect_all",
                            total = result.total,
                            ok = result.ok,
                            error = result.error
                        )
                        .into(),
                        tone,
                    )));
                    if let Some(sid) = self.selected_server.get_untracked() {
                        self.load_inspections(sid);
                    }
                    self.load_servers();
                }
                Err(err) => self.error.set(Some(err.into())),
            }
        });
    }

    // -----------------------------------------------------------------------
    // Panels
    // -----------------------------------------------------------------------

    fn inventory_panel(self, data: &Inventory) -> View {
        let filter = self.filter.get();
        let mut groups = std::collections::BTreeMap::new();
        for item in &data.items {
            *groups.entry(item.kind.clone()).or_insert(0usize) += 1;
        }
        let mut chips = chip_group();
        let total = data.items.len();
        let filtered = groups.get(&filter).copied().unwrap_or(total);
        if total > 0 {
            chips = chips.child(filter_chip(
                format!("全部 {total}"),
                move || self.filter.with(String::is_empty),
                move || {
                    self.page.set(0);
                    self.filter.set(String::new());
                },
            ));
        }
        for (kind, count) in groups {
            let active = filter == kind;
            chips = chips.child(filter_chip(
                format!("{} {count}", target(&kind).0),
                move || active,
                move || {
                    self.page.set(0);
                    self.filter.set(kind.clone());
                },
            ));
        }
        let mut panel = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(chips);
        if data.docker_unavailable {
            panel = panel.child(muted_text("未能读取 Docker，其他资源仍可查看。"));
        }
        if !data.limited.is_empty() {
            let names = data
                .limited
                .iter()
                .map(|s| target(s).0)
                .collect::<Vec<_>>()
                .join("、");
            panel = panel.child(muted_text(format!(
                "{names}各显示前 200 条，请输入关键词缩小范围。"
            )));
        }
        if filtered == 0 {
            return panel.child(empty_state(
                "没有匹配的资源",
                Some("更换关键词后重新搜索。".into()),
                None,
            ));
        }
        let page = self.page.get().min((filtered - 1) / PAGE_SIZE);
        let start = page * PAGE_SIZE;
        let rows = data
            .items
            .iter()
            .filter(|r| filter.is_empty() || filter == r.kind)
            .skip(start)
            .take(PAGE_SIZE);
        panel = panel.child(table_panel().children(rows.map(resource_row)));
        if filtered > PAGE_SIZE {
            let end = (start + PAGE_SIZE).min(filtered);
            panel = panel.child(pagination_bar(
                format!("{}–{end} / {filtered}", start + 1),
                action_group()
                    .child(button_secondary_state(
                        "上一页",
                        move || page == 0,
                        move || self.page.set(page.saturating_sub(1)),
                    ))
                    .child(button_secondary_state(
                        "下一页",
                        move || end == filtered,
                        move || self.page.set(page + 1),
                    )),
            ));
        }
        panel
    }

    fn report_panel(self, digest: &Digest) -> View {
        let mut controls = action_group();
        if let Some(on) = digest.subscribed {
            controls = controls.child(button_secondary_state(
                if on {
                    "取消站内订阅"
                } else {
                    "订阅站内日报"
                },
                move || self.pending.get(),
                move || self.subscribe(!on),
            ));
        }
        let mut panel = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(toolbar(
                paragraph(format!("{} · UTC+8", digest.date)),
                controls,
            ));
        if digest.subscribed == Some(true) {
            panel = panel.child(muted_text("每日零点汇总前一天的记录，发送到个人站内通知。"));
        }
        if digest.lines.is_empty() {
            return panel.child(empty_state("暂无可查看的日报项目", None, None));
        }
        panel
            .child(table_panel().children(digest.lines.iter().map(|line| {
                row(
                    &line.kind,
                    target(&line.kind).0.to_string(),
                    line.detail.clone(),
                    line.attention.then_some(("需关注", Tone::Warning)),
                )
            })))
            .child(muted_text(
                "按已留存记录统计；删除或过期的数据不计入，归档完成不代表已验证恢复。",
            ))
    }

    fn servers_panel(self, wide: bool) -> View {
        let items = self.servers.get();
        let active_group = self.group_filter.get();
        let groups = collect_groups(&items);
        let filtered = filter_servers(&items, &active_group);
        let can_manage = self.can_manage_servers.get();
        let busy = move || self.pending.get();

        let mut chips = chip_group().child(filter_chip(
            format!("{} {}", t!("servers_ui.group_all"), items.len()),
            move || self.group_filter.with(String::is_empty),
            move || self.group_filter.set(String::new()),
        ));
        for group in groups {
            let active = active_group == group;
            let count = items
                .iter()
                .filter(|s| s.group_name.trim() == group)
                .count();
            let g_clone = group.clone();
            chips = chips.child(filter_chip(
                format!("{group} {count}"),
                move || active,
                move || self.group_filter.set(g_clone.clone()),
            ));
        }

        let mut panel = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(SECTION_GAP))
            .child(chips);

        if let Some((msg, tone)) = self.notice.get() {
            panel = panel.child(inline_alert(msg, move || tone));
        }

        if !self.servers_loaded.get() && self.pending.get() {
            return panel.child(loading_state(t!("servers_ui.loading")));
        }

        if items.is_empty() {
            return panel.child(empty_state(
                t!("servers_ui.empty_title"),
                Some(t!("servers_ui.empty_desc")),
                can_manage.then(|| {
                    button_primary_state(t!("servers_ui.add"), busy, move || self.open_create())
                        .into_element()
                }),
            ));
        }

        if filtered.is_empty() {
            return panel.child(empty_state(t!("servers_ui.filtered_empty"), None, None));
        }

        let mut table = table_panel();
        if wide {
            table = table.child(
                table_head()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(120.0))
                            .child(th(t!("servers_ui.col_name"))),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(140.0))
                            .child(th(t!("servers_ui.col_host"))),
                    )
                    .child(view().w(px(88.0)).child(th(t!("servers_ui.col_user"))))
                    .child(view().w(px(108.0)).child(th(t!("servers_ui.col_group"))))
                    .child(view().w(px(76.0)).child(th(t!("servers_ui.col_status"))))
                    .child(
                        view()
                            .w(px(140.0))
                            .child(th(t!("servers_ui.col_last_check"))),
                    )
                    .child(view().w(px(164.0)).child(th(t!("servers_ui.col_actions")))),
            );
        }

        for item in filtered {
            let id = item.id;
            let name_for_inspect = item.name.clone();
            let item_for_edit = item.clone();
            let (status_text, status_tone) = server_status_tone(&item.last_status);
            let group_label = if item.group_name.trim().is_empty() {
                t!("servers_ui.group_ungrouped")
            } else {
                item.group_name.clone()
            };
            let last_check = item
                .last_check_at
                .map(stamp)
                .unwrap_or_else(|| t!("servers_ui.never_checked"));
            let host_port = format!("{}:{}", item.host, item.port);

            let mut name_col = view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(td(item.name.clone()));
            if !item.enabled {
                name_col = name_col.child(status_badge(t!("servers_ui.status_disabled"), || {
                    Tone::Muted
                }));
            }

            let actions = action_group()
                .child(icon_button(
                    Icon::Monitor,
                    t!("servers_ui.inspect"),
                    || false,
                    move || busy() || !can_manage,
                    move || self.inspect_server(id, name_for_inspect.clone()),
                ))
                .child(icon_button(
                    Icon::Check,
                    t!("servers_ui.test"),
                    || false,
                    move || busy() || !can_manage,
                    move || self.test_server(id),
                ))
                .child(icon_button(
                    Icon::ChevronDown,
                    t!("servers_ui.detail"),
                    move || self.selected_server.get() == Some(id),
                    || false,
                    move || self.load_inspections(id),
                ))
                .child(icon_button(
                    Icon::Pencil,
                    t!("servers_ui.edit"),
                    || false,
                    move || busy() || !can_manage,
                    move || self.open_edit(&item_for_edit),
                ))
                .child(icon_button_danger(
                    Icon::Trash2,
                    t!("servers_ui.delete"),
                    move || busy() || !can_manage,
                    move || {
                        self.dialog_error.set(None);
                        self.dialog.set(Some(ServerDialog::Delete(id)));
                    },
                ));

            let row_el = if wide {
                table_row()
                    .child(view().flex_1().min_w(px(120.0)).child(name_col))
                    .child(view().flex_1().min_w(px(140.0)).child(td_mono(host_port)))
                    .child(view().w(px(88.0)).child(td_muted(item.username.clone())))
                    .child(view().w(px(108.0)).child(td_muted(group_label)))
                    .child(
                        view()
                            .w(px(76.0))
                            .child(status_badge(status_text, move || status_tone)),
                    )
                    .child(view().w(px(140.0)).child(td_muted(last_check)))
                    .child(view().w(px(164.0)).child(actions))
            } else {
                table_row()
                    .flex_wrap()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(180.0))
                            .flex_col()
                            .gap(px(3.0))
                            .child(name_col)
                            .child(muted_text(format!(
                                "{}@{host_port} · {group_label} · {last_check}",
                                item.username
                            ))),
                    )
                    .child(status_badge(status_text, move || status_tone))
                    .child(actions)
            };
            table = table.child(row_el);
        }
        panel = panel.child(table);

        if let Some(selected_id) = self.selected_server.get()
            && let Some(server) = items.iter().find(|s| s.id == selected_id)
        {
            panel = panel.child(self.inspection_card(server));
        }

        panel
    }

    fn inspection_card(self, server: &ServerItem) -> View {
        let history = self.inspections.get();
        let latest = history
            .first()
            .cloned()
            .or_else(|| server.latest_inspection.clone());
        let mut body = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(SECTION_GAP));

        match latest {
            None => {
                body = body.child(muted_text(t!("servers_ui.inspect_empty")));
            }
            Some(ins) => {
                let (st_text, st_tone) = server_status_tone(&ins.status);
                body = body.child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_wrap()
                        .child(status_badge(st_text, move || st_tone))
                        .child(td_muted(format!(
                            "{}：{}",
                            t!("servers_ui.inspect_time"),
                            stamp(ins.created_at)
                        ))),
                );
                if !ins.error.trim().is_empty() {
                    body = body.child(error_state(ins.error.clone()));
                }
                if let Some(data) = parse_inspection_data(&ins) {
                    let load_text = match (data.load1, data.load5, data.load15) {
                        (Some(a), Some(b), Some(c)) => format!("{a:.2} / {b:.2} / {c:.2}"),
                        _ => "—".into(),
                    };
                    let grid = form_grid()
                        .child(form_cell(kv_row(
                            t!("servers_ui.inspect_hostname"),
                            data.hostname.unwrap_or_else(|| "—".into()),
                        )))
                        .child(form_cell(kv_row(
                            t!("servers_ui.inspect_kernel"),
                            data.kernel.unwrap_or_else(|| "—".into()),
                        )))
                        .child(form_cell(kv_row(
                            t!("servers_ui.inspect_uptime"),
                            data.uptime_secs
                                .map(humanize_uptime)
                                .unwrap_or_else(|| "—".into()),
                        )))
                        .child(form_cell(kv_row(
                            t!("servers_ui.inspect_cpus"),
                            data.cpus
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "—".into()),
                        )))
                        .child(form_cell(kv_row(t!("servers_ui.inspect_load"), load_text)))
                        .child(form_cell(kv_row(
                            t!("servers_ui.inspect_memory"),
                            format_used_total(data.mem_total_bytes, data.mem_available_bytes),
                        )))
                        .child(form_cell(kv_row(
                            t!("servers_ui.inspect_disk"),
                            format_used_total(data.disk_total_bytes, data.disk_free_bytes),
                        )))
                        .child(form_cell(kv_row(
                            t!("servers_ui.inspect_systemd"),
                            data.systemd_state.unwrap_or_else(|| "—".into()),
                        )));
                    body = body.child(grid);
                }
            }
        }

        if self.inspections_loading.get() {
            body = body.child(loading_state(t!("common.loading")));
        } else if !history.is_empty() {
            let rows = history.iter().take(10).map(|item| {
                let (st_text, st_tone) = server_status_tone(&item.status);
                let summary = if item.status == "ok" {
                    parse_inspection_data(item)
                        .and_then(|d| d.load1.map(|l| format!("负载 {l:.2}")).or(d.hostname))
                        .unwrap_or_else(|| "巡检完成".into())
                } else {
                    item.error.clone()
                };
                table_row()
                    .flex_wrap()
                    .child(status_badge(st_text, move || st_tone))
                    .child(td_muted(stamp(item.created_at)))
                    .child(view().flex_1().min_w(px(120.0)).child(td(summary)))
            });
            body = body
                .child(muted_text(t!("servers_ui.inspect_history_title")))
                .child(table_panel().children(rows));
        }

        section(
            format!("{} · {}", t!("servers_ui.inspect_card_title"), server.name),
            Some(format!(
                "{}@{}:{}",
                server.username, server.host, server.port
            )),
            body,
        )
    }

    fn server_modal(self, dialog: ServerDialog) -> View {
        let busy = move || self.pending.get();
        let close = Rc::new(move || self.close_dialog());
        let modal = match dialog {
            ServerDialog::Create | ServerDialog::Edit(_) => {
                let edit_id = match dialog {
                    ServerDialog::Edit(id) => Some(id),
                    _ => None,
                };
                let title = if edit_id.is_some() {
                    t!("servers_ui.edit")
                } else {
                    t!("servers_ui.add")
                };
                let key_ph = if edit_id.is_some() {
                    t!("servers_ui.field_key_keep_ph")
                } else {
                    t!("servers_ui.field_key_ph")
                };
                let form = self.form;
                let body = view()
                    .w_full()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .child(
                        form_grid()
                            .child(form_cell(field_group(
                                t!("servers_ui.field_name"),
                                text_field(t!("servers_ui.field_name_ph"), form.name, move |v| {
                                    form.name.set(v)
                                }),
                                None,
                            )))
                            .child(form_cell(field_group(
                                t!("servers_ui.field_group"),
                                text_field(
                                    t!("servers_ui.field_group_ph"),
                                    form.group_name,
                                    move |v| form.group_name.set(v),
                                ),
                                None,
                            ))),
                    )
                    .child(
                        form_grid()
                            .child(form_cell(field_group(
                                t!("servers_ui.field_host"),
                                text_field(t!("servers_ui.field_host_ph"), form.host, move |v| {
                                    form.host.set(v)
                                }),
                                None,
                            )))
                            .child(form_cell(field_group(
                                t!("servers_ui.field_port"),
                                text_field(t!("servers_ui.field_port_ph"), form.port, move |v| {
                                    form.port.set(v)
                                }),
                                None,
                            ))),
                    )
                    .child(field_group(
                        t!("servers_ui.field_username"),
                        text_field(
                            t!("servers_ui.field_username_ph"),
                            form.username,
                            move |v| form.username.set(v),
                        ),
                        None,
                    ))
                    .child(
                        checkbox()
                            .checked(move || form.enabled.get())
                            .on_change(move |checked: &bool| form.enabled.set(*checked))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                text(t!("servers_ui.field_enabled"))
                                    .text_size(px(12.0))
                                    .text_color(move || theme().foreground),
                            ),
                    )
                    .child(field_group(
                        t!("servers_ui.field_key"),
                        text_field(key_ph, form.private_key, move |v| form.private_key.set(v))
                            .multiline(true)
                            .h(px(120.0)),
                        Some(t!("servers_ui.field_key_hint")),
                    ))
                    .child(dynamic(move || self.dialog_error.get().map(error_state)));

                let footer = action_group()
                    .child(button_secondary_state(
                        t!("servers_ui.cancel"),
                        busy,
                        move || self.close_dialog(),
                    ))
                    .child(button_primary_state(
                        t!("servers_ui.save"),
                        busy,
                        move || self.submit_form(edit_id),
                    ));
                modal_frame(ModalFrame::new(title, 560.0, close, body).footer(footer))
            }
            ServerDialog::Delete(id) => {
                let target_item = self
                    .servers
                    .with(|list| list.iter().find(|s| s.id == id).cloned());
                let name = target_item
                    .as_ref()
                    .map(|s| s.name.clone())
                    .unwrap_or_default();
                let addr = target_item
                    .as_ref()
                    .map(|s| format!("{}@{}:{}", s.username, s.host, s.port))
                    .unwrap_or_default();
                let body = view()
                    .w_full()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .child(td(format!("{name} · {addr}")))
                    .child(inline_alert(t!("servers_ui.delete_warning"), || {
                        Tone::Warning
                    }))
                    .child(dynamic(move || self.dialog_error.get().map(error_state)));
                let footer = action_group()
                    .child(button_secondary_state(
                        t!("servers_ui.cancel"),
                        busy,
                        move || self.close_dialog(),
                    ))
                    .child(button_danger_outline(
                        t!("servers_ui.confirm_delete"),
                        busy,
                        move || self.confirm_delete(id, name.clone()),
                    ));
                modal_frame(
                    ModalFrame::new(t!("servers_ui.delete"), 440.0, close, body).footer(footer),
                )
            }
        };
        view().child(modal)
    }
}

pub(crate) fn page(wide: Memo<bool>) -> View {
    let st = State {
        owner: Owner::current(),
        tab: signal(Tab::Inventory),
        days_ago: signal(0),
        query: signal(String::new()),
        filter: signal(String::new()),
        page: signal(0),
        pending: signal(false),
        error: signal(None),
        inventory: signal(None),
        digest: signal(None),
        servers: signal(Vec::new()),
        servers_loaded: signal(false),
        can_manage_servers: signal(false),
        group_filter: signal(String::new()),
        notice: signal(None),
        selected_server: signal(None),
        inspections: signal(Vec::new()),
        inspections_loading: signal(false),
        dialog: signal(None),
        dialog_error: signal(None),
        form: ServerForm::new(),
    };
    st.load_inventory_or_report(Tab::Inventory, 0);
    let busy = move || st.pending.get();
    let tabs = chip_group()
        .child(filter_chip(
            t!("servers_ui.tab_inventory"),
            move || st.tab.get().is_inventory(),
            move || st.load_inventory_or_report(Tab::Inventory, 0),
        ))
        .child(filter_chip(
            t!("servers_ui.tab_report"),
            move || st.tab.get().is_report(),
            move || st.load_inventory_or_report(Tab::Report, 0),
        ))
        .child(filter_chip(
            t!("servers_ui.tab_servers"),
            move || st.tab.get().is_servers(),
            move || {
                st.notice.set(None);
                st.load_servers();
            },
        ));
    let actions = dynamic(move || match st.tab.get() {
        Tab::Report => action_group()
            .child(button_secondary_state(
                "前一天",
                move || busy() || st.days_ago.get() >= 30,
                move || st.load_inventory_or_report(Tab::Report, st.days_ago.get_untracked() + 1),
            ))
            .child(button_secondary_state(
                "今天",
                move || busy() || st.days_ago.get() == 0,
                move || st.load_inventory_or_report(Tab::Report, 0),
            ))
            .child(button_secondary_state(
                "后一天",
                move || busy() || st.days_ago.get() == 0,
                move || {
                    st.load_inventory_or_report(
                        Tab::Report,
                        st.days_ago.get_untracked().saturating_sub(1),
                    )
                },
            ))
            .child(icon_button(
                Icon::Refresh,
                "刷新日报".into(),
                || false,
                busy,
                move || st.load_inventory_or_report(Tab::Report, st.days_ago.get_untracked()),
            )),
        Tab::Inventory => action_group()
            .child(
                view()
                    .w(move || px(if wide.get() { 280.0 } else { 180.0 }))
                    .child(
                        text_field("搜索名称或域名".into(), st.query, move |s| {
                            st.query.set(s)
                        })
                        .on_submit(move |_: &str| st.load_inventory_or_report(Tab::Inventory, 0)),
                    ),
            )
            .child(icon_button(
                Icon::Search,
                "搜索资源".into(),
                || false,
                busy,
                move || st.load_inventory_or_report(Tab::Inventory, 0),
            ))
            .child(icon_button(
                Icon::Refresh,
                "清空搜索并刷新".into(),
                || false,
                busy,
                move || {
                    st.query.set(String::new());
                    st.load_inventory_or_report(Tab::Inventory, 0);
                },
            )),
        Tab::Servers => {
            let can_manage = st.can_manage_servers.get();
            let has_enabled = st.servers.with(|list| list.iter().any(|s| s.enabled));
            action_group()
                .child(button_secondary_state(
                    t!("servers_ui.inspect_all"),
                    move || busy() || !can_manage || !has_enabled,
                    move || st.inspect_all_servers(),
                ))
                .child(button_primary_state(
                    t!("servers_ui.add"),
                    move || busy() || !can_manage,
                    move || st.open_create(),
                ))
                .child(icon_button(
                    Icon::Refresh,
                    t!("servers_ui.refresh"),
                    || false,
                    busy,
                    move || st.load_servers(),
                ))
        }
    });
    page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(PAGE_GAP))
            .child(toolbar(tabs, actions))
            .child(dynamic(move || st.error.get().map(error_state)))
            .child(dynamic(move || match st.tab.get() {
                Tab::Servers => st.servers_panel(wide.get()),
                Tab::Report => {
                    if let Some(panel) = st.digest.with(|d| d.as_ref().map(|d| st.report_panel(d)))
                    {
                        panel
                    } else if busy() {
                        loading_state("正在汇总已授权的记录…")
                    } else {
                        view()
                    }
                }
                Tab::Inventory => {
                    if let Some(panel) = st
                        .inventory
                        .with(|data| data.as_ref().map(|d| st.inventory_panel(d)))
                    {
                        panel
                    } else if busy() {
                        loading_state("正在汇总已授权的记录…")
                    } else {
                        view()
                    }
                }
            }))
            .child(dynamic(move || st.dialog.get().map(|d| st.server_modal(d)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_server(id: i64, name: &str, group: &str) -> ServerItem {
        ServerItem {
            id,
            name: name.into(),
            host: "192.0.2.1".into(),
            port: 22,
            username: "root".into(),
            auth_kind: "key".into(),
            group_name: group.into(),
            enabled: true,
            has_key: true,
            created_at: 0,
            updated_at: 0,
            last_check_at: None,
            last_status: "unknown".into(),
            last_detail: String::new(),
            latest_inspection: None,
        }
    }

    #[test]
    fn humanizes_bytes_and_uptime() {
        assert_eq!(humanize_bytes(0), "0 B");
        assert_eq!(humanize_bytes(512), "512 B");
        assert_eq!(humanize_bytes(1024), "1.0 KiB");
        assert_eq!(humanize_bytes(1024 * 1024 * 5), "5.0 MiB");
        assert_eq!(humanize_bytes(1024 * 1024 * 1024 * 2), "2.0 GiB");

        assert_eq!(humanize_uptime(45), "45 秒");
        assert_eq!(humanize_uptime(900), "15 分钟");
        assert_eq!(humanize_uptime(7500), "2 小时 5 分");
        assert_eq!(humanize_uptime(274_320), "3 天 4 小时 12 分");
    }

    #[test]
    fn groups_filters_tabs_and_status_tone() {
        assert!(Tab::Inventory.is_inventory() && !Tab::Inventory.is_servers());
        assert!(Tab::Report.is_report() && !Tab::Report.is_inventory());
        assert!(Tab::Servers.is_servers() && !Tab::Servers.is_report());

        assert!(server_status_tone("ok") == ("正常", Tone::Success));
        assert!(server_status_tone("error") == ("异常", Tone::Danger));
        assert!(server_status_tone("unknown") == ("未知", Tone::Muted));
        assert!(state_label("error") == ("异常", Tone::Danger));

        let list = vec![
            sample_server(1, "a", "prod"),
            sample_server(2, "b", ""),
            sample_server(3, "c", "edge"),
            sample_server(4, "d", "prod"),
        ];
        assert_eq!(collect_groups(&list), vec!["edge", "prod"]);
        assert_eq!(filter_servers(&list, "").len(), 4);
        let prod = filter_servers(&list, "prod");
        assert_eq!(prod.len(), 2);
        assert_eq!(prod[0].name, "a");
        assert_eq!(prod[1].name, "d");
    }

    #[test]
    fn validates_server_form_payload() {
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n";
        let ok = validate_server_form("web-1", "2001:db8::1", "2222", "deploy", "prod", key, false)
            .unwrap();
        assert_eq!(ok.port, 2222);
        assert_eq!(ok.group_name, "prod");
        assert!(ok.private_key.is_some());

        // Edit allows empty key to preserve existing key.
        let edit_ok =
            validate_server_form("web-1", "example.com", "", "root", "", "", true).unwrap();
        assert_eq!(edit_ok.port, 22);
        assert!(edit_ok.private_key.is_none());

        assert!(validate_server_form("", "example.com", "22", "root", "", key, false).is_err());
        assert!(
            validate_server_form("w", "-oProxyCommand=id", "22", "root", "", key, false).is_err()
        );
        assert!(validate_server_form("w", "example.com", "0", "root", "", key, false).is_err());
        assert!(validate_server_form("w", "example.com", "70000", "root", "", key, false).is_err());
        assert!(validate_server_form("w", "example.com", "22", "Root", "", key, false).is_err());
        assert!(validate_server_form("w", "example.com", "22", "root", "", "", false).is_err());
        assert!(
            validate_server_form("w", "example.com", "22", "root", "", "bad-key", false).is_err()
        );
    }
}
