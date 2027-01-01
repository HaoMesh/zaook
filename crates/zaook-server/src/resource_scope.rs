//! Per-user resource scopes: fine-grained authorization on top of RBAC.
//!
//! Semantics: `admin` users, or users with zero rows for a resource type, are
//! unrestricted for that type. With at least one row, access requires a
//! matching `resource_id` (`*`, exact, or path prefix for `files`) and a
//! sufficient action (`manage` implies `read`).

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::get,
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    api::{ApiResponse, AppState, FileAccess, json_body},
    audit::write_audit,
    auth::now_unix,
    db::Db,
    error::AppError,
};

pub(crate) const RESOURCE_TYPES: [&str; 5] = ["website", "docker", "database", "service", "files"];
const MAX_ITEMS: usize = 256;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/users/{id}/scopes",
            get(get_user_scopes).put(put_user_scopes),
        )
        .route("/auth/scopes", get(get_my_scopes))
}

fn bad(code: &'static str, msg: String) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, msg)
}

fn user_not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "user_not_found",
        rust_i18n::t!("errors.user_not_found").to_string(),
    )
}

pub(crate) fn forbidden() -> AppError {
    AppError::api(
        StatusCode::FORBIDDEN,
        "resource_scope_denied",
        "resource scope denied".to_string(),
    )
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResourceScopeItem {
    pub resource_type: String,
    pub resource_id: String,
    pub actions: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct ResourceScopeInput {
    #[serde(default)]
    pub resource_type: String,
    #[serde(default)]
    pub resource_id: String,
    #[serde(default)]
    pub actions: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct ScopesBody {
    #[serde(default)]
    items: Vec<ResourceScopeInput>,
}

#[derive(Debug, Serialize)]
pub struct UserScopesData {
    pub user_id: i64,
    pub username: String,
    pub role: String,
    pub restricted: bool,
    pub items: Vec<ResourceScopeItem>,
}

/// Normalize a path: absolute, no `.`/empty segments, `..` rejected.
fn normalize_path(raw: &str) -> Option<String> {
    let raw = raw.trim().replace('\\', "/");
    if !raw.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => return None,
            s if s.contains('\0') => return None,
            s => parts.push(s),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn normalize_actions(actions: &[String]) -> Result<Vec<String>, AppError> {
    let mut manage = false;
    let mut read = false;
    if actions.is_empty() {
        read = true;
    }
    for a in actions {
        match a.trim().to_ascii_lowercase().as_str() {
            "read" => read = true,
            "manage" => manage = true,
            _ => {
                return Err(bad(
                    "invalid_scope_action",
                    format!("invalid scope action: {a}"),
                ));
            }
        }
    }
    let _ = read;
    Ok(if manage {
        vec!["read".into(), "manage".into()]
    } else {
        vec!["read".into()]
    })
}

fn normalize_input(items: &[ResourceScopeInput]) -> Result<Vec<ResourceScopeItem>, AppError> {
    if items.len() > MAX_ITEMS {
        return Err(bad("too_many_scopes", "too many scope items".into()));
    }
    let mut out: Vec<ResourceScopeItem> = Vec::new();
    for item in items {
        let rtype = item.resource_type.trim().to_ascii_lowercase();
        if !RESOURCE_TYPES.contains(&rtype.as_str()) {
            return Err(bad(
                "invalid_resource_type",
                format!("invalid resource type: {}", item.resource_type),
            ));
        }
        let raw_id = item.resource_id.trim();
        let rid = if raw_id == "*" {
            "*".to_string()
        } else if rtype == "files" {
            normalize_path(raw_id)
                .ok_or_else(|| bad("invalid_resource_id", format!("invalid path: {raw_id}")))?
        } else if raw_id.is_empty() || raw_id.chars().count() > 255 || raw_id.contains('\0') {
            return Err(bad(
                "invalid_resource_id",
                "invalid resource id".to_string(),
            ));
        } else {
            raw_id.to_string()
        };
        let actions = normalize_actions(&item.actions)?;
        if let Some(existing) = out
            .iter_mut()
            .find(|e| e.resource_type == rtype && e.resource_id == rid)
        {
            if actions.len() > existing.actions.len() {
                existing.actions = actions;
            }
        } else {
            out.push(ResourceScopeItem {
                resource_type: rtype,
                resource_id: rid,
                actions,
            });
        }
    }
    Ok(out)
}

fn action_allows(actions: &[String], required: &str) -> bool {
    actions
        .iter()
        .any(|a| a == required || (a == "manage" && required == "read"))
}

fn id_matches(resource_type: &str, scope_id: &str, resource_id: &str) -> bool {
    if scope_id == "*" {
        return true;
    }
    if resource_type == "files" {
        let (Some(scope), Some(target)) = (normalize_path(scope_id), normalize_path(resource_id))
        else {
            return false;
        };
        if scope == "/" || scope == target {
            return true;
        }
        return target.starts_with(&format!("{scope}/"));
    }
    scope_id == resource_id
}

async fn load_scopes(db: &Db, user_id: i64) -> Result<Vec<ResourceScopeItem>, AppError> {
    db.with_conn(move |c| {
        let mut stmt = c.prepare(
            "SELECT resource_type, resource_id, actions_json FROM user_resource_scopes \
             WHERE user_id = ?1 ORDER BY resource_type, resource_id",
        )?;
        let rows = stmt.query_map(params![user_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (resource_type, resource_id, json) = row?;
            let actions: Vec<String> =
                serde_json::from_str(&json).unwrap_or_else(|_| vec!["read".into()]);
            out.push(ResourceScopeItem {
                resource_type,
                resource_id,
                actions,
            });
        }
        Ok(out)
    })
    .await
}

pub(crate) async fn check_resource_access(
    db: &Db,
    user_id: i64,
    role: &str,
    resource_type: &str,
    resource_id: &str,
    action: &str,
) -> Result<(), AppError> {
    if role == "admin" {
        return Ok(());
    }
    let scopes = load_scopes(db, user_id).await?;
    let typed: Vec<_> = scopes
        .iter()
        .filter(|s| s.resource_type == resource_type)
        .collect();
    if typed.is_empty() {
        return Ok(());
    }
    if typed.iter().any(|s| {
        id_matches(resource_type, &s.resource_id, resource_id) && action_allows(&s.actions, action)
    }) {
        Ok(())
    } else {
        Err(forbidden())
    }
}

/// `None` = unrestricted; `Some(ids)` = allowed ids (may contain `*`).
pub(crate) async fn allowed_resource_ids(
    db: &Db,
    user_id: i64,
    role: &str,
    resource_type: &str,
) -> Result<Option<Vec<String>>, AppError> {
    if role == "admin" {
        return Ok(None);
    }
    let scopes = load_scopes(db, user_id).await?;
    let ids: Vec<String> = scopes
        .into_iter()
        .filter(|s| s.resource_type == resource_type)
        .map(|s| s.resource_id)
        .collect();
    Ok(if ids.is_empty() { None } else { Some(ids) })
}

async fn scopes_data(db: &Db, user_id: i64) -> Result<UserScopesData, AppError> {
    let user = db
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(user_not_found)?;
    let items = load_scopes(db, user_id).await?;
    Ok(UserScopesData {
        user_id,
        username: user.username,
        restricted: user.role != "admin" && !items.is_empty(),
        role: user.role,
        items,
    })
}

async fn get_user_scopes(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<UserScopesData>>, AppError> {
    Ok(Json(ApiResponse {
        data: scopes_data(&access.state.db, id).await?,
    }))
}

async fn get_my_scopes(access: FileAccess) -> Result<Json<ApiResponse<UserScopesData>>, AppError> {
    let user = access
        .state
        .db
        .find_user_by_username(&access.actor)
        .await?
        .ok_or_else(user_not_found)?;
    Ok(Json(ApiResponse {
        data: scopes_data(&access.state.db, user.id).await?,
    }))
}

async fn put_user_scopes(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<ScopesBody>, JsonRejection>,
) -> Result<Json<ApiResponse<UserScopesData>>, AppError> {
    let body = json_body(payload)?;
    let user = access
        .state
        .db
        .find_user_by_id(id)
        .await?
        .ok_or_else(user_not_found)?;
    let items = normalize_input(&body.items)?;
    if user.role == "admin" && !items.is_empty() {
        return Err(bad(
            "admin_scope_forbidden",
            "admin users cannot be resource-restricted".into(),
        ));
    }
    let to_store = items.clone();
    let now = now_unix();
    access
        .state
        .db
        .with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM user_resource_scopes WHERE user_id = ?1",
                params![id],
            )?;
            for item in &to_store {
                let actions =
                    serde_json::to_string(&item.actions).unwrap_or_else(|_| "[\"read\"]".into());
                tx.execute(
                    "INSERT INTO user_resource_scopes \
                     (user_id, resource_type, resource_id, actions_json, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    params![id, item.resource_type, item.resource_id, actions, now],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
    access.state.bump_session_epoch();
    let _ = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "users.scopes.update",
        &user.username,
        "success",
        &json!({
            "user_id": id,
            "items": items.iter().map(|i| json!({
                "resource_type": i.resource_type,
                "resource_id": i.resource_id,
                "actions": i.actions,
            })).collect::<Vec<_>>(),
        }),
        0,
    )
    .await;
    Ok(Json(ApiResponse {
        data: scopes_data(&access.state.db, id).await?,
    }))
}

/// 列表接口过滤用：角色不受限或未配置该类型作用域时返回 true。
pub(crate) async fn is_resource_allowed(
    db: &Db,
    user_id: i64,
    role: &str,
    resource_type: &str,
    resource_id: &str,
    action: &str,
) -> Result<bool, AppError> {
    if role == "admin" {
        return Ok(true);
    }
    let scopes = load_scopes(db, user_id).await?;
    let typed: Vec<_> = scopes
        .iter()
        .filter(|s| s.resource_type == resource_type)
        .collect();
    if typed.is_empty() {
        return Ok(true);
    }
    Ok(typed.iter().any(|s| {
        id_matches(resource_type, &s.resource_id, resource_id) && action_allows(&s.actions, action)
    }))
}

/// Extracts the container id from WebSocket log paths
/// (`/ws/docker/containers/{id}/...` or `/ws/docker/logs/{id}`).
pub(crate) fn ws_docker_container_id(path: &str) -> Option<&str> {
    for prefix in ["/ws/docker/containers/", "/ws/docker/logs/"] {
        if let Some(rest) = path.strip_prefix(prefix)
            && let Some(id) = rest.split('/').next().filter(|s| !s.is_empty())
        {
            return Some(id);
        }
    }
    None
}

/// 在 RBAC 之后对路径中可直接识别的资源做作用域校验。
/// 需要读取请求体或列表过滤的接口由各自处理器补充校验。
pub(crate) async fn guard_request(
    state: &AppState,
    auth: &crate::auth::SessionAuth,
    path: &str,
    method: &axum::http::Method,
) -> Result<(), AppError> {
    if auth.role == "admin" {
        return Ok(());
    }
    let action = if matches!(
        *method,
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) {
        "read"
    } else {
        "manage"
    };
    if let Some(rest) = path.strip_prefix("/services/")
        && let Some(unit) = rest.split('/').next().filter(|s| !s.is_empty())
    {
        check_resource_access(&state.db, auth.user_id, &auth.role, "service", unit, action).await?;
    }
    for prefix in ["/websites/", "/website/"] {
        if let Some(rest) = path.strip_prefix(prefix)
            && let Ok(id) = rest.split('/').next().unwrap_or("").parse::<i64>()
            && let Some(site) = crate::website::get_site(&state.db, id).await?
        {
            let mut allowed = false;
            for domain in &site.domains {
                if is_resource_allowed(
                    &state.db,
                    auth.user_id,
                    &auth.role,
                    "website",
                    domain,
                    action,
                )
                .await?
                {
                    allowed = true;
                    break;
                }
            }
            if !allowed
                && !is_resource_allowed(
                    &state.db,
                    auth.user_id,
                    &auth.role,
                    "website",
                    &site.name,
                    action,
                )
                .await?
            {
                return Err(forbidden());
            }
        }
    }
    if let Some(rest) = path.strip_prefix("/databases/")
        && let Ok(id) = rest.split('/').next().unwrap_or("").parse::<i64>()
        && let Ok(Some(name)) = crate::database::instance_name(&state.db, id).await
    {
        check_resource_access(
            &state.db,
            auth.user_id,
            &auth.role,
            "database",
            &name,
            action,
        )
        .await?;
    }
    if let Some(rest) = path.strip_prefix("/docker/containers/")
        && let Some(id) = rest.split('/').next().filter(|s| !s.is_empty())
    {
        check_resource_access(&state.db, auth.user_id, &auth.role, "docker", id, action).await?;
    }
    if let Some(id) = ws_docker_container_id(path) {
        check_resource_access(&state.db, auth.user_id, &auth.role, "docker", id, action).await?;
    }
    if let Some(rest) = path.strip_prefix("/ws/services/journal/")
        && let Some(unit) = rest.split('/').next().filter(|s| !s.is_empty())
    {
        check_resource_access(&state.db, auth.user_id, &auth.role, "service", unit, action).await?;
    }
    if path == "/ws/terminal" {
        let scopes = load_scopes(&state.db, auth.user_id).await?;
        if !scopes.is_empty()
            && !scopes
                .iter()
                .any(|s| s.resource_id == "*" && action_allows(&s.actions, "manage"))
        {
            return Err(forbidden());
        }
    }
    if let Some(rest) = path.strip_prefix("/docker/compose/")
        && rest.ends_with("/action")
        && let Some(project) = rest.split('/').next().filter(|s| !s.is_empty())
    {
        check_resource_access(
            &state.db,
            auth.user_id,
            &auth.role,
            "docker",
            project,
            action,
        )
        .await?;
    }
    if path.starts_with("/docker/") && action == "manage" {
        for (prefix, suffix) in [
            ("/docker/images/", "/remove"),
            ("/docker/networks/", "/remove"),
            ("/docker/volumes/", "/remove"),
        ] {
            if let Some(rest) = path.strip_prefix(prefix)
                && let Some(id) = rest.strip_suffix(suffix).filter(|s| !s.is_empty())
            {
                check_resource_access(&state.db, auth.user_id, &auth.role, "docker", id, "manage")
                    .await?;
                return Ok(());
            }
        }
        let compose_handled = matches!(
            path,
            "/docker/compose/file"
                | "/docker/compose/create"
                | "/docker/compose/diff"
                | "/docker/compose/rollback"
        );
        if !compose_handled
            && !path.starts_with("/docker/containers/")
            && !path.starts_with("/docker/compose/")
        {
            let scopes = load_scopes(&state.db, auth.user_id).await?;
            let typed: Vec<_> = scopes
                .iter()
                .filter(|s| s.resource_type == "docker")
                .collect();
            if !typed.is_empty()
                && !typed
                    .iter()
                    .any(|s| s.resource_id == "*" && action_allows(&s.actions, "manage"))
            {
                return Err(forbidden());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn input(t: &str, id: &str, a: &[&str]) -> ResourceScopeInput {
        ResourceScopeInput {
            resource_type: t.into(),
            resource_id: id.into(),
            actions: a.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn path_normalization_rejects_traversal() {
        assert_eq!(normalize_path("/a//b/./c/").as_deref(), Some("/a/b/c"));
        assert!(normalize_path("/a/../b").is_none());
        assert!(normalize_path("relative").is_none());
    }

    #[test]
    fn files_prefix_matching() {
        assert!(id_matches("files", "/srv/www", "/srv/www"));
        assert!(id_matches("files", "/srv/www", "/srv/www/a/b"));
        assert!(!id_matches("files", "/srv/www", "/srv/www2"));
        assert!(!id_matches("files", "/srv/www", "/srv/www/../etc"));
        assert!(id_matches("files", "*", "/etc"));
        assert!(id_matches("website", "a.com", "a.com"));
        assert!(!id_matches("website", "a.com", "b.com"));
    }

    #[test]
    fn ws_docker_container_id_extracts_container_from_ws_paths() {
        assert_eq!(
            ws_docker_container_id("/ws/docker/containers/abc123/logs"),
            Some("abc123")
        );
        assert_eq!(
            ws_docker_container_id("/ws/docker/containers/abc123"),
            Some("abc123")
        );
        assert_eq!(
            ws_docker_container_id("/ws/docker/logs/deadbeef"),
            Some("deadbeef")
        );
        assert_eq!(ws_docker_container_id("/ws/docker/containers/"), None);
        assert_eq!(ws_docker_container_id("/ws/docker/other/abc123"), None);
    }

    #[test]
    fn docker_scope_denies_unauthorized_container() {
        run(async {
            let db = Db::open(Path::new(":memory:")).unwrap();
            db.with_conn(|c| {
                c.execute_batch(
                    "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
                         VALUES (7, 'scope_docker_op', 'hash', 'operator', 1, 1);
                      INSERT INTO user_resource_scopes
                         (user_id, resource_type, resource_id, actions_json, created_at, updated_at)
                         VALUES (7, 'docker', 'allowed-1', '[\"read\"]', 1, 1);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
            assert!(
                is_resource_allowed(&db, 7, "operator", "docker", "allowed-1", "read")
                    .await
                    .unwrap()
            );
            assert!(
                !is_resource_allowed(&db, 7, "operator", "docker", "other-2", "read")
                    .await
                    .unwrap()
            );
            assert!(
                check_resource_access(&db, 7, "operator", "docker", "other-2", "read")
                    .await
                    .is_err()
            );
            assert!(
                check_resource_access(&db, 7, "admin", "docker", "other-2", "read")
                    .await
                    .is_ok()
            );
        });
    }

    #[test]
    fn manage_implies_read() {
        let m = vec!["read".to_string(), "manage".to_string()];
        let r = vec!["read".to_string()];
        assert!(action_allows(&m, "read") && action_allows(&m, "manage"));
        assert!(action_allows(&r, "read") && !action_allows(&r, "manage"));
        assert!(normalize_actions(&["bogus".into()]).is_err());
        assert_eq!(normalize_actions(&["manage".into()]).unwrap().len(), 2);
    }

    #[test]
    fn input_validation_and_dedupe() {
        assert!(normalize_input(&[input("nope", "x", &["read"])]).is_err());
        assert!(normalize_input(&[input("website", "", &["read"])]).is_err());
        assert!(normalize_input(&[input("files", "/a/../b", &["read"])]).is_err());
        let out = normalize_input(&[
            input("website", "a.com", &["read"]),
            input("website", "a.com", &["manage"]),
        ])
        .unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].actions.contains(&"manage".to_string()));
    }

    fn run<F: std::future::Future<Output = ()>>(f: F) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f);
    }

    #[test]
    fn db_access_checks() {
        run(async {
            let path = std::env::temp_dir().join(format!(
                "zaook-scope-{}-{}.db",
                std::process::id(),
                now_unix()
            ));
            let db = Db::open(&path).unwrap();
            db.with_conn(|c| {
                c.execute_batch(
                    "CREATE TABLE IF NOT EXISTS user_resource_scopes (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        user_id INTEGER NOT NULL,
                        resource_type TEXT NOT NULL,
                        resource_id TEXT NOT NULL,
                        actions_json TEXT NOT NULL DEFAULT '[\"read\"]',
                        created_at INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL,
                        UNIQUE(user_id, resource_type, resource_id));
                      INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
                         VALUES (7, 'scope_op', 'hash', 'operator', 1, 1);
                      INSERT INTO user_resource_scopes
                         (user_id, resource_type, resource_id, actions_json, created_at, updated_at)
                         VALUES (7, 'website', 'a.com', '[\"read\"]', 1, 1),
                                (7, 'files', '/srv', '[\"read\",\"manage\"]', 1, 1);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
            assert!(
                check_resource_access(&db, 7, "admin", "website", "z", "manage")
                    .await
                    .is_ok()
            );
            assert!(
                check_resource_access(&db, 7, "operator", "docker", "x", "manage")
                    .await
                    .is_ok()
            );
            assert!(
                check_resource_access(&db, 7, "operator", "website", "a.com", "read")
                    .await
                    .is_ok()
            );
            assert!(
                check_resource_access(&db, 7, "operator", "website", "a.com", "manage")
                    .await
                    .is_err()
            );
            assert!(
                check_resource_access(&db, 7, "operator", "website", "b.com", "read")
                    .await
                    .is_err()
            );
            assert!(
                check_resource_access(&db, 7, "operator", "files", "/srv/x", "manage")
                    .await
                    .is_ok()
            );
            assert!(
                check_resource_access(&db, 7, "operator", "files", "/etc", "read")
                    .await
                    .is_err()
            );
            assert_eq!(
                allowed_resource_ids(&db, 7, "operator", "website")
                    .await
                    .unwrap(),
                Some(vec!["a.com".to_string()])
            );
            assert_eq!(
                allowed_resource_ids(&db, 7, "operator", "docker")
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                allowed_resource_ids(&db, 7, "admin", "website")
                    .await
                    .unwrap(),
                None
            );
            let _ = std::fs::remove_file(&path);
        });
    }
}
