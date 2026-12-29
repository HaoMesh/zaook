//! 统一应用中心 REST API（挂载于 /api/v1/apps，属于核心基础设施，不受可选模块门控限制）。

use axum::{
    Json, Router,
    extract::{Path, Query, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::{
    api::{ApiResponse, AppState, FileAccess, json_body},
    apps::model::{
        AppDetailView, AppInstanceView, AppSummaryView, ApplyPlanRequest, ApplyPlanResponse,
        ApplyProfileRequest, ApplyProfileResult, CapabilitySummary, OperationView, PlanRequest,
        PlanView, ProfilesListData,
    },
    error::AppError,
};

#[derive(Debug, Default, Deserialize)]
pub struct ListAppsQuery {
    #[serde(default)]
    pub include_core: bool,
    #[serde(default)]
    pub include_sample: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct ListInstancesQuery {
    #[serde(default)]
    pub include_core: bool,
}

#[derive(Debug, Serialize)]
pub struct AppsListData {
    pub items: Vec<AppSummaryView>,
}

#[derive(Debug, Serialize)]
pub struct InstancesListData {
    pub items: Vec<AppInstanceView>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/apps", get(list_apps))
        .route("/apps/instances", get(list_instances))
        .route("/apps/capabilities", get(get_capabilities))
        .route("/apps/refresh", post(refresh_capabilities))
        .route("/apps/profiles", get(list_profiles))
        .route("/apps/profiles/apply", post(apply_profile))
        .route("/apps/plans", post(create_plan))
        .route("/apps/plans/{id}", get(get_plan))
        .route("/apps/plans/{id}/apply", post(apply_plan))
        .route("/apps/operations/{id}", get(get_operation))
        .route("/apps/plugins/install", post(install_plugin))
        .route("/apps/plugins/sample", post(install_sample_plugin))
        .route("/apps/plugins/{id}/uninstall", post(uninstall_plugin))
        .route("/apps/plugins/{id}/invoke", post(invoke_plugin))
        .route("/apps/{id}", get(get_app))
}

async fn list_apps(
    access: FileAccess,
    Query(query): Query<ListAppsQuery>,
) -> Result<Json<ApiResponse<AppsListData>>, AppError> {
    let state = access.state;
    let items = state
        .apps
        .list_apps(&state, query.include_core, query.include_sample)
        .await?;
    Ok(Json(ApiResponse {
        data: AppsListData { items },
    }))
}

async fn get_app(
    access: FileAccess,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<AppDetailView>>, AppError> {
    let state = access.state;
    let data = state.apps.get_app(&state, &id).await?;
    Ok(Json(ApiResponse { data }))
}

async fn list_instances(
    access: FileAccess,
    Query(query): Query<ListInstancesQuery>,
) -> Result<Json<ApiResponse<InstancesListData>>, AppError> {
    let state = access.state;
    let items = state
        .apps
        .list_instances(&state, query.include_core)
        .await?;
    Ok(Json(ApiResponse {
        data: InstancesListData { items },
    }))
}

async fn get_capabilities(
    access: FileAccess,
) -> Result<Json<ApiResponse<CapabilitySummary>>, AppError> {
    let apps = access.state.apps.clone();
    let data = tokio::task::spawn_blocking(move || apps.capabilities(false))
        .await
        .map_err(|e| AppError::Internal(format!("capabilities: {e}")))?;
    Ok(Json(ApiResponse { data }))
}

async fn refresh_capabilities(
    access: FileAccess,
) -> Result<Json<ApiResponse<CapabilitySummary>>, AppError> {
    let apps = access.state.apps.clone();
    let data = tokio::task::spawn_blocking(move || apps.capabilities(true))
        .await
        .map_err(|e| AppError::Internal(format!("refresh capabilities: {e}")))?;
    Ok(Json(ApiResponse { data }))
}

async fn list_profiles(
    access: FileAccess,
) -> Result<Json<ApiResponse<ProfilesListData>>, AppError> {
    let data = access.state.apps.list_profiles(&access.state).await?;
    Ok(Json(ApiResponse { data }))
}

async fn apply_profile(
    access: FileAccess,
    payload: Result<Json<ApplyProfileRequest>, JsonRejection>,
) -> Result<Json<ApiResponse<ApplyProfileResult>>, AppError> {
    let body = json_body(payload)?;
    let data = access
        .state
        .apps
        .apply_profile(&access.state, &access.actor, &access.ip, body)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn create_plan(
    access: FileAccess,
    payload: Result<Json<PlanRequest>, JsonRejection>,
) -> Result<Json<ApiResponse<PlanView>>, AppError> {
    let body = json_body(payload)?;
    let data = access
        .state
        .apps
        .create_plan(&access.state, &access.actor, body)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn get_plan(
    access: FileAccess,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<PlanView>>, AppError> {
    let data = access
        .state
        .apps
        .get_plan(&access.state, &access.actor, &id)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn apply_plan(
    access: FileAccess,
    Path(id): Path<String>,
    headers: HeaderMap,
    payload: Result<Json<ApplyPlanRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ApiResponse<ApplyPlanResponse>>), AppError> {
    let body = json_body(payload)?;
    let idem = headers.get("Idempotency-Key").and_then(|v| v.to_str().ok());
    let data = access
        .state
        .apps
        .apply_plan(&access.state, &access.actor, &access.ip, &id, idem, body)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(ApiResponse { data })))
}

async fn get_operation(
    access: FileAccess,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<OperationView>>, AppError> {
    let data = access.state.apps.get_operation(&access.state, &id).await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Deserialize)]
pub struct PluginInstallBody {
    pub manifest: String,
    #[serde(default)]
    pub files: Vec<crate::apps::plugin::PluginFile>,
    #[serde(default)]
    pub grants: Vec<String>,
}

#[derive(Serialize)]
pub struct PluginInstallResult {
    pub id: String,
    pub name: String,
    pub version: String,
    pub grants: Vec<String>,
}

#[derive(Deserialize)]
pub struct PluginInvokeBody {
    pub action: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

async fn install_plugin(
    access: FileAccess,
    payload: Result<Json<PluginInstallBody>, JsonRejection>,
) -> Result<Json<ApiResponse<PluginInstallResult>>, AppError> {
    let started = std::time::Instant::now();
    let body = json_body(payload)?;
    let result = tokio::task::spawn_blocking(move || {
        crate::apps::plugin::install(&body.manifest, &body.files, &body.grants)
    })
    .await
    .map_err(|e| AppError::Internal(format!("install plugin worker: {e}")))?;
    let (status, detail) = match &result {
        Ok(p) => (
            "success",
            serde_json::json!({"plugin_id": p.manifest.id, "version": p.manifest.version}),
        ),
        Err(err) => ("failure", serde_json::json!({"error": err})),
    };
    let _ = crate::audit::write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "apps.plugin.install",
        &result
            .as_ref()
            .map(|p| p.manifest.id.clone())
            .unwrap_or_else(|_| "unknown".to_string()),
        status,
        &detail,
        started.elapsed().as_millis() as i64,
    )
    .await;
    let p =
        result.map_err(|e| AppError::api(StatusCode::BAD_REQUEST, "plugin_install_failed", e))?;
    Ok(Json(ApiResponse {
        data: PluginInstallResult {
            id: p.manifest.id,
            name: p.manifest.name,
            version: p.manifest.version,
            grants: p.grants,
        },
    }))
}

async fn install_sample_plugin(
    access: FileAccess,
) -> Result<Json<ApiResponse<PluginInstallResult>>, AppError> {
    let started = std::time::Instant::now();
    let result = tokio::task::spawn_blocking(crate::apps::plugin::install_sample)
        .await
        .map_err(|e| AppError::Internal(format!("install sample plugin worker: {e}")))?;
    let _ = crate::audit::write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "apps.plugin.install_sample",
        "hello",
        if result.is_ok() { "success" } else { "failure" },
        &serde_json::json!({}),
        started.elapsed().as_millis() as i64,
    )
    .await;
    let p =
        result.map_err(|e| AppError::api(StatusCode::BAD_REQUEST, "plugin_install_failed", e))?;
    Ok(Json(ApiResponse {
        data: PluginInstallResult {
            id: p.manifest.id,
            name: p.manifest.name,
            version: p.manifest.version,
            grants: p.grants,
        },
    }))
}

async fn uninstall_plugin(
    access: FileAccess,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let started = std::time::Instant::now();
    let target = id.clone();
    let result = tokio::task::spawn_blocking(move || crate::apps::plugin::uninstall(&target))
        .await
        .map_err(|e| AppError::Internal(format!("uninstall plugin worker: {e}")))?;
    let (status, detail) = match &result {
        Ok(removed) => ("success", serde_json::json!({"removed": removed})),
        Err(err) => ("failure", serde_json::json!({"error": err})),
    };
    let _ = crate::audit::write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "apps.plugin.uninstall",
        &id,
        status,
        &detail,
        started.elapsed().as_millis() as i64,
    )
    .await;
    let removed =
        result.map_err(|e| AppError::api(StatusCode::BAD_REQUEST, "plugin_uninstall_failed", e))?;
    if !removed {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "plugin_not_found",
            "未找到指定插件".to_string(),
        ));
    }
    Ok(Json(ApiResponse {
        data: serde_json::json!({"removed": true, "id": id}),
    }))
}

async fn invoke_plugin(
    access: FileAccess,
    Path(id): Path<String>,
    payload: Result<Json<PluginInvokeBody>, JsonRejection>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let started = std::time::Instant::now();
    let body = json_body(payload)?;
    let action = body.action.trim().to_string();
    if action.is_empty() || action.len() > 64 || action.chars().any(char::is_control) {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "invalid_action",
            "插件操作标识不合法".to_string(),
        ));
    }
    let target = id.clone();
    let action_for_call = action.clone();
    let params = body.params;
    let result =
        tokio::task::spawn_blocking(move || match crate::apps::plugin::find_installed(&target) {
            Some(installed) if installed.enabled => crate::apps::plugin::invoke(
                &installed,
                "action",
                serde_json::json!({"action": action_for_call, "params": params}),
            ),
            Some(_) => Err("插件当前已停用".to_string()),
            None => Err("未找到指定插件".to_string()),
        })
        .await
        .map_err(|e| AppError::Internal(format!("invoke plugin worker: {e}")))?;
    let (status, detail) = match &result {
        Ok(_) => ("success", serde_json::json!({"action": action})),
        Err(err) => (
            "failure",
            serde_json::json!({"action": action, "error": err}),
        ),
    };
    let _ = crate::audit::write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "apps.plugin.invoke",
        &id,
        status,
        &detail,
        started.elapsed().as_millis() as i64,
    )
    .await;
    let data = result.map_err(|e| {
        let code = if e.contains("未找到") {
            "plugin_not_found"
        } else if e.contains("停用") {
            "plugin_disabled"
        } else {
            "plugin_invoke_failed"
        };
        AppError::api(StatusCode::BAD_REQUEST, code, e)
    })?;
    Ok(Json(ApiResponse { data }))
}
