//! zaook 面板前端（纯 Rust · NSH 0.12.0 · Web 后端）
//!
//! 阶段 2：账号、安全与引导 —— 首次启动引导、登录/登出、修改密码、
//! 活跃会话与审计日志；鉴权态经 `/api/v1/auth/status` 恢复。

mod agents_ui;
mod app_icons;
mod approvals_ui;
mod apps_ui;
mod auth_pages;
mod backup_ui;
mod bot_ui;
mod certificate_ui;
mod channels_ui;
mod command_ui;
mod connections_ui;
mod connectors_ui;
mod cron_ui;
mod database_ui;
mod desktop_ui;
mod docker_ui;
mod events_ui;
mod files_ui;
mod firewall_ui;
mod ftp_ui;
mod health_ui;
mod hub_ui;
mod icons;
mod interaction;
mod logs_ui;
mod mail_ui;
mod modules_ui;
mod monitor;
mod network_ui;
mod ops_ui;
mod pages;
mod process_ui;
mod rbac_ui;
mod resources_ui;
mod setup_ui;
mod sidebar_ui;
mod ssh_ui;
mod syslog_ui;
mod task_ui;
mod terminal_ui;
mod toolbox_ui;
mod ui;
mod ui_layout;
mod website_ui;
mod workspace_ui;

use std::cell::Cell;
use std::rc::Rc;

use nsh_base::{SheetEvent, button, menu, menu_item, menu_separator, sheet, theme};
use nsh_core::desktop::WindowAttributes;
use nsh_core::element::desktop::window as app_window;
use nsh_core::platform::{Appearance, Locale};
use nsh_core::prelude::*;
use nsh_core::url_scheme::HistoryBehavior;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::apps_ui::{AppsState, apps_page};
use crate::auth_pages::{
    LoginContext, OnboardingContext, auth_loading_view, login_page, onboarding_page,
};
use crate::cron_ui::{CronState, cron_overlays, cron_page};
use crate::desktop_ui::{AppId, Desktop, DesktopState, RenderPage};
use crate::modules_ui::{ModulesState, module_disabled_card};
use crate::monitor::MonitorState;
use crate::ops_ui::{OpsState, ops_overlays, services_page};
use crate::pages::{
    AccountCardState, AuditPageState, PasswordCardState, SessionsCardState, TotpSetupData,
    UserListData, UsersCardState, overview_page, placeholder_page, settings_page,
};
use crate::rbac_ui::{
    ApiKeyConfirm, ApiKeyCreated, ApiKeyItem, ApiKeyListData, ApiKeysCardState, LoginLogItem,
    LoginLogListData, LoginLogsCardState, PermissionListData, PermissionPoint, RoleItem,
    RoleListData, RolesCardState, SettingsRbacState,
};
use crate::sidebar_ui::{SidebarState, nav_all_pages, sidebar_panel};
use crate::ui::{SIDEBAR_COLLAPSED_WIDTH, SIDEBAR_WIDTH, Tone, status_badge};

#[native_module("zaook-web/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

// ---------------------------------------------------------------------------
// 后端 API 数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct HealthData {
    pub status: String,
    pub version: String,
    #[allow(dead_code)]
    pub message: String,
    pub uptime_seconds: u64,
    pub database: String,
    #[allow(dead_code)]
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SystemInfoData {
    pub panel_version: String,
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub config_path: String,
    pub db_path: String,
    pub log_dir: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct SettingsData {
    #[serde(rename = "ui.theme")]
    pub ui_theme: String,
}

#[derive(Deserialize)]
struct ApiEnvelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    #[serde(default)]
    #[allow(dead_code)]
    code: String,
    message: String,
}

fn now_ms() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        // Date.now() in the browser page is the wall clock the host shows.
        nsh_core::time::unix_ms() as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// 鉴权与安全 API 数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AuthStatusData {
    #[serde(default)]
    pub initialized: bool,
    #[serde(default)]
    pub authenticated: bool,
    pub username: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub totp_enabled: bool,
    pub csrf_token: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub dev: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct AuthSessionData {
    pub username: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub totp_enabled: bool,
    pub token: String,
    pub csrf_token: String,
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// Timestamps that may arrive as epoch milliseconds / seconds or as text.
#[derive(Clone, Debug, PartialEq)]
pub enum ApiTime {
    Millis(u64),
    Text(String),
}

impl Default for ApiTime {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

impl<'de> Deserialize<'de> for ApiTime {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value {
            serde_json::Value::Number(n) => {
                let raw = n
                    .as_u64()
                    .or_else(|| n.as_i64().map(|v| v.max(0) as u64))
                    .or_else(|| n.as_f64().map(|v| v.max(0.0).round() as u64))
                    .unwrap_or(0);
                let millis = if raw < 100_000_000_000 {
                    raw.saturating_mul(1000)
                } else {
                    raw
                };
                Self::Millis(millis)
            }
            serde_json::Value::String(s) => Self::Text(s),
            _ => Self::Text(String::new()),
        })
    }
}

impl ApiTime {
    pub fn format(&self) -> String {
        match self {
            Self::Millis(ms) => crate::pages::format_datetime_utc8(*ms),
            Self::Text(text) if text.trim().is_empty() => nsh_core::t!("common.unknown"),
            Self::Text(text) => text.clone(),
        }
    }
}

fn lenient_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

fn lenient_u64<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().map(|v| v.max(0) as u64))
            .or_else(|| n.as_f64().map(|v| v.max(0.0).round() as u64))
            .unwrap_or(0),
        serde_json::Value::String(s) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    })
}

fn json_id_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SessionItem {
    #[serde(default)]
    pub id: serde_json::Value,
    #[serde(default, deserialize_with = "lenient_string")]
    pub ip: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub user_agent: String,
    #[serde(default)]
    pub created_at: ApiTime,
    #[serde(default)]
    pub last_active_at: ApiTime,
    #[serde(default)]
    pub expires_at: ApiTime,
    #[serde(default)]
    pub current: bool,
}

impl SessionItem {
    pub fn id_text(&self) -> String {
        json_id_text(&self.id)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SessionsData {
    #[serde(default)]
    pub items: Vec<SessionItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AuditLogItem {
    #[serde(default)]
    pub id: serde_json::Value,
    #[serde(default, deserialize_with = "lenient_string")]
    pub actor: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub ip: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub action: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub target: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub result: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub detail: String,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub duration_ms: u64,
    #[serde(default)]
    pub created_at: ApiTime,
}

impl AuditLogItem {
    pub fn id_text(&self) -> String {
        json_id_text(&self.id)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AuditLogsData {
    #[serde(default)]
    pub items: Vec<AuditLogItem>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub total: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub page: u64,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub page_size: u64,
}

pub const AUDIT_PAGE_SIZE: u64 = 20;
pub const LOGIN_LOG_PAGE_SIZE: u64 = 20;

/// Audit action filter categories: query value (prefix) + locale key.
pub const AUDIT_ACTIONS: [(&str, &str); 17] = [
    ("", "audit.filter_all"),
    ("auth.login", "audit.filter_login"),
    ("auth.logout", "audit.filter_logout"),
    ("onboarding.", "audit.filter_onboarding"),
    ("password.", "audit.filter_password"),
    ("session.", "audit.filter_session"),
    ("users.", "audit.filter_users"),
    ("roles.", "audit.filter_roles"),
    ("api_key.", "audit.filter_api_key"),
    ("settings.", "audit.filter_settings"),
    ("process.", "audit.filter_process"),
    ("service.", "audit.filter_service"),
    ("cron.", "audit.filter_cron"),
    ("module.", "audit.filter_module"),
    ("docker.", "audit.filter_docker"),
    ("network.", "audit.filter_network"),
    ("toolbox.", "audit.filter_toolbox"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
    Checking,
    NeedsOnboarding,
    Unauthenticated,
    Authenticated,
}
/// In dev the app is served by `nsh run --target web` at :8790 while the
/// backend API lives at :8080; in production both share the page origin.
pub(crate) fn api_base() -> String {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let loc = win.location();
            let proto = loc.protocol().unwrap_or_else(|_| "http:".into());
            let host = loc.host().unwrap_or_else(|_| "127.0.0.1:8080".into());
            let hostname = loc.hostname().unwrap_or_else(|_| "127.0.0.1".into());
            if host.ends_with(":8790") || host.ends_with(":8791") {
                let http_proto = if proto == "https:" { "https" } else { "http" };
                return format!("{http_proto}://{hostname}:8080");
            }
            return String::new();
        }
        return "http://127.0.0.1:8080".to_string();
    }
    #[allow(unreachable_code)]
    "http://127.0.0.1:8080".to_string()
}

#[derive(Clone, Copy)]
struct AuthSignals {
    state: Signal<AuthState>,
    username: Signal<Option<SharedString>>,
    role: Signal<Option<SharedString>>,
    totp_enabled: Signal<bool>,
    token: Signal<Option<SharedString>>,
    csrf: Signal<Option<SharedString>>,
    permissions: Signal<Vec<String>>,
    session_generation: Signal<u64>,
}

thread_local! {
    static AUTH_SIGNALS: Cell<Option<AuthSignals>> = const { Cell::new(None) };
}

fn set_auth_signals(auth: AuthSignals) {
    AUTH_SIGNALS.with(|slot| slot.set(Some(auth)));
}

fn auth_signals() -> Option<AuthSignals> {
    AUTH_SIGNALS.with(|slot| slot.get())
}

pub(crate) fn session_token() -> Option<String> {
    auth_signals()
        .and_then(|auth| auth.token.get_untracked())
        .map(|token| token.to_string())
}

pub(crate) fn session_csrf() -> Option<String> {
    auth_signals()
        .and_then(|auth| auth.csrf.get_untracked())
        .map(|token| token.to_string())
}

/// 登录、登出与 401 各递增一次，用于丢弃跨会话的在途请求响应。
fn bump_session_generation() {
    if let Some(auth) = auth_signals() {
        auth.session_generation
            .update(|value| *value = value.wrapping_add(1));
    }
}

pub(crate) fn current_session_generation() -> u64 {
    auth_signals()
        .map(|auth| auth.session_generation.get_untracked())
        .unwrap_or(0)
}

pub(crate) fn session_matches(generation: u64) -> bool {
    match auth_signals() {
        Some(auth) => auth.session_generation.get_untracked() == generation,
        None => generation == 0,
    }
}

/// 只有发起请求时的会话仍然有效，401 才允许重置当前会话。
fn should_handle_unauthorized(generation: u64, status: u16) -> bool {
    status == 401 && session_matches(generation)
}

const STALE_SESSION_ERROR: &str = "session changed";

/// A 401 from any endpoint clears the local session and shows the login page.
fn handle_unauthorized() {
    let Some(auth) = auth_signals() else {
        return;
    };
    let already_signed_out = auth.state.get_untracked() == AuthState::Unauthenticated;
    bump_session_generation();
    crate::monitor::stop_metrics_socket();
    auth.token.set(None);
    auth.csrf.set(None);
    auth.username.set(None);
    auth.role.set(None);
    auth.totp_enabled.set(false);
    auth.permissions.set(Vec::new());
    if !already_signed_out {
        auth.state.set(AuthState::Unauthenticated);
        let _ = set_app_url_with("#/login", HistoryBehavior::Replace);
    }
}

fn decode_api_error(status: u16, body: &str) -> String {
    if let Ok(err) = serde_json::from_str::<ApiErrorEnvelope>(body) {
        err.error.message
    } else {
        format!("HTTP {status}")
    }
}

fn decode_api<T: DeserializeOwned>(status: u16, body: &str) -> Result<T, String> {
    if (200..300).contains(&status) {
        let envelope: ApiEnvelope<T> =
            serde_json::from_str(body).map_err(|e| format!("response decode error: {e}"))?;
        Ok(envelope.data)
    } else {
        Err(decode_api_error(status, body))
    }
}

async fn api_send(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    token: Option<&str>,
    csrf: Option<&str>,
) -> Result<(u16, String), String> {
    let generation = current_session_generation();
    let url = format!("{}{}", api_base(), path);
    let method = method.to_ascii_uppercase();
    let mut request = HttpRequest::new(method.as_str(), url).header("Accept", "application/json");
    if let Some(token) = token.filter(|value| !value.is_empty()) {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    if matches!(method.as_str(), "POST" | "PUT" | "DELETE" | "PATCH")
        && let Some(csrf) = csrf.filter(|value| !value.is_empty())
    {
        request = request.header("X-CSRF-Token", csrf);
    }
    if let Some(body) = body {
        request = request
            .header("Content-Type", "application/json")
            .body(body.to_string().into_bytes());
    }
    let response = fetch(request).await?;
    if !session_matches(generation) {
        return Err(STALE_SESSION_ERROR.to_string());
    }
    let status = response.status();
    let text = response.text();
    if should_handle_unauthorized(generation, status) {
        handle_unauthorized();
    }
    Ok((status, text))
}

/// Unified API request: bearer auth when `token` is present, CSRF on writes,
/// and 401 responses clear the local session and fall back to login.
#[allow(dead_code)]
pub(crate) async fn api_request<T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    token: Option<&str>,
    csrf: Option<&str>,
) -> Result<T, String> {
    let (status, text) = api_send(method, path, body, token, csrf).await?;
    decode_api::<T>(status, &text)
}

pub(crate) async fn api_request_ok(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    token: Option<&str>,
    csrf: Option<&str>,
) -> Result<(), String> {
    let (status, text) = api_send(method, path, body, token, csrf).await?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(decode_api_error(status, &text))
    }
}

fn encode_segment(raw: &str) -> String {
    use std::fmt::Write as _;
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

/// Public GET without a session: used before login/onboarding completes.
async fn api_get<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    api_request("GET", path, None, None, None).await
}

pub(crate) async fn api_get_authed<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let token = session_token();
    let csrf = session_csrf();
    api_request("GET", path, None, token.as_deref(), csrf.as_deref()).await
}

pub(crate) async fn api_put_authed<T: DeserializeOwned>(
    path: &str,
    body: &serde_json::Value,
) -> Result<T, String> {
    let token = session_token();
    let csrf = session_csrf();
    api_request("PUT", path, Some(body), token.as_deref(), csrf.as_deref()).await
}

pub(crate) async fn api_patch_authed<T: DeserializeOwned>(
    path: &str,
    body: &serde_json::Value,
) -> Result<T, String> {
    let token = session_token();
    let csrf = session_csrf();
    api_request("PATCH", path, Some(body), token.as_deref(), csrf.as_deref()).await
}

pub(crate) async fn api_post_authed<T: DeserializeOwned>(
    path: &str,
    body: &serde_json::Value,
) -> Result<T, String> {
    let token = session_token();
    let csrf = session_csrf();
    api_request("POST", path, Some(body), token.as_deref(), csrf.as_deref()).await
}

pub(crate) async fn api_post_ok_authed(path: &str, body: &serde_json::Value) -> Result<(), String> {
    let token = session_token();
    let csrf = session_csrf();
    api_request_ok("POST", path, Some(body), token.as_deref(), csrf.as_deref()).await
}

pub(crate) async fn api_delete_ok_authed(path: &str) -> Result<(), String> {
    let token = session_token();
    let csrf = session_csrf();
    api_request_ok("DELETE", path, None, token.as_deref(), csrf.as_deref()).await
}

async fn api_put_settings(body: &serde_json::Value) -> Result<SettingsData, String> {
    api_put_authed("/api/v1/settings", body).await
}

fn apply_session(auth: AuthSignals, data: AuthSessionData) {
    bump_session_generation();
    auth.username.set(Some(SharedString::from(data.username)));
    auth.role.set(Some(SharedString::from(data.role)));
    auth.totp_enabled.set(data.totp_enabled);
    auth.token.set(Some(SharedString::from(data.token)));
    auth.csrf.set(Some(SharedString::from(data.csrf_token)));
    auth.permissions.set(data.permissions);
    auth.state.set(AuthState::Authenticated);
}

/// Loads settings (and applies the theme), health and system info after a
/// session becomes authenticated.
async fn load_after_auth(
    theme_mode: Signal<ThemeMode>,
    health: Signal<Option<HealthData>>,
    sysinfo: Signal<Option<SystemInfoData>>,
    load_error: Signal<Option<SharedString>>,
    last_updated: Signal<u64>,
) {
    match api_get_authed::<SettingsData>("/api/v1/settings").await {
        Ok(settings) => {
            let mode = ThemeMode::parse(&settings.ui_theme);
            theme_mode.set(mode);
            mode.apply();
        }
        Err(_) => {
            let signed_out = auth_signals()
                .map(|auth| auth.state.get_untracked() == AuthState::Unauthenticated)
                .unwrap_or(false);
            if !signed_out {
                theme_mode.set(ThemeMode::System);
                ThemeMode::System.apply();
            }
        }
    }
    let mut errors: Vec<String> = Vec::new();
    match api_get_authed::<HealthData>("/api/v1/health").await {
        Ok(v) => health.set(Some(v)),
        Err(e) => errors.push(e),
    }
    match api_get_authed::<SystemInfoData>("/api/v1/system/info").await {
        Ok(v) => sysinfo.set(Some(v)),
        Err(e) => errors.push(e),
    }
    if errors.is_empty() {
        load_error.set(None);
        last_updated.set(now_ms());
    } else {
        load_error.set(Some(SharedString::from(errors.join("; "))));
    }
}

async fn fetch_sessions() -> Result<Vec<SessionItem>, String> {
    let data = api_get_authed::<SessionsData>("/api/v1/auth/sessions").await?;
    Ok(data.items)
}

// ---------------------------------------------------------------------------
// 主题模式
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn parse(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn apply(self) {
        set_color_scheme(match self {
            Self::System => Appearance::System,
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
        });
    }

    pub fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::System => nsh_core::t!("settings.theme_system"),
            Self::Light => nsh_core::t!("settings.theme_light"),
            Self::Dark => nsh_core::t!("settings.theme_dark"),
        }
    }
}

