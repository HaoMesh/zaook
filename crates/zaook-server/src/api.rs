use std::{
    fs, io,
    path::PathBuf,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{
        FromRequestParts, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use tokio::time::interval;

use crate::{
    audit::write_audit,
    auth::{
        LoginLimiter, authenticate, clear_session_cookie, client_ip, generate_totp_secret,
        hash_password_async, now_unix, peek_session, random_hex, resolve_role_permissions,
        scoped_permission, session_cookie, sha256_hex, totp_uri, user_agent,
        validate_assignable_role, validate_password, validate_username, verify_password_async,
        verify_totp,
    },
    backup,
    config::Config,
    db::Db,
    error::AppError,
    files,
    metrics::{
        MetricsEvent, MetricsHub, MetricsSnapshot,
        alerts::{self, Alerts, AlertsConfig},
        history::{self, History, HistoryConfig, HistoryExportFormat, HistoryRange},
    },
    modules::{Change, ModuleHealth, ModuleRegistry, ModuleView},
    notify::{self, AlertEventRow, Channel, NotifyConfig},
};

pub(crate) mod mailagg;

pub const THEME_KEY: &str = "ui.theme";
pub const THEMES: [&str; 3] = ["system", "light", "dark"];

/// Effective panel listening port, used by firewall anti-lockout guards.
pub static PANEL_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(8080);

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub config_path: Arc<PathBuf>,
    pub db: Db,
    pub modules: Arc<ModuleRegistry>,
    pub(crate) mail_worker: Arc<crate::mailagg::sync::MailWorker>,
    pub(crate) bot_tasks: Arc<crate::bots::Tasks>,
    pub(crate) inspections: Arc<crate::servers::InspectionSlots>,
    pub started_at: Instant,
    pub login_limiter: LoginLimiter,
    pub(crate) panel_access: Arc<crate::panel_access::PanelAccess>,
    pub metrics: MetricsHub,
    pub diskscan: crate::diskscan::ScanManager,
    pub terminal: crate::terminal::TerminalManager,
    pub tasks: crate::tasks::TaskManager,
    pub supervisor: crate::apps::supervisor::ModuleSupervisor,
    pub apps: crate::apps::service::AppService,
    /// Incremented when sessions or effective permissions change so live
    /// WebSocket connections can detect revocation.
    pub(crate) session_epoch: watch::Sender<u64>,
}

impl AppState {
    pub async fn new(
        config: Config,
        config_path: PathBuf,
        db: Db,
        metrics: MetricsHub,
    ) -> Result<Self, AppError> {
        let data_dir = config
            .storage
            .db_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        db.set_data_dir(data_dir);
        let diskscan = crate::diskscan::ScanManager::with_data_dir(data_dir)?;
        let secrets = crate::secret::SecretStore::open(data_dir)?;
        crate::bots::recover(&db).await?;
        let modules = Arc::new(ModuleRegistry::new(&db).await?);
        let mail_worker = Arc::new(crate::mailagg::sync::MailWorker::new(
            crate::mailagg::MailService::new(db.clone(), data_dir.to_path_buf(), secrets),
        ));
        let panel_access =
            Arc::new(crate::panel_access::PanelAccess::load(&db, &config.security).await?);
        metrics.load_alerts(&db).await;
        let recordings_dir = config
            .storage
            .db_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("recordings");
        let terminal = crate::terminal::TerminalManager::new(recordings_dir, config.terminal);
        let state = Self {
            config: Arc::new(config),
            config_path: Arc::new(config_path),
            db,
            modules,
            mail_worker,
            bot_tasks: Arc::default(),
            inspections: Arc::default(),
            started_at: Instant::now(),
            login_limiter: LoginLimiter::new(),
            panel_access,
            metrics,
            diskscan,
            terminal,
            tasks: crate::tasks::TaskManager::new(),
            supervisor: crate::apps::supervisor::ModuleSupervisor::new(),
            apps: crate::apps::service::AppService::new(),
            session_epoch: watch::channel(0).0,
        };
        crate::triggers::spawn_scheduler(state.clone());
        crate::connections::spawn_reminders(state.clone());
        crate::backup_center::spawn_drills(state.clone());
        crate::diskscan::spawn_retention(state.clone());
        crate::resources::spawn_daily(state.clone());
        crate::servers::spawn_inspection_scheduler(state.clone());
        crate::terminal::TerminalManager::spawn_reaper(
            state.terminal.clone(),
            std::time::Duration::from_secs(30),
        );
        if !cfg!(test) {
            crate::health_center::spawn_health_notifications(&state);
        }
        state.tasks.attach_db(state.db.clone());
        state.tasks.recover_on_startup().await;
        crate::agents::store::reconcile_interrupted_merges(&state.db).await;
        Ok(state)
    }
}

pub(crate) fn bump_session_epoch_tx(tx: &watch::Sender<u64>) {
    tx.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
}

impl AppState {
    pub(crate) fn bump_session_epoch(&self) {
        bump_session_epoch_tx(&self.session_epoch);
    }
}

fn secret_store_for(state: &AppState) -> Result<crate::secret::SecretStore, AppError> {
    let dir = state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    crate::secret::SecretStore::open(dir)
}

fn decrypt_totp(state: &AppState, stored: &str) -> Result<String, AppError> {
    if stored.is_empty() {
        Ok(String::new())
    } else if stored.starts_with("v1:") {
        secret_store_for(state)?.decrypt(stored)
    } else {
        Ok(stored.to_string())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    pub data: T,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthData {
    pub status: String,
    pub version: String,
    pub message: String,
    pub uptime_seconds: u64,
    pub database: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SystemInfoData {
    pub panel_version: String,
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub config_path: String,
    pub db_path: String,
    pub log_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SettingsData {
    #[serde(rename = "ui.theme")]
    pub ui_theme: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AuthStatusData {
    pub initialized: bool,
    pub authenticated: bool,
    pub username: Option<String>,
    pub role: Option<String>,
    pub totp_enabled: bool,
    pub csrf_token: Option<String>,
    /// Effective permission codes for the current role (`["*"]` for admin).
    pub permissions: Vec<String>,
    /// True when the server is a debug build (development environment).
    pub dev: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AuthSuccessData {
    pub username: String,
    pub role: String,
    pub totp_enabled: bool,
    pub token: String,
    pub csrf_token: String,
    pub expires_at: i64,
    /// Effective permission codes for the current role (`["*"]` for admin).
    pub permissions: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OkData {
    pub ok: bool,
}

#[derive(Debug, Serialize)]
pub struct SessionItem {
    #[serde(flatten)]
    pub info: crate::db::SessionInfo,
    pub current: bool,
}

#[derive(Debug, Serialize)]
pub struct SessionListData {
    pub items: Vec<SessionItem>,
}

#[derive(Debug, Serialize)]
pub struct RevokeOthersData {
    pub revoked: u64,
}

#[derive(Debug, Serialize)]
pub struct AuditListData {
    pub items: Vec<crate::db::AuditRow>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
}

#[derive(Debug, Deserialize)]
pub struct LoginBody {
    username: String,
    password: String,
    #[serde(default)]
    totp_code: String,
}

#[derive(Debug, Deserialize)]
pub struct SetupBody {
    username: String,
    password: String,
    theme: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ChangePasswordBody {
    current_password: String,
    new_password: String,
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub page: Option<u64>,
    pub page_size: Option<u64>,
    pub action: Option<String>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn hostname() -> String {
    if let Ok(name) = fs::read_to_string("/etc/hostname") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "localhost".to_string())
}

fn os_name() -> String {
    if let Ok(text) = fs::read_to_string("/etc/os-release") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                let name = rest.trim().trim_matches('"');
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    std::env::consts::OS.to_string()
}

/// Validate one settings PUT payload; returns the theme to store.
pub fn parse_settings_update(value: &Value) -> Result<String, AppError> {
    let obj = value
        .as_object()
        .ok_or_else(|| AppError::Validation("body must be a JSON object".into()))?;
    if obj.is_empty() {
        return Err(AppError::Validation("no settings provided".into()));
    }
    let mut theme: Option<String> = None;
    for (key, val) in obj {
        if key != THEME_KEY {
            return Err(AppError::Validation(format!("unknown setting `{key}`")));
        }
        let text = val
            .as_str()
            .ok_or_else(|| AppError::Validation("ui.theme must be a string".into()))?;
        if !THEMES.contains(&text) {
            return Err(AppError::Validation(
                "ui.theme must be one of system, light, dark".into(),
            ));
        }
        theme = Some(text.to_string());
    }
    theme.ok_or_else(|| AppError::Validation("no supported setting provided".into()))
}

pub(crate) fn json_body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    payload.map(|Json(v)| v).map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "bad_request",
            rust_i18n::t!("errors.bad_request").to_string(),
        )
    })
}

fn json_with_optional_cookie<T: Serialize>(
    data: T,
    cookie: Option<String>,
) -> Result<Response, AppError> {
    let body = serde_json::to_string(&ApiResponse { data })
        .map_err(|e| AppError::Internal(format!("serialize response: {e}")))?;
    let mut resp = Response::new(body.into());
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some(cookie) = cookie {
        let value = HeaderValue::from_str(&cookie)
            .map_err(|e| AppError::Internal(format!("invalid cookie header: {e}")))?;
        resp.headers_mut().insert(header::SET_COOKIE, value);
    }
    Ok(resp)
}

async fn issue_session(
    state: &AppState,
    user_id: i64,
    username: &str,
    role: &str,
    totp_enabled: bool,
    headers: &HeaderMap,
) -> Result<(AuthSuccessData, String), AppError> {
    let token = random_hex(32);
    let csrf_token = random_hex(24);
    let now = now_unix();
    let ttl_secs = (state.config.security.session_ttl_hours * 3600) as i64;
    let expires_at = now + ttl_secs;
    state
        .db
        .create_session(
            user_id,
            sha256_hex(&token),
            csrf_token.clone(),
            client_ip(headers),
            user_agent(headers),
            now,
            expires_at,
        )
        .await?;
    let cookie = session_cookie(&token, ttl_secs, state.config.security.secure_cookie);
    let permissions = resolve_role_permissions(&state.db, role)
        .await?
        .unwrap_or_default();
    Ok((
        AuthSuccessData {
            username: username.to_string(),
            role: role.to_string(),
            totp_enabled,
            token,
            csrf_token,
            expires_at,
            permissions,
        },
        cookie,
    ))
}

fn cookie_secure(state: &AppState) -> bool {
    state.config.security.secure_cookie
}

fn error_seconds_to_minutes(secs: i64) -> i64 {
    ((secs.max(0) + 59) / 60).max(1)
}

/// Best-effort login audit row (success / failed / locked).
async fn log_login(
    state: &AppState,
    username: &str,
    ip: &str,
    headers: &HeaderMap,
    result: &str,
    reason: &str,
    now: i64,
) {
    let _ = state
        .db
        .insert_login_log(
            username.chars().take(64).collect(),
            ip.to_string(),
            user_agent(headers),
            result.to_string(),
            reason.to_string(),
            now,
        )
        .await;
}

// ---------------------------------------------------------------------------
// Health / System / Settings
// ---------------------------------------------------------------------------

pub async fn health(State(state): State<AppState>) -> Json<ApiResponse<HealthData>> {
    let db_ok = state.db.ping().await.is_ok();
    let data = HealthData {
        status: if db_ok { "ok" } else { "degraded" }.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        message: if db_ok {
            rust_i18n::t!("server.health_ok").to_string()
        } else {
            rust_i18n::t!("server.health_degraded").to_string()
        },
        uptime_seconds: state.started_at.elapsed().as_secs(),
        database: if db_ok { "ok" } else { "error" }.to_string(),
        timestamp_ms: now_ms(),
    };
    Json(ApiResponse { data })
}

pub async fn system_info(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<SystemInfoData>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    let data = SystemInfoData {
        panel_version: env!("CARGO_PKG_VERSION").to_string(),
        os: os_name(),
        arch: std::env::consts::ARCH.to_string(),
        hostname: hostname(),
        config_path: state.config_path.display().to_string(),
        db_path: state.config.storage.db_path.display().to_string(),
        log_dir: state.config.logging.dir.display().to_string(),
    };
    Ok(Json(ApiResponse { data }))
}

pub async fn create_backup(access: FileAccess) -> FileResponse<backup::CreatedBackup> {
    let started = Instant::now();
    let config = access.state.config.clone();
    let path = access.state.config_path.clone();
    let tasks = access.state.tasks.clone();
    let task = tasks.start(
        "backup",
        rust_i18n::t!("tasks.title_backup"),
        config.storage.db_path.display().to_string(),
    );
    let result =
        tokio::task::spawn_blocking(move || backup::create_manual(&config.storage.db_path, &path))
            .await
            .unwrap_or_else(|e| Err(AppError::Internal(format!("system.backup: {e}"))));
    match &result {
        Ok(item) => tasks.succeed(
            &task.id,
            rust_i18n::t!("tasks.backup_done", name = item.name.clone()),
        ),
        Err(error) => tasks.fail(&task.id, crate::tasks::failure_text(error)),
    }
    let (target, detail) = match &result {
        Ok(item) => (
            item.name.clone(),
            json!({
                "name": item.name,
                "db_size": item.db_size,
                "db_sha256": item.db_sha256,
                "config_included": item.has_config,
            }),
        ),
        Err(_) => (String::new(), json!({})),
    };
    let data = access
        .audited("system.backup", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn list_backups(access: FileAccess) -> FileResponse<backup::BackupList> {
    let config = access.state.config;
    let data = tokio::task::spawn_blocking(move || backup::list(&config.storage.db_path))
        .await
        .map_err(|e| AppError::Internal(format!("list backups: {e}")))??;
    Ok(Json(ApiResponse { data }))
}

#[derive(Deserialize)]
pub struct BackupDownload {
    #[serde(default)]
    file: backup::BackupFile,
}

pub async fn download_backup(
    access: FileAccess,
    Path(name): Path<String>,
    query: Result<Query<BackupDownload>, QueryRejection>,
) -> Result<Response, AppError> {
    let invalid = || {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "bad_request",
            rust_i18n::t!("errors.backup_invalid_request"),
        )
    };
    if !backup::valid_name(&name) {
        return Err(invalid());
    }
    let Query(BackupDownload { file }) = query.map_err(|_| invalid())?;
    let config = access.state.config.clone();
    let (input, disposition) = access
        .run(
            "system.backup_download",
            name.clone(),
            json!({"file": file}),
            move || backup::download(&config.storage.db_path, &name, file),
        )
        .await?;
    Ok(stream_download(input, &disposition))
}

#[derive(Serialize)]
pub struct CheckData {
    ok: bool,
    items: Vec<backup::CheckItem>,
}

pub async fn system_check(access: FileAccess) -> FileResponse<CheckData> {
    let items = backup::check_items(&access.state.config, &access.state.config_path).await?;
    let ok = !items.iter().any(backup::CheckItem::failed);
    Ok(Json(ApiResponse {
        data: CheckData { ok, items },
    }))
}

pub async fn system_version(_access: FileAccess) -> Json<ApiResponse<Value>> {
    Json(ApiResponse {
        data: json!({
            "current_version": env!("CARGO_PKG_VERSION"),
            "repository_url": "https://github.com/HaoMesh/zaook",
            "releases_url": "https://github.com/HaoMesh/zaook/releases",
            "auto_check": false,
            "message": rust_i18n::t!("server.version_message"),
        }),
    })
}

pub async fn get_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<SettingsData>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    let all = state.db.all_settings().await?;
    let ui_theme = all
        .get(THEME_KEY)
        .cloned()
        .unwrap_or_else(|| "system".to_string());
    Ok(Json(ApiResponse {
        data: SettingsData { ui_theme },
    }))
}

pub async fn put_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<ApiResponse<SettingsData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::PUT).await?;
    let reason = rust_i18n::t!("audit.reason_settings_update").to_string();
    let Json(value) = payload.map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "bad_request",
            rust_i18n::t!("errors.bad_request").to_string(),
        )
    })?;
    let theme = parse_settings_update(&value)?;
    state.db.set_setting(THEME_KEY, &theme).await?;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "settings.update",
        THEME_KEY,
        "success",
        &json!({ "ui.theme": theme, "reason": reason }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: SettingsData { ui_theme: theme },
    }))
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

