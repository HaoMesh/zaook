use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::Response,
};
use rand::{Rng, rng};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{api::AppState, error::AppError};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Generate cryptographically secure random bytes encoded as lowercase hex.
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    hex::encode(digest)
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    bool::from(ab.ct_eq(bb))
}

pub fn hash_password(password: &str) -> Result<String, AppError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| AppError::Internal(format!("password hash failed: {e}")))
}

/// Returns freed Argon2 heap pages to the OS on glibc; without this each
/// blocking worker that hashed a password keeps a ~19 MiB arena resident.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_heap() {
    // SAFETY: malloc_trim is thread-safe and only releases unused heap pages.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_heap() {}

pub async fn hash_password_async(password: String) -> Result<String, AppError> {
    tokio::task::spawn_blocking(move || {
        let result = hash_password(&password);
        trim_heap();
        result
    })
    .await
    .map_err(|e| AppError::Internal(format!("password hash task failed: {e}")))?
}

pub fn verify_password(password: &str, password_hash: &str) -> bool {
    let parsed = match PasswordHash::new(password_hash) {
        Ok(p) => p,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub async fn verify_password_async(password: String, password_hash: String) -> bool {
    tokio::task::spawn_blocking(move || {
        let ok = verify_password(&password, &password_hash);
        trim_heap();
        ok
    })
    .await
    .unwrap_or(false)
}

pub fn validate_username(username: &str) -> Result<(), AppError> {
    let valid_len = (3..=32).contains(&username.len());
    let valid_chars = username
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid_len && valid_chars {
        Ok(())
    } else {
        Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_username",
            rust_i18n::t!("errors.username_invalid").to_string(),
        ))
    }
}

pub fn validate_password(password: &str) -> Result<(), AppError> {
    if password.chars().count() < 8 {
        Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "password_too_short",
            rust_i18n::t!("errors.password_too_short").to_string(),
        ))
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Role-based access control
// ---------------------------------------------------------------------------

pub const ROLE_ADMIN: &str = "admin";
pub const ROLE_OPERATOR: &str = "operator";
pub const ROLE_VIEWER: &str = "viewer";

/// Normalizes a role name; returns `None` for unknown roles.
pub fn normalize_role(role: &str) -> Option<&'static str> {
    match role.trim() {
        ROLE_ADMIN => Some(ROLE_ADMIN),
        ROLE_OPERATOR => Some(ROLE_OPERATOR),
        ROLE_VIEWER => Some(ROLE_VIEWER),
        _ => None,
    }
}

/// Permission set granted to a role. `"*"` means unrestricted (admin).
pub fn role_permissions(role: &str) -> &'static [&'static str] {
    match role {
        ROLE_ADMIN => &["*"],
        ROLE_OPERATOR => &[
            "system.read",
            "audit.read",
            "files.read",
            "files.write",
            "metrics.read",
            "terminal.read",
            "terminal.execute",
            "recordings.manage",
            "network.read",
            "firewall.manage",
            "docker.read",
            "docker.manage",
            "ops.read",
            "processes.manage",
            "ports.read",
            "services.manage",
            "cron.manage",
            "cron.run",
            "apps.read",
            "apps.manage",
            "websites.read",
            "websites.manage",
            "website.read",
            "website.manage",
            "certificates.read",
            "certificates.manage",
            "databases.read",
            "databases.manage",
            "firewalls.read",
            "firewalls.manage",
            "ssh.read",
            "ssh.manage",
            "servers.read",
            "servers.manage",
            "syslog.read",
            "syslog.manage",
            "mail.read",
            "mail.write",
            "mail.send",
            "mail.manage",
            "agents.read",
            "agents.run",
            "agents.merge",
            "agents.manage",
            "bots.read",
            "bots.manage",
            "bots.run",
            "bots.approve",
            "connections.read",
            "connections.manage",
            "ftp.read",
            "ftp.manage",
            "backups.read",
            "backups.manage",
            "tasks.manage",
            "monitor.read",
            "monitor.manage",
            "toolbox.read",
            "toolbox.manage",
        ],
        ROLE_VIEWER => &[
            "system.read",
            "files.read",
            "metrics.read",
            "terminal.read",
            "network.read",
            "docker.read",
            "ops.read",
            "ports.read",
            "apps.read",
            "websites.read",
            "website.read",
            "certificates.read",
            "databases.read",
            "firewalls.read",
            "ssh.read",
            "servers.read",
            "syslog.read",
            "mail.read",
            "agents.read",
            "ftp.read",
            "backups.read",
            "monitor.read",
            "toolbox.read",
        ],
        _ => &[],
    }
}

pub fn has_permission(role: &str, permission: &str) -> bool {
    let perms = role_permissions(role);
    perms.contains(&"*") || perms.contains(&permission)
}

/// Canonical permission points available to custom roles, grouped for the UI.
pub const PERMISSION_CATALOG: &[(&str, &str)] = &[
    ("system.read", "system"),
    ("audit.read", "audit"),
    ("users.manage", "auth"),
    ("sessions.manage", "auth"),
    ("settings.manage", "settings"),
    ("modules.manage", "settings"),
    ("files.read", "files"),
    ("files.write", "files"),
    ("metrics.read", "monitor"),
    ("monitor.read", "monitor"),
    ("monitor.manage", "monitor"),
    ("terminal.read", "terminal"),
    ("terminal.execute", "terminal"),
    ("recordings.manage", "terminal"),
    ("network.read", "network"),
    ("firewall.manage", "network"),
    ("firewalls.read", "firewall"),
    ("firewalls.manage", "firewall"),
    ("docker.read", "docker"),
    ("docker.manage", "docker"),
    ("ops.read", "ops"),
    ("processes.manage", "ops"),
    ("ports.read", "ops"),
    ("services.manage", "ops"),
    ("cron.manage", "cron"),
    ("cron.run", "cron"),
    ("apps.read", "apps"),
    ("apps.manage", "apps"),
    ("apps.plugin.manage", "apps"),
    ("websites.read", "website"),
    ("websites.manage", "website"),
    ("website.read", "website"),
    ("website.manage", "website"),
    ("certificates.read", "certificate"),
    ("certificates.manage", "certificate"),
    ("databases.read", "database"),
    ("databases.manage", "database"),
    ("ssh.read", "ssh"),
    ("ssh.manage", "ssh"),
    ("servers.read", "servers"),
    ("servers.manage", "servers"),
    ("syslog.read", "syslog"),
    ("syslog.manage", "syslog"),
    ("mail.read", "mail"),
    ("mail.write", "mail"),
    ("mail.send", "mail"),
    ("mail.manage", "mail"),
    ("agents.read", "agents"),
    ("agents.run", "agents"),
    ("agents.merge", "agents"),
    ("agents.manage", "agents"),
    ("bots.read", "bots"),
    ("bots.manage", "bots"),
    ("bots.run", "bots"),
    ("bots.approve", "bots"),
    ("connections.read", "connections"),
    ("connections.manage", "connections"),
    ("ftp.read", "ftp"),
    ("ftp.manage", "ftp"),
    ("backups.read", "backup"),
    ("backups.manage", "backup"),
    ("tasks.manage", "tasks"),
    ("toolbox.read", "toolbox"),
    ("toolbox.manage", "toolbox"),
];

