use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("invalid input: {0}")]
    Validation(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("toml decode error: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("toml encode error: {0}")]
    TomlSer(#[from] toml::ser::Error),
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("internal error: {0}")]
    Internal(String),
    /// Localized API error with explicit HTTP status and machine code.
    #[error("api error {code}: {message}")]
    Api {
        status: StatusCode,
        code: &'static str,
        message: String,
        detail: Option<serde_json::Value>,
    },
}

impl AppError {
    pub fn api(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self::Api {
            status,
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, value: serde_json::Value) -> Self {
        if let Self::Api { detail, .. } = &mut self {
            *detail = Some(value);
        }
        self
    }

    pub fn unauthorized() -> Self {
        Self::api(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            rust_i18n::t!("errors.unauthorized").to_string(),
        )
    }

    pub fn forbidden(code: &'static str, message: String) -> Self {
        Self::api(StatusCode::FORBIDDEN, code, message)
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "config_error",
            Self::Validation(_) => "invalid_setting",
            Self::Io(_) => "io_error",
            Self::TomlDe(_) | Self::TomlSer(_) => "config_error",
            Self::Db(_) => "database_error",
            Self::Internal(_) => "internal_error",
            Self::Api { code, .. } => code,
        }
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Self::Config(_) | Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Io(_) | Self::TomlDe(_) | Self::TomlSer(_) | Self::Db(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
            Self::Api { status, .. } => *status,
        }
    }

    /// User-facing, localized message. Internal details go to the log only.
    pub(crate) fn public_message(&self) -> String {
        match self {
            Self::Validation(detail) => {
                rust_i18n::t!("errors.validation", detail = detail).to_string()
            }
            Self::Config(_) => rust_i18n::t!("errors.config").to_string(),
            Self::Io(_) | Self::TomlDe(_) | Self::TomlSer(_) | Self::Db(_) => {
                rust_i18n::t!("errors.internal").to_string()
            }
            Self::Internal(_) => rust_i18n::t!("errors.internal").to_string(),
            Self::Api { message, .. } => message.clone(),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status();
        let code = self.code();
        // Docker 的 stderr 可能回显 Compose 配置或容器日志，只向已鉴权的调用者返回。
        if matches!(code, "docker_command_failed" | "compose_validate_failed") {
            tracing::warn!(code, "request rejected");
        } else if status.is_server_error() {
            tracing::error!(error = %self, "request failed");
        } else {
            tracing::warn!(error = %self, "request rejected");
        }
        let mut body = json!({"error": {"code": code, "message": self.public_message()}});
        if let Self::Api {
            detail: Some(detail),
            ..
        } = self
        {
            body["error"]["detail"] = detail;
        }
        (status, Json(body)).into_response()
    }
}
