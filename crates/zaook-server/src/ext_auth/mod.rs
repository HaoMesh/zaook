//! External authentication (OIDC + LDAP). Router is wired by the parent module.

pub(crate) mod ldap;
pub(crate) mod oidc;

use std::time::Instant;

use axum::{
    Json, Router,
    extract::{Query, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, AuthSuccessData, json_body},
    audit::write_audit,
    auth::{
        authenticate, client_ip, normalize_role, now_unix, random_hex, resolve_role_permissions,
        session_cookie, sha256_hex, user_agent,
    },
    error::AppError,
    secret::SecretStore,
};

const SETTING_KEY: &str = "security.ext_auth";
/// Marker hash: never matches any password, identifies externally managed users.
const EXTERNAL_HASH: &str = "!external";

// ---------------------------------------------------------------------------
// Persisted config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct OidcCfg {
    enabled: bool,
    display_name: String,
    issuer_url: String,
    authorize_url: String,
    token_url: String,
    userinfo_url: String,
    client_id: String,
    /// Encrypted (SecretStore) client secret.
    client_secret_enc: String,
    redirect_uri: String,
    scopes: String,
    username_claim: String,
    auto_create_user: bool,
    default_role: String,
}

impl Default for OidcCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            display_name: "OIDC".into(),
            issuer_url: String::new(),
            authorize_url: String::new(),
            token_url: String::new(),
            userinfo_url: String::new(),
            client_id: String::new(),
            client_secret_enc: String::new(),
            redirect_uri: String::new(),
            scopes: "openid profile email".into(),
            username_claim: "preferred_username".into(),
            auto_create_user: false,
            default_role: "viewer".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct LdapCfg {
    enabled: bool,
    display_name: String,
    url: String,
    bind_dn: String,
    /// Encrypted (SecretStore) bind password.
    bind_password_enc: String,
    base_dn: String,
    user_filter: String,
    username_attr: String,
    auto_create_user: bool,
    default_role: String,
}

impl Default for LdapCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            display_name: "LDAP".into(),
            url: String::new(),
            bind_dn: String::new(),
            bind_password_enc: String::new(),
            base_dn: String::new(),
            user_filter: "(uid={username})".into(),
            username_attr: "uid".into(),
            auto_create_user: false,
            default_role: "viewer".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ExtAuthCfg {
    oidc: OidcCfg,
    ldap: LdapCfg,
}

async fn load_cfg(state: &AppState) -> Result<ExtAuthCfg, AppError> {
    Ok(state
        .db
        .get_setting(SETTING_KEY)
        .await?
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default())
}

fn secrets(state: &AppState) -> Result<SecretStore, AppError> {
    let dir = state
        .config
        .storage
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    SecretStore::open(dir)
}

