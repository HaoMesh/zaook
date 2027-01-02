//! Local inventory, activity reports, and remote SSH servers share one page;
//! only load the visible tab.
use std::{borrow::Cow, collections::BTreeSet, rc::Rc};

use nsh_base::{checkbox, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    hub_ui::{muted_text, paragraph, stamp},
    icons::{Icon, ui_icon},
    monitor::fmt_bytes,
    pages::{
        feedback::{
            busy_label, copy_button, danger_confirm_button, labeled_icon_button as icon_button,
            with_text_tooltip,
        },
        format_uptime,
    },
    ui::{
        ModalFrame, Tone, button_primary_state, button_secondary_state, field_group, filter_chip,
        icon_button_danger, inline_alert, kv_row, modal_frame, status_badge, text_field,
    },
    ui_layout::{
        ModuleTab, PAGE_GAP, SECTION_GAP, action_group, chip_group, empty_state, error_state,
        form_cell, form_grid, loading_state, module_tabs, page_shell, pagination_bar, section,
        table_head, table_panel, table_row, td, td_mono, td_muted, text_tooltip, th, toolbar,
    },
};

const API: &str = "/api/v1/health-center";
const SERVERS_API: &str = "/api/v1/servers";
const PAGE_SIZE: usize = 24;
const MAX_KEY_BYTES: usize = 16 * 1024;
const INSPECT_INTERVALS: [i64; 5] = [0, 300, 900, 3600, 21_600];
const TREND_POINTS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Inventory,
    Report,
    Servers,
}

impl Tab {
    #[cfg(test)]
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

#[derive(Clone, Copy, Deserialize, PartialEq)]
struct ServerSummary {
    total: i64,
    ok: i64,
    error: i64,
    unknown: i64,
    last_inspect_at: Option<i64>,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
struct MetricPoint {
    created_at: i64,
    mem_used_pct: Option<f64>,
    disk_used_pct: Option<f64>,
    load1: Option<f64>,
}

#[derive(Deserialize)]
struct MetricsData {
    items: Vec<MetricPoint>,
}

#[derive(PartialEq)]
struct InspectionPanel {
    history: Vec<InspectionItem>,
    points: Vec<MetricPoint>,
    error: Option<String>,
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
    #[serde(default)]
    inspect_interval_secs: i64,
    last_inspect_at: Option<i64>,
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
        "website" => ("core2_scope_type_website", "website", Icon::Website),
        "app" => ("core6_kind_app", "apps", Icon::Modules),
        "database" => ("core2_scope_type_database", "database", Icon::Database),
        "certificate" => ("core6_kind_certificate", "certificate", Icon::Shield),
        "container" => ("core2_scope_type_docker", "docker", Icon::Docker),
        "mail" => ("core6_kind_mail", "mail/accounts", Icon::Mail),
        "bot" => ("nav.bots", "bots", Icon::Processes),
        "backup" => ("core6_kind_backup", "backups", Icon::HardDrive),
        "connection" => ("nav.connections", "connections", Icon::Link),
        "alerts" => ("core6_kind_alerts", "monitor", Icon::Bell),
        "metrics" => ("core6_kind_metrics", "monitor", Icon::Monitor),
        _ => ("core6_kind_local", "overview", Icon::System),
    }
}

fn state_label(status: &str) -> (&'static str, Tone) {
    match status {
        "online" => ("core4_net_state_up", Tone::Success),
        "enabled" => ("core2_status_enabled", Tone::Success),
        "disabled" => ("servers_ui.status_disabled", Tone::Danger),
        "registered" => ("core6_resource_registered", Tone::Info),
        "valid" => ("core6_resource_valid", Tone::Success),
        "synced" => ("core6_resource_synced", Tone::Success),
        "ok" => ("servers_ui.status_ok", Tone::Success),
        "running" => ("docker_ui.state_running", Tone::Success),
        "created" => ("docker_ui.state_created", Tone::Info),
        "exited" => ("docker_ui.state_exited", Tone::Danger),
        "paused" => ("docker_ui.state_paused", Tone::Warning),
        "restarting" => ("docker_ui.state_restarting", Tone::Warning),
        "completed" => ("task_ui.status_done", Tone::Success),
        "failed" => ("task_ui.status_failed", Tone::Danger),
        "critical" | "dead" | "error" => ("servers_ui.status_error", Tone::Danger),
        "warning" => ("core6_status_attention", Tone::Warning),
        "unknown" => ("servers_ui.status_unknown", Tone::Muted),
        _ => ("core6_resource_unverified", Tone::Muted),
    }
}

fn server_status_tone(status: &str) -> (&'static str, Tone) {
    match status {
        "ok" | "error" => state_label(status),
        _ => state_label("unknown"),
    }
}

fn humanize_interval(secs: i64) -> String {
    if secs == 0 {
        t!("common.close")
    } else if secs % 3600 == 0 {
        t!("core6_duration_hours", n = secs / 3600)
    } else if secs % 60 == 0 {
        t!("core6_duration_minutes", n = secs / 60)
    } else {
        t!("common.duration_seconds", n = secs)
    }
}

fn used_percent(total: Option<u64>, available: Option<u64>) -> Option<f64> {
    let total = total.filter(|&n| n > 0)?;
    Some(total.saturating_sub(available?) as f64 * 100.0 / total as f64)
}

fn history_point(item: &InspectionItem) -> MetricPoint {
    let mut point = MetricPoint {
        created_at: item.created_at,
        ..MetricPoint::default()
    };
    if item.status == "ok"
        && let Some(data) = parse_inspection_data(item)
    {
        point.mem_used_pct = used_percent(data.mem_total_bytes, data.mem_available_bytes);
        point.disk_used_pct = used_percent(data.disk_total_bytes, data.disk_free_bytes);
        point.load1 = data.load1;
    }
    point
}

// Metrics are chronological and limited to 24h. History is newest first and can
// span weeks. Match the whole suffix so same-second runs keep their own slots.
fn trend_points(history: &[InspectionItem], metrics: Vec<MetricPoint>) -> Vec<MetricPoint> {
    let recent = &history[..history.len().min(TREND_POINTS)];
    if recent.is_empty() {
        return metrics;
    }
    if metrics.iter().rev().map(|p| p.created_at).eq(recent
        .iter()
        .take(metrics.len())
        .map(|item| item.created_at))
    {
        if recent.len() == metrics.len() {
            return metrics;
        }
        return recent[metrics.len()..]
            .iter()
            .rev()
            .map(history_point)
            .chain(metrics)
            .collect();
    }
    // An inspection finished between requests. Keep the newer history snapshot.
    recent.iter().rev().map(history_point).collect()
}

fn trend_value(value: Option<f64>, percent: bool) -> Option<f64> {
    value
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| if percent { v.min(100.0) } else { v })
}

