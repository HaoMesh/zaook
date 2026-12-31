//! Built-in read-only MCP (Model Context Protocol) server over Streamable HTTP.
//!
//! Exposes `POST /api/v1/mcp` as a stateless JSON-RPC 2.0 endpoint so AI clients
//! (Claude Desktop, Cursor, VS Code, etc.) can inspect read-only panel telemetry
//! using scope-restricted API keys (`Authorization: Bearer <key>` or `X-API-Key`).
//! Write tools and cross-account connection listings are strictly refused.

use std::time::Instant;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequestParts, State},
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Map, Value, json};

use crate::{
    api::AppState,
    audit,
    auth::{self, SessionAuth, client_ip},
    error::AppError,
    hub::Access,
    tooling::{self, ParamSpec, ToolOutcome},
};

const PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_TEXT_BYTES: usize = 32 * 1024;
const EXCLUDED_TOOLS: &[&str] = &["connections.list"];

const ERR_PARSE: i64 = -32700;
const ERR_INVALID_REQUEST: i64 = -32600;
const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INVALID_PARAMS: i64 = -32602;
const ERR_INTERNAL: i64 = -32603;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route(
        "/mcp",
        post(handle_post)
            .get(handle_get)
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES)),
    )
}

async fn handle_get() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST")],
        Json(json!({
            "error": {
                "code": "method_not_allowed",
                "message": "MCP 端点仅支持 HTTP POST JSON-RPC 2.0 请求，未启用 SSE 流式通道。"
            }
        })),
    )
        .into_response()
}

fn jsonrpc_ok(id: Value, result: Value) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        })),
    )
        .into_response()
}

fn jsonrpc_err(id: Value, code: i64, message: impl Into<String>) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message.into()
            }
        })),
    )
        .into_response()
}

async fn build_scoped_access(
    state: &AppState,
    headers: &HeaderMap,
    session: &SessionAuth,
) -> Result<Access, AppError> {
    let role_perms = auth::resolve_role_permissions(&state.db, &session.role)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    let effective_perms = if session.scopes.is_empty() {
        role_perms
    } else {
        auth::expand_permissions(&role_perms)
            .into_iter()
            .filter(|perm| auth::scoped_permission(&role_perms, &session.scopes, perm))
            .collect()
    };
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .body(())
        .map_err(|e| AppError::Internal(format!("mcp access request build failed: {e}")))?;
    for name in ["x-forwarded-for", "x-real-ip"] {
        if let Some(value) = headers.get(name) {
            req.headers_mut().insert(name, value.clone());
        }
    }
    req.extensions_mut()
        .insert((session.clone(), effective_perms));
    let (mut parts, _) = req.into_parts();
    Access::from_request_parts(&mut parts, state).await
}

fn build_input_schema(params: &[ParamSpec]) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for p in params {
        let schema_type = match p.kind.as_str() {
            "integer" => "integer",
            _ => "string",
        };
        let mut prop = Map::new();
        prop.insert("type".into(), json!(schema_type));
        prop.insert("description".into(), json!(p.description));
        if p.kind == "enum" && !p.options.is_empty() {
            prop.insert("enum".into(), json!(p.options));
        }
        properties.insert(p.name.clone(), Value::Object(prop));
        if p.required {
            required.push(Value::String(p.name.clone()));
        }
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn redact_zk_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("zk_") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 3..];
        let hex_len = after.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if hex_len >= 16 {
            out.push_str("zk_***");
            rest = &after[hex_len..];
        } else {
            out.push_str("zk_");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let ellipsis = "…";
    if max_bytes <= ellipsis.len() {
        return String::new();
    }
    let budget = max_bytes - ellipsis.len();
    let mut end = 0;
    for (idx, ch) in input.char_indices() {
        let next = idx + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let mut out = String::with_capacity(end + ellipsis.len());
    out.push_str(&input[..end]);
    out.push_str(ellipsis);
    out
}

fn sanitize_and_cap(raw: &str) -> String {
    let clean = redact_zk_tokens(&audit::sanitize_text(raw));
    truncate_utf8_bytes(&clean, MAX_RESPONSE_TEXT_BYTES)
}

fn format_outcome_text(outcome: &ToolOutcome) -> String {
    let mut text = outcome.summary.clone();
    for line in &outcome.evidence {
        if line != &outcome.summary {
            text.push_str("\n- ");
            text.push_str(line);
        }
    }
    sanitize_and_cap(&text)
}

fn audit_detail(session: &SessionAuth, tool_id: &str, status: &str, alert: Option<&str>) -> Value {
    json!({
        "tool_id": tool_id,
        "auth_method": session.auth_method,
        "api_key_id": session.api_key_id,
        "api_key_prefix": session.api_key_prefix,
        "user": session.username,
        "user_id": session.user_id,
        "status": status,
        "alert": alert,
    })
}

struct AuditCtx<'a> {
    state: &'a AppState,
    session: &'a SessionAuth,
    ip: &'a str,
    started: Instant,
}