// ---------------------------------------------------------------------------
// 页面 / 路由
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Page {
    Overview,
    Monitor,
    HealthCenter,
    Resources,
    Events,
    Channels,
    Connections,
    Bots,
    Approvals,
    Connectors,
    AgentRooms,
    AgentMerges,
    AgentRepos,
    AgentProviders,
    AgentSettings,
    MailInbox,
    MailDrafts,
    MailOutbox,
    MailSent,
    MailTrash,
    MailAccounts,
    MailLocal,
    Processes,
    Files,
    Terminal,
    Services,
    Cron,
    Logs,
    Docker,
    Website,
    Certificate,
    Database,
    Firewall,
    Ssh,
    Ftp,
    Backups,
    Toolbox,
    Apps,
    Settings,
}

impl Page {
    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Monitor => "monitor",
            Self::HealthCenter => "health-center",
            Self::Resources => "resources",
            Self::Events => "events",
            Self::Channels => "channels",
            Self::Connections => "connections",
            Self::Bots => "bots",
            Self::Approvals => "approvals",
            Self::Connectors => "connectors",
            Self::AgentRooms => "agents/rooms",
            Self::AgentMerges => "agents/merges",
            Self::AgentRepos => "agents/repos",
            Self::AgentProviders => "agents/providers",
            Self::AgentSettings => "agents/settings",
            Self::MailInbox => "mail/inbox",
            Self::MailDrafts => "mail/drafts",
            Self::MailOutbox => "mail/outbox",
            Self::MailSent => "mail/sent",
            Self::MailTrash => "mail/trash",
            Self::MailAccounts => "mail/accounts",
            Self::MailLocal => "mail/local",
            Self::Processes => "processes",
            Self::Files => "files",
            Self::Terminal => "terminal",
            Self::Services => "services",
            Self::Cron => "cron",
            Self::Logs => "logs",
            Self::Docker => "docker",
            Self::Website => "website",
            Self::Certificate => "certificate",
            Self::Database => "database",
            Self::Firewall => "firewall",
            Self::Ssh => "ssh",
            Self::Ftp => "ftp",
            Self::Backups => "backups",
            Self::Toolbox => "toolbox",
            Self::Apps => "apps",
            Self::Settings => "settings",
        }
    }

    fn is_core(self) -> bool {
        matches!(
            self,
            Self::Overview
                | Self::Monitor
                | Self::HealthCenter
                | Self::Resources
                | Self::Events
                | Self::Channels
                | Self::Connections
                | Self::Bots
                | Self::Approvals
                | Self::Connectors
                | Self::Logs
                | Self::Files
                | Self::Processes
                | Self::Services
                | Self::Cron
                | Self::Apps
                | Self::Settings
        )
    }

    fn from_url(url: &str) -> Self {
        let frag = url.split('#').nth(1).unwrap_or("").trim_start_matches('/');
        match frag {
            "monitor" => Self::Monitor,
            "health-center" => Self::HealthCenter,
            "resources" => Self::Resources,
            "events" => Self::Events,
            "channels" => Self::Channels,
            "connections" => Self::Connections,
            "bots" => Self::Bots,
            "approvals" => Self::Approvals,
            "connectors" => Self::Connectors,
            "agents" | "agents/rooms" => Self::AgentRooms,
            "agents/merges" => Self::AgentMerges,
            "agents/repos" => Self::AgentRepos,
            "agents/providers" => Self::AgentProviders,
            "agents/settings" => Self::AgentSettings,
            "mail" | "mail/inbox" => Self::MailInbox,
            "mail/drafts" => Self::MailDrafts,
            "mail/outbox" => Self::MailOutbox,
            "mail/sent" => Self::MailSent,
            "mail/trash" => Self::MailTrash,
            "mail/accounts" => Self::MailAccounts,
            "mail/local" => Self::MailLocal,
            "processes" => Self::Processes,
            "files" => Self::Files,
            "terminal" => Self::Terminal,
            "services" => Self::Services,
            "cron" => Self::Cron,
            "logs" | "syslog" | "syslogs" => Self::Logs,
            "network" | "firewall" => Self::Firewall,
            "docker" => Self::Docker,
            "website" => Self::Website,
            frag if frag.starts_with("website/") => Self::Website,
            "certificate" => Self::Certificate,
            "database" => Self::Database,
            "ssh" => Self::Ssh,
            "ftp" => Self::Ftp,
            "backups" => Self::Backups,
            "toolbox" => Self::Toolbox,
            "apps" | "modules" => Self::Apps,
            "settings" => Self::Settings,
            _ => Self::Overview,
        }
    }

    fn title(self) -> String {
        nsh_core::t!(self.title_key())
    }

    fn subtitle(self) -> String {
        nsh_core::t!(self.subtitle_key())
    }

    fn title_key(self) -> &'static str {
        match self {
            Self::Overview => "pages.overview.title",
            Self::Monitor => "pages.monitor.title",
            Self::HealthCenter
            | Self::Resources
            | Self::Events
            | Self::Channels
            | Self::Connections
            | Self::Bots
            | Self::Approvals
            | Self::Connectors => self.nav_key(),
            Self::AgentRooms => "nav.agent_rooms",
            Self::AgentMerges => "nav.agent_merges",
            Self::AgentRepos => "nav.agent_repos",
            Self::AgentProviders => "nav.agent_providers",
            Self::AgentSettings => "nav.agent_settings",
            Self::MailInbox => "nav.mail_inbox",
            Self::MailDrafts => "nav.mail_drafts",
            Self::MailOutbox => "nav.mail_outbox",
            Self::MailSent => "nav.mail_sent",
            Self::MailTrash => "nav.mail_trash",
            Self::MailAccounts => "nav.mail_accounts",
            Self::MailLocal => "nav.mail_local",
            Self::Processes => "pages.processes.title",
            Self::Files => "pages.files.title",
            Self::Terminal => "pages.terminal.title",
            Self::Services => "pages.services.title",
            Self::Cron => "pages.cron.title",
            Self::Logs => "nav.logs",
            Self::Docker => "pages.docker.title",
            Self::Website => "pages.website.title",
            Self::Certificate => "pages.certificate.title",
            Self::Database => "pages.database.title",
            Self::Firewall => "nav.firewall",
            Self::Ssh => "pages.ssh.title",
            Self::Ftp => "pages.ftp.title",
            Self::Backups => "pages.backups.title",
            Self::Toolbox => "pages.toolbox.title",
            Self::Apps => "pages.apps.title",
            Self::Settings => "pages.settings.title",
        }
    }

    fn subtitle_key(self) -> &'static str {
        match self {
            Self::Overview => "pages.overview.subtitle",
            Self::Monitor => "pages.monitor.subtitle",
            Self::HealthCenter => "pages.health_center.subtitle",
            Self::Resources => "pages.resources.subtitle",
            Self::Events => "pages.events.subtitle",
            Self::Channels => "pages.channels.subtitle",
            Self::Connections => "pages.connections.subtitle",
            Self::Bots => "pages.bots.subtitle",
            Self::Approvals => "pages.approvals.subtitle",
            Self::Connectors => "pages.connectors.subtitle",
            Self::AgentRooms
            | Self::AgentMerges
            | Self::AgentRepos
            | Self::AgentProviders
            | Self::AgentSettings => "pages.agents.subtitle",
            Self::MailInbox
            | Self::MailDrafts
            | Self::MailOutbox
            | Self::MailSent
            | Self::MailTrash
            | Self::MailAccounts
            | Self::MailLocal => "pages.mail.subtitle",
            Self::Processes => "pages.processes.subtitle",
            Self::Files => "pages.files.subtitle",
            Self::Terminal => "pages.terminal.subtitle",
            Self::Services => "pages.services.subtitle",
            Self::Cron => "pages.cron.subtitle",
            Self::Logs => "pages.logs.subtitle",
            Self::Docker => "pages.docker.subtitle",
            Self::Website => "pages.website.subtitle",
            Self::Certificate => "pages.certificate.subtitle",
            Self::Database => "pages.database.subtitle",
            Self::Firewall => "pages.firewall.subtitle",
            Self::Ssh => "pages.ssh.subtitle",
            Self::Ftp => "pages.ftp.subtitle",
            Self::Backups => "pages.backups.subtitle",
            Self::Toolbox => "pages.toolbox.subtitle",
            Self::Apps => "pages.apps.subtitle",
            Self::Settings => "pages.settings.subtitle",
        }
    }

    pub(crate) fn nav_key(self) -> &'static str {
        match self {
            Self::Overview => "nav.overview",
            Self::Monitor => "nav.monitor",
            Self::HealthCenter => "nav.health_center",
            Self::Resources => "nav.resources",
            Self::Events => "nav.events",
            Self::Channels => "nav.channels",
            Self::Connections => "nav.connections",
            Self::Bots => "nav.bots",
            Self::Approvals => "nav.approvals",
            Self::Connectors => "nav.connectors",
            Self::AgentRooms => "nav.agent_rooms",
            Self::AgentMerges => "nav.agent_merges",
            Self::AgentRepos => "nav.agent_repos",
            Self::AgentProviders => "nav.agent_providers",
            Self::AgentSettings => "nav.agent_settings",
            Self::MailInbox => "nav.mail_inbox",
            Self::MailDrafts => "nav.mail_drafts",
            Self::MailOutbox => "nav.mail_outbox",
            Self::MailSent => "nav.mail_sent",
            Self::MailTrash => "nav.mail_trash",
            Self::MailAccounts => "nav.mail_accounts",
            Self::MailLocal => "nav.mail_local",
            Self::Processes => "nav.processes",
            Self::Files => "nav.files",
            Self::Terminal => "nav.terminal",
            Self::Services => "nav.services",
            Self::Cron => "nav.cron",
            Self::Logs => "nav.logs",
            Self::Docker => "nav.docker",
            Self::Website => "nav.website",
            Self::Certificate => "nav.certificate",
            Self::Database => "nav.database",
            Self::Firewall => "nav.firewall",
            Self::Ssh => "nav.ssh",
            Self::Ftp => "nav.ftp",
            Self::Backups => "nav.backups",
            Self::Toolbox => "nav.toolbox",
            Self::Apps => "nav.apps",
            Self::Settings => "nav.settings",
        }
    }

    pub(crate) fn icon(self) -> crate::icons::Icon {
        use crate::icons::Icon;
        match self {
            Self::Overview => Icon::Overview,
            Self::Monitor => Icon::Monitor,
            Self::HealthCenter => Icon::PieChart,
            Self::Resources => Icon::LayoutGrid,
            Self::Events => Icon::Bell,
            Self::Channels => Icon::Network,
            Self::Connections => Icon::Link,
            Self::Bots => Icon::Processes,
            Self::Approvals => Icon::Shield,
            Self::Connectors => Icon::GridLarge,
            Self::AgentRooms
            | Self::AgentMerges
            | Self::AgentRepos
            | Self::AgentProviders
            | Self::AgentSettings => Icon::Modules,
            Self::MailInbox
            | Self::MailDrafts
            | Self::MailOutbox
            | Self::MailSent
            | Self::MailTrash
            | Self::MailAccounts
            | Self::MailLocal => Icon::Mail,
            Self::Processes => Icon::Processes,
            Self::Files => Icon::Files,
            Self::Terminal => Icon::Terminal,
            Self::Services => Icon::Services,
            Self::Cron => Icon::Cron,
            Self::Logs => Icon::Logs,
            Self::Docker => Icon::Docker,
            Self::Website => Icon::Website,
            Self::Certificate => Icon::Shield,
            Self::Database => Icon::Database,
            Self::Firewall => Icon::Firewall,
            Self::Ssh => Icon::Ssh,
            Self::Ftp => Icon::Folder,
            Self::Backups => Icon::FileArchive,
            Self::Toolbox => Icon::PackageOpen,
            Self::Apps => Icon::Modules,
            Self::Settings => Icon::Settings,
        }
    }

    fn placeholder_phase_key(self) -> Option<&'static str> {
        None
    }
}

#[derive(Clone, Copy)]
struct NavSignals {
    page: Signal<Page>,
    mobile_open: Signal<bool>,
    current_url: Signal<SharedString>,
    desk: Desktop,
    container_request: Signal<u64>,
}

impl NavSignals {
    fn open(self, target: Page) -> bool {
        if self.desk.enabled.get_untracked() {
            self.desk.open(AppId::from_page(target))
        } else {
            go(target, self.page, self.mobile_open, self.current_url);
            true
        }
    }
}

thread_local! {
    static NAV_SIGNALS: Cell<Option<NavSignals>> = const { Cell::new(None) };
}

fn set_nav_signals(nav: NavSignals) {
    NAV_SIGNALS.with(|slot| slot.set(Some(nav)));
}

pub(crate) fn navigate(slug: &str) {
    let target = Page::from_url(&format!("#/{}", slug.trim_start_matches('/')));
    if let Some(nav) = NAV_SIGNALS.with(|slot| slot.get()) {
        let opened = nav.open(target);
        if target == Page::Terminal && nav.desk.enabled.get_untracked() {
            if opened {
                // Docker 发起的终端请求可能命中已经挂载的窗口。
                nav.container_request
                    .update(|seq| *seq = seq.wrapping_add(1));
            } else {
                terminal_ui::take_pending_container();
            }
        }
    }
}

fn hash_of(url: &str) -> String {
    match url.find('#') {
        Some(idx) => url[idx..].to_string(),
        None => "#/overview".to_string(),
    }
}

fn go(
    target: Page,
    page: Signal<Page>,
    mobile_open: Signal<bool>,
    current_url: Signal<SharedString>,
) {
    navigate_to(target, page, mobile_open, current_url);
}

type GotoFn = Rc<dyn Fn(Page)>;