fn view(cfg: &ExtAuthCfg) -> Value {
    json!({
        "oidc": {
            "enabled": cfg.oidc.enabled,
            "display_name": cfg.oidc.display_name,
            "issuer_url": cfg.oidc.issuer_url,
            "authorize_url": cfg.oidc.authorize_url,
            "token_url": cfg.oidc.token_url,
            "userinfo_url": cfg.oidc.userinfo_url,
            "client_id": cfg.oidc.client_id,
            "has_client_secret": !cfg.oidc.client_secret_enc.is_empty(),
            "redirect_uri": cfg.oidc.redirect_uri,
            "scopes": cfg.oidc.scopes,
            "username_claim": cfg.oidc.username_claim,
            "auto_create_user": cfg.oidc.auto_create_user,
            "default_role": cfg.oidc.default_role,
        },
        "ldap": {
            "enabled": cfg.ldap.enabled,
            "display_name": cfg.ldap.display_name,
            "url": cfg.ldap.url,
            "bind_dn": cfg.ldap.bind_dn,
            "has_bind_password": !cfg.ldap.bind_password_enc.is_empty(),
            "base_dn": cfg.ldap.base_dn,
            "user_filter": cfg.ldap.user_filter,
            "username_attr": cfg.ldap.username_attr,
            "auto_create_user": cfg.ldap.auto_create_user,
            "default_role": cfg.ldap.default_role,
        }
    })
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct OidcIn {
    enabled: bool,
    display_name: String,
    issuer_url: String,
    authorize_url: String,
    token_url: String,
    userinfo_url: String,
    client_id: String,
    client_secret: Option<String>,
    redirect_uri: String,
    scopes: String,
    username_claim: String,
    auto_create_user: bool,
    default_role: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct LdapIn {
    enabled: bool,
    display_name: String,
    url: String,
    bind_dn: String,
    bind_password: Option<String>,
    base_dn: String,
    user_filter: String,
    username_attr: String,
    auto_create_user: bool,
    default_role: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ExtAuthIn {
    oidc: OidcIn,
    ldap: LdapIn,
}

fn invalid(msg: &str) -> AppError {
    AppError::Validation(msg.to_string())
}

fn check_role(role: &str) -> Result<String, AppError> {
    normalize_role(role.trim())
        .map(str::to_string)
        .ok_or_else(|| invalid("invalid default_role"))
}

fn or_default(v: &str, d: &str) -> String {
    let v = v.trim();
    if v.is_empty() {
        d.to_string()
    } else {
        v.to_string()
    }
}

/// Merge input into the existing config, validating and encrypting secrets.
fn merge(old: &ExtAuthCfg, input: ExtAuthIn, store: &SecretStore) -> Result<ExtAuthCfg, AppError> {
    let o = input.oidc;
    let mut oidc = OidcCfg {
        enabled: o.enabled,
        display_name: or_default(&o.display_name, "OIDC"),
        issuer_url: o.issuer_url.trim().to_string(),
        authorize_url: o.authorize_url.trim().to_string(),
        token_url: o.token_url.trim().to_string(),
        userinfo_url: o.userinfo_url.trim().to_string(),
        client_id: o.client_id.trim().to_string(),
        client_secret_enc: old.oidc.client_secret_enc.clone(),
        redirect_uri: o.redirect_uri.trim().to_string(),
        scopes: or_default(&o.scopes, "openid profile email"),
        username_claim: or_default(&o.username_claim, "preferred_username"),
        auto_create_user: o.auto_create_user,
        default_role: check_role(&or_default(&o.default_role, "viewer"))?,
    };
    if let Some(s) = o.client_secret.as_deref().filter(|s| !s.is_empty()) {
        oidc.client_secret_enc = store.encrypt(s)?;
    }
    for (u, required) in [
        (&oidc.issuer_url, false),
        (&oidc.authorize_url, oidc.enabled),
        (&oidc.token_url, oidc.enabled),
        (&oidc.userinfo_url, false),
        (&oidc.redirect_uri, oidc.enabled),
    ] {
        if u.is_empty() {
            if required {
                return Err(invalid("oidc urls are required when enabled"));
            }
        } else {
            oidc::validate_url(u)?;
        }
    }
    if oidc.enabled && oidc.client_id.is_empty() {
        return Err(invalid("oidc client_id is required"));
    }

    let l = input.ldap;
    let mut ldap = LdapCfg {
        enabled: l.enabled,
        display_name: or_default(&l.display_name, "LDAP"),
        url: l.url.trim().to_string(),
        bind_dn: l.bind_dn.trim().to_string(),
        bind_password_enc: old.ldap.bind_password_enc.clone(),
        base_dn: l.base_dn.trim().to_string(),
        user_filter: or_default(&l.user_filter, "(uid={username})"),
        username_attr: or_default(&l.username_attr, "uid"),
        auto_create_user: l.auto_create_user,
        default_role: check_role(&or_default(&l.default_role, "viewer"))?,
    };
    if let Some(s) = l.bind_password.as_deref().filter(|s| !s.is_empty()) {
        ldap.bind_password_enc = store.encrypt(s)?;
    }
    if !ldap.url.is_empty() {
        ldap::parse_url(&ldap.url)?;
    }
    if ldap.enabled {
        if ldap.url.is_empty() || ldap.base_dn.is_empty() {
            return Err(invalid("ldap url and base_dn are required when enabled"));
        }
        if !ldap.user_filter.contains("{username}") {
            return Err(invalid("ldap user_filter must contain {username}"));
        }
    }
    Ok(ExtAuthCfg { oidc, ldap })
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/external/providers", get(providers))
        .route("/auth/oidc/start", get(oidc_start))
        .route("/auth/oidc/callback", get(oidc_callback))
        .route("/auth/ldap/login", post(ldap_login))
        .route("/settings/ext-auth", get(get_ext_auth).put(put_ext_auth))
        .route("/settings/ext-auth/ldap/test", post(ldap_test))
}

async fn providers(State(state): State<AppState>) -> Result<Json<ApiResponse<Value>>, AppError> {
    let cfg = load_cfg(&state).await?;
    Ok(Json(ApiResponse {
        data: json!({
            "oidc_enabled": cfg.oidc.enabled,
            "oidc_name": cfg.oidc.display_name,
            "ldap_enabled": cfg.ldap.enabled,
            "ldap_name": cfg.ldap.display_name,
        }),
    }))
}

fn forbid_non_admin(role: &str) -> Result<(), AppError> {
    if role == "admin" {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "forbidden",
            "administrator role required".to_string(),
        ))
    }
}

async fn get_ext_auth(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::GET).await?;
    forbid_non_admin(&auth.role)?;
    let cfg = load_cfg(&state).await?;
    Ok(Json(ApiResponse { data: view(&cfg) }))
}

