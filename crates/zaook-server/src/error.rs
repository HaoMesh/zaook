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

    pub(crate) fn localized(status: StatusCode, namespace: &str, code: &'static str) -> Self {
        let key = format!("{namespace}.{code}");
        Self::api(status, code, rust_i18n::t!(key.as_str()).to_string())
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
            Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Api { status, .. } => *status,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// User-facing, localized message.
    pub(crate) fn public_message(&self) -> String {
        match self {
            Self::Validation(detail) => {
                rust_i18n::t!("errors.validation", detail = detail).to_string()
            }
            Self::Config(_) => rust_i18n::t!("errors.config").to_string(),
            Self::Api { message, .. } => message.clone(),
            _ => rust_i18n::t!("errors.internal").to_string(),
        }
    }

    pub(crate) fn response(self) -> Response {
        let status = self.status();
        let code = self.code();
        let (message, detail) = match self {
            Self::Api { message, detail, .. } => (message, detail),
            other => (other.public_message(), None),
        };
        let mut body = json!({"error": {"code": code, "message": message}});
        if let Some(detail) = detail {
            body["error"]["detail"] = detail;
        }
        (status, Json(body)).into_response()
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status();
        let code = self.code();
        // 错误详情可能包含请求数据、配置或外部命令输出。
        if status.is_server_error() {
            tracing::error!(code, status = status.as_u16(), "request failed");
        } else {
            tracing::warn!(code, status = status.as_u16(), "request rejected");
        }
        self.response()
    }
}