fn collect_groups(servers: &[ServerItem]) -> Vec<String> {
    let set: BTreeSet<String> = servers
        .iter()
        .map(|s| s.group_name.trim().to_string())
        .filter(|g| !g.is_empty())
        .collect();
    set.into_iter().collect()
}

fn filter_servers<'a>(servers: &'a [ServerItem], group: &str, status: &str) -> Vec<&'a ServerItem> {
    servers
        .iter()
        .filter(|s| {
            let state = match s.last_status.as_str() {
                known @ ("ok" | "error") => known,
                _ => "unknown",
            };
            (group.is_empty() || s.group_name.trim() == group)
                && (status.is_empty() || status == state)
        })
        .collect()
}

fn parse_inspection_data(item: &InspectionItem) -> Option<Cow<'_, InspectionData>> {
    if let Some(data) = &item.data {
        return Some(Cow::Borrowed(data));
    }
    let trimmed = item.data_json.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return None;
    }
    serde_json::from_str::<InspectionData>(trimmed)
        .ok()
        .map(Cow::Owned)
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
            t!(
                "core6_resource_used_total",
                used = fmt_bytes(used),
                total = fmt_bytes(t),
                available = fmt_bytes(a)
            )
        }
        (Some(t), None) => t!("core6_resource_capacity_total", total = fmt_bytes(t)),
        (None, Some(a)) => t!(
            "core6_resource_capacity_available",
            available = fmt_bytes(a)
        ),
        (None, None) => "—".into(),
    }
}

fn trend_row(
    label: String,
    points: &[MetricPoint],
    value: fn(&MetricPoint) -> Option<f64>,
    percent: bool,
) -> View {
    use nsh_base::plot::{BandScale, BarCornerRadii, Scale, bar, plot};
    use nsh_core::element::{RowAccessor, Rows};
    let values: Vec<_> = points
        .iter()
        .map(|p| trend_value(value(p), percent).unwrap_or(f64::NAN))
        .collect();
    let scale = if percent {
        100.0
    } else {
        values.iter().copied().fold(1.0, f64::max)
    };
    let times: Vec<_> = points.iter().map(|p| p.created_at).collect();
    let data = Rows::from_columns(values.len(), [("value".into(), values)]);
    let readings = data.clone();
    let hover = signal(None::<u32>);
    let mut band = BandScale::default();
    band.padding_inner = Percentage(0.2);
    band.max_band_width = Some(px(24.0));
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(toolbar(
            td(label.clone()),
            td_mono(move || {
                let index = hover
                    .get()
                    .map(|v| v as usize)
                    .unwrap_or_else(|| times.len().saturating_sub(1));
                let label = match readings
                    .column("value")
                    .and_then(|v| v.get(index))
                    .filter(|v| v.is_finite())
                {
                    Some(v) if percent => format!("{v:.1}%"),
                    Some(v) => format!("{v:.2}"),
                    None => "—".into(),
                };
                if hover.get().is_some()
                    && let Some(ts) = times.get(index)
                {
                    return format!("{} · {label}", stamp(*ts));
                }
                label
            }),
        ))
        .child(
            plot()
                .data(data)
                .y(RowAccessor::key("value"))
                .x_scale(Scale::Band(band))
                .y_scale(Scale::Linear {
                    domain: Some([0.0, scale]),
                    reverse: false,
                })
                .accessibility_label(label)
                .w_full()
                .min_w(px(0.0))
                .h(px(40.0))
                .on_hover_change(move |index: &Option<u32>| hover.set(*index))
                .child(
                    bar()
                        .corner_radii(BarCornerRadii::all(px(2.0)))
                        .inactive_opacity(Percentage(0.45))
                        .fill_color(move || theme().primary),
                ),
        )
}

fn trend_panel(points: &[MetricPoint], wide: bool) -> View {
    let mut rows = if wide {
        form_grid()
    } else {
        view().w_full().min_w(px(0.0)).flex_col().gap(px(10.0))
    };
    for row in [
        trend_row(
            t!("servers_ui.trend_memory"),
            points,
            |p| p.mem_used_pct,
            true,
        ),
        trend_row(
            t!("servers_ui.trend_disk"),
            points,
            |p| p.disk_used_pct,
            true,
        ),
        trend_row(t!("servers_ui.trend_load"), points, |p| p.load1, false),
    ] {
        rows = rows.child(if wide { form_cell(row) } else { row });
    }
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(muted_text(t!(
            "servers_ui.trend_title",
            count = points.len()
        )))
        .child(rows)
}

// ---------------------------------------------------------------------------
// Shared inventory/report row helpers
// ---------------------------------------------------------------------------

