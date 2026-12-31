//! 网络与防火墙页面：网卡、路由、连接与 UFW / firewalld 规则管理。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ops::Deref;
use std::rc::Rc;
use std::time::Duration;

use nsh_base::{button, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state, card,
    filter_chip, inline_alert, modal_frame, status_badge, text_field, tone_fg,
};
use crate::ui_layout::{
    table_head, table_panel, table_row, td, td_mono, td_muted, text_tooltip, th,
};

const POLL_INTERVAL: Duration = Duration::from_secs(10);
const NOTICE_TTL: Duration = Duration::from_secs(4);
const TRAFFIC_POINTS: usize = 30;

// ---------------------------------------------------------------------------
// 数据结构（对齐后端 /api/v1/network/*）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct FirewallRule {
    #[serde(default)]
    id: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    port: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    chain: Option<String>,
    #[serde(default)]
    raw: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct FirewallStatus {
    #[serde(default)]
    backend: String,
    #[serde(default)]
    available: bool,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    can_manage: bool,
    #[serde(default)]
    zone: Option<String>,
    #[serde(default)]
    zones: Vec<String>,
    #[serde(default)]
    message: String,
    #[serde(default)]
    raw: Option<String>,
    #[serde(default)]
    rules: Vec<FirewallRule>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct NetSummary {
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    kernel: Option<String>,
    #[serde(default)]
    default_gateway: Option<String>,
    #[serde(default)]
    default_interface: Option<String>,
    #[serde(default)]
    interface_count: u32,
    #[serde(default)]
    address_count: u32,
    #[serde(default)]
    listen_count: u32,
    #[serde(default)]
    established_count: u32,
    #[serde(default)]
    firewall: FirewallStatus,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct NetAddress {
    #[serde(default)]
    family: String,
    #[serde(default)]
    address: String,
    #[serde(default)]
    prefix_len: u8,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct InterfaceView {
    #[serde(default)]
    name: String,
    #[serde(default)]
    mac: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    mtu: u32,
    #[serde(default)]
    is_loopback: bool,
    #[serde(default)]
    addresses: Vec<NetAddress>,
    #[serde(default)]
    rx_bytes: u64,
    #[serde(default)]
    tx_bytes: u64,
    #[serde(default)]
    rx_packets: u64,
    #[serde(default)]
    tx_packets: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct RouteView {
    #[serde(default)]
    destination: String,
    #[serde(default)]
    gateway: String,
    #[serde(default)]
    netmask: String,
    #[serde(default)]
    flags: String,
    #[serde(default)]
    metric: u32,
    #[serde(default)]
    refcnt: u32,
    #[serde(default)]
    use_count: u32,
    #[serde(default)]
    interface: String,
    #[serde(default)]
    is_default: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct ConnectionView {
    #[serde(default)]
    protocol: String,
    #[serde(default)]
    local_address: String,
    #[serde(default)]
    local_port: u16,
    #[serde(default)]
    remote_address: String,
    #[serde(default)]
    remote_port: u16,
    #[serde(default)]
    state: String,
    #[serde(default)]
    inode: u64,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    process: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct ConnCounts {
    #[serde(default)]
    listen: u32,
    #[serde(default)]
    established: u32,
    #[serde(default)]
    other: u32,
    #[serde(default)]
    total: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ItemsData<T> {
    #[serde(default)]
    items: Vec<T>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct RoutesData {
    #[serde(default)]
    items: Vec<RouteView>,
    #[serde(default)]
    default_gateway: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ConnectionsData {
    #[serde(default)]
    items: Vec<ConnectionView>,
    #[serde(default)]
    summary: ConnCounts,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ChangeData {
    #[serde(default)]
    message: String,
    #[serde(default)]
    firewall: FirewallStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetTab {
    Overview,
    Interfaces,
    Routes,
    Connections,
    Firewall,
}

impl NetTab {
    fn key(self) -> &'static str {
        match self {
            Self::Overview => "network_ui.tab_overview",
            Self::Interfaces => "network_ui.tab_interfaces",
            Self::Routes => "network_ui.tab_routes",
            Self::Connections => "network_ui.tab_connections",
            Self::Firewall => "network_ui.tab_firewall",
        }
    }
}

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

pub(crate) struct NetInner {
    owner: Owner,
    alive: Rc<Cell<bool>>,
    paused: Rc<Cell<bool>>,
    started: Rc<Cell<bool>>,
    poll_gen: Cell<u64>,
    notice_gen: Cell<u64>,
    tab: Signal<NetTab>,
    summary: Signal<Option<NetSummary>>,
    summary_loading: Signal<bool>,
    tab_loading: Signal<bool>,
    busy: Signal<bool>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
    interfaces: Signal<Vec<InterfaceView>>,
    routes: Signal<Vec<RouteView>>,
    default_gateway: Signal<Option<String>>,
    connections: Signal<Vec<ConnectionView>>,
    conn_counts: Signal<ConnCounts>,
    conn_state: Signal<SharedString>,
    conn_protocol: Signal<SharedString>,
    conn_query: Signal<String>,
    firewall: Signal<Option<FirewallStatus>>,
    firewall_gen: Cell<u64>,
    rule_zone: Signal<String>,
    rule_query: Signal<String>,
    rule_chain: Signal<String>,
    traffic: Signal<BTreeMap<String, Vec<(f64, f64)>>>,
    prev_counters: RefCell<std::collections::HashMap<String, (u64, u64, f64)>>,
    // 模态："" 关闭；"form" 新建规则；"service" 添加服务；"enable"/"disable" 启停；"delete:<id>" 删除
    modal_kind: Signal<SharedString>,
    modal_error: Signal<Option<SharedString>>,
    rule_action: Signal<SharedString>,
    rule_port: Signal<String>,
    rule_protocol: Signal<SharedString>,
    rule_source: Signal<String>,
    service_name: Signal<String>,
}

#[derive(Clone)]
pub(crate) struct NetState {
    inner: Rc<NetInner>,
}

impl Deref for NetState {
    type Target = NetInner;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl NetState {
    pub(crate) fn new() -> Self {
        let owner = Owner::current();
        Self {
            inner: Rc::new(NetInner {
                owner,
                alive: Rc::new(Cell::new(false)),
                paused: Rc::new(Cell::new(false)),
                started: Rc::new(Cell::new(false)),
                poll_gen: Cell::new(0),
                notice_gen: Cell::new(0),
                tab: signal(NetTab::Overview),
                summary: signal(None),
                summary_loading: signal(false),
                tab_loading: signal(false),
                busy: signal(false),
                error: signal(None),
                notice: signal(None),
                interfaces: signal(Vec::new()),
                routes: signal(Vec::new()),
                default_gateway: signal(None),
                connections: signal(Vec::new()),
                conn_counts: signal(ConnCounts::default()),
                conn_state: signal(SharedString::from("all")),
                conn_protocol: signal(SharedString::from("all")),
                conn_query: signal(String::new()),
                firewall: signal(None),
                firewall_gen: Cell::new(0),
                rule_zone: signal(String::new()),
                rule_query: signal(String::new()),
                rule_chain: signal(String::new()),
                traffic: signal(BTreeMap::new()),
                prev_counters: RefCell::new(std::collections::HashMap::new()),
                modal_kind: signal(SharedString::from("")),
                modal_error: signal(None),
                rule_action: signal(SharedString::from("allow")),
                rule_port: signal(String::new()),
                rule_protocol: signal(SharedString::from("tcp")),
                rule_source: signal(String::new()),
                service_name: signal(String::new()),
            }),
        }
    }

    pub(crate) fn ensure_started(&self) {
        if !self.started.replace(true) {
            self.alive.set(true);
            self.load_summary(false);
        }
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        let was_paused = self.paused.replace(paused);
        if was_paused
            && !paused
            && self.started.get()
            && !self.summary_loading.get_untracked()
            && self.summary.with_untracked(Option::is_none)
        {
            self.load_summary(false);
        }
    }

    // 与 Docker 共用登录期 Owner，由 App 在退出时统一释放信号与在途任务。
    pub(crate) fn reset(&self) {
        self.alive.set(false);
        self.started.set(false);
        self.paused.set(false);
        self.poll_gen.set(self.poll_gen.get().wrapping_add(1));
        self.firewall_gen
            .set(self.firewall_gen.get().wrapping_add(1));
        self.prev_counters.borrow_mut().clear();
    }

    fn record_traffic(&self, items: &[InterfaceView]) {
        let now = now_ms();
        let mut prev = self.prev_counters.borrow_mut();
        let mut map = self.traffic.get_untracked();
        for iface in items {
            let key = iface.name.clone();
            if let Some((prev_rx, prev_tx, prev_at)) = prev.get(&key).copied() {
                let dt = ((now - prev_at) / 1000.0).max(0.001);
                let rx_rate = iface.rx_bytes.saturating_sub(prev_rx) as f64 / dt;
                let tx_rate = iface.tx_bytes.saturating_sub(prev_tx) as f64 / dt;
                let entry = map.entry(key.clone()).or_default();
                entry.push((rx_rate, tx_rate));
                if entry.len() > TRAFFIC_POINTS {
                    entry.remove(0);
                }
            }
            prev.insert(key, (iface.rx_bytes, iface.tx_bytes, now));
        }
        drop(prev);
        self.traffic.set(map);
    }

    fn set_error(&self, msg: String) {
        self.error.set(Some(SharedString::from(msg)));
    }

    fn set_notice(&self, msg: String) {
        self.notice.set(Some(SharedString::from(msg)));
        let token = self.notice_gen.get().wrapping_add(1);
        self.notice_gen.set(token);
        let st = self.clone();
        self.owner.run(move || {
            set_timeout(NOTICE_TTL, move || {
                if st.alive.get() && st.notice_gen.get() == token {
                    st.notice.set(None);
                }
            });
        });
    }

    fn load_summary(&self, silent: bool) {
        if !silent {
            self.summary_loading.set(true);
            self.error.set(None);
        }
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let res = call_api::<NetSummary>("GET", "summary", None).await;
            if !st.alive.get() {
                return;
            }
            if !silent {
                st.summary_loading.set(false);
            }
            match res {
                Ok(data) => {
                    if st.firewall.with(Option::is_none) {
                        st.set_firewall(data.firewall.clone());
                    }
                    st.summary.set(Some(data));
                    if !silent {
                        st.load_tab(st.tab.get_untracked(), false);
                        st.schedule_poll();
                    }
                }
                Err(msg) => {
                    if !silent {
                        st.set_error(msg);
                    }
                }
            }
        });
    }

    fn is_firewalld(&self) -> bool {
        self.firewall
            .with(|fw| fw.as_ref().is_some_and(|fw| fw.backend == "firewalld"))
    }

    fn set_firewall(&self, fw: FirewallStatus) {
        let selected = self.rule_zone.get_untracked();
        if fw.backend != "firewalld" {
            if !selected.is_empty() {
                self.rule_zone.set(String::new());
            }
        } else if selected.is_empty() || !fw.zones.contains(&selected) {
            let zone = fw.zone.as_deref().unwrap_or_default();
            if zone != selected {
                self.rule_zone.set(zone.to_owned());
            }
        }
        self.firewall.set(Some(fw));
    }

    async fn load_firewall(&self, silent: bool) {
        // 快速切换或提交变更后，旧请求不得覆盖新区域的规则。
        let generation = self.firewall_gen.get().wrapping_add(1);
        self.firewall_gen.set(generation);
        let zone = self.rule_zone.get_untracked();
        let endpoint = if zone.is_empty() {
            "firewall".to_owned()
        } else {
            format!("firewall?zone={zone}")
        };
        let result = call_api::<FirewallStatus>("GET", &endpoint, None).await;
        if !self.alive.get()
            || self.firewall_gen.get() != generation
            || self.tab.get_untracked() != NetTab::Firewall
        {
            return;
        }
        if !silent {
            self.tab_loading.set(false);
        }
        if self.modal_kind.with(|k| !k.is_empty()) {
            return;
        }
        match result {
            Ok(fw) => self.set_firewall(fw),
            Err(msg) if !silent => {
                // 保留旧列表时也恢复对应的区域，避免下一次写入错区。
                let previous = self
                    .firewall
                    .with(|fw| fw.as_ref().and_then(|fw| fw.zone.clone()));
                self.rule_zone.set(previous.unwrap_or_default());
                self.set_error(msg);
            }
            Err(_) => {}
        }
    }

    fn load_tab(&self, tab: NetTab, silent: bool) {
        if !silent {
            self.tab_loading.set(true);
            if self.error.with(Option::is_some) {
                self.error.set(None);
            }
        }
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let err = match tab {
                NetTab::Overview => None,
                NetTab::Interfaces => {
                    match call_api::<ItemsData<InterfaceView>>("GET", "interfaces", None).await {
                        Ok(d) => {
                            if st.alive.get() {
                                st.record_traffic(&d.items);
                                st.interfaces.set(d.items);
                            }
                            None
                        }
                        Err(e) => Some(e),
                    }
                }
                NetTab::Routes => match call_api::<RoutesData>("GET", "routes", None).await {
                    Ok(d) => {
                        if st.alive.get() {
                            st.default_gateway
                                .set(d.default_gateway.filter(|g| !g.is_empty()));
                            st.routes.set(d.items);
                        }
                        None
                    }
                    Err(e) => Some(e),
                },
                NetTab::Connections => {
                    let state = st.conn_state.get_untracked();
                    let proto = st.conn_protocol.get_untracked();
                    let endpoint = format!("connections?state={state}&protocol={proto}");
                    match call_api::<ConnectionsData>("GET", &endpoint, None).await {
                        Ok(d) => {
                            if st.alive.get() {
                                st.connections.set(d.items);
                                st.conn_counts.set(d.summary);
                            }
                            None
                        }
                        Err(e) => Some(e),
                    }
                }
                NetTab::Firewall => return st.load_firewall(silent).await,
            };
            if !st.alive.get() || st.tab.get_untracked() != tab {
                return;
            }
            if !silent {
                st.tab_loading.set(false);
                if let Some(msg) = err {
                    st.set_error(msg);
                }
            }
        });
    }

    fn select_tab(&self, tab: NetTab) {
        if self.tab.get_untracked() == tab {
            return;
        }
        self.tab.set(tab);
        self.load_tab(tab, false);
    }

    fn reload_connections(&self) {
        self.load_tab(NetTab::Connections, false);
    }

    fn schedule_poll(&self) {
        let token = self.poll_gen.get().wrapping_add(1);
        self.poll_gen.set(token);
        let st = self.clone();
        self.owner.run(move || {
            set_timeout(POLL_INTERVAL, move || {
                if !st.alive.get() || st.poll_gen.get() != token {
                    return;
                }
                if st.paused.get()
                    || st.modal_kind.with(|k| !k.is_empty())
                    || st.busy.get_untracked()
                {
                    st.schedule_poll();
                    return;
                }
                st.poll_refresh(token);
            });
        });
    }

    fn poll_refresh(&self, token: u64) {
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            if let Ok(data) = call_api::<NetSummary>("GET", "summary", None).await
                && st.alive.get()
            {
                // 概览始终是默认区域，不能用它覆盖用户选中的区域。
                st.summary.set(Some(data));
            }
            let tab = st.tab.get_untracked();
            if st.alive.get() && !st.paused.get() && !st.tab_loading.get_untracked() {
                match tab {
                    NetTab::Interfaces => {
                        if let Ok(d) =
                            call_api::<ItemsData<InterfaceView>>("GET", "interfaces", None).await
                            && st.alive.get()
                            && st.tab.get_untracked() == NetTab::Interfaces
                        {
                            st.record_traffic(&d.items);
                            st.interfaces.set(d.items);
                        }
                    }
                    NetTab::Routes => {
                        if let Ok(d) = call_api::<RoutesData>("GET", "routes", None).await
                            && st.alive.get()
                            && st.tab.get_untracked() == NetTab::Routes
                        {
                            st.default_gateway
                                .set(d.default_gateway.filter(|g| !g.is_empty()));
                            st.routes.set(d.items);
                        }
                    }
                    NetTab::Connections => {
                        let state = st.conn_state.get_untracked();
                        let proto = st.conn_protocol.get_untracked();
                        let endpoint = format!("connections?state={state}&protocol={proto}");
                        if let Ok(d) = call_api::<ConnectionsData>("GET", &endpoint, None).await
                            && st.alive.get()
                            && st.tab.get_untracked() == NetTab::Connections
                        {
                            st.connections.set(d.items);
                            st.conn_counts.set(d.summary);
                        }
                    }
                    NetTab::Firewall => {
                        if st.modal_kind.with(|k| k.is_empty()) {
                            st.load_firewall(true).await;
                        }
                    }
                    NetTab::Overview => {}
                }
            }
            if st.alive.get() && st.poll_gen.get() == token {
                st.schedule_poll();
            }
        });
    }

    fn open_rule_form(&self) {
        self.modal_error.set(None);
        self.rule_action.set(SharedString::from("allow"));
        self.rule_port.set(String::new());
        self.rule_protocol.set(SharedString::from("tcp"));
        self.rule_source.set(String::new());
        self.modal_kind.set(SharedString::from("form"));
    }

    fn open_service_form(&self) {
        self.service_name.set(String::new());
        self.modal_error.set(None);
        self.modal_kind.set(SharedString::from("service"));
    }

    fn close_modal(&self) {
        if self.busy.get_untracked() {
            return;
        }
        self.modal_kind.set(SharedString::from(""));
        self.modal_error.set(None);
    }

    fn submit_change(&self, body: Value) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.firewall_gen
            .set(self.firewall_gen.get().wrapping_add(1));
        self.modal_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let res = call_api::<ChangeData>("POST", "firewall/rules", Some(&body)).await;
            if !st.alive.get() {
                return;
            }
            st.busy.set(false);
            match res {
                Ok(data) => {
                    st.modal_kind.set(SharedString::from(""));
                    st.modal_error.set(None);
                    let selected = st.rule_zone.get_untracked();
                    if data.firewall.backend == "firewalld"
                        && !selected.is_empty()
                        && data.firewall.zone.as_deref() != Some(&selected)
                        && data.firewall.zones.contains(&selected)
                    {
                        // 启停操作不带 zone，返回的可能是默认区域。
                        st.load_tab(NetTab::Firewall, false);
                    } else {
                        st.set_firewall(data.firewall);
                    }
                    if !data.message.is_empty() {
                        st.set_notice(data.message);
                    }
                }
                Err(msg) => {
                    if st.modal_kind.with(|k| !k.is_empty()) {
                        st.modal_error.set(Some(SharedString::from(msg)));
                    } else {
                        st.set_error(msg);
                    }
                }
            }
        });
    }

    fn rule_body(&self, action: &str) -> Value {
        let mut body = json!({ "action": action, "confirm": true });
        if !matches!(action, "enable" | "disable") && self.is_firewalld() {
            let zone = self.rule_zone.get_untracked();
            if !zone.is_empty() {
                body["zone"] = Value::String(zone);
            }
        }
        body
    }

    fn submit_service(&self) {
        let name = self.service_name.get_untracked();
        let service = name.trim();
        if !self.is_firewalld() || !valid_service_name(service) {
            return;
        }
        let mut body = self.rule_body("add-service");
        body["service"] = json!(service);
        self.submit_change(body);
    }

    fn submit_rule_form(&self) {
        let mut body = self.rule_body(&self.rule_action.get_untracked());
        body["port"] = json!(self.rule_port.get_untracked().trim());
        body["protocol"] = json!(self.rule_protocol.get_untracked().as_ref());
        let source = self.rule_source.get_untracked();
        if !source.trim().is_empty() {
            body["source"] = json!(source.trim());
        }
        self.submit_change(body);
    }

    fn submit_simple(&self, action: &'static str, id: Option<String>) {
        let mut body = self.rule_body(action);
        if let Some(id) = id {
            body["id"] = Value::String(id);
        }
        self.submit_change(body);
    }
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

async fn call_api<T: DeserializeOwned>(
    method: &str,
    endpoint: &str,
    body: Option<&Value>,
) -> Result<T, String> {
    let path = format!("/api/v1/network/{}", endpoint.trim_start_matches('/'));
    let (status, raw) = crate::api_send(
        method,
        &path,
        body,
        crate::session_token().as_deref(),
        crate::session_csrf().as_deref(),
    )
    .await?;
    if (200..300).contains(&status) {
        crate::decode_api::<T>(status, &raw)
    } else {
        Err(crate::decode_api_error(status, &raw))
    }
}

// ---------------------------------------------------------------------------
// 展示辅助
// ---------------------------------------------------------------------------

fn danger_state_button(
    label: impl IntoReactive<SharedString> + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || theme().destructive)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.8))
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.5))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    theme()
                        .color("destructive-foreground")
                        .unwrap_or_else(|| theme().background)
                }),
        )
}