thread_local! {
    static GOTO_PAGE: std::cell::RefCell<Option<GotoFn>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn request_page(target: Page) {
    let go = GOTO_PAGE.with(|slot| slot.borrow().clone());
    if let Some(go) = go {
        go(target);
    }
}

fn set_goto_page(go: GotoFn) {
    GOTO_PAGE.with(|slot| *slot.borrow_mut() = Some(go));
}

fn navigate_to(
    target: Page,
    page: Signal<Page>,
    mobile_open: Signal<bool>,
    current_url: Signal<SharedString>,
) {
    workspace_ui::sync_page(target);
    page.set(target);
    mobile_open.set(false);
    let hash = format!("#/{}", target.slug());
    current_url.set(SharedString::from(hash.clone()));
    let _ = set_app_url_with(hash, HistoryBehavior::Push);
}

// ---------------------------------------------------------------------------
// 状态辅助
// ---------------------------------------------------------------------------

fn health_tone(health: Option<&HealthData>) -> Tone {
    match health {
        Some(h) if h.status == "ok" => Tone::Success,
        Some(_) => Tone::Warning,
        None => Tone::Muted,
    }
}

fn health_label(health: Option<&HealthData>) -> String {
    match health {
        Some(h) if h.status == "ok" => nsh_core::t!("app.online"),
        Some(_) => nsh_core::t!("app.degraded"),
        None => nsh_core::t!("app.checking"),
    }
}

// ---------------------------------------------------------------------------
// 侧边栏
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 顶栏
// ---------------------------------------------------------------------------

fn theme_icon(mode: Signal<ThemeMode>) -> AnyElement {
    dynamic(move || {
        use icons::Icon;
        icons::icon(match mode.get() {
            ThemeMode::System => Icon::System,
            ThemeMode::Light => Icon::Light,
            ThemeMode::Dark => Icon::Dark,
        })
        .text_color(move || theme().foreground)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TopbarTier {
    S,
    M,
    L,
    Xl,
}

impl TopbarTier {
    fn shows_username(self) -> bool {
        matches!(self, Self::L | Self::Xl)
    }
}

#[allow(clippy::too_many_arguments)]
fn topbar(
    desktop: Memo<bool>,
    desk: Desktop,
    collapsed: Signal<bool>,
    theme_mode: Signal<ThemeMode>,
    auth_username: Signal<Option<SharedString>>,
    logout_busy: Signal<bool>,
    on_cycle_theme: impl Fn() + 'static,
    on_logout: impl Fn() + 'static,
    on_open_palette: Rc<dyn Fn()>,
) -> View {
    let content_width = computed(move || {
        let sidebar_w = if desktop.get() {
            if collapsed.get() {
                SIDEBAR_COLLAPSED_WIDTH
            } else {
                SIDEBAR_WIDTH
            }
        } else {
            0.0
        };
        window().width.0 - sidebar_w
    });
    let tier = computed(move || {
        if !desktop.get() {
            return TopbarTier::S;
        }
        let width = content_width.get();
        if width >= 1040.0 {
            TopbarTier::Xl
        } else if width >= 820.0 {
            TopbarTier::L
        } else if width >= 640.0 {
            TopbarTier::M
        } else {
            TopbarTier::S
        }
    });
    let account_compact = computed(move || !tier.get().shows_username());
    let palette_capsule = on_open_palette.clone();
    let palette_button = on_open_palette;

    view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        // 1. 命令面板：XL 显示搜索触发胶囊，其余档位折叠为图标按钮
        .child(when(
            move || tier.get() == TopbarTier::Xl,
            move || {
                let open = palette_capsule.clone();
                let label = nsh_core::t!("command_palette.open");
                let tooltip_label = SharedString::from(label.clone());
                button()
                    .h(px(30.0))
                    .w(px(176.0))
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().background)
                    .hover(move |s| s.bg(move || theme().accent))
                    .active(|s| s.opacity(0.85))
                    .accessibility_label(label)
                    .tooltip(ui_layout::text_tooltip(tooltip_label))
                    .on_press(move || open())
                    .child(
                        icons::icon(icons::Icon::Search)
                            .w(px(14.0))
                            .h(px(14.0))
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        text(SharedString::from(nsh_core::t!(
                            "command_palette.placeholder"
                        )))
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        view()
                            .flex_none()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(move || theme().border)
                            .bg(move || theme().muted)
                            .child(
                                text(SharedString::from(key_label("mod+k")))
                                    .text_size(px(10.5))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    )
            },
        ))
        .child(when(
            move || tier.get() != TopbarTier::Xl,
            move || {
                let open = palette_button.clone();
                topbar_action(
                    nsh_core::t!("command_palette.open"),
                    move || open(),
                    icons::icon(icons::Icon::Search)
                        .w(px(15.0))
                        .h(px(15.0))
                        .text_color(move || theme().foreground)
                        .into_element(),
                )
            },
        ))
        // 2. 统一消息与后台任务中心（方案 B：聚合未读通知与运行中任务）
        .child(task_ui::task_center(|| true))
        // 3. 账户菜单
        .child(topbar_account_menu(
            account_compact,
            desktop,
            desk,
            theme_mode,
            auth_username,
            logout_busy,
            on_cycle_theme,
            on_logout,
        ))
}

/// 经典面板主内容区底部固定状态栏：承接实时监控与系统健康，与左侧边栏版本栏顶线严格对齐。
fn bottom_status_bar(
    desktop: Memo<bool>,
    collapsed: Signal<bool>,
    health: Signal<Option<HealthData>>,
    monitor: MonitorState,
) -> View {
    monitor.ensure_connected();
    let compact = computed(move || {
        let sidebar_w = if desktop.get() {
            if collapsed.get() {
                SIDEBAR_COLLAPSED_WIDTH
            } else {
                SIDEBAR_WIDTH
            }
        } else {
            0.0
        };
        (window().width.0 - sidebar_w) < 820.0
    });
    view()
        .h(px(ui::CHROME_BOTTOM_H))
        .flex_none()
        .w_full()
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .border_t_1()
        .border_color(move || theme().border)
        .bg(move || theme().sidebar)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .flex_row()
                .items_center()
                .child(desktop_ui::topbar::metrics_badge(&monitor, move || {
                    compact.get()
                })),
        )
        .child(ui_layout::info_hover(
            status_badge(
                move || health.with(|h| health_label(h.as_ref())),
                move || health.with(|h| health_tone(h.as_ref())),
            ),
            dynamic(move || {
                let Some(h) = health.get() else {
                    return view().child(text(nsh_core::t!("app.checking")));
                };
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(6.0))
                    .child(ui::kv_row(nsh_core::t!("overview.version"), h.version))
                    .child(ui::kv_row(
                        nsh_core::t!("overview.uptime"),
                        pages::format_uptime(h.uptime_seconds),
                    ))
                    .child(ui::kv_row(
                        nsh_core::t!("overview.database"),
                        if h.database == "ok" {
                            nsh_core::t!("overview.db_ok")
                        } else {
                            nsh_core::t!("overview.db_error")
                        },
                    ))
            }),
        ))
}

/// 合并顶栏的图标按钮：只显示图标，文字通过无障碍标签提供。
fn topbar_action(
    label: String,
    on_press: impl Fn() + 'static,
    glyph: AnyElement,
) -> impl IntoElement {
    let tooltip_label = SharedString::from(label.clone());
    button()
        .h(px(30.0))
        .w(px(30.0))
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .hover(move |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.85))
        .accessibility_label(label)
        .tooltip(ui_layout::text_tooltip(tooltip_label))
        .on_press(on_press)
        .child(glyph)
}

const TOPBAR_MENU_ITEM_CLASS: &str = "flex-row items-center gap-2 rounded-md px-2 py-1.5 text-xs text-popover-foreground hover:bg-accent focus:bg-accent";

/// 顶部账户菜单：主题、桌面实验模式与退出登录统一收进 NSH Menu，减少顶栏按钮。
#[allow(clippy::too_many_arguments)]
fn topbar_account_menu(
    compact: Memo<bool>,
    desktop: Memo<bool>,
    desk: Desktop,
    theme_mode: Signal<ThemeMode>,
    auth_username: Signal<Option<SharedString>>,
    logout_busy: Signal<bool>,
    on_cycle_theme: impl Fn() + 'static,
    on_logout: impl Fn() + 'static,
) -> impl IntoElement {
    let initial = move || {
        auth_username
            .get()
            .and_then(|name| name.chars().find(|c| !c.is_whitespace()))
            .map(|c| c.to_uppercase().collect::<String>())
            .unwrap_or_else(|| "?".to_string())
    };
    let trigger = button()
        .h(px(30.0))
        .px(px(6.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .hover(move |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.85))
        .accessibility_label(nsh_core::t!("nav.account_menu"))
        .tooltip(ui_layout::text_tooltip(nsh_core::t!("nav.account_menu")))
        .child(
            view()
                .w(px(20.0))
                .h(px(20.0))
                .flex_none()
                .rounded(px(999.0))
                .bg(move || theme().primary.opacity(0.14))
                .flex_row()
                .items_center()
                .justify_center()
                .child(
                    text(move || SharedString::from(initial()))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().primary),
                ),
        )
        .child(when(
            move || !compact.get() && auth_username.get().is_some(),
            move || {
                text(move || {
                    auth_username
                        .get()
                        .map(|name| name.to_string())
                        .unwrap_or_default()
                })
                .max_w(px(96.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground)
            },
        ))
        .child(
            icons::icon(icons::Icon::ChevronDown)
                .w(px(13.0))
                .h(px(13.0))
                .text_color(move || theme().muted_foreground),
        );

    let menu_item_class = TOPBAR_MENU_ITEM_CLASS;
    menu()
        .popup_class("min-w-48 rounded-lg border border-border bg-popover p-1 shadow-lg")
        .trigger(trigger)
        .child(
            menu_item()
                .app_class(menu_item_class)
                .on_select(on_cycle_theme)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(theme_icon(theme_mode))
                        .child(
                            text(SharedString::from(nsh_core::t!("common.toggle_theme")))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        ),
                ),
        )
        .child(when(
            move || desktop.get(),
            move || {
                menu_item()
                    .app_class(menu_item_class)
                    .on_select(move || desk.switch_mode(true))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                icons::icon(icons::Icon::System)
                                    .w(px(15.0))
                                    .h(px(15.0))
                                    .text_color(move || theme().foreground),
                            )
                            .child(
                                text(SharedString::from(nsh_core::t!(
                                    "desktop_ui.mode_switch_desktop"
                                )))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                            ),
                    )
            },
        ))
        .child(
            menu_item()
                .app_class(menu_item_class)
                .on_select(move || navigate("settings"))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            icons::icon(icons::Icon::Settings)
                                .w(px(15.0))
                                .h(px(15.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text(SharedString::from(nsh_core::t!("nav.settings")))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        ),
                ),
        )
        .child(menu_separator().app_class("my-1 h-px bg-border"))
        .child(
            menu_item()
                .destructive(true)
                .disabled(move || logout_busy.get())
                .app_class(format!(
                    "{menu_item_class} data-destructive:text-destructive data-destructive:hover:bg-destructive/10"
                ))
                .on_select(on_logout)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            icons::icon(icons::Icon::LogOut)
                                .w(px(15.0))
                                .h(px(15.0))
                                .text_color(move || theme().destructive),
                        )
                        .child(
                            text(move || {
                                SharedString::from(if logout_busy.get() {
                                    nsh_core::t!("auth.logout_busy")
                                } else {
                                    nsh_core::t!("auth.logout")
                                })
                            })
                            .text_size(px(12.0))
                            .text_color(move || theme().destructive),
                        ),
                ),
        )
}