async fn write_tool_audit(
    ctx: &AuditCtx<'_>,
    tool_id: &str,
    result: &str,
    status: &str,
    alert: Option<&str>,
) {
    let target = truncate_utf8_bytes(tool_id, 128);
    let detail = audit_detail(ctx.session, &target, status, alert);
    let duration_ms = ctx.started.elapsed().as_millis() as i64;
    if let Err(err) = audit::write_audit(
        &ctx.state.db,
        &ctx.session.username,
        ctx.ip,
        "mcp.tool.call",
        &target,
        result,
        &detail,
        duration_ms,
    )
    .await
    {
        tracing::warn!(tool_id = %target, code = err.code(), "MCP 工具审计记录写入失败");
    }
}

async fn handle_tools_list(id: Value, access: &Access) -> Response {
    let tools: Vec<Value> = tooling::tool_choices(access)
        .into_iter()
        .filter(|spec| spec.classification == "read" && !EXCLUDED_TOOLS.contains(&spec.id.as_str()))
        .map(|spec| {
            json!({
                "name": spec.id,
                "description": format!("{}：{}", spec.title, spec.description),
                "inputSchema": build_input_schema(&spec.parameters),
            })
        })
        .collect();
    jsonrpc_ok(id, json!({ "tools": tools }))
}

async fn handle_tools_call(
    id: Value,
    params: Value,
    state: &AppState,
    session: &SessionAuth,
    access: &Access,
    ip: &str,
) -> Response {
    let Some(obj) = params.as_object() else {
        return jsonrpc_err(id, ERR_INVALID_PARAMS, "tools/call 参数必须为 JSON 对象");
    };
    let Some(name) = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
    else {
        return jsonrpc_err(id, ERR_INVALID_PARAMS, "缺少有效的工具名称 name");
    };
    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => {
            return jsonrpc_err(
                id,
                ERR_INVALID_PARAMS,
                "tools/call arguments 必须为 JSON 对象",
            );
        }
    };

    let audit_ctx = AuditCtx {
        state,
        session,
        ip,
        started: Instant::now(),
    };
    if EXCLUDED_TOOLS.contains(&name) {
        write_tool_audit(&audit_ctx, name, "failure", "unknown_tool", None).await;
        return jsonrpc_err(
            id,
            ERR_INVALID_PARAMS,
            format!("未知或不可用的工具：{name}"),
        );
    }
    let Some(spec) = tooling::find(name) else {
        write_tool_audit(&audit_ctx, name, "failure", "unknown_tool", None).await;
        return jsonrpc_err(
            id,
            ERR_INVALID_PARAMS,
            format!("未知或不可用的工具：{name}"),
        );
    };
    if spec.classification != "read" {
        write_tool_audit(&audit_ctx, &spec.id, "denied", "write_tool_denied", None).await;
        return jsonrpc_err(
            id,
            ERR_INVALID_PARAMS,
            "MCP 仅允许只读工具，写入操作需在 zaook 面板审批执行",
        );
    }
    if !access.allows(&spec.permission)
        || (spec.id.starts_with("room.") && !access.allows("agents.read"))
    {
        write_tool_audit(&audit_ctx, &spec.id, "denied", "forbidden", None).await;
        return jsonrpc_err(id, ERR_INVALID_PARAMS, "当前凭据无权调用该工具");
    }

    match tooling::execute_read(access, state, &spec.id, &[], &arguments).await {
        Ok(outcome) => {
            let is_error = outcome.status != "succeeded";
            let text = format_outcome_text(&outcome);
            let result = if is_error { "failure" } else { "success" };
            write_tool_audit(
                &audit_ctx,
                &spec.id,
                result,
                outcome.status,
                outcome.alert.as_deref(),
            )
            .await;
            jsonrpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error
                }),
            )
        }
        Err(err) => {
            let code = err.code();
            let result = if err.status() == StatusCode::FORBIDDEN {
                "denied"
            } else {
                "failure"
            };
            write_tool_audit(&audit_ctx, &spec.id, result, code, None).await;
            match code {
                "invalid_tool_params" | "invalid_tool" => jsonrpc_err(
                    id,
                    ERR_INVALID_PARAMS,
                    sanitize_and_cap(&err.public_message()),
                ),
                "tool_forbidden" => jsonrpc_err(id, ERR_INVALID_PARAMS, "当前凭据无权调用该工具"),
                "tool_unavailable" => jsonrpc_ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": sanitize_and_cap(&err.public_message()) }],
                        "isError": true
                    }),
                ),
                _ if err.status() == StatusCode::FORBIDDEN => {
                    jsonrpc_err(id, ERR_INVALID_PARAMS, "当前凭据无权调用该工具")
                }
                _ => {
                    tracing::error!(tool_id = %spec.id, error = %err, "MCP 只读工具执行失败");
                    jsonrpc_err(id, ERR_INTERNAL, "内部错误")
                }
            }
        }
    }
}

