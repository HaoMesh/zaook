//! Custom RBAC roles, API keys and login audit logs.
//!
//! Built-in roles (`admin`/`operator`/`viewer`) keep their static permission
//! sets; custom roles live in the `roles` table and can never grant more than
//! the creator's own permissions. API keys are Bearer credentials bound to a
//! role, an optional permission scope subset and an optional expiry.

use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    api::{ApiResponse, AppState, FileAccess, OkData, json_body},
    audit::write_audit,
    auth::{
        PERMISSION_CATALOG, expand_permissions, normalize_permissions, normalize_role, now_unix,
        parse_permissions_json, permissions_subset_of, random_hex, resolve_role_permissions,
        sha256_hex, validate_assignable_role, validate_role_name,
    },
    db::{ApiKeyRow, LoginLogRow, RoleRow},
    error::AppError,
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/roles", get(list_roles).post(create_role))
        .route("/roles/permissions", get(list_permissions))
        .route("/roles/{id}", put(update_role).delete(delete_role))
        .route("/api-keys", get(list_api_keys).post(create_api_key))
        .route(
            "/api-keys/{id}",
            get(get_api_key).put(update_api_key).delete(delete_api_key),
        )
        .route("/api-keys/{id}/revoke", post(revoke_api_key))
        .route("/auth/login-logs", get(list_login_logs))
}

fn ok() -> Json<ApiResponse<OkData>> {
    Json(ApiResponse {
        data: OkData { ok: true },
    })
}

fn role_not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "role_not_found",
        rust_i18n::t!("errors.role_not_found").to_string(),
    )
}

fn role_exists() -> AppError {
    AppError::api(
        StatusCode::CONFLICT,
        "role_exists",
        rust_i18n::t!("errors.role_exists").to_string(),
    )
}

fn builtin_role_immutable() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "builtin_role_immutable",
        rust_i18n::t!("errors.builtin_role_immutable").to_string(),
    )
}

fn permission_escalation() -> AppError {
    AppError::api(
        StatusCode::FORBIDDEN,
        "permission_escalation",
        rust_i18n::t!("errors.permission_escalation").to_string(),
    )
}

fn api_key_not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "api_key_not_found",
        rust_i18n::t!("errors.api_key_not_found").to_string(),
    )
}

fn api_key_revoked() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "api_key_revoked",
        rust_i18n::t!("errors.api_key_revoked").to_string(),
    )
}

// ---------------------------------------------------------------------------
// Roles
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct RoleView {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub permissions: Vec<String>,
    pub builtin: bool,
    pub user_count: u64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Serialize)]
pub struct RoleListData {
    pub items: Vec<RoleView>,
}

#[derive(Debug, Serialize)]
pub struct PermissionPoint {
    pub code: String,
    pub group: String,
}

#[derive(Debug, Serialize)]
pub struct PermissionListData {
    pub items: Vec<PermissionPoint>,
}

#[derive(Debug, Deserialize)]
pub struct RoleBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    permissions: Vec<String>,
}

fn role_view(row: RoleRow) -> RoleView {
    RoleView {
        id: row.id,
        name: row.name,
        description: row.description,
        permissions: parse_permissions_json(&row.permissions_json),
        builtin: row.builtin,
        user_count: row.user_count,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

fn validate_description(description: &str) -> Result<String, AppError> {
    let description = description.trim().to_string();
    if description.chars().count() > 200 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "description_too_long",
            rust_i18n::t!("errors.description_too_long").to_string(),
        ));
    }
    Ok(description)
}

async fn list_roles(access: FileAccess) -> Result<Json<ApiResponse<RoleListData>>, AppError> {
    let rows = access.state.db.list_roles().await?;
    Ok(Json(ApiResponse {
        data: RoleListData {
            items: rows.into_iter().map(role_view).collect(),
        },
    }))
}

