//! 工具箱页面（Page::Toolbox）：网络检测、系统清理、Supervisor 进程管理与系统配置（Hosts / Swap）。

use nsh_base::{
    alert_dialog, checkbox, number_input, tab, table, table_body, table_cell, table_head,
    table_header, table_row, tabs, theme, toggle, toggle_group,
};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::files_ui::{copy_button, inline_feedback};
use crate::monitor::fmt_bytes;
use crate::ui::{
    Tone, button_danger_outline, button_primary_state, button_secondary_state, card, field_group,
    inline_alert, kv_row, status_badge, text_field,
};
use crate::ui_layout::{
    action_group, empty_state, error_state, form_cell, form_grid, loading_state, page_shell, td,
    td_muted, text_tooltip, th,
};

const API: &str = "/api/v1/toolbox";
const APPS_API: &str = "/api/v1/apps";

type Message = Signal<Option<SharedString>>;

// ---------------------------------------------------------------------------
// 后端 API 数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct PortResult {
    host: String,
    port: u16,
    reachable: bool,
    resolved_address: String,
    latency_ms: f64,
    timeout: u32,
    message: String,
    checked_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct DnsResult {
    domain: String,
    resolved: bool,
    a: Vec<String>,
    aaaa: Vec<String>,
    cname: Vec<String>,
    txt: Vec<String>,
    errors: Vec<String>,
    server: String,
    elapsed_ms: f64,
    checked_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct TraceHop {
    hop: u32,
    hosts: Vec<String>,
    rtt_ms: Vec<f64>,
    raw: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct TraceResult {
    target: String,
    available: bool,
    timed_out: bool,
    max_hops: u32,
    hops: Vec<TraceHop>,
    message: String,
    checked_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct CleanupEntry {
    id: String,
    bytes: u64,
    files: u64,
    available: bool,
    requires_root: bool,
    detail: String,
    error: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct CleanupPreview {
    items: Vec<CleanupEntry>,
    total_bytes: u64,
    is_root: bool,
    generated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct CleanupItemResult {
    id: String,
    ok: bool,
    freed_bytes: u64,
    message: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct CleanupRunResult {
    ok: bool,
    results: Vec<CleanupItemResult>,
    total_freed_bytes: u64,
    finished_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct InstallPlan {
    app_id: String,
    action: String,
    available: bool,
    steps: Vec<String>,
    hint: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct SupervisorStatus {
    installed: bool,
    version: String,
    service_active: bool,
    service_state: String,
    supervisorctl: String,
    message: String,
    install_plan: Option<InstallPlan>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct SupervisorProgram {
    name: String,
    state: String,
    detail: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct SupervisorPrograms {
    installed: bool,
    items: Vec<SupervisorProgram>,
    message: String,
    install_plan: Option<InstallPlan>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct SupervisorActionData {
    name: String,
    action: String,
    ok: bool,
    message: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct HostsEntry {
    ip: String,
    hosts: Vec<String>,
    comment: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct HostsData {
    path: String,
    content: String,
    entries: Vec<HostsEntry>,
    size_bytes: usize,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct SwapDevice {
    path: String,
    kind: String,
    size_bytes: u64,
    used_bytes: u64,
    priority: i32,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct SwapStatus {
    total_bytes: u64,
    used_bytes: u64,
    free_bytes: u64,
    managed_path: String,
    managed_active: bool,
    tools_available: bool,
    devices: Vec<SwapDevice>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct AppPlanView {
    plan_id: String,
    app_id: String,
    action: String,
    executable: bool,
    steps: Vec<String>,
    warnings: Vec<String>,
    conflicts: Vec<String>,
    digest: String,
}

// ---------------------------------------------------------------------------
// 客户端校验
// ---------------------------------------------------------------------------

fn read_only() -> bool {
    crate::auth_signals()
        .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
}

fn valid_host(raw: &str) -> bool {
    let host = raw.trim();
    if host.is_empty() || host.len() > 253 || host.chars().any(char::is_control) {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    if trimmed.is_empty() || trimmed.len() > 253 {
        return false;
    }
    trimmed.split('.').all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && bytes[0] != b'-'
            && bytes[bytes.len() - 1] != b'-'
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    })
}

fn valid_domain(raw: &str) -> bool {
    valid_host(raw) && raw.trim().parse::<std::net::IpAddr>().is_err()
}

/// 原生数字输入的取值收窄为整数并校验范围；越界或非整数返回 `None`，
/// 由调用方给出既有错误提示（不做静默截断）。
fn bounded_u32(value: Option<f64>, min: u32, max: u32) -> Option<u32> {
    let value = value?;
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    let value = value as i64;
    (i64::from(min)..=i64::from(max))
        .contains(&value)
        .then_some(value as u32)
}

/// 原生数字输入：整数步进由组件提供，范围仍由页面校验后给出既有错误提示
/// （不在输入框里静默截断）。
fn number_field(
    label: String,
    value: Signal<Option<f64>>,
    disabled: impl Fn() -> bool + Copy + 'static,
    hint: Option<String>,
) -> View {
    field_group(
        label.clone(),
        number_input()
            .w_full()
            .h(px(32.0))
            .app_class(
                "flex-row items-center rounded-md border border-input bg-background disabled:opacity-50",
            )
            .input_class("flex-1 text-center text-foreground text-sm")
            .input_style(|s| s.h(px(30.0)))
            .accessibility_label(label)
            .step(1.0)
            .decrement_button(td("−"))
            .increment_button(td("+"))
            .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .disabled(disabled)
            .value(move || value.get())
            .on_change(move |next: &Option<f64>| value.set(*next)),
        hint,
    )
}

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolboxTab {
    Network,
    Cleanup,
    Supervisor,
    System,
}

impl ToolboxTab {
    fn key(self) -> &'static str {
        match self {
            Self::Network => "toolbox.tab_network",
            Self::Cleanup => "toolbox.tab_cleanup",
            Self::Supervisor => "toolbox.tab_supervisor",
            Self::System => "toolbox.tab_system",
        }
    }
}

#[derive(Clone, Copy)]
struct ToolboxState {
    tab: Signal<ToolboxTab>,
    port_host: Signal<String>,
    port_port: Signal<String>,
    port_timeout: Signal<Option<f64>>,
    port_busy: Signal<bool>,
    port_error: Message,
    port_result: Signal<Option<PortResult>>,
    dns_domain: Signal<String>,
    dns_timeout: Signal<Option<f64>>,
    dns_busy: Signal<bool>,
    dns_error: Message,
    dns_result: Signal<Option<DnsResult>>,
    trace_target: Signal<String>,
    trace_hops: Signal<Option<f64>>,
    trace_timeout: Signal<Option<f64>>,
    trace_busy: Signal<bool>,
    trace_error: Message,
    trace_result: Signal<Option<TraceResult>>,
    preview: Signal<Option<CleanupPreview>>,
    preview_loading: Signal<bool>,
    preview_error: Message,
    selected: Signal<BTreeSet<String>>,
    selection_touched: Signal<bool>,
    cleanup_busy: Signal<bool>,
    cleanup_error: Message,
    cleanup_notice: Message,
    cleanup_result: Signal<Option<CleanupRunResult>>,
    status: Signal<Option<SupervisorStatus>>,
    programs: Signal<Vec<SupervisorProgram>>,
    programs_message: Message,
    sup_loading: Signal<bool>,
    sup_error: Message,
    sup_notice: Message,
    sup_busy: Signal<bool>,
    hosts: Signal<Option<HostsData>>,
    hosts_content: Signal<String>,
    hosts_loading: Signal<bool>,
    hosts_busy: Signal<bool>,
    hosts_error: Message,
    hosts_notice: Message,
    swap: Signal<Option<SwapStatus>>,
    swap_loading: Signal<bool>,
    swap_busy: Signal<bool>,
    swap_size: Signal<Option<f64>>,
    swap_error: Message,
    swap_notice: Message,
}

impl ToolboxState {
    fn new() -> Self {
        let state = Self {
            tab: signal(ToolboxTab::Network),
            port_host: signal(String::new()),
            port_port: signal(String::new()),
            port_timeout: signal(Some(3.0)),
            port_busy: signal(false),
            port_error: signal(None),
            port_result: signal(None),
            dns_domain: signal(String::new()),
            dns_timeout: signal(Some(3.0)),
            dns_busy: signal(false),
            dns_error: signal(None),
            dns_result: signal(None),
            trace_target: signal(String::new()),
            trace_hops: signal(Some(30.0)),
            trace_timeout: signal(Some(2.0)),
            trace_busy: signal(false),
            trace_error: signal(None),
            trace_result: signal(None),
            preview: signal(None),
            preview_loading: signal(false),
            preview_error: signal(None),
            selected: signal(BTreeSet::new()),
            selection_touched: signal(false),
            cleanup_busy: signal(false),
            cleanup_error: signal(None),
            cleanup_notice: signal(None),
            cleanup_result: signal(None),
            status: signal(None),
            programs: signal(Vec::new()),
            programs_message: signal(None),
            sup_loading: signal(false),
            sup_error: signal(None),
            sup_notice: signal(None),
            sup_busy: signal(false),
            hosts: signal(None),
            hosts_content: signal(String::new()),
            hosts_loading: signal(false),
            hosts_busy: signal(false),
            hosts_error: signal(None),
            hosts_notice: signal(None),
            swap: signal(None),
            swap_loading: signal(false),
            swap_busy: signal(false),
            swap_size: signal(Some(2048.0)),
            swap_error: signal(None),
            swap_notice: signal(None),
        };
        crate::command_ui::bridge_plain(state.cleanup_notice, crate::ui::Tone::Success);
        crate::command_ui::bridge_plain(state.sup_notice, crate::ui::Tone::Success);
        crate::command_ui::bridge_plain(state.hosts_notice, crate::ui::Tone::Success);
        crate::command_ui::bridge_plain(state.swap_notice, crate::ui::Tone::Success);
        state
    }

    fn select_tab(self, tab: ToolboxTab) {
        if self.tab.get_untracked() == tab {
            return;
        }
        self.tab.set(tab);
        match tab {
            ToolboxTab::Cleanup if self.preview.get_untracked().is_none() => self.load_preview(),
            ToolboxTab::Supervisor if self.status.get_untracked().is_none() => {
                self.load_supervisor()
            }
            ToolboxTab::System => {
                if self.hosts.get_untracked().is_none() {
                    self.load_hosts();
                }
                if self.swap.get_untracked().is_none() {
                    self.load_swap();
                }
            }
            _ => {}
        }
    }

    fn sync_selection(self, preview: &CleanupPreview) {
        let available: BTreeSet<String> = preview
            .items
            .iter()
            .filter(|item| item.available)
            .map(|item| item.id.clone())
            .collect();
        if self.selection_touched.get_untracked() {
            self.selected
                .update(|set| set.retain(|id| available.contains(id)));
        } else {
            self.selected.set(available);
        }
    }

    fn load_preview(self) {
        if self.preview_loading.get_untracked() {
            return;
        }
        self.preview_loading.set(true);
        self.preview_error.set(None);
        spawn(async move {
            let result =
                crate::api_get_authed::<CleanupPreview>(&format!("{API}/cleanup/preview")).await;
            self.preview_loading.set(false);
            match result {
                Ok(data) => {
                    self.sync_selection(&data);
                    self.preview.set(Some(data));
                }
                Err(error) => self.preview_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn toggle_selected(self, id: &str, checked: bool) {
        self.selection_touched.set(true);
        let id = id.to_string();
        self.selected.update(move |set| {
            if checked {
                set.insert(id);
            } else {
                set.remove(&id);
            }
        });
    }

    fn select_all(self) {
        let Some(preview) = self.preview.get_untracked() else {
            return;
        };
        self.selection_touched.set(true);
        self.selected.set(
            preview
                .items
                .iter()
                .filter(|item| item.available)
                .map(|item| item.id.clone())
                .collect(),
        );
    }

    fn clear_selection(self) {
        self.selection_touched.set(true);
        self.selected.set(BTreeSet::new());
    }

    /// 清理是不可撤销的删除：先由原生确认弹窗列出将被清理的项目与可释放空间。
    fn request_cleanup(self) {
        if self.cleanup_busy.get_untracked()
            || read_only()
            || !self
                .preview
                .with_untracked(|preview| preview.as_ref().is_some_and(|preview| preview.is_root))
        {
            return;
        }
        let selected = self.selected.get_untracked();
        let Some(preview) = self.preview.get_untracked() else {
            return;
        };
        let Some(description) = cleanup_confirm_text(&preview, &selected) else {
            return;
        };
        let shown = alert_dialog()
            .title(nsh_core::t!("toolbox.cleanup_confirm_title"))
            .description(description)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("confirm", nsh_core::t!("toolbox.cleanup_confirm_btn"))
            .close_on_escape(true)
            .show();
        if shown.closer().is_none() {
            return;
        }
        spawn(async move {
            if shown
                .await
                .is_ok_and(|answer| answer.action.as_deref() == Some("confirm"))
            {
                self.run_cleanup();
            }
        });
    }

    fn run_cleanup(self) {
        if self.cleanup_busy.get_untracked() || read_only() {
            return;
        }
        let items: Vec<String> = self.selected.with(|set| set.iter().cloned().collect());
        if items.is_empty() {
            return;
        }
        self.cleanup_busy.set(true);
        self.cleanup_error.set(None);
        self.cleanup_notice.set(None);
        self.cleanup_result.set(None);
        spawn(async move {
            let result = crate::api_post_authed::<CleanupRunResult>(
                &format!("{API}/cleanup"),
                &json!({"items": items, "confirm": true}),
            )
            .await;
            self.cleanup_busy.set(false);
            match result {
                Ok(data) => {
                    if data.ok {
                        self.cleanup_notice
                            .set(Some(SharedString::from(nsh_core::t!(
                                "toolbox.cleanup_done",
                                bytes = fmt_bytes(data.total_freed_bytes)
                            ))));
                    }
                    if data.ok || data.results.iter().any(|item| item.ok) {
                        self.cleanup_result.set(Some(data));
                        self.load_preview();
                    } else {
                        let reasons = data
                            .results
                            .iter()
                            .map(|item| {
                                format!("{}：{}", cleanup_item_label(&item.id), item.message)
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        self.cleanup_error
                            .set(Some(SharedString::from(if reasons.is_empty() {
                                nsh_core::t!("toolbox.cleanup_result_failed")
                            } else {
                                reasons
                            })));
                    }
                }
                Err(error) => self.cleanup_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn run_port_check(self) {
        if self.port_busy.get_untracked() || read_only() {
            return;
        }
        let host = self.port_host.get_untracked().trim().to_string();
        let port_raw = self.port_port.get_untracked().trim().to_string();
        if !valid_host(&host) {
            self.port_error
                .set(Some(SharedString::from(nsh_core::t!("toolbox.err_host"))));
            return;
        }
        let Ok(port) = port_raw.parse::<u16>() else {
            self.port_error
                .set(Some(SharedString::from(nsh_core::t!("toolbox.err_port"))));
            return;
        };
        if port == 0 {
            self.port_error
                .set(Some(SharedString::from(nsh_core::t!("toolbox.err_port"))));
            return;
        }
        let Some(timeout) = bounded_u32(self.port_timeout.get_untracked(), 1, 10) else {
            self.port_error.set(Some(SharedString::from(nsh_core::t!(
                "toolbox.err_timeout"
            ))));
            return;
        };
        self.port_error.set(None);
        self.port_busy.set(true);
        spawn(async move {
            let result = crate::api_post_authed::<PortResult>(
                &format!("{API}/network/port"),
                &json!({"host": host, "port": port, "timeout": timeout}),
            )
            .await;
            self.port_busy.set(false);
            match result {
                Ok(data) => {
                    self.port_error.set(None);
                    self.port_result.set(Some(data));
                }
                Err(error) => self.port_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn run_dns(self) {
        if self.dns_busy.get_untracked() || read_only() {
            return;
        }
        let domain = self.dns_domain.get_untracked().trim().to_string();
        if !valid_domain(&domain) {
            self.dns_error
                .set(Some(SharedString::from(nsh_core::t!("toolbox.err_domain"))));
            return;
        }
        let Some(timeout) = bounded_u32(self.dns_timeout.get_untracked(), 1, 10) else {
            self.dns_error.set(Some(SharedString::from(nsh_core::t!(
                "toolbox.err_timeout"
            ))));
            return;
        };
        self.dns_error.set(None);
        self.dns_busy.set(true);
        spawn(async move {
            let result = crate::api_post_authed::<DnsResult>(
                &format!("{API}/network/dns"),
                &json!({"domain": domain, "timeout": timeout}),
            )
            .await;
            self.dns_busy.set(false);
            match result {
                Ok(data) => {
                    self.dns_error.set(None);
                    self.dns_result.set(Some(data));
                }
                Err(error) => self.dns_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn run_trace(self) {
        if self.trace_busy.get_untracked() || read_only() {
            return;
        }
        let target = self.trace_target.get_untracked().trim().to_string();
        if !valid_host(&target) {
            self.trace_error
                .set(Some(SharedString::from(nsh_core::t!("toolbox.err_host"))));
            return;
        }
        let Some(max_hops) = bounded_u32(self.trace_hops.get_untracked(), 1, 30) else {
            self.trace_error
                .set(Some(SharedString::from(nsh_core::t!("toolbox.err_hops"))));
            return;
        };
        let Some(timeout) = bounded_u32(self.trace_timeout.get_untracked(), 1, 5) else {
            self.trace_error.set(Some(SharedString::from(nsh_core::t!(
                "toolbox.err_trace_timeout"
            ))));
            return;
        };
        self.trace_error.set(None);
        self.trace_busy.set(true);
        spawn(async move {
            let result = crate::api_post_authed::<TraceResult>(
                &format!("{API}/network/trace"),
                &json!({"target": target, "max_hops": max_hops, "timeout": timeout}),
            )
            .await;
            self.trace_busy.set(false);
            match result {
                Ok(data) => {
                    self.trace_error.set(None);
                    self.trace_result.set(Some(data));
                }
                Err(error) => self.trace_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn load_supervisor(self) {
        if self.sup_loading.get_untracked() {
            return;
        }
        self.sup_loading.set(true);
        self.sup_error.set(None);
        spawn(async move {
            let status =
                crate::api_get_authed::<SupervisorStatus>(&format!("{API}/supervisor/status"))
                    .await;
            let programs =
                crate::api_get_authed::<SupervisorPrograms>(&format!("{API}/supervisor/programs"))
                    .await;
            self.sup_loading.set(false);
            match status {
                Ok(data) => self.status.set(Some(data)),
                Err(error) => {
                    self.sup_error.set(Some(SharedString::from(error)));
                    return;
                }
            }
            match programs {
                Ok(list) => {
                    self.programs.set(list.items);
                    self.programs_message.set(if list.message.is_empty() {
                        None
                    } else {
                        Some(SharedString::from(list.message))
                    });
                }
                Err(error) => self.sup_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn load_programs(self) {
        spawn(async move {
            let result =
                crate::api_get_authed::<SupervisorPrograms>(&format!("{API}/supervisor/programs"))
                    .await;
            match result {
                Ok(list) => {
                    self.programs.set(list.items);
                    self.programs_message.set(if list.message.is_empty() {
                        None
                    } else {
                        Some(SharedString::from(list.message))
                    });
                }
                Err(error) => self.sup_error.set(Some(SharedString::from(error))),
            }
        });
    }

    /// 停止 / 重启会中断进程：先由原生确认弹窗确认；启动无破坏性，直接执行。
    fn run_program_action(self, name: String, action: &'static str) {
        if self.sup_busy.get_untracked() || read_only() {
            return;
        }
        if action == "start" {
            self.execute_program_action(name, action);
            return;
        }
        self.sup_error.set(None);
        let description = supervisor_confirm_text(&name, action);
        let shown = alert_dialog()
            .title(nsh_core::t!("toolbox.supervisor_confirm_title"))
            .description(description)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("confirm", nsh_core::t!("toolbox.supervisor_confirm_btn"))
            .close_on_escape(true)
            .show();
        if shown.closer().is_none() {
            return;
        }
        spawn(async move {
            if shown
                .await
                .is_ok_and(|answer| answer.action.as_deref() == Some("confirm"))
            {
                self.execute_program_action(name, action);
            }
        });
    }

    fn execute_program_action(self, name: String, action: &'static str) {
        if self.sup_busy.get_untracked() || read_only() {
            return;
        }
        self.sup_busy.set(true);
        self.sup_error.set(None);
        self.sup_notice.set(None);
        spawn(async move {
            let path = format!(
                "{API}/supervisor/programs/{}/{action}",
                crate::encode_segment(&name)
            );
            let result = crate::api_post_authed::<SupervisorActionData>(&path, &json!({})).await;
            self.sup_busy.set(false);
            match result {
                Ok(data) => {
                    let message = if data.message.is_empty() {
                        nsh_core::t!(
                            "toolbox.supervisor_action_done",
                            action = action_label(action),
                            name = data.name
                        )
                        .to_string()
                    } else {
                        data.message
                    };
                    self.sup_notice.set(Some(SharedString::from(message)));
                    self.load_programs();
                }
                Err(error) => self.sup_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn create_install_plan(self, plan: InstallPlan) {
        if self.sup_busy.get_untracked() || read_only() || !plan.available {
            return;
        }
        self.sup_busy.set(true);
        self.sup_error.set(None);
        spawn(async move {
            let result = crate::api_post_authed::<AppPlanView>(
                &format!("{APPS_API}/plans"),
                &json!({"app_id": plan.app_id, "action": plan.action}),
            )
            .await;
            self.sup_busy.set(false);
            match result {
                Ok(view) => self.review_install_plan(view),
                Err(error) => self.sup_error.set(Some(SharedString::from(error))),
            }
        });
    }

    /// 安装计划的最后一步确认：原生弹窗列出步骤与冲突，只有明确确认才提交。
    fn review_install_plan(self, plan: AppPlanView) {
        if self.sup_busy.get_untracked() || read_only() {
            return;
        }
        let mut description = nsh_core::t!(
            "toolbox.supervisor_install_plan_desc",
            app = plan.app_id.clone()
        )
        .to_string();
        if !plan.steps.is_empty() {
            description.push('\n');
            description.push_str(&plan.steps.join("  →  "));
        }
        let notes = plan
            .conflicts
            .iter()
            .chain(plan.warnings.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        if !notes.is_empty() {
            description.push('\n');
            description.push_str(&notes);
        }
        let dialog = alert_dialog()
            .title(nsh_core::t!("toolbox.supervisor_install_plan_title"))
            .description(description)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .action("apps", nsh_core::t!("toolbox.supervisor_open_apps"))
            .close_on_escape(true);
        let dialog = if plan.executable {
            dialog.action("confirm", nsh_core::t!("toolbox.supervisor_execute_plan"))
        } else {
            dialog
        };
        let shown = dialog.show();
        if shown.closer().is_none() {
            return;
        }
        spawn(async move {
            let picked = shown
                .await
                .ok()
                .and_then(|answer| answer.action.map(|action| action.to_string()));
            match picked.as_deref() {
                Some("confirm") => self.apply_install_plan(plan),
                Some("apps") => self.goto_apps(),
                _ => {}
            }
        });
    }

    fn apply_install_plan(self, plan: AppPlanView) {
        if self.sup_busy.get_untracked() || read_only() || !plan.executable {
            return;
        }
        self.sup_busy.set(true);
        self.sup_error.set(None);
        spawn(async move {
            let path = format!(
                "{APPS_API}/plans/{}/apply",
                crate::encode_segment(&plan.plan_id)
            );
            let result = crate::api_post_authed::<Value>(
                &path,
                &json!({"digest": plan.digest, "confirmed": true}),
            )
            .await;
            self.sup_busy.set(false);
            match result {
                Ok(_) => {
                    self.sup_notice.set(Some(SharedString::from(nsh_core::t!(
                        "toolbox.supervisor_install_submitted"
                    ))));
                    self.load_supervisor();
                }
                Err(error) => self.sup_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn load_hosts(self) {
        if self.hosts_loading.get_untracked() {
            return;
        }
        self.hosts_loading.set(true);
        self.hosts_error.set(None);
        spawn(async move {
            let result = crate::api_get_authed::<HostsData>(&format!("{API}/hosts")).await;
            self.hosts_loading.set(false);
            match result {
                Ok(data) => {
                    self.hosts_content.set(data.content.clone());
                    self.hosts.set(Some(data));
                }
                Err(error) => self.hosts_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn save_hosts(self) {
        if self.hosts_busy.get_untracked() || read_only() {
            return;
        }
        let content = self.hosts_content.get_untracked();
        self.hosts_busy.set(true);
        self.hosts_error.set(None);
        self.hosts_notice.set(None);
        spawn(async move {
            let result = crate::api_put_authed::<HostsData>(
                &format!("{API}/hosts"),
                &json!({"content": content}),
            )
            .await;
            self.hosts_busy.set(false);
            match result {
                Ok(data) => {
                    self.hosts_content.set(data.content.clone());
                    self.hosts.set(Some(data));
                    self.hosts_notice.set(Some(SharedString::from(nsh_core::t!(
                        "toolbox.hosts_saved"
                    ))));
                }
                Err(error) => self.hosts_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn load_swap(self) {
        if self.swap_loading.get_untracked() {
            return;
        }
        self.swap_loading.set(true);
        self.swap_error.set(None);
        spawn(async move {
            let result = crate::api_get_authed::<SwapStatus>(&format!("{API}/swap")).await;
            self.swap_loading.set(false);
            match result {
                Ok(data) => self.swap.set(Some(data)),
                Err(error) => self.swap_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn create_swap(self) {
        if self.swap_busy.get_untracked() || read_only() {
            return;
        }
        let Some(size_mb) = bounded_u32(self.swap_size.get_untracked(), 128, 16384) else {
            self.swap_error.set(Some(SharedString::from(nsh_core::t!(
                "toolbox.swap_invalid_size"
            ))));
            return;
        };
        self.swap_error.set(None);
        self.swap_notice.set(None);
        self.swap_busy.set(true);
        spawn(async move {
            let result = crate::api_post_authed::<SwapStatus>(
                &format!("{API}/swap"),
                &json!({"size_mb": size_mb}),
            )
            .await;
            self.swap_busy.set(false);
            match result {
                Ok(data) => {
                    self.swap.set(Some(data));
                    self.swap_notice.set(Some(SharedString::from(nsh_core::t!(
                        "toolbox.swap_created",
                        mb = size_mb
                    ))));
                }
                Err(error) => self.swap_error.set(Some(SharedString::from(error))),
            }
        });
    }

    /// 移除托管 swap 会影响可用内存：先由原生确认弹窗确认。
    fn request_remove_swap(self) {
        if self.swap_busy.get_untracked() || read_only() {
            return;
        }
        self.swap_error.set(None);
        let path = self.swap.with_untracked(|data| {
            data.as_ref()
                .map(|swap| swap.managed_path.clone())
                .unwrap_or_default()
        });
        let description = swap_remove_confirm_text(&path);
        let shown = alert_dialog()
            .title(nsh_core::t!("toolbox.swap_confirm_title"))
            .description(description)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("confirm", nsh_core::t!("toolbox.swap_confirm_btn"))
            .close_on_escape(true)
            .show();
        if shown.closer().is_none() {
            return;
        }
        spawn(async move {
            if shown
                .await
                .is_ok_and(|answer| answer.action.as_deref() == Some("confirm"))
            {
                self.remove_swap();
            }
        });
    }

    fn remove_swap(self) {
        if self.swap_busy.get_untracked() || read_only() {
            return;
        }
        self.swap_error.set(None);
        self.swap_notice.set(None);
        self.swap_busy.set(true);
        spawn(async move {
            let result = crate::api_delete_ok_authed(&format!("{API}/swap")).await;
            self.swap_busy.set(false);
            match result {
                Ok(()) => {
                    self.swap_notice.set(Some(SharedString::from(nsh_core::t!(
                        "toolbox.swap_removed"
                    ))));
                    self.load_swap();
                }
                Err(error) => self.swap_error.set(Some(SharedString::from(error))),
            }
        });
    }

    fn goto_apps(self) {
        crate::navigate("apps");
    }
}

// ---------------------------------------------------------------------------
// 页面与 Tab
// ---------------------------------------------------------------------------

pub fn toolbox_page() -> impl IntoElement {
    page_view(ToolboxState::new())
}

fn page_view(state: ToolboxState) -> View {
    let narrow = computed(move || window().width.0 < 720.0);
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body_view(state, narrow)))
}

fn body_view(state: ToolboxState, narrow: Memo<bool>) -> View {
    let current = state.tab;
    let tab_bar = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(nsh_core::t!("toolbox.tabs_label"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(view_tab(
            nsh_core::t!(ToolboxTab::Network.key()).to_string(),
            move || current.get() == ToolboxTab::Network,
            move || state.select_tab(ToolboxTab::Network),
        ))
        .child(view_tab(
            nsh_core::t!(ToolboxTab::Cleanup.key()).to_string(),
            move || current.get() == ToolboxTab::Cleanup,
            move || state.select_tab(ToolboxTab::Cleanup),
        ))
        .child(view_tab(
            nsh_core::t!(ToolboxTab::Supervisor.key()).to_string(),
            move || current.get() == ToolboxTab::Supervisor,
            move || state.select_tab(ToolboxTab::Supervisor),
        ))
        .child(view_tab(
            nsh_core::t!(ToolboxTab::System.key()).to_string(),
            move || current.get() == ToolboxTab::System,
            move || state.select_tab(ToolboxTab::System),
        ));
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            card().w_full().gap(px(10.0)).child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(tab_bar)
                    .child(when(read_only, move || {
                        text(nsh_core::t!("toolbox.readonly_hint"))
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground)
                    })),
            ),
        )
        .child(dynamic(move || match state.tab.get() {
            ToolboxTab::Network => network_view(state).into_element(),
            ToolboxTab::Cleanup => cleanup_view(state, narrow).into_element(),
            ToolboxTab::Supervisor => supervisor_view(state, narrow).into_element(),
            ToolboxTab::System => system_view(state).into_element(),
        }))
}

/// 原生页签：选中态、键盘方向键与读屏语义都由 `tab()` / `tabs()` 提供。
fn view_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    tab()
        .selected(selected)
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

fn section_heading(title_key: &'static str, desc_key: &'static str) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .child(
            text(nsh_core::t!(title_key))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(nsh_core::t!(desc_key))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

fn kv_badge_row(label: String, badge: View) -> View {
    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .py(px(4.0))
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(badge)
}

// ---------------------------------------------------------------------------
// 网络检测
// ---------------------------------------------------------------------------

fn network_view(state: ToolboxState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(section_heading(
            "toolbox.network_title",
            "toolbox.network_desc",
        ))
        .child(port_card(state))
        .child(dns_card(state))
        .child(trace_card(state))
}

fn port_card(state: ToolboxState) -> View {
    let disabled = move || state.port_busy.get() || read_only();
    card()
        .w_full()
        .gap(px(10.0))
        .child(section_heading("toolbox.port_title", "toolbox.port_desc"))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("toolbox.host").to_string(),
                    text_field(
                        nsh_core::t!("toolbox.host_placeholder").to_string(),
                        state.port_host,
                        move |value| state.port_host.set(value),
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("toolbox.port").to_string(),
                    text_field(
                        nsh_core::t!("toolbox.port_placeholder").to_string(),
                        state.port_port,
                        move |value| state.port_port.set(value),
                    ),
                    None,
                )))
                .child(form_cell(number_field(
                    nsh_core::t!("toolbox.timeout").to_string(),
                    state.port_timeout,
                    move || state.port_busy.get() || read_only(),
                    None,
                ))),
        )
        .child(action_group().child(button_primary_state(
            move || {
                SharedString::from(if state.port_busy.get() {
                    nsh_core::t!("toolbox.checking").to_string()
                } else {
                    nsh_core::t!("toolbox.check").to_string()
                })
            },
            disabled,
            move || state.run_port_check(),
        )))
        .child(dynamic(move || {
            state
                .port_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .port_result
                .get()
                .map(|result| port_result_view(result).into_element())
        }))
}

fn port_result_view(result: PortResult) -> View {
    let reachable = result.reachable;
    let copied = signal(None);
    let resolved_address = result.resolved_address;
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(status_badge(
                    if reachable {
                        nsh_core::t!("toolbox.reachable").to_string()
                    } else {
                        nsh_core::t!("toolbox.unreachable").to_string()
                    },
                    move || {
                        if reachable {
                            Tone::Success
                        } else {
                            Tone::Danger
                        }
                    },
                ))
                .child(
                    text(format!("{}:{}", result.host, result.port))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                ),
        )
        .child(if resolved_address.is_empty() {
            kv_row(
                nsh_core::t!("toolbox.resolved_address"),
                nsh_core::t!("common.unknown"),
            )
        } else {
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    kv_row(
                        nsh_core::t!("toolbox.resolved_address"),
                        resolved_address.clone(),
                    )
                    .flex_1(),
                )
                .child(copy_button(
                    nsh_core::t!("system5_copy_address"),
                    move || resolved_address.clone(),
                    move |tone, msg| copied.set(Some((tone, msg))),
                ))
        })
        .child(inline_feedback(copied))
        .child(kv_row(
            nsh_core::t!("toolbox.latency").to_string(),
            format!("{:.2} ms", result.latency_ms),
        ))
        .child(kv_row(
            nsh_core::t!("toolbox.result_message").to_string(),
            result.message.clone(),
        ))
}

fn dns_card(state: ToolboxState) -> View {
    let disabled = move || state.dns_busy.get() || read_only();
    card()
        .w_full()
        .gap(px(10.0))
        .child(section_heading("toolbox.dns_title", "toolbox.dns_desc"))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("toolbox.domain").to_string(),
                    text_field(
                        nsh_core::t!("toolbox.domain_placeholder").to_string(),
                        state.dns_domain,
                        move |value| state.dns_domain.set(value),
                    ),
                    None,
                )))
                .child(form_cell(number_field(
                    nsh_core::t!("toolbox.timeout").to_string(),
                    state.dns_timeout,
                    move || state.dns_busy.get() || read_only(),
                    None,
                ))),
        )
        .child(action_group().child(button_primary_state(
            move || {
                SharedString::from(if state.dns_busy.get() {
                    nsh_core::t!("toolbox.resolving").to_string()
                } else {
                    nsh_core::t!("toolbox.resolve").to_string()
                })
            },
            disabled,
            move || state.run_dns(),
        )))
        .child(dynamic(move || {
            state
                .dns_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .dns_result
                .get()
                .map(|result| dns_result_view(result).into_element())
        }))
}

fn dns_result_view(result: DnsResult) -> View {
    let resolved = result.resolved;
    let copied = signal(None);
    let mut col = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(status_badge(
                    if resolved {
                        nsh_core::t!("toolbox.dns_resolved").to_string()
                    } else {
                        nsh_core::t!("toolbox.dns_empty").to_string()
                    },
                    move || {
                        if resolved {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                ))
                .child(
                    text(result.domain.clone())
                        .max_w_full()
                        .truncate()
                        .tooltip(text_tooltip(result.domain.clone()))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(copy_button(
                    nsh_core::t!("system5_copy_domain"),
                    move || result.domain.clone(),
                    move |tone, msg| copied.set(Some((tone, msg))),
                ))
                .child(
                    text(format!(
                        "{}: {}",
                        nsh_core::t!("toolbox.dns_server"),
                        if result.server.is_empty() {
                            nsh_core::t!("common.unknown").to_string()
                        } else {
                            result.server.clone()
                        }
                    ))
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(format!(
                        "{}: {:.1} ms",
                        nsh_core::t!("toolbox.dns_elapsed"),
                        result.elapsed_ms
                    ))
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
                ),
        )
        .child(record_line(
            nsh_core::t!("toolbox.record_a"),
            result.a,
            copied,
        ))
        .child(record_line(
            nsh_core::t!("toolbox.record_aaaa"),
            result.aaaa,
            copied,
        ))
        .child(record_line(
            nsh_core::t!("toolbox.record_cname"),
            result.cname,
            copied,
        ))
        .child(record_line(
            nsh_core::t!("toolbox.record_txt"),
            result.txt,
            copied,
        ))
        .child(inline_feedback(copied));
    if !result.errors.is_empty() {
        col = col.child(inline_alert(result.errors.join("；"), || Tone::Warning));
    }
    col
}

fn record_line(label: String, values: Vec<String>, copied: Signal<Option<(Tone, String)>>) -> View {
    let joined = if values.is_empty() {
        nsh_core::t!("common.unknown")
    } else {
        values.join("  ·  ")
    };
    let mut row = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .py(px(3.0))
        .child(
            view()
                .w(px(104.0))
                .flex_none()
                .flex_row()
                .items_center()
                .child(status_badge(label, || Tone::Info)),
        )
        .child(
            text(joined.clone())
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .tooltip(text_tooltip(joined))
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        );
    if !values.is_empty() {
        row = row.child(copy_button(
            nsh_core::t!("system5_copy_dns_records"),
            move || values.join("\n"),
            move |tone, msg| copied.set(Some((tone, msg))),
        ));
    }
    row
}

fn trace_card(state: ToolboxState) -> View {
    let disabled = move || state.trace_busy.get() || read_only();
    card()
        .w_full()
        .gap(px(10.0))
        .child(section_heading("toolbox.trace_title", "toolbox.trace_desc"))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("toolbox.trace_target").to_string(),
                    text_field(
                        nsh_core::t!("toolbox.trace_target_placeholder").to_string(),
                        state.trace_target,
                        move |value| state.trace_target.set(value),
                    ),
                    None,
                )))
                .child(form_cell(number_field(
                    nsh_core::t!("toolbox.trace_hops").to_string(),
                    state.trace_hops,
                    move || state.trace_busy.get() || read_only(),
                    None,
                )))
                .child(form_cell(number_field(
                    nsh_core::t!("toolbox.trace_timeout").to_string(),
                    state.trace_timeout,
                    move || state.trace_busy.get() || read_only(),
                    None,
                ))),
        )
        .child(action_group().child(button_primary_state(
            move || {
                SharedString::from(if state.trace_busy.get() {
                    nsh_core::t!("toolbox.trace_running").to_string()
                } else {
                    nsh_core::t!("toolbox.trace_run").to_string()
                })
            },
            disabled,
            move || state.run_trace(),
        )))
        .child(dynamic(move || {
            state
                .trace_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .trace_result
                .get()
                .map(|result| trace_result_view(result).into_element())
        }))
}

fn trace_result_view(result: TraceResult) -> View {
    if !result.available {
        return inline_alert(
            if result.message.is_empty() {
                nsh_core::t!("toolbox.trace_unavailable").to_string()
            } else {
                result.message.clone()
            },
            || Tone::Warning,
        );
    }
    let timed_out = result.timed_out;
    let empty = result.hops.is_empty();
    let trace_label = if timed_out {
        nsh_core::t!("toolbox.trace_timed_out")
    } else if empty {
        nsh_core::t!("toolbox.trace_empty")
    } else {
        nsh_core::t!("system2_trace_done")
    };
    let trace_tone = if timed_out {
        Tone::Warning
    } else if empty {
        Tone::Muted
    } else {
        Tone::Success
    };
    let mut col = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(status_badge(trace_label, move || trace_tone))
                .child(
                    text(result.target.clone())
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                ),
        );
    if !result.hops.is_empty() {
        col = col.child(
            view()
                .w_full()
                .flex_col()
                .children(result.hops.iter().map(|hop| {
                    let hosts = if hop.hosts.is_empty() {
                        "*".to_string()
                    } else {
                        hop.hosts.join(", ")
                    };
                    let rtt = if hop.rtt_ms.is_empty() {
                        nsh_core::t!("common.unknown").to_string()
                    } else {
                        hop.rtt_ms
                            .iter()
                            .map(|value| format!("{value:.2} ms"))
                            .collect::<Vec<_>>()
                            .join(" / ")
                    };
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .py(px(4.0))
                        .border_b_1()
                        .border_color(move || theme().border.opacity(0.4))
                        .child(
                            text(format!("#{}", hop.hop))
                                .w(px(42.0))
                                .flex_none()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text(hosts)
                                .flex_1()
                                .min_w(px(120.0))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text(rtt)
                                .flex_none()
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        )
                })),
        );
    }
    if !result.message.is_empty() {
        col = col.child(
            text(result.message.clone())
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    col
}

// ---------------------------------------------------------------------------
// 系统清理
// ---------------------------------------------------------------------------

fn cleanup_item_label(id: &str) -> String {
    match id {
        "apt_cache" => nsh_core::t!("toolbox.cleanup_item_apt_cache").to_string(),
        "tmp" => nsh_core::t!("toolbox.cleanup_item_tmp").to_string(),
        "var_log" => nsh_core::t!("toolbox.cleanup_item_var_log").to_string(),
        "journal" => nsh_core::t!("toolbox.cleanup_item_journal").to_string(),
        "orphan_packages" => nsh_core::t!("toolbox.cleanup_item_orphan_packages").to_string(),
        other => other.to_string(),
    }
}

fn cleanup_confirm_text(preview: &CleanupPreview, selected: &BTreeSet<String>) -> Option<String> {
    let mut total = 0u64;
    let mut labels: Vec<String> = Vec::new();
    for item in &preview.items {
        if selected.contains(&item.id) {
            total = total.saturating_add(item.bytes);
            labels.push(cleanup_item_label(&item.id));
        }
    }
    if labels.is_empty() {
        return None;
    }
    Some(format!(
        "{}\n{}\n{}",
        nsh_core::t!(
            "toolbox.cleanup_confirm_desc",
            n = labels.len(),
            bytes = fmt_bytes(total)
        ),
        labels
            .iter()
            .map(|label| format!("• {label}"))
            .collect::<Vec<_>>()
            .join("\n"),
        nsh_core::t!("toolbox.cleanup_confirm_warning")
    ))
}

fn cleanup_item_desc(id: &str) -> String {
    match id {
        "apt_cache" => nsh_core::t!("toolbox.cleanup_item_apt_cache_desc").to_string(),
        "tmp" => nsh_core::t!("toolbox.cleanup_item_tmp_desc").to_string(),
        "var_log" => nsh_core::t!("toolbox.cleanup_item_var_log_desc").to_string(),
        "journal" => nsh_core::t!("toolbox.cleanup_item_journal_desc").to_string(),
        "orphan_packages" => nsh_core::t!("toolbox.cleanup_item_orphan_packages_desc").to_string(),
        _ => String::new(),
    }
}

fn cleanup_view(state: ToolboxState, narrow: Memo<bool>) -> View {
    let selected_count = move || state.selected.with(|set| set.len());
    let can_run = move || {
        !state.cleanup_busy.get()
            && !read_only()
            && selected_count() > 0
            && state
                .preview
                .with(|preview| preview.as_ref().is_some_and(|preview| preview.is_root))
    };
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(section_heading(
            "toolbox.cleanup_title",
            "toolbox.cleanup_desc",
        ))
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
                    view()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            text(move || {
                                let total = state
                                    .preview
                                    .with(|preview| preview.as_ref().map(|p| p.total_bytes))
                                    .unwrap_or(0);
                                nsh_core::t!("toolbox.cleanup_total", bytes = fmt_bytes(total))
                                    .to_string()
                            })
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().foreground),
                        )
                        .child(
                            text(move || {
                                nsh_core::t!("toolbox.cleanup_selected", n = selected_count())
                                    .to_string()
                            })
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
                        )
                        .child(when(
                            move || state.preview.with(Option::is_some),
                            move || {
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(status_badge(
                                        move || {
                                            format!(
                                                "{} {}",
                                                nsh_core::t!("toolbox.cleanup_available"),
                                                state.preview.with(|preview| {
                                                    preview.as_ref().map_or(0, |p| {
                                                        p.items
                                                            .iter()
                                                            .filter(|item| item.available)
                                                            .count()
                                                    })
                                                })
                                            )
                                        },
                                        || Tone::Success,
                                    ))
                                    .child(status_badge(
                                        move || {
                                            format!(
                                                "{} {}",
                                                nsh_core::t!("toolbox.cleanup_unavailable"),
                                                state.preview.with(|preview| {
                                                    preview.as_ref().map_or(0, |p| {
                                                        p.items
                                                            .iter()
                                                            .filter(|item| !item.available)
                                                            .count()
                                                    })
                                                })
                                            )
                                        },
                                        || Tone::Muted,
                                    ))
                            },
                        )),
                )
                .child(
                    action_group()
                        .child(button_secondary_state(
                            nsh_core::t!("toolbox.cleanup_refresh"),
                            move || state.preview_loading.get() || state.cleanup_busy.get(),
                            move || state.load_preview(),
                        ))
                        .child(button_secondary_state(
                            nsh_core::t!("toolbox.cleanup_select_all"),
                            move || state.cleanup_busy.get() || state.preview.with(Option::is_none),
                            move || state.select_all(),
                        ))
                        .child(button_secondary_state(
                            nsh_core::t!("toolbox.cleanup_clear"),
                            move || state.cleanup_busy.get() || selected_count() == 0,
                            move || state.clear_selection(),
                        ))
                        .child(button_danger_outline(
                            move || {
                                SharedString::from(if state.cleanup_busy.get() {
                                    nsh_core::t!("toolbox.cleanup_running").to_string()
                                } else {
                                    nsh_core::t!("toolbox.cleanup_run", n = selected_count())
                                        .to_string()
                                })
                            },
                            move || !can_run(),
                            move || state.request_cleanup(),
                        )),
                ),
        )
        .child(dynamic(move || {
            state
                .preview_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .cleanup_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .cleanup_notice
                .get()
                .map(|notice| inline_alert(notice, || Tone::Success).into_element())
        }))
        .child(dynamic(move || {
            state
                .preview
                .with(|preview| preview.as_ref().is_some_and(|preview| !preview.is_root))
                .then(|| {
                    inline_alert(nsh_core::t!("toolbox.cleanup_root_hint"), || Tone::Warning)
                        .into_element()
                })
        }))
        .child(dynamic(move || {
            if state.preview_loading.get() && state.preview.get().is_none() {
                return Some(
                    loading_state(nsh_core::t!("toolbox.cleanup_preview_loading")).into_element(),
                );
            }
            let preview = state.preview.get()?;
            Some(cleanup_list(state, &preview, narrow).into_element())
        }))
        .child(dynamic(move || {
            state
                .cleanup_result
                .get()
                .map(|result| cleanup_result_view(result).into_element())
        }))
}

fn cleanup_list(state: ToolboxState, preview: &CleanupPreview, narrow: Memo<bool>) -> AnyElement {
    data_table(SharedString::from(nsh_core::t!(
        "toolbox.cleanup_table_label"
    )))
    .child(
        table_body().w_full().min_w(px(0.0)).flex_col().children(
            preview
                .items
                .iter()
                .map(|item| cleanup_item_row(state, item, narrow)),
        ),
    )
    .into_element()
}

fn cleanup_item_row(
    state: ToolboxState,
    item: &CleanupEntry,
    narrow: Memo<bool>,
) -> nsh_base::TableRowElement {
    let id = item.id.clone();
    let id_check = id.clone();
    let id_indicator = id.clone();
    let id_opacity = id.clone();
    let id_bg = id.clone();
    let checked = move || state.selected.with(|set| set.contains(&id_check));
    let checked_indicator = move || state.selected.with(|set| set.contains(&id_indicator));
    let checked_opacity = move || state.selected.with(|set| set.contains(&id_opacity));
    let checked_bg = move || state.selected.with(|set| set.contains(&id_bg));
    let available = item.available;
    let disabled = move || !available || state.cleanup_busy.get() || read_only();
    let check = checkbox()
        .w(px(16.0))
        .h(px(16.0))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(move || {
            if checked_indicator() {
                theme().primary
            } else {
                theme().input
            }
        })
        .bg(move || {
            if checked_bg() {
                theme().primary
            } else {
                theme().background
            }
        })
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.45))
        .accessibility_label(cleanup_item_label(&item.id))
        .checked(checked)
        .on_change(move |next: &bool| state.toggle_selected(&id, *next))
        .child(
            text("✓")
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().primary_foreground)
                .opacity(move || if checked_opacity() { 1.0_f32 } else { 0.0_f32 }),
        );
    let info = view()
        .flex_col()
        .gap(px(2.0))
        .child(
            text(cleanup_item_label(&item.id))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(cleanup_item_desc(&item.id))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(if item.error.is_empty() {
                item.detail.clone()
            } else {
                format!("{}：{}", item.detail, item.error)
            })
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        );
    let right = if narrow.get() {
        view()
            .w_full()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                text(fmt_bytes(item.bytes))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .child(
                text(nsh_core::t!("toolbox.cleanup_files", n = item.files))
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            )
            .child(cleanup_availability_badge(available))
    } else {
        view()
            .flex_col()
            .items_end()
            .gap(px(3.0))
            .child(
                text(fmt_bytes(item.bytes))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .child(
                text(nsh_core::t!("toolbox.cleanup_files", n = item.files))
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            )
            .child(cleanup_availability_badge(available))
    };
    let base = data_row().gap(px(8.0)).px(px(12.0)).py(px(10.0));
    let row = if narrow.get() {
        base.flex_col().items_start()
    } else {
        base.items_center()
    };
    row.child(check)
        .child(table_cell().flex_1().min_w(px(200.0)).child(info))
        .child(table_cell().child(right))
}

fn cleanup_availability_badge(available: bool) -> View {
    status_badge(
        if available {
            nsh_core::t!("toolbox.cleanup_available").to_string()
        } else {
            nsh_core::t!("toolbox.cleanup_unavailable").to_string()
        },
        move || {
            if available {
                Tone::Success
            } else {
                Tone::Muted
            }
        },
    )
}

fn cleanup_result_view(result: CleanupRunResult) -> View {
    let ok = result.ok;
    card()
        .w_full()
        .gap(px(8.0))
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
                    text(nsh_core::t!("toolbox.cleanup_result_title"))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(
                    if ok {
                        nsh_core::t!("toolbox.cleanup_result_ok").to_string()
                    } else {
                        nsh_core::t!("toolbox.cleanup_result_failed").to_string()
                    },
                    move || if ok { Tone::Success } else { Tone::Danger },
                )),
        )
        .child(
            text(nsh_core::t!(
                "toolbox.cleanup_result_freed",
                bytes = fmt_bytes(result.total_freed_bytes)
            ))
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .w_full()
                .flex_col()
                .children(result.results.iter().map(|item| {
                    let item_ok = item.ok;
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .py(px(4.0))
                        .child(
                            text(cleanup_item_label(&item.id))
                                .w(px(110.0))
                                .flex_none()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().foreground),
                        )
                        .child(status_badge(
                            if item_ok {
                                nsh_core::t!("toolbox.cleanup_result_ok").to_string()
                            } else {
                                nsh_core::t!("toolbox.cleanup_result_failed").to_string()
                            },
                            move || if item_ok { Tone::Success } else { Tone::Danger },
                        ))
                        .child(
                            text(nsh_core::t!(
                                "toolbox.cleanup_result_freed",
                                bytes = fmt_bytes(item.freed_bytes)
                            ))
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            text(item.message.clone())
                                .flex_1()
                                .min_w(px(120.0))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        )
                })),
        )
}

// ---------------------------------------------------------------------------
// Supervisor
// ---------------------------------------------------------------------------

fn program_state_label(state: &str) -> String {
    match state.to_ascii_uppercase().as_str() {
        "RUNNING" => nsh_core::t!("toolbox.supervisor_state_running").to_string(),
        "STOPPED" => nsh_core::t!("toolbox.supervisor_state_stopped").to_string(),
        "STARTING" => nsh_core::t!("toolbox.supervisor_state_starting").to_string(),
        "STOPPING" => nsh_core::t!("toolbox.supervisor_state_stopping").to_string(),
        "BACKOFF" => nsh_core::t!("toolbox.supervisor_state_backoff").to_string(),
        "EXITED" => nsh_core::t!("toolbox.supervisor_state_exited").to_string(),
        "FATAL" => nsh_core::t!("toolbox.supervisor_state_fatal").to_string(),
        _ => nsh_core::t!("toolbox.supervisor_state_unknown").to_string(),
    }
}

fn program_state_tone(state: &str) -> Tone {
    match state.to_ascii_uppercase().as_str() {
        "RUNNING" => Tone::Success,
        "STARTING" | "STOPPING" | "BACKOFF" => Tone::Warning,
        "FATAL" | "STOPPED" | "EXITED" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn supervisor_confirm_text(name: &str, action: &str) -> String {
    format!(
        "{}\n{}",
        nsh_core::t!(
            "toolbox.supervisor_confirm_desc",
            action = action_label(action),
            name = name
        ),
        nsh_core::t!("toolbox.supervisor_confirm_warning")
    )
}

fn action_label(action: &str) -> String {
    match action {
        "start" => nsh_core::t!("toolbox.supervisor_start").to_string(),
        "stop" => nsh_core::t!("toolbox.supervisor_stop").to_string(),
        "restart" => nsh_core::t!("toolbox.supervisor_restart").to_string(),
        other => other.to_string(),
    }
}

fn supervisor_view(state: ToolboxState, narrow: Memo<bool>) -> View {
    let status = state.status.get();
    let loading = state.sup_loading.get();
    let mut col = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(section_heading(
            "toolbox.supervisor_title",
            "toolbox.supervisor_desc",
        ))
        .child(action_group().child(button_secondary_state(
            nsh_core::t!("toolbox.supervisor_refresh"),
            move || state.sup_loading.get() || state.sup_busy.get(),
            move || state.load_supervisor(),
        )))
        .child(dynamic(move || {
            state
                .sup_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .sup_notice
                .get()
                .map(|notice| inline_alert(notice, || Tone::Success).into_element())
        }));
    if loading && status.is_none() {
        return col.child(loading_state(nsh_core::t!("toolbox.supervisor_loading")));
    }
    let Some(status) = status else {
        return col.child(empty_state(
            nsh_core::t!("toolbox.supervisor_not_installed"),
            Some(nsh_core::t!("toolbox.supervisor_install_desc").to_string()),
            None,
        ));
    };
    col = col.child(supervisor_status_card(status.clone()));
    if !status.installed {
        if let Some(plan) = status.install_plan.clone() {
            col = col.child(install_plan_card(state, plan));
        }
        return col;
    }
    col.child(supervisor_programs_card(state, narrow))
}

fn supervisor_status_card(status: SupervisorStatus) -> View {
    let installed = status.installed;
    let active = status.service_active;
    let mut badges = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(status_badge(
            if installed {
                nsh_core::t!("toolbox.supervisor_installed").to_string()
            } else {
                nsh_core::t!("toolbox.supervisor_not_installed").to_string()
            },
            move || {
                if installed {
                    Tone::Success
                } else {
                    Tone::Warning
                }
            },
        ));
    if installed {
        badges = badges.child(status_badge(
            if active {
                nsh_core::t!("toolbox.supervisor_service_active").to_string()
            } else {
                nsh_core::t!("toolbox.supervisor_service_inactive").to_string()
            },
            move || if active { Tone::Success } else { Tone::Danger },
        ));
    }
    let raw_service_state = status.service_state.trim().to_ascii_lowercase();
    let (service_state_label, service_state_tone) = match raw_service_state.as_str() {
        "" | "unknown" => (
            nsh_core::t!("toolbox.supervisor_state_unknown").to_string(),
            Tone::Muted,
        ),
        "active" => (
            nsh_core::t!("toolbox.supervisor_service_active").to_string(),
            Tone::Success,
        ),
        "inactive" => (
            nsh_core::t!("toolbox.supervisor_service_inactive").to_string(),
            Tone::Danger,
        ),
        "failed" | "dead" => (
            nsh_core::t!("toolbox.supervisor_state_fatal").to_string(),
            Tone::Danger,
        ),
        other => (other.to_string(), Tone::Info),
    };
    let mut col = card().w_full().gap(px(8.0)).child(badges).child(
        text(if status.message.is_empty() {
            nsh_core::t!("common.unknown").to_string()
        } else {
            status.message.clone()
        })
        .text_size(px(12.0))
        .text_color(move || theme().muted_foreground),
    );
    if !status.version.is_empty() {
        col = col.child(kv_row(
            nsh_core::t!("toolbox.supervisor_version").to_string(),
            status.version.clone(),
        ));
    }
    col.child(kv_badge_row(
        nsh_core::t!("toolbox.supervisor_service_state").to_string(),
        status_badge(service_state_label, move || service_state_tone),
    ))
    .child(kv_row(
        nsh_core::t!("toolbox.supervisorctl_path").to_string(),
        if status.supervisorctl.is_empty() {
            nsh_core::t!("common.unknown").to_string()
        } else {
            status.supervisorctl.clone()
        },
    ))
}

fn install_plan_card(state: ToolboxState, plan: InstallPlan) -> View {
    let create_state = state;
    let open_state = state;
    let plan_for_create = plan.clone();
    card()
        .w_full()
        .gap(px(8.0))
        .child(section_heading(
            "toolbox.supervisor_install_title",
            "toolbox.supervisor_install_desc",
        ))
        .child(inline_alert(plan.hint.clone(), || Tone::Warning))
        .child(
            text(nsh_core::t!("toolbox.supervisor_install_plan"))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(plan.steps.join("  →  "))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            action_group()
                .child(button_secondary_state(
                    nsh_core::t!("toolbox.supervisor_create_plan"),
                    move || state.sup_busy.get() || read_only() || !plan_for_create.available,
                    move || create_state.create_install_plan(plan_for_create.clone()),
                ))
                .child(button_primary_state(
                    nsh_core::t!("toolbox.supervisor_open_apps"),
                    || false,
                    move || open_state.goto_apps(),
                )),
        )
}

fn supervisor_programs_card(state: ToolboxState, narrow: Memo<bool>) -> View {
    let programs = state.programs.get();
    let message = state.programs_message.get();
    let running = programs
        .iter()
        .filter(|program| program.state.eq_ignore_ascii_case("RUNNING"))
        .count();
    let abnormal = programs
        .iter()
        .filter(|program| {
            matches!(
                program.state.to_ascii_uppercase().as_str(),
                "FATAL" | "EXITED" | "BACKOFF"
            )
        })
        .count();
    let mut header = view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(
            text(nsh_core::t!("toolbox.supervisor_programs"))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        );
    if !programs.is_empty() {
        header = header
            .child(status_badge(
                format!(
                    "{} {}",
                    nsh_core::t!("toolbox.supervisor_state_running"),
                    running
                ),
                move || {
                    if running > 0 {
                        Tone::Success
                    } else {
                        Tone::Muted
                    }
                },
            ))
            .child(status_badge(
                format!("{} {}", nsh_core::t!("system2_abnormal"), abnormal),
                move || {
                    if abnormal > 0 {
                        Tone::Danger
                    } else {
                        Tone::Muted
                    }
                },
            ));
    }
    let mut col = card().w_full().gap(px(8.0)).child(header);
    if let Some(message) = message {
        col = col.child(inline_alert(message, || Tone::Warning));
    }
    if programs.is_empty() {
        col = col.child(empty_state(
            nsh_core::t!("toolbox.supervisor_programs_empty"),
            Some(nsh_core::t!("system3_toolbox_programs_empty").to_string()),
            None,
        ));
    } else {
        col = col.child(
            data_table(SharedString::from(nsh_core::t!(
                "toolbox.supervisor_programs_table_label"
            )))
            .child(
                table_body().w_full().min_w(px(0.0)).flex_col().children(
                    programs
                        .iter()
                        .map(|program| program_row(state, program, narrow)),
                ),
            ),
        );
    }
    col
}

fn program_row(
    state: ToolboxState,
    program: &SupervisorProgram,
    narrow: Memo<bool>,
) -> nsh_base::TableRowElement {
    let state_label = program_state_label(&program.state);
    let tone = program_state_tone(&program.state);
    let upper = program.state.to_ascii_uppercase();
    let can_start = upper != "RUNNING" && upper != "STARTING";
    let can_stop = matches!(
        upper.as_str(),
        "RUNNING" | "STARTING" | "BACKOFF" | "STOPPING"
    );
    let name_start = program.name.clone();
    let name_stop = program.name.clone();
    let name_restart = program.name.clone();
    let base = data_row().gap(px(8.0)).px(px(12.0)).py(px(10.0));
    let row = if narrow.get() {
        base.flex_col().items_start()
    } else {
        base.items_center()
    };
    row.child(
        table_cell()
            .flex_1()
            .min_w(px(160.0))
            .flex_col()
            .gap(px(2.0))
            .child(
                text(program.name.clone())
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .child(
                text(if program.detail.is_empty() {
                    nsh_core::t!("common.unknown").to_string()
                } else {
                    program.detail.clone()
                })
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
            ),
    )
    .child(table_cell().child(status_badge(state_label, move || tone)))
    .child(
        table_cell().child(
            action_group()
                .child(button_secondary_state(
                    nsh_core::t!("toolbox.supervisor_start"),
                    move || state.sup_busy.get() || read_only() || !can_start,
                    move || state.run_program_action(name_start.clone(), "start"),
                ))
                .child(button_secondary_state(
                    nsh_core::t!("toolbox.supervisor_stop"),
                    move || state.sup_busy.get() || read_only() || !can_stop,
                    move || state.run_program_action(name_stop.clone(), "stop"),
                ))
                .child(button_secondary_state(
                    nsh_core::t!("toolbox.supervisor_restart"),
                    move || state.sup_busy.get() || read_only(),
                    move || state.run_program_action(name_restart.clone(), "restart"),
                )),
        ),
    )
}

fn system_view(state: ToolboxState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(section_heading(
            "toolbox.system_title",
            "toolbox.system_desc",
        ))
        .child(hosts_card(state))
        .child(swap_card(state))
}

fn hosts_card(state: ToolboxState) -> View {
    let disabled = move || state.hosts_busy.get() || read_only();
    let entries_count = move || {
        state
            .hosts
            .with(|data| data.as_ref().map(|d| d.entries.len()).unwrap_or(0))
    };
    card()
        .w_full()
        .gap(px(10.0))
        .child(section_heading("toolbox.hosts_title", "toolbox.hosts_desc"))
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
                    text(move || {
                        state
                            .hosts
                            .with(|data| data.as_ref().map(|d| d.path.clone()).unwrap_or_default())
                    })
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(status_badge(
                    move || nsh_core::t!("toolbox.hosts_entries", n = entries_count()).to_string(),
                    move || {
                        if entries_count() > 0 {
                            Tone::Info
                        } else {
                            Tone::Muted
                        }
                    },
                )),
        )
        .child(
            text_field(
                nsh_core::t!("toolbox.hosts_placeholder").to_string(),
                state.hosts_content,
                move |value| state.hosts_content.set(value),
            )
            .multiline(true)
            .h(px(180.0)),
        )
        .child(
            action_group()
                .child(button_secondary_state(
                    nsh_core::t!("toolbox.hosts_refresh"),
                    move || state.hosts_loading.get() || state.hosts_busy.get(),
                    move || state.load_hosts(),
                ))
                .child(button_primary_state(
                    move || {
                        SharedString::from(if state.hosts_busy.get() {
                            nsh_core::t!("common.saving").to_string()
                        } else {
                            nsh_core::t!("toolbox.hosts_save").to_string()
                        })
                    },
                    disabled,
                    move || state.save_hosts(),
                )),
        )
        .child(dynamic(move || {
            state
                .hosts_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .hosts_notice
                .get()
                .map(|notice| inline_alert(notice, || Tone::Success).into_element())
        }))
        .child(dynamic(move || {
            let entries = state
                .hosts
                .with(|data| data.as_ref().map(|d| d.entries.clone()).unwrap_or_default());
            Some(hosts_entries_view(&entries).into_element())
        }))
}

/// 原生表格容器：
/// `table()` / `table_header()` / `table_body()` 提供表格语义，描边与底色沿用主题。
fn data_table(label: SharedString) -> nsh_base::TableElement {
    table()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden()
        .accessibility_label(label)
}

/// 原生表格数据行：行语义由 `table_row()` 提供，这里补齐行高与悬停底色。
fn data_row() -> nsh_base::TableRowElement {
    table_row()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(44.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
}

fn hosts_entries_view(entries: &[HostsEntry]) -> AnyElement {
    if entries.is_empty() {
        return empty_state(
            nsh_core::t!("toolbox.hosts_empty"),
            Some(nsh_core::t!("system3_toolbox_hosts_empty").to_string()),
            None,
        )
        .into_element();
    }
    data_table(SharedString::from(nsh_core::t!(
        "toolbox.hosts_entries_label"
    )))
    .child(
        table_header().w_full().min_w(px(0.0)).flex_col().child(
            table_row()
                .w_full()
                .min_w(px(0.0))
                .h(px(34.0))
                .flex_none()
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
                        .child(th(nsh_core::t!("toolbox.hosts_col_ip"))),
                )
                .child(
                    table_head()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(th(nsh_core::t!("toolbox.hosts_col_names"))),
                )
                .child(
                    table_head()
                        .w(px(160.0))
                        .flex_none()
                        .child(th(nsh_core::t!("toolbox.hosts_col_comment"))),
                ),
        ),
    )
    .child(
        table_body()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .children(entries.iter().map(|entry| {
                let ip = entry.ip.clone();
                let names = entry.hosts.join(" ");
                let comment = entry.comment.clone();
                data_row()
                    .child(
                        table_cell().w(px(140.0)).flex_none().child(
                            text(ip.clone())
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.0))
                                .font_family(crate::ui::mono_font)
                                .text_color(move || theme().foreground)
                                .tooltip(text_tooltip(ip.clone())),
                        ),
                    )
                    .child(
                        table_cell().flex_1().min_w(px(0.0)).child(
                            text(names.clone())
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground)
                                .tooltip(text_tooltip(names.clone())),
                        ),
                    )
                    .child(
                        table_cell().w(px(160.0)).flex_none().child(
                            text(comment.clone())
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground)
                                .tooltip(text_tooltip(comment.clone())),
                        ),
                    )
            })),
    )
    .into_element()
}

fn swap_card(state: ToolboxState) -> View {
    let create_disabled = move || {
        state.swap_busy.get()
            || read_only()
            || state.swap.with(|data| {
                !data
                    .as_ref()
                    .is_some_and(|swap| swap.tools_available && !swap.managed_active)
            })
    };
    let remove_disabled = move || state.swap_busy.get() || read_only();
    let sizes: &[(u32, &'static str)] = &[
        (512, "toolbox.swap_chip_512"),
        (1024, "toolbox.swap_chip_1024"),
        (2048, "toolbox.swap_chip_2048"),
        (4096, "toolbox.swap_chip_4096"),
    ];
    let mut size_picks = toggle_group()
        .axis(nsh_core::geometry::Axis::Horizontal)
        .accessibility_label(nsh_core::t!("toolbox.swap_size"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0));
    for &(size, label_key) in sizes {
        let label = nsh_core::t!(label_key).to_string();
        let active = move || state.swap_size.with(|raw| *raw == Some(f64::from(size)));
        size_picks = size_picks.child(
            toggle()
                .pressed(active)
                .accessibility_label(label.clone())
                .h(px(26.0))
                .px(px(10.0))
                .flex_row()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .border_1()
                .border_color(move || {
                    if active() {
                        theme().primary
                    } else {
                        theme().border
                    }
                })
                .bg(move || {
                    if active() {
                        theme().primary
                    } else {
                        theme().background
                    }
                })
                .on_change(move |_: &bool| state.swap_size.set(Some(f64::from(size))))
                .child(
                    text(label)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if active() {
                                theme().primary_foreground
                            } else {
                                theme().foreground
                            }
                        }),
                ),
        );
    }
    card()
        .w_full()
        .gap(px(10.0))
        .child(section_heading("toolbox.swap_title", "toolbox.swap_desc"))
        .child(dynamic(move || {
            let swap = state.swap.get().unwrap_or_default();
            let managed_active = swap.managed_active;
            let mut block = view().w_full().flex_col().gap(px(8.0)).child(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(2.0))
                    .child(kv_row(
                        nsh_core::t!("toolbox.swap_total").to_string(),
                        fmt_bytes(swap.total_bytes),
                    ))
                    .child(kv_row(
                        nsh_core::t!("toolbox.swap_used").to_string(),
                        fmt_bytes(swap.used_bytes),
                    ))
                    .child(kv_row(
                        nsh_core::t!("toolbox.swap_free").to_string(),
                        fmt_bytes(swap.free_bytes),
                    ))
                    .child(kv_row(
                        nsh_core::t!("toolbox.swap_managed_path").to_string(),
                        swap.managed_path.clone(),
                    ))
                    .child(status_badge(
                        if managed_active {
                            nsh_core::t!("toolbox.swap_managed_active").to_string()
                        } else {
                            nsh_core::t!("toolbox.swap_managed_inactive").to_string()
                        },
                        move || {
                            if managed_active {
                                Tone::Success
                            } else {
                                Tone::Muted
                            }
                        },
                    )),
            );
            if !swap.tools_available {
                block = block.child(inline_alert(
                    nsh_core::t!("toolbox.swap_tools_missing_hint"),
                    || Tone::Warning,
                ));
            }
            block.child(swap_devices_view(&swap.devices)).into_element()
        }))
        .child(
            view()
                .w_full()
                .flex_col()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("toolbox.swap_create_desc"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(size_picks)
                .child(form_grid().child(form_cell(number_field(
                    nsh_core::t!("toolbox.swap_size").to_string(),
                    state.swap_size,
                    move || state.swap_busy.get() || read_only(),
                    Some(nsh_core::t!("toolbox.swap_size_hint").to_string()),
                ))))
                .child(
                    action_group()
                        .child(button_secondary_state(
                            nsh_core::t!("toolbox.swap_refresh"),
                            move || state.swap_loading.get() || state.swap_busy.get(),
                            move || state.load_swap(),
                        ))
                        .child(button_primary_state(
                            move || {
                                SharedString::from(if state.swap_busy.get() {
                                    nsh_core::t!("toolbox.swap_creating").to_string()
                                } else {
                                    nsh_core::t!("toolbox.swap_create").to_string()
                                })
                            },
                            create_disabled,
                            move || state.create_swap(),
                        ))
                        .child(dynamic(move || {
                            state
                                .swap
                                .with(|s| s.as_ref().is_some_and(|s| s.managed_active))
                                .then(|| {
                                    button_danger_outline(
                                        nsh_core::t!("toolbox.swap_remove"),
                                        remove_disabled,
                                        move || state.request_remove_swap(),
                                    )
                                    .into_element()
                                })
                        })),
                ),
        )
        .child(dynamic(move || {
            state
                .swap_error
                .get()
                .map(|error| error_state(error).into_element())
        }))
        .child(dynamic(move || {
            state
                .swap_notice
                .get()
                .map(|notice| inline_alert(notice, || Tone::Success).into_element())
        }))
}

fn swap_remove_confirm_text(path: &str) -> String {
    format!(
        "{}\n{}",
        nsh_core::t!("toolbox.swap_confirm_desc", path = path),
        nsh_core::t!("toolbox.swap_confirm_warning")
    )
}

fn swap_devices_view(devices: &[SwapDevice]) -> AnyElement {
    if devices.is_empty() {
        return empty_state(
            nsh_core::t!("toolbox.swap_devices_empty"),
            Some(nsh_core::t!("system3_toolbox_swap_empty").to_string()),
            None,
        )
        .into_element();
    }
    data_table(SharedString::from(nsh_core::t!(
        "toolbox.swap_devices_label"
    )))
    .child(
        table_header().w_full().min_w(px(0.0)).flex_col().child(
            table_row()
                .w_full()
                .min_w(px(0.0))
                .h(px(34.0))
                .flex_none()
                .items_center()
                .gap(px(12.0))
                .px(px(12.0))
                .border_b_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .child(
                    table_head()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(th(nsh_core::t!("toolbox.swap_col_path"))),
                )
                .child(
                    table_head()
                        .w(px(90.0))
                        .flex_none()
                        .child(th(nsh_core::t!("toolbox.swap_col_kind"))),
                )
                .child(
                    table_head()
                        .w(px(100.0))
                        .flex_none()
                        .child(th(nsh_core::t!("toolbox.swap_col_size"))),
                )
                .child(
                    table_head()
                        .w(px(100.0))
                        .flex_none()
                        .child(th(nsh_core::t!("toolbox.swap_col_used"))),
                )
                .child(
                    table_head()
                        .w(px(70.0))
                        .flex_none()
                        .child(th(nsh_core::t!("toolbox.swap_col_priority"))),
                ),
        ),
    )
    .child(
        table_body()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .children(devices.iter().map(|device| {
                let path = device.path.clone();
                let kind = device.kind.clone();
                let size = fmt_bytes(device.size_bytes);
                let used = fmt_bytes(device.used_bytes);
                let priority = device.priority.to_string();
                data_row()
                    .child(
                        table_cell().flex_1().min_w(px(0.0)).child(
                            text(path.clone())
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.0))
                                .font_family(crate::ui::mono_font)
                                .text_color(move || theme().foreground)
                                .tooltip(text_tooltip(path.clone())),
                        ),
                    )
                    .child(
                        table_cell()
                            .w(px(90.0))
                            .flex_none()
                            .child(status_badge(kind, || Tone::Info)),
                    )
                    .child(table_cell().w(px(100.0)).flex_none().child(td(size)))
                    .child(table_cell().w(px(100.0)).flex_none().child(td(used)))
                    .child(
                        table_cell()
                            .w(px(70.0))
                            .flex_none()
                            .child(td_muted(priority)),
                    )
            })),
    )
    .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Command, Core, MountItem, element::Root, platform::Os};

    fn has(items: &[MountItem], needle: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(needle)))
    }

    fn press_text(core: &mut Core<ApproxTextEngine>, items: &[MountItem], needle: &str) {
        let mut node = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.contains(needle) => Some(*id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text {needle}"));
        while !core.listens(node, EventKind::Press) {
            node = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("text {needle} has no pressable ancestor"));
        }
        core.component_event(node, EventKind::Press, &EventPayload::None);
    }

    /// 危险操作由原生确认弹窗承接：在提交批次里找它发出的弹窗请求。
    fn confirm_dialog(items: &[MountItem]) -> nsh_core::AlertDialogRequest {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Command {
                    command: Command::Dialog(request),
                    ..
                } => Some((**request).clone()),
                _ => None,
            })
            .expect("native confirm dialog")
    }

    #[test]
    fn validates_hosts_and_domains() {
        assert!(valid_host("example.com"));
        assert!(valid_host("127.0.0.1"));
        assert!(valid_host("::1"));
        assert!(!valid_host("example.com;id"));
        assert!(!valid_host("-bad.example.com"));
        assert!(!valid_host(""));
        assert!(valid_domain("example.com"));
        assert!(!valid_domain("127.0.0.1"));
        assert!(!valid_domain("bad domain"));
    }

    #[component]
    fn NetworkSurface() -> impl IntoElement {
        let state = ToolboxState::new();
        state.port_result.set(Some(PortResult {
            host: "127.0.0.1".into(),
            port: 443,
            reachable: true,
            resolved_address: "127.0.0.1".into(),
            latency_ms: 1.25,
            timeout: 3,
            message: "TCP 连接成功".into(),
            checked_at: 1,
        }));
        state.dns_result.set(Some(DnsResult {
            domain: "example.com".into(),
            resolved: true,
            a: vec!["93.184.216.34".into()],
            aaaa: vec!["2606:2800:220:1:248:1893:25c8:1946".into()],
            cname: vec!["alias.example.com".into()],
            txt: vec!["v=spf1 -all".into()],
            errors: Vec::new(),
            server: "1.1.1.1:53".into(),
            elapsed_ms: 5.0,
            checked_at: 1,
        }));
        state.trace_result.set(Some(TraceResult {
            target: "example.com".into(),
            available: true,
            timed_out: false,
            max_hops: 30,
            hops: vec![TraceHop {
                hop: 1,
                hosts: vec!["192.0.2.1".into()],
                rtt_ms: vec![1.5],
                raw: String::new(),
            }],
            message: String::new(),
            checked_at: 1,
        }));
        page_view(state)
    }

    #[test]
    fn rendered_network_tab_shows_detection_results() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<NetworkSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "toolbox.tab_network"));
        assert!(has(&mounted, "toolbox.port_title"));
        assert!(has(&mounted, "toolbox.dns_title"));
        assert!(has(&mounted, "toolbox.trace_title"));
        assert!(has(&mounted, "93.184.216.34"));
        assert!(has(&mounted, "v=spf1 -all"));
        assert!(has(&mounted, "192.0.2.1"));
        assert!(has(&mounted, "127.0.0.1"));
    }

    #[component]
    pub(super) fn CleanupSurface() -> impl IntoElement {
        let state = ToolboxState::new();
        state.tab.set(ToolboxTab::Cleanup);
        state.preview.set(Some(CleanupPreview {
            items: vec![
                CleanupEntry {
                    id: "apt_cache".into(),
                    bytes: 2048,
                    files: 1,
                    available: true,
                    requires_root: true,
                    detail: "/var/cache/apt/archives".into(),
                    error: String::new(),
                },
                CleanupEntry {
                    id: "tmp".into(),
                    bytes: 1024,
                    files: 2,
                    available: false,
                    requires_root: true,
                    detail: "/tmp".into(),
                    error: "不可用".into(),
                },
            ],
            total_bytes: 3072,
            is_root: true,
            generated_at: 1,
        }));
        state
            .selected
            .set(["apt_cache".to_string()].into_iter().collect());
        state.selection_touched.set(true);
        page_view(state)
    }

    #[test]
    fn rendered_cleanup_tab_lists_items_and_opens_confirm_dialog() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<CleanupSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "toolbox.cleanup_title"));
        assert!(has(&mounted, "toolbox.cleanup_item_apt_cache"));
        assert!(has(&mounted, "toolbox.cleanup_item_tmp"));
        assert!(has(&mounted, "2.0 KB"));
        press_text(&mut core, &mounted, "toolbox.cleanup_run");
        let changes = core.commit().unwrap().items;
        let dialog = confirm_dialog(&changes);
        let title = "toolbox.cleanup_confirm_title";
        assert!(
            dialog
                .title
                .as_deref()
                .is_some_and(|text| text.ends_with(title))
        );
        let message = dialog.message.unwrap_or_default();
        assert!(message.contains("toolbox.cleanup_confirm_desc"));
        assert!(message.contains("toolbox.cleanup_item_apt_cache"));
        assert!(message.contains("toolbox.cleanup_confirm_warning"));
        let confirm = "toolbox.cleanup_confirm_btn";
        assert!(
            dialog
                .buttons
                .iter()
                .any(|button| button.text.ends_with(confirm))
        );
    }

    #[component]
    fn SupervisorSurface() -> impl IntoElement {
        let state = ToolboxState::new();
        state.tab.set(ToolboxTab::Supervisor);
        state.status.set(Some(SupervisorStatus {
            installed: false,
            version: String::new(),
            service_active: false,
            service_state: "unknown".into(),
            supervisorctl: String::new(),
            message: "未检测到 supervisorctl，请先安装 Supervisor".into(),
            install_plan: Some(InstallPlan {
                app_id: "sys.supervisor".into(),
                action: "install".into(),
                available: true,
                steps: vec![
                    "apt-get update".into(),
                    "apt-get install -y supervisor".into(),
                ],
                hint: "请安装 Supervisor".into(),
            }),
        }));
        page_view(state)
    }

    #[test]
    fn rendered_supervisor_tab_shows_install_plan_when_missing() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<SupervisorSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "toolbox.supervisor_install_title"));
        assert!(has(&mounted, "apt-get install -y supervisor"));
        assert!(has(&mounted, "toolbox.supervisor_create_plan"));
    }

    #[component]
    pub(super) fn ProgramsSurface() -> impl IntoElement {
        let state = ToolboxState::new();
        state.tab.set(ToolboxTab::Supervisor);
        state.status.set(Some(SupervisorStatus {
            installed: true,
            version: "4.2.5".into(),
            service_active: true,
            service_state: "active".into(),
            supervisorctl: "/usr/bin/supervisorctl".into(),
            message: "Supervisor 已安装并运行中".into(),
            install_plan: None,
        }));
        state.programs.set(vec![
            SupervisorProgram {
                name: "web".into(),
                state: "RUNNING".into(),
                detail: "pid 100, uptime 0:10:00".into(),
            },
            SupervisorProgram {
                name: "worker".into(),
                state: "STOPPED".into(),
                detail: "Not started".into(),
            },
        ]);
        page_view(state)
    }

    #[test]
    fn rendered_supervisor_programs_show_states_and_actions() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<ProgramsSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "web"));
        assert!(has(&mounted, "worker"));
        assert!(has(&mounted, "4.2.5"));
        assert!(has(&mounted, "toolbox.supervisor_start"));
        assert!(has(&mounted, "toolbox.supervisor_stop"));
        assert!(has(&mounted, "toolbox.supervisor_restart"));
        press_text(&mut core, &mounted, "toolbox.supervisor_stop");
        let changes = core.commit().unwrap().items;
        let dialog = confirm_dialog(&changes);
        let title = "toolbox.supervisor_confirm_title";
        assert!(
            dialog
                .title
                .as_deref()
                .is_some_and(|text| text.ends_with(title))
        );
        let message = dialog.message.unwrap_or_default();
        assert!(message.contains("toolbox.supervisor_confirm_desc"));
        assert!(message.contains("toolbox.supervisor_confirm_warning"));
        let confirm = "toolbox.supervisor_confirm_btn";
        assert!(
            dialog
                .buttons
                .iter()
                .any(|button| button.text.ends_with(confirm))
        );
    }

    #[component]
    pub(super) fn SystemSurface() -> impl IntoElement {
        let state = ToolboxState::new();
        state.tab.set(ToolboxTab::System);
        state.hosts.set(Some(HostsData {
            path: "/etc/hosts".into(),
            content: "127.0.0.1 localhost # loopback\n".into(),
            entries: vec![HostsEntry {
                ip: "127.0.0.1".into(),
                hosts: vec!["localhost".into()],
                comment: "loopback".into(),
            }],
            size_bytes: 32,
        }));
        state
            .hosts_content
            .set("127.0.0.1 localhost # loopback\n".to_string());
        state.swap.set(Some(SwapStatus {
            total_bytes: 2 * 1024 * 1024 * 1024,
            used_bytes: 100 * 1024 * 1024,
            free_bytes: 2 * 1024 * 1024 * 1024 - 100 * 1024 * 1024,
            managed_path: "/swapfile".into(),
            managed_active: true,
            tools_available: true,
            devices: vec![
                SwapDevice {
                    path: "/dev/sdc".into(),
                    kind: "partition".into(),
                    size_bytes: 2 * 1024 * 1024 * 1024,
                    used_bytes: 100 * 1024 * 1024,
                    priority: -2,
                },
                SwapDevice {
                    path: "/swapfile".into(),
                    kind: "file".into(),
                    size_bytes: 512 * 1024 * 1024,
                    used_bytes: 0,
                    priority: -3,
                },
            ],
        }));
        page_view(state)
    }

    #[test]
    fn rendered_system_tab_shows_hosts_swap_and_opens_remove_confirm() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<SystemSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "toolbox.tab_system"));
        assert!(has(&mounted, "toolbox.hosts_title"));
        assert!(has(&mounted, "/etc/hosts"));
        assert!(has(&mounted, "127.0.0.1"));
        assert!(has(&mounted, "loopback"));
        assert!(has(&mounted, "toolbox.hosts_save"));
        assert!(has(&mounted, "toolbox.swap_title"));
        assert!(has(&mounted, "/swapfile"));
        assert!(has(&mounted, "/dev/sdc"));
        assert!(has(&mounted, "2.0 GB"));
        assert!(has(&mounted, "toolbox.swap_chip_512"));
        assert!(has(&mounted, "toolbox.swap_create"));
        assert!(has(&mounted, "toolbox.swap_remove"));
        press_text(&mut core, &mounted, "toolbox.swap_remove");
        let changes = core.commit().unwrap().items;
        let dialog = confirm_dialog(&changes);
        let title = "toolbox.swap_confirm_title";
        assert!(
            dialog
                .title
                .as_deref()
                .is_some_and(|text| text.ends_with(title))
        );
        let message = dialog.message.unwrap_or_default();
        assert!(message.contains("toolbox.swap_confirm_desc"));
        assert!(message.contains("toolbox.swap_confirm_warning"));
        let confirm = "toolbox.swap_confirm_btn";
        assert!(
            dialog
                .buttons
                .iter()
                .any(|button| button.text.ends_with(confirm))
        );
    }

    #[test]
    fn selection_sync_only_keeps_available_items() {
        crate::with_page_owner(|| {
            let state = ToolboxState::new();
            let preview = CleanupPreview {
                items: vec![
                    CleanupEntry {
                        id: "apt_cache".into(),
                        available: true,
                        ..Default::default()
                    },
                    CleanupEntry {
                        id: "tmp".into(),
                        available: false,
                        ..Default::default()
                    },
                ],
                total_bytes: 0,
                is_root: true,
                generated_at: 0,
            };
            state.sync_selection(&preview);
            assert_eq!(
                state
                    .selected
                    .get_untracked()
                    .into_iter()
                    .collect::<Vec<_>>(),
                vec!["apt_cache".to_string()]
            );
            state.toggle_selected("apt_cache", false);
            assert!(state.selected.get_untracked().is_empty());
        });
    }
}

#[cfg(test)]
mod narrow_tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    fn has(items: &[MountItem], needle: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(needle)))
    }

    #[test]
    fn cleanup_and_supervisor_render_at_narrow_width() {
        let size = Size::new(Points(430.0), Points(900.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<super::tests::CleanupSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "toolbox.cleanup_title"));
        assert!(has(&mounted, "toolbox.cleanup_item_apt_cache"));

        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<super::tests::ProgramsSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "web"));
        assert!(has(&mounted, "toolbox.supervisor_start"));

        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<super::tests::SystemSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has(&mounted, "toolbox.hosts_title"));
        assert!(has(&mounted, "toolbox.swap_title"));
        assert!(has(&mounted, "toolbox.swap_remove"));
    }
}