fn mono_font() -> SharedString {
    theme()
        .font_mono
        .clone()
        .unwrap_or_else(|| SharedString::from("Consolas, Cascadia Mono, monospace"))
}

fn now_ms() -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as f64)
            .unwrap_or(0.0)
    }
}

fn traffic_bars(
    traffic: Signal<BTreeMap<String, Vec<(f64, f64)>>>,
    name: String,
    rx: bool,
) -> View {
    let mut bars: Vec<View> = Vec::with_capacity(TRAFFIC_POINTS);
    for index in 0..TRAFFIC_POINTS {
        let label = name.clone();
        bars.push(
            view()
                .flex_1()
                .min_w(px(2.0))
                .rounded(px(1.5))
                .bg(move || {
                    if rx {
                        theme().primary
                    } else {
                        tone_fg(Tone::Success)
                    }
                })
                .h(move || {
                    let map = traffic.get();
                    let Some(samples) = map.get(&label) else {
                        return px(1.0);
                    };
                    let start = TRAFFIC_POINTS.saturating_sub(samples.len());
                    if index < start {
                        return px(1.0);
                    }
                    let value_at = |s: &(f64, f64)| if rx { s.0 } else { s.1 };
                    let val = samples.get(index - start).map(value_at).unwrap_or(0.0);
                    let max = samples.iter().map(value_at).fold(1.0_f64, f64::max);
                    px(((val / max) as f32 * 32.0).max(1.0))
                }),
        );
    }
    view()
        .w(px(280.0))
        .h(px(36.0))
        .flex_row()
        .items_end()
        .gap(px(2.0))
        .overflow_hidden()
        .children(bars)
}