pub async fn auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<AuthStatusData>>, AppError> {
    let initialized = state.db.count_users().await? > 0;
    let session = peek_session(&state, &headers).await;
    let (authenticated, username, role, totp_enabled, csrf_token, permissions) = match session {
        Some(s) => {
            let totp_enabled = state
                .db
                .find_user_by_id(s.user_id)
                .await?
                .is_some_and(|u| u.totp_enabled);
            let permissions = resolve_role_permissions(&state.db, &s.role)
                .await?
                .unwrap_or_default();
            (
                true,
                Some(s.username),
                Some(s.role),
                totp_enabled,
                Some(s.csrf_token),
                permissions,
            )
        }
        None => (false, None, None, false, None, Vec::new()),
    };
    Ok(Json(ApiResponse {
        data: AuthStatusData {
            initialized,
            authenticated,
            username,
            role,
            totp_enabled,
            csrf_token,
            permissions,
            dev: cfg!(debug_assertions),
        },
    }))
}

pub async fn onboarding_setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<SetupBody>, JsonRejection>,
) -> Result<Response, AppError> {
    let started = Instant::now();
    let ip = client_ip(&headers);
    if state.db.count_users().await? > 0 {
        return Err(AppError::forbidden(
            "already_initialized",
            rust_i18n::t!("errors.already_initialized").to_string(),
        ));
    }
    let body = json_body(payload)?;
    let username = body.username.trim().to_string();
    validate_username(&username)?;
    validate_password(&body.password)?;
    if let Some(theme) = &body.theme
        && !THEMES.contains(&theme.as_str())
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_theme",
            rust_i18n::t!("errors.invalid_theme").to_string(),
        ));
    }
    // Re-check after body validation to narrow the setup race window.
    if state.db.count_users().await? > 0 {
        return Err(AppError::forbidden(
            "already_initialized",
            rust_i18n::t!("errors.already_initialized").to_string(),
        ));
    }

    let hash = hash_password_async(body.password).await?;
    let now = now_unix();
    let user_id = state.db.create_user(username.clone(), hash, now).await?;
    if let Some(theme) = &body.theme {
        state.db.set_setting(THEME_KEY, theme).await?;
    }
    state
        .db
        .set_setting(crate::db::ONBOARDING_KEY, "true")
        .await?;
    let (success, cookie) =
        issue_session(&state, user_id, &username, "admin", false, &headers).await?;
    let _ = write_audit(
        &state.db,
        &username,
        &ip,
        "onboarding.setup",
        &username,
        "success",
        &json!({ "theme": body.theme }),
        started.elapsed().as_millis() as i64,
    )
    .await;
    json_with_optional_cookie(success, Some(cookie))
}

pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<LoginBody>, JsonRejection>,
) -> Result<Response, AppError> {
    let started = Instant::now();
    let ip = client_ip(&headers);
    let body = json_body(payload)?;
    let username = body.username.trim().to_string();
    let limiter_key = format!("{ip}|{username}");
    let now = now_unix();
    if let Some(secs) = state.login_limiter.locked_for(&limiter_key, now) {
        let minutes = error_seconds_to_minutes(secs);
        log_login(
            &state,
            &username,
            &ip,
            &headers,
            "locked",
            "rate_limited",
            now,
        )
        .await;
        let _ = write_audit(
            &state.db,
            &username,
            &ip,
            "auth.login",
            &username,
            "locked",
            &json!({ "reason": "rate_limited", "retry_after_seconds": secs }),
            started.elapsed().as_millis() as i64,
        )
        .await;
        return Err(AppError::api(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            rust_i18n::t!("errors.rate_limited", minutes = minutes).to_string(),
        ));
    }

    let user = state.db.find_user_by_username(&username).await?;
    let ok = match &user {
        Some(u) => verify_password_async(body.password, u.password_hash.clone()).await,
        None => false,
    };
    if !ok {
        let max = state.config.security.login_max_attempts;
        let lockout_secs = (state.config.security.login_lockout_minutes * 60) as i64;
        let lock = state
            .login_limiter
            .record_failure(&limiter_key, now, max, lockout_secs);
        let result = if lock.is_some() { "locked" } else { "failed" };
        let reason = if lock.is_some() {
            "too_many_attempts"
        } else {
            "invalid_credentials"
        };
        log_login(&state, &username, &ip, &headers, result, reason, now).await;
        let _ = write_audit(
            &state.db,
            &username,
            &ip,
            "auth.login",
            &username,
            result,
            &json!({ "reason": "invalid_credentials" }),
            started.elapsed().as_millis() as i64,
        )
        .await;
        if let Some(_secs) = lock {
            let failures = state.login_limiter.failures(&limiter_key, now);
            crate::security::auto_ban_login_failure(&state, &ip, failures).await;
            return Err(AppError::api(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                rust_i18n::t!(
                    "errors.rate_limited",
                    minutes = state.config.security.login_lockout_minutes as i64
                )
                .to_string(),
            ));
        }
        return Err(AppError::api(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            rust_i18n::t!("errors.invalid_credentials").to_string(),
        ));
    }

    let user = user.expect("checked above");
    if user.totp_enabled {
        let code = body.totp_code.trim();
        if code.is_empty() {
            log_login(
                &state,
                &user.username,
                &ip,
                &headers,
                "failed",
                "totp_required",
                now,
            )
            .await;
            let _ = write_audit(
                &state.db,
                &user.username,
                &ip,
                "auth.login",
                &user.username,
                "failed",
                &json!({ "reason": "totp_required" }),
                started.elapsed().as_millis() as i64,
            )
            .await;
            return Err(AppError::api(
                StatusCode::UNAUTHORIZED,
                "totp_required",
                rust_i18n::t!("errors.totp_required").to_string(),
            ));
        }
        let totp_secret = decrypt_totp(&state, &user.totp_secret)?;
        if !verify_totp(&totp_secret, code, now) {
            let max = state.config.security.login_max_attempts;
            let lockout_secs = (state.config.security.login_lockout_minutes * 60) as i64;
            let lock = state
                .login_limiter
                .record_failure(&limiter_key, now, max, lockout_secs);
            let log_result = if lock.is_some() { "locked" } else { "failed" };
            let log_reason = if lock.is_some() {
                "too_many_attempts"
            } else {
                "invalid_totp"
            };
            log_login(
                &state,
                &user.username,
                &ip,
                &headers,
                log_result,
                log_reason,
                now,
            )
            .await;
            let _ = write_audit(
                &state.db,
                &user.username,
                &ip,
                "auth.login",
                &user.username,
                "failed",
                &json!({ "reason": "invalid_totp" }),
                started.elapsed().as_millis() as i64,
            )
            .await;
            if let Some(_secs) = lock {
                let failures = state.login_limiter.failures(&limiter_key, now);
                crate::security::auto_ban_login_failure(&state, &ip, failures).await;
                return Err(AppError::api(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    rust_i18n::t!(
                        "errors.rate_limited",
                        minutes = state.config.security.login_lockout_minutes as i64
                    )
                    .to_string(),
                ));
            }
            return Err(AppError::api(
                StatusCode::UNAUTHORIZED,
                "invalid_totp",
                rust_i18n::t!("errors.invalid_totp").to_string(),
            ));
        }
    }
    state.login_limiter.clear(&limiter_key);
    let (success, cookie) = issue_session(
        &state,
        user.id,
        &user.username,
        &user.role,
        user.totp_enabled,
        &headers,
    )
    .await?;
    log_login(&state, &user.username, &ip, &headers, "success", "", now).await;
    let _ = write_audit(
        &state.db,
        &user.username,
        &ip,
        "auth.login",
        &user.username,
        "success",
        &json!({ "user_agent": user_agent(&headers) }),
        started.elapsed().as_millis() as i64,
    )
    .await;
    json_with_optional_cookie(success, Some(cookie))
}

pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let ip = client_ip(&headers);
    let _ = state
        .db
        .delete_session_for_user(auth.session_id.clone(), auth.user_id)
        .await;
    state.bump_session_epoch();
    let _ = write_audit(
        &state.db,
        &auth.username,
        &ip,
        "auth.logout",
        &auth.username,
        "success",
        &json!({}),
        0,
    )
    .await;
    let cookie = clear_session_cookie(cookie_secure(&state));
    json_with_optional_cookie(OkData { ok: true }, Some(cookie))
}

// ---------------------------------------------------------------------------
// Sessions & password
// ---------------------------------------------------------------------------

pub async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<SessionListData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::GET).await?;
    let rows = state.db.list_sessions(auth.user_id).await?;
    let items = rows
        .into_iter()
        .map(|info| SessionItem {
            current: info.id == auth.session_id,
            info,
        })
        .collect();
    Ok(Json(ApiResponse {
        data: SessionListData { items },
    }))
}

pub async fn delete_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::DELETE).await?;
    let n = state
        .db
        .delete_session_for_user(session_id.clone(), auth.user_id)
        .await?;
    if n == 0 {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "session_not_found",
            rust_i18n::t!("errors.session_not_found").to_string(),
        ));
    }
    state.bump_session_epoch();
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "session.revoke",
        &session_id,
        "success",
        &json!({}),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

pub async fn revoke_other_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<RevokeOthersData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let revoked = state
        .db
        .delete_other_sessions(auth.user_id, auth.session_id.clone())
        .await? as u64;
    if revoked > 0 {
        state.bump_session_epoch();
    }
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "session.revoke_others",
        &auth.username,
        "success",
        &json!({ "revoked": revoked }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: RevokeOthersData { revoked },
    }))
}

pub async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<ChangePasswordBody>, JsonRejection>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    validate_password(&body.new_password)?;
    let user = state
        .db
        .find_user_by_id(auth.user_id)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    let ok = verify_password_async(body.current_password, user.password_hash).await;
    if !ok {
        let _ = write_audit(
            &state.db,
            &auth.username,
            &client_ip(&headers),
            "password.change",
            &auth.username,
            "failed",
            &json!({ "reason": "current_password_wrong" }),
            0,
        )
        .await;
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "current_password_wrong",
            rust_i18n::t!("errors.current_password_wrong").to_string(),
        ));
    }
    let new_hash = hash_password_async(body.new_password).await?;
    state.db.update_password(auth.user_id, new_hash).await?;
    let revoked = state
        .db
        .delete_other_sessions(auth.user_id, auth.session_id.clone())
        .await? as u64;
    if revoked > 0 {
        state.bump_session_epoch();
    }
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "password.change",
        &auth.username,
        "success",
        &json!({ "revoked_sessions": revoked }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

// ---------------------------------------------------------------------------
// TOTP two-factor authentication
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct TotpSetupData {
    pub secret: String,
    pub otpauth_url: String,
}

#[derive(Debug, Deserialize)]
pub struct TotpEnableBody {
    code: String,
}

#[derive(Debug, Deserialize)]
pub struct TotpDisableBody {
    password: String,
}

pub async fn totp_setup(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<TotpSetupData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let user = state
        .db
        .find_user_by_id(auth.user_id)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    if user.totp_enabled {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "totp_already_enabled",
            rust_i18n::t!("errors.totp_already_enabled").to_string(),
        ));
    }
    let secret = generate_totp_secret();
    let stored = secret_store_for(&state)?.encrypt(&secret)?;
    state.db.set_totp(auth.user_id, stored, false).await?;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "auth.totp.setup",
        &auth.username,
        "success",
        &json!({}),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: TotpSetupData {
            otpauth_url: totp_uri("zaook", &auth.username, &secret),
            secret,
        },
    }))
}

pub async fn totp_enable(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<TotpEnableBody>, JsonRejection>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let user = state
        .db
        .find_user_by_id(auth.user_id)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    if user.totp_enabled {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "totp_already_enabled",
            rust_i18n::t!("errors.totp_already_enabled").to_string(),
        ));
    }
    if user.totp_secret.is_empty() {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "totp_not_setup",
            rust_i18n::t!("errors.totp_not_setup").to_string(),
        ));
    }
    let totp_secret = decrypt_totp(&state, &user.totp_secret)?;
    if !verify_totp(&totp_secret, &body.code, now_unix()) {
        let _ = write_audit(
            &state.db,
            &auth.username,
            &client_ip(&headers),
            "auth.totp.enable",
            &auth.username,
            "failed",
            &json!({ "reason": "invalid_code" }),
            0,
        )
        .await;
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_totp",
            rust_i18n::t!("errors.invalid_totp").to_string(),
        ));
    }
    state
        .db
        .set_totp(auth.user_id, user.totp_secret.clone(), true)
        .await?;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "auth.totp.enable",
        &auth.username,
        "success",
        &json!({}),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

pub async fn totp_disable(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<TotpDisableBody>, JsonRejection>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let user = state
        .db
        .find_user_by_id(auth.user_id)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    if !user.totp_enabled {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "totp_disabled",
            rust_i18n::t!("errors.totp_disabled").to_string(),
        ));
    }
    let ok = verify_password_async(body.password, user.password_hash).await;
    if !ok {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "current_password_wrong",
            rust_i18n::t!("errors.current_password_wrong").to_string(),
        ));
    }
    state
        .db
        .set_totp(auth.user_id, String::new(), false)
        .await?;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "auth.totp.disable",
        &auth.username,
        "success",
        &json!({}),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

// ---------------------------------------------------------------------------
// User management (RBAC)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct UserItem {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub totp_enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub current: bool,
}

#[derive(Debug, Serialize)]
pub struct UserListData {
    pub items: Vec<UserItem>,
}

#[derive(Debug, Deserialize)]
pub struct CreateUserBody {
    username: String,
    password: String,
    role: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateUserBody {
    role: String,
}

#[derive(Debug, Deserialize)]
pub struct ResetUserPasswordBody {
    new_password: String,
}

pub async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<UserListData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::GET).await?;
    let rows = state.db.list_users().await?;
    let items = rows
        .into_iter()
        .map(|u| UserItem {
            current: u.id == auth.user_id,
            id: u.id,
            username: u.username,
            role: u.role,
            totp_enabled: u.totp_enabled,
            created_at: u.created_at,
            updated_at: u.updated_at,
        })
        .collect();
    Ok(Json(ApiResponse {
        data: UserListData { items },
    }))
}

pub async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<CreateUserBody>, JsonRejection>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let username = body.username.trim().to_string();
    validate_username(&username)?;
    validate_password(&body.password)?;
    let role = validate_assignable_role(&state.db, &body.role, &auth.role).await?;
    if state.db.find_user_by_username(&username).await?.is_some() {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "username_exists",
            rust_i18n::t!("errors.username_exists").to_string(),
        ));
    }
    let hash = hash_password_async(body.password).await?;
    let now = now_unix();
    state
        .db
        .create_user_with_role(username.clone(), hash, &role, now)
        .await?;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "users.create",
        &username,
        "success",
        &json!({ "role": role }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

pub async fn update_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    payload: Result<Json<UpdateUserBody>, JsonRejection>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::PUT).await?;
    let body = json_body(payload)?;
    let role = validate_assignable_role(&state.db, &body.role, &auth.role).await?;
    let target = state
        .db
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(user_not_found)?;
    if target.id == auth.user_id && target.role != role {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "cannot_change_own_role",
            rust_i18n::t!("errors.cannot_change_own_role").to_string(),
        ));
    }
    if target.role == "admin" && role != "admin" && state.db.count_admins().await? <= 1 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "last_admin",
            rust_i18n::t!("errors.last_admin").to_string(),
        ));
    }
    state.db.update_user_role(user_id, role.clone()).await?;
    state.bump_session_epoch();
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "users.role",
        &target.username,
        "success",
        &json!({ "from": target.role, "to": role }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

pub async fn reset_user_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    payload: Result<Json<ResetUserPasswordBody>, JsonRejection>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    validate_password(&body.new_password)?;
    let target = state
        .db
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(user_not_found)?;
    let hash = hash_password_async(body.new_password).await?;
    state.db.update_password(user_id, hash).await?;
    let _ = state.db.delete_other_sessions(user_id, String::new()).await;
    state.bump_session_epoch();
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "users.password",
        &target.username,
        "success",
        &json!({}),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

pub async fn delete_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::DELETE).await?;
    if user_id == auth.user_id {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "cannot_delete_self",
            rust_i18n::t!("errors.cannot_delete_self").to_string(),
        ));
    }
    let target = state
        .db
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(user_not_found)?;
    if target.role == "admin" && state.db.count_admins().await? <= 1 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "last_admin",
            rust_i18n::t!("errors.last_admin").to_string(),
        ));
    }
    state.db.delete_user(user_id).await?;
    state.bump_session_epoch();
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "users.delete",
        &target.username,
        "success",
        &json!({}),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

fn user_not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "user_not_found",
        rust_i18n::t!("errors.user_not_found").to_string(),
    )
}

// ---------------------------------------------------------------------------
// Audit logs
// ---------------------------------------------------------------------------

pub async fn audit_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Result<Json<ApiResponse<AuditListData>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let action = query.action.and_then(|a| {
        let trimmed = a.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let (items, total) = state.db.list_audit(page, page_size, action).await?;
    Ok(Json(ApiResponse {
        data: AuditListData {
            items,
            total,
            page,
            page_size,
        },
    }))
}

/// Fallback for unknown API routes so they return structured JSON, not the SPA page.
pub async fn api_not_found() -> Response {
    AppError::localized(StatusCode::NOT_FOUND, "errors", "not_found").response()
}

// ---------------------------------------------------------------------------
// WebSocket (phase-0 connectivity endpoint, now authenticated)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct LiveTick {
    kind: &'static str,
    seq: u64,
    cpu_pct: f64,
    mem_pct: f64,
    net_rx_kbps: u64,
    net_tx_kbps: u64,
    timestamp_ms: u128,
}

