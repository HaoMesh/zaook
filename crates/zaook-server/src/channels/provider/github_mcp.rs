//! Fixed GitHub read-only endpoint. Support discovery only; no tools/call or server-initiated requests.
use std::io::{BufRead, BufReader, Read};

use super::{AppError, Config, Value, agent, authorization, json};
use crate::channels::mcp;

const URL: &str = "https://api.githubcopilot.com/mcp/readonly";
const VERSION: &str = "2025-11-25";
const MAX: u64 = 256 * 1024;

fn invalid() -> AppError {
    AppError::api(
        axum::http::StatusCode::BAD_GATEWAY,
        "github_mcp_unavailable",
        "未能读取 GitHub MCP 只读目录，请检查账号授权、网络和服务协议版本。",
    )
}

fn rpc(raw: &str, id: i64) -> Result<Value, AppError> {
    let value: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
    if value["jsonrpc"] != "2.0"
        || value["id"] != id
        || !value["result"].is_object()
        || value.get("error").is_some()
        || value.get("method").is_some()
    {
        return Err(invalid());
    }
    Ok(value)
}

fn read_message(body: impl Read, format: &str, id: i64) -> Result<Value, AppError> {
    let mut reader = BufReader::new(body.take(MAX + 1));
    let mut data = String::new();
    match format.split(';').next().map(str::trim) {
        Some("application/json") => {
            reader.read_to_string(&mut data).map_err(|_| invalid())?;
            if data.len() as u64 > MAX {
                return Err(invalid());
            }
            rpc(&data, id)
        }
        Some("text/event-stream") => {
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).map_err(|_| invalid())? == 0 {
                    return Err(invalid());
                }
                let line = line.trim_end_matches(['\r', '\n']);
                if let Some(text) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(text.trim_start());
                } else if line.is_empty() && !data.is_empty() {
                    return rpc(&data, id);
                }
            }
        }
        _ => Err(invalid()),
    }
}

fn message(mut reply: ureq::http::Response<ureq::Body>, id: i64) -> Result<Value, AppError> {
    if reply.status().as_u16() != 200 {
        return Err(invalid());
    }
    let format = reply
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(invalid)?
        .to_owned();
    read_message(reply.body_mut().as_reader(), &format, id)
}

pub(super) fn fetch(config: Config) -> Result<Value, AppError> {
    config.validate()?;
    let Config::Github { token } = config else {
        return Err(invalid());
    };
    let client = agent();
    let auth = authorization(&token)?;
    let request = |version: &str, session: Option<&ureq::http::HeaderValue>| {
        let mut post = client
            .post(URL)
            .header("Authorization", auth.clone())
            .header("User-Agent", "zaook")
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", version)
            .header("X-MCP-Readonly", "true");
        if let Some(id) = session {
            post = post.header("MCP-Session-Id", id.clone());
        }
        post
    };
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"zaook","version":env!("CARGO_PKG_VERSION")}}});
    let first = request(VERSION, None)
        .send(init.to_string().as_str())
        .map_err(|_| invalid())?;
    let mut session = first.headers().get("mcp-session-id").cloned();
    if let Some(id) = session.as_mut() {
        if id.is_empty() || id.len() > 512 || !id.as_bytes().iter().all(u8::is_ascii_graphic) {
            return Err(invalid());
        }
        id.set_sensitive(true);
    }
    let hello = message(first, 1)?;
    let version = hello["result"]["protocolVersion"]
        .as_str()
        .ok_or_else(invalid)?;
    if !matches!(version, VERSION | "2025-06-18" | "2025-03-26")
        || !hello["result"]["capabilities"]["tools"].is_object()
    {
        return Err(invalid());
    }
    let reply = request(version, session.as_ref())
        .send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .map_err(|_| invalid())?;
    if reply.status().as_u16() != 202 {
        return Err(invalid());
    }
    let reply = request(version, session.as_ref())
        .send(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
        .map_err(|_| invalid())?;
    let data = message(reply, 2)?.to_string();
    if data.contains(&token)
        || session
            .as_ref()
            .and_then(|s| s.to_str().ok())
            .is_some_and(|s| data.contains(s))
    {
        return Err(invalid());
    }
    Ok(json!(mcp::import(&data).map_err(|_| invalid())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_discovery_requires_the_exact_rpc_response() {
        let raw = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#;
        let sse = format!(": keepalive\r\nid: 1\r\ndata:\r\n\r\nevent: message\ndata: {raw}\n\n");
        for (bytes, content_type) in [
            (raw.as_bytes(), "application/json; charset=utf-8"),
            (sse.as_bytes(), "text/event-stream"),
        ] {
            assert_eq!(
                read_message(bytes, content_type, 2).unwrap()["result"]["tools"],
                json!([])
            );
            assert!(read_message(bytes, content_type, 1).is_err());
        }
        assert!(
            read_message(
                format!("{}{}", " ".repeat(MAX as usize), raw).as_bytes(),
                "application/json",
                2
            )
            .is_err()
        );
        assert!(
            rpc(
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","result":{}}"#,
                2
            )
            .is_err()
        );
        assert!(rpc(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601}}"#, 2).is_err());
    }
}