// ---------------------------------------------------------------------------
// 已登录主壳
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn authed_shell(
    desktop: Memo<bool>,
    wide: Memo<bool>,
    nav: NavSignals,
    collapsed: Signal<bool>,
    theme_mode: Signal<ThemeMode>,
    health: Signal<Option<HealthData>>,
    sysinfo: Signal<Option<SystemInfoData>>,
    load_error: Signal<Option<SharedString>>,
    last_updated: Signal<u64>,
    saving: Signal<bool>,
    save_msg: Signal<SharedString>,
    save_is_error: Signal<bool>,
    auth_username: Signal<Option<SharedString>>,
    logout_busy: Signal<bool>,
    password_card: PasswordCardState,
    sessions_card: SessionsCardState,
    account_card: AccountCardState,
    users_card: UsersCardState,
    rbac_state: SettingsRbacState,
    audit_state: AuditPageState,
    monitor_state: MonitorState,
    terminal: Rc<terminal_ui::TerminalState>,
    ops_state: OpsState,
    cron_state: CronState,
    modules_state: ModulesState,
    apps_state: AppsState,
    docker_state: docker_ui::DockerState,
    network_state: network_ui::NetState,
    on_cycle_theme: impl Fn() + Copy + 'static,
    refresh_all: impl Fn() + Copy + 'static,
    refresh_sysinfo: impl Fn() + Copy + 'static,
    save_theme: impl Fn(ThemeMode) + Copy + 'static,
    on_logout: impl Fn() + Copy + 'static,
    palette: command_ui::PaletteState,
    toasts: command_ui::ToastState,
    on_open_palette: Rc<dyn Fn()>,
) -> View {
    let NavSignals {
        page: active,
        mobile_open,
        current_url,
        desk,
        container_request,
    } = nav;
    let sidebar = SidebarState::new(collapsed, active.get_untracked());
    let inbox = events_ui::Inbox::new();
    effect(move || {
        sidebar.sync_active_page(active.get());
    });
    let on_sidebar_select: Rc<dyn Fn(Page)> = Rc::new(move |target| {
        go(target, active, mobile_open, current_url);
    });
    set_goto_page(on_sidebar_select.clone());
    let files = files_ui::FilesState::new();
    let setup = setup_ui::SetupChecklist::new();
    let setup_settings_section = signal(None::<usize>);
    let setup_monitor = monitor_state.clone();
    let on_setup_jump = move |jump| {
        use setup_ui::SetupJump;

        let target = match jump {
            SetupJump::Access => Page::Settings,
            SetupJump::Backups => Page::Backups,
            SetupJump::Notifications => Page::Monitor,
            SetupJump::Apps => Page::Apps,
        };
        crate::navigate(target.slug());
        if desk.enabled.get_untracked()
            && !desk
                .state
                .with_untracked(|state| state.is_focused(AppId::from_page(target)))
        {
            return;
        }
        match jump {
            SetupJump::Access => setup_settings_section.set(Some(10)),
            SetupJump::Notifications => batch(|| {
                setup_monitor.set_tab("alerts");
                setup_monitor.set_alert_center_tab("settings");
            }),
            SetupJump::Backups | SetupJump::Apps => {}
        }
    };
    let files_request = signal(0_u64);
    let workspace = workspace_ui::WorkspaceState::new(active.get_untracked());
    workspace_ui::set_nav_state(Some(workspace));
    let monitor_for_bar = monitor_state.clone();
    let monitor_for_overview = monitor_for_bar.clone();
    let monitor_enabled_for_overview = modules_state.clone();
    let monitor_for_desktop = monitor_for_bar.clone();
    let ops_for_overlays = ops_state.clone();
    let cron_for_overlays = cron_state.clone();
    let shell_modules = modules_state.clone();
    let content_modules = shell_modules.clone();
    let desktop_sidebar_modules = shell_modules.clone();
    let mobile_sidebar_modules = shell_modules.clone();

    let keyboard = terminal.clone();
    let terminal_active = computed(move || {
        if desk.enabled.get() {
            desk.active.get() == Some(AppId::Terminal)
        } else {
            active.get() == Page::Terminal || workspace.is_split_terminal()
        }
    });
    effect(move || keyboard.set_keyboard_enabled(terminal_active.get()));

    // 两种布局共用同一个页面工厂。会话列表和审计日志按页面挂载加载，
    // 而不是按经典布局的路由或桌面的焦点变化加载。
    let files_for_shell = files.clone();
    let terminal_for_shell = terminal.clone();
    let files_for_otherwise = files.clone();
    let terminal_for_otherwise = terminal.clone();
    let rbac_for_pages = rbac_state.clone();
    let content: RenderPage = Rc::new(move |page| {
        let overview_monitor = monitor_enabled_for_overview.clone();
        let wide = if desk.enabled.get_untracked()
            && matches!(
                page,
                Page::Overview
                    | Page::Monitor
                    | Page::Settings
                    | Page::Services
                    | Page::Logs
                    | Page::HealthCenter
                    | Page::Resources
                    | Page::Events
                    | Page::Channels
                    | Page::Connections
                    | Page::Bots
                    | Page::Approvals
                    | Page::Connectors
            ) {
            let app = AppId::from_page(page);
            computed(move || {
                desk.state
                    .with(|st| st.find_by_app(app).is_some_and(|w| w.rect.w >= 840.0))
            })
        } else {
            wide
        };
        if let Some(phase_key) = page.placeholder_phase_key() {
            return placeholder_page(page.title(), page.subtitle(), nsh_core::t!(phase_key))
                .into_element();
        }
        match page {
            Page::Overview => overview_page(
                health,
                sysinfo,
                load_error,
                last_updated,
                wide,
                monitor_for_overview.clone(),
                move || overview_monitor.is_page_enabled("monitor"),
                refresh_all,
                setup.view(wide, on_setup_jump.clone()),
            )
            .into_element(),
            Page::Apps => apps_page(apps_state.clone()).into_element(),
            Page::HealthCenter => health_ui::page(wide).into_element(),
            Page::Resources => resources_ui::page(wide).into_element(),
            Page::Events => inbox.page().into_element(),
            Page::Channels => channels_ui::page(wide).into_element(),
            Page::Connections => connections_ui::page(wide).into_element(),
            Page::Bots => bot_ui::page(wide).into_element(),
            Page::Approvals => approvals_ui::page(wide).into_element(),
            Page::Connectors => connectors_ui::page(wide).into_element(),
            Page::AgentRooms => {
                agents_ui::agents_subpage(agents_ui::AgentSubpage::Rooms).into_element()
            }
            Page::AgentMerges => {
                agents_ui::agents_subpage(agents_ui::AgentSubpage::Merges).into_element()
            }
            Page::AgentRepos => {
                agents_ui::agents_subpage(agents_ui::AgentSubpage::Repos).into_element()
            }
            Page::AgentProviders => {
                agents_ui::agents_subpage(agents_ui::AgentSubpage::Providers).into_element()
            }
            Page::AgentSettings => {
                agents_ui::agents_subpage(agents_ui::AgentSubpage::Settings).into_element()
            }
            Page::MailInbox => mail_ui::mail_subpage(mail_ui::MailSubpage::Inbox).into_element(),
            Page::MailDrafts => mail_ui::mail_subpage(mail_ui::MailSubpage::Drafts).into_element(),
            Page::MailOutbox => mail_ui::mail_subpage(mail_ui::MailSubpage::Outbox).into_element(),
            Page::MailSent => mail_ui::mail_subpage(mail_ui::MailSubpage::Sent).into_element(),
            Page::MailTrash => mail_ui::mail_subpage(mail_ui::MailSubpage::Trash).into_element(),
            Page::MailAccounts => {
                mail_ui::mail_subpage(mail_ui::MailSubpage::Accounts).into_element()
            }
            Page::MailLocal => mail_ui::mail_subpage(mail_ui::MailSubpage::Local).into_element(),
            Page::Settings => {
                let rbac = rbac_for_pages.clone();
                let rbac_for_load = rbac.clone();
                untracked(|| {
                    (sessions_card.on_refresh)();
                    let permissions = rbac_for_load.permissions.get_untracked();
                    let allowed = |perm: &str| permissions.iter().any(|p| p == "*" || p == perm);
                    if allowed("users.manage") {
                        (users_card.on_load)();
                        (rbac_for_load.roles.on_load)();
                        (rbac_for_load.api_keys.on_load)();
                    }
                    if allowed("sessions.manage") {
                        (rbac_for_load.login_logs.on_load)();
                    }
                });
                settings_page(
                    theme_mode,
                    saving,
                    save_msg,
                    save_is_error,
                    sysinfo,
                    wide,
                    setup_settings_section,
                    save_theme,
                    refresh_sysinfo,
                    password_card.clone(),
                    sessions_card.clone(),
                    account_card.clone(),
                    users_card.clone(),
                    rbac,
                )
                .into_element()
            }
            Page::Logs => logs_ui::logs_page(
                audit_state.clone(),
                wide,
                content_modules.clone(),
                computed(move || {
                    rbac_for_pages
                        .permissions
                        .with(|perms| perms.iter().any(|p| p == "*" || p == "audit.read"))
                }),
            )
            .into_element(),
            Page::Monitor => monitor::monitor_page_with_history(
                monitor_state.clone(),
                wide,
                content_modules.module_enabled("monitor"),
            )
            .into_element(),
            Page::Processes => process_ui::process_page().into_element(),
            Page::Files => {
                let files = files_for_otherwise.clone();
                let terminal = terminal_for_otherwise.clone();
                if let Some(path) = files_ui::take_pending_path() {
                    files.request_path(path);
                    files_request.update(|seq| *seq = seq.wrapping_add(1));
                }
                // request_path 的待处理路径只在 files_page 入口消费。仅显式跨页
                // 导航刷新文件视图，不订阅窗口位置、焦点、最小化或经典路由。
                dynamic(move || {
                    files_request.get();
                    let target = terminal.clone();
                    untracked(|| {
                        files_ui::files_page(files.clone(), move |path| {
                            if nav.open(Page::Terminal) {
                                target.open_at(path);
                            }
                        })
                    })
                })
            }
            Page::Terminal => {
                let target = files.clone();
                let view = terminal_ui::terminal_page(terminal.clone(), move |path| {
                    if nav.open(Page::Files) {
                        target.request_path(path);
                        files_request.update(|seq| *seq = seq.wrapping_add(1));
                    }
                });
                if desk.enabled.get_untracked() {
                    let terminal = terminal.clone();
                    effect(move || {
                        container_request.get();
                        if let Some(container) = terminal_ui::take_pending_container() {
                            terminal.open_container(container);
                        }
                    });
                }
                view.into_element()
            }
            Page::Services => services_page(ops_state.clone(), wide).into_element(),
            Page::Cron => cron_page(cron_state.clone()).into_element(),
            Page::Docker => {
                let page = docker_ui::page_with_state(docker_state.clone());
                let state = docker_state.clone();
                desk.pause_on_minimize(AppId::Docker, move |paused| state.set_paused(paused));
                page.into_element()
            }
            Page::Website => website_ui::website_page().into_element(),
            Page::Certificate => certificate_ui::certificate_page().into_element(),
            Page::Database => database_ui::database_page().into_element(),
            Page::Firewall => {
                let state = network_state.clone();
                desk.pause_on_minimize(AppId::Firewall, move |paused| state.set_paused(paused));
                firewall_ui::unified_page(network_state.clone(), content_modules.clone())
                    .into_element()
            }
            Page::Ssh => ssh_ui::ssh_page().into_element(),
            Page::Ftp => ftp_ui::ftp_page().into_element(),
            Page::Backups => backup_ui::backup_page().into_element(),
            Page::Toolbox => toolbox_ui::toolbox_page().into_element(),
        }
    });
    let render_page: RenderPage = Rc::new(move |page| {
        if !hub_ui::visible(page.slug()) {
            return ui_layout::page_shell(ui_layout::error_state("当前角色没有此页面的访问权限"))
                .into_element();
        }
        if page.is_core() {
            return crate::ui_layout::with_page_heading(page.title(), page.subtitle(), || {
                content(page)
            });
        }
        let check = modules_state.clone();
        let disabled = modules_state.clone();
        let disabled_for_card = disabled.clone();
        let enabled = content.clone();
        when(
            move || check.is_page_enabled(page.slug()),
            move || {
                crate::ui_layout::with_page_heading(page.title(), page.subtitle(), || enabled(page))
            },
        )
        .otherwise(move || {
            let card = module_disabled_card(disabled_for_card.clone(), page.slug(), || {});
            crate::ui_layout::with_page_heading(page.title(), page.subtitle(), || card)
        })
        .into_element()
    });
    let desktop_pages = render_page.clone();

    view()
        .relative()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .child(
            when(desk.enabled, move || {
                desktop_ui::desktop_page(
                    desk,
                    inbox,
                    active,
                    desktop_pages.clone(),
                    monitor_for_desktop.clone(),
                    theme_mode,
                    auth_username,
                    logout_busy,
                    on_cycle_theme,
                    on_logout,
                )
            })
            .otherwise(move || {
                let topbar_palette = on_open_palette.clone();
                let files = files_for_shell.clone();
                let terminal = terminal_for_shell.clone();
                let classic_pages = render_page.clone();
                let mobile_mods = mobile_sidebar_modules.clone();
                let drawer_ref = element_ref();
                view()
                    .flex_1()
                    .w_full()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .flex_row()
                    .child({
                        let mods = desktop_sidebar_modules.clone();
                        let select = on_sidebar_select.clone();
                        when(
                            move || desktop.get(),
                            move || {
                                sidebar_panel(
                                    sidebar,
                                    active,
                                    mods.clone(),
                                    false,
                                    select.clone(),
                                    None,
                                )
                            },
                        )
                    })
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .flex_col()
                            .child(
                                view()
                                    .h(px(ui::CHROME_TOP_H))
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .px(px(10.0))
                                    .border_b_1()
                                    .border_color(move || theme().border)
                                    .bg(move || theme().background)
                                    .child(when(
                                        move || !desktop.get(),
                                        move || {
                                            button()
                                                .w(px(34.0))
                                                .h(px(34.0))
                                                .flex_none()
                                                .flex_row()
                                                .items_center()
                                                .justify_center()
                                                .rounded(px(8.0))
                                                .border_1()
                                                .border_color(move || theme().border)
                                                .accessibility_label(nsh_core::t!("nav.expand"))
                                                .tooltip(ui_layout::text_tooltip(nsh_core::t!(
                                                    "nav.expand"
                                                )))
                                                .accessibility_controls(drawer_ref)
                                                .accessibility_state(move || AccessibilityState {
                                                    expanded: Some(
                                                        mobile_open.get() && !desktop.get(),
                                                    ),
                                                    ..Default::default()
                                                })
                                                .on_press(move || mobile_open.set(true))
                                                .child(
                                                    text("≡")
                                                        .text_size(px(16.0))
                                                        .text_color(move || theme().foreground),
                                                )
                                        },
                                    ))
                                    .child(when(
                                        move || !desktop.get(),
                                        move || {
                                            text(move || SharedString::from(active.get().title()))
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .truncate()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().foreground)
                                        },
                                    ))
                                    .child(when(
                                        move || desktop.get(),
                                        move || {
                                            view()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    view()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .overflow_hidden()
                                                        .flex_row()
                                                        .items_center()
                                                        .child(workspace_ui::tabbar(
                                                            workspace,
                                                            move |target| {
                                                                navigate_to(
                                                                    target,
                                                                    active,
                                                                    mobile_open,
                                                                    current_url,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(when(
                                                    move || window().width.0 >= 1024.0,
                                                    move || workspace_ui::split_toggle(workspace),
                                                ))
                                        },
                                    ))
                                    .child(topbar(
                                        desktop,
                                        desk,
                                        collapsed,
                                        theme_mode,
                                        auth_username,
                                        logout_busy,
                                        on_cycle_theme,
                                        on_logout,
                                        topbar_palette,
                                    )),
                            )
                            .child(workspace_ui::page_area(
                                workspace,
                                classic_pages,
                                terminal.clone(),
                                Rc::new(move |path| {
                                    let target = files.clone();
                                    if nav.open(Page::Files) {
                                        target.request_path(path);
                                        files_request.update(|seq| *seq = seq.wrapping_add(1));
                                    }
                                }),
                            ))
                            .child(bottom_status_bar(
                                desktop,
                                collapsed,
                                health,
                                monitor_for_bar.clone(),
                            )),
                    )
                    .child({
                        let mobile_select = on_sidebar_select.clone();
                        sheet()
                            .side(Placement::Left)
                            .open(move || Some(mobile_open.get() && !desktop.get()))
                            .auto_focus(true)
                            .close_on_escape(true)
                            .close_on_backdrop_press(true)
                            .accessibility_label(nsh_core::t!("chrome5_sidebar_navigation"))
                            .popup_style(move |s| {
                                s.w(move || px(SIDEBAR_WIDTH.min(window().width.0 * 0.86)))
                                    .h_full()
                                    .bg(move || theme().sidebar)
                                    .border_r_1()
                                    .border_color(move || theme().sidebar_border)
                            })
                            .on_open_change(move |event: &SheetEvent| {
                                if let SheetEvent::OpenChange(false, _) = event {
                                    mobile_open.set(false);
                                }
                            })
                            .child({
                                let mods = mobile_mods.clone();
                                let close = Rc::new(move || mobile_open.set(false));
                                view()
                                    .element_ref(&drawer_ref)
                                    .h_full()
                                    .w_full()
                                    .overflow_hidden()
                                    .child(sidebar_panel(
                                        sidebar,
                                        active,
                                        mods,
                                        true,
                                        mobile_select,
                                        Some(close),
                                    ))
                            })
                    })
            }),
        )
        .child(ops_overlays(ops_for_overlays))
        .child(cron_overlays(cron_for_overlays))
        .child(command_ui::overlay(
            palette,
            move |slug| {
                navigate(slug);
            },
            on_cycle_theme,
            move || {
                refresh_all();
                toasts.push(nsh_core::t!("command_palette.toast_refresh"), Tone::Info);
            },
            move || {
                desk.switch_mode(true);
                toasts.push(nsh_core::t!("command_palette.toast_desktop"), Tone::Info);
            },
        ))
        .child(command_ui::stack(toasts))
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

/// Spawns a task owned by the App root, so leaving a page branch neither
/// cancels an in-flight request nor leaves its busy signal stuck.
fn spawn_root(owner: Owner, future: impl Future<Output = ()> + 'static) {
    owner.run(move || {
        spawn(future);
    });
}

/// 面板根组件：鉴权门控、侧边栏布局、主题切换与路由。
#[component]
pub fn App() -> impl IntoElement {
    // First version is Chinese-only; NSH reads `crates/zaook-web/locales/`.
    set_locale(Locale::parse("zh-CN"));
    interaction::configure_scrollbars();
    let palette_shortcut = interaction::PaletteShortcut::install();
    let app_owner = Owner::current();

    // ---- Auth session (shared with the API client) ----
    let auth_state: Signal<AuthState> = signal(AuthState::Checking);
    let auth_username: Signal<Option<SharedString>> = signal(None);
    let auth_token: Signal<Option<SharedString>> = signal(None);
    let csrf_token: Signal<Option<SharedString>> = signal(None);
    let auth_role: Signal<Option<SharedString>> = signal(None);
    let auth_totp_enabled = signal(false);
    let auth_permissions: Signal<Vec<String>> = signal(Vec::new());
    let session_generation = signal(0_u64);
    let auth = AuthSignals {
        state: auth_state,
        username: auth_username,
        role: auth_role,
        totp_enabled: auth_totp_enabled,
        token: auth_token,
        csrf: csrf_token,
        permissions: auth_permissions,
        session_generation,
    };
    set_auth_signals(auth);

    // ---- Login form ----
    let login_username: Signal<String> = signal(String::new());
    let login_password: Signal<String> = signal(String::new());
    let login_totp_code: Signal<String> = signal(String::new());
    let login_totp_needed = signal(false);
    let login_error = signal(SharedString::from(""));
    let login_busy = signal(false);

    // ---- Onboarding wizard ----
    let ob_step: Signal<u8> = signal(1);
    let ob_username: Signal<String> = signal(String::new());
    let ob_password: Signal<String> = signal(String::new());
    let ob_confirm: Signal<String> = signal(String::new());
    let ob_theme: Signal<ThemeMode> = signal(ThemeMode::System);
    let ob_error = signal(SharedString::from(""));
    let ob_busy = signal(false);
    let ob_health: Signal<Option<HealthData>> = signal(None);
    let ob_health_error: Signal<Option<SharedString>> = signal(None);
    let ob_checking = signal(false);

    // ---- Shell ----
    let active: Signal<Page> = signal(Page::Overview);
    let current_url = signal(SharedString::from("#/overview"));
    let collapsed = signal(false);
    let mobile_open = signal(false);
    let theme_mode: Signal<ThemeMode> = signal(ThemeMode::System);
    let health: Signal<Option<HealthData>> = signal(None);
    let sysinfo: Signal<Option<SystemInfoData>> = signal(None);
    let load_error: Signal<Option<SharedString>> = signal(None);
    let last_updated: Signal<u64> = signal(0);
    let saving = signal(false);
    let save_msg = signal(SharedString::from(""));
    let save_is_error = signal(false);
    let logout_busy = signal(false);

    // ---- Settings: change password + active sessions ----
    let pw_current: Signal<String> = signal(String::new());
    let pw_new: Signal<String> = signal(String::new());
    let pw_confirm: Signal<String> = signal(String::new());
    let pw_msg = signal(SharedString::from(""));
    let pw_is_error = signal(false);
    let pw_busy = signal(false);
    let sessions_items: Signal<Vec<SessionItem>> = signal(Vec::new());
    let sessions_loading = signal(false);
    let sessions_error: Signal<Option<SharedString>> = signal(None);
    let sessions_msg = signal(SharedString::from(""));
    let sessions_is_error = signal(false);
    let revoking_others = signal(false);

    // ---- Settings: account role, TOTP and user management ----
    let acct_setup: Signal<Option<TotpSetupData>> = signal(None);
    let acct_code: Signal<String> = signal(String::new());
    let acct_disable_pw: Signal<String> = signal(String::new());
    let acct_msg = signal(SharedString::from(""));
    let acct_is_error = signal(false);
    let acct_busy = signal(false);
    let users_items: Signal<Vec<crate::pages::UserItem>> = signal(Vec::new());
    let users_loading = signal(false);
    let users_error: Signal<Option<SharedString>> = signal(None);
    let users_msg = signal(SharedString::from(""));
    let users_is_error = signal(false);
    let users_busy = signal(false);
    let users_new_username: Signal<String> = signal(String::new());
    let users_new_password: Signal<String> = signal(String::new());
    let users_new_role: Signal<String> = signal("viewer".to_string());
    let users_reset_target: Signal<Option<i64>> = signal(None);
    let users_reset_password: Signal<String> = signal(String::new());

    // ---- Audit logs ----
    let audit_items: Signal<Vec<AuditLogItem>> = signal(Vec::new());
    let audit_total: Signal<u64> = signal(0);
    let audit_page: Signal<u64> = signal(1);
    let audit_page_size: Signal<u64> = signal(AUDIT_PAGE_SIZE);
    let audit_action: Signal<usize> = signal(0);
    let audit_loading = signal(false);
    let audit_error: Signal<Option<SharedString>> = signal(None);
    let audit_seq: Signal<u64> = signal(0);

    // ---- Settings: RBAC roles, API keys and login logs ----
    let roles_items: Signal<Vec<RoleItem>> = signal(Vec::new());
    let roles_catalog: Signal<Vec<PermissionPoint>> = signal(Vec::new());
    let roles_loading = signal(false);
    let roles_error: Signal<Option<SharedString>> = signal(None);
    let roles_msg = signal(SharedString::from(""));
    let roles_is_error = signal(false);
    let roles_busy = signal(false);
    let roles_modal_open = signal(false);
    let roles_editing_id: Signal<Option<i64>> = signal(None);
    let roles_form_name = signal(String::new());
    let roles_form_desc = signal(String::new());
    let roles_form_perms: Signal<Vec<String>> = signal(Vec::new());

    let api_keys_items: Signal<Vec<ApiKeyItem>> = signal(Vec::new());
    let api_keys_loading = signal(false);
    let api_keys_error: Signal<Option<SharedString>> = signal(None);
    let api_keys_msg = signal(SharedString::from(""));
    let api_keys_is_error = signal(false);
    let api_keys_busy = signal(false);
    let api_keys_create_open = signal(false);
    let api_keys_form_name = signal(String::new());
    let api_keys_form_role = signal("viewer".to_string());
    let api_keys_form_scopes: Signal<Vec<String>> = signal(Vec::new());
    let api_keys_form_expiry = signal(String::new());
    let api_keys_created: Signal<Option<ApiKeyCreated>> = signal(None);
    let api_keys_confirm: Signal<Option<ApiKeyConfirm>> = signal(None);

    let login_logs_items: Signal<Vec<LoginLogItem>> = signal(Vec::new());
    let login_logs_total = signal(0_u64);
    let login_logs_page = signal(1_u64);
    let login_logs_page_size = signal(LOGIN_LOG_PAGE_SIZE);
    let login_logs_loading = signal(false);
    let login_logs_error: Signal<Option<SharedString>> = signal(None);
    let login_logs_filter_result = signal(String::new());
    let login_logs_filter_ip = signal(String::new());
    let login_logs_filter_range = signal(String::new());
    let login_logs_seq = signal(0_u64);

    let palette = command_ui::PaletteState::new();
    let toasts = command_ui::ToastState::new();
    let desktop = computed(move || window().width.0 >= 760.0);
    let desktop_mode = signal(desktop_ui::desktop_optin());
    let desktop_wallpaper = signal(desktop_ui::load_wallpaper());
    let desktop_state = signal(DesktopState::new());
    let desk = Desktop::new(desktop, desktop_mode, desktop_state, desktop_wallpaper);
    let nav = NavSignals {
        page: active,
        mobile_open,
        current_url,
        desk,
        container_request: signal(0),
    };
    set_nav_signals(nav);
    let wide = computed(move || {
        let sidebar_w = if desktop.get() {
            if collapsed.get() {
                SIDEBAR_COLLAPSED_WIDTH
            } else {
                SIDEBAR_WIDTH
            }
        } else {
            0.0
        };
        window().width.0 - sidebar_w >= 840.0
    });

    // Refresh health + system info (overview page).
    let refresh_all = move || {
        load_error.set(None);
        spawn_root(app_owner, async move {
            let mut errors: Vec<String> = Vec::new();
            match api_get_authed::<HealthData>("/api/v1/health").await {
                Ok(v) => health.set(Some(v)),
                Err(e) => errors.push(e),
            }
            match api_get_authed::<SystemInfoData>("/api/v1/system/info").await {
                Ok(v) => sysinfo.set(Some(v)),
                Err(e) => errors.push(e),
            }
            if errors.is_empty() {
                load_error.set(None);
                last_updated.set(now_ms());
            } else {
                load_error.set(Some(SharedString::from(errors.join("; "))));
            }
        });
    };

    let refresh_sysinfo = move || {
        spawn_root(app_owner, async move {
            match api_get_authed::<SystemInfoData>("/api/v1/system/info").await {
                Ok(v) => sysinfo.set(Some(v)),
                Err(e) => load_error.set(Some(SharedString::from(e))),
            }
        });
    };

    // Persist a theme choice to the backend, then apply + notify.
    let save_theme = move |mode: ThemeMode| {
        if saving.get_untracked() {
            return;
        }
        saving.set(true);
        save_msg.set(SharedString::from(""));
        save_is_error.set(false);
        spawn_root(app_owner, async move {
            match api_put_settings(&json!({ "ui.theme": mode.as_str() })).await {
                Ok(settings) => {
                    let applied = ThemeMode::parse(&settings.ui_theme);
                    theme_mode.set(applied);
                    applied.apply();
                    save_is_error.set(false);
                    save_msg.set(SharedString::from(nsh_core::t!("settings.saved")));
                    toasts.push(
                        nsh_core::t!("command_palette.toast_theme", mode = applied.label()),
                        Tone::Success,
                    );
                }
                Err(e) => {
                    save_is_error.set(true);
                    save_msg.set(SharedString::from(nsh_core::t!(
                        "settings.save_failed",
                        detail = e.clone()
                    )));
                    toasts.push(
                        nsh_core::t!("settings.save_failed", detail = e),
                        Tone::Danger,
                    );
                }
            }
            saving.set(false);
        });
    };
    let cycle_theme = move || save_theme(theme_mode.get_untracked().next());

    // Step 1 of onboarding: public health self-check.
    let check_ob_health = move || {
        if ob_checking.get_untracked() {
            return;
        }
        ob_checking.set(true);
        ob_health_error.set(None);
        spawn_root(app_owner, async move {
            match api_get::<HealthData>("/api/v1/health").await {
                Ok(data) => {
                    ob_health.set(Some(data));
                    ob_health_error.set(None);
                }
                Err(err) => {
                    ob_health.set(None);
                    ob_health_error.set(Some(SharedString::from(err)));
                }
            }
            ob_checking.set(false);
        });
    };

    // Step 3 of onboarding: instant theme preview.
    let preview_theme = move |mode: ThemeMode| {
        ob_theme.set(mode);
        mode.apply();
    };

    // POST /api/v1/auth/login（支持 TOTP 两步验证码）
    let submit_login = move || {
        if login_busy.get_untracked() {
            return;
        }
        let username = login_username.get_untracked().trim().to_string();
        let password = login_password.get_untracked();
        let totp_needed = login_totp_needed.get_untracked();
        let totp_code = login_totp_code.get_untracked().trim().to_string();
        if username.is_empty() {
            login_error.set(SharedString::from(nsh_core::t!(
                "auth.login.username_required"
            )));
            return;
        }
        if password.is_empty() {
            login_error.set(SharedString::from(nsh_core::t!(
                "auth.login.password_required"
            )));
            return;
        }
        if totp_needed && !interaction::valid_code(&totp_code) {
            login_error.set(SharedString::from(nsh_core::t!("auth.login.totp_required")));
            return;
        }
        login_error.set(SharedString::from(""));
        login_busy.set(true);
        spawn_root(app_owner, async move {
            let mut body = json!({ "username": username, "password": password });
            if totp_needed {
                body["totp_code"] = json!(totp_code);
            }
            match api_send("POST", "/api/v1/auth/login", Some(&body), None, None).await {
                Ok((status, text)) => {
                    if (200..300).contains(&status) {
                        match serde_json::from_str::<ApiEnvelope<AuthSessionData>>(&text) {
                            Ok(envelope) => {
                                apply_session(auth, envelope.data);
                                login_password.set(String::new());
                                login_totp_code.set(String::new());
                                login_totp_needed.set(false);
                                login_error.set(SharedString::from(""));
                                login_busy.set(false);
                                navigate_to(Page::Overview, active, mobile_open, current_url);
                            }
                            Err(err) => {
                                login_busy.set(false);
                                login_error.set(SharedString::from(format!(
                                    "response decode error: {err}"
                                )));
                            }
                        }
                    } else {
                        let code = serde_json::from_str::<ApiErrorEnvelope>(&text)
                            .map(|e| e.error.code)
                            .unwrap_or_default();
                        if code == "totp_required" {
                            login_totp_needed.set(true);
                        }
                        if totp_needed {
                            login_totp_code.set(String::new());
                        }
                        login_busy.set(false);
                        login_error.set(SharedString::from(decode_api_error(status, &text)));
                    }
                }
                Err(err) => {
                    login_busy.set(false);
                    login_error.set(SharedString::from(err));
                }
            }
        });
    };

    // POST /api/v1/onboarding/setup
    let submit_onboarding = move || {
        if ob_busy.get_untracked() {
            return;
        }
        let username = ob_username.get_untracked().trim().to_string();
        let password = ob_password.get_untracked();
        let chosen_theme = ob_theme.get_untracked();
        let name_len = username.chars().count();
        if !(3..=32).contains(&name_len) {
            ob_error.set(SharedString::from(nsh_core::t!(
                "auth.onboarding.admin.error_username"
            )));
            ob_step.set(2);
            return;
        }
        if password.chars().count() < 8 {
            ob_error.set(SharedString::from(nsh_core::t!(
                "auth.onboarding.admin.error_password"
            )));
            ob_step.set(2);
            return;
        }
        if ob_confirm.get_untracked() != password {
            ob_error.set(SharedString::from(nsh_core::t!(
                "auth.onboarding.admin.error_password_mismatch"
            )));
            ob_step.set(2);
            return;
        }
        ob_error.set(SharedString::from(""));
        ob_busy.set(true);
        spawn_root(app_owner, async move {
            let body = json!({
                "username": username,
                "password": password,
                "theme": chosen_theme.as_str(),
            });
            match api_request::<AuthSessionData>(
                "POST",
                "/api/v1/onboarding/setup",
                Some(&body),
                None,
                None,
            )
            .await
            {
                Ok(data) => {
                    chosen_theme.apply();
                    theme_mode.set(chosen_theme);
                    apply_session(auth, data);
                    ob_password.set(String::new());
                    ob_confirm.set(String::new());
                    ob_busy.set(false);
                    ob_error.set(SharedString::from(""));
                    navigate_to(Page::Overview, active, mobile_open, current_url);
                }
                Err(err) => {
                    ob_busy.set(false);
                    ob_error.set(SharedString::from(err));
                }
            }
        });
    };

    // POST /api/v1/auth/password
    let change_password = move || {
        if pw_busy.get_untracked() {
            return;
        }
        let current = pw_current.get_untracked();
        let new_password = pw_new.get_untracked();
        if current.is_empty() {
            pw_is_error.set(true);
            pw_msg.set(SharedString::from(nsh_core::t!(
                "settings.password_error_current_required"
            )));
            return;
        }
        if new_password.chars().count() < 8 {
            pw_is_error.set(true);
            pw_msg.set(SharedString::from(nsh_core::t!(
                "settings.password_error_new_length"
            )));
            return;
        }
        if new_password != pw_confirm.get_untracked() {
            pw_is_error.set(true);
            pw_msg.set(SharedString::from(nsh_core::t!(
                "settings.password_error_mismatch"
            )));
            return;
        }
        pw_is_error.set(false);
        pw_msg.set(SharedString::from(""));
        pw_busy.set(true);
        spawn_root(app_owner, async move {
            let body = json!({
                "current_password": current,
                "new_password": new_password,
            });
            match api_post_ok_authed("/api/v1/auth/password", &body).await {
                Ok(()) => {
                    pw_current.set(String::new());
                    pw_new.set(String::new());
                    pw_confirm.set(String::new());
                    pw_is_error.set(false);
                    pw_msg.set(SharedString::from(nsh_core::t!(
                        "settings.password_success"
                    )));
                }
                Err(err) => {
                    pw_is_error.set(true);
                    pw_msg.set(SharedString::from(err));
                }
            }
            pw_busy.set(false);
        });
    };

    // POST /api/v1/auth/totp/setup
    let totp_setup = move || {
        if acct_busy.get_untracked() {
            return;
        }
        acct_busy.set(true);
        acct_msg.set(SharedString::from(""));
        acct_is_error.set(false);
        spawn_root(app_owner, async move {
            match api_post_authed::<TotpSetupData>("/api/v1/auth/totp/setup", &json!({})).await {
                Ok(data) => {
                    acct_code.set(String::new());
                    acct_setup.set(Some(data));
                    acct_msg.set(SharedString::from(nsh_core::t!("settings.totp_setup_ok")));
                    acct_is_error.set(false);
                }
                Err(err) => {
                    acct_msg.set(SharedString::from(err));
                    acct_is_error.set(true);
                }
            }
            acct_busy.set(false);
        });
    };

    // POST /api/v1/auth/totp/enable
    let totp_enable = move || {
        if acct_busy.get_untracked() {
            return;
        }
        let code = acct_code.get_untracked().trim().to_string();
        if !interaction::valid_code(&code) {
            acct_msg.set(SharedString::from(nsh_core::t!(
                "settings.totp_code_required"
            )));
            acct_is_error.set(true);
            return;
        }
        acct_busy.set(true);
        acct_msg.set(SharedString::from(""));
        acct_is_error.set(false);
        spawn_root(app_owner, async move {
            match api_post_ok_authed("/api/v1/auth/totp/enable", &json!({ "code": code })).await {
                Ok(()) => {
                    auth.totp_enabled.set(true);
                    acct_setup.set(None);
                    acct_code.set(String::new());
                    acct_is_error.set(false);
                    acct_msg.set(SharedString::from(nsh_core::t!("settings.totp_enabled_ok")));
                }
                Err(err) => {
                    acct_code.set(String::new());
                    acct_msg.set(SharedString::from(err));
                    acct_is_error.set(true);
                }
            }
            acct_busy.set(false);
        });
    };

    // POST /api/v1/auth/totp/disable
    let totp_disable = move || {
        if acct_busy.get_untracked() {
            return;
        }
        let password = acct_disable_pw.get_untracked();
        if password.is_empty() {
            acct_msg.set(SharedString::from(nsh_core::t!(
                "settings.totp_password_required"
            )));
            acct_is_error.set(true);
            return;
        }
        acct_busy.set(true);
        acct_msg.set(SharedString::from(""));
        acct_is_error.set(false);
        spawn_root(app_owner, async move {
            match api_post_ok_authed(
                "/api/v1/auth/totp/disable",
                &json!({ "password": password }),
            )
            .await
            {
                Ok(()) => {
                    auth.totp_enabled.set(false);
                    acct_disable_pw.set(String::new());
                    acct_is_error.set(false);
                    acct_msg.set(SharedString::from(nsh_core::t!(
                        "settings.totp_disabled_ok"
                    )));
                }
                Err(err) => {
                    acct_msg.set(SharedString::from(err));
                    acct_is_error.set(true);
                }
            }
            acct_busy.set(false);
        });
    };

    // GET /api/v1/users
    let load_users = move || {
        if users_loading.get_untracked() {
            return;
        }
        users_loading.set(true);
        users_error.set(None);
        spawn_root(app_owner, async move {
            match api_get_authed::<UserListData>("/api/v1/users").await {
                Ok(data) => {
                    users_items.set(data.items);
                    users_error.set(None);
                }
                Err(err) => {
                    users_error.set(Some(SharedString::from(err)));
                }
            }
            users_loading.set(false);
        });
    };

    // POST /api/v1/users
    let create_user = move || {
        if users_busy.get_untracked() {
            return;
        }
        let username = users_new_username.get_untracked().trim().to_string();
        let password = users_new_password.get_untracked();
        let role = users_new_role.get_untracked();
        if !(3..=32).contains(&username.chars().count())
            || !username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            users_is_error.set(true);
            users_msg.set(SharedString::from(nsh_core::t!(
                "settings.users_error_username"
            )));
            return;
        }
        if password.chars().count() < 8 {
            users_is_error.set(true);
            users_msg.set(SharedString::from(nsh_core::t!(
                "settings.users_error_password"
            )));
            return;
        }
        users_busy.set(true);
        users_msg.set(SharedString::from(""));
        users_is_error.set(false);
        spawn_root(app_owner, async move {
            match api_post_ok_authed(
                "/api/v1/users",
                &json!({ "username": username, "password": password, "role": role }),
            )
            .await
            {
                Ok(()) => {
                    users_new_username.set(String::new());
                    users_new_password.set(String::new());
                    users_is_error.set(false);
                    users_msg.set(SharedString::from(nsh_core::t!("settings.users_created")));
                    if let Ok(data) = api_get_authed::<UserListData>("/api/v1/users").await {
                        users_items.set(data.items);
                    }
                }
                Err(err) => {
                    users_is_error.set(true);
                    users_msg.set(SharedString::from(err));
                }
            }
            users_busy.set(false);
        });
    };

    // PUT /api/v1/users/{id}
    let set_user_role = move |id: i64, role: String| {
        if users_busy.get_untracked() {
            return;
        }
        users_busy.set(true);
        users_msg.set(SharedString::from(""));
        users_is_error.set(false);
        spawn_root(app_owner, async move {
            let path = format!("/api/v1/users/{id}");
            match api_put_authed::<serde_json::Value>(&path, &json!({ "role": role })).await {
                Ok(_) => {
                    users_is_error.set(false);
                    users_msg.set(SharedString::from(nsh_core::t!(
                        "settings.users_role_changed"
                    )));
                    if let Ok(data) = api_get_authed::<UserListData>("/api/v1/users").await {
                        users_items.set(data.items);
                    }
                }
                Err(err) => {
                    users_is_error.set(true);
                    users_msg.set(SharedString::from(err));
                }
            }
            users_busy.set(false);
        });
    };

    // DELETE /api/v1/users/{id}
    let delete_user = move |id: i64| {
        if users_busy.get_untracked() {
            return;
        }
        users_busy.set(true);
        users_msg.set(SharedString::from(""));
        users_is_error.set(false);
        spawn_root(app_owner, async move {
            let path = format!("/api/v1/users/{id}");
            match api_delete_ok_authed(&path).await {
                Ok(()) => {
                    users_is_error.set(false);
                    users_msg.set(SharedString::from(nsh_core::t!("settings.users_deleted")));
                    if let Ok(data) = api_get_authed::<UserListData>("/api/v1/users").await {
                        users_items.set(data.items);
                    }
                }
                Err(err) => {
                    users_is_error.set(true);
                    users_msg.set(SharedString::from(err));
                }
            }
            users_busy.set(false);
        });
    };

    let begin_reset = move |id: i64| {
        users_reset_target.set(Some(id));
        users_reset_password.set(String::new());
        users_msg.set(SharedString::from(""));
        users_is_error.set(false);
    };

    let cancel_reset = move || {
        users_reset_target.set(None);
        users_reset_password.set(String::new());
    };

    // POST /api/v1/users/{id}/password
    let reset_password_cb = move |id: i64| {
        if users_busy.get_untracked() {
            return;
        }
        let password = users_reset_password.get_untracked();
        if password.chars().count() < 8 {
            users_is_error.set(true);
            users_msg.set(SharedString::from(nsh_core::t!(
                "settings.users_error_password"
            )));
            return;
        }
        users_busy.set(true);
        users_msg.set(SharedString::from(""));
        users_is_error.set(false);
        spawn_root(app_owner, async move {
            let path = format!("/api/v1/users/{id}/password");
            match api_post_ok_authed(&path, &json!({ "new_password": password })).await {
                Ok(()) => {
                    users_reset_target.set(None);
                    users_reset_password.set(String::new());
                    users_is_error.set(false);
                    users_msg.set(SharedString::from(nsh_core::t!(
                        "settings.users_reset_done"
                    )));
                }
                Err(err) => {
                    users_is_error.set(true);
                    users_msg.set(SharedString::from(err));
                }
            }
            users_busy.set(false);
        });
    };

    // ---- RBAC: roles ----
    let load_roles = move || {
        if roles_loading.get_untracked() {
            return;
        }
        roles_loading.set(true);
        roles_error.set(None);
        spawn_root(app_owner, async move {
            match api_get_authed::<RoleListData>("/api/v1/roles").await {
                Ok(data) => {
                    roles_items.set(data.items);
                    roles_error.set(None);
                }
                Err(err) => roles_error.set(Some(SharedString::from(err))),
            }
            if roles_catalog.get_untracked().is_empty()
                && let Ok(data) =
                    api_get_authed::<PermissionListData>("/api/v1/roles/permissions").await
            {
                roles_catalog.set(data.items);
            }
            roles_loading.set(false);
        });
    };

    let open_role_create = move || {
        roles_editing_id.set(None);
        roles_form_name.set(String::new());
        roles_form_desc.set(String::new());
        roles_form_perms.set(Vec::new());
        roles_msg.set(SharedString::from(""));
        roles_is_error.set(false);
        roles_modal_open.set(true);
    };

    let open_role_edit = move |role: RoleItem| {
        roles_editing_id.set(Some(role.id));
        roles_form_name.set(role.name.clone());
        roles_form_desc.set(role.description.clone());
        let perms = if role.permissions.iter().any(|p| p == "*") {
            roles_catalog
                .get_untracked()
                .into_iter()
                .map(|p| p.code)
                .collect()
        } else {
            role.permissions.clone()
        };
        roles_form_perms.set(perms);
        roles_msg.set(SharedString::from(""));
        roles_is_error.set(false);
        roles_modal_open.set(true);
    };

    let open_role_copy = move |role: RoleItem| {
        roles_editing_id.set(None);
        roles_form_name.set(format!("{}-copy", role.name));
        roles_form_desc.set(role.description.clone());
        let perms = if role.permissions.iter().any(|p| p == "*") {
            roles_catalog
                .get_untracked()
                .into_iter()
                .map(|p| p.code)
                .collect()
        } else {
            role.permissions.clone()
        };
        roles_form_perms.set(perms);
        roles_msg.set(SharedString::from(""));
        roles_is_error.set(false);
        roles_modal_open.set(true);
    };

    let close_role_modal = move || {
        roles_modal_open.set(false);
    };

    let save_role = move || {
        if roles_busy.get_untracked() {
            return;
        }
        let name = roles_form_name.get_untracked().trim().to_string();
        if name.is_empty() {
            roles_is_error.set(true);
            roles_msg.set(SharedString::from(nsh_core::t!("rbac.roles_error_name")));
            return;
        }
        let description = roles_form_desc.get_untracked().trim().to_string();
        let permissions = roles_form_perms.get_untracked();
        let editing = roles_editing_id.get_untracked();
        roles_busy.set(true);
        roles_msg.set(SharedString::from(""));
        roles_is_error.set(false);
        spawn_root(app_owner, async move {
            let body = json!({
                "name": name,
                "description": description,
                "permissions": permissions,
            });
            let result = match editing {
                Some(id) => {
                    let path = format!("/api/v1/roles/{id}");
                    api_put_authed::<serde_json::Value>(&path, &body).await
                }
                None => api_post_authed::<serde_json::Value>("/api/v1/roles", &body).await,
            };
            match result {
                Ok(_) => {
                    roles_modal_open.set(false);
                    roles_is_error.set(false);
                    roles_msg.set(SharedString::from(nsh_core::t!("rbac.roles_saved")));
                    if let Ok(data) = api_get_authed::<RoleListData>("/api/v1/roles").await {
                        roles_items.set(data.items);
                    }
                }
                Err(err) => {
                    roles_is_error.set(true);
                    roles_msg.set(SharedString::from(err));
                }
            }
            roles_busy.set(false);
        });
    };

    let delete_role = move |id: i64| {
        if roles_busy.get_untracked() {
            return;
        }
        roles_busy.set(true);
        roles_msg.set(SharedString::from(""));
        roles_is_error.set(false);
        spawn_root(app_owner, async move {
            let path = format!("/api/v1/roles/{id}");
            match api_delete_ok_authed(&path).await {
                Ok(()) => {
                    roles_is_error.set(false);
                    roles_msg.set(SharedString::from(nsh_core::t!("rbac.roles_deleted")));
                    if let Ok(data) = api_get_authed::<RoleListData>("/api/v1/roles").await {
                        roles_items.set(data.items);
                    }
                }
                Err(err) => {
                    roles_is_error.set(true);
                    roles_msg.set(SharedString::from(err));
                }
            }
            roles_busy.set(false);
        });
    };

    // ---- RBAC: API keys ----
    let load_api_keys = move || {
        if api_keys_loading.get_untracked() {
            return;
        }
        api_keys_loading.set(true);
        api_keys_error.set(None);
        spawn_root(app_owner, async move {
            match api_get_authed::<ApiKeyListData>("/api/v1/api-keys").await {
                Ok(data) => {
                    api_keys_items.set(data.items);
                    api_keys_error.set(None);
                }
                Err(err) => api_keys_error.set(Some(SharedString::from(err))),
            }
            api_keys_loading.set(false);
        });
    };

    let open_api_key_create = move || {
        let default_role = roles_items
            .get_untracked()
            .into_iter()
            .find(|role| role.name == "viewer")
            .map(|role| role.name)
            .unwrap_or_else(|| "viewer".to_string());
        api_keys_form_name.set(String::new());
        api_keys_form_role.set(default_role);
        api_keys_form_scopes.set(Vec::new());
        api_keys_form_expiry.set(String::new());
        api_keys_msg.set(SharedString::from(""));
        api_keys_is_error.set(false);
        api_keys_create_open.set(true);
    };

    let close_api_key_create = move || {
        api_keys_create_open.set(false);
    };

    let create_api_key = move || {
        if api_keys_busy.get_untracked() {
            return;
        }
        let name = api_keys_form_name.get_untracked().trim().to_string();
        if name.is_empty() {
            api_keys_is_error.set(true);
            api_keys_msg.set(SharedString::from(nsh_core::t!("rbac.api_key_error_name")));
            return;
        }
        let expiry_raw = api_keys_form_expiry.get_untracked().trim().to_string();
        let days: i64 = if expiry_raw.is_empty() {
            0
        } else {
            match expiry_raw.parse::<i64>() {
                Ok(value) if value >= 0 => value,
                _ => {
                    api_keys_is_error.set(true);
                    api_keys_msg.set(SharedString::from(nsh_core::t!(
                        "rbac.api_key_error_expiry"
                    )));
                    return;
                }
            }
        };
        let expires_at = if days > 0 {
            Some((now_ms() / 1000) as i64 + days * 86_400)
        } else {
            None
        };
        let role = api_keys_form_role.get_untracked();
        let scopes = api_keys_form_scopes.get_untracked();
        api_keys_busy.set(true);
        api_keys_msg.set(SharedString::from(""));
        api_keys_is_error.set(false);
        spawn_root(app_owner, async move {
            let body = json!({
                "name": name,
                "role": role,
                "scopes": scopes,
                "expires_at": expires_at,
            });
            match api_post_authed::<ApiKeyCreated>("/api/v1/api-keys", &body).await {
                Ok(created) => {
                    api_keys_create_open.set(false);
                    api_keys_created.set(Some(created));
                    api_keys_is_error.set(false);
                    api_keys_msg.set(SharedString::from(""));
                    if let Ok(data) = api_get_authed::<ApiKeyListData>("/api/v1/api-keys").await {
                        api_keys_items.set(data.items);
                    }
                }
                Err(err) => {
                    api_keys_is_error.set(true);
                    api_keys_msg.set(SharedString::from(err));
                }
            }
            api_keys_busy.set(false);
        });
    };

    let dismiss_api_key_created = move || {
        api_keys_created.set(None);
        api_keys_msg.set(SharedString::from(nsh_core::t!("rbac.api_key_created")));
        api_keys_is_error.set(false);
    };

    let request_api_key_confirm = move |action: ApiKeyConfirm| {
        api_keys_confirm.set(Some(action));
        api_keys_msg.set(SharedString::from(""));
        api_keys_is_error.set(false);
    };

    let cancel_api_key_confirm = move || {
        api_keys_confirm.set(None);
    };

    let confirm_api_key_action = move || {
        if api_keys_busy.get_untracked() {
            return;
        }
        let Some(action) = api_keys_confirm.get_untracked() else {
            return;
        };
        api_keys_busy.set(true);
        api_keys_msg.set(SharedString::from(""));
        api_keys_is_error.set(false);
        spawn_root(app_owner, async move {
            let result = match &action {
                ApiKeyConfirm::Revoke(item) => {
                    let path = format!("/api/v1/api-keys/{}/revoke", item.id);
                    api_post_ok_authed(&path, &json!({})).await
                }
                ApiKeyConfirm::Delete(item) => {
                    let path = format!("/api/v1/api-keys/{}", item.id);
                    api_delete_ok_authed(&path).await
                }
            };
            match result {
                Ok(()) => {
                    api_keys_confirm.set(None);
                    api_keys_is_error.set(false);
                    let key = match &action {
                        ApiKeyConfirm::Revoke(_) => "rbac.api_key_revoked_ok",
                        ApiKeyConfirm::Delete(_) => "rbac.api_key_deleted_ok",
                    };
                    api_keys_msg.set(SharedString::from(nsh_core::t!(key)));
                    if let Ok(data) = api_get_authed::<ApiKeyListData>("/api/v1/api-keys").await {
                        api_keys_items.set(data.items);
                    }
                }
                Err(err) => {
                    api_keys_confirm.set(None);
                    api_keys_is_error.set(true);
                    api_keys_msg.set(SharedString::from(err));
                }
            }
            api_keys_busy.set(false);
        });
    };

    // ---- RBAC: login logs ----
    let load_login_logs = move |page: u64| {
        let page = page.max(1);
        let seq = login_logs_seq.get_untracked() + 1;
        login_logs_seq.set(seq);
        login_logs_loading.set(true);
        login_logs_error.set(None);
        spawn_root(app_owner, async move {
            let result = login_logs_filter_result.get_untracked();
            let ip = login_logs_filter_ip.get_untracked().trim().to_string();
            let range = login_logs_filter_range.get_untracked();
            let now = (now_ms() / 1000) as i64;
            let from = match range.as_str() {
                "1h" => Some(now - 3600),
                "24h" => Some(now - 86_400),
                "7d" => Some(now - 7 * 86_400),
                "30d" => Some(now - 30 * 86_400),
                _ => None,
            };
            let mut path =
                format!("/api/v1/auth/login-logs?page={page}&page_size={LOGIN_LOG_PAGE_SIZE}");
            if !result.is_empty() {
                path.push_str("&result=");
                path.push_str(&result);
            }
            if !ip.is_empty() {
                path.push_str("&ip=");
                path.push_str(&encode_segment(&ip));
            }
            if let Some(from) = from {
                path.push_str(&format!("&from={from}"));
            }
            match api_get_authed::<LoginLogListData>(&path).await {
                Ok(data) => {
                    if login_logs_seq.get_untracked() != seq {
                        return;
                    }
                    let size = if data.page_size > 0 {
                        data.page_size
                    } else {
                        LOGIN_LOG_PAGE_SIZE
                    };
                    login_logs_items.set(data.items);
                    login_logs_total.set(data.total);
                    login_logs_page.set(if data.page > 0 { data.page } else { page });
                    login_logs_page_size.set(size);
                    login_logs_loading.set(false);
                }
                Err(err) => {
                    if login_logs_seq.get_untracked() != seq {
                        return;
                    }
                    login_logs_error.set(Some(SharedString::from(err)));
                    login_logs_loading.set(false);
                }
            }
        });
    };

    // GET /api/v1/auth/sessions
    let load_sessions = move || {
        if sessions_loading.get_untracked() {
            return;
        }
        sessions_loading.set(true);
        sessions_error.set(None);
        spawn_root(app_owner, async move {
            match fetch_sessions().await {
                Ok(items) => {
                    sessions_items.set(items);
                    sessions_error.set(None);
                }
                Err(err) => {
                    sessions_error.set(Some(SharedString::from(err)));
                }
            }
            sessions_loading.set(false);
        });
    };

    // DELETE /api/v1/auth/sessions/{id}
    let revoke_session = move |id: String| {
        sessions_msg.set(SharedString::from(""));
        sessions_is_error.set(false);
        spawn_root(app_owner, async move {
            let path = format!("/api/v1/auth/sessions/{id}");
            match api_delete_ok_authed(&path).await {
                Ok(()) => {
                    sessions_is_error.set(false);
                    sessions_msg.set(SharedString::from(nsh_core::t!("settings.sessions_kicked")));
                    match fetch_sessions().await {
                        Ok(items) => {
                            sessions_items.set(items);
                            sessions_error.set(None);
                        }
                        Err(err) => sessions_error.set(Some(SharedString::from(err))),
                    }
                }
                Err(err) => {
                    sessions_is_error.set(true);
                    sessions_msg.set(SharedString::from(nsh_core::t!(
                        "settings.sessions_action_error",
                        detail = err
                    )));
                }
            }
        });
    };

    // POST /api/v1/auth/sessions/revoke-others
    let revoke_others = move || {
        if revoking_others.get_untracked() {
            return;
        }
        revoking_others.set(true);
        sessions_msg.set(SharedString::from(""));
        sessions_is_error.set(false);
        spawn_root(app_owner, async move {
            match api_post_ok_authed("/api/v1/auth/sessions/revoke-others", &json!({})).await {
                Ok(()) => {
                    sessions_is_error.set(false);
                    sessions_msg.set(SharedString::from(nsh_core::t!(
                        "settings.sessions_kicked_others"
                    )));
                    match fetch_sessions().await {
                        Ok(items) => {
                            sessions_items.set(items);
                            sessions_error.set(None);
                        }
                        Err(err) => sessions_error.set(Some(SharedString::from(err))),
                    }
                }
                Err(err) => {
                    sessions_is_error.set(true);
                    sessions_msg.set(SharedString::from(nsh_core::t!(
                        "settings.sessions_action_error",
                        detail = err
                    )));
                }
            }
            revoking_others.set(false);
        });
    };

    // GET /api/v1/audit/logs?page=&page_size=&action=
    let fetch_audit = move |action_index: usize, page: u64| {
        let index = action_index.min(AUDIT_ACTIONS.len() - 1);
        let page = page.max(1);
        let seq = audit_seq.get_untracked() + 1;
        audit_seq.set(seq);
        audit_action.set(index);
        audit_page.set(page);
        audit_error.set(None);
        audit_loading.set(true);
        spawn_root(app_owner, async move {
            let action = AUDIT_ACTIONS[index].0;
            let mut path = format!("/api/v1/audit/logs?page={page}&page_size={AUDIT_PAGE_SIZE}");
            if !action.is_empty() {
                path.push_str("&action=");
                path.push_str(action);
            }
            match api_get_authed::<AuditLogsData>(&path).await {
                Ok(data) => {
                    if audit_seq.get_untracked() != seq {
                        return;
                    }
                    let size = if data.page_size > 0 {
                        data.page_size
                    } else {
                        AUDIT_PAGE_SIZE
                    };
                    let effective_page = if data.page > 0 { data.page } else { page };
                    audit_items.set(data.items);
                    audit_total.set(data.total);
                    audit_page_size.set(size);
                    audit_page.set(effective_page);
                    audit_error.set(None);
                    audit_loading.set(false);
                }
                Err(err) => {
                    if audit_seq.get_untracked() != seq {
                        return;
                    }
                    audit_error.set(Some(SharedString::from(err)));
                    audit_loading.set(false);
                }
            }
        });
    };

    // Topbar logout: POST /api/v1/auth/logout, then clear all local state.
    let logout = move || {
        if logout_busy.get_untracked() {
            return;
        }
        logout_busy.set(true);
        spawn_root(app_owner, async move {
            let token = session_token();
            let csrf = session_csrf();
            let _ = api_request_ok(
                "POST",
                "/api/v1/auth/logout",
                Some(&json!({})),
                token.as_deref(),
                csrf.as_deref(),
            )
            .await;
            let seq = audit_seq.get_untracked() + 1;
            audit_seq.set(seq);
            bump_session_generation();
            crate::monitor::stop_metrics_socket();
            auth.token.set(None);
            auth.csrf.set(None);
            auth.username.set(None);
            logout_busy.set(false);
            health.set(None);
            sysinfo.set(None);
            load_error.set(None);
            last_updated.set(0);
            saving.set(false);
            save_msg.set(SharedString::from(""));
            save_is_error.set(false);
            login_username.set(String::new());
            login_password.set(String::new());
            login_totp_code.set(String::new());
            login_totp_needed.set(false);
            login_error.set(SharedString::from(""));
            login_busy.set(false);
            auth.role.set(None);
            auth.totp_enabled.set(false);
            acct_setup.set(None);
            acct_code.set(String::new());
            acct_disable_pw.set(String::new());
            acct_msg.set(SharedString::from(""));
            acct_is_error.set(false);
            acct_busy.set(false);
            auth.permissions.set(Vec::new());
            roles_items.set(Vec::new());
            roles_catalog.set(Vec::new());
            roles_loading.set(false);
            roles_error.set(None);
            roles_msg.set(SharedString::from(""));
            roles_is_error.set(false);
            roles_busy.set(false);
            roles_modal_open.set(false);
            roles_editing_id.set(None);
            roles_form_name.set(String::new());
            roles_form_desc.set(String::new());
            roles_form_perms.set(Vec::new());
            api_keys_items.set(Vec::new());
            api_keys_loading.set(false);
            api_keys_error.set(None);
            api_keys_msg.set(SharedString::from(""));
            api_keys_is_error.set(false);
            api_keys_busy.set(false);
            api_keys_create_open.set(false);
            api_keys_form_name.set(String::new());
            api_keys_form_role.set("viewer".to_string());
            api_keys_form_scopes.set(Vec::new());
            api_keys_form_expiry.set(String::new());
            api_keys_created.set(None);
            api_keys_confirm.set(None);
            login_logs_items.set(Vec::new());
            login_logs_total.set(0);
            login_logs_page.set(1);
            login_logs_page_size.set(LOGIN_LOG_PAGE_SIZE);
            login_logs_loading.set(false);
            login_logs_error.set(None);
            login_logs_filter_result.set(String::new());
            login_logs_filter_ip.set(String::new());
            login_logs_filter_range.set(String::new());
            users_items.set(Vec::new());
            users_loading.set(false);
            users_error.set(None);
            users_msg.set(SharedString::from(""));
            users_is_error.set(false);
            users_busy.set(false);
            users_new_username.set(String::new());
            users_new_password.set(String::new());
            users_new_role.set("viewer".to_string());
            users_reset_target.set(None);
            users_reset_password.set(String::new());
            ob_step.set(1);
            ob_username.set(String::new());
            ob_password.set(String::new());
            ob_confirm.set(String::new());
            ob_theme.set(ThemeMode::System);
            ob_error.set(SharedString::from(""));
            ob_busy.set(false);
            pw_current.set(String::new());
            pw_new.set(String::new());
            pw_confirm.set(String::new());
            pw_msg.set(SharedString::from(""));
            pw_is_error.set(false);
            pw_busy.set(false);
            sessions_items.set(Vec::new());
            sessions_loading.set(false);
            sessions_error.set(None);
            sessions_msg.set(SharedString::from(""));
            sessions_is_error.set(false);
            revoking_others.set(false);
            audit_items.set(Vec::new());
            audit_total.set(0);
            audit_page.set(1);
            audit_page_size.set(AUDIT_PAGE_SIZE);
            audit_action.set(0);
            audit_loading.set(false);
            audit_error.set(None);
            theme_mode.set(ThemeMode::System);
            ThemeMode::System.apply();
            active.set(Page::Overview);
            current_url.set(SharedString::from("#/overview"));
            mobile_open.set(false);
            auth.state.set(AuthState::Unauthenticated);
            let _ = set_app_url_with("#/login", HistoryBehavior::Replace);
        });
    };

    let login_ctx = LoginContext {
        username: login_username,
        password: login_password,
        totp_code: login_totp_code,
        totp_needed: login_totp_needed,
        error: login_error,
        busy: login_busy,
    };
    let onboarding_ctx = OnboardingContext {
        step: ob_step,
        username: ob_username,
        password: ob_password,
        confirm: ob_confirm,
        theme: ob_theme,
        error: ob_error,
        busy: ob_busy,
        health: ob_health,
        health_error: ob_health_error,
        checking: ob_checking,
    };
    let password_card = PasswordCardState {
        current: pw_current,
        new_password: pw_new,
        confirm: pw_confirm,
        message: pw_msg,
        is_error: pw_is_error,
        busy: pw_busy,
        on_submit: Rc::new(change_password),
    };
    let sessions_card = SessionsCardState {
        items: sessions_items,
        loading: sessions_loading,
        error: sessions_error,
        message: sessions_msg,
        is_error: sessions_is_error,
        revoking_others,
        on_refresh: Rc::new(load_sessions),
        on_revoke: Rc::new(revoke_session),
        on_revoke_others: Rc::new(revoke_others),
    };
    let account_card = AccountCardState {
        role: auth_role,
        totp_enabled: auth_totp_enabled,
        setup: acct_setup,
        code: acct_code,
        disable_password: acct_disable_pw,
        message: acct_msg,
        is_error: acct_is_error,
        busy: acct_busy,
        on_setup: Rc::new(totp_setup),
        on_enable: Rc::new(totp_enable),
        on_disable: Rc::new(totp_disable),
    };
    let users_card = UsersCardState {
        roles: roles_items,
        items: users_items,
        loading: users_loading,
        error: users_error,
        message: users_msg,
        is_error: users_is_error,
        busy: users_busy,
        new_username: users_new_username,
        new_password: users_new_password,
        new_role: users_new_role,
        reset_target: users_reset_target,
        reset_password: users_reset_password,
        on_load: Rc::new(load_users),
        on_create: Rc::new(create_user),
        on_set_role: Rc::new(set_user_role),
        on_delete: Rc::new(delete_user),
        on_begin_reset: Rc::new(begin_reset),
        on_cancel_reset: Rc::new(cancel_reset),
        on_reset_password: Rc::new(reset_password_cb),
    };
    let audit_state = AuditPageState {
        items: audit_items,
        total: audit_total,
        page: audit_page,
        page_size: audit_page_size,
        action: audit_action,
        loading: audit_loading,
        error: audit_error,
        on_load: Rc::new(fetch_audit),
    };
    let roles_card = RolesCardState {
        items: roles_items,
        catalog: roles_catalog,
        loading: roles_loading,
        error: roles_error,
        message: roles_msg,
        is_error: roles_is_error,
        busy: roles_busy,
        modal_open: roles_modal_open,
        editing_id: roles_editing_id,
        form_name: roles_form_name,
        form_desc: roles_form_desc,
        form_perms: roles_form_perms,
        on_load: Rc::new(load_roles),
        on_open_create: Rc::new(open_role_create),
        on_open_edit: Rc::new(open_role_edit),
        on_open_copy: Rc::new(open_role_copy),
        on_close_modal: Rc::new(close_role_modal),
        on_save: Rc::new(save_role),
        on_delete: Rc::new(delete_role),
    };
    let api_keys_card = ApiKeysCardState {
        items: api_keys_items,
        roles: roles_items,
        catalog: roles_catalog,
        loading: api_keys_loading,
        error: api_keys_error,
        message: api_keys_msg,
        is_error: api_keys_is_error,
        busy: api_keys_busy,
        create_open: api_keys_create_open,
        form_name: api_keys_form_name,
        form_role: api_keys_form_role,
        form_scopes: api_keys_form_scopes,
        form_expiry_days: api_keys_form_expiry,
        created: api_keys_created,
        on_load: Rc::new(load_api_keys),
        on_open_create: Rc::new(open_api_key_create),
        on_close_create: Rc::new(close_api_key_create),
        on_create: Rc::new(create_api_key),
        on_dismiss_created: Rc::new(dismiss_api_key_created),
        on_request_confirm: Rc::new(request_api_key_confirm),
        on_cancel_confirm: Rc::new(cancel_api_key_confirm),
        on_confirm_action: Rc::new(confirm_api_key_action),
    };
    let login_logs_on_page: Rc<dyn Fn(u64)> = Rc::new(load_login_logs);
    let login_logs_on_load: Rc<dyn Fn()> = {
        let loader = login_logs_on_page.clone();
        Rc::new(move || loader(1))
    };
    let login_logs_card = LoginLogsCardState {
        items: login_logs_items,
        total: login_logs_total,
        page: login_logs_page,
        page_size: login_logs_page_size,
        loading: login_logs_loading,
        error: login_logs_error,
        filter_result: login_logs_filter_result,
        filter_ip: login_logs_filter_ip,
        filter_range: login_logs_filter_range,
        on_load: login_logs_on_load,
        on_page: login_logs_on_page,
    };
    let rbac_state = SettingsRbacState {
        permissions: auth_permissions,
        roles: roles_card,
        api_keys: api_keys_card,
        login_logs: login_logs_card,
    };

    // Load settings/theme, health and system info whenever a session becomes
    // active (initial startup, login and onboarding all end here).
    effect(move || {
        if auth_state.get() == AuthState::Authenticated {
            spawn_root(app_owner, async move {
                load_after_auth(theme_mode, health, sysinfo, load_error, last_updated).await;
            });
        }
    });

    // Initial auth bootstrap, URL routing and browser history tracking.
    spawn_root(app_owner, async move {
        if let Some(u) = app_url().await {
            active.set(Page::from_url(&u));
            current_url.set(SharedString::from(hash_of(&u)));
        }

        bump_session_generation();
        match api_request::<AuthStatusData>("GET", "/api/v1/auth/status", None, None, None).await {
            Ok(status) => {
                crate::auth_pages::set_dev_mode(status.dev);
                if !status.initialized {
                    auth.token.set(None);
                    auth.csrf.set(None);
                    auth.username.set(None);
                    auth.role.set(None);
                    auth.totp_enabled.set(false);
                    auth.permissions.set(Vec::new());
                    auth.state.set(AuthState::NeedsOnboarding);
                    let _ = set_app_url_with("#/onboarding", HistoryBehavior::Replace);
                    check_ob_health();
                } else if !status.authenticated {
                    auth.token.set(None);
                    auth.csrf.set(None);
                    auth.username.set(None);
                    auth.role.set(None);
                    auth.totp_enabled.set(false);
                    auth.permissions.set(Vec::new());
                    auth.state.set(AuthState::Unauthenticated);
                    let _ = set_app_url_with("#/login", HistoryBehavior::Replace);
                } else {
                    auth.username.set(status.username.map(SharedString::from));
                    auth.permissions.set(status.permissions.clone());
                    auth.role.set(status.role.map(SharedString::from));
                    auth.totp_enabled.set(status.totp_enabled);
                    auth.csrf.set(status.csrf_token.map(SharedString::from));
                    auth.token.set(None);
                    let target = match app_url().await {
                        Some(u) => Page::from_url(&u),
                        None => Page::Overview,
                    };
                    let hash = format!("#/{}", target.slug());
                    active.set(target);
                    current_url.set(SharedString::from(hash.clone()));
                    let _ = set_app_url_with(hash, HistoryBehavior::Replace);
                    auth.state.set(AuthState::Authenticated);
                }
            }
            Err(err) => {
                auth.token.set(None);
                auth.csrf.set(None);
                auth.username.set(None);
                auth.role.set(None);
                auth.totp_enabled.set(false);
                auth.permissions.set(Vec::new());
                auth.state.set(AuthState::Unauthenticated);
                login_error.set(SharedString::from(nsh_core::t!(
                    "auth.login.status_failed",
                    detail = err
                )));
                let _ = set_app_url_with("#/login", HistoryBehavior::Replace);
            }
        }

        loop {
            let change = next_app_url_change().await;
            if auth.state.get_untracked() == AuthState::Authenticated {
                let page = Page::from_url(&change.url);
                workspace_ui::sync_page(page);
                active.set(page);
                current_url.set(SharedString::from(hash_of(&change.url)));
            }
        }
    });

    let monitor_state = MonitorState::new();
    let terminal_state = terminal_ui::TerminalState::new();
    let modules_state = ModulesState::new();
    let apps_state = AppsState::new(modules_state.clone());
    // Bind only while signed in. Re-running the effect releases the previous key.
    {
        let palette_key = palette;
        let auth_for_key = auth_state;
        let modules_for_key = modules_state.clone();
        let theme_for_key = theme_mode;
        effect(move || {
            let key = palette_shortcut.0.get();
            if key.is_empty() || auth_for_key.get() != AuthState::Authenticated {
                return;
            }
            let modules_for_key = modules_for_key.clone();
            on_key_with(
                &key,
                KeyOptions {
                    when: nsh_core::keymap::When::Always,
                    over_focused: nsh_core::keymap::OverFocused::Always,
                    ..Default::default()
                },
                move |_| {
                    let modules = modules_for_key.clone();
                    let label = theme_for_key.get_untracked().next().label();
                    let items =
                        command_ui::build_items(move |slug| modules.is_page_enabled(slug), label);
                    palette_key.toggle(items);
                },
            );
        });
    }

    // 由 App 持有，每次登录共享一份；不随页面或布局的 Owner 重建。
    let session_pages = nsh_core::element::stored(None);
    let page_states = move || {
        session_pages.with(|slot| {
            let (_, states) = slot.get_or_insert_with(|| {
                app_owner.run(|| {
                    nsh_core::element::create_root(|| {
                        let docker_state = docker_ui::DockerState::new();
                        let network_state = network_ui::NetState::new();
                        (docker_state, network_state)
                    })
                })
            });
            states.clone()
        })
    };
    let reset_pages = move || {
        session_pages
            .replace(None)
            .map(|(owner, (docker_state, network_state))| {
                docker_state.reset();
                network_state.reset();
                owner
            })
    };
    cleanup(move || {
        if let Some(owner) = reset_pages() {
            owner.dispose();
        }
    });
    let sessions = terminal_state.clone();
    let modules_for_auth = modules_state.clone();
    let apps_for_auth = apps_state.clone();
    let monitor_for_auth = monitor_state.clone();
    effect(move || {
        if auth_state.get() == AuthState::Authenticated {
            let modules = modules_for_auth.clone();
            untracked(move || modules.load());
        } else {
            monitor_for_auth.stop_session();
            workspace_ui::set_nav_state(None);
            sessions.sign_out();
            desk.reset();
            terminal_ui::take_pending_container();
            if let Some(owner) = reset_pages() {
                // 401 可能由本次请求触发，等当前回调返回、视图卸载后再释放所有信号。
                app_owner
                    .run(move || set_timeout(std::time::Duration::ZERO, move || owner.dispose()));
            }
            let modules = modules_for_auth.clone();
            let apps = apps_for_auth.clone();
            untracked(move || {
                modules.reset();
                apps.reset();
            });
        }
    });
    let ops_state = OpsState::new();
    let cron_state = CronState::new();

    let content = move || {
        let shell_password = password_card.clone();
        let shell_sessions = sessions_card.clone();
        let shell_account = account_card.clone();
        let shell_users = users_card.clone();
        let shell_rbac = rbac_state.clone();
        let shell_audit = audit_state.clone();
        let shell_monitor = monitor_state.clone();
        let shell_terminal = terminal_state.clone();
        let shell_ops = ops_state.clone();
        let shell_cron = cron_state.clone();
        let shell_modules = modules_state.clone();
        let shell_apps = apps_state.clone();
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_1()
            .flex_col()
            .overflow_hidden()
            .bg(move || theme().background)
            .text_color(move || theme().foreground)
            .child(when(
                move || auth_state.get() == AuthState::Checking,
                auth_loading_view,
            ))
            .child(when(
                move || auth_state.get() == AuthState::NeedsOnboarding,
                move || {
                    onboarding_page(
                        onboarding_ctx,
                        check_ob_health,
                        preview_theme,
                        submit_onboarding,
                    )
                },
            ))
            .child(when(
                move || auth_state.get() == AuthState::Unauthenticated,
                move || login_page(login_ctx, submit_login),
            ))
            .child(when(
                move || auth_state.get() == AuthState::Authenticated,
                move || {
                    let password = shell_password.clone();
                    let sessions = shell_sessions.clone();
                    let account = shell_account.clone();
                    let users = shell_users.clone();
                    let rbac = shell_rbac.clone();
                    let audit = shell_audit.clone();
                    let monitor = shell_monitor.clone();
                    let ops = shell_ops.clone();
                    let modules = shell_modules.clone();
                    let apps = shell_apps.clone();
                    let (docker_state, network_state) = page_states();
                    authed_shell(
                        desktop,
                        wide,
                        nav,
                        collapsed,
                        theme_mode,
                        health,
                        sysinfo,
                        load_error,
                        last_updated,
                        saving,
                        save_msg,
                        save_is_error,
                        auth_username,
                        logout_busy,
                        password,
                        sessions,
                        account,
                        users,
                        rbac,
                        audit,
                        monitor,
                        shell_terminal.clone(),
                        ops,
                        shell_cron.clone(),
                        modules,
                        apps,
                        docker_state,
                        network_state,
                        cycle_theme,
                        refresh_all,
                        refresh_sysinfo,
                        save_theme,
                        logout,
                        palette,
                        toasts,
                        {
                            let shell_modules = shell_modules.clone();
                            Rc::new(move || {
                                let auth_for_palette = auth_state;
                                let modules_for_palette = shell_modules.clone();
                                let theme_for_palette = theme_mode;
                                if auth_for_palette.get_untracked() != AuthState::Authenticated {
                                    return;
                                }
                                let modules = modules_for_palette.clone();
                                let label = theme_for_palette.get_untracked().next().label();
                                let items = command_ui::build_items(
                                    move |slug| modules.is_page_enabled(slug),
                                    label,
                                );
                                palette.toggle(items);
                            })
                        },
                    )
                },
            ))
    };

    let mut window_attrs = WindowAttributes::default();
    window_attrs.smooth_wheel = Some(true);
    app_window()
        .id("main")
        .attributes(window_attrs)
        .content(content)
}

#[cfg(test)]
mod topbar_menu_tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, NodeId, element::Root, platform::Os};

    thread_local! {
        static THEME_CYCLES: Cell<u32> = const { Cell::new(0) };
        static LOGOUTS: Cell<u32> = const { Cell::new(0) };
    }

    #[component]
    fn TopbarMenuSurface() -> impl IntoElement {
        let desktop = computed(|| true);
        let desk = Desktop::new(
            desktop,
            signal(false),
            signal(DesktopState::new()),
            signal(0_u8),
        );
        topbar_account_menu(
            computed(|| false),
            desktop,
            desk,
            signal(ThemeMode::System),
            signal(Some(SharedString::from("admin"))),
            signal(false),
            || THEME_CYCLES.with(|count| count.set(count.get() + 1)),
            || LOGOUTS.with(|count| count.set(count.get() + 1)),
        )
    }

    fn has_text(items: &[MountItem], needle: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(needle)))
    }

    fn press_target(core: &Core<ApproxTextEngine>, items: &[MountItem], needle: &str) -> NodeId {
        let mut node = items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.contains(needle) => Some(*id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("text {needle:?} should be rendered"));
        while !core.listens(node, EventKind::Press) {
            node = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })
                .expect("text should have a pressable ancestor");
        }
        node
    }

    fn open_menu() -> (Core<ApproxTextEngine>, NodeId, Vec<MountItem>) {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<TopbarMenuSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        assert!(has_text(&mounted, "admin"));
        let trigger = press_target(&core, &mounted, "admin");
        core.component_event(trigger, EventKind::Press, &EventPayload::None);
        let opened = core.commit().unwrap().items;
        assert!(has_text(&opened, "common.toggle_theme"));
        assert!(has_text(&opened, "desktop_ui.mode_switch_desktop"));
        assert!(has_text(&opened, "auth.logout"));
        (core, trigger, opened)
    }

    #[test]
    fn account_menu_theme_item_fires() {
        THEME_CYCLES.with(|count| count.set(0));
        let (mut core, _trigger, opened) = open_menu();
        let theme_item = press_target(&core, &opened, "common.toggle_theme");
        core.component_event(theme_item, EventKind::Press, &EventPayload::None);
        let _ = core.commit().unwrap();
        assert_eq!(THEME_CYCLES.with(Cell::get), 1);
    }

    #[test]
    fn account_menu_logout_item_fires() {
        LOGOUTS.with(|count| count.set(0));
        let (mut core, _trigger, opened) = open_menu();
        let logout_item = press_target(&core, &opened, "auth.logout");
        core.component_event(logout_item, EventKind::Press, &EventPayload::None);
        let _ = core.commit().unwrap();
        assert_eq!(LOGOUTS.with(Cell::get), 1);
    }
}