pub fn is_known_permission(code: &str) -> bool {
    PERMISSION_CATALOG.iter().any(|(p, _)| *p == code)
}

/// Validates and de-duplicates a permission list for a custom role or API key scope.
pub fn normalize_permissions(input: &[String]) -> Result<Vec<String>, AppError> {
    let mut out: Vec<String> = Vec::new();
    for raw in input {
        let code = raw.trim();
        if code.is_empty() {
            continue;
        }
        if !is_known_permission(code) {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "invalid_permission",
                rust_i18n::t!("errors.invalid_permission", permission = code).to_string(),
            ));
        }
        if !out.iter().any(|p| p == code) {
            out.push(code.to_string());
        }
    }
    out.sort();
    Ok(out)
}

/// Expands `"*"` to the full catalog; custom roles never store `"*"`.
pub fn expand_permissions(perms: &[String]) -> Vec<String> {
    if perms.iter().any(|p| p == "*") {
        PERMISSION_CATALOG
            .iter()
            .map(|(code, _)| (*code).to_string())
            .collect()
    } else {
        perms.to_vec()
    }
}

pub fn permissions_subset_of(perms: &[String], grantor: &[String]) -> bool {
    if grantor.iter().any(|p| p == "*") {
        return true;
    }
    perms.iter().all(|p| grantor.iter().any(|g| g == p))
}

pub fn parse_permissions_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

/// Built-in role permissions as an owned list (`None` for unknown roles).
pub fn builtin_role_permissions(role: &str) -> Option<Vec<String>> {
    match role {
        ROLE_ADMIN | ROLE_OPERATOR | ROLE_VIEWER => Some(
            role_permissions(role)
                .iter()
                .map(|p| (*p).to_string())
                .collect(),
        ),
        _ => None,
    }
}

/// Resolves permissions for any role, falling back to custom roles in SQLite.
pub async fn resolve_role_permissions(
    db: &crate::db::Db,
    role: &str,
) -> Result<Option<Vec<String>>, AppError> {
    if let Some(perms) = builtin_role_permissions(role) {
        return Ok(Some(perms));
    }
    let role = role.trim();
    if role.is_empty() {
        return Ok(None);
    }
    Ok(db
        .find_role_by_name(role)
        .await?
        .map(|row| parse_permissions_json(&row.permissions_json)))
}

pub async fn has_role_permission(
    db: &crate::db::Db,
    role: &str,
    permission: &str,
) -> Result<bool, AppError> {
    Ok(resolve_role_permissions(db, role)
        .await?
        .is_some_and(|perms| perms.iter().any(|p| p == "*" || p == permission)))
}

pub fn scoped_permission(role_perms: &[String], scopes: &[String], permission: &str) -> bool {
    let role_ok = role_perms.iter().any(|p| p == "*" || p == permission);
    if !role_ok {
        return false;
    }
    scopes.is_empty() || scopes.iter().any(|p| p == permission || p == "*")
}

pub fn validate_role_name(name: &str) -> Result<(), AppError> {
    let bytes = name.as_bytes();
    let valid_len = (2..=32).contains(&name.len());
    let starts_alpha = bytes.first().is_some_and(|b| b.is_ascii_lowercase());
    let valid_chars = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
    if valid_len && starts_alpha && valid_chars {
        Ok(())
    } else {
        Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_role_name",
            rust_i18n::t!("errors.invalid_role_name").to_string(),
        ))
    }
}