async fn put_ext_auth(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<ExtAuthIn>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let auth = authenticate(&state, &headers, &Method::PUT).await?;
    forbid_non_admin(&auth.role)?;
    let input = json_body(payload)?;
    let old = load_cfg(&state).await?;
    let store = secrets(&state)?;
    let new = merge(&old, input, &store)?;
    let raw = serde_json::to_string(&new)
        .map_err(|e| AppError::Internal(format!("serialize ext_auth: {e}")))?;
    state.db.set_setting(SETTING_KEY, &raw).await?;
    let _ = write_audit(
        &state.db,
        &auth.username,
        &client_ip(&headers),
        "settings.ext_auth",
        SETTING_KEY,
        "success",
        &json!({ "oidc_enabled": new.oidc.enabled, "ldap_enabled": new.ldap.enabled }),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(Json(ApiResponse { data: view(&new) }))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct LdapTestIn {
    url: Option<String>,
    bind_dn: Option<String>,
    bind_password: Option<String>,
}

async fn ldap_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Option<Json<LdapTestIn>>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = authenticate(&state, &headers, &Method::POST).await?;
    forbid_non_admin(&auth.role)?;
    let cfg = load_cfg(&state).await?;
    let body = payload.map(|Json(b)| b).unwrap_or_default();
    let url = body.url.filter(|s| !s.is_empty()).unwrap_or(cfg.ldap.url);
    let bind_dn = body.bind_dn.unwrap_or(cfg.ldap.bind_dn);
    let password = match body.bind_password.filter(|s| !s.is_empty()) {
        Some(p) => p,
        None if cfg.ldap.bind_password_enc.is_empty() => String::new(),
        None => secrets(&state)?.decrypt(&cfg.ldap.bind_password_enc)?,
    };
    let (ok, detail) = match ldap::test_connection(&url, bind_dn.trim(), &password).await {
        Ok(d) => (true, d),
        Err(e) => (false, e.to_string()),
    };
    Ok(Json(ApiResponse {
        data: json!({ "ok": ok, "detail": detail }),
    }))
}

// ---------------------------------------------------------------------------
// Session / user helpers
// ---------------------------------------------------------------------------

/// Find (or auto-provision) an externally managed user. Local accounts are never taken over.
async fn resolve_user(
    state: &AppState,
    username: &str,
    auto_create: bool,
    role: &str,
) -> Result<Option<(i64, String, bool)>, AppError> {
    if let Some(u) = state.db.find_user_by_username(username).await? {
        if u.password_hash != EXTERNAL_HASH {
            return Ok(None);
        }
        return Ok(Some((u.id, u.role, u.totp_enabled)));
    }
    if !auto_create {
        return Ok(None);
    }
    crate::auth::validate_username(username)?;
    let id = state
        .db
        .create_user_with_role(
            username.to_string(),
            EXTERNAL_HASH.to_string(),
            role,
            now_unix(),
        )
        .await?;
    Ok(Some((id, role.to_string(), false)))
}

async fn issue(
    state: &AppState,
    user_id: i64,
    username: &str,
    role: &str,
    headers: &HeaderMap,
) -> Result<(AuthSuccessData, String), AppError> {
    let token = random_hex(32);
    let csrf_token = random_hex(24);
    let now = now_unix();
    let ttl = (state.config.security.session_ttl_hours * 3600) as i64;
    let expires_at = now + ttl;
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
    let cookie = session_cookie(&token, ttl, state.config.security.secure_cookie);
    let permissions = resolve_role_permissions(&state.db, role)
        .await?
        .unwrap_or_default();
    Ok((
        AuthSuccessData {
            username: username.to_string(),
            role: role.to_string(),
            totp_enabled: false,
            token,
            csrf_token,
            expires_at,
            permissions,
        },
        cookie,
    ))
}

fn cookie_header(cookie: &str) -> Result<HeaderValue, AppError> {
    HeaderValue::from_str(cookie).map_err(|e| AppError::Internal(format!("cookie header: {e}")))
}

// ---------------------------------------------------------------------------
// OIDC
// ---------------------------------------------------------------------------

fn disabled() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "ext_auth_disabled",
        "provider is not enabled",
    )
}