#[cfg(test)]
mod nav_tests {
    use super::{Page, nav_all_pages};

    #[test]
    fn url_routing_covers_every_nav_page() {
        assert_eq!(Page::from_url("#/network"), Page::Firewall);
        assert_eq!(Page::from_url("#/syslogs"), Page::Logs);
        assert_eq!(Page::from_url("#/agents"), Page::AgentRooms);
        assert_eq!(Page::from_url("#/mail"), Page::MailInbox);
        for page in nav_all_pages() {
            assert_eq!(Page::from_url(&format!("#/{}", page.slug())), page);
        }
        for kind in crate::website_ui::WEBSITE_KINDS {
            assert_eq!(Page::from_url(&format!("#/website/{kind}")), Page::Website);
            assert_eq!(
                crate::website_ui::kind_from_url(&format!("#/website/{kind}")),
                Some(kind)
            );
        }
        assert_eq!(Page::from_url("#/website/static"), Page::Website);
        assert_eq!(Page::from_url("#/website/php"), Page::Website);
        assert_eq!(
            crate::website_ui::kind_from_url("#/website/static"),
            Some("traditional")
        );
        assert_eq!(
            crate::website_ui::kind_from_url("#/website/php"),
            Some("traditional")
        );
        assert_eq!(Page::from_url("#/website/unknown"), Page::Website);
        assert_eq!(crate::website_ui::kind_from_url("#/website/unknown"), None);
    }
}