/// Validates that `grantor_role` may assign `requested` to a user or API key:
/// the role must exist and its permissions must not exceed the grantor's.
pub async fn validate_assignable_role(
    db: &crate::db::Db,
    requested: &str,
    grantor_role: &str,
) -> Result<String, AppError> {
    let requested = requested.trim();
    let Some(target_perms) = resolve_role_permissions(db, requested).await? else {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_role",
            rust_i18n::t!("errors.invalid_role").to_string(),
        ));
    };
    let grantor_perms = resolve_role_permissions(db, grantor_role)
        .await?
        .unwrap_or_default();
    let grantor_is_admin = grantor_perms.iter().any(|p| p == "*");
    if target_perms.iter().any(|p| p == "*") && !grantor_is_admin {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "permission_escalation",
            rust_i18n::t!("errors.permission_escalation").to_string(),
        ));
    }
    if !permissions_subset_of(&expand_permissions(&target_perms), &grantor_perms) {
        return Err(AppError::api(
            StatusCode::FORBIDDEN,
            "permission_escalation",
            rust_i18n::t!("errors.permission_escalation").to_string(),
        ));
    }
    Ok(requested.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteAccess {
    Public,
    Authenticated,
    Permission(&'static str),
}

/// Maps an API path (relative to `/api/v1`) plus HTTP method to the minimum
/// access level. Unlisted paths fall back to admin-only.
pub fn route_access(path: &str, method: &Method) -> RouteAccess {
    use RouteAccess::*;
    let read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    match path {
        "/health"
        | "/auth/status"
        | "/auth/login"
        | "/onboarding/setup"
        | "/auth/external/providers"
        | "/auth/oidc/start"
        | "/auth/oidc/callback"
        | "/auth/ldap/login" => return Public,
        _ => {}
    }
    if path.starts_with("/ws/") {
        return Public;
    }
    if path == "/auth/logout"
        || path == "/auth/password"
        || path.starts_with("/auth/totp/")
        || path.starts_with("/auth/sessions")
        || path == "/auth/scopes"
        || path == "/mcp"
    {
        return Authenticated;
    }
    if path == "/users" || path.starts_with("/users/") {
        return Permission("users.manage");
    }
    if path == "/roles" || path.starts_with("/roles/") {
        return Permission("users.manage");
    }
    if path == "/api-keys" || path.starts_with("/api-keys/") {
        return Permission("users.manage");
    }
    if path == "/auth/login-logs" {
        return Permission("sessions.manage");
    }
    if path == "/settings/access" {
        return Permission("settings.manage");
    }
    if path == "/settings/ext-auth" || path.starts_with("/settings/ext-auth/") {
        return Permission("settings.manage");
    }
    if path == "/settings" {
        // 仅保存界面主题，任意已登录角色都可调整。
        return Authenticated;
    }
    if path == "/audit/logs" {
        return Permission("audit.read");
    }
    if path.starts_with("/system/backups") || path.starts_with("/system/metrics/alerts/notify") {
        return Permission("settings.manage");
    }
    if path == "/system/metrics/alerts" || path == "/system/metrics/config" {
        return if read {
            Permission("metrics.read")
        } else {
            Permission("settings.manage")
        };
    }
    if path.starts_with("/system/metrics") || path == "/system/gpu" {
        return Permission("metrics.read");
    }
    if path == "/alerts" || path.starts_with("/alerts/") {
        return if read {
            Permission("monitor.read")
        } else {
            Permission("monitor.manage")
        };
    }
    if path.starts_with("/system") {
        return Permission("system.read");
    }
    if path.starts_with("/processes") {
        return if read {
            Permission("ops.read")
        } else {
            Permission("processes.manage")
        };
    }
    if path.starts_with("/ports") {
        return if read {
            Permission("ports.read")
        } else {
            Permission("processes.manage")
        };
    }
    if path.starts_with("/services") {
        return if read {
            Permission("ops.read")
        } else {
            Permission("services.manage")
        };
    }
    if path.starts_with("/cron") {
        if !read && path.ends_with("/run") {
            return Permission("cron.run");
        }
        return if read {
            Permission("ops.read")
        } else {
            Permission("cron.manage")
        };
    }
    if path.starts_with("/files") {
        return if read {
            Permission("files.read")
        } else {
            Permission("files.write")
        };
    }
    if path.starts_with("/tasks") {
        return if read {
            Authenticated
        } else {
            Permission("tasks.manage")
        };
    }
    if path.starts_with("/terminal/recordings") || path.contains("/record/") {
        return Permission("recordings.manage");
    }
    if path.starts_with("/terminal") {
        return if read {
            Permission("terminal.read")
        } else {
            Permission("terminal.execute")
        };
    }
    if path.starts_with("/network") {
        return if read {
            Permission("network.read")
        } else {
            Permission("firewall.manage")
        };
    }
    if path.starts_with("/toolbox") {
        return if read {
            Permission("toolbox.read")
        } else {
            Permission("toolbox.manage")
        };
    }
    if path.starts_with("/docker") {
        return if read {
            Permission("docker.read")
        } else {
            Permission("docker.manage")
        };
    }
    if path.starts_with("/certificates") {
        return if read {
            Permission("certificates.read")
        } else {
            Permission("certificates.manage")
        };
    }
    if path == "/firewall" || path.starts_with("/firewall/") {
        return if read {
            Permission("firewalls.read")
        } else {
            Permission("firewalls.manage")
        };
    }
    if path == "/security" || path.starts_with("/security/") {
        return if read {
            Permission("firewalls.read")
        } else {
            Permission("firewalls.manage")
        };
    }
    if path == "/firewalls" || path.starts_with("/firewalls/") {
        return if read {
            Permission("firewalls.read")
        } else {
            Permission("firewalls.manage")
        };
    }
    if path == "/ssh" || path.starts_with("/ssh/") {
        return if read {
            Permission("ssh.read")
        } else {
            Permission("ssh.manage")
        };
    }
    if path == "/servers" || path.starts_with("/servers/") {
        return Permission(if read {
            "servers.read"
        } else {
            "servers.manage"
        });
    }
    if path == "/syslogs" || path.starts_with("/syslogs/") {
        return if method == Method::GET {
            Permission("syslog.read")
        } else {
            Permission("syslog.manage")
        };
    }
    if path == "/databases" || path.starts_with("/databases/") {
        return if read {
            Permission("databases.read")
        } else {
            Permission("databases.manage")
        };
    }
    if path == "/mail" || path.starts_with("/mail/") {
        if !read && (path.ends_with("/send") || path.contains("/outbox/")) {
            return Permission("mail.send");
        }
        if !read
            && (path.contains("/drafts") || path.contains("/flags") || path.contains("/messages/"))
        {
            return Permission("mail.write");
        }
        return if read {
            Permission("mail.read")
        } else {
            Permission("mail.manage")
        };
    }
    if path == "/health-center" || path.starts_with("/health-center/") {
        return Permission("system.read");
    }
    if path == "/connections" || path.starts_with("/connections/") {
        return Permission(if read {
            "connections.read"
        } else {
            "connections.manage"
        });
    }
    if path == "/events" || path.starts_with("/events/") {
        return Permission("bots.read");
    }
    if path == "/tooling/gate-decisions"
        || path == "/tooling/intercept-rules"
        || path.starts_with("/tooling/intercept-rules/")
    {
        return Permission(if read { "bots.read" } else { "bots.manage" });
    }
    if path == "/triggers" || path.starts_with("/triggers/") {
        if !read && path.ends_with("/run") {
            return Permission("bots.run");
        }
        return Permission(if read { "bots.read" } else { "bots.manage" });
    }
    if path == "/approvals" || path.starts_with("/approvals/") {
        return Permission(if read { "bots.read" } else { "bots.approve" });
    }
    if path == "/bots"
        || path.starts_with("/bots/")
        || path.starts_with("/bot-sessions/")
        || path.starts_with("/bot-runs/")
        || path == "/connectors"
        || path.starts_with("/connectors/")
    {
        return Permission(if read {
            "bots.read"
        } else if path.starts_with("/bot-") || path.ends_with("/sessions") {
            "bots.run"
        } else {
            "bots.manage"
        });
    }
    if path == "/agents" || path.starts_with("/agents/") {
        if !read
            && (path.contains("/merge") || path.ends_with("/approve") || path.ends_with("/reject"))
        {
            return Permission("agents.merge");
        }
        if !read
            && (path.contains("/messages") || path.contains("/members") || path.ends_with("/sync"))
        {
            return Permission("agents.run");
        }
        return if read {
            Permission("agents.read")
        } else {
            Permission("agents.manage")
        };
    }
    if path == "/ftp" || path.starts_with("/ftp/") {
        return if read {
            Permission("ftp.read")
        } else {
            Permission("ftp.manage")
        };
    }
    if path == "/backups" || path.starts_with("/backups/") {
        return if read {
            Permission("backups.read")
        } else {
            Permission("backups.manage")
        };
    }
    if path == "/backup-targets" || path.starts_with("/backup-targets/") {
        return if read {
            Permission("backups.read")
        } else {
            Permission("backups.manage")
        };
    }
    if path == "/website" || path.starts_with("/website/") {
        return if read {
            Permission("website.read")
        } else {
            Permission("website.manage")
        };
    }
    if path.starts_with("/websites") {
        return if read {
            Permission("websites.read")
        } else {
            Permission("websites.manage")
        };
    }
    if path.starts_with("/apps") {
        if read {
            return Permission("apps.read");
        }
        if path.starts_with("/apps/plugins") {
            return Permission("apps.plugin.manage");
        }
        return Permission("apps.manage");
    }
    if path.starts_with("/modules") {
        return if read {
            Permission("system.read")
        } else {
            Permission("modules.manage")
        };
    }
    Permission("settings.manage")
}

/// Axum middleware enforcing session + role permissions for every API route.
pub async fn rbac_guard(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let path = request.uri().path().to_string();
    let method = request.method().clone();
    match route_access(&path, &method) {
        RouteAccess::Public => Ok(next.run(request).await),
        RouteAccess::Authenticated => {
            let auth = authenticate(&state, request.headers(), &method).await?;
            let ip = client_ip(request.headers());
            let started = std::time::Instant::now();
            let mut request = request;
            request.extensions_mut().insert(auth.clone());
            let response = next.run(request).await;
            Ok(audit_api_key_use(&state, &auth, &ip, &path, &method, started, response).await)
        }
        RouteAccess::Permission(permission) => {
            let auth = authenticate(&state, request.headers(), &method).await?;
            crate::resource_scope::guard_request(&state, &auth, &path, &method).await?;
            let role_perms = resolve_role_permissions(&state.db, &auth.role)
                .await?
                .unwrap_or_default();
            if !scoped_permission(&role_perms, &auth.scopes, permission) {
                return Err(AppError::api(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    rust_i18n::t!("errors.forbidden").to_string(),
                ));
            }
            // A session has a personal resource owner. Standalone API keys do not.
            if auth.api_key_id.is_none() {
                let mut request = request;
                request.extensions_mut().insert((auth, role_perms));
                return Ok(next.run(request).await);
            }
            let ip = client_ip(request.headers());
            let started = std::time::Instant::now();
            let response = next.run(request).await;
            Ok(audit_api_key_use(&state, &auth, &ip, &path, &method, started, response).await)
        }
    }
}

/// Writes one audit row per successful API-key authenticated request.
async fn audit_api_key_use(
    state: &AppState,
    auth: &SessionAuth,
    ip: &str,
    path: &str,
    method: &Method,
    started: std::time::Instant,
    response: Response,
) -> Response {
    if auth.api_key_id.is_none() {
        return response;
    }
    let result = if response.status().is_success() {
        "success"
    } else {
        "failure"
    };
    let _ = crate::audit::write_audit(
        &state.db,
        &auth.username,
        ip,
        "api_key.use",
        &auth.session_id,
        result,
        &serde_json::json!({
            "method": method.as_str(),
            "path": path,
            "key_prefix": auth.api_key_prefix,
            "status": response.status().as_u16(),
        }),
        started.elapsed().as_millis() as i64,
    )
    .await;
    response
}

// ---------------------------------------------------------------------------
// TOTP (RFC 6238, SHA-1, 6 digits, 30s step)
// ---------------------------------------------------------------------------

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32_ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for ch in input.chars() {
        if ch == '=' || ch.is_whitespace() {
            continue;
        }
        let upper = ch.to_ascii_uppercase();
        let value = match upper {
            'A'..='Z' => upper as u32 - 'A' as u32,
            '2'..='7' => upper as u32 - '2' as u32 + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, item) in w.iter_mut().take(16).enumerate() {
            let j = i * 4;
            *item = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, part) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&part.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..20].copy_from_slice(&sha1(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    let mut outer = Vec::with_capacity(84);
    for &b in &block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(message);
    for &b in &block {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&sha1(&inner));
    sha1(&outer)
}

pub fn hotp(key: &[u8], counter: u64) -> u32 {
    let digest = hmac_sha1(key, &counter.to_be_bytes());
    let offset = (digest[19] & 0x0f) as usize;
    let binary = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    binary % 1_000_000
}

pub fn generate_totp_secret() -> String {
    let mut buf = [0u8; 20];
    rng().fill_bytes(&mut buf);
    base32_encode(&buf)
}

pub fn verify_totp(secret_base32: &str, code: &str, now: i64) -> bool {
    let code = code.trim();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(key) = base32_decode(secret_base32) else {
        return false;
    };
    if key.is_empty() {
        return false;
    }
    let Ok(parsed) = code.parse::<u32>() else {
        return false;
    };
    let step = now.div_euclid(30);
    (-1..=1).any(|delta| {
        let counter = step + delta;
        counter >= 0 && hotp(&key, counter as u64) == parsed
    })
}

fn uri_encode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn totp_uri(issuer: &str, account: &str, secret: &str) -> String {
    format!(
        "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits=6&period=30",
        uri_encode(issuer),
        uri_encode(account),
        secret,
        uri_encode(issuer)
    )
}

/// In-memory login brute-force limiter keyed by `ip|username`.
#[derive(Clone, Default)]
pub struct LoginLimiter {
    inner: Arc<Mutex<HashMap<String, Attempt>>>,
}

#[derive(Clone)]
struct Attempt {
    failures: u32,
    locked_until: i64,
}

impl LoginLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `Some(seconds_remaining)` when the key is currently locked.
    pub fn locked_for(&self, key: &str, now: i64) -> Option<i64> {
        let map = self.inner.lock().ok()?;
        map.get(key).and_then(|a| {
            if a.locked_until > now {
                Some(a.locked_until - now)
            } else {
                None
            }
        })
    }

    /// Record one failed attempt. Returns `Some(lock_seconds)` if this failure
    /// caused (or kept) a lockout.
    pub fn record_failure(
        &self,
        key: &str,
        now: i64,
        max_attempts: u32,
        lockout_secs: i64,
    ) -> Option<i64> {
        let mut map = match self.inner.lock() {
            Ok(m) => m,
            Err(_) => return None,
        };
        let entry = map.entry(key.to_string()).or_insert(Attempt {
            failures: 0,
            locked_until: 0,
        });
        if entry.locked_until > 0 && entry.locked_until <= now {
            entry.failures = 0;
            entry.locked_until = 0;
        }
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= max_attempts {
            // Once max attempts is reached, extend the lockout window from now.
            entry.locked_until = now + lockout_secs;
            Some(lockout_secs)
        } else {
            None
        }
    }

    /// Current consecutive failure count for a key, or 0 when its lock expired.
    pub fn failures(&self, key: &str, now: i64) -> u32 {
        self.inner
            .lock()
            .ok()
            .and_then(|map| map.get(key).cloned())
            .filter(|a| a.locked_until == 0 || a.locked_until > now)
            .map(|a| a.failures)
            .unwrap_or(0)
    }

    pub fn clear(&self, key: &str) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(key);
        }
    }
}