async fn list_permissions(
    _access: FileAccess,
) -> Result<Json<ApiResponse<PermissionListData>>, AppError> {
    let items = PERMISSION_CATALOG
        .iter()
        .map(|(code, group)| PermissionPoint {
            code: (*code).to_string(),
            group: (*group).to_string(),
        })
        .collect();
    Ok(Json(ApiResponse {
        data: PermissionListData { items },
    }))
}

async fn create_role(
    access: FileAccess,
    payload: Result<Json<RoleBody>, JsonRejection>,
) -> Result<Json<ApiResponse<RoleView>>, AppError> {
    let body = json_body(payload)?;
    let name = body.name.trim().to_ascii_lowercase();
    validate_role_name(&name)?;
    if normalize_role(&name).is_some() {
        return Err(role_exists());
    }
    let description = validate_description(&body.description)?;
    let permissions = normalize_permissions(&body.permissions)?;
    let caller = resolve_role_permissions(&access.state.db, &access.role)
        .await?
        .unwrap_or_default();
    if !permissions_subset_of(&permissions, &caller) {
        return Err(permission_escalation());
    }
    if access.state.db.find_role_by_name(&name).await?.is_some() {
        return Err(role_exists());
    }
    let now = now_unix();
    let perms_json = serde_json::to_string(&permissions).unwrap_or_else(|_| "[]".into());
    let id = access
        .state
        .db
        .create_role(name.clone(), description.clone(), perms_json, now)
        .await?;
    let row = access
        .state
        .db
        .find_role_by_id(id)
        .await?
        .ok_or_else(role_not_found)?;
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "roles.create",
        &name,
        "success",
        &json!({
            "role_id": id,
            "description": description,
            "permissions": permissions,
        }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: role_view(row),
    }))
}

async fn update_role(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<RoleBody>, JsonRejection>,
) -> Result<Json<ApiResponse<RoleView>>, AppError> {
    let body = json_body(payload)?;
    let existing = access
        .state
        .db
        .find_role_by_id(id)
        .await?
        .ok_or_else(role_not_found)?;
    if existing.builtin {
        return Err(builtin_role_immutable());
    }
    let name = body.name.trim().to_ascii_lowercase();
    validate_role_name(&name)?;
    if normalize_role(&name).is_some() {
        return Err(role_exists());
    }
    let description = validate_description(&body.description)?;
    let permissions = normalize_permissions(&body.permissions)?;
    let caller = resolve_role_permissions(&access.state.db, &access.role)
        .await?
        .unwrap_or_default();
    if !permissions_subset_of(&permissions, &caller) {
        return Err(permission_escalation());
    }
    if name != existing.name && access.state.db.find_role_by_name(&name).await?.is_some() {
        return Err(role_exists());
    }
    let perms_json = serde_json::to_string(&permissions).unwrap_or_else(|_| "[]".into());
    let now = now_unix();
    let changed = access
        .state
        .db
        .update_role(id, name.clone(), description, perms_json, now)
        .await?;
    if changed == 0 {
        return Err(role_not_found());
    }
    let row = access
        .state
        .db
        .find_role_by_id(id)
        .await?
        .ok_or_else(role_not_found)?;
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "roles.update",
        &name,
        "success",
        &json!({
            "role_id": id,
            "from": existing.name,
            "to": name,
            "permissions": permissions,
        }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: role_view(row),
    }))
}

async fn delete_role(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let existing = access
        .state
        .db
        .find_role_by_id(id)
        .await?
        .ok_or_else(role_not_found)?;
    if existing.builtin {
        return Err(builtin_role_immutable());
    }
    if existing.user_count > 0 {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "role_in_use",
            rust_i18n::t!("errors.role_in_use", count = existing.user_count).to_string(),
        ));
    }
    access.state.db.delete_role(id).await?;
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "roles.delete",
        &existing.name,
        "success",
        &json!({ "role_id": id }),
        0,
    )
    .await;
    Ok(ok())
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ApiKeyView {
    pub id: i64,
    pub name: String,
    pub key_prefix: String,
    pub role: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub status: String,
}

#[derive(Debug, Serialize)]
pub struct ApiKeyListData {
    pub items: Vec<ApiKeyView>,
}