#[derive(Serialize)]
struct EchoMessage {
    kind: &'static str,
    text: String,
    timestamp_ms: u128,
}

// ---------------------------------------------------------------------------
// 阶段 3：系统指标
// ---------------------------------------------------------------------------

pub async fn system_metrics(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<MetricsSnapshot>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    Ok(Json(ApiResponse {
        data: state.metrics.snapshot(),
    }))
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default)]
    range: HistoryRange,
}

pub async fn metrics_history(
    access: FileAccess,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> Result<Json<ApiResponse<History>>, AppError> {
    let Query(query) = query.map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_range",
            rust_i18n::t!("metrics.invalid_range").to_string(),
        )
    })?;
    let data = query.range.query(&access.state.db, now_unix()).await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Deserialize)]
pub struct HistoryExportQuery {
    #[serde(default)]
    range: HistoryRange,
    #[serde(default)]
    format: HistoryExportFormat,
}

pub async fn metrics_history_export(
    access: FileAccess,
    query: Result<Query<HistoryExportQuery>, QueryRejection>,
) -> Result<Response, AppError> {
    let Query(query) = query.map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_export",
            rust_i18n::t!("metrics.invalid_export").to_string(),
        )
    })?;
    let to_ts = now_unix();
    let export = query.range.export(&access.state.db, to_ts).await?;
    let body = match query.format {
        HistoryExportFormat::Csv => export.to_csv().into_bytes(),
        HistoryExportFormat::Json => export.to_json()?,
    };
    let filename = format!(
        "zaook-metrics-{}-{to_ts}.{}",
        query.range.as_str(),
        query.format.as_str()
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(query.format.content_type()),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .map_err(|e| AppError::Internal(format!("metrics export filename: {e}")))?,
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok((headers, body).into_response())
}

pub async fn get_metrics_config(
    access: FileAccess,
) -> Result<Json<ApiResponse<HistoryConfig>>, AppError> {
    Ok(Json(ApiResponse {
        data: access.state.metrics.history_config(),
    }))
}