#[cfg(test)]
mod session_tests {
    use super::{
        AUTH_SIGNALS, AuthSignals, AuthState, bump_session_generation, current_session_generation,
        session_matches, set_auth_signals, should_handle_unauthorized, signal,
    };

    #[test]
    fn session_generation_guards_late_401() {
        crate::with_page_owner(|| {
            let previous = AUTH_SIGNALS.with(|slot| slot.get());
            set_auth_signals(AuthSignals {
                state: signal(AuthState::Unauthenticated),
                username: signal(None),
                role: signal(None),
                totp_enabled: signal(false),
                token: signal(None),
                csrf: signal(None),
                permissions: signal(Vec::new()),
                session_generation: signal(0_u64),
            });
            let generation = current_session_generation();
            assert!(session_matches(generation));
            assert!(should_handle_unauthorized(generation, 401));
            assert!(!should_handle_unauthorized(generation, 500));

            bump_session_generation();
            assert_ne!(current_session_generation(), generation);
            assert!(!session_matches(generation));
            assert!(!should_handle_unauthorized(generation, 401));
            assert!(session_matches(current_session_generation()));
            AUTH_SIGNALS.with(|slot| slot.set(previous));
        });
    }
}

/// 在真实的 NSH 运行时创建信号与任务，但不驱动网络请求。
#[cfg(test)]
fn with_page_owner(test: fn()) {
    let mut core = nsh_core::Core::new(
        nsh_core::ApproxTextEngine,
        nsh_core::geometry::Size::new(
            nsh_core::geometry::Points(1280.0),
            nsh_core::geometry::Points(800.0),
        ),
    );
    core.mount_root(&nsh_core::element::Root::new::<App>(move || {
        let (owner, ()) = nsh_core::element::create_root(test);
        owner.dispose();
    }));
}
