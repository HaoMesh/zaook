//! 独立防火墙页面。刷新只读取系统状态，重载与启停都需要明确确认。
//! 页内子 Tab 承载端口规则、IP 封禁、端口转发、Docker 映射端口卫士与安全体检报告。
mod guard;
use guard::{GuardEditor, GuardStatus, guard_view};
mod fail2ban;
mod findings;
mod geoip;
mod system;
use std::{net::IpAddr, rc::Rc};

use nsh_base::{
    SelectEntry, SelectItem, alert_dialog, checkbox, radio, radio_group, select, tab, table,
    table_body, table_cell, table_head, table_header, table_row, tabs, theme,
};
use nsh_core::{prelude::*, t};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    icons::{Icon, ui_icon},
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
        field_group, icon_button_danger, inline_alert, modal_frame, status_badge, text_field,
    },
    ui_layout::{
        SECTION_GAP, action_group, chip_group, empty_state, error_state, form_cell, form_grid,
        loading_state, page_shell, section, table_panel, td, td_mono, td_muted, th, toolbar,
    },
};

use crate::backup_ui::format_time;
use crate::website_ui::feedback::{copyable, danger_confirm, tip, with_tip};

const API: &str = "/api/v1/firewalls";
const SECURITY: &str = "/api/v1";
const BULK_MAX_LINES: usize = 200;
const MAX_PORT_TOKENS: usize = 64;