#[derive(Debug, Serialize)]
pub struct ApiKeyCreated {
    pub id: i64,
    pub name: String,
    /// Plaintext key, returned exactly once at creation time.
    pub key: String,
    pub key_prefix: String,
    pub role: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Deserialize)]
pub struct ApiKeyBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    expires_at: Option<i64>,
}

fn api_key_view(row: ApiKeyRow) -> ApiKeyView {
    let now = now_unix();
    let status = if row.revoked_at.is_some() {
        "revoked"
    } else if row.expires_at.is_some_and(|exp| exp <= now) {
        "expired"
    } else {
        "active"
    };
    ApiKeyView {
        id: row.id,
        name: row.name,
        key_prefix: row.key_prefix,
        role: row.role,
        scopes: parse_permissions_json(&row.scopes_json),
        expires_at: row.expires_at,
        last_used_at: row.last_used_at,
        created_at: row.created_at,
        revoked_at: row.revoked_at,
        status: status.to_string(),
    }
}

struct ValidatedApiKey {
    name: String,
    role: String,
    scopes: Vec<String>,
    expires_at: Option<i64>,
}

async fn validate_api_key_input(
    access: &FileAccess,
    body: &ApiKeyBody,
) -> Result<ValidatedApiKey, AppError> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_api_key_name",
            rust_i18n::t!("errors.invalid_api_key_name").to_string(),
        ));
    }
    let role = validate_assignable_role(&access.state.db, &body.role, &access.role).await?;
    let role_perms = resolve_role_permissions(&access.state.db, &role)
        .await?
        .unwrap_or_default();
    let expanded = expand_permissions(&role_perms);
    let scopes = normalize_permissions(&body.scopes)?;
    if let Some(scope) = scopes
        .iter()
        .find(|scope| !expanded.iter().any(|p| p == *scope))
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "scope_exceeds_role",
            rust_i18n::t!("errors.scope_exceeds_role", permission = scope).to_string(),
        ));
    }
    let now = now_unix();
    if let Some(exp) = body.expires_at
        && exp <= now
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_expiry",
            rust_i18n::t!("errors.invalid_expiry").to_string(),
        ));
    }
    Ok(ValidatedApiKey {
        name,
        role,
        scopes,
        expires_at: body.expires_at,
    })
}

async fn list_api_keys(access: FileAccess) -> Result<Json<ApiResponse<ApiKeyListData>>, AppError> {
    let rows = access.state.db.list_api_keys().await?;
    Ok(Json(ApiResponse {
        data: ApiKeyListData {
            items: rows.into_iter().map(api_key_view).collect(),
        },
    }))
}

async fn get_api_key(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<ApiKeyView>>, AppError> {
    let row = access
        .state
        .db
        .find_api_key_by_id(id)
        .await?
        .ok_or_else(api_key_not_found)?;
    Ok(Json(ApiResponse {
        data: api_key_view(row),
    }))
}

async fn create_api_key(
    access: FileAccess,
    payload: Result<Json<ApiKeyBody>, JsonRejection>,
) -> Result<Json<ApiResponse<ApiKeyCreated>>, AppError> {
    let body = json_body(payload)?;
    let input = validate_api_key_input(&access, &body).await?;
    let token = format!("zk_{}", random_hex(24));
    let key_prefix: String = token.chars().take(11).collect();
    let key_hash = sha256_hex(&token);
    let scopes_json = serde_json::to_string(&input.scopes).unwrap_or_else(|_| "[]".into());
    let now = now_unix();
    let id = access
        .state
        .db
        .create_api_key(
            input.name.clone(),
            key_prefix.clone(),
            key_hash,
            input.role.clone(),
            scopes_json,
            input.expires_at,
            now,
        )
        .await?;
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "api_key.create",
        &input.name,
        "success",
        &json!({
            "api_key_id": id,
            "key_prefix": key_prefix,
            "role": input.role,
            "scopes": input.scopes,
            "expires_at": input.expires_at,
        }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: ApiKeyCreated {
            id,
            name: input.name,
            key: token,
            key_prefix,
            role: input.role,
            scopes: input.scopes,
            expires_at: input.expires_at,
            created_at: now,
        },
    }))
}