async fn handle_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<SessionAuth>>,
    body: Bytes,
) -> Result<Response, AppError> {
    let session = match ext {
        Some(Extension(s)) => s,
        None => auth::authenticate(&state, &headers, &Method::POST).await?,
    };
    if body.len() > MAX_REQUEST_BYTES {
        return Ok((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "error": {
                    "code": "payload_too_large",
                    "message": "MCP 请求体超过 64 KiB 上限"
                }
            })),
        )
            .into_response());
    }
    let ip = client_ip(&headers);

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return Ok(jsonrpc_err(Value::Null, ERR_PARSE, "JSON 解析失败")),
    };
    let Some(obj) = payload.as_object() else {
        return Ok(jsonrpc_err(
            Value::Null,
            ERR_INVALID_REQUEST,
            "无效的 JSON-RPC 请求",
        ));
    };

    let has_id = obj.contains_key("id");
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    if has_id && !(id.is_string() || id.is_number() || id.is_null()) {
        return Ok(jsonrpc_err(
            Value::Null,
            ERR_INVALID_REQUEST,
            "无效的 JSON-RPC id",
        ));
    }
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Ok(jsonrpc_err(
            id,
            ERR_INVALID_REQUEST,
            "jsonrpc 版本必须为 2.0",
        ));
    }
    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return Ok(jsonrpc_err(
            id,
            ERR_INVALID_REQUEST,
            "缺少有效的 method 字段",
        ));
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    if matches!(
        method,
        "notifications/initialized" | "notifications/cancelled"
    ) {
        return Ok(if has_id {
            jsonrpc_ok(id, json!({}))
        } else {
            StatusCode::ACCEPTED.into_response()
        });
    }
    if !has_id {
        return Ok(if method.starts_with("notifications/") {
            StatusCode::ACCEPTED.into_response()
        } else {
            jsonrpc_err(Value::Null, ERR_INVALID_REQUEST, "请求缺少 id")
        });
    }

    match method {
        "initialize" => Ok(jsonrpc_ok(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "zaook",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )),
        "ping" => Ok(jsonrpc_ok(id, json!({}))),
        "tools/list" => {
            let access = build_scoped_access(&state, &headers, &session).await?;
            Ok(handle_tools_list(id, &access).await)
        }
        "tools/call" => {
            let access = build_scoped_access(&state, &headers, &session).await?;
            Ok(handle_tools_call(id, params, &state, &session, &access, &ip).await)
        }
        _ => Ok(jsonrpc_err(id, ERR_METHOD_NOT_FOUND, "不支持的 MCP 方法")),
    }
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, path::Path as FsPath};

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    use super::*;
    use crate::{
        auth::{hash_password, now_unix, sha256_hex},
        config::Config,
        db::Db,
        metrics::MetricsHub,
    };

    struct TestApp {
        root: std::path::PathBuf,
        state: AppState,
        addr: SocketAddr,
    }

    impl Drop for TestApp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl TestApp {
        async fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("zaook-mcp-{}", crate::auth::random_hex(12)));
            let mut resolved =
                Config::load_or_init(Some(&root.join("panel.toml")), Some(&root.join("data")))
                    .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            resolved.config.server.host = addr.ip().to_string();
            resolved.config.server.port = addr.port();

            let db = Db::open(FsPath::new(":memory:")).unwrap();
            let now = now_unix();
            let hash = hash_password("password123").unwrap();
            let admin_id = db
                .create_user_with_role("admin".into(), hash, "admin", now)
                .await
                .unwrap();
            db.create_session(
                admin_id,
                sha256_hex("admin-session"),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
            let state = AppState::new(resolved.config, resolved.config_path, db, MetricsHub::new())
                .await
                .unwrap();
            let router = crate::api_router(state.clone());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self { root, state, addr }
        }

        async fn send_raw(
            &self,
            method: &str,
            path: &str,
            headers: &[(&str, &str)],
            body: &str,
        ) -> (u16, String, String) {
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let mut extra = String::new();
            for (k, v) in headers {
                extra.push_str(&format!("{k}: {v}\r\n"));
            }
            let req = format!(
                "{method} /api/v1{path} HTTP/1.1\r\nHost: localhost\r\n{extra}\
                 Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.unwrap();
            let sep = raw.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
            let head = String::from_utf8_lossy(&raw[..sep]).to_string();
            let body_str = String::from_utf8_lossy(&raw[sep + 4..]).to_string();
            let status = head
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            (status, head, body_str)
        }

        async fn mcp_call(&self, auth_header: (&str, &str), payload: &Value) -> (u16, Value) {
            let (status, _, text) = self
                .send_raw("POST", "/mcp", &[auth_header], &payload.to_string())
                .await;
            let value = serde_json::from_str(&text).unwrap_or(Value::Null);
            (status, value)
        }

        async fn create_api_key(
            &self,
            name: &str,
            role: &str,
            scopes: &[&str],
            expires_at: Option<i64>,
        ) -> (i64, String) {
            let body = json!({
                "name": name,
                "role": role,
                "scopes": scopes,
                "expires_at": expires_at
            });
            let (status, _, text) = self
                .send_raw(
                    "POST",
                    "/api-keys",
                    &[("Authorization", "Bearer admin-session")],
                    &body.to_string(),
                )
                .await;
            assert_eq!(status, 200, "create_api_key failed: {text}");
            let parsed: Value = serde_json::from_str(&text).unwrap();
            let id = parsed["data"]["id"].as_i64().unwrap();
            let key = parsed["data"]["key"].as_str().unwrap().to_string();
            (id, key)
        }
    }

    #[tokio::test]
    async fn mcp_initialize_ping_notifications_and_method_not_allowed() {
        let app = TestApp::new().await;
        let (_id, key) = app.create_api_key("mcp-init", "viewer", &[], None).await;
        let bearer = format!("Bearer {key}");
        let auth = ("Authorization", bearer.as_str());

        let (status, head, _) = app.send_raw("GET", "/mcp", &[auth], "").await;
        assert_eq!(status, 405);
        assert!(head.to_ascii_lowercase().contains("allow: post"));

        let (status, body) = app
            .mcp_call(
                auth,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1.0" } }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 1);
        assert_eq!(body["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(
            body["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        assert_eq!(body["result"]["serverInfo"]["name"], "zaook");
        assert_eq!(
            body["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );

        let (status, _, text) = app
            .send_raw(
                "POST",
                "/mcp",
                &[auth],
                &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
            )
            .await;
        assert_eq!(status, 202);
        assert!(text.is_empty());

        let (status, body) = app
            .mcp_call(
                auth,
                &json!({ "jsonrpc": "2.0", "id": "p1", "method": "ping" }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(body["id"], "p1");
        assert_eq!(body["result"], json!({}));
    }

    #[tokio::test]
    async fn mcp_tools_list_and_call_with_schema_and_audit() {
        let app = TestApp::new().await;
        let (key_id, key) = app.create_api_key("mcp-viewer", "viewer", &[], None).await;
        let bearer = format!("Bearer {key}");
        let auth = ("Authorization", bearer.as_str());

        let (status, list) = app
            .mcp_call(
                auth,
                &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            )
            .await;
        assert_eq!(status, 200);
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"system.health.read"));
        assert!(names.contains(&"metrics.read"));
        assert!(names.contains(&"process.detail.read"));
        assert!(!names.contains(&"connections.list"));
        assert!(!names.contains(&"service.restart"));
        assert!(!names.contains(&"backup.create"));
        assert!(!names.contains(&"app.restart"));
        assert!(!names.contains(&"mail.send"));

        let proc_tool = tools
            .iter()
            .find(|t| t["name"] == "process.detail.read")
            .unwrap();
        assert_eq!(proc_tool["inputSchema"]["type"], "object");
        assert_eq!(
            proc_tool["inputSchema"]["properties"]["pid"]["type"],
            "integer"
        );
        assert_eq!(proc_tool["inputSchema"]["required"], json!(["pid"]));
        assert!(!list.to_string().contains(&key));

        // Call system.health.read
        let (status, res) = app
            .mcp_call(
                auth,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "system.health.read", "arguments": {} }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(res["result"]["isError"], false, "{res}");
        let text = res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!text.is_empty());
        assert!(!text.contains(&key));

        // Call process.detail.read with current PID
        let pid = std::process::id();
        let (status, res) = app
            .mcp_call(
                auth,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": { "name": "process.detail.read", "arguments": { "pid": pid } }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(res["result"]["isError"], false, "{res}");
        let text = res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(&pid.to_string()), "{text}");
        assert!(!text.contains(&key));

        // Missing pid -> -32602
        let (status, res) = app
            .mcp_call(
                auth,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": { "name": "process.detail.read", "arguments": {} }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(res["error"]["code"], ERR_INVALID_PARAMS);

        // Non-existent pid -> isError: true
        let (status, res) = app
            .mcp_call(
                auth,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 5,
                    "method": "tools/call",
                    "params": { "name": "process.detail.read", "arguments": { "pid": 999999999 } }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(res["result"]["isError"], true, "{res}");

        // Verify audit entries
        let (rows, total) = app
            .state
            .db
            .list_audit(1, 100, Some("mcp.tool.call".into()))
            .await
            .unwrap();
        assert!(total >= 4, "expected audit rows, got {total}");
        assert!(rows.iter().any(|r| {
            r.target == "system.health.read"
                && r.result == "success"
                && r.detail.contains(&format!("\"api_key_id\":{key_id}"))
        }));
        assert!(rows.iter().any(|r| {
            r.target == "process.detail.read"
                && r.result == "success"
                && r.detail.contains("\"user\":\"api-key:mcp-viewer\"")
        }));
        for row in &rows {
            assert!(!row.detail.contains(&key));
            assert!(!row.detail.contains("999999999"));
        }
    }

    #[tokio::test]
    async fn mcp_scope_filtering_x_api_key_and_non_tool_scope() {
        let app = TestApp::new().await;
        let (_id, scoped_key) = app
            .create_api_key("mcp-sys-only", "viewer", &["system.read"], None)
            .await;
        let bearer = format!("Bearer {scoped_key}");

        for auth in [
            ("Authorization", bearer.as_str()),
            ("X-API-Key", scoped_key.as_str()),
        ] {
            let (status, list) = app
                .mcp_call(
                    auth,
                    &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
                )
                .await;
            assert_eq!(status, 200);
            let names: Vec<&str> = list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, vec!["system.health.read"]);

            let (status, ok_call) = app
                .mcp_call(
                    auth,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": { "name": "system.health.read", "arguments": {} }
                    }),
                )
                .await;
            assert_eq!(status, 200);
            assert_eq!(ok_call["result"]["isError"], false, "{ok_call}");

            let (status, denied) = app
                .mcp_call(
                    auth,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "tools/call",
                        "params": { "name": "metrics.read", "arguments": {} }
                    }),
                )
                .await;
            assert_eq!(status, 200);
            assert_eq!(denied["error"]["code"], ERR_INVALID_PARAMS, "{denied}");
        }

        // Non-tool scope leaks no tools at all
        let (_id2, files_only) = app
            .create_api_key("mcp-files-only", "viewer", &["files.read"], None)
            .await;
        let x_key = ("X-API-Key", files_only.as_str());
        let (status, list) = app
            .mcp_call(
                x_key,
                &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 0);
        let (status, denied) = app
            .mcp_call(
                x_key,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "system.health.read", "arguments": {} }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(denied["error"]["code"], ERR_INVALID_PARAMS);
    }

    #[tokio::test]
    async fn mcp_rejects_unauth_revoked_expired_and_invalid_x_api_key() {
        let app = TestApp::new().await;

        let (status, _, _) = app
            .send_raw(
                "POST",
                "/mcp",
                &[],
                &json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string(),
            )
            .await;
        assert_eq!(status, 401);

        // Session token must NOT be accepted via X-API-Key
        let (status, _, _) = app
            .send_raw(
                "POST",
                "/mcp",
                &[("X-API-Key", "admin-session")],
                &json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string(),
            )
            .await;
        assert_eq!(status, 401);

        // Revoked key rejected
        let (rev_id, rev_key) = app.create_api_key("mcp-rev", "viewer", &[], None).await;
        let (status, _, _) = app
            .send_raw(
                "POST",
                &format!("/api-keys/{rev_id}/revoke"),
                &[("Authorization", "Bearer admin-session")],
                "{}",
            )
            .await;
        assert_eq!(status, 200);
        let (status, _) = app
            .mcp_call(
                ("X-API-Key", rev_key.as_str()),
                &json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }),
            )
            .await;
        assert_eq!(status, 401);

        // Expired key rejected
        let (exp_id, exp_key) = app
            .create_api_key("mcp-exp", "viewer", &[], Some(now_unix() + 3600))
            .await;
        app.state
            .db
            .with_conn(move |c| {
                c.execute(
                    "UPDATE api_keys SET expires_at = ?1 WHERE id = ?2",
                    rusqlite::params![now_unix() - 1, exp_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let (status, _) = app
            .mcp_call(
                ("Authorization", &format!("Bearer {exp_key}")),
                &json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }),
            )
            .await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn mcp_rejects_write_tools_excluded_tools_error_codes_and_oversized_body() {
        let app = TestApp::new().await;
        let (_id, key) = app.create_api_key("mcp-admin", "admin", &[], None).await;
        let bearer = format!("Bearer {key}");
        let auth = ("Authorization", bearer.as_str());

        for write_tool in ["service.restart", "backup.create", "app.restart"] {
            let (status, res) = app
                .mcp_call(
                    auth,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": { "name": write_tool, "arguments": { "password": "topsecret-value" } }
                    }),
                )
                .await;
            assert_eq!(status, 200);
            assert_eq!(res["error"]["code"], ERR_INVALID_PARAMS, "{res}");
            assert!(
                res["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("面板审批"),
                "{res}"
            );
        }

        // Excluded connections.list
        let (status, res) = app
            .mcp_call(
                auth,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "connections.list", "arguments": {} }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(res["error"]["code"], ERR_INVALID_PARAMS);

        // Unknown tool
        let (status, res) = app
            .mcp_call(
                auth,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": { "name": "does.not.exist", "arguments": {} }
                }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(res["error"]["code"], ERR_INVALID_PARAMS);

        // Unknown method
        let (status, res) = app
            .mcp_call(
                auth,
                &json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/list" }),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(res["error"]["code"], ERR_METHOD_NOT_FOUND);

        // Invalid JSON -> -32700
        let (status, _, text) = app.send_raw("POST", "/mcp", &[auth], "{not-json").await;
        assert_eq!(status, 200);
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["error"]["code"], ERR_PARSE);

        // Request body > 64 KiB -> 413
        let big = "a".repeat(MAX_REQUEST_BYTES + 128);
        let (status, _, _) = app.send_raw("POST", "/mcp", &[auth], &big).await;
        assert_eq!(status, 413);

        // Audit must never store sensitive argument values
        let (rows, _) = app
            .state
            .db
            .list_audit(1, 100, Some("mcp.tool.call".into()))
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|r| r.target == "service.restart" && r.result == "denied")
        );
        for row in &rows {
            assert!(!row.detail.contains("topsecret-value"));
            assert!(!row.detail.contains(&key));
        }
    }

    #[test]
    fn sanitize_and_cap_redacts_secrets_and_truncates_utf8_safely() {
        let secret = format!(
            "Bearer abcdef123456 password=hunter2 zk_{}",
            "0123456789abcdef".repeat(3)
        );
        let cleaned = sanitize_and_cap(&secret);
        assert!(!cleaned.contains("abcdef123456"));
        assert!(!cleaned.contains("hunter2"));
        assert!(!cleaned.contains("0123456789abcdef"));
        assert!(cleaned.contains("zk_***"));

        let long_utf8 = "中".repeat(MAX_RESPONSE_TEXT_BYTES);
        let capped = sanitize_and_cap(&long_utf8);
        assert!(capped.len() <= MAX_RESPONSE_TEXT_BYTES);
        assert!(capped.ends_with('…'));
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
    }
}
