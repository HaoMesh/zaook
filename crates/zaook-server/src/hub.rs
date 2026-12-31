//! Personal hub resources require a user identity, including for administrators.
use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
};
use serde_json::Value;
use std::sync::Arc;

use crate::{
    api::AppState,
    auth::{SessionAuth, client_ip, scoped_permission},
    db::Db,
    error::AppError,
};

/// Best-effort audit writer shared by the personal hub and agents APIs.
/// Authentication rules stay with each module's access extractor.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_audit(
    db: &Db,
    actor: &str,
    ip: &str,
    action: &str,
    target: &str,
    result: &str,
    detail: Value,
    elapsed_ms: i64,
) {
    if let Err(error) =
        crate::audit::write_audit(db, actor, ip, action, target, result, &detail, elapsed_ms).await
    {
        tracing::warn!(action, code = error.code(), "审计记录写入失败");
    }
}

#[derive(Clone)]
pub(crate) struct Access {
    pub state: AppState,
    pub user_id: i64,
    pub actor: String,
    pub role: String,
    pub ip: String,
    permissions: Arc<Vec<String>>,
}

impl FromRequestParts<AppState> for Access {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        // rbac_guard already validated the cookie/CSRF or Bearer session. API keys
        // share user_id 0 and must never share an account vault or a bot history.
        let (session, permissions) = parts
            .extensions
            .remove::<(SessionAuth, Vec<String>)>()
            .ok_or_else(|| {
                AppError::forbidden(
                    "personal_session_required",
                    "请使用个人面板会话访问枢纽。".into(),
                )
            })?;
        Ok(Self {
            state: state.clone(),
            user_id: session.user_id,
            actor: session.username,
            role: session.role,
            ip: client_ip(&parts.headers),
            permissions: Arc::new(permissions),
        })
    }
}

impl Access {
    pub fn allows(&self, permission: &str) -> bool {
        scoped_permission(&self.permissions, &[], permission)
    }

    pub async fn audit(&self, action: &str, target: &str, result: &str, detail: Value) {
        write_audit(
            &self.state.db,
            &self.actor,
            &self.ip,
            action,
            target,
            result,
            detail,
            0,
        )
        .await;
    }
}

/// Internal access for scheduled triggers. Derives the owner's current role
/// permissions at execution time; never grants more than the owner has.
pub(crate) async fn user_access(state: &AppState, user_id: i64) -> Result<Access, AppError> {
    let user = state.db.find_user_by_id(user_id).await?.ok_or_else(|| {
        AppError::api(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "用户不存在".to_string(),
        )
    })?;
    let permissions = crate::auth::resolve_role_permissions(&state.db, &user.role)
        .await?
        .unwrap_or_default();
    Ok(Access {
        state: state.clone(),
        user_id,
        actor: user.username,
        role: user.role,
        ip: "internal".into(),
        permissions: Arc::new(permissions),
    })
}