async fn update_api_key(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<ApiKeyBody>, JsonRejection>,
) -> Result<Json<ApiResponse<ApiKeyView>>, AppError> {
    let existing = access
        .state
        .db
        .find_api_key_by_id(id)
        .await?
        .ok_or_else(api_key_not_found)?;
    if existing.revoked_at.is_some() {
        return Err(api_key_revoked());
    }
    let body = json_body(payload)?;
    let input = validate_api_key_input(&access, &body).await?;
    let scopes_json = serde_json::to_string(&input.scopes).unwrap_or_else(|_| "[]".into());
    let changed = access
        .state
        .db
        .update_api_key(
            id,
            input.name.clone(),
            input.role.clone(),
            scopes_json,
            input.expires_at,
        )
        .await?;
    if changed == 0 {
        return Err(api_key_revoked());
    }
    let row = access
        .state
        .db
        .find_api_key_by_id(id)
        .await?
        .ok_or_else(api_key_not_found)?;
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "api_key.update",
        &input.name,
        "success",
        &json!({
            "api_key_id": id,
            "key_prefix": row.key_prefix,
            "role": input.role,
            "scopes": input.scopes,
            "expires_at": input.expires_at,
        }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: api_key_view(row),
    }))
}

async fn revoke_api_key(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<ApiKeyView>>, AppError> {
    let existing = access
        .state
        .db
        .find_api_key_by_id(id)
        .await?
        .ok_or_else(api_key_not_found)?;
    if existing.revoked_at.is_none() {
        access.state.db.revoke_api_key(id, now_unix()).await?;
    }
    let row = access
        .state
        .db
        .find_api_key_by_id(id)
        .await?
        .ok_or_else(api_key_not_found)?;
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "api_key.revoke",
        &existing.name,
        "success",
        &json!({ "api_key_id": id, "key_prefix": existing.key_prefix }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: api_key_view(row),
    }))
}

async fn delete_api_key(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<OkData>>, AppError> {
    let existing = access
        .state
        .db
        .find_api_key_by_id(id)
        .await?
        .ok_or_else(api_key_not_found)?;
    access.state.db.delete_api_key(id).await?;
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "api_key.delete",
        &existing.name,
        "success",
        &json!({ "api_key_id": id, "key_prefix": existing.key_prefix }),
        0,
    )
    .await;
    Ok(ok())
}

// ---------------------------------------------------------------------------
// Login logs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct LoginLogQuery {
    pub page: Option<u64>,
    pub page_size: Option<u64>,
    pub result: Option<String>,
    pub ip: Option<String>,
    pub username: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct LoginLogListData {
    pub items: Vec<LoginLogRow>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
}

fn clean_filter(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(128).collect())
        }
    })
}

async fn list_login_logs(
    access: FileAccess,
    Query(query): Query<LoginLogQuery>,
) -> Result<Json<ApiResponse<LoginLogListData>>, AppError> {
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let result = clean_filter(query.result);
    if let Some(value) = &result
        && !matches!(value.as_str(), "success" | "failed" | "locked")
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_result_filter",
            rust_i18n::t!("errors.invalid_result_filter").to_string(),
        ));
    }
    let ip = clean_filter(query.ip);
    let username = clean_filter(query.username);
    let from = query.from.filter(|value| *value > 0);
    let to = query.to.filter(|value| *value > 0);
    if let (Some(from), Some(to)) = (from, to)
        && from > to
    {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_time_range",
            rust_i18n::t!("errors.invalid_time_range").to_string(),
        ));
    }
    let (items, total) = access
        .state
        .db
        .list_login_logs(page, page_size, result, ip, username, from, to)
        .await?;
    Ok(Json(ApiResponse {
        data: LoginLogListData {
            items,
            total,
            page,
            page_size,
        },
    }))
}

#[cfg(test)]
#[path = "rbac_tests.rs"]
mod tests;