fn rate_text(
    traffic: Signal<BTreeMap<String, Vec<(f64, f64)>>>,
    name: String,
    rx: bool,
    prefix: String,
) -> impl IntoElement {
    text(move || {
        let label = if rx {
            t!("network_ui.rx").to_string()
        } else {
            t!("network_ui.tx").to_string()
        };
        let map = traffic.get();
        let latest = map.get(&name).and_then(|samples| samples.last()).copied();
        match latest {
            Some(sample) => {
                let rate = if rx { sample.0 } else { sample.1 };
                format!(
                    "{label} {prefix} {}",
                    crate::monitor::fmt_bytes(rate.max(0.0) as u64)
                )
            }
            None => format!("{label} —"),
        }
    })
    .text_size(px(11.0))
    .text_color(move || theme().muted_foreground)
}

fn human_bytes(n: u64) -> String {
    crate::monitor::fmt_bytes(n)
}

fn tab_chip(state: NetState, tab: NetTab) -> impl IntoElement {
    let st = state.clone();
    let sig = state.tab;
    filter_chip(
        t!(tab.key()).to_string(),
        move || sig.get() == tab,
        move || st.select_tab(tab),
    )
}

fn stat_card(label: String, value: String, sub: Option<String>) -> View {
    let has_sub = sub.is_some();
    let sub_text = sub.unwrap_or_default();
    card()
        .min_w(px(150.0))
        .flex_1()
        .gap(px(4.0))
        .px(px(14.0))
        .py(px(12.0))
        .child(
            text(label)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .text_size(px(20.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(when(
            move || has_sub,
            move || {
                let t = sub_text.clone();
                text(t)
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground)
            },
        ))
}

// ---------------------------------------------------------------------------
// 概览
// ---------------------------------------------------------------------------

fn overview_view(state: NetState) -> View {
    let summary = state.summary;
    let fw = state.firewall;
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(stat_card(
                    t!("network_ui.card_interfaces").to_string(),
                    summary
                        .with(|s| s.as_ref().map_or(0, |v| v.interface_count))
                        .to_string(),
                    None,
                ))
                .child(stat_card(
                    t!("network_ui.card_addresses").to_string(),
                    summary
                        .with(|s| s.as_ref().map_or(0, |v| v.address_count))
                        .to_string(),
                    None,
                ))
                .child(stat_card(
                    t!("network_ui.card_listen").to_string(),
                    summary
                        .with(|s| s.as_ref().map_or(0, |v| v.listen_count))
                        .to_string(),
                    None,
                ))
                .child(stat_card(
                    t!("network_ui.card_established").to_string(),
                    summary
                        .with(|s| s.as_ref().map_or(0, |v| v.established_count))
                        .to_string(),
                    None,
                )),
        )
        .child(
            card()
                .w_full()
                .gap(px(8.0))
                .child(
                    text(t!("network_ui.card_system"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(kv_row(
                    t!("network_ui.hostname"),
                    summary.with(|s| s.as_ref().map_or(String::new(), |v| v.hostname.clone())),
                ))
                .child(kv_row(
                    t!("network_ui.kernel"),
                    summary.with(|s| {
                        s.as_ref()
                            .and_then(|v| v.kernel.clone())
                            .unwrap_or_else(|| "—".to_string())
                    }),
                ))
                .child(kv_row(
                    t!("network_ui.default_gateway"),
                    summary.with(|s| {
                        s.as_ref()
                            .and_then(|v| v.default_gateway.clone())
                            .unwrap_or_else(|| "—".to_string())
                    }),
                ))
                .child(kv_row(
                    t!("network_ui.default_interface"),
                    summary.with(|s| {
                        s.as_ref()
                            .and_then(|v| v.default_interface.clone())
                            .unwrap_or_else(|| "—".to_string())
                    }),
                ))
                .child(overview_firewall(fw)),
        )
}

fn overview_firewall(fw: Signal<Option<FirewallStatus>>) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .py(px(4.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(t!("network_ui.firewall"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(dynamic(move || {
                    let Some(firewall) = fw.get() else {
                        return status_badge(t!("common.unknown"), || Tone::Muted);
                    };
                    let backend = firewall.backend.clone();
                    let backend_tone = if firewall.backend == "none" {
                        Tone::Muted
                    } else {
                        Tone::Info
                    };
                    let active_label = if firewall.active {
                        t!("network_ui.fw_active")
                    } else if firewall.backend == "none" {
                        t!("network_ui.fw_none")
                    } else {
                        t!("network_ui.fw_inactive")
                    };
                    let active_tone = if firewall.active {
                        Tone::Success
                    } else if firewall.backend == "none" {
                        Tone::Muted
                    } else {
                        Tone::Warning
                    };
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(status_badge(backend_label(&backend), move || backend_tone))
                        .child(status_badge(active_label, move || active_tone))
                })),
        )
        .child(when(
            move || fw.with(|f| f.as_ref().is_some_and(|f| !f.message.trim().is_empty())),
            move || {
                let message =
                    fw.with(|f| f.as_ref().map(|f| f.message.clone()).unwrap_or_default());
                view().w_full().min_w(px(0.0)).overflow_hidden().child(
                    text(message.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(move || theme().muted_foreground)
                        .tooltip(text_tooltip(message)),
                )
            },
        ))
}

fn kv_row(label: String, value: String) -> View {
    view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .py(px(4.0))
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .text_size(px(12.5))
                .text_color(move || theme().foreground),
        )
}

// ---------------------------------------------------------------------------
// 网卡
// ---------------------------------------------------------------------------

fn interfaces_view(state: NetState) -> View {
    let interfaces = state.interfaces;
    let traffic = state.traffic;
    let loading = state.tab_loading;
    let st_empty = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(when(
            move || interfaces.with(Vec::is_empty) && !loading.get(),
            move || {
                let st = st_empty.clone();
                crate::ui_layout::empty_state(
                    t!("network_ui.empty_interfaces"),
                    Some(t!("system3_net_ifaces_empty").to_string()),
                    Some(
                        button_secondary_state(
                            t!("network_ui.refresh"),
                            || false,
                            move || st.load_tab(NetTab::Interfaces, false),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(each(
                    interfaces,
                    |i: &InterfaceView| i.name.clone(),
                    move |item, _| {
                        let iface = item.get();
                        let name = iface.name.clone();
                        let iface_name = iface.name.clone();
                        let state_text = iface.state.clone();
                        let state_tone = match state_text.trim().to_ascii_lowercase().as_str() {
                            "up" => Tone::Success,
                            "down" => Tone::Warning,
                            "unknown" | "" => Tone::Muted,
                            _ => Tone::Info,
                        };
                        let mac = iface.mac.clone();
                        let mtu = iface.mtu;
                        let loopback = iface.is_loopback;
                        let addrs: Vec<String> = iface
                            .addresses
                            .iter()
                            .map(|a| format!("{}/{}", a.address, a.prefix_len))
                            .collect();
                        let rx =
                            format!("{} · {} pkt", human_bytes(iface.rx_bytes), iface.rx_packets);
                        let tx =
                            format!("{} · {} pkt", human_bytes(iface.tx_bytes), iface.tx_packets);
                        card()
                            .w_full()
                            .gap(px(6.0))
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        text(name)
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(move || theme().card_foreground),
                                    )
                                    .child(status_badge(state_text, move || state_tone))
                                    .child(when(
                                        move || loopback,
                                        || status_badge(t!("system4_net_loopback"), || Tone::Info),
                                    ))
                                    .child(
                                        text(format!("MTU {mtu}"))
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                    )
                                    .child(
                                        text(mac)
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                    ),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(addrs.into_iter().map(|addr| {
                                        text(addr)
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(move || theme().muted)
                                            .text_size(px(12.0))
                                            .text_color(move || theme().foreground)
                                    })),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(12.0))
                                    .child(
                                        text(format!("{} {rx}", t!("network_ui.rx")))
                                            .text_size(px(11.5))
                                            .text_color(move || theme().muted_foreground),
                                    )
                                    .child(
                                        text(format!("{} {tx}", t!("network_ui.tx")))
                                            .text_size(px(11.5))
                                            .text_color(move || theme().muted_foreground),
                                    ),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(rate_text(
                                        traffic,
                                        iface_name.clone(),
                                        true,
                                        t!("network_ui.rate_suffix").to_string(),
                                    ))
                                    .child(traffic_bars(traffic, iface_name.clone(), true))
                                    .child(rate_text(
                                        traffic,
                                        iface_name.clone(),
                                        false,
                                        t!("network_ui.rate_suffix").to_string(),
                                    ))
                                    .child(traffic_bars(traffic, iface_name.clone(), false)),
                            )
                            .into_element()
                    },
                )),
        )
}

// ---------------------------------------------------------------------------
// 路由
// ---------------------------------------------------------------------------

fn routes_view(state: NetState) -> View {
    let routes = state.routes;
    let loading = state.tab_loading;
    let st_empty = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            table_panel().w_full().overflow_hidden().child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    view()
                        .w_full()
                        .min_w(px(860.0))
                        .flex_col()
                        .child(
                            table_head()
                                .child(
                                    view()
                                        .w(px(190.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_destination"))),
                                )
                                .child(
                                    view()
                                        .w(px(160.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_gateway"))),
                                )
                                .child(
                                    view()
                                        .w(px(150.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_netmask"))),
                                )
                                .child(
                                    view()
                                        .w(px(100.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_interface"))),
                                )
                                .child(
                                    view()
                                        .w(px(80.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_flags"))),
                                )
                                .child(
                                    view()
                                        .w(px(90.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_metric"))),
                                ),
                        )
                        .child(each(
                            routes,
                            |r: &RouteView| {
                                format!(
                                    "{}|{}|{}|{}",
                                    r.destination, r.gateway, r.interface, r.metric
                                )
                            },
                            |item, _| {
                                let r = item.get();
                                let def = r.is_default;
                                let destination = r.destination.clone();
                                let gateway = r.gateway.clone();
                                let netmask = r.netmask.clone();
                                let interface = r.interface.clone();
                                let flags = r.flags.clone();
                                let metric = r.metric;
                                table_row()
                                    .bg(move || {
                                        if def {
                                            theme().primary.opacity(0.08)
                                        } else {
                                            theme().card
                                        }
                                    })
                                    .child(
                                        view()
                                            .w(px(190.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                view()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .tooltip(text_tooltip(destination.clone()))
                                                    .child(td(destination)),
                                            )
                                            .child(when(
                                                move || def,
                                                || {
                                                    status_badge(
                                                        t!("network_ui.default_badge"),
                                                        || Tone::Info,
                                                    )
                                                },
                                            )),
                                    )
                                    .child(
                                        view()
                                            .w(px(160.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .tooltip(text_tooltip(gateway.clone()))
                                            .child(td_muted(gateway)),
                                    )
                                    .child(
                                        view()
                                            .w(px(150.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .tooltip(text_tooltip(netmask.clone()))
                                            .child(td_mono(netmask)),
                                    )
                                    .child(
                                        view()
                                            .w(px(100.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .tooltip(text_tooltip(interface.clone()))
                                            .child(td(interface)),
                                    )
                                    .child(
                                        view()
                                            .w(px(80.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .tooltip(text_tooltip(flags.clone()))
                                            .child(td_muted(flags)),
                                    )
                                    .child(
                                        view()
                                            .w(px(90.0))
                                            .flex_none()
                                            .flex_row()
                                            .items_center()
                                            .child(status_badge(metric.to_string(), move || {
                                                if metric == 0 { Tone::Info } else { Tone::Muted }
                                            })),
                                    )
                                    .into_element()
                            },
                        )),
                ),
            ),
        )
        .child(when(
            move || routes.with(Vec::is_empty) && !loading.get(),
            move || {
                let st = st_empty.clone();
                crate::ui_layout::empty_state(
                    t!("network_ui.empty_routes"),
                    Some(t!("system3_net_routes_empty").to_string()),
                    Some(
                        button_secondary_state(
                            t!("network_ui.refresh"),
                            || false,
                            move || st.load_tab(NetTab::Routes, false),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
}

// ---------------------------------------------------------------------------
// 连接
// ---------------------------------------------------------------------------

fn conn_state_tone(state: &str) -> Tone {
    match state.trim().to_ascii_uppercase().as_str() {
        "LISTEN" | "UNCONN" => Tone::Success,
        "ESTABLISHED" => Tone::Info,
        "TIME_WAIT" | "CLOSE_WAIT" | "SYN_SENT" | "FIN_WAIT_1" | "FIN_WAIT_2" | "LAST_ACK"
        | "CLOSING" => Tone::Warning,
        "CLOSED" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn connection_matches_query(c: &ConnectionView, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    if c.process
        .as_deref()
        .is_some_and(|p| p.to_lowercase().contains(query_lower))
    {
        return true;
    }
    if c.pid
        .is_some_and(|pid| pid.to_string().contains(query_lower))
    {
        return true;
    }
    if c.protocol.to_lowercase().contains(query_lower) {
        return true;
    }
    let local = format!("{}:{}", c.local_address, c.local_port).to_lowercase();
    if local.contains(query_lower) {
        return true;
    }
    let remote = format!("{}:{}", c.remote_address, c.remote_port).to_lowercase();
    remote.contains(query_lower)
}

fn connections_view(state: NetState) -> View {
    let counts = state.conn_counts;
    let conn_state = state.conn_state;
    let conn_proto = state.conn_protocol;
    let conn_query = state.conn_query;
    let connections = state.connections;
    let loading = state.tab_loading;
    let st_empty = state.clone();

    let filtered_connections = move || {
        let q = conn_query.get().trim().to_lowercase();
        if q.is_empty() {
            return connections.get();
        }
        connections
            .get()
            .into_iter()
            .filter(|c| connection_matches_query(c, &q))
            .collect::<Vec<_>>()
    };

    let st_filter = state.clone();
    let state_chip = move |value: &'static str, key: &'static str| {
        let st = st_filter.clone();
        let sig = conn_state;
        filter_chip(
            t!(key).to_string(),
            move || sig.get().as_ref() == value,
            move || {
                if st.conn_state.get_untracked().as_ref() != value {
                    st.conn_state.set(SharedString::from(value));
                    st.reload_connections();
                }
            },
        )
    };
    let st_proto = state.clone();
    let proto_chip = move |value: &'static str, key: &'static str| {
        let st = st_proto.clone();
        let sig = conn_proto;
        filter_chip(
            t!(key).to_string(),
            move || sig.get().as_ref() == value,
            move || {
                if st.conn_protocol.get_untracked().as_ref() != value {
                    st.conn_protocol.set(SharedString::from(value));
                    st.reload_connections();
                }
            },
        )
    };

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text(t!("network_ui.filter_state"))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(state_chip("all", "network_ui.state_all"))
                        .child(state_chip("listen", "network_ui.state_listen"))
                        .child(state_chip("established", "network_ui.state_established")),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text(t!("network_ui.filter_protocol"))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(proto_chip("all", "network_ui.proto_all"))
                        .child(proto_chip("tcp", "network_ui.proto_tcp"))
                        .child(proto_chip("udp", "network_ui.proto_udp")),
                ),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(220.0))
                        .max_w(px(360.0))
                        .child(text_field(
                            t!("network_ui.conn_filter_ph"),
                            conn_query,
                            move |v| conn_query.set(v),
                        )),
                )
                .child(button_secondary_state(
                    t!("network_ui.conn_filter_clear"),
                    move || conn_query.with(String::is_empty),
                    move || conn_query.set(String::new()),
                ))
                .child(
                    text(move || {
                        let total = connections.with(Vec::len);
                        let q = conn_query.get().trim().to_lowercase();
                        let shown = if q.is_empty() {
                            total
                        } else {
                            connections.with(|list| {
                                list.iter()
                                    .filter(|c| connection_matches_query(c, &q))
                                    .count()
                            })
                        };
                        t!("network_ui.conn_filter_count", shown = shown, total = total)
                    })
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            view().flex_row().flex_wrap().gap(px(8.0)).children(
                [
                    (
                        "network_ui.count_listen",
                        counts.with(|c| c.listen),
                        Tone::Success,
                    ),
                    (
                        "network_ui.count_established",
                        counts.with(|c| c.established),
                        Tone::Info,
                    ),
                    (
                        "network_ui.count_total",
                        counts.with(|c| c.total),
                        Tone::Info,
                    ),
                ]
                .into_iter()
                .map(|(key, value, tone)| {
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text(t!(key))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(status_badge(value.to_string(), move || tone))
                }),
            ),
        )
        .child(
            table_panel().w_full().overflow_hidden().child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    view()
                        .w_full()
                        .min_w(px(800.0))
                        .flex_col()
                        .child(
                            table_head()
                                .child(
                                    view()
                                        .w(px(70.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_proto"))),
                                )
                                .child(
                                    view()
                                        .w(px(210.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_local"))),
                                )
                                .child(
                                    view()
                                        .w(px(210.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_remote"))),
                                )
                                .child(
                                    view()
                                        .w(px(120.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_state"))),
                                )
                                .child(
                                    view()
                                        .w(px(190.0))
                                        .flex_none()
                                        .child(th(t!("network_ui.col_process"))),
                                ),
                        )
                        .child(each(
                            filtered_connections,
                            |c: &ConnectionView| {
                                format!(
                                    "{}|{}|{}|{}|{}",
                                    c.protocol,
                                    c.local_address,
                                    c.local_port,
                                    c.remote_port,
                                    c.inode
                                )
                            },
                            |item, _| {
                                let c = item.get();
                                let local = format!("{}:{}", c.local_address, c.local_port);
                                let remote = format!("{}:{}", c.remote_address, c.remote_port);
                                let state_label = c.state.clone();
                                let state_tone = conn_state_tone(&state_label);
                                let proc_label = match (c.process.clone(), c.pid) {
                                    (Some(name), Some(pid)) => format!("{name} ({pid})"),
                                    (Some(name), None) => name,
                                    _ => "—".to_string(),
                                };
                                table_row()
                                    .child(
                                        view()
                                            .w(px(70.0))
                                            .flex_none()
                                            .flex_row()
                                            .items_center()
                                            .child(status_badge(c.protocol.clone(), || Tone::Info)),
                                    )
                                    .child(
                                        view()
                                            .w(px(210.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .tooltip(text_tooltip(local.clone()))
                                            .child(td_mono(local)),
                                    )
                                    .child(
                                        view()
                                            .w(px(210.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .tooltip(text_tooltip(remote.clone()))
                                            .child(td_mono(remote)),
                                    )
                                    .child(
                                        view()
                                            .w(px(120.0))
                                            .flex_none()
                                            .child(status_badge(state_label, move || state_tone)),
                                    )
                                    .child(
                                        view()
                                            .w(px(190.0))
                                            .min_w(px(0.0))
                                            .flex_none()
                                            .overflow_hidden()
                                            .tooltip(text_tooltip(proc_label.clone()))
                                            .child(td_muted(proc_label)),
                                    )
                                    .into_element()
                            },
                        )),
                ),
            ),
        )
        .child(when(
            move || !loading.get() && filtered_connections().is_empty(),
            move || {
                let query_filtered = conn_query.with(|q| !q.trim().is_empty());
                let chip_filtered = conn_state.with(|s| s.as_ref() != "all")
                    || conn_proto.with(|s| s.as_ref() != "all");
                let filtered = query_filtered || chip_filtered;
                let st = st_empty.clone();
                let reset_label = if query_filtered && !chip_filtered {
                    t!("network_ui.conn_filter_clear")
                } else {
                    t!("system4_net_conn_reset_filters")
                };
                crate::ui_layout::empty_state(
                    if filtered {
                        t!("network_ui.conn_filter_empty")
                    } else {
                        t!("network_ui.empty_connections")
                    },
                    Some(if filtered {
                        t!("system3_net_conn_filter_empty").to_string()
                    } else {
                        t!("system3_net_conn_empty").to_string()
                    }),
                    Some(
                        button_secondary_state(
                            reset_label,
                            || false,
                            move || {
                                if filtered {
                                    let mut reload = false;
                                    st.conn_query.set(String::new());
                                    if !st.conn_state.with(|s| s.as_ref() == "all") {
                                        st.conn_state.set(SharedString::from("all"));
                                        reload = true;
                                    }
                                    if !st.conn_protocol.with(|s| s.as_ref() == "all") {
                                        st.conn_protocol.set(SharedString::from("all"));
                                        reload = true;
                                    }
                                    if reload {
                                        st.reload_connections();
                                    }
                                } else {
                                    st.load_tab(NetTab::Connections, false);
                                }
                            },
                        )
                        .into_element(),
                    ),
                )
            },
        ))
}

// ---------------------------------------------------------------------------
// 防火墙
// ---------------------------------------------------------------------------

fn valid_service_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn backend_label(backend: &str) -> String {
    match backend {
        "ufw" => t!("network_ui.backend_ufw").to_string(),
        "firewalld" => t!("network_ui.backend_firewalld").to_string(),
        "nftables" => t!("network_ui.backend_nftables").to_string(),
        "iptables" => t!("network_ui.backend_iptables").to_string(),
        _ => t!("network_ui.backend_none").to_string(),
    }
}

fn action_tone(action: &str) -> Tone {
    match action {
        "allow" | "ALLOW" | "ACCEPT" => Tone::Success,
        "deny" | "reject" | "DENY" | "REJECT" | "DROP" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn rule_chain_label(rule: &FirewallRule) -> Option<String> {
    let table = rule
        .table
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let chain = rule
        .chain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (table, chain) {
        (Some(t), Some(c)) => Some(format!("{t}/{c}")),
        (Some(t), None) => Some(t.to_string()),
        (None, Some(c)) => Some(c.to_string()),
        (None, None) => None,
    }
}

fn collect_chain_options(rules: &[FirewallRule]) -> Vec<String> {
    let mut out = Vec::new();
    for rule in rules {
        if let Some(label) = rule_chain_label(rule)
            && !out.contains(&label)
        {
            out.push(label);
        }
    }
    out
}

fn rule_matches(rule: &FirewallRule, query_lower: &str, selected_chain: &str) -> bool {
    if !selected_chain.is_empty() && rule_chain_label(rule).as_deref() != Some(selected_chain) {
        return false;
    }
    if query_lower.is_empty() {
        return true;
    }
    if rule.raw.to_lowercase().contains(query_lower) || rule.id.to_lowercase().contains(query_lower)
    {
        return true;
    }
    if rule
        .port
        .as_deref()
        .is_some_and(|v| v.to_lowercase().contains(query_lower))
    {
        return true;
    }
    if rule
        .source
        .as_deref()
        .is_some_and(|v| v.to_lowercase().contains(query_lower))
    {
        return true;
    }
    if rule
        .protocol
        .as_deref()
        .is_some_and(|v| v.to_lowercase().contains(query_lower))
    {
        return true;
    }
    if rule
        .table
        .as_deref()
        .is_some_and(|v| v.to_lowercase().contains(query_lower))
    {
        return true;
    }
    if rule
        .chain
        .as_deref()
        .is_some_and(|v| v.to_lowercase().contains(query_lower))
    {
        return true;
    }
    rule_chain_label(rule).is_some_and(|v| v.to_lowercase().contains(query_lower))
}

fn zone_picker(state: NetState, zones: Vec<String>) -> View {
    let loading = state.tab_loading;
    card()
        .w_full()
        .gap(px(6.0))
        .child(dynamic(move || {
            let selected = state.rule_zone.get();
            let mut row = view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(t!("network_ui.fw_zone"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                );
            for zone in &zones {
                let active = *zone == selected;
                let name = zone.clone();
                let st = state.clone();
                row = row.child(filter_chip(
                    zone.clone(),
                    move || active,
                    move || {
                        if !active {
                            st.rule_zone.set(name.clone());
                            st.load_tab(NetTab::Firewall, false);
                        }
                    },
                ));
            }
            row.into_element()
        }))
        .child(
            text(move || {
                if loading.get() {
                    t!("network_ui.loading")
                } else {
                    t!("network_ui.fw_zone_hint")
                }
            })
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        )
}

fn firewall_view(state: NetState) -> View {
    let firewall = state.firewall;
    let loading = state.tab_loading;
    let rule_query = state.rule_query;
    let rule_chain = state.rule_chain;
    let st_fw_empty = state.clone();
    let st_oc = state.clone();
    let st_del = state.clone();
    let st_disable = state.clone();
    let st_rule = state.clone();

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(dynamic(move || {
            let st_oc = st_oc.clone();
            let st_del = st_del.clone();
            let st_disable = st_disable.clone();
            let st_rule = st_rule.clone();
            let Some(fw) = firewall.get() else {
                return view().into_element();
            };
            let backend = fw.backend;
            let is_firewalld = backend == "firewalld";
            let switching = move || is_firewalld && loading.get();
            let active = fw.active;
            let fw_tone = if active {
                Tone::Success
            } else if backend == "none" {
                Tone::Muted
            } else {
                Tone::Warning
            };
            let can_manage = fw.can_manage;
            let message = fw.message;
            let rules = fw.rules;
            let raw = fw.raw;
            let mut col = view().w_full().min_w(px(0.0)).flex_col().gap(px(10.0));

            // 头部状态
            col = col.child(
                card()
                    .w_full()
                    .gap(px(8.0))
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                text(backend_label(&backend))
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().card_foreground),
                            )
                            .child(status_badge(
                                if active {
                                    t!("network_ui.fw_active").to_string()
                                } else if backend == "none" {
                                    t!("network_ui.fw_none").to_string()
                                } else {
                                    t!("network_ui.fw_inactive").to_string()
                                },
                                move || fw_tone,
                            ))
                            .child(when(
                                move || can_manage,
                                || status_badge(t!("network_ui.fw_manageable"), || Tone::Info),
                            )),
                    )
                    .child(
                        text(message)
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(when(
                        move || can_manage,
                        move || {
                            let st_en = st_oc.clone();
                            let st_dis = st_disable.clone();
                            let st_add = st_rule.clone();
                            let st_rf = st_oc.clone();
                            let toggle = if active {
                                let st = st_dis.clone();
                                button_danger_outline(
                                    t!("network_ui.fw_disable"),
                                    switching,
                                    move || {
                                        st.modal_error.set(None);
                                        st.modal_kind.set(SharedString::from("disable"));
                                    },
                                )
                                .into_element()
                            } else {
                                let st = st_en.clone();
                                button_primary_state(
                                    t!("network_ui.fw_enable"),
                                    switching,
                                    move || {
                                        st.modal_error.set(None);
                                        st.modal_kind.set(SharedString::from("enable"));
                                    },
                                )
                                .into_element()
                            };
                            let mut actions = view()
                                .w_full()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(toggle)
                                .child(button_secondary_state(
                                    t!("network_ui.fw_add_rule"),
                                    switching,
                                    move || st_add.open_rule_form(),
                                ));
                            if is_firewalld {
                                let st_service = st_rule.clone();
                                actions = actions.child(button_secondary_state(
                                    t!("network_ui.fw_add_service"),
                                    switching,
                                    move || st_service.open_service_form(),
                                ));
                            }
                            actions.child(button_secondary_state(
                                t!("network_ui.refresh"),
                                switching,
                                move || st_rf.load_tab(NetTab::Firewall, false),
                            ))
                        },
                    )),
            );

            if backend == "none" {
                col = col.child(
                    card().w_full().child(
                        text(t!("network_ui.fw_none_hint"))
                            .text_size(px(13.0))
                            .text_color(move || theme().muted_foreground),
                    ),
                );
                return col.into_element();
            }

            if !can_manage {
                col = col.child(
                    card().w_full().child(
                        text(t!("network_ui.fw_readonly_hint"))
                            .text_size(px(12.5))
                            .text_color(move || theme().muted_foreground),
                    ),
                );
            }

            if is_firewalld && !fw.zones.is_empty() {
                col = col.child(zone_picker(state.clone(), fw.zones));
            }

            // 规则列表
            if !rules.is_empty() {
                let chain_options = collect_chain_options(&rules);
                let rules_rc = Rc::new(rules);
                let allow_count = rules_rc
                    .iter()
                    .filter(|rule| action_tone(&rule.action) == Tone::Success)
                    .count();
                let deny_count = rules_rc
                    .iter()
                    .filter(|rule| action_tone(&rule.action) == Tone::Danger)
                    .count();
                let rules_for_count = rules_rc.clone();
                let rules_for_rows = rules_rc.clone();
                let st_rm = st_del.clone();

                let mut rules_card = card().w_full().gap(px(8.0)).py(px(12.0)).child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    text(t!("network_ui.fw_rules"))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(
                                    text(move || {
                                        let total = rules_for_count.len();
                                        let q = rule_query.get().trim().to_lowercase();
                                        let chain = rule_chain.get();
                                        let shown = rules_for_count
                                            .iter()
                                            .filter(|r| rule_matches(r, &q, &chain))
                                            .count();
                                        t!(
                                            "network_ui.fw_filter_count",
                                            shown = shown,
                                            total = total
                                        )
                                    })
                                    .text_size(px(12.0))
                                    .text_color(move || theme().muted_foreground),
                                )
                                .child(status_badge(
                                    format!("{} {}", t!("network_ui.rule_allow"), allow_count),
                                    move || {
                                        if allow_count > 0 {
                                            Tone::Success
                                        } else {
                                            Tone::Muted
                                        }
                                    },
                                ))
                                .child(status_badge(
                                    format!("{} {}", t!("network_ui.rule_deny"), deny_count),
                                    move || {
                                        if deny_count > 0 {
                                            Tone::Danger
                                        } else {
                                            Tone::Muted
                                        }
                                    },
                                )),
                        )
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(view().w(px(240.0)).max_w_full().child(text_field(
                                    t!("network_ui.fw_filter_ph"),
                                    rule_query,
                                    move |v| rule_query.set(v),
                                )))
                                .child(button_secondary_state(
                                    t!("network_ui.fw_filter_clear"),
                                    move || rule_query.with(String::is_empty),
                                    move || rule_query.set(String::new()),
                                )),
                        ),
                );

                if !chain_options.is_empty() {
                    let chains_for_chips = Rc::new(chain_options);
                    rules_card = rules_card.child(dynamic(move || {
                        let current_chain = rule_chain.get();
                        let is_all = current_chain.is_empty();
                        let mut chips = view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(filter_chip(
                                t!("network_ui.fw_filter_all"),
                                move || is_all,
                                move || rule_chain.set(String::new()),
                            ));
                        for opt in chains_for_chips.iter() {
                            let active = current_chain == *opt;
                            let opt_click = opt.clone();
                            chips = chips.child(filter_chip(
                                opt.clone(),
                                move || active,
                                move || rule_chain.set(opt_click.clone()),
                            ));
                        }
                        chips.into_element()
                    }));
                }

                rules_card = rules_card.child(dynamic(move || {
                    let st_rm = st_rm.clone();
                    let q = rule_query.get().trim().to_lowercase();
                    let chain = rule_chain.get();
                    let mut rows: Vec<AnyElement> = Vec::new();
                    for rule in rules_for_rows
                        .iter()
                        .filter(|r| rule_matches(r, &q, &chain))
                    {
                        let r = rule.clone();
                        let tone = action_tone(&r.action);
                        let action_label = r.action.clone();
                        let summary = r.raw.clone();
                        let detail = {
                            let mut parts: Vec<String> = Vec::new();
                            if let Some(tc) = rule_chain_label(&r) {
                                parts.push(tc);
                            }
                            if let Some(p) = &r.port {
                                parts.push(format!("port {p}"));
                            }
                            if let Some(p) = &r.protocol {
                                parts.push(format!("proto {p}"));
                            }
                            if let Some(d) = &r.direction {
                                parts.push(format!("dir {d}"));
                            }
                            if let Some(s) = &r.source {
                                parts.push(format!("from {s}"));
                            }
                            parts.join(" · ")
                        };
                        let mut row = view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .py(px(7.0))
                            .border_b_1()
                            .border_color(move || theme().border.opacity(0.5))
                            .child(status_badge(action_label, move || tone))
                            .child(
                                text(summary.clone())
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(move || theme().foreground)
                                    .tooltip(text_tooltip(summary)),
                            );
                        if !detail.is_empty() {
                            row = row.child(
                                text(detail.clone())
                                    .max_w(px(360.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground)
                                    .tooltip(text_tooltip(detail)),
                            );
                        }
                        if can_manage && !r.id.is_empty() {
                            let st_one = st_rm.clone();
                            let rid = r.id.clone();
                            row = row.child(
                                button_danger_outline(
                                    t!("network_ui.fw_delete"),
                                    switching,
                                    move || {
                                        st_one.modal_error.set(None);
                                        st_one
                                            .modal_kind
                                            .set(SharedString::from(format!("delete:{rid}")));
                                    },
                                )
                                .h(px(26.0))
                                .px(px(8.0)),
                            );
                        }
                        rows.push(row.into_element());
                    }
                    if rows.is_empty() {
                        crate::ui_layout::empty_state(
                            t!("network_ui.fw_filter_empty"),
                            Some(t!("system3_net_fw_filter_empty").to_string()),
                            None,
                        )
                        .into_element()
                    } else {
                        view().w_full().flex_col().children(rows).into_element()
                    }
                }));

                col = col.child(rules_card);
            } else if active {
                col = col.child(card().w_full().child(crate::ui_layout::empty_state(
                    t!("network_ui.fw_no_rules"),
                    Some(t!("system3_net_fw_no_rules").to_string()),
                    None,
                )));
            }

            if let Some(raw) = raw
                && !raw.trim().is_empty()
            {
                col = col.child(
                    card()
                        .w_full()
                        .gap(px(6.0))
                        .child(
                            text(t!("network_ui.fw_raw"))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(
                            view().w_full().min_w(px(0.0)).overflow_hidden().child(
                                scroll().horizontal().child(
                                    text(raw)
                                        .font_family(mono_font())
                                        .text_size(px(11.5))
                                        .line_height(px(17.0))
                                        .text_color(move || theme().foreground),
                                ),
                            ),
                        ),
                );
            }
            col.into_element()
        }))
        .child(when(
            move || firewall.with(Option::is_none),
            move || {
                if loading.get() {
                    return crate::ui_layout::loading_state(t!("network_ui.loading"));
                }
                let st = st_fw_empty.clone();
                crate::ui_layout::empty_state(
                    t!("system3_net_fw_empty"),
                    Some(t!("system3_net_fw_empty_desc").to_string()),
                    Some(
                        button_secondary_state(
                            t!("network_ui.refresh"),
                            || false,
                            move || st.load_tab(NetTab::Firewall, false),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
}

// ---------------------------------------------------------------------------
// 模态
// ---------------------------------------------------------------------------

fn firewall_modal(state: NetState) -> impl IntoElement {
    let modal_kind = state.modal_kind;
    let modal_error = state.modal_error;
    let busy = state.busy;
    let rule_action = state.rule_action;
    let rule_port = state.rule_port;
    let rule_protocol = state.rule_protocol;
    let rule_source = state.rule_source;
    let service_name = state.service_name;
    let invalid_service = move || service_name.with(|name| !valid_service_name(name.trim()));
    let st_cancel = state.clone();
    let st_cancel2 = state.clone();
    let st_confirm = state.clone();
    let st_form_ok = state.clone();
    let st_form_cancel = state.clone();
    let st_action = state.clone();
    let st_proto = state.clone();

    when(
        move || modal_kind.with(|k| !k.is_empty()),
        move || {
            let kind = modal_kind.get();
            let is_firewalld = state.is_firewalld();
            if kind.as_ref() == "form" {
                let st_act = st_action.clone();
                let st_p = st_proto.clone();
                let st_port = rule_port;
                let port_bind = st_port;
                let content = view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                text(t!("network_ui.rule_action"))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().foreground),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .child({
                                        let sig = rule_action;
                                        let st = st_act.clone();
                                        filter_chip(
                                            t!("network_ui.rule_allow").to_string(),
                                            move || sig.get().as_ref() == "allow",
                                            move || st.rule_action.set(SharedString::from("allow")),
                                        )
                                    })
                                    .child({
                                        let sig = rule_action;
                                        let st = st_act.clone();
                                        filter_chip(
                                            t!("network_ui.rule_deny").to_string(),
                                            move || sig.get().as_ref() == "deny",
                                            move || st.rule_action.set(SharedString::from("deny")),
                                        )
                                    })
                                    .child({
                                        let sig = rule_action;
                                        filter_chip(
                                            t!("network_ui.rule_reject").to_string(),
                                            move || sig.get().as_ref() == "reject",
                                            move || {
                                                st_act.rule_action.set(SharedString::from("reject"))
                                            },
                                        )
                                    }),
                            ),
                    )
                    .child(crate::ui::field_group(
                        t!("network_ui.rule_port").to_string(),
                        text_field(t!("network_ui.rule_port_ph").to_string(), port_bind, {
                            let st = st_form_ok.clone();
                            move |v| st.rule_port.set(v)
                        }),
                        Some(t!("network_ui.rule_port_hint").to_string()),
                    ))
                    .child(
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                text(t!("network_ui.rule_protocol"))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().foreground),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .child({
                                        let sig = rule_protocol;
                                        let st = st_p.clone();
                                        filter_chip(
                                            "tcp".to_string(),
                                            move || sig.get().as_ref() == "tcp",
                                            move || st.rule_protocol.set(SharedString::from("tcp")),
                                        )
                                    })
                                    .child({
                                        let sig = rule_protocol;
                                        let st = st_p.clone();
                                        filter_chip(
                                            "udp".to_string(),
                                            move || sig.get().as_ref() == "udp",
                                            move || st.rule_protocol.set(SharedString::from("udp")),
                                        )
                                    })
                                    .child({
                                        let sig = rule_protocol;
                                        filter_chip(
                                            t!("network_ui.proto_any").to_string(),
                                            move || sig.get().as_ref() == "any",
                                            move || {
                                                st_p.rule_protocol.set(SharedString::from("any"))
                                            },
                                        )
                                    }),
                            ),
                    )
                    .child(crate::ui::field_group(
                        t!("network_ui.rule_source").to_string(),
                        text_field(t!("network_ui.rule_source_ph").to_string(), rule_source, {
                            let st = st_form_ok.clone();
                            move |v| st.rule_source.set(v)
                        }),
                        Some(t!("network_ui.rule_source_hint").to_string()),
                    ))
                    .child(when(
                        move || is_firewalld,
                        || {
                            text(t!("network_ui.fw_rich_hint"))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground)
                        },
                    ))
                    .child(when(
                        move || modal_error.with(Option::is_some),
                        move || {
                            inline_alert(
                                move || {
                                    modal_error.get().map(|s| s.to_string()).unwrap_or_default()
                                },
                                || Tone::Danger,
                            )
                        },
                    ))
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .justify_end()
                            .gap(px(8.0))
                            .child(button_secondary_state(
                                t!("network_ui.cancel"),
                                move || busy.get(),
                                {
                                    let st = st_form_cancel.clone();
                                    move || st.close_modal()
                                },
                            ))
                            .child(button_primary_state(
                                move || {
                                    if busy.get() {
                                        t!("system4_processing")
                                    } else {
                                        t!("network_ui.rule_submit")
                                    }
                                },
                                move || busy.get(),
                                {
                                    let st = st_form_ok.clone();
                                    move || st.submit_rule_form()
                                },
                            )),
                    );
                let on_close: Rc<dyn Fn()> = {
                    let st = st_cancel.clone();
                    Rc::new(move || {
                        if !busy.get_untracked() {
                            st.close_modal();
                        }
                    })
                };
                modal_frame(
                    ModalFrame::new(t!("network_ui.rule_title"), 520.0, on_close, content)
                        .subtitle(t!("system3_net_fw_form_subtitle")),
                )
                .into_element()
            } else {
                let is_service = kind.as_ref() == "service";
                let is_enable = kind.as_ref() == "enable";
                let is_disable = kind.as_ref() == "disable";
                let del_id = kind.strip_prefix("delete:").map(str::to_string);
                let danger = is_disable || del_id.is_some();
                let title = if is_service {
                    t!("network_ui.fw_add_service").to_string()
                } else if is_enable {
                    t!("network_ui.confirm_enable_title").to_string()
                } else if is_disable {
                    t!("network_ui.confirm_disable_title").to_string()
                } else {
                    t!("network_ui.confirm_delete_title").to_string()
                };
                let body = if is_service {
                    t!("network_ui.fw_service_body").to_string()
                } else if is_enable && is_firewalld {
                    t!("network_ui.fw_enable_body").to_string()
                } else if is_disable && is_firewalld {
                    t!("network_ui.fw_disable_body").to_string()
                } else if is_enable {
                    t!("network_ui.confirm_enable_body").to_string()
                } else if is_disable {
                    t!("network_ui.confirm_disable_body").to_string()
                } else {
                    t!(
                        "network_ui.confirm_delete_body",
                        id = del_id.clone().unwrap_or_default()
                    )
                    .to_string()
                };
                let st_danger_btn = st_confirm.clone();
                let content = view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(when(danger, || {
                        status_badge(t!("chrome2_command_danger"), || Tone::Danger)
                    }))
                    .child(
                        text(body)
                            .text_size(px(13.0))
                            .line_height(px(20.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(when(
                        move || is_service,
                        move || {
                            view()
                                .w_full()
                                .flex_col()
                                .gap(px(6.0))
                                .child(crate::ui::field_group(
                                    t!("system4_net_fw_service_label").to_string(),
                                    text_field(
                                        t!("network_ui.fw_service_ph"),
                                        service_name,
                                        move |value| {
                                            service_name.set(value);
                                            modal_error.set(None);
                                        },
                                    ),
                                    None,
                                ))
                                .child(when(
                                    move || {
                                        invalid_service()
                                            && !service_name.with(|v| v.trim().is_empty())
                                    },
                                    || {
                                        inline_alert(t!("network_ui.fw_service_invalid"), || {
                                            Tone::Danger
                                        })
                                    },
                                ))
                        },
                    ))
                    .child(when(
                        move || modal_error.with(Option::is_some),
                        move || {
                            inline_alert(
                                move || {
                                    modal_error.get().map(|s| s.to_string()).unwrap_or_default()
                                },
                                || Tone::Danger,
                            )
                        },
                    ))
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .justify_end()
                            .gap(px(8.0))
                            .child(button_secondary_state(
                                t!("network_ui.cancel"),
                                move || busy.get(),
                                {
                                    let st = st_cancel2.clone();
                                    move || st.close_modal()
                                },
                            ))
                            .child({
                                let submit = {
                                    let st = st_danger_btn.clone();
                                    let del_id = del_id.clone();
                                    move || {
                                        if is_service {
                                            st.submit_service();
                                        } else if is_enable {
                                            st.submit_simple("enable", None);
                                        } else if is_disable {
                                            st.submit_simple("disable", None);
                                        } else if let Some(id) = del_id.clone() {
                                            st.submit_simple("delete", Some(id));
                                        }
                                    }
                                };
                                if danger {
                                    danger_state_button(
                                        move || {
                                            if busy.get() {
                                                t!("system4_processing")
                                            } else {
                                                t!("network_ui.confirm")
                                            }
                                        },
                                        move || busy.get(),
                                        submit,
                                    )
                                    .into_element()
                                } else {
                                    button_primary_state(
                                        move || {
                                            if busy.get() {
                                                t!("system4_processing")
                                            } else {
                                                t!("network_ui.confirm")
                                            }
                                        },
                                        move || busy.get() || (is_service && invalid_service()),
                                        submit,
                                    )
                                    .into_element()
                                }
                            }),
                    );
                let on_close: Rc<dyn Fn()> = {
                    let st = st_cancel.clone();
                    Rc::new(move || {
                        if !busy.get_untracked() {
                            st.close_modal();
                        }
                    })
                };
                modal_frame(
                    ModalFrame::new(title, 460.0, on_close, content)
                        .subtitle(t!("system3_net_fw_confirm_subtitle")),
                )
                .into_element()
            }
        },
    )
}

// ---------------------------------------------------------------------------
// 页面
// ---------------------------------------------------------------------------

pub(crate) fn page_with_state(state: NetState) -> View {
    state.ensure_started();
    state.set_paused(false);
    let mounted = state.clone();
    cleanup(move || mounted.set_paused(true));

    let summary = state.summary;
    let loading = state.summary_loading;
    let st_tabs = state.clone();
    let st_refresh = state.clone();
    let st_body = state.clone();
    let st_banners = state.clone();
    let st_modal = state.clone();

    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(
            scroll().flex_1().min_w(px(0.0)).child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(12.0))
                    .px(px(16.0))
                    .py(px(14.0))
                    .child(banners(st_banners))
                    .child(
                        card()
                            .w_full()
                            .gap(px(10.0))
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        view()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                text(summary.with(|s| {
                                                    s.as_ref().map_or_else(
                                                        || t!("network_ui.hostname").to_string(),
                                                        |v| v.hostname.clone(),
                                                    )
                                                }))
                                                .text_size(px(16.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().card_foreground),
                                            )
                                            .child(when(
                                                move || summary.with(|s| s.as_ref().is_some()),
                                                move || {
                                                    let gw = summary.with(|s| {
                                                        s.as_ref()
                                                            .and_then(|v| v.default_gateway.clone())
                                                            .unwrap_or_else(|| "—".to_string())
                                                    });
                                                    let iface = summary.with(|s| {
                                                        s.as_ref()
                                                            .and_then(|v| {
                                                                v.default_interface.clone()
                                                            })
                                                            .unwrap_or_else(|| "—".to_string())
                                                    });
                                                    view()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    text(format!(
                                                        "{} {gw} · {} {iface}",
                                                        t!("network_ui.default_gateway"),
                                                        t!("network_ui.default_interface"),
                                                    ))
                                                    .text_size(px(12.0))
                                                    .text_color(move || theme().muted_foreground),
                                                )
                                                .child(status_badge(
                                                    move || {
                                                        format!(
                                                            "{} {}",
                                                            t!("network_ui.card_interfaces"),
                                                            summary.with(|s| {
                                                                s.as_ref().map_or(0, |v| {
                                                                    v.interface_count
                                                                })
                                                            })
                                                        )
                                                    },
                                                    || Tone::Info,
                                                ))
                                                .child(status_badge(
                                                    move || {
                                                        format!(
                                                            "{} {}",
                                                            t!("network_ui.card_listen"),
                                                            summary.with(|s| {
                                                                s.as_ref()
                                                                    .map_or(0, |v| v.listen_count)
                                                            })
                                                        )
                                                    },
                                                    move || {
                                                        if summary.with(|s| {
                                                            s.as_ref().is_some_and(|v| {
                                                                v.listen_count > 0
                                                            })
                                                        }) {
                                                            Tone::Success
                                                        } else {
                                                            Tone::Muted
                                                        }
                                                    },
                                                ))
                                                .child(status_badge(
                                                    move || {
                                                        format!(
                                                            "{} {}",
                                                            t!("network_ui.card_established"),
                                                            summary.with(|s| {
                                                                s.as_ref().map_or(0, |v| {
                                                                    v.established_count
                                                                })
                                                            })
                                                        )
                                                    },
                                                    move || {
                                                        if summary.with(|s| {
                                                            s.as_ref().is_some_and(|v| {
                                                                v.established_count > 0
                                                            })
                                                        }) {
                                                            Tone::Info
                                                        } else {
                                                            Tone::Muted
                                                        }
                                                    },
                                                ))
                                                },
                                            )),
                                    )
                                    .child(button_secondary_state(
                                        t!("network_ui.refresh"),
                                        move || loading.get(),
                                        move || st_refresh.load_summary(false),
                                    )),
                            )
                            .child(
                                view()
                                    .w_full()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .child(tab_chip(st_tabs.clone(), NetTab::Overview))
                                    .child(tab_chip(st_tabs.clone(), NetTab::Interfaces))
                                    .child(tab_chip(st_tabs.clone(), NetTab::Routes))
                                    .child(tab_chip(st_tabs.clone(), NetTab::Connections))
                                    .child(tab_chip(st_tabs.clone(), NetTab::Firewall)),
                            ),
                    )
                    .child(dynamic(move || match st_body.tab.get() {
                        NetTab::Overview => overview_view(st_body.clone()).into_element(),
                        NetTab::Interfaces => interfaces_view(st_body.clone()).into_element(),
                        NetTab::Routes => routes_view(st_body.clone()).into_element(),
                        NetTab::Connections => connections_view(st_body.clone()).into_element(),
                        NetTab::Firewall => firewall_view(st_body.clone()).into_element(),
                    })),
            ),
        )
        .child(firewall_modal(st_modal))
}

fn banners(state: NetState) -> View {
    let error = state.error;
    let notice = state.notice;
    view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(when(
            move || error.with(Option::is_some),
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .min_w(px(0.0))
                    .gap(px(8.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(inline_alert(
                                move || error.get().map(|s| s.to_string()).unwrap_or_default(),
                                || Tone::Danger,
                            )),
                    )
                    .child(button_secondary_state(
                        t!("network_ui.close"),
                        || false,
                        move || {
                            error.set(None);
                        },
                    ))
            },
        ))
        .child(when(
            move || notice.with(Option::is_some),
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .min_w(px(0.0))
                    .gap(px(8.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(inline_alert(
                                move || notice.get().map(|s| s.to_string()).unwrap_or_default(),
                                || Tone::Success,
                            )),
                    )
                    .child(button_secondary_state(
                        t!("network_ui.close"),
                        || false,
                        move || {
                            notice.set(None);
                        },
                    ))
            },
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remount_keeps_traffic_and_selected_firewall_zone() {
        crate::with_page_owner(|| {
            let state = NetState::new();
            let (page, _) = nsh_core::element::create_root(|| page_with_state(state.clone()));
            state.summary.set(Some(NetSummary::default()));
            state.summary_loading.set(false);
            let interfaces = vec![InterfaceView {
                name: "eth0".to_owned(),
                ..Default::default()
            }];
            state.record_traffic(&interfaces);
            state.record_traffic(&interfaces);
            state.interfaces.set(interfaces);
            state.set_firewall(FirewallStatus {
                backend: "firewalld".to_owned(),
                zone: Some("internal".to_owned()),
                zones: vec!["internal".to_owned(), "public".to_owned()],
                ..Default::default()
            });
            state.select_tab(NetTab::Firewall);
            page.dispose();
            assert!(state.paused.get());
            let (page, _) = nsh_core::element::create_root(|| page_with_state(state.clone()));
            assert!(!state.paused.get());
            assert!(!state.summary_loading.get_untracked());
            assert_eq!(state.interfaces.get_untracked()[0].name, "eth0");
            assert_eq!(state.traffic.get_untracked()["eth0"], [(0.0, 0.0)]);
            assert!(state.is_firewalld());
            assert_eq!(state.rule_zone.get_untracked(), "internal");
            assert_eq!(state.tab.get_untracked(), NetTab::Firewall);
            page.dispose();
            state.reset();
            assert!(state.prev_counters.borrow().is_empty());
        });
    }
}
