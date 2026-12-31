//! Shared parsing, encoding, text and error helpers for hub modules.
//!
//! Hub modules keep their own domain-specific error codes, but repeated generic
//! plumbing lives here so Bot, Trigger, Connector and Event code stays aligned.
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use std::net::SocketAddr;

#[cfg(test)]
use crate::api::AppState;
use crate::{auth, error::AppError};

pub(crate) fn bad(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(axum::http::StatusCode::BAD_REQUEST, code, message)
}

pub(crate) fn not_found(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(axum::http::StatusCode::NOT_FOUND, code, message)
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<String, AppError> {
    serde_json::to_string(value)
        .map_err(|error| AppError::Internal(format!("json encode failed: {error}")))
}

pub(crate) fn parse_id(raw: &str) -> Result<i64, AppError> {
    raw.parse::<i64>()
        .map_err(|_| bad("invalid_id", "无效的编号"))
}

pub(crate) fn parse_json<T: DeserializeOwned + Default>(raw: &str) -> T {
    serde_json::from_str(raw).unwrap_or_default()
}

pub(crate) fn parse_string_list(raw: &str) -> Vec<String> {
    parse_json(raw)
}

pub(crate) fn parse_i64_list(raw: &str) -> Vec<i64> {
    parse_json(raw)
}

pub(crate) fn parse_object(raw: &str) -> Map<String, Value> {
    parse_json(raw)
}

pub(crate) fn default_true() -> bool {
    true
}

pub(crate) fn now_unix() -> i64 {
    auth::now_unix()
}

pub(crate) fn sha256_hex(input: &str) -> String {
    auth::sha256_hex(input)
}

pub(crate) fn clean_text(input: &str, max: usize) -> Result<String, AppError> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max {
        return Err(bad(
            "invalid_input",
            format!("内容不能为空且不超过 {max} 字"),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn clean_optional(input: &str, max: usize, label: &str) -> Result<String, AppError> {
    let trimmed = input.trim();
    if trimmed.chars().count() > max {
        return Err(bad("invalid_input", format!("{label}不能超过 {max} 字")));
    }
    Ok(trimmed.to_string())
}

/// Trim then clip by Unicode character count, adding an ellipsis when truncated.
/// Unlike `tooling::truncate`, the returned string may be `max + 1` chars.
pub(crate) fn clip(input: &str, max: usize) -> String {
    let value = input.trim();
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max).collect();
    out.push('…');
    out
}

/// Shared HTTP/1.1 JSON test client for hub API integration tests.
#[cfg(test)]
pub(crate) async fn request_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    auth: &str,
    body: &str,
    expected: u16,
) -> Value {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} /api/v1{path} HTTP/1.1\r\nHost: localhost\r\n{auth}\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (head, data) = response.split_once("\r\n\r\n").unwrap();
    assert!(
        head.starts_with(&format!("HTTP/1.1 {expected} ")),
        "{method} {path}: {response}"
    );
    serde_json::from_str(data).unwrap_or_else(|_| json!({}))
}

/// Shared in-memory API test server for hub integration tests.
#[cfg(test)]
pub(crate) async fn spawn_test_app(
    db: crate::db::Db,
    cfg_path: &str,
    db_path: std::path::PathBuf,
) -> (AppState, SocketAddr) {
    let mut cfg = crate::config::Config::default();
    cfg.storage.db_path = db_path;
    let state = AppState::new(cfg, cfg_path.into(), db, crate::metrics::MetricsHub::new())
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = crate::api_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (state, addr)
}