/// 浏览器端导出规则文本；非 wasm 预览构建下明确返回错误，不伪造下载成功。
#[cfg(target_arch = "wasm32")]
fn download_text(name: &str, text: &str) -> Result<(), String> {
    use wasm_bindgen::{JsValue, prelude::wasm_bindgen};

    #[wasm_bindgen]
    extern "C" {
        type Blob;
        #[wasm_bindgen(constructor, catch)]
        fn new(parts: &js_sys::Array) -> Result<Blob, JsValue>;
        #[wasm_bindgen(js_name = HTMLAnchorElement)]
        type Anchor;
        #[wasm_bindgen(js_namespace = document, js_name = createElement, catch)]
        fn create_element(tag: &str) -> Result<Anchor, JsValue>;
        #[wasm_bindgen(method, setter = href)]
        fn set_href(this: &Anchor, value: &str);
        #[wasm_bindgen(method, setter = download)]
        fn set_download(this: &Anchor, value: &str);
        #[wasm_bindgen(method, catch)]
        fn click(this: &Anchor) -> Result<(), JsValue>;
        #[wasm_bindgen(js_namespace = URL, js_name = createObjectURL, catch)]
        fn object_url(blob: &Blob) -> Result<String, JsValue>;
        #[wasm_bindgen(js_namespace = URL, js_name = revokeObjectURL)]
        fn revoke(url: &str);
    }

    (|| -> Result<(), JsValue> {
        let parts = js_sys::Array::of1(&JsValue::from_str(text));
        let link = create_element("a")?;
        let blob = Blob::new(&parts)?;
        let url = object_url(&blob)?;
        link.set_href(&url);
        link.set_download(name);
        let result = link.click();
        nsh_core::prelude::set_timeout(std::time::Duration::from_secs(1), move || revoke(&url));
        result
    })()
    .map_err(|_| t!("firewall.export_failed").to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn download_text(_name: &str, _text: &str) -> Result<(), String> {
    Err(t!("firewall.export_failed").to_string())
}

type Resource<T> = Signal<Option<Result<Rc<T>, SharedString>>>;

fn load_resource<T: DeserializeOwned + PartialEq + 'static>(resource: Resource<T>, path: String) {
    resource.set(None);
    spawn(async move {
        let result = crate::api_get_authed::<T>(&path).await;
        resource.set(Some(result.map(Rc::new).map_err(Into::into)));
    });
}

fn retry_error(error: SharedString, retry: impl Fn() + 'static) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .items_start()
        .gap(px(8.0))
        .child(error_state(error))
        .child(button_secondary_state(
            t!("common.refresh"),
            || false,
            retry,
        ))
}

#[derive(Deserialize, PartialEq)]
struct Status {
    backend: String,
    available: bool,
    active: bool,
    rules: Vec<Rule>,
}

#[derive(Deserialize, PartialEq)]
struct Rule {
    id: String,
    action: String,
    protocol: String,
    port: String,
    source: String,
    comment: String,
}

impl Rule {
    fn action(&self) -> (String, Tone) {
        match self.action.as_str() {
            "allow" => (t!("firewall.allow"), Tone::Success),
            "deny" | "reject" => (t!("firewall.deny"), Tone::Danger),
            "limit" => (t!("firewall.limit"), Tone::Warning),
            _ => (t!("common.unknown"), Tone::Muted),
        }
    }

    fn source(&self) -> String {
        match self.source.as_str() {
            "Anywhere" | "*" | "" => t!("firewall.any"),
            "Anywhere (v6)" => t!("firewall.any_v6"),
            s => s.to_owned(),
        }
    }

    fn destination(&self) -> String {
        if let Some(service) = self.id.strip_prefix("service:") {
            t!("firewall.service", name = service)
        } else if self.port.is_empty() {
            t!("common.unknown")
        } else {
            self.port.clone()
        }
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct IpBan {
    id: i64,
    ip: String,
    reason: String,
    source: String,
    failed_count: i64,
    status: String,
    #[serde(default)]
    effective_status: String,
    plan: String,
    expires_at: Option<i64>,
    created_at: i64,
}

impl IpBan {
    fn state(&self) -> &str {
        if self.effective_status.is_empty() {
            &self.status
        } else {
            &self.effective_status
        }
    }

    fn badge(&self) -> (String, Tone) {
        match self.state() {
            "pending" => (t!("firewall.ban_status_pending"), Tone::Warning),
            "active" => (t!("firewall.ban_status_active"), Tone::Danger),
            "expired" => (t!("firewall.ban_status_expired"), Tone::Danger),
            _ => (t!("common.unknown"), Tone::Muted),
        }
    }

    fn source_badge(&self) -> (String, Tone) {
        match self.source.as_str() {
            "login" => (t!("firewall.ban_source_login"), Tone::Info),
            "ssh" => (t!("firewall.ban_source_ssh"), Tone::Info),
            "firewall" => (t!("firewall.ban_source_firewall"), Tone::Info),
            "manual" => (t!("firewall.ban_source_manual"), Tone::Info),
            _ => (t!("common.unknown"), Tone::Muted),
        }
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct BansData {
    items: Vec<IpBan>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Forward {
    id: i64,
    listen_port: i64,
    target_host: String,
    target_port: i64,
    protocol: String,
    enabled: bool,
    plan: String,
    applied: bool,
    created_at: i64,
}

#[derive(Clone, Deserialize, PartialEq)]
struct ForwardsData {
    items: Vec<Forward>,
    min_port: i64,
    max_port: i64,
}

#[derive(Clone, Deserialize, PartialEq)]
struct ScanItem {
    id: String,
    title: String,
    severity: String,
    status: String,
    detail: String,
    advice: String,
    suggestion: Option<Value>,
}

impl ScanItem {
    fn badge(&self) -> (String, Tone) {
        match self.status.as_str() {
            "pass" => (t!("firewall.scan_status_pass"), Tone::Success),
            "warning" => (t!("firewall.scan_status_warning"), Tone::Warning),
            "fail" => (t!("firewall.scan_status_fail"), Tone::Danger),
            _ => (t!("common.unknown"), Tone::Muted),
        }
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct ScanReport {
    id: i64,
    started_at: i64,
    finished_at: i64,
    score: i64,
    status: String,
    items: Vec<ScanItem>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct ScansData {
    items: Vec<ScanReport>,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
struct CrowdSecEngine {
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    service: String,
    #[serde(default)]
    version: String,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
struct CrowdSecBouncer {
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    service: String,
    #[serde(default)]
    name: String,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
struct CrowdSecDecision {
    id: i64,
    #[serde(default)]
    value: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    until: String,
    #[serde(default)]
    country: String,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
struct CrowdSecStatus {
    #[serde(default)]
    cscli_available: bool,
    #[serde(default)]
    engine: CrowdSecEngine,
    #[serde(default)]
    bouncer: CrowdSecBouncer,
    #[serde(default)]
    decisions: Vec<CrowdSecDecision>,
    #[serde(default)]
    decisions_truncated: bool,
    #[serde(default)]
    decisions_error: Option<String>,
    #[serde(default)]
    guide: Vec<String>,
}

fn now_secs() -> i64 {
    (nsh_core::time::unix_ms() / 1000.0) as i64
}

fn port_number(s: &str) -> Option<u16> {
    s.parse::<u16>()
        .ok()
        .filter(|&n| n > 0 && s.bytes().all(|b| b.is_ascii_digit()))
}

/// 将单个端口、闭区间（`a-b` 或 `a:b`）规范化为后端接受的 `a:b` 形式。
fn normalize_port_token(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (start, end) = match raw.split_once('-').or_else(|| raw.split_once(':')) {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (raw, None),
    };
    let a = port_number(start)?;
    match end {
        Some(end) => {
            let b = port_number(end)?;
            (a <= b).then(|| format!("{a}:{b}"))
        }
        None => Some(a.to_string()),
    }
}

/// 解析多端口与范围输入（`80,88`、`90-99,110-120`、`8000:9000`）。
/// 返回逐条规范化后的后端端口表达式；后端单条规则只接受单端口或区间，
/// 因此多个 token 会拆成多条规则分别提交，不伪装成单次请求。
fn parse_port_list(raw: &str) -> Result<Vec<String>, String> {
    let tokens: Vec<&str> = raw
        .split([',', '，', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return Err(t!("firewall.invalid_port").to_string());
    }
    if tokens.len() > MAX_PORT_TOKENS {
        return Err(t!("firewall.port_too_many", max = MAX_PORT_TOKENS).to_string());
    }
    tokens
        .into_iter()
        .map(|token| {
            normalize_port_token(token).ok_or_else(|| t!("firewall.invalid_port").to_string())
        })
        .collect()
}

fn port_feedback(raw: String) -> View {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return inline_alert(t!("firewall.port_hint_multi"), || Tone::Info);
    }
    match parse_port_list(trimmed) {
        Ok(ports) => inline_alert(
            t!(
                "firewall.port_valid_preview",
                count = ports.len(),
                ports = ports.join(", ")
            ),
            || Tone::Success,
        ),
        Err(reason) => inline_alert(reason, || Tone::Danger),
    }
}

/// 当前规则集中的去重端口列表，用于重载/批量变更确认展示影响范围。
fn rule_ports(status: &Status) -> String {
    let mut ports = Vec::new();
    for rule in &status.rules {
        let port = rule.port.trim();
        if port.is_empty() {
            continue;
        }
        if let Ok(parsed) = parse_port_list(port) {
            for token in parsed {
                if !ports.contains(&token) {
                    ports.push(token);
                }
            }
        } else if !ports.contains(&port.to_string()) {
            ports.push(port.to_string());
        }
    }
    join_affected_ports(&ports)
}

fn affected_ports(accepted: &[BulkAccepted]) -> String {
    let mut ports = Vec::new();
    for item in accepted {
        let port = item.port.trim();
        if port.is_empty() {
            continue;
        }
        if let Ok(parsed) = parse_port_list(port) {
            for token in parsed {
                if !ports.contains(&token) {
                    ports.push(token);
                }
            }
        } else if !ports.contains(&port.to_string()) {
            ports.push(port.to_string());
        }
    }
    join_affected_ports(&ports)
}

fn join_affected_ports(ports: &[String]) -> String {
    if ports.is_empty() {
        return t!("common.unknown").to_string();
    }
    const MAX_SHOWN: usize = 24;
    let shown = ports
        .iter()
        .take(MAX_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if ports.len() > MAX_SHOWN {
        format!("{shown} … (+{})", ports.len() - MAX_SHOWN)
    } else {
        shown
    }
}

/// 以批量导入格式导出当前已加载的规则，可再次经「导入规则」回填。
fn rules_export_text(status: &Status) -> String {
    let mut lines = vec!["# zaook 防火墙规则导出".to_string()];
    for rule in &status.rules {
        let mut line = format!(
            "{} {} {} {}",
            rule.action,
            rule.protocol,
            if rule.port.is_empty() {
                "-"
            } else {
                rule.port.as_str()
            },
            if rule.source.is_empty() {
                "any"
            } else {
                rule.source.as_str()
            }
        );
        if !rule.comment.trim().is_empty() {
            line.push_str(&format!(" # {}", rule.comment.trim()));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn valid_source(value: &str) -> bool {
    if matches!(value, "" | "*") {
        return true;
    }
    let (address, prefix) = value
        .split_once('/')
        .map_or((value, None), |(a, p)| (a, Some(p)));
    let Ok(ip) = address.parse::<IpAddr>() else {
        return false;
    };
    value.len() <= 64
        && prefix.is_none_or(|s| {
            s.bytes().all(|b| b.is_ascii_digit())
                && s.parse::<u8>()
                    .is_ok_and(|n| n <= if ip.is_ipv4() { 32 } else { 128 })
        })
}

#[derive(Clone, Copy, PartialEq)]
struct Editor {
    nftables: bool,
    action: Signal<SharedString>,
    protocol: Signal<SharedString>,
    port: Signal<String>,
    source: Signal<String>,
    comment: Signal<String>,
}

impl Editor {
    fn new(nftables: bool) -> Self {
        Self {
            nftables,
            action: signal("allow".into()),
            protocol: signal("tcp".into()),
            port: signal(String::new()),
            source: signal(String::new()),
            comment: signal(String::new()),
        }
    }

    /// 端口输入拆分为逐条后端规则载荷；多条端口对应多条规则。
    fn payloads(self) -> Result<Vec<Value>, String> {
        let ports = parse_port_list(&self.port.get_untracked())?;
        let source = self.source.get_untracked();
        let comment = self.comment.get_untracked();
        if !valid_source(source.trim()) {
            return Err(t!("firewall.invalid_source"));
        }
        if comment.contains(char::is_control) || comment.trim().chars().count() > 64 {
            return Err(t!("firewall.invalid_comment"));
        }
        if self.nftables && comment.trim().len() > 121 {
            return Err(t!("firewall.nft_comment"));
        }
        let action = self.action.get_untracked().to_string();
        let protocol = self.protocol.get_untracked().to_string();
        let source = source.trim().to_string();
        let comment = comment.trim().to_string();
        Ok(ports
            .into_iter()
            .map(|port| {
                json!({
                    "action": action,
                    "protocol": protocol,
                    "port": port,
                    "source": source,
                    "comment": comment,
                })
            })
            .collect())
    }
}

#[derive(Clone, Deserialize, PartialEq)]
struct BulkAccepted {
    #[serde(default)]
    line: usize,
    action: String,
    protocol: String,
    port: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    comment: String,
}

#[derive(Clone, Deserialize, PartialEq)]
struct BulkRejected {
    line: usize,
    raw: String,
    reason: String,
}

#[derive(Clone, Deserialize, PartialEq)]
struct BulkFailure {
    line: usize,
    reason: String,
}

#[derive(Clone, Deserialize, PartialEq)]
struct BulkResult {
    dry_run: bool,
    #[serde(default)]
    accepted: Vec<BulkAccepted>,
    #[serde(default)]
    rejected: Vec<BulkRejected>,
    #[serde(default)]
    skipped_duplicates: usize,
    #[serde(default)]
    applied: usize,
    #[serde(default)]
    failed: Vec<BulkFailure>,
}

impl BulkResult {
    fn can_apply(&self) -> bool {
        self.dry_run
            && self.failed.is_empty()
            && self.rejected.is_empty()
            && !self.accepted.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq)]
struct BulkEditor {
    lines: Signal<String>,
    preview: Signal<Option<Rc<BulkResult>>>,
    result: Signal<Option<Rc<BulkResult>>>,
}

impl BulkEditor {
    fn new() -> Self {
        Self {
            lines: signal(String::new()),
            preview: signal(None),
            result: signal(None),
        }
    }
}

fn bulk_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

#[derive(Clone, Copy, PartialEq)]
struct BanEditor {
    ip: Signal<String>,
    reason: Signal<String>,
    minutes: Signal<String>,
    confirm: Signal<bool>,
}

impl BanEditor {
    fn new(ip: String) -> Self {
        Self {
            ip: signal(ip),
            reason: signal(String::new()),
            minutes: signal(String::new()),
            confirm: signal(false),
        }
    }

    fn payload(self) -> Result<Value, String> {
        let ip = self.ip.get_untracked();
        let reason = self.reason.get_untracked();
        let minutes = self.minutes.get_untracked();
        let minutes = minutes.trim();
        if ip.trim().parse::<IpAddr>().is_err() {
            return Err(t!("firewall.ban_invalid_ip"));
        }
        let expires_at = if minutes.is_empty() {
            None
        } else {
            match minutes.parse::<i64>() {
                Ok(n) if (1..=525_600).contains(&n) => Some(now_secs() + n * 60),
                _ => return Err(t!("firewall.ban_invalid_duration")),
            }
        };
        if reason.contains(char::is_control) || reason.trim().chars().count() > 128 {
            return Err(t!("firewall.invalid_comment"));
        }
        Ok(json!({
            "ip": ip.trim(),
            "reason": reason.trim(),
            "source": "manual",
            "expires_at": expires_at,
            "confirm": self.confirm.get_untracked(),
        }))
    }
}

#[derive(Clone, Copy, PartialEq)]
struct ForwardEditor {
    listen_port: Signal<String>,
    target_host: Signal<String>,
    target_port: Signal<String>,
    protocol: Signal<SharedString>,
}

impl ForwardEditor {
    fn new() -> Self {
        Self {
            listen_port: signal(String::new()),
            target_host: signal(String::new()),
            target_port: signal(String::new()),
            protocol: signal("tcp".into()),
        }
    }

    fn payload(self) -> Result<Value, String> {
        let listen = self.listen_port.get_untracked();
        let host = self.target_host.get_untracked();
        let target = self.target_port.get_untracked();
        let listen = listen.trim().parse::<u16>().ok();
        let target = target.trim().parse::<u16>().ok();
        if listen.is_none_or(|p| p == 0) || target.is_none_or(|p| p == 0) {
            return Err(t!("firewall.fwd_invalid_port"));
        }
        if host.trim().parse::<IpAddr>().is_err() {
            return Err(t!("firewall.fwd_invalid_host"));
        }
        Ok(json!({
            "listen_port": listen.unwrap(),
            "target_host": host.trim(),
            "target_port": target.unwrap(),
            "protocol": self.protocol.get_untracked().as_ref(),
            "enabled": true,
        }))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Rules,
    Bans,
    Forwards,
    Guard,
    Fail2ban,
    Crowdsec,
    GeoIp,
    Security,
    System,
}

/// 仍在 modal_frame 里的弹窗：需要输入的编辑表单。
/// 纯确认（删规则、启停、重载、封禁/解封、删转发、停用卫士、批量应用）走原生 alert_dialog。
#[derive(Clone, PartialEq)]
enum Dialog {
    Add(Editor),
    BanAdd(BanEditor),
    ForwardAdd(ForwardEditor),
    GuardApply(GuardEditor),
    Bulk(BulkEditor),
    BulkConfirm(BulkEditor),
}

/// 仍挂着的原生确认框：seq 让迟到或已撤回的回答失效。
#[derive(Clone)]
struct Confirmation {
    seq: u64,
    closer: DialogCloser,
}

impl PartialEq for Confirmation {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
    }
}

#[derive(Clone, Copy)]
struct State {
    tab: Signal<Tab>,
    status: Signal<Option<Rc<Status>>>,
    bans: Resource<BansData>,
    forwards: Resource<ForwardsData>,
    guard: Resource<GuardStatus>,
    crowdsec: Resource<CrowdSecStatus>,
    crowdsec_loading: Signal<bool>,
    scans: Resource<ScansData>,
    selected_scan: Signal<Option<i64>>,
    security_subtab: Signal<findings::SecuritySubTab>,
    findings: findings::FindingsState,
    loading: Signal<bool>,
    busy: Signal<bool>,
    scan_busy: Signal<bool>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
    dialog: Signal<Option<Dialog>>,
    dialog_error: Signal<Option<SharedString>>,
    confirm: Signal<Option<Confirmation>>,
    confirm_seq: Signal<u64>,
}

fn read_only() -> bool {
    crate::auth_signals()
        .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
}

impl State {
    fn new() -> Self {
        let state = Self {
            tab: signal(Tab::Rules),
            status: signal(None),
            bans: signal(None),
            forwards: signal(None),
            guard: signal(None),
            crowdsec: signal(None),
            crowdsec_loading: signal(false),
            scans: signal(None),
            selected_scan: signal(None),
            security_subtab: signal(findings::SecuritySubTab::Report),
            findings: findings::FindingsState::new(),
            loading: signal(false),
            busy: signal(false),
            scan_busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            dialog_error: signal(None),
            confirm: signal(None),
            confirm_seq: signal(0),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        state
    }

    fn disabled(self) -> bool {
        self.busy.get()
            || self.loading.get()
            || read_only()
            || self
                .status
                .with(|s| s.as_ref().is_none_or(|s| !s.available))
    }

    fn nftables(self) -> bool {
        self.status
            .with(|s| s.as_ref().is_some_and(|s| s.backend == "nftables"))
    }

    fn write_disabled(self) -> bool {
        self.busy.get() || self.loading.get() || self.scan_busy.get() || read_only()
    }

    fn load(self) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        self.notice.set(None);
        let s = self;
        spawn(async move {
            match crate::api_get_authed::<Status>(API).await {
                Ok(data) => s.status.set(Some(Rc::new(data))),
                Err(e) => {
                    s.status.set(None);
                    s.error.set(Some(e.into()));
                }
            }
            s.loading.set(false);
        });
        self.load_bans();
        self.load_forwards();
        self.load_guard();
        self.load_scans();
        self.findings.load();
        if self.tab.get_untracked() == Tab::Crowdsec {
            self.load_crowdsec();
        }
    }

    fn load_crowdsec(self) {
        if self.crowdsec_loading.get_untracked() {
            return;
        }
        self.crowdsec_loading.set(true);
        self.crowdsec.set(None);
        spawn(async move {
            let path = format!("{SECURITY}/security/crowdsec");
            let result = crate::api_get_authed::<CrowdSecStatus>(&path).await;
            self.crowdsec
                .set(Some(result.map(Rc::new).map_err(Into::into)));
            self.crowdsec_loading.set(false);
        });
    }

    fn load_bans(self) {
        load_resource(self.bans, format!("{SECURITY}/firewall/ip-bans"));
    }

    fn load_forwards(self) {
        load_resource(self.forwards, format!("{SECURITY}/firewall/forwards"));
    }

    fn load_scans(self) {
        self.scans.set(None);
        spawn(async move {
            let result =
                crate::api_get_authed::<ScansData>(&format!("{SECURITY}/security/scans")).await;
            if let Ok(data) = &result
                && self.selected_scan.with_untracked(Option::is_none)
            {
                self.selected_scan
                    .set(data.items.first().map(|scan| scan.id));
            }
            self.scans
                .set(Some(result.map(Rc::new).map_err(Into::into)));
        });
    }

    fn open(self, dialog: Dialog) {
        self.dialog_error.set(None);
        self.notice.set(None);
        self.dialog.set(Some(dialog));
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.dialog.set(None);
        }
    }

    /// 表单弹窗提交：多端口/范围输入拆分为多条真实规则，提交前明确展示影响范围与风险。
    fn submit(self) {
        if self.disabled() {
            return;
        }
        let Some(Dialog::Add(ed)) = self.dialog.get_untracked() else {
            return;
        };
        let bodies = match ed.payloads() {
            Ok(data) => data,
            Err(e) => {
                self.dialog_error.set(Some(e.into()));
                return;
            }
        };
        if bodies.len() > 1 {
            let ports = bodies
                .iter()
                .filter_map(|body| body["port"].as_str().map(str::to_string))
                .collect::<Vec<_>>();
            let detail = format!(
                "{}\n{}\n{}\n{}",
                t!("firewall.add_ports_warning", count = bodies.len()),
                t!("firewall.docker_iptables_hint"),
                t!("firewall.reload_ports_label"),
                join_affected_ports(&ports)
            );
            self.confirm_dialog(t!("firewall.add"), detail, t!("firewall.save"), move || {
                self.submit_add_rules(bodies)
            });
            return;
        }
        self.submit_add_rules(bodies);
    }

    /// 逐条提交规则；任一端口失败即保留真实错误与已生效状态，不伪造整体成功。
    fn submit_add_rules(self, bodies: Vec<Value>) {
        if self.disabled() || bodies.is_empty() {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let path = format!("{API}/rules");
            let mut latest: Option<Status> = None;
            for (index, body) in bodies.iter().enumerate() {
                let result = crate::api_request::<Status>(
                    "POST",
                    &path,
                    Some(body),
                    crate::session_token().as_deref(),
                    crate::session_csrf().as_deref(),
                )
                .await;
                match result {
                    Ok(data) => {
                        if !data.available {
                            self.busy.set(false);
                            self.status.set(Some(Rc::new(data)));
                            self.dialog_error
                                .set(Some(t!("firewall.no_backend").into()));
                            return;
                        }
                        latest = Some(data);
                    }
                    Err(e) => {
                        self.busy.set(false);
                        if let Some(data) = latest {
                            self.status.set(Some(Rc::new(data)));
                        }
                        self.dialog_error.set(Some(
                            t!(
                                "firewall.add_ports_failed",
                                port = body["port"].as_str().unwrap_or(""),
                                index = index + 1,
                                reason = e
                            )
                            .into(),
                        ));
                        return;
                    }
                }
            }
            self.busy.set(false);
            let count = bodies.len();
            if let Some(data) = latest {
                self.status.set(Some(Rc::new(data)));
            }
            self.notice.set(Some(
                if count == 1 {
                    t!("firewall.added")
                } else {
                    t!("firewall.added_ports", count = count)
                }
                .into(),
            ));
            self.close();
        });
    }

    /// 规则表上的写操作（删规则、启停、重载）：结果写回状态，错误回到页面提示。
    fn rule_command(
        self,
        method: &'static str,
        path: String,
        body: Option<Value>,
        notice: SharedString,
    ) {
        if self.disabled() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let result = crate::api_request::<Status>(
                method,
                &path,
                body.as_ref(),
                crate::session_token().as_deref(),
                crate::session_csrf().as_deref(),
            )
            .await;
            self.busy.set(false);
            match result {
                Ok(data) if data.available => {
                    self.status.set(Some(Rc::new(data)));
                    self.notice.set(Some(notice));
                }
                Ok(data) => {
                    self.status.set(Some(Rc::new(data)));
                    self.error.set(Some(t!("firewall.no_backend").into()));
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn delete_rule(self, id: String) {
        let segment = crate::encode_segment(&id);
        self.rule_command(
            "DELETE",
            format!("{API}/rules/{segment}"),
            None,
            t!("firewall.deleted").into(),
        );
    }

    fn set_enabled(self, enabled: bool) {
        if self.nftables() {
            return;
        }
        self.rule_command(
            "POST",
            format!("{API}/toggle"),
            Some(json!({"enabled": enabled})),
            t!("firewall.toggled").into(),
        );
    }

    fn reload_rules(self) {
        if self.nftables() {
            return;
        }
        self.rule_command(
            "POST",
            format!("{API}/reload"),
            None,
            t!("firewall.reloaded").into(),
        );
    }

    /// 重载确认：明确展示 Docker 与未持久化 iptables 风险，以及当前受影响端口。
    fn confirm_reload(self) {
        if self.nftables() {
            return;
        }
        let ports = self
            .status
            .with(|status| status.as_ref().map(|s| rule_ports(s)).unwrap_or_default());
        let detail = format!(
            "{}\n{}\n{}\n{}",
            t!("firewall.reload_warning"),
            t!("firewall.docker_iptables_hint"),
            t!("firewall.reload_ports_label"),
            ports
        );
        self.confirm_dialog(
            t!("firewall.reload"),
            detail,
            t!("firewall.reload"),
            move || self.reload_rules(),
        );
    }

    /// 从服务端重新同步防火墙状态与关联资源（只读刷新，不改动系统规则）。
    fn sync_rules(self) {
        self.load();
        self.notice.set(Some(t!("firewall.synced").into()));
    }

    /// 将当前规则导出为批量导入格式的文本文件。
    fn export_rules(self) {
        let Some(status) = self.status.get() else {
            return;
        };
        let text = rules_export_text(&status);
        match download_text("zaook-firewall-rules.txt", &text) {
            Ok(()) => self.notice.set(Some(t!("firewall.exported").into())),
            Err(e) => self.error.set(Some(e.into())),
        }
    }

    /// 失败提示：表单弹窗开着进弹窗，否则进页面提示（确认框已关掉）。
    fn fail(self, message: impl Into<SharedString>) {
        let message = message.into();
        self.dialog_error.set(Some(message.clone()));
        if self.dialog.with_untracked(Option::is_none) {
            self.error.set(Some(message));
        }
    }

    /// 撤下仍挂着的原生确认框：关闭它并让它的回答失效。
    fn drop_confirm(self) {
        if let Some(confirm) = self.confirm.get_untracked() {
            self.confirm.set(None);
            confirm.closer.close();
        }
    }

    /// 原生确认框：确认后执行 `action`，取消、Esc 或关闭不做任何事。
    fn confirm_dialog(
        self,
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        action: impl FnOnce() + 'static,
    ) {
        if self.disabled() {
            return;
        }
        self.drop_confirm();
        let shown = alert_dialog()
            .title(title)
            .description(description)
            .cancel("cancel", t!("common.cancel"))
            .destructive("confirm", confirm_label)
            .close_on_escape(true)
            .show();
        let Some(closer) = shown.closer() else {
            return;
        };
        let seq = self.confirm_seq.get_untracked() + 1;
        self.confirm_seq.set(seq);
        self.confirm.set(Some(Confirmation { seq, closer }));
        spawn(async move {
            let approved = shown
                .await
                .is_ok_and(|reply| reply.action.as_deref() == Some("confirm"));
            if !self
                .confirm
                .with_untracked(|current| current.as_ref().is_some_and(|c| c.seq == seq))
            {
                return;
            }
            self.confirm.set(None);
            if approved {
                action();
            }
        });
    }

    fn preview_bulk(self, ed: BulkEditor) {
        if self.write_disabled() {
            return;
        }
        let lines = bulk_lines(&ed.lines.get_untracked());
        if lines.len() > BULK_MAX_LINES {
            self.dialog_error
                .set(Some(t!("firewall.bulk_too_many").into()));
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        ed.result.set(None);
        spawn(async move {
            let body = json!({"lines": lines, "dry_run": true});
            let path = format!("{API}/rules/bulk");
            let result = crate::api_post_authed::<BulkResult>(&path, &body).await;
            self.busy.set(false);
            match result {
                Ok(data) => ed.preview.set(Some(Rc::new(data))),
                Err(e) => {
                    ed.preview.set(None);
                    self.dialog_error.set(Some(e.into()));
                }
            }
        });
    }

    fn apply_bulk(self, ed: BulkEditor) {
        if self.write_disabled() {
            return;
        }
        let lines = bulk_lines(&ed.lines.get_untracked());
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let body = json!({"lines": lines, "dry_run": false});
            let path = format!("{API}/rules/bulk");
            let result = crate::api_post_authed::<BulkResult>(&path, &body).await;
            match result {
                Ok(data) => {
                    if data.failed.is_empty() {
                        self.notice.set(Some(
                            t!("firewall.bulk_applied", count = data.applied).into(),
                        ));
                    } else {
                        self.notice.set(Some(
                            t!(
                                "firewall.bulk_partial",
                                applied = data.applied,
                                failed = data.failed.len()
                            )
                            .into(),
                        ));
                    }
                    if let Ok(status) = crate::api_get_authed::<Status>(API).await {
                        self.status.set(Some(Rc::new(status)));
                    }
                    ed.result.set(Some(Rc::new(data)));
                    self.dialog.set(Some(Dialog::Bulk(ed)));
                }
                Err(e) => self.dialog_error.set(Some(e.into())),
            }
            self.busy.set(false);
        });
    }

    fn submit_ban(self, ed: BanEditor) {
        if self.write_disabled() {
            return;
        }
        let body = match ed.payload() {
            Ok(data) => data,
            Err(e) => {
                self.dialog_error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let path = format!("{SECURITY}/firewall/ip-bans");
            let result = crate::api_post_authed::<Value>(&path, &body).await;
            self.busy.set(false);
            match result {
                Ok(reply) => {
                    let notice = if reply["dry_run"].as_bool().unwrap_or(true) {
                        t!("firewall.ban_added")
                    } else {
                        t!("firewall.ban_applied")
                    };
                    self.close();
                    self.notice.set(Some(notice.into()));
                    self.load_bans();
                }
                Err(e) => self.dialog_error.set(Some(e.into())),
            }
        });
    }

    fn confirm_ban(self, id: i64) {
        if self.write_disabled() {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let path = format!("{SECURITY}/firewall/ip-bans/{id}");
            let result = crate::api_post_ok_authed(&path, &json!({})).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.close();
                    self.notice.set(Some(t!("firewall.ban_applied").into()));
                    self.load_bans();
                }
                Err(e) => self.fail(e),
            }
        });
    }

    fn delete_ban(self, id: i64) {
        if self.write_disabled() {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let path = format!("{SECURITY}/firewall/ip-bans/{id}");
            let result = crate::api_delete_ok_authed(&path).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.close();
                    self.notice.set(Some(t!("firewall.ban_removed").into()));
                    self.load_bans();
                }
                Err(e) => self.fail(e),
            }
        });
    }

    fn submit_forward(self, ed: ForwardEditor) {
        if self.write_disabled() {
            return;
        }
        let body = match ed.payload() {
            Ok(data) => data,
            Err(e) => {
                self.dialog_error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let path = format!("{SECURITY}/firewall/forwards");
            let result = crate::api_post_authed::<Value>(&path, &body).await;
            self.busy.set(false);
            match result {
                Ok(_) => {
                    self.close();
                    self.notice.set(Some(t!("firewall.fwd_added").into()));
                    self.load_forwards();
                }
                Err(e) => self.dialog_error.set(Some(e.into())),
            }
        });
    }

    fn delete_forward(self, id: i64) {
        if self.write_disabled() {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        spawn(async move {
            let path = format!("{SECURITY}/firewall/forwards/{id}");
            let result = crate::api_delete_ok_authed(&path).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.close();
                    self.notice.set(Some(t!("firewall.fwd_deleted").into()));
                    self.load_forwards();
                }
                Err(e) => self.fail(e),
            }
        });
    }

    fn run_scan(self) {
        if self.write_disabled() {
            return;
        }
        self.scan_busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let path = format!("{SECURITY}/security/scan");
            let result = crate::api_post_authed::<ScanReport>(&path, &json!({})).await;
            self.scan_busy.set(false);
            match result {
                Ok(report) => {
                    self.selected_scan.set(Some(report.id));
                    self.notice
                        .set(Some(t!("firewall.scan_done", score = report.score).into()));
                    self.load_scans();
                    self.load_bans();
                    self.findings.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum UnifiedTab {
    Firewall,
    Network,
}

impl UnifiedTab {
    fn available(self, firewall: bool, network: bool) -> Self {
        match (firewall, network) {
            (true, false) => Self::Firewall,
            (false, true) => Self::Network,
            _ => self,
        }
    }
}

/// 「网络与防火墙」：各自守卫；全部停用时两个页签分别提供恢复入口。
pub fn unified_page(
    network: crate::network_ui::NetState,
    modules: crate::modules_ui::ModulesState,
) -> impl IntoElement {
    let firewall = modules.module_enabled("firewall");
    let net = modules.module_enabled("network");
    let requested = signal(UnifiedTab::Firewall);
    let tab = computed(move || requested.get().available(firewall.get(), net.get()));
    let state = State::new();
    let load_state = state;
    effect(move || {
        if firewall.get() {
            load_state.load();
        }
    });

    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(
            view().w_full().px(px(16.0)).pt(px(12.0)).child(
                tabs()
                    .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                    .accessibility_label(t!("nav.firewall"))
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(when(
                        move || firewall.get() || !net.get(),
                        move || {
                            section_tab(
                                t!("nav.firewall"),
                                move || tab.get() == UnifiedTab::Firewall,
                                move || requested.set(UnifiedTab::Firewall),
                            )
                        },
                    ))
                    .child(when(
                        move || net.get() || !firewall.get(),
                        move || {
                            section_tab(
                                t!("nav.network_overview"),
                                move || tab.get() == UnifiedTab::Network,
                                move || requested.set(UnifiedTab::Network),
                            )
                        },
                    )),
            ),
        )
        .child(
            view()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .flex_col()
                .child(dynamic(move || {
                    if let Some(pending) = modules.pending_view() {
                        return pending.into_element();
                    }
                    match tab.get() {
                        UnifiedTab::Firewall if firewall.get() => page_view(state).into_element(),
                        UnifiedTab::Network if net.get() => {
                            crate::network_ui::page_with_state(network.clone()).into_element()
                        }
                        disabled => {
                            let slug = match disabled {
                                UnifiedTab::Firewall => "firewall",
                                UnifiedTab::Network => "network",
                            };
                            crate::modules_ui::module_disabled_card(
                                modules.clone(),
                                slug,
                                move || {
                                    requested.set(disabled);
                                },
                            )
                            .into_element()
                        }
                    }
                })),
        )
}

/// 页内页签：原生 tab 负责语义、键盘与选中态，外观由本页给。
fn section_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    tab()
        .selected(selected)
        .on_press(move |_: &()| on_press())
        .h(px(28.0))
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
                .text_size(px(12.0))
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

fn page_view(state: State) -> View {
    let mounted = state;
    cleanup(move || mounted.drop_confirm());
    let tabs_bar = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(t!("firewall.tabs_label"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .flex_auto()
        .min_w(px(0.0))
        .max_w_full()
        .child(section_tab(
            t!("firewall.tab_rules"),
            move || state.tab.get() == Tab::Rules,
            move || state.tab.set(Tab::Rules),
        ))
        .child(section_tab(
            t!("firewall.tab_bans"),
            move || state.tab.get() == Tab::Bans,
            move || state.tab.set(Tab::Bans),
        ))
        .child(section_tab(
            t!("firewall.tab_forwards"),
            move || state.tab.get() == Tab::Forwards,
            move || state.tab.set(Tab::Forwards),
        ))
        .child(section_tab(
            t!("firewall.tab_guard"),
            move || state.tab.get() == Tab::Guard,
            move || state.tab.set(Tab::Guard),
        ))
        .child(section_tab(
            t!("firewall.tab_fail2ban"),
            move || state.tab.get() == Tab::Fail2ban,
            move || state.tab.set(Tab::Fail2ban),
        ))
        .child(section_tab(
            t!("firewall.tab_crowdsec"),
            move || state.tab.get() == Tab::Crowdsec,
            move || {
                state.tab.set(Tab::Crowdsec);
                if state.crowdsec.with(Option::is_none) {
                    state.load_crowdsec();
                }
            },
        ))
        .child(section_tab(
            t!("firewall.tab_geoip"),
            move || state.tab.get() == Tab::GeoIp,
            move || state.tab.set(Tab::GeoIp),
        ))
        .child(section_tab(
            t!("firewall.tab_security"),
            move || state.tab.get() == Tab::Security,
            move || state.tab.set(Tab::Security),
        ))
        .child(section_tab(
            t!("firewall.tab_system"),
            move || state.tab.get() == Tab::System,
            move || state.tab.set(Tab::System),
        ));
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            tabs_bar,
            action_group()
                .max_w_full()
                .child(dynamic(move || {
                    state.status.get().map(|status| badges(&status))
                }))
                .child(button_secondary_state(
                    move || {
                        if state.loading.get() {
                            t!("firewall.loading")
                        } else {
                            t!("common.refresh")
                        }
                    },
                    move || {
                        state.busy.get()
                            || state.loading.get()
                            || state.scan_busy.get()
                            || state.guard.with(Option::is_none)
                            || state.bans.with(Option::is_none)
                            || state.forwards.with(Option::is_none)
                            || state.scans.with(Option::is_none)
                            || state.crowdsec_loading.get()
                    },
                    move || state.load(),
                )),
        ))
        .child(dynamic(move || {
            if matches!(state.tab.get(), Tab::Guard | Tab::Fail2ban | Tab::GeoIp) {
                None
            } else {
                state.error.get().map(error_state)
            }
        }))
        .child(dynamic(move || {
            state
                .notice
                .get()
                .map(|msg| inline_alert(msg, || Tone::Success))
        }))
        .child(dynamic(move || match state.tab.get() {
            Tab::Rules => rules_view(state),
            Tab::Bans => bans_view(state),
            Tab::Forwards => forwards_view(state),
            Tab::Guard => guard_view(state),
            Tab::Fail2ban => fail2ban::fail2ban_tab(|| !read_only()),
            Tab::Crowdsec => crowdsec_view(state),
            Tab::GeoIp => geoip::geoip_tab(|| !read_only()),
            Tab::Security => security_view(state),
            Tab::System => system::system_view(state),
        }));
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| modal(state, dialog))
        }))
        .child(dynamic(move || {
            findings::detail_modal(state.findings, move || state.write_disabled())
        }))
}

fn active(state: State) -> bool {
    state.status.with(|s| s.as_ref().is_some_and(|s| s.active))
}

fn badges(status: &Status) -> View {
    let (name, backend_tone) = match status.backend.as_str() {
        "ufw" => (t!("firewall.ufw"), Tone::Info),
        "firewalld" => (t!("firewall.firewalld"), Tone::Info),
        "nftables" => (t!("firewall.nftables"), Tone::Info),
        _ => (t!("firewall.none"), Tone::Muted),
    };
    let (label, tone) = if !status.available {
        (t!("firewall.unavailable"), Tone::Warning)
    } else if status.backend == "nftables" {
        if status.active {
            (t!("firewall.nft_active"), Tone::Success)
        } else {
            (t!("firewall.nft_inactive"), Tone::Danger)
        }
    } else if status.active {
        (t!("firewall.active"), Tone::Success)
    } else {
        (t!("firewall.inactive"), Tone::Danger)
    };
    action_group()
        .child(status_badge(name, move || backend_tone))
        .child(status_badge(label, move || tone))
}

fn fixed(width: f32) -> View {
    view().w(px(width)).flex_none()
}

fn col() -> View {
    view().flex_1().min_w(px(0.0)).flex_col()
}

fn add_rule_disabled(state: State) -> bool {
    state.disabled()
        || state.status.with(|s| {
            s.as_ref()
                .is_some_and(|s| s.backend == "firewalld" && !s.active)
        })
}

fn rules_summary(status: &Status) -> View {
    let allow = status
        .rules
        .iter()
        .filter(|rule| rule.action == "allow")
        .count();
    let deny = status
        .rules
        .iter()
        .filter(|rule| matches!(rule.action.as_str(), "deny" | "reject"))
        .count();
    let limit = status
        .rules
        .iter()
        .filter(|rule| rule.action == "limit")
        .count();
    action_group()
        .child(status_badge(
            format!("{} {allow}", t!("firewall.allow")),
            move || {
                if allow > 0 {
                    Tone::Success
                } else {
                    Tone::Muted
                }
            },
        ))
        .child(status_badge(
            format!("{} {deny}", t!("firewall.deny")),
            move || if deny > 0 { Tone::Danger } else { Tone::Muted },
        ))
        .child(status_badge(
            format!("{} {limit}", t!("firewall.limit")),
            move || {
                if limit > 0 {
                    Tone::Warning
                } else {
                    Tone::Muted
                }
            },
        ))
}

fn rules_view(state: State) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            dynamic(move || state.status.get().map(|status| rules_summary(&status))),
            action_group()
                .max_w_full()
                .child(when(
                    move || !state.nftables(),
                    move || {
                        action_group()
                            .child(button_secondary_state(
                                t!("firewall.reload"),
                                move || state.disabled() || !active(state),
                                move || state.confirm_reload(),
                            ))
                            .child(button_secondary_state(
                                move || {
                                    if active(state) {
                                        t!("firewall.disable")
                                    } else {
                                        t!("firewall.enable")
                                    }
                                },
                                move || state.disabled(),
                                move || {
                                    let enable = !active(state);
                                    state.confirm_dialog(
                                        if enable {
                                            t!("firewall.enable")
                                        } else {
                                            t!("firewall.disable")
                                        },
                                        if enable {
                                            t!("firewall.enable_warning")
                                        } else {
                                            t!("firewall.disable_warning")
                                        },
                                        if enable {
                                            t!("firewall.enable")
                                        } else {
                                            t!("firewall.disable")
                                        },
                                        move || state.set_enabled(enable),
                                    )
                                },
                            ))
                    },
                ))
                .child(button_secondary_state(
                    t!("firewall.sync_rules"),
                    move || state.loading.get() || state.busy.get(),
                    move || state.sync_rules(),
                ))
                .child(button_secondary_state(
                    t!("firewall.export_rules"),
                    move || state.disabled(),
                    move || state.export_rules(),
                ))
                .child(button_secondary_state(
                    t!("firewall.bulk_import"),
                    move || state.write_disabled(),
                    move || state.open(Dialog::Bulk(BulkEditor::new())),
                ))
                .child(button_primary_state(
                    t!("firewall.add"),
                    move || add_rule_disabled(state),
                    move || state.open(Dialog::Add(Editor::new(state.nftables()))),
                )),
        ))
        .child(when(
            move || state.nftables(),
            || inline_alert(t!("firewall.nft_hint"), || Tone::Info),
        ))
        .child(inline_alert(t!("firewall.docker_iptables_hint"), || {
            Tone::Warning
        }))
        .child(table_panel().child(dynamic(move || rules_table(state))))
}

fn rule_header() -> AnyElement {
    table_header()
        .w_full()
        .min_w(px(0.0))
        .h(px(34.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            table_head()
                .w(px(76.0))
                .flex_none()
                .child(th(t!("firewall.action"))),
        )
        .child(
            table_head()
                .w(px(76.0))
                .flex_none()
                .child(th(t!("firewall.protocol"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.port"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.source"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.comment"))),
        )
        .child(
            table_head()
                .w(px(48.0))
                .flex_none()
                .justify_end()
                .child(th(t!("firewall.actions"))),
        )
        .into_element()
}

fn rules_table(state: State) -> AnyElement {
    if state.loading.get() {
        return loading_state(t!("firewall.loading")).into_element();
    }
    let Some(status) = state.status.get() else {
        return view().into_element();
    };
    if !status.available {
        return empty_state(t!("firewall.none"), Some(t!("firewall.no_backend")), None)
            .into_element();
    }
    if !status.active && status.backend != "nftables" {
        let hint = if status.backend == "ufw" {
            t!("firewall.ufw_inactive")
        } else {
            t!("firewall.firewalld_inactive")
        };
        return empty_state(
            t!("firewall.inactive"),
            Some(hint),
            Some(
                button_primary_state(
                    t!("firewall.enable"),
                    move || state.disabled(),
                    move || {
                        state.confirm_dialog(
                            t!("firewall.enable"),
                            t!("firewall.enable_warning"),
                            t!("firewall.enable"),
                            move || state.set_enabled(true),
                        )
                    },
                )
                .into_element(),
            ),
        )
        .into_element();
    }
    if status.rules.is_empty() {
        return empty_state(
            t!("firewall.empty"),
            Some(t!("firewall.empty_hint")),
            Some(
                button_primary_state(
                    t!("firewall.add"),
                    move || add_rule_disabled(state),
                    move || state.open(Dialog::Add(Editor::new(state.nftables()))),
                )
                .into_element(),
            ),
        )
        .into_element();
    }
    let narrow = window().width.0 < 680.0;
    table()
        .accessibility_label(t!("firewall.tab_rules"))
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .child(when(move || !narrow, rule_header))
        .child(
            table_body().w_full().min_w(px(0.0)).flex_col().children(
                status
                    .rules
                    .iter()
                    .map(|rule| rule_row(state, rule, narrow)),
            ),
        )
        .into_element()
}

fn rule_row(state: State, rule: &Rule, narrow: bool) -> AnyElement {
    let (label, tone) = rule.action();
    let protocol = if rule.protocol.is_empty() {
        t!("common.unknown")
    } else {
        rule.protocol.to_ascii_uppercase()
    };
    let protocol_tone = if rule.protocol.is_empty() {
        Tone::Muted
    } else {
        Tone::Info
    };
    let destination = rule.destination();
    let source = rule.source();
    let source_tone = if matches!(
        rule.source.as_str(),
        "Anywhere" | "Anywhere (v6)" | "*" | ""
    ) {
        Tone::Muted
    } else {
        Tone::Info
    };
    let comment = if rule.comment.is_empty() {
        t!("common.unknown")
    } else {
        rule.comment.clone()
    };
    let id = rule.id.clone();
    let missing = id.is_empty();
    let disabled = move || missing || state.disabled();
    let summary = format!("{label} · {protocol} · {destination} · {source} · {comment}");
    let confirm_text = format!("{}\n{id}\n{summary}", t!("firewall.delete_warning"));
    let delete = table_cell().w(px(48.0)).flex_none().justify_end().child(
        icon_button_danger(Icon::Trash2, t!("firewall.delete"), disabled, move || {
            let id = id.clone();
            state.confirm_dialog(
                t!("firewall.delete"),
                confirm_text.clone(),
                t!("firewall.confirm_delete"),
                move || state.delete_rule(id.clone()),
            )
        })
        .disabled(disabled)
        .tooltip(tip(t!("firewall.delete"))),
    );
    let badge = status_badge(label, move || tone);
    let source_badge = status_badge(source, move || source_tone);
    let source_view = if source_tone == Tone::Info {
        copyable(source_badge, t!("firewall.source"), rule.source.clone())
    } else {
        source_badge
    };
    let destination_tip = destination.clone();
    let comment_tip = comment.clone();
    if narrow {
        return table_row()
            .flex_wrap()
            .min_h(px(44.0))
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(move || theme().border)
            .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
            .child(
                table_cell()
                    .flex_1()
                    .min_w(px(120.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        action_group()
                            .child(badge)
                            .child(status_badge(protocol, move || protocol_tone))
                            .child(with_tip(td(destination), destination_tip)),
                    )
                    .child(action_group().child(source_view))
                    .child(with_tip(td_muted(comment), comment_tip)),
            )
            .child(delete)
            .into_element();
    }
    table_row()
        .min_h(px(44.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
        .child(table_cell().w(px(76.0)).flex_none().child(badge))
        .child(
            table_cell()
                .w(px(76.0))
                .flex_none()
                .child(status_badge(protocol, move || protocol_tone)),
        )
        .child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(with_tip(td(destination), destination_tip)),
        )
        .child(table_cell().flex_1().min_w(px(0.0)).child(source_view))
        .child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(with_tip(td_muted(comment), comment_tip)),
        )
        .child(delete)
        .into_element()
}

// ---------------------------------------------------------------------------
// IP 封禁
// ---------------------------------------------------------------------------

fn bans_view(state: State) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            dynamic(move || {
                let (active, pending) = state.bans.with(|data| {
                    data.as_ref()
                        .and_then(|result| result.as_ref().ok())
                        .map_or((0usize, 0usize), |data| {
                            data.items.iter().fold((0, 0), |(active, pending), ban| {
                                match ban.state() {
                                    "active" => (active + 1, pending),
                                    "pending" => (active, pending + 1),
                                    _ => (active, pending),
                                }
                            })
                        })
                });
                action_group()
                    .child(status_badge(t!("firewall.tab_bans"), || Tone::Info))
                    .child(status_badge(
                        format!("{} {active}", t!("firewall.ban_status_active")),
                        move || {
                            if active > 0 {
                                Tone::Danger
                            } else {
                                Tone::Muted
                            }
                        },
                    ))
                    .child(status_badge(
                        format!("{} {pending}", t!("firewall.ban_status_pending")),
                        move || {
                            if pending > 0 {
                                Tone::Warning
                            } else {
                                Tone::Muted
                            }
                        },
                    ))
            }),
            action_group().child(button_primary_state(
                t!("firewall.ban_add"),
                move || state.write_disabled(),
                move || state.open(Dialog::BanAdd(BanEditor::new(String::new()))),
            )),
        ))
        .child(inline_alert(t!("firewall.bans_hint"), || Tone::Info))
        .child(table_panel().child(dynamic(move || bans_table(state))))
}

fn ban_header() -> AnyElement {
    table_header()
        .w_full()
        .min_w(px(0.0))
        .h(px(34.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            table_head()
                .w(px(140.0))
                .flex_none()
                .child(th(t!("firewall.ban_ip"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.ban_reason"))),
        )
        .child(
            table_head()
                .w(px(92.0))
                .flex_none()
                .child(th(t!("firewall.ban_source"))),
        )
        .child(
            table_head()
                .w(px(72.0))
                .flex_none()
                .child(th(t!("firewall.ban_failed"))),
        )
        .child(
            table_head()
                .w(px(130.0))
                .flex_none()
                .child(th(t!("firewall.ban_expires"))),
        )
        .child(
            table_head()
                .w(px(96.0))
                .flex_none()
                .child(th(t!("firewall.ban_status"))),
        )
        .child(
            table_head()
                .w(px(110.0))
                .flex_none()
                .justify_end()
                .child(th(t!("firewall.actions"))),
        )
        .into_element()
}

fn ban_expires(ban: &IpBan) -> String {
    match ban.expires_at {
        Some(at) => format_time(at),
        None => t!("firewall.ban_never"),
    }
}

fn bans_table(state: State) -> AnyElement {
    let data = match state.bans.get() {
        None => return loading_state(t!("firewall.loading")).into_element(),
        Some(Err(error)) => return retry_error(error, move || state.load_bans()).into_element(),
        Some(Ok(data)) => data,
    };
    if data.items.is_empty() {
        return empty_state(
            t!("firewall.ban_empty"),
            Some(t!("firewall.ban_empty_desc")),
            Some(
                button_primary_state(
                    t!("firewall.ban_add"),
                    move || state.write_disabled(),
                    move || state.open(Dialog::BanAdd(BanEditor::new(String::new()))),
                )
                .into_element(),
            ),
        )
        .into_element();
    }
    let narrow = window().width.0 < 780.0;
    table()
        .accessibility_label(t!("firewall.tab_bans"))
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .child(when(move || !narrow, ban_header))
        .child(
            table_body()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .children(data.items.iter().map(|ban| ban_row(state, ban, narrow))),
        )
        .into_element()
}

fn ban_row(state: State, ban: &IpBan, narrow: bool) -> AnyElement {
    let (label, tone) = ban.badge();
    let badge = status_badge(label, move || tone);
    let ip = ban.ip.clone();
    let reason = if ban.reason.is_empty() {
        t!("common.unknown")
    } else {
        ban.reason.clone()
    };
    let (source, source_tone) = ban.source_badge();
    let failed = ban.failed_count.to_string();
    let expires = ban_expires(ban);
    let id = ban.id;
    let ip_actions = ban.ip.clone();
    let mut actions = action_group();
    if ban.state() == "pending" {
        let plan = ban.plan.clone();
        let ip_c = ip_actions.clone();
        actions = actions.child(button_secondary_state(
            t!("firewall.ban_confirm_apply"),
            move || state.write_disabled(),
            move || {
                let scope = t!("infra5_firewall_ban_scope", ip = ip_c.clone());
                state.confirm_dialog(
                    t!("firewall.ban_confirm_apply"),
                    format!("{scope}\n{}", plan.clone()),
                    t!("firewall.ban_confirm_apply"),
                    move || state.confirm_ban(id),
                )
            },
        ));
    }
    let ip_del = ip_actions.clone();
    let disabled = move || state.write_disabled();
    actions = actions.child(
        icon_button_danger(
            Icon::Trash2,
            t!("firewall.ban_unban"),
            disabled,
            move || {
                let scope = t!("infra5_firewall_unban_scope", ip = ip_del.clone());
                state.confirm_dialog(
                    t!("firewall.ban_unban"),
                    scope,
                    t!("firewall.ban_unban"),
                    move || state.delete_ban(id),
                )
            },
        )
        .disabled(disabled)
        .tooltip(tip(t!("firewall.ban_unban"))),
    );
    let actions = table_cell()
        .w(px(110.0))
        .flex_none()
        .justify_end()
        .child(actions);
    let ip = copyable(td_mono(ip.clone()), t!("firewall.ban_ip"), ip);
    let reason_tip = reason.clone();
    let source_tip = source.clone();
    if narrow {
        return table_row()
            .flex_wrap()
            .min_h(px(44.0))
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(move || theme().border)
            .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
            .child(
                table_cell()
                    .flex_1()
                    .min_w(px(140.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(action_group().child(ip).child(badge).child(with_tip(
                        status_badge(source, move || source_tone),
                        source_tip,
                    )))
                    .child(with_tip(td_muted(reason), reason_tip))
                    .child(td_muted(format!("{failed} · {expires}"))),
            )
            .child(actions)
            .into_element();
    }
    table_row()
        .min_h(px(44.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
        .child(table_cell().w(px(140.0)).flex_none().child(ip))
        .child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(with_tip(td_muted(reason), reason_tip)),
        )
        .child(table_cell().w(px(92.0)).flex_none().child(with_tip(
            status_badge(source, move || source_tone),
            source_tip,
        )))
        .child(table_cell().w(px(72.0)).flex_none().child(td_muted(failed)))
        .child(
            table_cell()
                .w(px(130.0))
                .flex_none()
                .child(td_muted(expires)),
        )
        .child(table_cell().w(px(96.0)).flex_none().child(badge))
        .child(actions)
        .into_element()
}

// ---------------------------------------------------------------------------
// 端口转发
// ---------------------------------------------------------------------------

fn forwards_view(state: State) -> View {
    let bounds = state.forwards.with(|data| {
        data.as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|d| (d.min_port, d.max_port))
            .unwrap_or((1024, 65535))
    });
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            dynamic(move || {
                let (applied, planned) = state.forwards.with(|data| {
                    data.as_ref()
                        .and_then(|result| result.as_ref().ok())
                        .map_or((0usize, 0usize), |data| {
                            data.items.iter().fold((0, 0), |(applied, planned), item| {
                                if item.applied {
                                    (applied + 1, planned)
                                } else {
                                    (applied, planned + 1)
                                }
                            })
                        })
                });
                action_group()
                    .child(status_badge(t!("firewall.tab_forwards"), || Tone::Info))
                    .child(status_badge(
                        format!("{} {applied}", t!("firewall.fwd_applied")),
                        move || {
                            if applied > 0 {
                                Tone::Success
                            } else {
                                Tone::Muted
                            }
                        },
                    ))
                    .child(status_badge(
                        format!("{} {planned}", t!("firewall.fwd_planned")),
                        move || {
                            if planned > 0 { Tone::Info } else { Tone::Muted }
                        },
                    ))
            }),
            action_group().child(button_primary_state(
                t!("firewall.fwd_add"),
                move || state.write_disabled(),
                move || state.open(Dialog::ForwardAdd(ForwardEditor::new())),
            )),
        ))
        .child(inline_alert(
            t!("firewall.fwd_hint", min = bounds.0, max = bounds.1),
            || Tone::Info,
        ))
        .child(table_panel().child(dynamic(move || forwards_table(state))))
}

fn forward_header() -> AnyElement {
    table_header()
        .w_full()
        .min_w(px(0.0))
        .h(px(34.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            table_head()
                .w(px(110.0))
                .flex_none()
                .child(th(t!("firewall.fwd_listen"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.fwd_target_host"))),
        )
        .child(
            table_head()
                .w(px(90.0))
                .flex_none()
                .child(th(t!("firewall.fwd_target_port"))),
        )
        .child(
            table_head()
                .w(px(76.0))
                .flex_none()
                .child(th(t!("firewall.fwd_protocol"))),
        )
        .child(
            table_head()
                .w(px(110.0))
                .flex_none()
                .child(th(t!("firewall.fwd_status"))),
        )
        .child(
            table_head()
                .w(px(48.0))
                .flex_none()
                .justify_end()
                .child(th(t!("firewall.actions"))),
        )
        .into_element()
}

fn forwards_table(state: State) -> AnyElement {
    let data = match state.forwards.get() {
        None => return loading_state(t!("firewall.loading")).into_element(),
        Some(Err(error)) => {
            return retry_error(error, move || state.load_forwards()).into_element();
        }
        Some(Ok(data)) => data,
    };
    if data.items.is_empty() {
        return empty_state(
            t!("firewall.fwd_empty"),
            Some(t!("firewall.fwd_empty_desc")),
            Some(
                button_primary_state(
                    t!("firewall.fwd_add"),
                    move || state.write_disabled(),
                    move || state.open(Dialog::ForwardAdd(ForwardEditor::new())),
                )
                .into_element(),
            ),
        )
        .into_element();
    }
    let narrow = window().width.0 < 680.0;
    table()
        .accessibility_label(t!("firewall.tab_forwards"))
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .child(when(move || !narrow, forward_header))
        .child(
            table_body()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .children(data.items.iter().map(|row| forward_row(state, row, narrow))),
        )
        .into_element()
}

fn forward_row(state: State, forward: &Forward, narrow: bool) -> AnyElement {
    let (label, tone) = if forward.applied {
        (t!("firewall.fwd_applied"), Tone::Success)
    } else {
        (t!("firewall.fwd_planned"), Tone::Info)
    };
    let badge = status_badge(label, move || tone);
    let listen = forward.listen_port.to_string();
    let target = forward.target_host.clone();
    let target_port = forward.target_port.to_string();
    let protocol = if forward.protocol.is_empty() {
        status_badge(t!("common.unknown"), || Tone::Muted)
    } else {
        status_badge(forward.protocol.to_ascii_uppercase(), || Tone::Info)
    };
    let id = forward.id;
    let disabled = move || state.write_disabled();
    let desc = format!(
        "{}:{} -> {}:{}",
        forward.protocol, forward.listen_port, forward.target_host, forward.target_port
    );
    let actions = table_cell().w(px(48.0)).flex_none().justify_end().child(
        icon_button_danger(
            Icon::Trash2,
            t!("firewall.fwd_delete"),
            disabled,
            move || {
                let desc = desc.clone();
                state.confirm_dialog(
                    t!("firewall.fwd_delete"),
                    format!("{}\n{desc}", t!("infra5_firewall_forward_delete_scope")),
                    t!("firewall.confirm_delete"),
                    move || state.delete_forward(id),
                )
            },
        )
        .disabled(disabled)
        .tooltip(tip(t!("firewall.fwd_delete"))),
    );
    if narrow {
        let summary = format!("{target}:{target_port}");
        return table_row()
            .flex_wrap()
            .min_h(px(44.0))
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(move || theme().border)
            .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
            .child(
                table_cell()
                    .flex_1()
                    .min_w(px(140.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        action_group()
                            .child(td_mono(listen))
                            .child(protocol)
                            .child(badge),
                    )
                    .child(copyable(
                        td_muted(summary),
                        t!("firewall.fwd_target_host"),
                        target,
                    )),
            )
            .child(actions)
            .into_element();
    }
    table_row()
        .min_h(px(44.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
        .child(table_cell().w(px(110.0)).flex_none().child(td_mono(listen)))
        .child(table_cell().flex_1().min_w(px(0.0)).child(copyable(
            td_mono(target.clone()),
            t!("firewall.fwd_target_host"),
            target,
        )))
        .child(
            table_cell()
                .w(px(90.0))
                .flex_none()
                .child(td_muted(target_port)),
        )
        .child(table_cell().w(px(76.0)).flex_none().child(protocol))
        .child(table_cell().w(px(110.0)).flex_none().child(badge))
        .child(actions)
        .into_element()
}

// ---------------------------------------------------------------------------
// 安全体检报告
// ---------------------------------------------------------------------------

fn selected_report(state: State) -> Option<ScanReport> {
    let id = state.selected_scan.get();
    state.scans.with(|data| {
        let items = &data.as_ref()?.as_ref().ok()?.items;
        id.and_then(|id| items.iter().find(|s| s.id == id).cloned())
            .or_else(|| items.first().cloned())
    })
}

fn security_view(state: State) -> View {
    let subtabs = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(t!("firewall.security_subtabs_label"))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(section_tab(
            t!("firewall.security_subtab_report"),
            move || state.security_subtab.get() == findings::SecuritySubTab::Report,
            move || state.security_subtab.set(findings::SecuritySubTab::Report),
        ))
        .child(section_tab(
            t!("firewall.security_subtab_findings"),
            move || state.security_subtab.get() == findings::SecuritySubTab::Findings,
            move || {
                state
                    .security_subtab
                    .set(findings::SecuritySubTab::Findings);
                if state.findings.items.with_untracked(Option::is_none) {
                    state.findings.load();
                }
            },
        ));
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(subtabs)
        .child(dynamic(move || match state.security_subtab.get() {
            findings::SecuritySubTab::Report => security_report_view(state),
            findings::SecuritySubTab::Findings => {
                findings::findings_view(state.findings, move || state.write_disabled())
            }
        }))
}

/// 体检历史里的一个报告版本：选中即展示该报告。
fn scan_radio(state: State, id: i64, score: i64) -> impl IntoElement {
    let selected = move || state.selected_scan.with(|s| *s == Some(id));
    radio()
        .checked(selected)
        .on_change(move |checked: &bool| {
            if *checked {
                state.selected_scan.set(Some(id));
            }
        })
        .h(px(26.0))
        .px(px(9.0))
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .bg(move || {
            if selected() {
                theme().primary.opacity(0.12)
            } else {
                theme().background
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .child(
            text(format!("#{id} · {score}"))
                .text_size(px(11.5))
                .text_color(move || {
                    if selected() {
                        theme().primary
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn security_report_view(state: State) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            action_group().child(status_badge(t!("firewall.scan_title"), || Tone::Info)),
            action_group().child(button_primary_state(
                move || {
                    if state.scan_busy.get() {
                        t!("firewall.scan_running")
                    } else {
                        t!("firewall.scan_start")
                    }
                },
                move || state.write_disabled(),
                move || state.run_scan(),
            )),
        ))
        .child(inline_alert(t!("firewall.scan_hint"), || Tone::Info))
        .child(when(
            move || {
                state
                    .scans
                    .with(|d| matches!(d, Some(Ok(data)) if !data.items.is_empty()))
            },
            move || {
                let history = state.scans.with(|data| {
                    data.as_ref().and_then(|data| data.as_ref().ok()).map(|d| {
                        radio_group()
                            .accessibility_label(t!("firewall.scan_history"))
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(
                                d.items
                                    .iter()
                                    .take(8)
                                    .map(|scan| scan_radio(state, scan.id, scan.score)),
                            )
                    })
                });
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(6.0))
                    .child(text(t!("firewall.scan_history")).text_size(px(12.0)))
                    .child(history.unwrap_or_else(radio_group))
            },
        ))
        .child(dynamic(move || {
            if state.scan_busy.get() {
                return loading_state(t!("firewall.scan_running"));
            }
            match state.scans.get() {
                None => return loading_state(t!("firewall.loading")),
                Some(Err(error)) => return retry_error(error, move || state.load_scans()),
                Some(Ok(_)) => {}
            }
            match selected_report(state) {
                Some(report) => report_section(report),
                None => empty_state(
                    t!("firewall.scan_no_report"),
                    Some(t!("firewall.scan_hint")),
                    Some(
                        button_primary_state(
                            t!("firewall.scan_start"),
                            move || state.write_disabled(),
                            move || state.run_scan(),
                        )
                        .into_element(),
                    ),
                ),
            }
        }))
}

fn report_section(report: ScanReport) -> View {
    let tone = if report.score >= 80 {
        Tone::Success
    } else if report.score >= 55 {
        Tone::Warning
    } else {
        Tone::Danger
    };
    let time = format_time(report.finished_at);
    section(
        t!("firewall.scan_report"),
        None,
        view()
            .w_full()
            .flex_col()
            .gap(px(10.0))
            .child(toolbar(
                action_group().child(status_badge(
                    t!("firewall.scan_score", score = report.score),
                    move || tone,
                )),
                action_group()
                    .child(copyable(
                        td_mono(format!("#{}", report.id)),
                        t!("infra5_id"),
                        report.id.to_string(),
                    ))
                    .child(td_muted(format!("{} · {}", t!("firewall.scan_time"), time))),
            ))
            .children(report.items.iter().map(scan_item_view)),
    )
}

fn scan_item_view(item: &ScanItem) -> View {
    let (label, tone) = item.badge();
    let (sev_label, sev_tone) = findings::severity_badge(&item.severity);
    let title = item.title.clone();
    let detail = item.detail.clone();
    let advice = item.advice.clone();
    let suggestion = item.suggestion.clone();
    let mut body = view()
        .w_full()
        .flex_col()
        .gap(px(4.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            action_group()
                .child(status_badge(label, move || tone))
                .child(status_badge(sev_label, move || sev_tone))
                .child(with_tip(td(title.clone()), title)),
        )
        .child(
            text(format!("{}：{}", t!("firewall.scan_detail"), detail))
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(format!("{}：{}", t!("firewall.scan_advice"), advice))
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        );
    if let Some(suggestion) = suggestion
        && let Some(slug) = suggestion["page"].as_str()
        && !slug.is_empty()
    {
        let slug = slug.to_string();
        body = body.child(action_group().child(button_secondary_state(
            t!("firewall.scan_suggestion"),
            || false,
            move || crate::navigate(&slug),
        )));
    }
    body
}

fn choice(
    state: State,
    label: String,
    value: Signal<SharedString>,
    options: [(&'static str, String); 2],
) -> View {
    let items = options
        .iter()
        .map(|(key, title)| SelectItem::new(*key, title.clone()))
        .collect::<Vec<_>>();
    let trigger = view()
        .w_full()
        .h(px(32.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_between()
        .bg(move || theme().background)
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .child(td(move || {
            let index = usize::from(value.get().as_ref() == options[1].0);
            options[index].1.clone()
        }))
        .child(ui_icon(Icon::ChevronDown, 15.0).text_color(move || theme().muted_foreground));
    field_group(
        label.clone(),
        select()
            .w_full()
            .items(items)
            .value(move || Some(value.get()))
            .accessibility_label(label)
            .disabled(move || state.busy.get())
            .trigger(trigger)
            .render_item(|item: &SelectEntry| {
                view()
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .items_center()
                    .bg(move || theme().card)
                    .hover(|s| s.bg(move || theme().accent))
                    .child(td(item.title.clone()))
            })
            .on_change(move |v: &Option<SharedString>| {
                if let Some(v) = v {
                    value.set(v.clone());
                }
            }),
        None,
    )
}

fn editor(state: State, ed: Editor) -> View {
    let input = move |hint, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v)).readonly(move || state.busy.get())
    };
    let comment_hint = if state
        .status
        .with(|s| s.as_ref().is_some_and(|s| s.backend == "firewalld"))
    {
        t!("firewall.audit_only")
    } else if ed.nftables {
        t!("firewall.nft_comment")
    } else {
        t!("firewall.comment_hint")
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            form_grid()
                .child(form_cell(choice(
                    state,
                    t!("firewall.action"),
                    ed.action,
                    [
                        ("allow", t!("firewall.allow")),
                        ("deny", t!("firewall.deny")),
                    ],
                )))
                .child(form_cell(choice(
                    state,
                    t!("firewall.protocol"),
                    ed.protocol,
                    [("tcp", t!("firewall.tcp")), ("udp", t!("firewall.udp"))],
                ))),
        )
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("firewall.port"),
                    input(t!("firewall.port_example"), ed.port),
                    Some(t!("firewall.port_hint_multi")),
                )))
                .child(form_cell(field_group(
                    t!("firewall.source"),
                    input(t!("firewall.source_example"), ed.source),
                    Some(t!("firewall.source_hint")),
                ))),
        )
        .child(dynamic(move || port_feedback(ed.port.get())))
        .child(field_group(
            t!("firewall.comment"),
            input(t!("firewall.comment_example"), ed.comment),
            Some(comment_hint),
        ))
}

fn ban_editor(state: State, ed: BanEditor) -> View {
    let field = move |hint, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v)).readonly(move || state.busy.get())
    };
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("firewall.ban_ip"),
                    field(t!("firewall.ban_ip_example"), ed.ip),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("firewall.ban_duration"),
                    field("60".into(), ed.minutes),
                    Some(t!("firewall.ban_duration_hint")),
                ))),
        )
        .child(field_group(
            t!("firewall.ban_reason"),
            field(t!("firewall.ban_reason_example"), ed.reason),
            None,
        ))
        .child(inline_alert(t!("firewall.ban_dry_run_hint"), || {
            Tone::Warning
        }))
        .child(
            checkbox()
                .accessibility_label(t!("firewall.ban_confirm_label"))
                .disabled(move || state.busy.get())
                .checked(move || ed.confirm.get())
                .on_change(move |checked: &bool| ed.confirm.set(*checked))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(t!("firewall.ban_confirm_label"))
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground),
                ),
        )
}

fn forward_editor(state: State, ed: ForwardEditor) -> View {
    let field = move |hint, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v))
            .readonly(move || state.busy.get())
            .on_submit(move |_: &str| state.submit_forward(ed))
    };
    view()
        .w_full()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("firewall.fwd_listen"),
                    field(t!("firewall.fwd_listen_example"), ed.listen_port),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("firewall.fwd_target_host"),
                    field(t!("firewall.fwd_target_example"), ed.target_host),
                    None,
                ))),
        )
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("firewall.fwd_target_port"),
                    field(t!("firewall.fwd_target_port_example"), ed.target_port),
                    None,
                )))
                .child(form_cell(choice(
                    state,
                    t!("firewall.fwd_protocol"),
                    ed.protocol,
                    [("tcp", t!("firewall.tcp")), ("udp", t!("firewall.udp"))],
                ))),
        )
}

fn bulk_rejected_header() -> AnyElement {
    table_header()
        .w_full()
        .min_w(px(0.0))
        .h(px(34.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            table_head()
                .w(px(48.0))
                .flex_none()
                .child(th(t!("firewall.bulk_col_line"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.bulk_col_raw"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.bulk_col_reason"))),
        )
        .into_element()
}

fn bulk_rejected_table(rows: &[BulkRejected]) -> AnyElement {
    table_panel()
        .child(
            table()
                .accessibility_label(t!("firewall.bulk_rejected_title"))
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .child(when(|| window().width.0 >= 680.0, bulk_rejected_header))
                .child(
                    table_body()
                        .w_full()
                        .flex_col()
                        .children(rows.iter().map(|row| {
                            table_row()
                                .min_h(px(44.0))
                                .items_center()
                                .gap(px(12.0))
                                .px(px(12.0))
                                .py(px(8.0))
                                .border_b_1()
                                .border_color(move || theme().border)
                                .child(
                                    table_cell()
                                        .w(px(48.0))
                                        .flex_none()
                                        .child(td_muted(row.line.to_string())),
                                )
                                .child(
                                    table_cell()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(with_tip(td_mono(row.raw.clone()), row.raw.clone())),
                                )
                                .child(table_cell().flex_1().min_w(px(0.0)).child(with_tip(
                                    td_muted(row.reason.clone()),
                                    row.reason.clone(),
                                )))
                        })),
                ),
        )
        .into_element()
}

fn bulk_preview_view(result: &BulkResult) -> View {
    let accepted = result.accepted.len();
    let rejected = result.rejected.len();
    let duplicates = result.skipped_duplicates;
    let (alert, alert_tone) = if accepted == 0 && rejected == 0 {
        (t!("firewall.bulk_preview_empty"), Tone::Muted)
    } else if rejected == 0 {
        (
            t!("firewall.bulk_preview_ok", count = accepted),
            Tone::Success,
        )
    } else {
        (
            t!("firewall.bulk_preview_warn", count = rejected),
            Tone::Warning,
        )
    };
    let mut panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(
            action_group()
                .child(status_badge(
                    t!("firewall.bulk_accepted", count = accepted),
                    || Tone::Success,
                ))
                .child(status_badge(
                    t!("firewall.bulk_rejected", count = rejected),
                    move || {
                        if rejected == 0 {
                            Tone::Muted
                        } else {
                            Tone::Danger
                        }
                    },
                ))
                .child(status_badge(
                    t!("firewall.bulk_duplicates", count = duplicates),
                    || Tone::Muted,
                )),
        )
        .child(inline_alert(alert, move || alert_tone));
    if rejected > 0 {
        panel = panel.child(bulk_rejected_table(&result.rejected));
    }
    panel
}

fn bulk_result_view(result: &BulkResult) -> View {
    let failed = result.failed.len();
    let (alert, alert_tone) = if failed == 0 {
        (
            t!("firewall.bulk_applied", count = result.applied),
            Tone::Success,
        )
    } else {
        (
            t!(
                "firewall.bulk_partial",
                applied = result.applied,
                failed = failed
            ),
            Tone::Warning,
        )
    };
    let mut panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(inline_alert(alert, move || alert_tone));
    if failed > 0 {
        panel = panel
            .child(
                text(t!("firewall.bulk_failed_title"))
                    .text_size(px(12.0))
                    .text_color(move || theme().foreground),
            )
            .child(
                table_panel().child(
                    table()
                        .accessibility_label(t!("firewall.bulk_failed_title"))
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .child(
                            table_header()
                                .w_full()
                                .min_w(px(0.0))
                                .h(px(34.0))
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .gap(px(12.0))
                                .px(px(12.0))
                                .border_b_1()
                                .border_color(move || theme().border)
                                .bg(move || theme().background)
                                .child(
                                    table_head()
                                        .w(px(48.0))
                                        .flex_none()
                                        .child(th(t!("firewall.bulk_col_line"))),
                                )
                                .child(
                                    table_head()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(th(t!("firewall.bulk_col_reason"))),
                                ),
                        )
                        .child(table_body().w_full().flex_col().children(
                            result.failed.iter().map(|row| {
                                table_row()
                                    .min_h(px(44.0))
                                    .items_center()
                                    .gap(px(12.0))
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .border_b_1()
                                    .border_color(move || theme().border)
                                    .child(
                                        table_cell()
                                            .w(px(48.0))
                                            .flex_none()
                                            .child(td_muted(row.line.to_string())),
                                    )
                                    .child(table_cell().flex_1().min_w(px(0.0)).child(with_tip(
                                        td_muted(row.reason.clone()),
                                        row.reason.clone(),
                                    )))
                            }),
                        )),
                ),
            );
    }
    panel
}

fn bulk_editor(state: State, ed: BulkEditor) -> View {
    let input = text_field(t!("firewall.bulk_placeholder"), ed.lines, move |value| {
        ed.lines.set(value);
        if ed.preview.with_untracked(Option::is_some) {
            ed.preview.set(None);
        }
        if ed.result.with_untracked(Option::is_some) {
            ed.result.set(None);
        }
    })
    .multiline(true)
    .h(px(150.0))
    .readonly(move || state.busy.get());
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(field_group(
            t!("firewall.bulk_lines_label"),
            input,
            Some(t!("firewall.bulk_hint")),
        ))
        .child(inline_alert(t!("firewall.bulk_limit"), || Tone::Info))
        .child(dynamic(move || {
            ed.preview.get().map(|result| bulk_preview_view(&result))
        }))
        .child(dynamic(move || {
            ed.result.get().map(|result| bulk_result_view(&result))
        }))
}

fn modal(state: State, dialog: Dialog) -> impl IntoElement {
    let back = match &dialog {
        Dialog::BulkConfirm(ed) => Some(*ed),
        _ => None,
    };
    let close = Rc::new(move || {
        if let Some(ed) = back {
            if !state.busy.get_untracked() {
                state.open(Dialog::Bulk(ed));
            }
        } else {
            state.close();
        }
    });
    let cancel = close.clone();
    let footer_dialog = dialog.clone();
    let badge: Option<(String, Tone)> = match &dialog {
        Dialog::Add(_) => Some((t!("dlginfra_badge_create"), Tone::Info)),
        Dialog::BanAdd(_) => Some((t!("dlginfra_badge_create"), Tone::Info)),
        Dialog::ForwardAdd(_) => Some((t!("dlginfra_badge_create"), Tone::Info)),
        Dialog::GuardApply(_) => Some((t!("dlginfra_badge_warning"), Tone::Warning)),
        Dialog::Bulk(_) => Some((t!("dlginfra_badge_batch"), Tone::Warning)),
        Dialog::BulkConfirm(_) => Some((t!("dlginfra_badge_batch"), Tone::Danger)),
    };
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP));
    let (title, submit, width, danger) = match dialog {
        Dialog::Add(ed) => {
            body = body
                .child(editor(state, ed))
                .child(inline_alert(t!("infra5_firewall_rule_scope"), || {
                    Tone::Warning
                }))
                .child(inline_alert(t!("firewall.docker_iptables_hint"), || {
                    Tone::Warning
                }));
            (t!("firewall.add"), t!("firewall.save"), 600.0, true)
        }
        Dialog::BanAdd(ed) => {
            body = body.child(ban_editor(state, ed));
            (
                t!("firewall.ban_add_title"),
                t!("firewall.ban_add"),
                560.0,
                true,
            )
        }
        Dialog::GuardApply(ed) => {
            body = body.child(guard::editor(state, ed));
            (
                t!("firewall.guard_title"),
                t!("firewall.guard_confirm"),
                600.0,
                true,
            )
        }
        Dialog::ForwardAdd(ed) => {
            body = body.child(forward_editor(state, ed));
            (
                t!("firewall.fwd_add_title"),
                t!("firewall.fwd_add"),
                560.0,
                false,
            )
        }
        Dialog::Bulk(ed) => {
            body = body.child(bulk_editor(state, ed));
            (
                t!("firewall.bulk_title"),
                t!("firewall.bulk_apply"),
                640.0,
                false,
            )
        }
        Dialog::BulkConfirm(ed) => {
            let accepted = ed
                .preview
                .with(|p| p.as_ref().map(|r| r.accepted.len()).unwrap_or(0));
            let ports = ed.preview.with(|p| {
                p.as_ref()
                    .map(|r| affected_ports(&r.accepted))
                    .unwrap_or_default()
            });
            body = body
                .child(inline_alert(t!("firewall.bulk_confirm_warning"), || {
                    Tone::Warning
                }))
                .child(inline_alert(t!("firewall.docker_iptables_hint"), || {
                    Tone::Warning
                }))
                .child(td_muted(format!(
                    "{}\n{}\n{}",
                    t!("firewall.bulk_confirm_count", count = accepted),
                    t!("firewall.reload_ports_label"),
                    ports
                )));
            (
                t!("firewall.bulk_confirm_title"),
                t!("firewall.bulk_confirm_apply"),
                500.0,
                true,
            )
        }
    };
    body = body.child(dynamic(move || state.dialog_error.get().map(error_state)));
    let rule_action = matches!(&footer_dialog, Dialog::Add(_));
    let footer = match footer_dialog {
        Dialog::Bulk(ed) => {
            let has_result = move || ed.result.with(Option::is_some);
            let idle = move || state.write_disabled();
            let can_apply = move || {
                !state.write_disabled()
                    && ed
                        .preview
                        .with(|p| p.as_ref().is_some_and(|result| result.can_apply()))
            };
            action_group()
                .w_full()
                .justify_end()
                .child(when(
                    move || !has_result(),
                    move || {
                        action_group()
                            .child(button_secondary_state(
                                t!("common.cancel"),
                                move || state.busy.get(),
                                move || state.close(),
                            ))
                            .child(button_secondary_state(
                                move || {
                                    if state.busy.get() {
                                        t!("infra4_firewall_bulk_previewing")
                                    } else {
                                        t!("firewall.bulk_preview")
                                    }
                                },
                                idle,
                                move || state.preview_bulk(ed),
                            ))
                            .child(button_primary_state(
                                t!("firewall.bulk_apply"),
                                move || !can_apply(),
                                move || state.open(Dialog::BulkConfirm(ed)),
                            ))
                    },
                ))
                .child(when(has_result, move || {
                    button_secondary_state(
                        t!("firewall.bulk_close"),
                        move || state.busy.get(),
                        move || state.close(),
                    )
                }))
        }
        Dialog::BulkConfirm(ed) => {
            let disabled = move || state.write_disabled();
            let label = move || {
                if state.busy.get() {
                    t!("firewall.bulk_applying")
                } else {
                    t!("firewall.bulk_confirm_apply")
                }
            };
            action_group()
                .w_full()
                .justify_end()
                .child(button_secondary_state(
                    t!("common.cancel"),
                    move || state.busy.get(),
                    move || cancel(),
                ))
                .child(danger_confirm(label, disabled, move || {
                    state.apply_bulk(ed)
                }))
        }
        _ => {
            let disabled = move || {
                if rule_action {
                    state.disabled()
                } else {
                    state.write_disabled()
                }
            };
            let label = move || {
                if state.busy.get() {
                    t!("firewall.submitting")
                } else {
                    submit.clone()
                }
            };
            let press = move || match state.dialog.get_untracked() {
                Some(Dialog::BanAdd(ed)) => state.submit_ban(ed),
                Some(Dialog::GuardApply(ed)) => state.submit_guard(Some(ed)),
                Some(Dialog::ForwardAdd(ed)) => state.submit_forward(ed),
                _ => state.submit(),
            };
            let footer = action_group()
                .w_full()
                .justify_end()
                .child(button_secondary_state(
                    t!("common.cancel"),
                    move || state.busy.get(),
                    move || state.close(),
                ));
            if danger {
                footer.child(danger_confirm(label, disabled, press))
            } else {
                footer.child(button_primary_state(label, disabled, press))
            }
        }
    };
    let mut frame = ModalFrame::new(title, width, close, body).footer(footer);
    if let Some((label, tone)) = badge {
        frame = frame.badge(label, tone);
    }
    modal_frame(frame)
}

fn cs_service_badge(service: &str) -> (String, Tone) {
    match service {
        "active" => (t!("firewall.crowdsec_service_active"), Tone::Success),
        "inactive" => (t!("firewall.crowdsec_service_inactive"), Tone::Danger),
        "unavailable" => (t!("firewall.crowdsec_service_unavailable"), Tone::Warning),
        _ => (t!("firewall.crowdsec_service_unknown"), Tone::Muted),
    }
}

fn crowdsec_decision_header() -> AnyElement {
    table_header()
        .w_full()
        .min_w(px(0.0))
        .h(px(34.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            table_head()
                .w(px(88.0))
                .flex_none()
                .child(th(t!("firewall.crowdsec_col_id"))),
        )
        .child(
            table_head()
                .w(px(152.0))
                .flex_none()
                .child(th(t!("firewall.crowdsec_col_ip"))),
        )
        .child(
            table_head()
                .w(px(68.0))
                .flex_none()
                .child(th(t!("firewall.crowdsec_col_type"))),
        )
        .child(
            table_head()
                .w(px(70.0))
                .flex_none()
                .child(th(t!("firewall.crowdsec_col_scope"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.crowdsec_col_reason"))),
        )
        .child(
            table_head()
                .w(px(150.0))
                .flex_none()
                .child(th(t!("firewall.crowdsec_col_until"))),
        )
        .child(
            table_head()
                .w(px(56.0))
                .flex_none()
                .child(th(t!("firewall.crowdsec_col_country"))),
        )
        .into_element()
}

fn decision_kind_badge(kind: &str) -> View {
    let (label, tone) = if kind.is_empty() {
        (t!("common.unknown"), Tone::Muted)
    } else {
        match kind {
            "ban" | "drop" => (kind.to_string(), Tone::Danger),
            "captcha" | "throttle" => (kind.to_string(), Tone::Warning),
            _ => (kind.to_string(), Tone::Info),
        }
    };
    status_badge(label, move || tone)
}

fn crowdsec_decision_row(decision: &CrowdSecDecision, narrow: bool) -> AnyElement {
    let (scope_label, scope_tone) = if decision.scope.is_empty() {
        (t!("common.unknown"), Tone::Muted)
    } else {
        (decision.scope.clone(), Tone::Info)
    };
    let (country_label, country_tone) = if decision.country.is_empty() {
        (t!("common.unknown"), Tone::Muted)
    } else {
        (decision.country.clone(), Tone::Info)
    };
    let kind = decision_kind_badge(&decision.kind);
    let id = decision.id.to_string();
    let id = copyable(td_mono(id.clone()), t!("firewall.crowdsec_col_id"), id);
    let value = copyable(
        td_mono(decision.value.clone()),
        t!("firewall.crowdsec_col_ip"),
        decision.value.clone(),
    );
    if narrow {
        return table_row()
            .flex_wrap()
            .min_h(px(44.0))
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(move || theme().border)
            .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
            .child(
                table_cell()
                    .flex_1()
                    .min_w(px(160.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        action_group()
                            .child(id)
                            .child(kind)
                            .child(status_badge(scope_label, move || scope_tone))
                            .child(status_badge(country_label, move || country_tone)),
                    )
                    .child(value)
                    .child(with_tip(
                        td_muted(decision.reason.clone()),
                        decision.reason.clone(),
                    ))
                    .child(td_muted(decision.until.clone())),
            )
            .into_element();
    }
    table_row()
        .min_h(px(44.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
        .child(table_cell().w(px(88.0)).flex_none().child(id))
        .child(table_cell().w(px(152.0)).flex_none().child(value))
        .child(table_cell().w(px(68.0)).flex_none().child(kind))
        .child(
            table_cell()
                .w(px(70.0))
                .flex_none()
                .child(status_badge(scope_label, move || scope_tone)),
        )
        .child(table_cell().flex_1().min_w(px(0.0)).child(with_tip(
            td(decision.reason.clone()),
            decision.reason.clone(),
        )))
        .child(
            table_cell()
                .w(px(150.0))
                .flex_none()
                .child(td_muted(decision.until.clone())),
        )
        .child(
            table_cell()
                .w(px(56.0))
                .flex_none()
                .child(status_badge(country_label, move || country_tone)),
        )
        .into_element()
}

fn crowdsec_view(state: State) -> View {
    let data = match state.crowdsec.get() {
        None => return loading_state(t!("firewall.loading")),
        Some(Err(error)) => return retry_error(error, move || state.load_crowdsec()),
        Some(Ok(data)) => data,
    };
    let (cscli_label, cscli_tone) = if data.cscli_available {
        (t!("firewall.crowdsec_cscli_available"), Tone::Success)
    } else {
        (t!("firewall.crowdsec_cscli_missing"), Tone::Warning)
    };
    let (engine_label, engine_tone) = cs_service_badge(&data.engine.service);
    let (bouncer_label, bouncer_tone) = cs_service_badge(&data.bouncer.service);
    let version_known = !data.engine.version.is_empty();
    let version = if data.engine.version.is_empty() {
        t!("firewall.crowdsec_version_unknown")
    } else {
        t!(
            "firewall.crowdsec_version",
            version = data.engine.version.clone()
        )
    };
    let installed = |ok: bool| {
        if ok {
            t!("firewall.crowdsec_installed")
        } else {
            t!("firewall.crowdsec_not_installed")
        }
    };
    let engine_ok = data.engine.installed;
    let bouncer_ok = data.bouncer.installed;
    let (engine_installed, bouncer_installed, cscli_badge) = (
        installed(engine_ok),
        installed(bouncer_ok),
        cscli_label.clone(),
    );
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            action_group()
                .child(status_badge(t!("firewall.crowdsec_title"), || Tone::Info))
                .child(status_badge(cscli_badge, move || cscli_tone)),
            action_group().child(button_secondary_state(
                move || {
                    if state.crowdsec_loading.get() {
                        t!("firewall.loading")
                    } else {
                        t!("common.refresh")
                    }
                },
                move || state.crowdsec_loading.get(),
                move || state.load_crowdsec(),
            )),
        ))
        .child(section(
            t!("firewall.crowdsec_status_title"),
            None,
            view()
                .w_full()
                .flex_col()
                .gap(px(8.0))
                .child(
                    chip_group().child(status_badge(t!("firewall.crowdsec_cscli"), move || {
                        cscli_tone
                    })),
                )
                .child(
                    chip_group()
                        .child(status_badge(t!("firewall.crowdsec_engine"), || Tone::Info))
                        .child(status_badge(engine_installed, move || {
                            if engine_ok {
                                Tone::Success
                            } else {
                                Tone::Warning
                            }
                        }))
                        .child(status_badge(version, move || {
                            if version_known {
                                Tone::Info
                            } else {
                                Tone::Muted
                            }
                        }))
                        .child(status_badge(engine_label, move || engine_tone)),
                )
                .child(
                    chip_group()
                        .child(status_badge(data.bouncer.name.clone(), || Tone::Info))
                        .child(status_badge(bouncer_installed, move || {
                            if bouncer_ok {
                                Tone::Success
                            } else {
                                Tone::Warning
                            }
                        }))
                        .child(status_badge(bouncer_label, move || bouncer_tone)),
                ),
        ));
    if let Some(code) = data.decisions_error.clone() {
        body = body.child(inline_alert(
            t!("firewall.crowdsec_decisions_error", code = code),
            || Tone::Warning,
        ));
    }
    let decisions = &data.decisions;
    let truncated = data.decisions_truncated;
    let narrow = window().width.0 < 920.0;
    let decisions_body = view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(when(
            move || truncated,
            || inline_alert(t!("firewall.crowdsec_truncated"), || Tone::Warning),
        ))
        .child(if decisions.is_empty() {
            empty_state(
                t!("firewall.crowdsec_decisions_empty"),
                Some(t!("firewall.crowdsec_decisions_empty_desc")),
                Some(
                    button_secondary_state(
                        t!("common.refresh"),
                        move || state.crowdsec_loading.get(),
                        move || state.load_crowdsec(),
                    )
                    .into_element(),
                ),
            )
            .into_element()
        } else {
            table_panel()
                .child(
                    table()
                        .accessibility_label(t!("firewall.crowdsec_decisions_title"))
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .child(when(move || !narrow, crowdsec_decision_header))
                        .child(
                            table_body().w_full().min_w(px(0.0)).flex_col().children(
                                decisions
                                    .iter()
                                    .map(|decision| crowdsec_decision_row(decision, narrow)),
                            ),
                        ),
                )
                .into_element()
        });
    body = body.child(section(
        t!("firewall.crowdsec_decisions_title"),
        Some(t!("firewall.crowdsec_decisions_hint")),
        decisions_body,
    ));
    let steps = view()
        .w_full()
        .flex_col()
        .gap(px(6.0))
        .children(data.guide.iter().enumerate().map(|(idx, step)| {
            view()
                .w_full()
                .flex_row()
                .gap(px(8.0))
                .child(fixed(20.0).child(td_muted(format!("{}.", idx + 1))))
                .child(col().child(text(step.clone()).text_size(px(12.0))))
        }))
        .child(
            view()
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(SharedString::from(t!("firewall.crowdsec_github")))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(SharedString::from(
                        "https://github.com/crowdsecurity/crowdsec",
                    ))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(SharedString::from(t!("firewall.crowdsec_nginx_docs")))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(SharedString::from(
                        "https://docs.crowdsec.net/u/bouncers/nginx",
                    ))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
                ),
        );
    body.child(section(
        t!("firewall.crowdsec_guide_title"),
        Some(t!("firewall.crowdsec_guide_desc")),
        steps,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Command, Core, MountItem, PayloadValue, ROOT_ID, element::Root,
        platform::Os,
    };

    /// 当前批次里的原生确认框（最近打开的那个）。
    fn dialog_request(items: &[MountItem]) -> Option<(u32, nsh_core::AlertDialogRequest)> {
        items.iter().rev().find_map(|item| match item {
            MountItem::Command {
                command: Command::Dialog(request),
                ..
            } => Some((request.id, (**request).clone())),
            _ => None,
        })
    }

    /// 按序号作答：0 为取消，1 为确认。
    fn answer_dialog(
        core: &mut Core<ApproxTextEngine>,
        dialog_id: u32,
        index: i32,
    ) -> Vec<MountItem> {
        core.component_event(
            ROOT_ID,
            EventKind::Dialog,
            &EventPayload::Map(vec![
                ("id", PayloadValue::Number(f64::from(dialog_id))),
                ("index", PayloadValue::Number(f64::from(index))),
            ]),
        );
        core.commit().map(|batch| batch.items).unwrap_or_default()
    }

    #[test]
    fn unified_tabs_prefer_available_services_and_keep_both_recovery_paths() {
        use UnifiedTab::{Firewall, Network};
        for tab in [Firewall, Network] {
            assert_eq!(tab.available(true, true), tab);
            assert_eq!(tab.available(false, true), Network);
            assert_eq!(tab.available(true, false), Firewall);
            assert_eq!(tab.available(false, false), tab);
        }
    }

    #[test]
    fn editor_validates_and_trims_payload_before_submit() {
        crate::with_page_owner(|| {
            let ed = Editor::new(false);
            for port in [
                "",
                "0",
                "+1",
                "65536",
                "1:0",
                "2:1",
                "1:65536",
                "1:2:3",
                "22,65536",
                "80,abc",
                "90-99,110-120,0",
            ] {
                ed.port.set(port.into());
                assert!(ed.payloads().is_err(), "port {port:?}");
            }
            for port in ["1", "65535", "80:80", " 8000:9000 "] {
                ed.port.set(port.into());
                assert_eq!(ed.payloads().unwrap().len(), 1);
            }
            ed.port.set("80,88".into());
            assert_eq!(
                ed.payloads()
                    .unwrap()
                    .iter()
                    .map(|body| body["port"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                vec!["80", "88"]
            );
            ed.port.set("90-99,110-120,8080".into());
            assert_eq!(
                ed.payloads()
                    .unwrap()
                    .iter()
                    .map(|body| body["port"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                vec!["90:99", "110:120", "8080"]
            );
            ed.port.set("8000:9000".into());
            for source in ["host", "127.0.0.1/33", "::/129", "10.0.0.1/+1", "*/0"] {
                ed.source.set(source.into());
                assert!(ed.payloads().is_err());
            }
            for source in [
                "*",
                "0.0.0.0/0",
                "10.0.0.1/32",
                "::1/128",
                " 2001:db8::/64 ",
            ] {
                ed.source.set(source.into());
                assert_eq!(ed.payloads().unwrap().len(), 1);
            }
            ed.action.set("deny".into());
            ed.protocol.set("udp".into());
            ed.comment.set(" 测试 ".into());
            assert_eq!(
                ed.payloads().unwrap(),
                vec![
                    json!({"action":"deny","protocol":"udp","port":"8000:9000","source":"2001:db8::/64","comment":"测试"})
                ]
            );
            ed.comment.set("界".repeat(64));
            assert!(ed.payloads().is_ok());
            let nft = Editor {
                nftables: true,
                ..ed
            };
            assert!(nft.payloads().is_err());
            nft.comment.set(format!("{}a", "界".repeat(40)));
            assert!(nft.payloads().is_ok());
            nft.comment.set(format!("{}ab", "界".repeat(40)));
            assert!(nft.payloads().is_err());
            ed.comment.set("界".repeat(65));
            assert!(ed.payloads().is_err());
            ed.comment.set("test\n".into());
            assert!(ed.payloads().is_err());

            let ban = BanEditor::new(" 198.51.100.7 ".into());
            assert_eq!(ban.payload().unwrap()["ip"], "198.51.100.7");
            assert_eq!(ban.payload().unwrap()["expires_at"], Value::Null);
            assert_eq!(ban.payload().unwrap()["confirm"], false);
            ban.minutes.set("60".into());
            assert!(ban.payload().unwrap()["expires_at"].as_i64().unwrap() > now_secs());
            ban.minutes.set("525601".into());
            assert!(ban.payload().is_err());
            ban.ip.set("10.0.0.1".into());
            assert!(ban.payload().is_err());
            ban.ip.set("198.51.100.7/32".into());
            assert!(ban.payload().is_err());

            let fwd = ForwardEditor::new();
            assert!(fwd.payload().is_err());
            fwd.listen_port.set("18080".into());
            fwd.target_host.set("10.0.0.8".into());
            fwd.target_port.set("80".into());
            assert_eq!(
                fwd.payload().unwrap(),
                json!({"listen_port":18080,"target_host":"10.0.0.8","target_port":80,"protocol":"tcp","enabled":true})
            );
            fwd.listen_port.set("0".into());
            assert!(fwd.payload().is_err());
            fwd.listen_port.set("22".into());
            assert!(fwd.payload().is_ok());
            fwd.target_host.set("host.local".into());
            assert!(fwd.payload().is_err());
        });
    }

    #[component]
    fn NftSurface() -> impl IntoElement {
        let state = State::new();
        state.status.set(Some(Rc::new(Status {
            backend: "nftables".into(),
            available: true,
            active: false,
            rules: vec![],
        })));
        assert!(!state.disabled());
        page_view(state)
    }

    #[test]
    fn nft_missing_table_offers_rules_not_service_controls() {
        let mut core = Core::new(ApproxTextEngine, Size::new(Points(1280.0), Points(800.0)));
        core.mount_root(&Root::new::<NftSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        let has = |key: &str| {
            mounted.iter().any(
                |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
            )
        };
        for key in [
            "firewall.nftables",
            "firewall.nft_hint",
            "firewall.add",
            "firewall.empty",
        ] {
            assert!(has(key), "missing {key}");
        }
        for key in [
            "firewall.enable",
            "firewall.reload",
            "firewall.firewalld_inactive",
        ] {
            assert!(!has(key), "unexpected {key}");
        }
    }

    #[component]
    fn FirewallSurface() -> impl IntoElement {
        let state = State::new();
        state.status.set(Some(Rc::new(Status {
            backend: "ufw".into(),
            available: true,
            active: true,
            rules: vec![Rule {
                id: "7".into(),
                action: "allow".into(),
                protocol: "tcp".into(),
                port: "443".into(),
                source: "10.0.0.0/8".into(),
                comment: "Private HTTPS".into(),
            }],
        })));
        state.bans.set(Some(Ok(Rc::new(BansData {
            items: vec![IpBan {
                id: 3,
                ip: "198.51.100.7".into(),
                reason: "SSH 爆破".into(),
                source: "ssh".into(),
                failed_count: 12,
                status: "pending".into(),
                effective_status: "pending".into(),
                plan: "ufw deny from 198.51.100.7".into(),
                expires_at: None,
                created_at: 1_700_000_000,
            }],
        }))));
        state.forwards.set(Some(Ok(Rc::new(ForwardsData {
            items: vec![Forward {
                id: 5,
                listen_port: 18080,
                target_host: "10.0.0.8".into(),
                target_port: 80,
                protocol: "tcp".into(),
                enabled: true,
                plan: "iptables -t nat".into(),
                applied: false,
                created_at: 1_700_000_000,
            }],
            min_port: 1024,
            max_port: 65535,
        }))));
        state.scans.set(Some(Ok(Rc::new(ScansData {
            items: vec![ScanReport {
                id: 9,
                started_at: 1_700_000_000,
                finished_at: 1_700_000_001,
                score: 72,
                status: "completed".into(),
                items: vec![ScanItem {
                    id: "ssh_root_login".into(),
                    title: "SSH root 登录检查".into(),
                    severity: "high".into(),
                    status: "fail".into(),
                    detail: "PermitRootLogin=yes".into(),
                    advice: "改为 prohibit-password".into(),
                    suggestion: Some(json!({"page":"ssh"})),
                }],
            }],
        }))));
        state.guard.set(Some(Ok(Rc::new(
            serde_json::from_value(json!({
                "available": true, "active": true,
                "ports": [{"port":8443,"protocol":"tcp"}],
                "allowlist": ["2001:db8::/64"], "detail": "Guard online"
            }))
            .unwrap(),
        ))));
        state
            .findings
            .items
            .set(Some(Rc::new(findings::FindingsData {
                items: vec![findings::SecurityFinding {
                    id: 21,
                    code: "ssh_root_login".into(),
                    title: "SSH 允许 root 密码登录".into(),
                    severity: "high".into(),
                    evidence: "[ssh_root_login] PermitRootLogin=yes".into(),
                    poe: "direct".into(),
                    status: "verified".into(),
                    first_seen_at: 1_700_000_000,
                    last_checked_at: 1_700_000_100,
                    retest_count: 1,
                    notes: "待变更窗口修复".into(),
                    latest_retest: Some(findings::FindingRetest {
                        id: 5,
                        finding_id: 21,
                        outcome: "still_reproducible".into(),
                        evidence: "[ssh_root_login] PermitRootLogin=yes".into(),
                        scan_id: Some(9),
                        created_at: 1_700_000_100,
                    }),
                    retests: vec![findings::FindingRetest {
                        id: 5,
                        finding_id: 21,
                        outcome: "still_reproducible".into(),
                        evidence: "[ssh_root_login] PermitRootLogin=yes".into(),
                        scan_id: Some(9),
                        created_at: 1_700_000_100,
                    }],
                }],
            })));
        state.selected_scan.set(Some(9));
        page_view(state)
    }

    #[test]
    fn rendered_rules_and_editor_work_at_desktop_and_mobile_widths() {
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<FirewallSurface>(|| ()));
            let mut mounted = core.commit().unwrap().items;
            let has = |items: &[MountItem], key: &str| {
                items.iter().any(
                    |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
                )
            };
            for label in [
                "TCP",
                "443",
                "10.0.0.0/8",
                "Private HTTPS",
                "firewall.disable",
            ] {
                assert!(has(&mounted, label), "missing {label}");
            }
            for (button, expected) in [
                ("firewall.add", "firewall.source_hint"),
                ("firewall.save", "firewall.invalid_port"),
            ] {
                let mut node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Text { id, text, .. } if text.text.ends_with(button) => {
                            Some(*id)
                        }
                        _ => None,
                    })
                    .unwrap();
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
                        .unwrap();
                }
                core.component_event(node, EventKind::Press, &EventPayload::None);
                let changes = core.commit().unwrap().items;
                assert!(has(&changes, expected), "missing {expected}");
                mounted.extend(changes);
            }
        }
    }

    #[test]
    fn security_tabs_render_bans_forwards_and_report() {
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<FirewallSurface>(|| ()));
            let mut mounted = core.commit().unwrap().items;
            let has = |items: &[MountItem], key: &str| {
                items.iter().any(
                    |item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)),
                )
            };
            let click = |core: &mut Core<ApproxTextEngine>,
                         mounted: &mut Vec<MountItem>,
                         label: &str,
                         nth: usize| {
                let mut matches: Vec<_> = mounted
                    .iter()
                    .rev()
                    .filter_map(|item| match item {
                        MountItem::Text { id, text, .. } if text.text.ends_with(label) => Some(*id),
                        _ => None,
                    })
                    .collect();
                matches.sort();
                let mut node = matches[nth.min(matches.len() - 1)];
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
                        .unwrap();
                }
                core.component_event(node, EventKind::Press, &EventPayload::None);
                let changes = core.commit().unwrap().items;
                mounted.extend(changes);
            };

            click(&mut core, &mut mounted, "firewall.tab_bans", 0);
            for text in ["198.51.100.7", "SSH 爆破", "firewall.ban_status_pending"] {
                assert!(has(&mounted, text), "missing {text}");
            }
            click(&mut core, &mut mounted, "firewall.tab_forwards", 0);
            for text in ["18080", "10.0.0.8", "firewall.fwd_planned"] {
                assert!(has(&mounted, text), "missing {text}");
            }
            click(&mut core, &mut mounted, "firewall.tab_guard", 0);
            for label in [
                "8443/tcp",
                "2001:db8::/64",
                "Guard online",
                "firewall.guard_edit",
            ] {
                assert!(has(&mounted, label), "missing {label}");
            }
            click(&mut core, &mut mounted, "firewall.guard_disable", 0);
            let (dialog_id, dialog) = dialog_request(&mounted).expect("native alert dialog");
            let title = dialog.title.clone().unwrap_or_default();
            assert!(title.ends_with("firewall.guard_disable"), "{title}");
            let message = dialog.message.clone().unwrap_or_default();
            assert!(
                message.ends_with("firewall.guard_disable_warning"),
                "{message}"
            );
            assert!(dialog.cancelable, "Esc 可取消停用保护");
            assert!(!dialog.sheet, "停用保护是确认弹窗，不是操作表");
            assert_eq!(dialog.buttons.len(), 2);
            assert!(
                dialog.buttons[0].text.ends_with("common.cancel"),
                "取消按钮"
            );
            assert!(
                dialog.buttons[1]
                    .text
                    .ends_with("firewall.guard_confirm_disable"),
                "确认停用按钮"
            );
            let answered = answer_dialog(&mut core, dialog_id, 0);
            assert!(dialog_request(&answered).is_none(), "取消后确认框已关闭");
            mounted.extend(answered);
            click(&mut core, &mut mounted, "firewall.tab_security", 0);
            for text in [
                "firewall.scan_score",
                "SSH root 登录检查",
                "PermitRootLogin=yes",
                "firewall.scan_advice",
            ] {
                assert!(has(&mounted, text), "missing {text}");
            }
            click(
                &mut core,
                &mut mounted,
                "firewall.security_subtab_findings",
                0,
            );
            for text in [
                "SSH 允许 root 密码登录",
                "firewall.finding_poe_direct",
                "firewall.finding_status_verified",
                "firewall.finding_outcome_still_reproducible",
                "firewall.finding_export",
            ] {
                assert!(has(&mounted, text), "missing {text} at width={width}");
            }
            click(&mut core, &mut mounted, "firewall.finding_detail_btn", 0);
            for text in [
                "firewall.finding_detail_title",
                "[ssh_root_login] PermitRootLogin=yes",
                "firewall.finding_retest_history",
                "firewall.finding_save",
            ] {
                assert!(
                    has(&mounted, text),
                    "missing {text} in detail modal at width={width}"
                );
            }
        }
    }

    #[test]
    fn crowdsec_service_badges_map_states() {
        crate::with_page_owner(|| {
            for (service, key, tone) in [
                ("active", "firewall.crowdsec_service_active", Tone::Success),
                (
                    "inactive",
                    "firewall.crowdsec_service_inactive",
                    Tone::Danger,
                ),
                (
                    "unavailable",
                    "firewall.crowdsec_service_unavailable",
                    Tone::Warning,
                ),
                ("failed", "firewall.crowdsec_service_unknown", Tone::Muted),
            ] {
                let (label, actual) = cs_service_badge(service);
                assert_eq!(label, t!(key));
                assert!(actual == tone, "{service}");
            }
        });
    }

    #[component]
    fn CrowdsecSurface() -> impl IntoElement {
        let state = State::new();
        state.status.set(Some(Rc::new(Status {
            backend: "ufw".into(),
            available: true,
            active: true,
            rules: vec![],
        })));
        state.tab.set(Tab::Crowdsec);
        state.crowdsec.set(Some(Ok(Rc::new(CrowdSecStatus {
            cscli_available: true,
            engine: CrowdSecEngine {
                installed: true,
                service: "active".into(),
                version: "1.7.8".into(),
            },
            bouncer: CrowdSecBouncer {
                installed: true,
                service: "active".into(),
                name: "crowdsec-nginx-bouncer".into(),
            },
            decisions: vec![CrowdSecDecision {
                id: 123,
                value: "203.0.113.9".into(),
                kind: "ban".into(),
                scope: "Ip".into(),
                reason: "crowdsecurity/http-probing".into(),
                until: "2026-12-31T12:00:00Z".into(),
                country: "US".into(),
            }],
            decisions_truncated: true,
            decisions_error: None,
            guide: vec!["安装 crowdsec 与 nginx bouncer".into()],
        }))));
        page_view(state)
    }

    #[test]
    fn crowdsec_tab_renders_status_decisions_and_guide() {
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<CrowdsecSurface>(|| ()));
            let mounted = core.commit().unwrap().items;
            let has = |key: &str| {
                mounted.iter().any(
                    |item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)),
                )
            };
            for text in [
                "firewall.tab_crowdsec",
                "firewall.crowdsec_cscli_available",
                "firewall.crowdsec_version",
                "firewall.crowdsec_service_active",
                "crowdsec-nginx-bouncer",
                "203.0.113.9",
                "crowdsecurity/http-probing",
                "2026-12-31T12:00:00Z",
                "firewall.crowdsec_truncated",
                "安装 crowdsec 与 nginx bouncer",
                "firewall.crowdsec_github",
                "https://github.com/crowdsecurity/crowdsec",
                "firewall.crowdsec_nginx_docs",
                "https://docs.crowdsec.net/u/bouncers/nginx",
            ] {
                assert!(has(text), "missing {text} at width={width}");
            }
            assert!(!has("firewall.fwd_add"), "crowdsec tab is read-only");
        }
    }

    #[test]
    fn port_list_export_and_affected_ports_are_consistent() {
        crate::with_page_owner(|| {
            assert_eq!(
                parse_port_list("80,88").unwrap(),
                vec!["80".to_string(), "88".to_string()]
            );
            assert_eq!(
                parse_port_list("90-99,110-120，8080").unwrap(),
                vec!["90:99", "110:120", "8080"]
            );
            assert!(parse_port_list(&format!("{},1", "80,".repeat(MAX_PORT_TOKENS))).is_err());
            let status = Status {
                backend: "ufw".into(),
                available: true,
                active: true,
                rules: vec![Rule {
                    id: "1".into(),
                    action: "allow".into(),
                    protocol: "tcp".into(),
                    port: "80,443".into(),
                    source: "Anywhere".into(),
                    comment: "web".into(),
                }],
            };
            assert_eq!(rule_ports(&status), "80, 443");
            let exported = rules_export_text(&status);
            assert!(exported.contains("allow tcp 80,443 Anywhere # web"));
            let accepted = vec![BulkAccepted {
                line: 1,
                action: "allow".into(),
                protocol: "tcp".into(),
                port: "90-99,110-120".into(),
                source: "0.0.0.0/0".into(),
                comment: "range".into(),
            }];
            assert_eq!(affected_ports(&accepted), "90:99, 110:120");
        });
    }

    #[test]
    fn bulk_result_deserializes_and_gates_apply() {
        crate::with_page_owner(|| {
            let preview: BulkResult = serde_json::from_value(json!({
                "dry_run": true,
                "accepted": [{
                    "line": 3, "action": "allow", "protocol": "tcp",
                    "port": "80", "source": "0.0.0.0/0", "comment": "web"
                }],
                "rejected": [{
                    "line": 1, "raw": "bad", "reason": "invalid_line: bad"
                }],
                "skipped_duplicates": 1,
                "applied": 0,
                "failed": []
            }))
            .unwrap();
            assert_eq!(preview.accepted.len(), 1);
            assert_eq!(preview.accepted[0].line, 3);
            assert_eq!(preview.skipped_duplicates, 1);
            assert!(!preview.can_apply());
            let mut clean = preview.clone();
            clean.rejected.clear();
            assert!(clean.can_apply());
            clean.failed.push(BulkFailure {
                line: 2,
                reason: "x".into(),
            });
            assert!(!clean.can_apply());
            clean.failed.clear();
            clean.dry_run = false;
            assert!(!clean.can_apply());
            clean.dry_run = true;
            clean.accepted.clear();
            assert!(!clean.can_apply());
            assert_eq!(bulk_lines("a\n\nb\n"), vec!["a", "", "b"]);
            assert!(BulkEditor::new().lines.get_untracked().is_empty());
        });
    }

    fn bulk_test_state(clean: bool) -> State {
        let state = State::new();
        state.status.set(Some(Rc::new(Status {
            backend: "ufw".into(),
            available: true,
            active: true,
            rules: vec![],
        })));
        let ed = BulkEditor::new();
        ed.lines.set("allow tcp 80 0.0.0.0/0 # web".into());
        ed.preview.set(Some(Rc::new(BulkResult {
            dry_run: true,
            accepted: vec![BulkAccepted {
                line: 1,
                action: "allow".into(),
                protocol: "tcp".into(),
                port: "80".into(),
                source: "0.0.0.0/0".into(),
                comment: "web".into(),
            }],
            rejected: if clean {
                vec![]
            } else {
                vec![BulkRejected {
                    line: 2,
                    raw: "bad line".into(),
                    reason: "invalid_line: bad".into(),
                }]
            },
            skipped_duplicates: 1,
            applied: 0,
            failed: vec![],
        })));
        state.dialog.set(Some(Dialog::Bulk(ed)));
        state
    }

    #[component]
    fn BulkDirtySurface() -> impl IntoElement {
        page_view(bulk_test_state(false))
    }

    #[component]
    fn BulkReadySurface() -> impl IntoElement {
        page_view(bulk_test_state(true))
    }

    #[test]
    fn bulk_modal_previews_rejects_and_requires_confirmation() {
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<BulkDirtySurface>(|| ()));
            let mounted = core.commit().unwrap().items;
            let has = |items: &[MountItem], key: &str| {
                items.iter().any(
                    |item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)),
                )
            };
            for text in [
                "firewall.bulk_title",
                "firewall.bulk_hint",
                "firewall.bulk_lines_label",
                "firewall.bulk_preview",
                "firewall.bulk_apply",
                "firewall.bulk_accepted",
                "firewall.bulk_rejected",
                "firewall.bulk_duplicates",
                "firewall.bulk_preview_warn",
                "invalid_line: bad",
                "bad line",
            ] {
                assert!(has(&mounted, text), "missing {text} at width={width}");
            }
            assert!(!has(&mounted, "firewall.bulk_confirm_warning"));

            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<BulkReadySurface>(|| ()));
            let mut mounted = core.commit().unwrap().items;
            assert!(has(&mounted, "firewall.bulk_preview_ok"));
            let mut node = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Text { id, text, .. }
                        if text.text.ends_with("firewall.bulk_apply") =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
                .unwrap();
            while !core.listens(node, EventKind::Press) {
                node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })
                    .unwrap();
            }
            core.component_event(node, EventKind::Press, &EventPayload::None);
            let changes = core.commit().unwrap().items;
            mounted.extend(changes);
            for text in [
                "firewall.bulk_confirm_title",
                "firewall.bulk_confirm_warning",
                "firewall.bulk_confirm_count",
                "firewall.bulk_confirm_apply",
            ] {
                assert!(has(&mounted, text), "missing {text} at width={width}");
            }
        }
    }
}