fn row_with_target(
    (kind, slug, icon): (&'static str, &'static str, Icon),
    title: Option<SharedString>,
    detail: SharedString,
    (status, tone): (&'static str, Tone),
    resource_id: Option<SharedString>,
) -> View {
    let label = t!(kind);
    let mut actions = action_group().child(status_badge(t!(status), move || tone));
    if let Some(id) = resource_id {
        actions = actions.child(copy_button(t!("settings.scope_resource_id"), move || {
            id.clone()
        }));
    }
    let mut body = view().flex_1().min_w(px(122.0)).flex_col().gap(px(3.0));
    if let Some(title) = title {
        body = body.child(with_text_tooltip(td(title.clone()), title));
    }
    let body = body.child(
        action_group()
            .w_full()
            .min_w(px(0.0))
            .child(status_badge(label.clone(), || Tone::Info))
            .child(with_text_tooltip(td_muted(detail.clone()), detail).flex_1()),
    );
    table_row()
        .flex_wrap()
        .child(ui_icon(icon, 17.0).text_color(move || theme().muted_foreground))
        .child(body)
        .child(actions.child(icon_button(
            Icon::ChevronRight,
            t!("core6_resource_open", name = label),
            || false,
            || false,
            move || crate::navigate(slug),
        )))
}

fn resource_row(item: &Resource) -> View {
    let target_info = if item.kind == "server" && item.id != "local" {
        ("servers_ui.tab_servers", "resources", Icon::Services)
    } else {
        target(&item.kind)
    };
    let detail = if item.detail.trim().is_empty() {
        SharedString::from(item.id.clone())
    } else {
        SharedString::from(format!("{} · {}", item.id, item.detail))
    };
    let status = match (item.kind.as_str(), item.status.as_str()) {
        ("certificate", "critical") => ("certificate.expired", Tone::Danger),
        (_, status) => state_label(status),
    };
    row_with_target(
        target_info,
        Some(SharedString::from(item.name.clone())),
        detail,
        status,
        (!item.id.is_empty()).then(|| SharedString::from(item.id.clone())),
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
    inspect_interval_secs: Signal<i64>,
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
            inspect_interval_secs: signal(0),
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
        self.inspect_interval_secs.set(0);
        self.private_key.set(String::new());
    }

    fn fill_from(self, item: &ServerItem) {
        self.name.set(item.name.clone());
        self.host.set(item.host.clone());
        self.port.set(item.port.to_string());
        self.username.set(item.username.clone());
        self.group_name.set(item.group_name.clone());
        self.enabled.set(item.enabled);
        self.inspect_interval_secs.set(item.inspect_interval_secs);
        self.private_key.set(String::new());
    }

    fn interval_choices(self, busy: impl Fn() -> bool + Copy + 'static) -> View {
        let current = self.inspect_interval_secs.get_untracked();
        let custom = (!INSPECT_INTERVALS.contains(&current)).then_some(current);
        view().child(
            chip_group().children(
                INSPECT_INTERVALS
                    .into_iter()
                    .chain(custom)
                    .map(move |secs| {
                        filter_chip(
                            humanize_interval(secs),
                            move || self.inspect_interval_secs.get() == secs,
                            move || {
                                if !busy() {
                                    self.inspect_interval_secs.set(secs);
                                }
                            },
                        )
                    }),
            ),
        )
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
    status_filter: Signal<&'static str>,
    summary: Signal<Option<ServerSummary>>,
    notice: Signal<Option<(SharedString, Tone)>>,
    selected_server: Signal<Option<i64>>,
    inspection_request: Signal<u64>,
    inspections: Signal<Option<InspectionPanel>>,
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
        if let Some(id) = self.selected_server.get_untracked() {
            self.load_inspections(id);
        }
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<ServerListData>(SERVERS_API).await {
                Ok(data) => {
                    self.can_manage_servers.set(data.can_manage);
                    let selected = self.selected_server.get_untracked();
                    if let Some(sid) = selected
                        && !data.items.iter().any(|s| s.id == sid)
                    {
                        self.selected_server.set(None);
                        self.inspections.set(None);
                    }
                    if self.group_filter.with_untracked(|group| {
                        !group.is_empty()
                            && !data.items.iter().any(|s| s.group_name.trim() == group)
                    }) {
                        self.group_filter.set(String::new());
                    }
                    self.servers.set(data.items);
                    self.servers_loaded.set(true);
                    self.summary.set(None);
                    match crate::api_get_authed::<ServerSummary>(&format!("{SERVERS_API}/summary"))
                        .await
                    {
                        Ok(summary) => self.summary.set(Some(summary)),
                        Err(err) => self.error.set(Some(err.into())),
                    }
                }
                Err(err) => self.error.set(Some(err.into())),
            }
            self.pending.set(false);
        });
    }

    fn load_inspections(self, server_id: i64) {
        let request = self.inspection_request.get_untracked().wrapping_add(1);
        self.inspection_request.set(request);
        self.inspections.set(None);
        self.selected_server.set(Some(server_id));
        crate::spawn_root(self.owner, async move {
            let current = || {
                self.inspection_request.get_untracked() == request
                    && self.selected_server.get_untracked() == Some(server_id)
                    && self.tab.get_untracked().is_servers()
            };
            let metrics = crate::api_get_authed::<MetricsData>(&format!(
                "{SERVERS_API}/{server_id}/metrics?range=24h"
            ))
            .await;
            if !current() {
                return;
            }
            let history = crate::api_get_authed::<InspectionListData>(&format!(
                "{SERVERS_API}/{server_id}/inspections"
            ))
            .await;
            if !current() {
                return;
            }
            let error = history
                .as_ref()
                .err()
                .or_else(|| metrics.as_ref().err())
                .cloned();
            let history = history.map(|data| data.items).unwrap_or_default();
            let points = trend_points(&history, metrics.map(|data| data.items).unwrap_or_default());
            self.inspections.set(Some(InspectionPanel {
                history,
                points,
                error,
            }));
        });
    }

    fn subscribe(self, enabled: bool) {
        if self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        self.error.set(None);
        self.notice.set(None);
        crate::spawn_root(self.owner, async move {
            let result = crate::api_put_authed::<serde_json::Value>(
                "/api/v1/events/daily-subscription",
                &json!({"enabled":enabled}),
            )
            .await;
            match result {
                Ok(_) => {
                    self.digest.update(|digest| {
                        if let Some(value) = digest {
                            value.subscribed = Some(enabled);
                        }
                    });
                    let notice = if enabled {
                        t!("core5_report_subscribed")
                    } else {
                        t!("core5_report_unsubscribed")
                    };
                    self.notice.set(Some((notice.into(), Tone::Success)));
                }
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
            "inspect_interval_secs": self.form.inspect_interval_secs.get_untracked(),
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
                        self.inspections.set(None);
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
                    self.inspections.set(None);
                    self.selected_server.set(Some(id));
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
            *groups.entry(item.kind.as_str()).or_insert(0usize) += 1;
        }
        let mut chips = chip_group();
        let total = data.items.len();
        let filtered = groups.get(filter.as_str()).copied().unwrap_or(total);
        let (mut ok_count, mut warn_count, mut danger_count) = (0usize, 0usize, 0usize);
        for item in &data.items {
            match state_label(&item.status).1 {
                Tone::Success => ok_count += 1,
                Tone::Warning => warn_count += 1,
                Tone::Danger => danger_count += 1,
                _ => {}
            }
        }
        if total > 0 {
            chips = chips.child(filter_chip(
                t!("core6_resource_all", count = total),
                move || self.filter.with(String::is_empty),
                move || {
                    self.page.set(0);
                    self.filter.set(String::new());
                },
            ));
        }
        for (kind, count) in groups {
            let active = filter == kind;
            let key = if kind == "server" {
                "servers_ui.tab_servers"
            } else {
                target(kind).0
            };
            let kind = kind.to_owned();
            chips = chips.child(filter_chip(
                format!("{} {count}", t!(key)),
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
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(status_badge(
                        t!("core2_resources_total", count = total),
                        || Tone::Info,
                    ))
                    .child(status_badge(
                        t!("core2_resources_ok", count = ok_count),
                        || Tone::Success,
                    ))
                    .child(status_badge(
                        t!("core2_resources_warn", count = warn_count),
                        || Tone::Warning,
                    ))
                    .child(status_badge(
                        t!("core2_resources_error", count = danger_count),
                        || Tone::Danger,
                    )),
            )
            .child(chips);
        if data.docker_unavailable {
            panel = panel.child(inline_alert(
                t!("core6_resource_docker_unavailable"),
                || Tone::Warning,
            ));
        }
        if !data.limited.is_empty() {
            let names = data
                .limited
                .iter()
                .map(|kind| {
                    t!(if kind == "server" {
                        "servers_ui.tab_servers"
                    } else {
                        target(kind).0
                    })
                })
                .collect::<Vec<_>>()
                .join(&t!("core6_list_separator"));
            panel = panel.child(muted_text(t!("core6_resource_limited", names = names)));
        }
        if filtered == 0 {
            let reset_label = if !self.query.get().trim().is_empty() || !filter.is_empty() {
                t!("core3_resources_reset_filters")
            } else {
                nsh_core::t!("common.refresh")
            };
            let empty_action = button_secondary_state(
                reset_label,
                move || self.pending.get(),
                move || {
                    self.query.set(String::new());
                    self.filter.set(String::new());
                    self.load_inventory_or_report(Tab::Inventory, 0);
                },
            );
            return panel.child(empty_state(
                t!("core6_resource_empty"),
                Some(t!("core3_resources_empty_desc")),
                Some(empty_action.into_element()),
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
                        t!("audit.prev"),
                        move || page == 0,
                        move || self.page.set(page.saturating_sub(1)),
                    ))
                    .child(button_secondary_state(
                        t!("audit.next"),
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
            controls = controls
                .child(status_badge(
                    t!(if on {
                        "core6_report_subscribed"
                    } else {
                        "core6_report_unsubscribed"
                    }),
                    move || if on { Tone::Success } else { Tone::Muted },
                ))
                .child(button_secondary_state(
                    busy_label(
                        t!(if on {
                            "core6_report_unsubscribe"
                        } else {
                            "core6_report_subscribe"
                        }),
                        t!("infra4_processing"),
                        move || self.pending.get(),
                    ),
                    move || self.pending.get(),
                    move || self.subscribe(!on),
                ));
        }
        let attention = digest.lines.iter().filter(|line| line.attention).count();
        let healthy = digest.lines.len().saturating_sub(attention);
        let mut panel = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(toolbar(
                paragraph(format!("{} · UTC+8", digest.date)),
                controls,
            ));
        if !digest.lines.is_empty() {
            panel = panel.child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(status_badge(
                        t!("core2_resources_total", count = digest.lines.len()),
                        || Tone::Info,
                    ))
                    .child(status_badge(
                        t!("core2_resources_ok", count = healthy),
                        || Tone::Success,
                    ))
                    .child(status_badge(
                        t!("core2_resources_warn", count = attention),
                        || Tone::Warning,
                    )),
            );
        }
        if digest.subscribed == Some(true) {
            panel = panel.child(muted_text(t!("core6_report_schedule")));
        }
        if digest.lines.is_empty() {
            let empty_action = button_secondary_state(
                nsh_core::t!("common.refresh"),
                move || self.pending.get(),
                move || self.load_inventory_or_report(Tab::Report, self.days_ago.get_untracked()),
            );
            return panel.child(empty_state(
                t!("core6_report_empty"),
                Some(t!("core3_resources_report_empty_desc")),
                Some(empty_action.into_element()),
            ));
        }
        panel
            .child(table_panel().children(digest.lines.iter().map(|line| {
                row_with_target(
                    target(&line.kind),
                    None,
                    SharedString::from(line.detail.clone()),
                    if line.attention {
                        ("core6_status_attention", Tone::Warning)
                    } else {
                        ("servers_ui.status_ok", Tone::Success)
                    },
                    None,
                )
            })))
            .child(muted_text(t!("core6_report_retained_scope")))
    }

    fn servers_panel(self, items: &[ServerItem], wide: bool) -> View {
        let active_group = self.group_filter.get();
        let groups = collect_groups(items);
        let filtered = filter_servers(items, &active_group, self.status_filter.get());
        let can_manage = self.can_manage_servers.get();
        let busy = move || self.pending.get();

        let mut panel = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(SECTION_GAP));
        if let Some(summary) = self.summary.get() {
            let badges = chip_group()
                .child(status_badge(
                    t!("servers_ui.summary_total", count = summary.total),
                    || Tone::Info,
                ))
                .child(status_badge(
                    t!("servers_ui.summary_ok", count = summary.ok),
                    || Tone::Success,
                ))
                .child(status_badge(
                    t!("servers_ui.summary_error", count = summary.error),
                    || Tone::Danger,
                ))
                .child(status_badge(
                    t!("servers_ui.summary_unknown", count = summary.unknown),
                    || Tone::Muted,
                ));
            let last = summary
                .last_inspect_at
                .map(stamp)
                .unwrap_or_else(|| t!("servers_ui.never_checked"));
            panel = panel.child(toolbar(
                badges,
                muted_text(t!("servers_ui.summary_last", time = last.as_str())),
            ));
        }

        if !self.servers_loaded.get() && self.pending.get() {
            return panel.child(loading_state(t!("servers_ui.loading")));
        }

        if items.is_empty() {
            if self.error.with(Option::is_some) {
                return panel;
            }
            let next = if can_manage {
                button_primary_state(t!("servers_ui.add"), busy, move || self.open_create())
            } else {
                button_secondary_state(t!("common.refresh"), busy, move || self.load_servers())
            };
            return panel.child(empty_state(
                t!("servers_ui.empty_title"),
                Some(t!("servers_ui.empty_desc")),
                Some(next.into_element()),
            ));
        }

        let mut statuses = chip_group();
        for (status, label) in [
            ("", t!("servers_ui.status_all")),
            ("ok", t!("servers_ui.status_ok")),
            ("error", t!("servers_ui.status_error")),
            ("unknown", t!("servers_ui.status_unknown")),
        ] {
            let count = items
                .iter()
                .filter(|s| status.is_empty() || s.last_status == status)
                .count();
            statuses = statuses.child(filter_chip(
                format!("{label} {count}"),
                move || self.status_filter.get() == status,
                move || self.status_filter.set(status),
            ));
        }
        if groups.is_empty() {
            panel = panel.child(statuses);
        } else {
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
                chips = chips.child(filter_chip(
                    format!("{group} {count}"),
                    move || active,
                    move || self.group_filter.set(group.clone()),
                ));
            }
            panel = panel.child(toolbar(statuses, chips));
        }

        if filtered.is_empty() {
            let clear_action = button_secondary_state(
                t!("core3_servers_clear_filters"),
                || false,
                move || {
                    self.group_filter.set(String::new());
                    self.status_filter.set("");
                },
            );
            return panel.child(empty_state(
                t!("servers_ui.filtered_empty"),
                Some(t!("core3_servers_filtered_desc")),
                Some(clear_action.into_element()),
            ));
        }

        let mut table = table_panel();
        if wide {
            table = table.child(
                table_head()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(t!("servers_ui.col_name"))),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(t!("servers_ui.col_host"))),
                    )
                    .child(view().w(px(76.0)).child(th(t!("servers_ui.col_status"))))
                    .child(
                        view()
                            .w(px(154.0))
                            .child(th(t!("servers_ui.col_last_check"))),
                    )
                    .child(view().w(px(164.0)).child(th(t!("servers_ui.col_actions")))),
            );
        }

        let selected = self.selected_server.get();
        let mut detail = None;
        for item in filtered {
            if selected == Some(item.id) {
                detail = Some(item);
            }
            let id = item.id;
            let name_for_inspect = item.name.clone();
            let (status_text, status_tone) = server_status_tone(&item.last_status);
            let group_label = if item.group_name.trim().is_empty() {
                t!("servers_ui.group_ungrouped")
            } else {
                item.group_name.clone()
            };
            let last_check = item
                .last_inspect_at
                .map(stamp)
                .unwrap_or_else(|| t!("servers_ui.never_checked"));
            let schedule_tone = if item.inspect_interval_secs > 0 {
                Tone::Info
            } else {
                Tone::Muted
            };
            let schedule = t!(
                "servers_ui.schedule",
                interval = humanize_interval(item.inspect_interval_secs)
            );
            let host_port = SharedString::from(format!("{}:{}", item.host, item.port));
            let host = SharedString::from(item.host.clone());
            let copy_host = copy_button(t!("servers_ui.col_host"), move || host.clone());

            let mut name_col = view()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(with_text_tooltip(td(item.name.clone()), item.name.clone()));
            if !item.enabled {
                name_col = name_col.child(status_badge(t!("servers_ui.status_disabled"), || {
                    Tone::Danger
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
                    busy,
                    move || self.load_inspections(id),
                ))
                .child(icon_button(
                    Icon::Pencil,
                    t!("servers_ui.edit"),
                    || false,
                    move || busy() || !can_manage,
                    move || {
                        self.servers.with_untracked(|servers| {
                            if let Some(server) = servers.iter().find(|s| s.id == id) {
                                self.open_edit(server);
                            }
                        })
                    },
                ))
                .child(
                    icon_button_danger(
                        Icon::Trash2,
                        t!("servers_ui.delete"),
                        move || busy() || !can_manage,
                        move || {
                            self.dialog_error.set(None);
                            self.dialog.set(Some(ServerDialog::Delete(id)));
                        },
                    )
                    .disabled(move || busy() || !can_manage)
                    .tooltip(text_tooltip(t!("servers_ui.delete"))),
                );

            let row_el = if wide {
                table_row()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(3.0))
                            .child(name_col)
                            .child(td_muted(group_label)),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                action_group()
                                    .child(
                                        with_text_tooltip(td_mono(host_port.clone()), host_port)
                                            .flex_1(),
                                    )
                                    .child(copy_host),
                            )
                            .child(td_muted(item.username.clone())),
                    )
                    .child(
                        view()
                            .w(px(76.0))
                            .child(status_badge(t!(status_text), move || status_tone)),
                    )
                    .child(
                        view()
                            .w(px(154.0))
                            .flex_col()
                            .gap(px(3.0))
                            .child(td_muted(last_check))
                            .child(status_badge(schedule, move || schedule_tone)),
                    )
                    .child(view().w(px(164.0)).child(actions))
            } else {
                table_row().child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(5.0))
                        .child(toolbar(
                            name_col,
                            status_badge(t!(status_text), move || status_tone),
                        ))
                        .child(toolbar(
                            {
                                let address = SharedString::from(format!(
                                    "{}@{host_port} · {group_label}",
                                    item.username
                                ));
                                with_text_tooltip(td_muted(address.clone()), address)
                            },
                            copy_host,
                        ))
                        .child(
                            action_group()
                                .child(muted_text(t!("servers_ui.summary_last", time = last_check)))
                                .child(status_badge(schedule, move || schedule_tone)),
                        )
                        .child(actions),
                )
            };
            table = table.child(row_el);
        }
        panel = panel.child(table);

        if let Some(server) = detail {
            panel = panel.child(
                self.inspections
                    .with(|data| self.inspection_card(server, data.as_ref(), wide)),
            );
        }

        panel
    }

    fn inspection_card(
        self,
        server: &ServerItem,
        panel: Option<&InspectionPanel>,
        wide: bool,
    ) -> View {
        let history = panel
            .map(|data| data.history.as_slice())
            .unwrap_or_default();
        let latest = history.first().or(server.latest_inspection.as_ref());
        let mut body = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(SECTION_GAP));

        if let Some(data) = panel {
            if let Some(error) = &data.error {
                body = body.child(error_state(error.clone()));
            }
            if !data.points.is_empty() {
                body = body.child(trend_panel(&data.points, wide));
            } else if latest.is_none() && data.error.is_none() {
                let id = server.id;
                let name = server.name.clone();
                body = body.child(empty_state(
                    t!("servers_ui.inspect_history_title"),
                    Some(t!("servers_ui.inspect_empty")),
                    Some(if self.can_manage_servers.get() {
                        button_secondary_state(
                            t!("servers_ui.inspect"),
                            move || self.pending.get(),
                            move || self.inspect_server(id, name.clone()),
                        )
                        .into_element()
                    } else {
                        button_secondary_state(
                            t!("common.refresh"),
                            move || self.pending.get(),
                            move || self.load_inspections(id),
                        )
                        .into_element()
                    }),
                ));
            }
        } else {
            body = body.child(loading_state(t!("core3_servers_inspect_loading")));
        }

        if let Some(ins) = latest {
            let (st_text, st_tone) = server_status_tone(&ins.status);
            body = body.child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(status_badge(t!(st_text), move || st_tone))
                    .child(td_muted(t!(
                        "servers_ui.summary_last",
                        time = stamp(ins.created_at)
                    ))),
            );
            if !ins.error.trim().is_empty() {
                body = body.child(error_state(ins.error.clone()));
            }
            if let Some(data) = parse_inspection_data(ins) {
                let load = |value: Option<f64>| {
                    value
                        .map(|v| format!("{v:.2}"))
                        .unwrap_or_else(|| "—".into())
                };
                let load_text = format!(
                    "{} / {} / {}",
                    load(data.load1),
                    load(data.load5),
                    load(data.load15)
                );
                let grid = form_grid()
                    .child(form_cell(kv_row(
                        t!("servers_ui.inspect_hostname"),
                        data.hostname.clone().unwrap_or_else(|| "—".into()),
                    )))
                    .child(form_cell(kv_row(
                        t!("servers_ui.inspect_kernel"),
                        data.kernel.clone().unwrap_or_else(|| "—".into()),
                    )))
                    .child(form_cell(kv_row(
                        t!("servers_ui.inspect_uptime"),
                        data.uptime_secs
                            .map(format_uptime)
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
                    .child(form_cell({
                        let state = data.systemd_state.as_deref().unwrap_or_default();
                        let (label, tone) = match state {
                            "running" => (t!("ops.filter_running"), Tone::Success),
                            "degraded" => (t!("core6_status_degraded"), Tone::Warning),
                            "initializing" | "starting" | "stopping" | "maintenance" => {
                                (state.to_owned(), Tone::Warning)
                            }
                            "offline" => (t!("core4_net_state_down"), Tone::Danger),
                            "" | "unknown" => (t!("servers_ui.status_unknown"), Tone::Muted),
                            other => (other.to_owned(), Tone::Muted),
                        };
                        action_group()
                            .child(td_muted(t!("servers_ui.inspect_systemd")))
                            .child(status_badge(label, move || tone))
                    }));
                body = body.child(grid);
            }
        }

        if !history.is_empty() {
            let rows = history.iter().take(TREND_POINTS).map(|item| {
                let (st_text, st_tone) = server_status_tone(&item.status);
                let summary = if item.status == "ok" {
                    parse_inspection_data(item)
                        .and_then(|d| {
                            d.load1
                                .map(|load| t!("core6_resource_load", load = format!("{load:.2}")))
                                .or_else(|| d.hostname.clone())
                        })
                        .unwrap_or_else(|| t!("core6_resource_check_complete"))
                } else {
                    item.error.clone()
                };
                table_row()
                    .flex_wrap()
                    .child(status_badge(t!(st_text), move || st_tone))
                    .child(td_muted(stamp(item.created_at)))
                    .child(
                        with_text_tooltip(td(summary.clone()), summary)
                            .flex_1()
                            .min_w(px(120.0)),
                    )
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
                let badge = if edit_id.is_some() {
                    t!("dlgcore_edit")
                } else {
                    t!("dlgcore_new")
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
                                })
                                .readonly(busy),
                                None,
                            )))
                            .child(form_cell(field_group(
                                t!("servers_ui.field_group"),
                                text_field(
                                    t!("servers_ui.field_group_ph"),
                                    form.group_name,
                                    move |v| form.group_name.set(v),
                                )
                                .readonly(busy),
                                None,
                            ))),
                    )
                    .child(
                        form_grid()
                            .child(form_cell(field_group(
                                t!("servers_ui.field_host"),
                                text_field(t!("servers_ui.field_host_ph"), form.host, move |v| {
                                    form.host.set(v)
                                })
                                .readonly(busy),
                                None,
                            )))
                            .child(form_cell(field_group(
                                t!("servers_ui.field_port"),
                                text_field(t!("servers_ui.field_port_ph"), form.port, move |v| {
                                    form.port.set(v)
                                })
                                .readonly(busy),
                                None,
                            ))),
                    )
                    .child(field_group(
                        t!("servers_ui.field_username"),
                        text_field(
                            t!("servers_ui.field_username_ph"),
                            form.username,
                            move |v| form.username.set(v),
                        )
                        .readonly(busy)
                        .on_submit(move |_: &str| self.submit_form(edit_id)),
                        None,
                    ))
                    .child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                checkbox()
                                    .checked(move || form.enabled.get())
                                    .disabled(busy)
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
                            .child(status_badge(
                                move || {
                                    if form.enabled.get() {
                                        t!("core2_status_enabled")
                                    } else {
                                        t!("core2_status_disabled")
                                    }
                                },
                                move || {
                                    if form.enabled.get() {
                                        Tone::Success
                                    } else {
                                        Tone::Danger
                                    }
                                },
                            )),
                    )
                    .child(field_group(
                        t!("servers_ui.field_interval"),
                        form.interval_choices(busy),
                        None,
                    ))
                    .child(field_group(
                        t!("servers_ui.field_key"),
                        text_field(key_ph, form.private_key, move |v| form.private_key.set(v))
                            .readonly(busy)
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
                        busy_label(t!("servers_ui.save"), t!("core5_saving"), busy),
                        busy,
                        move || self.submit_form(edit_id),
                    ));
                modal_frame(
                    ModalFrame::new(title, 560.0, close, body)
                        .subtitle(t!("core3_servers_form_desc"))
                        .badge(badge, Tone::Info)
                        .footer(footer),
                )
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
                let subtitle = if addr.is_empty() {
                    name.clone()
                } else {
                    format!("{name} · {addr}")
                };
                let mut body = view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(SECTION_GAP));
                if let Some(item) = &target_item {
                    let (status_text, status_tone) = server_status_tone(&item.last_status);
                    let mut badges =
                        action_group().child(status_badge(t!(status_text), move || status_tone));
                    if !item.enabled {
                        badges = badges
                            .child(status_badge(t!("servers_ui.status_disabled"), || {
                                Tone::Danger
                            }));
                    }
                    body = body.child(badges);
                }
                let body = body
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
                    .child(danger_confirm_button(
                        t!("servers_ui.confirm_delete"),
                        t!("infra4_deleting"),
                        busy,
                        move || self.confirm_delete(id, name.clone()),
                    ));
                modal_frame(
                    ModalFrame::new(t!("servers_ui.delete"), 440.0, close, body)
                        .subtitle(subtitle)
                        .badge(t!("chrome2_command_danger"), Tone::Danger)
                        .footer(footer),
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
        status_filter: signal(""),
        summary: signal(None),
        notice: signal(None),
        selected_server: signal(None),
        inspection_request: signal(0),
        inspections: signal(None),
        dialog: signal(None),
        dialog_error: signal(None),
        form: ServerForm::new(),
    };
    crate::command_ui::bridge_message_tone(st.notice);
    st.load_inventory_or_report(Tab::Inventory, 0);
    let busy = move || st.pending.get();
    let panel_ref = element_ref();
    let tabs = module_tabs(
        t!("nav.resources"),
        panel_ref,
        [
            ModuleTab::new(Tab::Inventory, t!("servers_ui.tab_inventory")),
            ModuleTab::new(Tab::Report, t!("servers_ui.tab_report")),
            ModuleTab::new(Tab::Servers, t!("servers_ui.tab_servers")),
        ],
        move || Some(st.tab.get()),
        move |next| match next {
            Tab::Inventory => st.load_inventory_or_report(Tab::Inventory, 0),
            Tab::Report => st.load_inventory_or_report(Tab::Report, 0),
            Tab::Servers => {
                st.notice.set(None);
                st.load_servers();
            }
        },
    );
    let actions = dynamic(move || match st.tab.get() {
        Tab::Report => action_group()
            .child(button_secondary_state(
                t!("core6_report_previous_day"),
                move || busy() || st.days_ago.get() >= 30,
                move || st.load_inventory_or_report(Tab::Report, st.days_ago.get_untracked() + 1),
            ))
            .child(button_secondary_state(
                t!("core6_report_today"),
                move || busy() || st.days_ago.get() == 0,
                move || st.load_inventory_or_report(Tab::Report, 0),
            ))
            .child(button_secondary_state(
                t!("core6_report_next_day"),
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
                t!("core6_report_refresh"),
                || false,
                busy,
                move || st.load_inventory_or_report(Tab::Report, st.days_ago.get_untracked()),
            )),
        Tab::Inventory => action_group()
            .child(
                view()
                    .w(move || px(if wide.get() { 280.0 } else { 180.0 }))
                    .max_w_full()
                    .child(
                        text_field(t!("core6_resource_search_hint"), st.query, move |s| {
                            st.query.set(s)
                        })
                        .readonly(busy)
                        .on_submit(move |_: &str| st.load_inventory_or_report(Tab::Inventory, 0)),
                    ),
            )
            .child(icon_button(
                Icon::Search,
                t!("core6_resource_search"),
                || false,
                busy,
                move || st.load_inventory_or_report(Tab::Inventory, 0),
            ))
            .child(icon_button(
                Icon::Refresh,
                t!("core3_resources_reset_filters"),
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
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(view().flex_1().min_w(px(200.0)).child(tabs))
                    .child(actions),
            )
            .child(dynamic(move || st.error.get().map(error_state)))
            .child(when(
                move || {
                    busy()
                        && st.dialog.with(Option::is_none)
                        && match st.tab.get() {
                            Tab::Servers => st.servers_loaded.get(),
                            Tab::Report => st.digest.with(Option::is_some),
                            Tab::Inventory => false,
                        }
                },
                || status_badge(t!("infra4_processing"), || Tone::Info),
            ))
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .role(AccessibilityRole::TabPanel)
                    .element_ref(&panel_ref)
                    .child(dynamic(move || match st.tab.get() {
                        Tab::Servers => {
                            st.servers.with(|items| st.servers_panel(items, wide.get()))
                        }
                        Tab::Report => {
                            if let Some(panel) =
                                st.digest.with(|d| d.as_ref().map(|d| st.report_panel(d)))
                            {
                                panel
                            } else if busy() {
                                loading_state(t!("core3_resources_report_loading"))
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
                                loading_state(t!("core3_resources_inventory_loading"))
                            } else {
                                view()
                            }
                        }
                    })),
            )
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
            inspect_interval_secs: 0,
            last_inspect_at: None,
            last_status: "unknown".into(),
            last_detail: String::new(),
            latest_inspection: None,
        }
    }

    #[test]
    fn humanizes_intervals_without_rounding_custom_values() {
        crate::with_page_owner(|| {
            let messages = [
                ("common.close", "Off"),
                ("core6_duration_hours", "%{n} h"),
                ("core6_duration_minutes", "%{n} min"),
                ("common.duration_seconds", "%{n} s"),
            ]
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
            nsh_core::i18n::add_translations([("en".into(), messages)].into());
            assert_eq!(humanize_interval(0), "Off");
            assert_eq!(humanize_interval(300), "5 min");
            assert_eq!(humanize_interval(21_600), "6 h");
            assert_eq!(humanize_interval(90), "90 s");
            assert_eq!(humanize_interval(5400), "90 min");
            assert_eq!(humanize_interval(86_400), "24 h");
        });
    }

    fn sample_inspection(id: i64, created_at: i64, status: &str) -> InspectionItem {
        InspectionItem {
            id,
            server_id: 1,
            created_at,
            status: status.into(),
            data: Some(InspectionData {
                mem_total_bytes: Some(8),
                mem_available_bytes: Some(2),
                disk_total_bytes: Some(20),
                disk_free_bytes: Some(15),
                load1: Some(id as f64),
                ..InspectionData::default()
            }),
            data_json: String::new(),
            error: String::new(),
        }
    }

    #[test]
    fn trend_preserves_older_history_gaps_and_same_second_samples() {
        let history = [
            sample_inspection(4, 200_000, "ok"),
            sample_inspection(3, 200_000, "ok"),
            sample_inspection(2, 90_000, "error"),
            sample_inspection(1, 100, "ok"),
        ];
        let metrics = [0.25, 0.5].map(|load1| MetricPoint {
            created_at: 200_000,
            load1: Some(load1),
            ..MetricPoint::default()
        });
        let points = trend_points(&history, metrics.into());
        assert_eq!(points[0].mem_used_pct, Some(75.0));
        assert_eq!(points[0].disk_used_pct, Some(25.0));
        assert_eq!(
            points[1],
            MetricPoint {
                created_at: 90_000,
                ..MetricPoint::default()
            }
        );
        assert_eq!(
            points.iter().map(|p| p.load1).collect::<Vec<_>>(),
            [Some(1.0), None, Some(0.25), Some(0.5)]
        );
    }

    #[test]
    fn trend_uses_latest_twenty_when_snapshots_differ() {
        let history: Vec<_> = (1..=23)
            .rev()
            .map(|id| sample_inspection(id, id, "ok"))
            .collect();
        let points = trend_points(
            &history,
            vec![MetricPoint {
                created_at: 22,
                ..MetricPoint::default()
            }],
        );
        assert_eq!(points.len(), 20);
        assert_eq!(points[0].load1, Some(4.0));
        assert_eq!(points[19].load1, Some(23.0));
        assert_eq!(used_percent(Some(0), Some(0)), None);
        assert_eq!(used_percent(Some(12), None), None);
        assert_eq!(used_percent(Some(12), Some(13)), Some(0.0));
        assert_eq!(trend_value(None, true), None);
        assert_eq!(trend_value(Some(f64::NAN), true), None);
        assert_eq!(trend_value(Some(-1.0), false), None);
        assert_eq!(trend_value(Some(0.0), true), Some(0.0));
        assert_eq!(trend_value(Some(140.0), true), Some(100.0));
        assert_eq!(trend_value(Some(140.0), false), Some(140.0));
    }

    #[test]
    fn groups_filters_tabs_and_status_tone() {
        assert!(Tab::Inventory.is_inventory() && !Tab::Inventory.is_servers());
        assert!(Tab::Report.is_report() && !Tab::Report.is_inventory());
        assert!(Tab::Servers.is_servers() && !Tab::Servers.is_report());

        assert_eq!(server_status_tone("ok").1, Tone::Success);
        assert_eq!(server_status_tone("error").1, Tone::Danger);
        assert_eq!(server_status_tone("unknown").1, Tone::Muted);
        assert_eq!(state_label("error").1, Tone::Danger);

        let mut list = vec![
            sample_server(1, "a", "prod"),
            sample_server(2, "b", ""),
            sample_server(3, "c", "edge"),
            sample_server(4, "d", "prod"),
        ];
        assert_eq!(collect_groups(&list), vec!["edge", "prod"]);
        list[0].last_status = "ok".into();
        list[2].last_status = "error".into();
        assert_eq!(filter_servers(&list, "", "").len(), 4);
        assert_eq!(filter_servers(&list, "prod", "unknown"), [&list[3]]);
        assert!(filter_servers(&list, "prod", "error").is_empty());
        assert_eq!(filter_servers(&list, "", "error"), [&list[2]]);
        let prod = filter_servers(&list, "prod", "");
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