async fn oidc_start(State(state): State<AppState>) -> Result<Json<ApiResponse<Value>>, AppError> {
    let cfg = load_cfg(&state).await?.oidc;
    if !cfg.enabled {
        return Err(disabled());
    }
    oidc::validate_url(&cfg.authorize_url)?;
    let (st, verifier) = oidc::new_state();
    let url = oidc::build_authorize_url(
        &cfg.authorize_url,
        &cfg.client_id,
        &cfg.redirect_uri,
        &cfg.scopes,
        &st,
        &verifier,
    );
    Ok(Json(ApiResponse {
        data: json!({ "authorize_url": url }),
    }))
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

fn redirect(location: &str, cookie: Option<&str>) -> Response {
    let mut resp = Response::new(axum::body::Body::empty());
    *resp.status_mut() = StatusCode::SEE_OTHER;
    resp.headers_mut().insert(
        header::LOCATION,
        HeaderValue::from_str(location).unwrap_or(HeaderValue::from_static("/")),
    );
    if let Some(c) = cookie.and_then(|c| cookie_header(c).ok()) {
        resp.headers_mut().insert(header::SET_COOKIE, c);
    }
    resp
}

async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Result<Response, AppError> {
    let started = Instant::now();
    let ip = client_ip(&headers);
    let fail = |reason: &str| redirect(&format!("/?ext_auth_error={reason}"), None);
    let cfg = load_cfg(&state).await?.oidc;
    if !cfg.enabled {
        return Ok(fail("disabled"));
    }
    let (Some(code), Some(st)) = (q.code.filter(|c| !c.is_empty()), q.state) else {
        return Ok(fail("invalid_request"));
    };
    let Some(verifier) = oidc::take_state(&st) else {
        return Ok(fail("invalid_state"));
    };
    let secret = if cfg.client_secret_enc.is_empty() {
        String::new()
    } else {
        secrets(&state)?.decrypt(&cfg.client_secret_enc)?
    };
    let c = cfg.clone();
    let claims = tokio::task::spawn_blocking(move || {
        oidc::exchange_code(
            &c.token_url,
            &c.userinfo_url,
            &c.client_id,
            &secret,
            &c.redirect_uri,
            &code,
            &verifier,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("oidc task: {e}")))?;
    let claims = match claims {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(code = e.code(), "oidc exchange failed");
            let _ = write_audit(
                &state.db,
                "",
                &ip,
                "auth.oidc",
                "oidc",
                "failed",
                &json!({ "reason": "exchange_failed" }),
                started.elapsed().as_millis() as i64,
            )
            .await;
            return Ok(fail("exchange_failed"));
        }
    };
    let Some(username) = oidc::extract_username(&claims, &cfg.username_claim) else {
        return Ok(fail("no_username"));
    };
    let role = check_role(&cfg.default_role).unwrap_or_else(|_| "viewer".into());
    let Some((uid, urole, _)) =
        resolve_user(&state, &username, cfg.auto_create_user, &role).await?
    else {
        let _ = write_audit(
            &state.db,
            &username,
            &ip,
            "auth.oidc",
            &username,
            "failed",
            &json!({ "reason": "user_not_allowed" }),
            started.elapsed().as_millis() as i64,
        )
        .await;
        return Ok(fail("user_not_allowed"));
    };
    let (_, cookie) = issue(&state, uid, &username, &urole, &headers).await?;
    let _ = write_audit(
        &state.db,
        &username,
        &ip,
        "auth.oidc",
        &username,
        "success",
        &json!({ "user_agent": user_agent(&headers) }),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok(redirect("/", Some(&cookie)))
}

// ---------------------------------------------------------------------------
// LDAP
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct LdapLoginBody {
    username: String,
    password: String,
}

async fn ldap_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<LdapLoginBody>, JsonRejection>,
) -> Result<Response, AppError> {
    let started = Instant::now();
    let ip = client_ip(&headers);
    let body = json_body(payload)?;
    let username = body.username.trim().to_string();
    let key = format!("{ip}|ldap|{username}");
    let now = now_unix();
    if let Some(secs) = state.login_limiter.locked_for(&key, now) {
        return Err(AppError::api(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            format!("too many attempts, retry in {} minutes", (secs + 59) / 60),
        ));
    }
    let cfg = load_cfg(&state).await?.ldap;
    if !cfg.enabled {
        return Err(disabled());
    }
    let bind_pw = if cfg.bind_password_enc.is_empty() {
        String::new()
    } else {
        secrets(&state)?.decrypt(&cfg.bind_password_enc)?
    };
    let params = ldap::LdapParams {
        url: &cfg.url,
        bind_dn: &cfg.bind_dn,
        bind_password: &bind_pw,
        base_dn: &cfg.base_dn,
        user_filter: &cfg.user_filter,
    };
    let dn = match ldap::authenticate(&params, &username, &body.password).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(code = e.code(), "ldap auth failed");
            return Err(AppError::api(
                StatusCode::BAD_GATEWAY,
                "ldap_unavailable",
                "LDAP server error",
            ));
        }
    };
    let role = check_role(&cfg.default_role).unwrap_or_else(|_| "viewer".into());
    let resolved = match dn {
        Some(_) => resolve_user(&state, &username, cfg.auto_create_user, &role).await?,
        None => None,
    };
    let Some((uid, urole, _)) = resolved else {
        let max = state.config.security.login_max_attempts;
        let lock_secs = (state.config.security.login_lockout_minutes * 60) as i64;
        state
            .login_limiter
            .record_failure(&key, now, max, lock_secs);
        let _ = write_audit(
            &state.db,
            &username,
            &ip,
            "auth.ldap",
            &username,
            "failed",
            &json!({ "reason": "invalid_credentials" }),
            started.elapsed().as_millis() as i64,
        )
        .await;
        return Err(AppError::api(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "invalid credentials",
        ));
    };
    state.login_limiter.clear(&key);
    let (data, cookie) = issue(&state, uid, &username, &urole, &headers).await?;
    let _ = write_audit(
        &state.db,
        &username,
        &ip,
        "auth.ldap",
        &username,
        "success",
        &json!({ "user_agent": user_agent(&headers) }),
        started.elapsed().as_millis() as i64,
    )
    .await;
    Ok((
        [(header::SET_COOKIE, cookie_header(&cookie)?)],
        Json(ApiResponse { data }),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_hides_secrets() {
        let mut c = ExtAuthCfg::default();
        c.oidc.client_secret_enc = "v1:xxx".into();
        let v = view(&c).to_string();
        assert!(!v.contains("v1:xxx"));
        assert!(v.contains("\"has_client_secret\":true"));
        assert!(v.contains("\"has_bind_password\":false"));
    }

    #[test]
    fn defaults() {
        let c: ExtAuthCfg = serde_json::from_str("{}").unwrap();
        assert_eq!(c.ldap.user_filter, "(uid={username})");
        assert!(!c.oidc.enabled);
    }
}