pub async fn put_metrics_config(
    access: FileAccess,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<ApiResponse<HistoryConfig>>, AppError> {
    let Json(value) = payload.map_err(|_| history::invalid_config())?;
    let config = HistoryConfig::parse(&value)?;
    let hub = access.state.metrics.clone();
    let db = access.state.db.clone();
    let hub = access
        .run(
            "settings.metrics",
            history::CONFIG_KEY.into(),
            json!(config),
            move || {
                hub.save_history_config(&db, config)?;
                Ok(hub)
            },
        )
        .await?;
    Ok(Json(ApiResponse {
        data: hub.history_config(),
    }))
}

pub async fn get_alerts(access: FileAccess) -> Result<Json<ApiResponse<Alerts>>, AppError> {
    let state = access.state;
    let data = state.metrics.alerts(&state.db).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn put_alerts(
    access: FileAccess,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<ApiResponse<Alerts>>, AppError> {
    let Json(value) = payload.map_err(|_| alerts::invalid_config())?;
    let config = AlertsConfig::parse(&value)?;
    let hub = access.state.metrics.clone();
    let db = access.state.db.clone();
    let (hub, db) = access
        .run(
            "settings.alerts",
            alerts::CONFIG_KEY.into(),
            json!(config),
            move || {
                hub.save_alerts(&db, config)?;
                Ok((hub, db))
            },
        )
        .await?;
    let data = hub.alerts(&db).await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Serialize)]
pub struct AlertNotifyView {
    config: NotifyConfig,
    events: Vec<AlertEventRow>,
}

pub async fn get_alert_notify(
    access: FileAccess,
) -> Result<Json<ApiResponse<AlertNotifyView>>, AppError> {
    let state = access.state;
    let config = state.metrics.notify_config();
    let events = state.db.list_alert_events(50).await?;
    Ok(Json(ApiResponse {
        data: AlertNotifyView { config, events },
    }))
}

pub async fn put_alert_notify(
    access: FileAccess,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<ApiResponse<AlertNotifyView>>, AppError> {
    let Json(value) = payload.map_err(|_| notify::invalid_config())?;
    let config = NotifyConfig::parse(&value)?;
    // 审计只记录渠道元信息，不落 token 与回调地址。
    let detail = json!({
        "recovery": config.recovery,
        "repeat_secs": config.repeat_secs,
        "duration_secs": config.duration_secs,
        "quiet_enabled": config.quiet_enabled,
        "quiet_start": config.quiet_start,
        "quiet_end": config.quiet_end,
        "daily_limit": config.daily_limit,
        "channels": config
            .channels
            .iter()
            .map(|c| json!({ "id": c.id, "name": c.name, "kind": c.kind, "enabled": c.enabled }))
            .collect::<Vec<_>>(),
    });
    let hub = access.state.metrics.clone();
    let db = access.state.db.clone();
    let (hub, db) = access
        .run(
            "settings.alerts.notify",
            notify::CONFIG_KEY.into(),
            detail,
            move || {
                hub.save_notify(&db, config)?;
                Ok((hub, db))
            },
        )
        .await?;
    let config = hub.notify_config();
    let events = db.list_alert_events(50).await?;
    Ok(Json(ApiResponse {
        data: AlertNotifyView { config, events },
    }))
}

pub async fn test_alert_notify(
    access: FileAccess,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<ApiResponse<notify::TestResult>>, AppError> {
    let Json(value) = payload.map_err(|_| notify::invalid_config())?;
    let channel = Channel::parse_for_test(&value)?;
    let target = format!("{}:{}", channel.kind.as_str(), channel.name);
    let mut detail = json!({ "kind": channel.kind, "name": channel.name.as_str() });
    let started = std::time::Instant::now();
    let outcome = tokio::task::spawn_blocking(move || notify::test_channel(&channel))
        .await
        .unwrap_or_else(|e| notify::TestResult {
            ok: false,
            error: Some(format!("worker: {e}")),
        });
    detail["ok"] = json!(outcome.ok);
    if let Some(error) = &outcome.error {
        detail["error"] = json!(error);
    }
    let data = access
        .audited(
            "alerts.notify.test",
            &target,
            detail,
            started,
            Ok(outcome.clone()),
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn send_ws_json(socket: &mut WebSocket, value: serde_json::Value) -> bool {
    match serde_json::to_string(&value) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => true,
    }
}

/// Browser WebSocket upgrades cannot set headers; `?token=` carries the session token.
pub(crate) fn ws_auth_headers(
    query: &std::collections::HashMap<String, String>,
    mut headers: HeaderMap,
) -> HeaderMap {
    if let Some(token) = query.get("token").filter(|t| !t.is_empty())
        && let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(header::AUTHORIZATION, value);
    }
    headers
}

/// Watches session epoch bumps and periodically revalidates the session for
/// long-lived WebSocket connections.
pub(crate) struct WsSessionMonitor {
    state: AppState,
    headers: HeaderMap,
    epoch: watch::Receiver<u64>,
}

impl WsSessionMonitor {
    pub(crate) fn new(state: &AppState, headers: HeaderMap) -> Self {
        Self {
            state: state.clone(),
            headers,
            epoch: state.session_epoch.subscribe(),
        }
    }

    /// Returns `true` when the session (or global epoch) has been invalidated.
    pub(crate) async fn wait_invalidated(&mut self) -> bool {
        let epoch = &mut self.epoch;
        let state = &self.state;
        let headers = &self.headers;
        tokio::select! {
            _ = epoch.changed() => true,
            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) =>
                !crate::auth::session_still_valid(state, headers).await,
        }
    }
}

pub(crate) async fn authenticate_ws(
    state: &AppState,
    query: &std::collections::HashMap<String, String>,
    headers: HeaderMap,
    permission: &str,
) -> Result<crate::auth::SessionAuth, AppError> {
    let headers = ws_auth_headers(query, headers);
    let auth = authenticate(state, &headers, &Method::GET).await?;
    let role_perms = resolve_role_permissions(&state.db, &auth.role)
        .await?
        .unwrap_or_default();
    let allowed = if auth.api_key_id.is_some() {
        scoped_permission(&role_perms, &auth.scopes, permission)
    } else {
        role_perms.iter().any(|p| p == "*" || p == permission)
    };
    if !allowed {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "forbidden",
            rust_i18n::t!("errors.forbidden").to_string(),
        ));
    }
    Ok(auth)
}

async fn require_service_scope(
    state: &AppState,
    auth: &crate::auth::SessionAuth,
    unit: &str,
    action: &str,
) -> Result<(), AppError> {
    if !crate::resource_scope::is_resource_allowed(
        &state.db,
        auth.user_id,
        &auth.role,
        "service",
        unit,
        action,
    )
    .await?
    {
        return Err(crate::resource_scope::forbidden());
    }
    Ok(())
}

pub async fn ws_metrics_handler(
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let headers = ws_auth_headers(&query, headers);
    authenticate_ws(&state, &query, headers.clone(), "metrics.read").await?;
    let monitor = WsSessionMonitor::new(&state, headers);
    let snapshot = state.metrics.snapshot();
    let rx = state.metrics.subscribe();
    let hub = state.metrics.clone();
    Ok(ws.on_upgrade(move |socket| handle_metrics_socket(socket, hub, snapshot, rx, monitor)))
}

async fn handle_metrics_socket(
    mut socket: WebSocket,
    hub: MetricsHub,
    snapshot: MetricsSnapshot,
    mut rx: broadcast::Receiver<MetricsEvent>,
    mut monitor: WsSessionMonitor,
) {
    if !send_ws_json(&mut socket, json!({ "kind": "snapshot", "data": snapshot })).await {
        return;
    }
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(MetricsEvent::Sample(sample)) => {
                        if !send_ws_json(&mut socket, json!({ "kind": "sample", "data": sample })).await {
                            break;
                        }
                    }
                    Ok(MetricsEvent::Error(message)) => {
                        if !send_ws_json(&mut socket, json!({ "kind": "error", "message": message, "timestamp_ms": now_ms() })).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        let snap = hub.snapshot();
                        if !send_ws_json(&mut socket, json!({ "kind": "snapshot", "data": snap, "lagged": skipped })).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            invalidated = monitor.wait_invalidated() => {
                if invalidated {
                    break;
                }
            }
            maybe_msg = socket.recv() => {
                match maybe_msg {
                    Some(Ok(Message::Text(text))) => {
                        let cmd = text.trim();
                        if cmd == "ping" {
                            let _ = send_ws_json(&mut socket, json!({ "kind": "pong", "timestamp_ms": now_ms() })).await;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

pub async fn ws_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    Ok(ws.on_upgrade(handle_socket))
}

async fn handle_socket(mut socket: WebSocket) {
    let welcome = EchoMessage {
        kind: "system",
        text: rust_i18n::t!("server.ws_connected").to_string(),
        timestamp_ms: now_ms() as u128,
    };
    if let Ok(json) = serde_json::to_string(&welcome) {
        let _ = socket.send(Message::Text(json.into())).await;
    }

    let mut ticker = interval(std::time::Duration::from_secs(1));
    let mut seq: u64 = 0;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                seq += 1;
                let tick = LiveTick {
                    kind: "tick",
                    seq,
                    cpu_pct: ((seq as f64 * 13.7).sin().abs() * 65.0 + 12.0),
                    mem_pct: ((seq as f64 * 0.4).cos().abs() * 20.0 + 38.0),
                    net_rx_kbps: 120 + (seq * 37) % 880,
                    net_tx_kbps: 45 + (seq * 29) % 410,
                    timestamp_ms: now_ms() as u128,
                };
                if let Ok(json) = serde_json::to_string(&tick)
                    && socket.send(Message::Text(json.into())).await.is_err() {
                        break;
                    }
            }
            maybe_msg = socket.recv() => {
                match maybe_msg {
                    Some(Ok(Message::Text(text))) => {
                        let echo = EchoMessage {
                            kind: "echo",
                            text: format!("{}: {}", rust_i18n::t!("server.ws_echo_prefix"), text),
                            timestamp_ms: now_ms() as u128,
                        };
                        if let Ok(json) = serde_json::to_string(&echo)
                            && socket.send(Message::Text(json.into())).await.is_err() {
                                break;
                            }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 阶段 4：进程 / 端口 / 服务 / 计划任务
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct SignalBody {
    signal: String,
    start_ticks: u64,
    #[serde(default)]
    confirm: bool,
}

#[derive(Debug, Deserialize)]
pub struct ServiceActionBody {
    action: String,
    #[serde(default)]
    confirm: bool,
}

#[derive(Debug, Deserialize)]
pub struct JournalQuery {
    lines: Option<u32>,
}

pub async fn list_processes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<crate::ops::ProcessQuery>,
) -> Result<Json<ApiResponse<crate::ops::ProcessList>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    Ok(Json(ApiResponse {
        data: crate::ops::process_list(&query),
    }))
}

pub async fn signal_process(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<u32>,
    payload: Result<Json<SignalBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::signal_process(
        pid,
        body.start_ticks,
        &body.signal,
        body.confirm,
        &auth.username,
        &ip,
        &state,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn list_ports(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    Ok(Json(ApiResponse {
        data: json!({ "items": crate::ops::collect_ports() }),
    }))
}

#[derive(Debug, Deserialize)]
pub struct BatchSignalBody {
    #[serde(default)]
    targets: Vec<crate::ops::SignalTarget>,
    #[serde(default)]
    signal: String,
    #[serde(default)]
    confirm: bool,
}

pub async fn batch_signal_process(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<BatchSignalBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::signal_batch(
        &body.targets,
        &body.signal,
        body.confirm,
        &auth.username,
        &ip,
        &state,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn process_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<u32>,
) -> Result<Json<ApiResponse<crate::ops::ProcessDetail>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    let data = tokio::task::spawn_blocking(move || crate::ops::collect_process_detail(pid))
        .await
        .map_err(|e| AppError::Internal(format!("process detail task failed: {e}")))??;
    Ok(Json(ApiResponse { data }))
}

#[derive(Debug, Deserialize)]
pub struct NiceBody {
    nice: i32,
    #[serde(default)]
    start_ticks: u64,
    #[serde(default)]
    confirm: bool,
}

pub async fn nice_process(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<u32>,
    payload: Result<Json<NiceBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::renice_process(
        pid,
        body.start_ticks,
        body.nice,
        body.confirm,
        &auth.username,
        &ip,
        &state,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Debug, Deserialize)]
pub struct AffinityBody {
    #[serde(default)]
    cpus: Vec<u32>,
    #[serde(default)]
    start_ticks: u64,
    #[serde(default)]
    confirm: bool,
}

pub async fn affinity_process(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pid): Path<u32>,
    payload: Result<Json<AffinityBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::set_process_affinity(
        pid,
        body.start_ticks,
        &body.cpus,
        body.confirm,
        &auth.username,
        &ip,
        &state,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Debug, Deserialize)]
pub struct OccupancyQuery {
    #[serde(default)]
    path: String,
}

pub async fn occupying_processes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OccupancyQuery>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    crate::ops::validate_occupancy_path(&query.path)?;
    let path = query.path.clone();
    let items = tokio::task::spawn_blocking(move || crate::ops::path_occupants(&path))
        .await
        .map_err(|e| AppError::Internal(format!("occupancy task failed: {e}")))??;
    Ok(Json(ApiResponse {
        data: json!({ "path": query.path, "items": items }),
    }))
}

pub async fn port_connections(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(port): Path<u16>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    let items = tokio::task::spawn_blocking(move || crate::ops::port_connections(port))
        .await
        .map_err(|e| AppError::Internal(format!("port connections task failed: {e}")))?;
    Ok(Json(ApiResponse {
        data: json!({ "port": port, "items": items }),
    }))
}

#[derive(Debug, Deserialize)]
pub struct DisconnectBody {
    #[serde(default)]
    confirm: bool,
}

pub async fn disconnect_port(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(port): Path<u16>,
    payload: Result<Json<DisconnectBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::disconnect_port(port, body.confirm, &auth.username, &ip, &state).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn list_services(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<crate::ops::ServiceList>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::GET).await?;
    let mut list = crate::ops::list_services().await?;
    if auth.role != "admin" {
        let mut kept = Vec::with_capacity(list.items.len());
        for item in list.items {
            if crate::resource_scope::is_resource_allowed(
                &state.db,
                auth.user_id,
                &auth.role,
                "service",
                &item.unit,
                "read",
            )
            .await?
            {
                kept.push(item);
            }
        }
        list.items = kept;
    }
    Ok(Json(ApiResponse { data: list }))
}

pub async fn service_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(unit): Path<String>,
    payload: Result<Json<ServiceActionBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    require_service_scope(&state, &auth, &unit, "manage").await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::service_action(
        &unit,
        &body.action,
        body.confirm,
        &auth.username,
        &ip,
        &state,
    )
    .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn service_journal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(unit): Path<String>,
    Query(query): Query<JournalQuery>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::GET).await?;
    require_service_scope(&state, &auth, &unit, "read").await?;
    let data = crate::ops::service_journal(&unit, query.lines.unwrap_or(200)).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn ws_service_journal_handler(
    State(state): State<AppState>,
    Query(mut query): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let headers = ws_auth_headers(&query, headers);
    let auth = authenticate_ws(&state, &query, headers.clone(), "ops.read").await?;
    let unit = query.remove("unit").unwrap_or_default();
    require_service_scope(&state, &auth, &unit, "read").await?;
    let lines = query.remove("lines");
    let monitor = WsSessionMonitor::new(&state, headers);
    Ok(ws.on_upgrade(move |socket| handle_journal_socket(socket, unit, lines, monitor)))
}

const MAX_JOURNAL_LINE_BYTES: usize = 8192;

fn journal_frame(mut line: String, truncated: bool) -> Message {
    line.retain(|c| c != '\r');
    if truncated || line.len() > MAX_JOURNAL_LINE_BYTES {
        line.truncate(line.floor_char_boundary(MAX_JOURNAL_LINE_BYTES));
        line.push('…');
    }
    Message::Text(json!({"line": line}).to_string().into())
}

async fn handle_journal_socket(
    mut socket: WebSocket,
    unit: String,
    lines: Option<String>,
    mut monitor: WsSessionMonitor,
) {
    use crate::syslog::read_log_line;
    use tokio::io::BufReader;

    let Some(mut command) = crate::ops::journal_follow_command(&unit, lines.as_deref()) else {
        let error =
            json!({"error": "invalid_unit", "message": rust_i18n::t!("ops.journal_invalid_unit")});
        send_ws_json(&mut socket, error).await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    };
    let Ok(mut child) = command.spawn() else {
        let error = json!({"error": "journal_unavailable", "message": rust_i18n::t!("ops.journal_follow_unavailable")});
        send_ws_json(&mut socket, error).await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    };

    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut stderr = BufReader::new(child.stderr.take().expect("piped stderr"));
    let (mut tx, mut rx) = socket.split();
    let forward = async {
        const READ_LIMIT: usize = MAX_JOURNAL_LINE_BYTES * 2;
        let (mut out_open, mut err_open) = (true, true);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        while out_open || err_open {
            let (result, line, open) = tokio::select! {
                result = read_log_line(&mut stdout, &mut out, READ_LIMIT + 1), if out_open => {
                    (result, &mut out, &mut out_open)
                }
                result = read_log_line(&mut stderr, &mut err, READ_LIMIT + 1), if err_open => {
                    (result, &mut err, &mut err_open)
                }
            };
            match result {
                Ok(true) => {
                    let truncated = line.len() > READ_LIMIT;
                    let text = match std::str::from_utf8(line) {
                        Ok(text) => text,
                        Err(e) if truncated && e.error_len().is_none() => {
                            std::str::from_utf8(&line[..e.valid_up_to()]).expect("valid UTF-8 prefix")
                        }
                        Err(_) => break,
                    };
                    let frame = journal_frame(text.to_owned(), truncated);
                    line.clear();
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                }
                Ok(false) => *open = false,
                Err(_) => break,
            }
        }
    };
    // 即使没有日志或发送受背压阻塞，也要及时响应客户端断开。
    let disconnected = async {
        while let Some(Ok(msg)) = rx.next().await {
            if matches!(msg, Message::Close(_)) {
                break;
            }
        }
    };
    tokio::select! {
        _ = forward => {}
        _ = disconnected => {}
        invalidated = monitor.wait_invalidated() => {
            if invalidated {}
        }
    }
    let _ = child.start_kill();
    if let Err(error) = child.wait().await {
        tracing::warn!(kind = ?error.kind(), "failed to reap journalctl");
    }
    let _ = tx.close().await;
}

pub async fn get_unit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(unit): Path<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::GET).await?;
    require_service_scope(&state, &auth, &unit, "read").await?;
    let data = crate::ops::get_unit(&unit, &state).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn put_unit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(unit): Path<String>,
    payload: Result<Json<crate::ops::UnitSaveBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::PUT).await?;
    require_service_scope(&state, &auth, &unit, "manage").await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::save_unit(&unit, &body, &auth.username, &ip, &state).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn rollback_unit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(unit): Path<String>,
    payload: Result<Json<crate::ops::UnitRollbackBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    require_service_scope(&state, &auth, &unit, "manage").await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::rollback_unit(&unit, &body, &auth.username, &ip, &state).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn get_cron(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<crate::ops::CronData>>, AppError> {
    let _auth = authenticate(&state, &headers, &Method::GET).await?;
    let data = crate::ops::get_cron(&state).await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Deserialize)]
pub struct CronValidateBody {
    content: String,
}

pub async fn validate_cron(
    _access: FileAccess,
    payload: Result<Json<CronValidateBody>, JsonRejection>,
) -> Result<Json<ApiResponse<crate::ops::CronValidation>>, AppError> {
    let body = json_body(payload)?;
    Ok(Json(ApiResponse {
        data: crate::ops::validate_cron(&body.content),
    }))
}

pub async fn save_cron(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<crate::ops::CronSaveBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::PUT).await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::save_cron(&body, &auth.username, &ip, &state).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn toggle_cron(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<crate::ops::CronToggleBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    let body = json_body(payload)?;
    let ip = client_ip(&headers);
    let data = crate::ops::toggle_cron(&body, &auth.username, &ip, &state).await?;
    Ok(Json(ApiResponse { data }))
}

// ---------------------------------------------------------------------------
// 阶段 5A：文件管理
// ---------------------------------------------------------------------------

/// 先按真实请求方法鉴权（包括 Cookie 的 CSRF 校验），再提取查询参数或 JSON。
pub struct FileAccess {
    pub(crate) state: AppState,
    pub(crate) user_id: i64,
    pub(crate) actor: String,
    pub(crate) role: String,
    pub(crate) ip: String,
}

impl FromRequestParts<AppState> for FileAccess {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let auth = authenticate(state, &parts.headers, &parts.method).await?;
        Ok(Self {
            state: state.clone(),
            user_id: auth.user_id,
            actor: auth.username,
            role: auth.role,
            ip: client_ip(&parts.headers),
        })
    }
}

impl FileAccess {
    pub(crate) async fn check_files_scope(
        &self,
        paths: &[String],
        manage: bool,
    ) -> Result<(), AppError> {
        for path in paths {
            self.check_file_scope(path, manage).await?;
        }
        Ok(())
    }

    async fn check_file_scope(&self, path: &str, manage: bool) -> Result<(), AppError> {
        if path.is_empty() {
            return Ok(());
        }
        let action = if manage { "manage" } else { "read" };
        crate::resource_scope::check_resource_access(
            &self.state.db,
            self.user_id,
            &self.role,
            "files",
            path,
            action,
        )
        .await
    }

    pub(crate) async fn run<T: Send + 'static>(
        self,
        action: &'static str,
        target: String,
        detail: Value,
        job: impl FnOnce() -> Result<T, AppError> + Send + 'static,
    ) -> Result<T, AppError> {
        if action.starts_with("files.") && !target.is_empty() {
            let action_kind = if matches!(
                action,
                "files.list"
                    | "files.stat"
                    | "files.read"
                    | "files.preview"
                    | "files.download"
                    | "files.delete_plan"
                    | "files.scan_start"
            ) {
                "read"
            } else {
                "manage"
            };
            crate::resource_scope::check_resource_access(
                &self.state.db,
                self.user_id,
                &self.role,
                "files",
                &target,
                action_kind,
            )
            .await?;
        }
        let started = Instant::now();
        let result = tokio::task::spawn_blocking(job)
            .await
            .unwrap_or_else(|e| Err(AppError::Internal(format!("{action}: {e}"))));
        self.audited(action, &target, detail, started, result).await
    }

    pub(crate) async fn audited<T>(
        &self,
        action: &str,
        target: &str,
        mut detail: Value,
        started: Instant,
        result: Result<T, AppError>,
    ) -> Result<T, AppError> {
        let status = match &result {
            Ok(_) => "success",
            Err(err) => {
                detail["code"] = json!(err.code());
                if let AppError::Api {
                    detail: Some(info), ..
                } = err
                {
                    detail["path"] = info["path"].clone();
                }
                "failure"
            }
        };
        if let Err(e) = write_audit(
            &self.state.db,
            &self.actor,
            &self.ip,
            action,
            target,
            status,
            &detail,
            started.elapsed().as_millis() as i64,
        )
        .await
        {
            tracing::warn!(code = e.code(), action, "failed to audit request");
        }
        result
    }
}

#[derive(Deserialize)]
pub struct FilePath {
    #[serde(default)]
    path: String,
}

type FileResponse<T = OkData> = Result<Json<ApiResponse<T>>, AppError>;

fn file_ok() -> FileResponse {
    Ok(Json(ApiResponse {
        data: OkData { ok: true },
    }))
}

pub async fn list_files(
    access: FileAccess,
    Query(query): Query<files::ListQuery>,
) -> FileResponse<files::FileList> {
    let data = access
        .run("files.list", query.path.clone(), json!({}), move || {
            files::list(query)
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn find_files(
    access: FileAccess,
    query: Result<Query<files::FindQuery>, QueryRejection>,
) -> FileResponse<files::FindResult> {
    let query = file_query(query)?;
    access
        .check_files_scope(&[query.root().to_string()], false)
        .await?;
    let data = tokio::task::spawn_blocking(move || files::find(query))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    Ok(Json(ApiResponse { data }))
}

pub async fn stat_file(
    access: FileAccess,
    Query(query): Query<FilePath>,
) -> FileResponse<files::Entry> {
    let data = access
        .run("files.stat", query.path.clone(), json!({}), move || {
            files::stat(&query.path)
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn read_file(
    access: FileAccess,
    Query(query): Query<FilePath>,
) -> FileResponse<files::TextFile> {
    let data = access
        .run("files.read", query.path.clone(), json!({}), move || {
            files::read(&query.path)
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn write_file(
    access: FileAccess,
    payload: Result<Json<files::WriteBody>, JsonRejection>,
) -> FileResponse<Value> {
    let body = json_body(payload)?;
    let data_dir = access
        .state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_owned();
    let data = access
        .run("files.write", body.path.clone(), json!({}), move || {
            files::write(body, &data_dir)
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn upload_file(
    access: FileAccess,
    query: Result<Query<files::UploadQuery>, QueryRejection>,
    body: Body,
) -> FileResponse<files::Uploaded> {
    let Query(query) = query.map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "bad_request",
            rust_i18n::t!("errors.bad_request").to_string(),
        )
    })?;
    let started = Instant::now();
    access
        .check_files_scope(std::slice::from_ref(&query.path), true)
        .await?;
    let tasks = access.state.tasks.clone();
    let task = tasks.start(
        "file_upload",
        rust_i18n::t!("tasks.title_upload"),
        query.path.clone(),
    );
    tasks.update_progress(&task.id, None, rust_i18n::t!("tasks.uploading"));
    let result = files::upload(&query, body.into_data_stream(), files::UPLOAD_LIMIT).await;
    match &result {
        Ok(data) => tasks.succeed(
            &task.id,
            rust_i18n::t!("tasks.upload_done", size = data.size),
        ),
        Err(error) => tasks.fail(&task.id, crate::tasks::failure_text(error)),
    }
    let detail = match &result {
        Ok(data) => json!({"size": data.size, "sha256": data.sha256}),
        Err(_) => json!({}),
    };
    let data = access
        .audited("files.upload", &query.path, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn new_file(
    access: FileAccess,
    payload: Result<Json<FilePath>, JsonRejection>,
) -> FileResponse<Value> {
    let body = json_body(payload)?;
    let data = access
        .run("files.new_file", body.path.clone(), json!({}), move || {
            files::new_file(&body.path)
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn mkdir_file(
    access: FileAccess,
    payload: Result<Json<FilePath>, JsonRejection>,
) -> FileResponse {
    let body = json_body(payload)?;
    access
        .run("files.mkdir", body.path.clone(), json!({}), move || {
            files::mkdir(&body.path)
        })
        .await?;
    file_ok()
}

pub async fn rename_file(
    access: FileAccess,
    payload: Result<Json<files::RenameBody>, JsonRejection>,
) -> FileResponse {
    let body = json_body(payload)?;
    access
        .check_files_scope(&[body.from.clone(), body.to.clone()], true)
        .await?;
    access
        .run(
            "files.rename",
            body.from.clone(),
            json!({"to": body.to}),
            move || files::rename(body),
        )
        .await?;
    file_ok()
}

pub async fn batch_rename_files(
    access: FileAccess,
    payload: Result<Json<files::BatchRenameBody>, JsonRejection>,
) -> FileResponse<files::BatchRenamed> {
    let body = json_body(payload)?;
    let paths: Vec<String> = body
        .items
        .iter()
        .flat_map(|i| {
            let target = std::path::Path::new(&i.path)
                .parent()
                .map(|p| p.join(&i.name).to_string_lossy().into_owned())
                .unwrap_or_default();
            [i.path.clone(), target]
        })
        .collect();
    access.check_files_scope(&paths, true).await?;
    let started = Instant::now();
    let result = tokio::task::spawn_blocking(move || files::batch_rename(body))
        .await
        .unwrap_or_else(|e| Err(AppError::Internal(e.to_string())));
    let detail = match &result {
        Ok(data) => json!({"count": data.renamed}),
        Err(_) => json!({}),
    };
    let data = access
        .audited("files.batch_rename", "批量", detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn chmod_file(
    access: FileAccess,
    payload: Result<Json<files::ChmodBody>, JsonRejection>,
) -> FileResponse {
    let body = json_body(payload)?;
    access
        .run(
            "files.chmod",
            body.path.clone(),
            json!({"mode": body.mode}),
            move || files::chmod(body),
        )
        .await?;
    file_ok()
}

pub async fn plan_delete_files(
    access: FileAccess,
    payload: Result<Json<files::PathsBody>, JsonRejection>,
) -> FileResponse<files::DeletePlan> {
    let paths = json_body(payload)?.paths;
    access.check_files_scope(&paths, false).await?;
    let target = paths.first().cloned().unwrap_or_default();
    let data = access
        .run(
            "files.delete_plan",
            target,
            json!({"count": paths.len()}),
            move || files::delete_plan(paths),
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn delete_files(
    access: FileAccess,
    payload: Result<Json<files::DeleteBody>, JsonRejection>,
) -> FileResponse {
    let body = json_body(payload)?;
    let all_paths: Vec<String> = body.items.iter().map(|i| i.path.clone()).collect();
    access.check_files_scope(&all_paths, true).await?;
    let target = body
        .items
        .first()
        .map(|i| i.path.clone())
        .unwrap_or_default();
    let detail = json!({"count": body.items.len(), "recursive": body.recursive});
    access
        .run("files.delete", target, detail, move || files::delete(body))
        .await?;
    file_ok()
}

pub async fn copy_files(
    access: FileAccess,
    payload: Result<Json<files::TransferBody>, JsonRejection>,
) -> FileResponse {
    let body = json_body(payload)?;
    let mut paths = body.sources.clone();
    paths.push(body.dest_dir.clone());
    access.check_files_scope(&paths, true).await?;
    access
        .run(
            "files.copy",
            body.dest_dir.clone(),
            json!({"count": body.sources.len()}),
            move || files::transfer(body, files::Transfer::Copy),
        )
        .await?;
    file_ok()
}

pub async fn move_files(
    access: FileAccess,
    payload: Result<Json<files::TransferBody>, JsonRejection>,
) -> FileResponse {
    let body = json_body(payload)?;
    let mut paths = body.sources.clone();
    paths.push(body.dest_dir.clone());
    access.check_files_scope(&paths, true).await?;
    access
        .run(
            "files.move",
            body.dest_dir.clone(),
            json!({"count": body.sources.len()}),
            move || files::transfer(body, files::Transfer::Move),
        )
        .await?;
    file_ok()
}

fn file_query<T>(query: Result<Query<T>, QueryRejection>) -> Result<T, AppError> {
    query.map(|Query(value)| value).map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "bad_request",
            rust_i18n::t!("files.bad_request").to_string(),
        )
    })
}

pub async fn preview_file(
    access: FileAccess,
    query: Result<Query<FilePath>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    use tokio::io::AsyncReadExt;

    let query = file_query(query)?;
    let preview = access
        .run("files.preview", query.path.clone(), json!({}), move || {
            let mut ranges = headers.get_all(header::RANGE).iter();
            let range = ranges.next().and_then(|h| h.to_str().ok());
            files::preview(&query.path, range.filter(|_| ranges.next().is_none()))
        })
        .await?;
    let total = preview.total;
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, preview.mime)
        .header(header::CONTENT_DISPOSITION, preview.disposition)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, "sandbox")
        .header(header::CACHE_CONTROL, "private, no-store")
        // 禁止外层 CompressionLayer 改写完整响应的字节表示及 Content-Length。
        .header(header::CONTENT_ENCODING, "identity");
    let length = match preview.range {
        Some(bytes) if bytes.is_empty() => {
            response = response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total}"));
            0
        }
        Some(bytes) => {
            response = response.status(StatusCode::PARTIAL_CONTENT).header(
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{total}", bytes.start, bytes.end - 1),
            );
            bytes.end - bytes.start
        }
        None => total,
    };
    let body = if length == 0 {
        Body::empty()
    } else {
        stream_body(tokio::fs::File::from_std(preview.file).take(length))
    };
    response
        .header(header::CONTENT_LENGTH, length)
        .body(body)
        .map_err(|e| AppError::Internal(e.to_string()))
}

pub async fn download_file(
    access: FileAccess,
    Query(query): Query<FilePath>,
) -> Result<Response, AppError> {
    let (file, disposition) = access
        .run("files.download", query.path.clone(), json!({}), move || {
            files::download(&query.path)
        })
        .await?;
    Ok(stream_download(file, &disposition))
}

fn stream_body(reader: impl tokio::io::AsyncRead + Unpin + Send + 'static) -> Body {
    Body::from_stream(futures_util::stream::try_unfold(
        reader,
        |mut reader| async move {
            use tokio::io::AsyncReadExt;
            let mut buf = Vec::with_capacity(64 * 1024);
            let n = reader.read_buf(&mut buf).await?;
            Ok::<_, io::Error>((n != 0).then_some((buf, reader)))
        },
    ))
}

pub(crate) fn stream_download(file: fs::File, disposition: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        stream_body(tokio::fs::File::from_std(file)),
    )
        .into_response()
}

// 有界通道提供背压；浏览器断开后下一次写入直接停止压缩。
struct ArchiveWriter(tokio::sync::mpsc::Sender<Result<Bytes, AppError>>);

impl io::Write for ArchiveWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(buf)))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub async fn archive_files(
    access: FileAccess,
    payload: Result<Json<files::PathsBody>, JsonRejection>,
) -> Result<Response, AppError> {
    let paths = json_body(payload)?.paths;
    access.check_files_scope(&paths, true).await?;
    let target = paths.first().cloned().unwrap_or_default();
    let detail = json!({"count": paths.len()});
    let tasks = access.state.tasks.clone();
    let task = tasks.start(
        "file_archive",
        rust_i18n::t!("tasks.title_archive"),
        target.clone(),
    );
    let (ready, start) = tokio::sync::oneshot::channel();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        let writer = ArchiveWriter(tx.clone());
        let result = access
            .run("files.archive", target, detail, move || {
                let archive = files::archive(paths)?;
                // 只有初始路径校验通过后才向客户端提交 200 和 gzip 响应头。
                ready
                    .send(())
                    .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
                archive.write(writer)
            })
            .await;
        match &result {
            Ok(()) => tasks.succeed(&task.id, rust_i18n::t!("tasks.archive_done")),
            Err(error) => tasks.fail(&task.id, crate::tasks::failure_text(error)),
        }
        if let Err(e) = result {
            let _ = tx.send(Err(e)).await;
        }
    });
    if start.await.is_err() {
        return Err(match rx.recv().await {
            Some(Err(e)) => e,
            _ => AppError::Internal("archive task stopped".into()),
        });
    }
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"archive.tar.gz\"",
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

pub async fn extract_files(
    access: FileAccess,
    payload: Result<Json<files::ExtractBody>, JsonRejection>,
) -> FileResponse<files::Extracted> {
    let body = json_body(payload)?;
    access.check_file_scope(&body.path, true).await?;
    let destination = body.dest.as_deref().or_else(|| {
        std::path::Path::new(&body.path)
            .parent()
            .and_then(std::path::Path::to_str)
    });
    if let Some(destination) = destination {
        access.check_file_scope(destination, true).await?;
    }
    let target = body.path.clone();
    let started = Instant::now();
    let tasks = access.state.tasks.clone();
    let task = tasks.start(
        "file_extract",
        rust_i18n::t!("tasks.title_extract"),
        target.clone(),
    );
    let result = tokio::task::spawn_blocking(move || files::extract(body))
        .await
        .unwrap_or_else(|e| Err(AppError::Internal(format!("files.extract: {e}"))));
    match &result {
        Ok(data) => tasks.succeed(
            &task.id,
            rust_i18n::t!("tasks.extract_done", files = data.files, dirs = data.dirs),
        ),
        Err(error) => tasks.fail(&task.id, crate::tasks::failure_text(error)),
    }
    let detail = match &result {
        Ok(data) => json!({
            "dest": data.dest, "files": data.files, "dirs": data.dirs, "bytes": data.bytes,
        }),
        Err(_) => json!({}),
    };
    let data = access
        .audited("files.extract", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn start_disk_scan(
    access: FileAccess,
    payload: Result<Json<crate::diskscan::StartBody>, JsonRejection>,
) -> FileResponse<crate::diskscan::StartResponse> {
    let body = json_body(payload)?;
    let manager = access.state.diskscan.clone();
    let data = access
        .run(
            "files.scan_start",
            body.path.clone(),
            json!({}),
            move || manager.start(&body.path),
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn disk_scan_status(
    access: FileAccess,
    Query(query): Query<crate::diskscan::ScanIdQuery>,
) -> FileResponse<crate::diskscan::ScanStatus> {
    let data = access.state.diskscan.status(&query.id)?;
    Ok(Json(ApiResponse { data }))
}

pub async fn disk_scan_result(
    access: FileAccess,
    Query(query): Query<crate::diskscan::ScanIdQuery>,
) -> FileResponse<crate::diskscan::ScanResult> {
    let data = access.state.diskscan.result(&query.id)?;
    Ok(Json(ApiResponse { data }))
}

pub async fn cancel_disk_scan(
    access: FileAccess,
    payload: Result<Json<crate::diskscan::CancelBody>, JsonRejection>,
) -> FileResponse {
    let body = json_body(payload)?;
    let manager = access.state.diskscan.clone();
    access
        .run(
            "files.scan_cancel",
            body.scan_id.clone(),
            json!({}),
            move || manager.cancel(&body.scan_id),
        )
        .await?;
    file_ok()
}

// ---------------------------------------------------------------------------
// 后台任务中心
// ---------------------------------------------------------------------------

fn task_error(status: StatusCode, code: &'static str) -> AppError {
    AppError::localized(status, "tasks", code)
}

pub async fn list_tasks(access: FileAccess) -> FileResponse<crate::tasks::TaskList> {
    let mut items = access.state.tasks.list();
    items.extend(access.state.diskscan.task_snapshots());
    crate::tasks::sort_items(&mut items);
    let running = items.iter().filter(|item| item.status == "running").count();
    let total = items.len();
    Ok(Json(ApiResponse {
        data: crate::tasks::TaskList {
            items,
            running,
            total,
        },
    }))
}

pub async fn cancel_task(access: FileAccess, Path(id): Path<String>) -> FileResponse<Value> {
    let Some(scan_id) = id.strip_prefix("scan:") else {
        return Err(if access.state.tasks.contains(&id) {
            task_error(StatusCode::CONFLICT, "task_not_cancellable")
        } else {
            task_error(StatusCode::NOT_FOUND, "task_not_found")
        });
    };
    let status = access
        .state
        .diskscan
        .status(scan_id)
        .map_err(|_| task_error(StatusCode::NOT_FOUND, "task_not_found"))?;
    if status.state != "running" {
        return Err(task_error(StatusCode::CONFLICT, "task_not_cancellable"));
    }
    let manager = access.state.diskscan.clone();
    let started = Instant::now();
    let result = manager.cancel(scan_id);
    access
        .audited(
            "tasks.cancel",
            &id,
            json!({"scan_id": scan_id}),
            started,
            result,
        )
        .await
        .map_err(|_| task_error(StatusCode::NOT_FOUND, "task_not_found"))?;
    Ok(Json(ApiResponse {
        data: json!({"id": id, "status": "cancelled"}),
    }))
}

pub async fn clear_tasks(access: FileAccess) -> FileResponse<Value> {
    let cleared = access.state.tasks.clear_finished() + access.state.diskscan.clear_finished();
    Ok(Json(ApiResponse {
        data: json!({ "cleared": cleared }),
    }))
}

// ---------------------------------------------------------------------------
// 阶段 5B：网页终端（PTY + WebSocket + asciicast v2 录制）
// ---------------------------------------------------------------------------

pub async fn create_terminal_session(
    access: FileAccess,
    body_bytes: Bytes,
) -> FileResponse<crate::terminal::SessionInfo> {
    let started = Instant::now();
    let body: crate::terminal::CreateSessionBody = if body_bytes.is_empty() {
        crate::terminal::CreateSessionBody::default()
    } else {
        serde_json::from_slice(&body_bytes).map_err(|_| {
            AppError::api(
                StatusCode::BAD_REQUEST,
                "bad_request",
                rust_i18n::t!("errors.bad_request").to_string(),
            )
        })?
    };

    let req_cwd = body.cwd.clone().unwrap_or_else(|| "/".to_string());
    let container = body.container.clone();
    let manager = access.state.terminal.clone();
    let res = async {
        if let Some(id) = body.container.as_deref() {
            access.state.modules.guard("/docker")?;
            crate::docker::check_terminal(id).await?;
        }
        tokio::task::spawn_blocking(move || manager.create(body))
            .await
            .map_err(|e| {
                AppError::api(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "terminal_io",
                    format!("{}: {e}", rust_i18n::t!("terminal.terminal_io")),
                )
            })?
    }
    .await;

    let duration_ms = started.elapsed().as_millis() as i64;
    match res {
        Ok(info) => {
            let detail = json!({ "cwd": info.cwd, "container": container });
            if let Err(e) = write_audit(
                &access.state.db,
                &access.actor,
                &access.ip,
                "terminal.create",
                &info.session_id,
                "success",
                &detail,
                duration_ms,
            )
            .await
            {
                tracing::warn!(code = e.code(), "failed to audit terminal.create");
            }
            Ok(Json(ApiResponse { data: info }))
        }
        Err(err) => {
            let detail = json!({ "cwd": req_cwd, "container": container, "code": err.code() });
            if let Err(e) = write_audit(
                &access.state.db,
                &access.actor,
                &access.ip,
                "terminal.create",
                &req_cwd,
                "failure",
                &detail,
                duration_ms,
            )
            .await
            {
                tracing::warn!(code = e.code(), "failed to audit terminal.create");
            }
            Err(err)
        }
    }
}

pub async fn list_terminal_sessions(
    access: FileAccess,
) -> FileResponse<crate::terminal::SessionListData> {
    let data = access.state.terminal.list();
    Ok(Json(ApiResponse { data }))
}

pub async fn delete_terminal_session(access: FileAccess, Path(id): Path<String>) -> FileResponse {
    let manager = access.state.terminal.clone();
    let target_id = id.clone();
    access
        .run("terminal.close", id, json!({}), move || {
            if manager.close(&target_id) {
                Ok(())
            } else {
                Err(AppError::api(
                    StatusCode::NOT_FOUND,
                    "terminal_not_found",
                    rust_i18n::t!("terminal.terminal_not_found").to_string(),
                ))
            }
        })
        .await?;
    file_ok()
}

pub async fn start_terminal_recording(
    access: FileAccess,
    Path(id): Path<String>,
) -> FileResponse<crate::terminal::RecordStartData> {
    let manager = access.state.terminal.clone();
    let target_id = id.clone();
    let data = access
        .run("terminal.record_start", id, json!({}), move || {
            manager.start_recording(&target_id)
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn stop_terminal_recording(
    access: FileAccess,
    Path(id): Path<String>,
) -> FileResponse<crate::terminal::RecordStopData> {
    let manager = access.state.terminal.clone();
    let target_id = id.clone();
    let data = access
        .run("terminal.record_stop", id, json!({}), move || {
            manager.stop_recording(&target_id)
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn list_terminal_recordings(
    access: FileAccess,
) -> FileResponse<crate::terminal::RecordingListData> {
    let manager = access.state.terminal.clone();
    let data = tokio::task::spawn_blocking(move || manager.list_recordings())
        .await
        .map_err(|e| {
            AppError::api(
                StatusCode::INTERNAL_SERVER_ERROR,
                "terminal_recording_failed",
                format!(
                    "{}: {e}",
                    rust_i18n::t!("terminal.terminal_recording_failed")
                ),
            )
        })??;
    Ok(Json(ApiResponse { data }))
}

pub async fn get_terminal_recording(
    access: FileAccess,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    let manager = access.state.terminal.clone();
    let content = tokio::task::spawn_blocking(move || manager.read_recording(&name))
        .await
        .map_err(|e| {
            AppError::api(
                StatusCode::INTERNAL_SERVER_ERROR,
                "terminal_recording_failed",
                format!(
                    "{}: {e}",
                    rust_i18n::t!("terminal.terminal_recording_failed")
                ),
            )
        })??;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-asciicast; charset=utf-8"),
    );
    Ok((headers, content).into_response())
}

struct TerminalWsGuard {
    manager: crate::terminal::TerminalManager,
    session: Arc<crate::terminal::TerminalSession>,
}

impl TerminalWsGuard {
    fn close_now(&self) {
        self.manager.close(self.session.session_id());
    }
}

impl Drop for TerminalWsGuard {
    fn drop(&mut self) {
        // A short transport drop detaches rather than kills the PTY, allowing
        // the same operator to reconnect within the reaper grace period.
        self.session.detach_ws();
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalWsClientMessage {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
    Ping,
}

pub async fn ws_terminal_handler(
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let headers = ws_auth_headers(&query, headers);
    let auth = authenticate_ws(&state, &query, headers.clone(), "terminal.execute").await?;
    crate::resource_scope::guard_request(&state, &auth, "/ws/terminal", &Method::GET).await?;

    let session_id = query
        .get("id")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "terminal_not_found",
                rust_i18n::t!("terminal.terminal_not_found").to_string(),
            )
        })?
        .clone();

    let session = state.terminal.get(&session_id)?;
    session.try_attach_ws()?;

    let guard = TerminalWsGuard {
        manager: state.terminal.clone(),
        session: session.clone(),
    };
    let monitor = WsSessionMonitor::new(&state, headers);

    Ok(ws.on_upgrade(move |socket| handle_terminal_socket(socket, session, guard, monitor)))
}

async fn handle_terminal_socket(
    mut socket: WebSocket,
    session: Arc<crate::terminal::TerminalSession>,
    _guard: TerminalWsGuard,
    mut monitor: WsSessionMonitor,
) {
    use tokio::sync::broadcast::error::{RecvError, TryRecvError};

    let mut output_rx = session.subscribe();
    let mut exit_rx = session.subscribe_exit();

    let (cols, rows) = session.size();
    let ready = json!({
        "type": "ready",
        "session_id": session.session_id(),
        "cols": cols,
        "rows": rows,
    })
    .to_string();
    if socket.send(Message::Text(ready.into())).await.is_err() {
        return;
    }

    let initial_exit = *exit_rx.borrow();
    if let Some(code) = initial_exit {
        loop {
            match output_rx.try_recv() {
                Ok(chunk) => {
                    if socket.send(Message::Binary(chunk.into())).await.is_err() {
                        return;
                    }
                }
                Err(TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
        let exit_msg = json!({ "type": "exit", "code": code }).to_string();
        let _ = socket.send(Message::Text(exit_msg.into())).await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    loop {
        tokio::select! {
            recv = output_rx.recv() => {
                match recv {
                    Ok(chunk) => {
                        if socket.send(Message::Binary(chunk.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
            changed = exit_rx.changed() => {
                let code_opt = *exit_rx.borrow();
                if let Some(code) = code_opt {
                    loop {
                        match output_rx.try_recv() {
                            Ok(chunk) => {
                                if socket.send(Message::Binary(chunk.into())).await.is_err() {
                                    return;
                                }
                            }
                            Err(TryRecvError::Lagged(_)) => continue,
                            Err(_) => break,
                        }
                    }
                    let exit_msg = json!({ "type": "exit", "code": code }).to_string();
                    let _ = socket.send(Message::Text(exit_msg.into())).await;
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                if changed.is_err() {
                    break;
                }
            }
            invalidated = monitor.wait_invalidated() => {
                if invalidated {
                    _guard.close_now();
                    break;
                }
            }
            ws_msg = socket.recv() => {
                match ws_msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        let _ = session.write_input(bytes.to_vec());
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(cmd) = serde_json::from_str::<TerminalWsClientMessage>(&text) {
                            match cmd {
                                TerminalWsClientMessage::Input { data } => {
                                    let _ = session.write_input(data.into_bytes());
                                }
                                TerminalWsClientMessage::Resize { cols, rows } => {
                                    let _ = session.resize(cols, rows);
                                }
                                TerminalWsClientMessage::Ping => {
                                    let pong = json!({ "type": "pong" }).to_string();
                                    if socket.send(Message::Text(pong.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 阶段 6：模块管理。复用文件与终端的鉴权提取器，先检查会话和 CSRF。
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct ModuleListData {
    items: Vec<ModuleView>,
}

#[derive(Deserialize)]
pub struct ModuleConfigBody {
    #[serde(default)]
    config: Value,
}

type ModuleResponse<T = ModuleView> = Result<Json<ApiResponse<T>>, AppError>;

pub async fn list_modules(access: FileAccess) -> ModuleResponse<ModuleListData> {
    let state = access.state;
    let items = tokio::task::spawn_blocking(move || state.modules.list(&state))
        .await
        .map_err(|e| AppError::Internal(format!("list modules: {e}")))??;
    Ok(Json(ApiResponse {
        data: ModuleListData { items },
    }))
}

pub async fn get_module(access: FileAccess, Path(id): Path<String>) -> ModuleResponse {
    let state = access.state;
    let data = tokio::task::spawn_blocking(move || state.modules.view(&state, &id))
        .await
        .map_err(|e| AppError::Internal(format!("get module: {e}")))??;
    Ok(Json(ApiResponse { data }))
}

impl FileAccess {
    async fn module_action<T>(
        &self,
        action: &'static str,
        id: &str,
        job: impl Future<Output = Result<T, AppError>>,
    ) -> ModuleResponse<T> {
        let started = Instant::now();
        let result = job.await;
        // 配置可能包含敏感字段，审计只记录操作目标和错误码。
        let (status, detail) = match &result {
            Ok(_) => ("success", json!({})),
            Err(e) => ("failure", json!({"code": e.code()})),
        };
        if let Err(e) = write_audit(
            &self.state.db,
            &self.actor,
            &self.ip,
            action,
            id,
            status,
            &detail,
            started.elapsed().as_millis() as i64,
        )
        .await
        {
            tracing::warn!(code = e.code(), action, "failed to audit module request");
        }
        Ok(Json(ApiResponse { data: result? }))
    }

    async fn change_module(self, id: String, change: Change) -> ModuleResponse {
        let action = match change {
            Change::Enable => "module.enable",
            Change::Disable => "module.disable",
            Change::Config(_) => "module.config",
        };
        // 即使客户端在 SQLite 提交期间断开，也要完成缓存发布和审计。
        tokio::spawn(async move {
            let job = self.state.modules.change(&self.state, &id, change);
            self.module_action(action, &id, job).await
        })
        .await
        .map_err(|e| AppError::Internal(format!("{action}: {e}")))?
    }
}

pub async fn enable_module(access: FileAccess, Path(id): Path<String>) -> ModuleResponse {
    access.change_module(id, Change::Enable).await
}

pub async fn disable_module(access: FileAccess, Path(id): Path<String>) -> ModuleResponse {
    access.change_module(id, Change::Disable).await
}

pub async fn configure_module(
    access: FileAccess,
    Path(id): Path<String>,
    payload: Result<Json<ModuleConfigBody>, JsonRejection>,
) -> ModuleResponse {
    let body = json_body(payload)?;
    access.change_module(id, Change::Config(body.config)).await
}

pub async fn check_module(
    access: FileAccess,
    Path(id): Path<String>,
) -> ModuleResponse<ModuleHealth> {
    let state = access.state.clone();
    let target = id.clone();
    access
        .module_action("module.check", &id, async move {
            tokio::task::spawn_blocking(move || state.modules.check(&state, &target))
                .await
                .map_err(|e| AppError::Internal(format!("module.check: {e}")))?
        })
        .await
}

#[cfg(test)]
mod maintenance_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_epoch_bump_is_observed() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (tx, mut rx) = watch::channel(0u64);
            let mut observer = rx.clone();
            let seen = tokio::spawn(async move {
                observer.changed().await.unwrap();
                *observer.borrow_and_update()
            });
            assert_eq!(*rx.borrow_and_update(), 0);
            bump_session_epoch_tx(&tx);
            assert_eq!(seen.await.unwrap(), 1);
            assert!(rx.has_changed().unwrap());
            assert_eq!(*rx.borrow_and_update(), 1);
            assert!(!rx.has_changed().unwrap());
        });
    }

    #[test]
    fn journal_frames_strip_cr_and_truncate_on_utf8_boundaries() {
        let line = |s: String| {
            let Message::Text(frame) = journal_frame(s, false) else {
                panic!("expected text frame");
            };
            serde_json::from_str::<Value>(&frame).unwrap()
        };
        assert_eq!(line("a\rb\r".into()), json!({"line":"ab"}));
        assert_eq!(line(String::new()), json!({"line":""}));
        let full = "a".repeat(8192);
        assert_eq!(line(full.clone())["line"], full);
        assert_eq!(line(format!("{full}b"))["line"], format!("{full}…"));
        let prefix = "a".repeat(8191);
        assert_eq!(line(format!("{prefix}中文"))["line"], format!("{prefix}…"));
    }

    #[test]
    fn validates_settings_payload() {
        assert_eq!(
            parse_settings_update(&json!({"ui.theme": "dark"})).unwrap(),
            "dark"
        );
        assert_eq!(
            parse_settings_update(&json!({"ui.theme": "light"})).unwrap(),
            "light"
        );
        assert_eq!(
            parse_settings_update(&json!({"ui.theme": "system"})).unwrap(),
            "system"
        );
        assert!(parse_settings_update(&json!({"ui.theme": "neon"})).is_err());
        assert!(parse_settings_update(&json!({"ui.theme": 1})).is_err());
        assert!(parse_settings_update(&json!({"other": "x"})).is_err());
        assert!(parse_settings_update(&json!({})).is_err());
        assert!(parse_settings_update(&json!("ui.theme")).is_err());
    }
}