pub fn client_ip(headers: &HeaderMap) -> String {
    if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = v.split(',').next()
    {
        let trimmed = first.trim();
        if !trimmed.is_empty() {
            return trimmed.chars().take(64).collect();
        }
    }
    if let Some(v) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return trimmed.chars().take(64).collect();
        }
    }
    "127.0.0.1".to_string()
}

pub fn user_agent(headers: &HeaderMap) -> String {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(256)
        .collect()
}

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(text) = value.to_str() else { continue };
        for part in text.split(';') {
            let part = part.trim();
            if let Some((k, v)) = part.split_once('=')
                && k.trim() == name
            {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

pub fn session_cookie(token: &str, max_age_secs: i64, secure: bool) -> String {
    let mut cookie = format!(
        "zaook_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        max_age_secs.max(0)
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

pub fn clear_session_cookie(secure: bool) -> String {
    let mut cookie = "zaook_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0".to_string();
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

/// A validated session (or API key) plus the active username and role.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SessionAuth {
    pub user_id: i64,
    pub username: String,
    pub role: String,
    pub session_id: String,
    pub csrf_token: String,
    pub via_cookie: bool,
    pub expires_at: i64,
    /// `"session"` for cookie/Bearer sessions, `"api_key"` for API keys.
    pub auth_method: &'static str,
    pub api_key_id: Option<i64>,
    pub api_key_prefix: Option<String>,
    /// Permission scopes bound to an API key; empty means inherit the role.
    pub scopes: Vec<String>,
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(token) = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
    {
        let token = token.trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    None
}

fn extract_api_key_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_token(headers: &HeaderMap) -> Option<(String, bool)> {
    if let Some(token) = extract_bearer_token(headers) {
        return Some((token, false));
    }
    if let Some(token) = cookie_value(headers, "zaook_session")
        && !token.is_empty()
    {
        return Some((token, true));
    }
    None
}

async fn authenticate_api_key(
    state: &AppState,
    token_hash: String,
) -> Result<Option<SessionAuth>, AppError> {
    let Some(key) = state.db.find_api_key_by_hash(token_hash).await? else {
        return Ok(None);
    };
    let now = now_unix();
    if key.revoked_at.is_some() || key.expires_at.is_some_and(|exp| exp <= now) {
        return Err(AppError::unauthorized());
    }
    if resolve_role_permissions(&state.db, &key.role)
        .await?
        .is_none()
    {
        return Err(AppError::unauthorized());
    }
    state.db.touch_api_key(key.id, now).await?;
    Ok(Some(SessionAuth {
        user_id: 0,
        username: format!("api-key:{}", key.name),
        role: key.role,
        session_id: format!("api-key-{}", key.id),
        csrf_token: String::new(),
        via_cookie: false,
        expires_at: key.expires_at.unwrap_or(i64::MAX),
        auth_method: "api_key",
        api_key_id: Some(key.id),
        api_key_prefix: Some(key.key_prefix),
        scopes: parse_permissions_json(&key.scopes_json),
    }))
}

/// Validate the current request's session (Cookie or Bearer) or API key
/// (`Authorization: Bearer` or `X-API-Key`), refresh its activity timestamp,
/// and enforce the CSRF header for cookie-authenticated unsafe methods.
pub async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> Result<SessionAuth, AppError> {
    let (token, via_cookie, api_key_only) = if let Some(token) = extract_bearer_token(headers) {
        (token, false, false)
    } else if let Some(token) = extract_api_key_header(headers) {
        (token, false, true)
    } else if let Some(token) = cookie_value(headers, "zaook_session").filter(|t| !t.is_empty()) {
        (token, true, false)
    } else {
        return Err(AppError::unauthorized());
    };
    let token_hash = sha256_hex(&token);
    if api_key_only {
        return authenticate_api_key(state, token_hash)
            .await?
            .ok_or_else(AppError::unauthorized);
    }
    if let Some(session) = state
        .db
        .find_session_by_token_hash(token_hash.clone())
        .await?
    {
        let now = now_unix();
        let idle_secs = (state.config.security.session_idle_minutes * 60) as i64;
        if session.expires_at <= now || session.last_active_at + idle_secs <= now {
            let _ = state.db.delete_session_by_token_hash(token_hash).await;
            return Err(AppError::unauthorized());
        }

        let unsafe_method = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        if via_cookie && unsafe_method {
            let provided = headers
                .get("x-csrf-token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !constant_time_eq(provided, &session.csrf_token) {
                return Err(AppError::api(
                    StatusCode::FORBIDDEN,
                    "csrf_failed",
                    rust_i18n::t!("errors.csrf_failed").to_string(),
                ));
            }
        }

        state.db.touch_session(session.id.clone(), now).await?;

        return Ok(SessionAuth {
            user_id: session.user_id,
            username: session.username,
            role: session.role,
            session_id: session.id,
            csrf_token: session.csrf_token,
            via_cookie,
            expires_at: session.expires_at,
            auth_method: "session",
            api_key_id: None,
            api_key_prefix: None,
            scopes: Vec::new(),
        });
    }

    // Bearer tokens may also be API keys; cookies only ever carry sessions.
    if !via_cookie && let Some(auth) = authenticate_api_key(state, token_hash).await? {
        return Ok(auth);
    }

    Err(AppError::unauthorized())
}

/// Revalidates a long-lived WebSocket connection's session or API key.
pub(crate) async fn session_still_valid(state: &AppState, headers: &HeaderMap) -> bool {
    authenticate(state, headers, &Method::GET).await.is_ok()
}

/// Optional authentication helper (used by `/auth/status`).
pub async fn peek_session(state: &AppState, headers: &HeaderMap) -> Option<SessionAuth> {
    let (token, via_cookie) = extract_token(headers)?;
    let session = state
        .db
        .find_session_by_token_hash(sha256_hex(&token))
        .await
        .ok()??;
    let now = now_unix();
    let idle_secs = (state.config.security.session_idle_minutes * 60) as i64;
    if session.expires_at <= now || session.last_active_at + idle_secs <= now {
        return None;
    }
    Some(SessionAuth {
        user_id: session.user_id,
        username: session.username,
        role: session.role,
        session_id: session.id,
        csrf_token: session.csrf_token,
        via_cookie,
        expires_at: session.expires_at,
        auth_method: "session",
        api_key_id: None,
        api_key_prefix: None,
        scopes: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_verifies_password() {
        let hash = hash_password("correct horse battery").unwrap();
        assert!(hash.starts_with("$argon2"));
        assert!(verify_password("correct horse battery", &hash));
        assert!(!verify_password("wrong password", &hash));
        assert!(!verify_password("x", "not-a-phc-hash"));
    }

    #[test]
    fn validates_usernames_and_passwords() {
        assert!(validate_username("admin").is_ok());
        assert!(validate_username("ops_user-1").is_ok());
        assert!(validate_username("ab").is_err());
        assert!(validate_username("bad name").is_err());
        assert!(validate_password("12345678").is_ok());
        assert!(validate_password("1234567").is_err());
    }

    #[test]
    fn limiter_locks_after_max_attempts() {
        let limiter = LoginLimiter::new();
        let key = "127.0.0.1|admin";
        assert!(limiter.locked_for(key, 100).is_none());
        for i in 0..4 {
            assert!(limiter.record_failure(key, 100 + i, 5, 900).is_none());
        }
        assert_eq!(limiter.record_failure(key, 104, 5, 900), Some(900));
        assert_eq!(limiter.locked_for(key, 200), Some(804));
        assert!(limiter.locked_for(key, 1100).is_none());
        limiter.clear(key);
        assert!(limiter.locked_for(key, 200).is_none());
    }

    #[test]
    fn random_hex_and_constant_time_eq() {
        let a = random_hex(32);
        let b = random_hex(32);
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(constant_time_eq(&a, &a.clone()));
        assert!(!constant_time_eq(&a, &b));
        assert_ne!(sha256_hex("a"), sha256_hex("b"));
    }

    #[test]
    fn roles_and_permissions_matrix() {
        assert_eq!(normalize_role("admin"), Some(ROLE_ADMIN));
        assert_eq!(normalize_role(" operator "), Some(ROLE_OPERATOR));
        assert_eq!(normalize_role("viewer"), Some(ROLE_VIEWER));
        assert_eq!(normalize_role("root"), None);
        assert!(has_permission("admin", "users.manage"));
        assert!(has_permission("admin", "apps.plugin.manage"));
        assert!(!has_permission("operator", "users.manage"));
        assert!(!has_permission("operator", "settings.manage"));
        assert!(!has_permission("operator", "apps.plugin.manage"));
        assert!(has_permission("operator", "files.write"));
        assert!(has_permission("operator", "docker.manage"));
        assert!(has_permission("operator", "databases.read"));
        assert!(has_permission("operator", "databases.manage"));
        assert!(has_permission("viewer", "databases.read"));
        assert!(!has_permission("viewer", "databases.manage"));
        assert!(has_permission("operator", "firewalls.read"));
        assert!(has_permission("operator", "firewalls.manage"));
        assert!(has_permission("viewer", "firewalls.read"));
        assert!(!has_permission("viewer", "firewalls.manage"));
        assert!(has_permission("operator", "ssh.read"));
        assert!(has_permission("operator", "ssh.manage"));
        assert!(has_permission("viewer", "ssh.read"));
        assert!(!has_permission("viewer", "ssh.manage"));
        assert!(has_permission("admin", "servers.read"));
        assert!(has_permission("admin", "servers.manage"));
        assert!(has_permission("operator", "servers.read"));
        assert!(has_permission("operator", "servers.manage"));
        assert!(has_permission("viewer", "servers.read"));
        assert!(!has_permission("viewer", "servers.manage"));
        assert!(has_permission("operator", "syslog.read"));
        assert!(has_permission("operator", "syslog.manage"));
        assert!(has_permission("viewer", "syslog.read"));
        assert!(!has_permission("viewer", "syslog.manage"));
        assert!(has_permission("operator", "mail.read"));
        assert!(has_permission("operator", "mail.manage"));
        assert!(has_permission("viewer", "mail.read"));
        assert!(!has_permission("viewer", "mail.manage"));
        assert!(has_permission("viewer", "files.read"));
        assert!(!has_permission("viewer", "files.write"));
        assert!(!has_permission("viewer", "terminal.execute"));
        assert!(has_permission("operator", "monitor.read"));
        assert!(has_permission("operator", "monitor.manage"));
        assert!(has_permission("viewer", "monitor.read"));
        assert!(!has_permission("viewer", "monitor.manage"));
        assert!(has_permission("operator", "toolbox.read"));
        assert!(has_permission("operator", "toolbox.manage"));
        assert!(has_permission("viewer", "toolbox.read"));
        assert!(!has_permission("viewer", "toolbox.manage"));
        assert!(!has_permission("unknown", "system.read"));
    }

    #[test]
    fn tool_gate_access_separates_rule_management_from_history() {
        use RouteAccess::Permission;
        for path in ["/tooling/intercept-rules", "/tooling/gate-decisions"] {
            assert_eq!(route_access(path, &Method::GET), Permission("bots.read"));
        }
        for (path, method) in [
            ("/tooling/intercept-rules", Method::POST),
            ("/tooling/intercept-rules/3", Method::PUT),
            ("/tooling/intercept-rules/3", Method::DELETE),
        ] {
            assert_eq!(route_access(path, &method), Permission("bots.manage"));
        }
    }

    #[test]
    fn route_access_covers_key_endpoints() {
        assert_eq!(
            route_access("/website/1/logs", &Method::GET),
            RouteAccess::Permission("website.read")
        );
        assert_eq!(
            route_access("/website/1/config", &Method::PUT),
            RouteAccess::Permission("website.manage")
        );
        assert!(has_permission(ROLE_VIEWER, "website.read"));
        assert!(!has_permission(ROLE_VIEWER, "website.manage"));
        assert!(has_permission(ROLE_OPERATOR, "website.manage"));
        use RouteAccess::*;
        let get = Method::GET;
        let post = Method::POST;
        let put = Method::PUT;
        assert_eq!(route_access("/health", &get), Public);
        assert_eq!(route_access("/auth/login", &post), Public);
        assert_eq!(route_access("/auth/logout", &post), Authenticated);
        assert_eq!(route_access("/auth/password", &post), Authenticated);
        assert_eq!(route_access("/mcp", &post), Authenticated);
        assert_eq!(route_access("/mcp", &get), Authenticated);
        assert_eq!(route_access("/users", &get), Permission("users.manage"));
        assert_eq!(
            route_access("/users/3/password", &post),
            Permission("users.manage")
        );
        assert_eq!(route_access("/settings", &get), Authenticated);
        assert_eq!(route_access("/settings", &put), Authenticated);
        for method in [&get, &put] {
            assert_eq!(
                route_access("/settings/access", method),
                Permission("settings.manage")
            );
        }
        assert_eq!(route_access("/audit/logs", &get), Permission("audit.read"));
        assert_eq!(
            route_access("/system/info", &get),
            Permission("system.read")
        );
        assert_eq!(
            route_access("/system/backups", &get),
            Permission("settings.manage")
        );
        assert_eq!(
            route_access("/certificates", &get),
            Permission("certificates.read")
        );
        for (path, method) in [
            ("/certificates/upload", &post),
            ("/certificates/self-signed", &post),
            ("/certificates/1/renew", &post),
            ("/certificates/1/auto-renew", &put),
            ("/certificates/1/bind", &post),
            ("/certificates/1", &Method::DELETE),
            ("/certificates/acme/accounts", &post),
            ("/certificates/acme/accounts/1", &put),
            ("/certificates/acme/accounts/1", &Method::DELETE),
            ("/certificates/acme/dns-accounts", &post),
            ("/certificates/acme/issue", &post),
        ] {
            assert_eq!(
                route_access(path, method),
                Permission("certificates.manage")
            );
        }
        assert!(has_permission("viewer", "certificates.read"));
        assert!(!has_permission("viewer", "certificates.manage"));
        assert!(has_permission("operator", "certificates.manage"));
        assert_eq!(route_access("/backups", &get), Permission("backups.read"));
        assert_eq!(
            route_access("/toolbox/cleanup/preview", &get),
            Permission("toolbox.read")
        );
        assert_eq!(
            route_access("/toolbox/supervisor/status", &get),
            Permission("toolbox.read")
        );
        assert_eq!(
            route_access("/toolbox/supervisor/programs", &get),
            Permission("toolbox.read")
        );
        for (path, method) in [
            ("/toolbox/network/port", &post),
            ("/toolbox/network/dns", &post),
            ("/toolbox/network/trace", &post),
            ("/toolbox/cleanup", &post),
            ("/toolbox/supervisor/programs/web/start", &post),
            ("/toolbox/supervisor/programs/web/stop", &post),
            ("/toolbox/supervisor/programs/web/restart", &post),
        ] {
            assert_eq!(route_access(path, method), Permission("toolbox.manage"));
        }
        assert_eq!(
            route_access("/backups/1/restore", &post),
            Permission("backups.manage")
        );
        assert!(has_permission("operator", "backups.manage"));
        assert!(has_permission("viewer", "backups.read"));
        assert!(!has_permission("viewer", "backups.manage"));
        assert_eq!(
            route_access("/system/metrics/alerts", &put),
            Permission("settings.manage")
        );
        assert_eq!(
            route_access("/system/metrics/alerts/notify", &get),
            Permission("settings.manage")
        );
        assert_eq!(
            route_access("/system/gpu", &get),
            Permission("metrics.read")
        );
        assert_eq!(
            route_access("/system/metrics/history/export", &get),
            Permission("metrics.read")
        );
        assert_eq!(
            route_access("/system/metrics/config", &get),
            Permission("metrics.read")
        );
        assert_eq!(
            route_access("/system/metrics/config", &put),
            Permission("settings.manage")
        );
        assert_eq!(
            route_access("/alerts/rules", &get),
            Permission("monitor.read")
        );
        assert_eq!(
            route_access("/alerts/rules/1", &Method::PUT),
            Permission("monitor.manage")
        );
        assert_eq!(
            route_access("/alerts/channels/1/test", &post),
            Permission("monitor.manage")
        );
        assert_eq!(
            route_access("/alerts/events/1/ack", &post),
            Permission("monitor.manage")
        );
        assert_eq!(
            route_access("/alerts/snapshots", &get),
            Permission("monitor.read")
        );
        assert_eq!(route_access("/files/list", &get), Permission("files.read"));
        assert_eq!(
            route_access("/files/delete", &post),
            Permission("files.write")
        );
        assert_eq!(
            route_access("/terminal/sessions", &post),
            Permission("terminal.execute")
        );
        assert_eq!(
            route_access("/terminal/recordings", &get),
            Permission("recordings.manage")
        );
        assert_eq!(
            route_access("/terminal/sessions/abc/record/start", &post),
            Permission("recordings.manage")
        );
        assert_eq!(
            route_access("/docker/containers", &get),
            Permission("docker.read")
        );
        assert_eq!(
            route_access("/docker/prune", &post),
            Permission("docker.manage")
        );
        assert_eq!(
            route_access("/firewalls", &get),
            Permission("firewalls.read")
        );
        for path in ["/firewalls/rules", "/firewalls/toggle", "/firewalls/reload"] {
            assert_eq!(route_access(path, &post), Permission("firewalls.manage"));
        }
        assert_eq!(
            route_access("/firewalls/rules/3", &Method::DELETE),
            Permission("firewalls.manage")
        );
        assert_eq!(
            route_access("/firewall/ip-bans", &get),
            Permission("firewalls.read")
        );
        for (path, method) in [
            ("/firewall/ip-bans", &post),
            ("/firewall/ip-bans/1", &Method::DELETE),
            ("/firewall/ip-bans/1", &post),
            ("/firewall/forwards", &post),
            ("/firewall/forwards/1", &Method::DELETE),
            ("/security/scan", &post),
            ("/security/findings/1/retest", &post),
            ("/security/findings/1", &Method::PATCH),
        ] {
            assert_eq!(route_access(path, method), Permission("firewalls.manage"));
        }
        for path in [
            "/firewall/forwards",
            "/security/scans",
            "/security/scans/1",
            "/security/findings",
            "/security/findings/export",
        ] {
            assert_eq!(route_access(path, &get), Permission("firewalls.read"));
        }
        assert_eq!(
            route_access("/ssh/login-failures", &get),
            Permission("ssh.read")
        );
        assert_eq!(route_access("/ssh", &get), Permission("ssh.read"));
        for (path, method) in [
            ("/ssh/settings", &put),
            ("/ssh/keys", &post),
            ("/ssh/keys/0", &Method::DELETE),
        ] {
            assert_eq!(route_access(path, method), Permission("ssh.manage"));
        }
        for path in ["/servers", "/servers/1/inspections"] {
            assert_eq!(route_access(path, &get), Permission("servers.read"));
        }
        for (path, method) in [
            ("/servers", &post),
            ("/servers/1", &put),
            ("/servers/1", &Method::DELETE),
            ("/servers/1/test", &post),
            ("/servers/1/inspect", &post),
            ("/servers/inspect-all", &post),
        ] {
            assert_eq!(route_access(path, method), Permission("servers.manage"));
        }
        for path in ["/syslogs", "/syslogs/sources", "/syslogs/query"] {
            assert_eq!(route_access(path, &get), Permission("syslog.read"));
            for method in [
                &post,
                &put,
                &Method::DELETE,
                &Method::HEAD,
                &Method::OPTIONS,
            ] {
                assert_eq!(route_access(path, method), Permission("syslog.manage"));
            }
        }
        for path in ["/databases", "/databases/3/databases"] {
            assert_eq!(route_access(path, &get), Permission("databases.read"));
            assert_eq!(route_access(path, &post), Permission("databases.manage"));
        }
        assert_eq!(
            route_access("/databases/3", &put),
            Permission("databases.manage")
        );
        assert_eq!(
            route_access("/databases/3/databases/demo", &Method::DELETE),
            Permission("databases.manage")
        );
        assert_eq!(route_access("/mail", &get), Permission("mail.read"));
        assert_eq!(route_access("/mail/send", &post), Permission("mail.send"));
        assert_eq!(
            route_access("/mail/drafts/1", &put),
            Permission("mail.write")
        );
        assert_eq!(route_access("/agents", &get), Permission("agents.read"));
        assert_eq!(
            route_access("/agents/rooms/1/messages", &post),
            Permission("agents.run")
        );
        assert_eq!(
            route_access("/agents/merge/1/approve", &post),
            Permission("agents.merge")
        );
        assert_eq!(
            route_access("/mail/domains", &post),
            Permission("mail.manage")
        );
        assert_eq!(
            route_access("/mail/mailboxes/2", &put),
            Permission("mail.manage")
        );
        assert_eq!(
            route_access("/mail/mailboxes/2", &Method::DELETE),
            Permission("mail.manage")
        );
        assert_eq!(route_access("/apps", &get), Permission("apps.read"));
        assert_eq!(
            route_access("/apps/plugins/install", &post),
            Permission("apps.plugin.manage")
        );
        assert_eq!(
            route_access("/apps/plans", &post),
            Permission("apps.manage")
        );
        assert_eq!(
            route_access("/modules/files/enable", &post),
            Permission("modules.manage")
        );
        assert_eq!(
            route_access("/network/firewall/rules", &post),
            Permission("firewall.manage")
        );
        assert_eq!(
            route_access("/unknown/path", &get),
            Permission("settings.manage")
        );
    }

    #[test]
    fn permission_catalog_covers_builtin_roles_and_custom_helpers() {
        for role in [ROLE_OPERATOR, ROLE_VIEWER] {
            for perm in role_permissions(role) {
                assert!(is_known_permission(perm), "{perm} missing from catalog");
            }
        }
        assert_eq!(
            normalize_permissions(&[
                "files.read".into(),
                "files.read".into(),
                " ".into(),
                "ops.read".into(),
            ])
            .unwrap(),
            vec!["files.read".to_string(), "ops.read".to_string()]
        );
        assert!(normalize_permissions(&["*".into()]).is_err());
        assert!(normalize_permissions(&["bogus".into()]).is_err());
        assert!(validate_role_name("ops-team").is_ok());
        assert!(validate_role_name("admin").is_ok());
        assert!(validate_role_name("Ops").is_err());
        assert!(validate_role_name("1ops").is_err());
        assert!(validate_role_name("a").is_err());
        assert!(permissions_subset_of(&["files.read".into()], &["*".into()]));
        assert!(!permissions_subset_of(
            &["files.write".into()],
            &["files.read".into()]
        ));
        assert!(scoped_permission(
            &["*".into()],
            &["files.read".into()],
            "files.read"
        ));
        assert!(!scoped_permission(
            &["*".into()],
            &["files.read".into()],
            "files.write"
        ));
        assert!(scoped_permission(&["*".into()], &[], "users.manage"));
        assert_eq!(
            expand_permissions(&["*".into()]).len(),
            PERMISSION_CATALOG.len()
        );
    }

    #[test]
    fn route_access_covers_rbac_and_api_key_endpoints() {
        use RouteAccess::*;
        let get = Method::GET;
        let post = Method::POST;
        let put = Method::PUT;
        let del = Method::DELETE;
        assert_eq!(route_access("/roles", &get), Permission("users.manage"));
        assert_eq!(route_access("/roles", &post), Permission("users.manage"));
        assert_eq!(
            route_access("/roles/permissions", &get),
            Permission("users.manage")
        );
        assert_eq!(route_access("/roles/3", &put), Permission("users.manage"));
        assert_eq!(route_access("/roles/3", &del), Permission("users.manage"));
        assert_eq!(route_access("/api-keys", &get), Permission("users.manage"));
        assert_eq!(route_access("/api-keys", &post), Permission("users.manage"));
        assert_eq!(
            route_access("/api-keys/2", &put),
            Permission("users.manage")
        );
        assert_eq!(
            route_access("/api-keys/2", &del),
            Permission("users.manage")
        );
        assert_eq!(
            route_access("/api-keys/2/revoke", &post),
            Permission("users.manage")
        );
        assert_eq!(
            route_access("/auth/login-logs", &get),
            Permission("sessions.manage")
        );
        assert!(has_permission("admin", "sessions.manage"));
        assert!(!has_permission("operator", "sessions.manage"));
    }

    #[test]
    fn route_access_covers_backup_targets_endpoints() {
        use RouteAccess::*;
        let get = Method::GET;
        let post = Method::POST;
        let put = Method::PUT;
        let del = Method::DELETE;
        assert_eq!(
            route_access("/backup-targets", &get),
            Permission("backups.read")
        );
        assert_eq!(
            route_access("/backup-targets", &post),
            Permission("backups.manage")
        );
        assert_eq!(
            route_access("/backup-targets/1", &put),
            Permission("backups.manage")
        );
        assert_eq!(
            route_access("/backup-targets/1", &del),
            Permission("backups.manage")
        );
        assert_eq!(
            route_access("/backup-targets/1/test", &post),
            Permission("backups.manage")
        );
        assert_eq!(
            route_access("/backup-targets/1/objects", &get),
            Permission("backups.read")
        );
        assert_eq!(
            route_access("/backup-targets/1/fetch", &post),
            Permission("backups.manage")
        );
        assert_eq!(
            route_access("/backups/1/remote-upload", &post),
            Permission("backups.manage")
        );
    }

    #[test]
    fn totp_matches_rfc6238_vectors() {
        // RFC 6238 SHA-1 test secret "12345678901234567890" (ASCII).
        let key = b"12345678901234567890";
        let secret = base32_encode(key);
        assert_eq!(secret, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(base32_decode(&secret).unwrap(), key);
        // 6-digit truncation of the RFC 8-digit vectors.
        assert_eq!(hotp(key, 59 / 30), 287082);
        assert_eq!(hotp(key, 1_111_111_109 / 30), 81_804);
        assert_eq!(hotp(key, 1_111_111_111 / 30), 50_471);
        assert_eq!(hotp(key, 1_234_567_890 / 30), 5_924);
        assert!(verify_totp(&secret, "287082", 59));
        assert!(verify_totp(&secret, "287082", 59 + 30)); // one-step window
        assert!(!verify_totp(&secret, "287083", 59));
        assert!(!verify_totp(&secret, "28708", 59));
        assert!(!verify_totp(&secret, "abcdef", 59));
        assert!(!verify_totp("", "287082", 59));
        assert_eq!(base32_decode("not-base32!"), None);
        let secret = generate_totp_secret();
        assert_eq!(secret.len(), 32);
        let uri = totp_uri("zaook", "admin", &secret);
        assert!(uri.starts_with("otpauth://totp/zaook:admin?secret="));
        assert!(uri.contains("issuer=zaook"));
        let now = 1_700_000_000i64;
        let code = format!(
            "{:06}",
            hotp(&base32_decode(&secret).unwrap(), (now / 30) as u64)
        );
        assert!(verify_totp(&secret, &code, now));
    }
}
