//! 容器日志快照、下载与 WebSocket 实时日志流。

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use rust_i18n::t;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::mpsc;

use super::*;
use crate::error::AppError;

pub(super) const MAX_LOG_LINE_BYTES: usize = 8192;

pub(super) fn parse_tail(raw: Option<&str>, default: u32, min: u32) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(default)
        .clamp(min, 2000)
}

fn strip_eol(mut line: &str) -> &str {
    if let Some(stripped) = line.strip_suffix('\n') {
        line = stripped;
    }
    line.trim_end_matches('\r')
}

fn split_log_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut parts: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        parts.pop();
    }
    parts.into_iter().map(strip_eol).collect()
}

pub(super) fn truncate_log_line(line: &str) -> String {
    if line.len() <= MAX_LOG_LINE_BYTES {
        return line.to_string();
    }
    let mut end = MAX_LOG_LINE_BYTES;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

pub(super) fn process_log_lines(text: &str, max_lines: usize) -> Vec<String> {
    let mut lines = split_log_lines(text);
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
    }
    lines.into_iter().map(truncate_log_line).collect()
}

async fn read_logs(bin: &OsStr, id: &str, tail: u32) -> Result<Vec<String>, AppError> {
    check_id(id)?;
    let out = run(
        command_with(bin, &["logs", "--tail", &tail.to_string(), id]),
        QUERY,
        Failure::Command,
    )
    .await?;
    Ok(process_log_lines(&out.merged(), tail as usize))
}

pub(super) async fn snapshot(
    _access: DockerAccess,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Reply {
    let tail = parse_tail(query.get("tail").map(String::as_str), 200, 1);
    let lines = read_logs(&binary(), &id, tail).await?;
    ok(json!({"container": id, "tail": tail, "lines": lines}))
}

pub(super) fn download_tail(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(2000)
        .clamp(1, 5000) as u32
}

pub(super) fn log_filename(name: &str, id: &str) -> String {
    let mut safe: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    if safe.is_empty() {
        safe = short_id(id);
    }
    safe.push_str("-logs.txt");
    safe
}

pub(super) async fn download_logs(bin: &OsStr, id: &str, tail: u32) -> Result<Response, AppError> {
    let lines = read_logs(bin, id, tail).await?;
    // 日志已成功读取；即使容器随后被删除，仍可用短 ID 下载。
    let name = run(
        command_with(bin, &["inspect", "-f", "{{.Name}}", id]),
        QUERY,
        Failure::Command,
    )
    .await
    .map(|out| out.stdout)
    .unwrap_or_default();
    let filename = log_filename(&name, id);
    let disposition = format!("attachment; filename=\"{filename}\"");
    Ok((
        [(header::CONTENT_DISPOSITION, disposition)],
        lines.join("\n"),
    )
        .into_response())
}

pub(super) async fn download(
    _access: DockerAccess,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let tail = download_tail(query.get("tail").map(String::as_str));
    download_logs(&binary(), &id, tail).await
}

pub(super) async fn websocket(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let headers = crate::api::ws_auth_headers(&query, headers);
    let auth = crate::api::authenticate_ws(&state, &query, headers.clone(), "docker.read").await?;
    if !crate::resource_scope::is_resource_allowed(
        &state.db,
        auth.user_id,
        &auth.role,
        "docker",
        &id,
        "read",
    )
    .await?
    {
        return Err(crate::resource_scope::forbidden());
    }
    check_id(&id)?;
    // tail=0 streams only new lines (used when the UI already loaded a snapshot).
    let tail = parse_tail(query.get("tail").map(String::as_str), 100, 0);
    let monitor = crate::api::WsSessionMonitor::new(&state, headers);
    Ok(ws.on_upgrade(move |socket| handle_logs_socket(socket, id, tail, monitor)))
}

async fn send_json(socket: &mut WebSocket, value: &Value) -> bool {
    match serde_json::to_string(value) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => true,
    }
}

async fn close_with_error(
    socket: &mut WebSocket,
    id: &str,
    code: &str,
    message: String,
    reason: &str,
) {
    let _ = send_json(socket, &json!({"error": code, "message": message})).await;
    tracing::debug!(container = %id, reason, "docker logs stream closed");
    let _ = socket.send(Message::Close(None)).await;
}

async fn send_line(socket: &mut WebSocket, stream: Option<&'static str>, line: String) -> bool {
    match stream {
        Some(stream) => send_json(socket, &json!({"line": line, "stream": stream})).await,
        None => send_json(socket, &json!({"line": line})).await,
    }
}

async fn flush_stderr(socket: &mut WebSocket, pending: &mut Vec<String>) -> bool {
    for line in pending.drain(..) {
        if !send_json(socket, &json!({"line": line, "stream": "stderr"})).await {
            return false;
        }
    }
    true
}

async fn read_stream<R: AsyncRead + Unpin>(
    reader: R,
    stream: Option<&'static str>,
    tx: mpsc::Sender<(Option<&'static str>, String)>,
) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => break,
            Ok(_) => {
                while buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                    buf.pop();
                }
                let text = String::from_utf8_lossy(&buf);
                let line = truncate_log_line(&text);
                if tx.send((stream, line)).await.is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

async fn handle_logs_socket(
    mut socket: WebSocket,
    id: String,
    tail: u32,
    mut monitor: crate::api::WsSessionMonitor,
) {
    if let Err(missing) = probe().await {
        close_with_error(
            &mut socket,
            &id,
            "docker_unavailable",
            unavailable_message(missing),
            "docker_unavailable",
        )
        .await;
        return;
    }

    let tail_s = tail.to_string();
    let mut child = match spawn(command(&[
        "logs",
        "-f",
        "--tail",
        tail_s.as_str(),
        id.as_str(),
    ])) {
        Ok(child) => child,
        Err(err) => {
            let code = if err.code() == "docker_unavailable" {
                "docker_unavailable"
            } else {
                "docker_command_failed"
            };
            close_with_error(&mut socket, &id, code, error_message(&err), "spawn_failed").await;
            return;
        }
    };

    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill().await;
        close_with_error(
            &mut socket,
            &id,
            "docker_command_failed",
            t!("docker.docker_unavailable").to_string(),
            "pipe_failed",
        )
        .await;
        return;
    };

    let (tx, mut rx) = mpsc::channel::<(Option<&'static str>, String)>(256);
    let out_task = tokio::spawn(read_stream(stdout, None, tx.clone()));
    let err_task = tokio::spawn(read_stream(stderr, Some("stderr"), tx.clone()));
    drop(tx);

    let mut exit_failed: Option<bool> = None;
    let mut exited = false;
    let mut stdout_seen = false;
    let mut stderr_live = false;
    let mut pending_stderr: Vec<String> = Vec::new();
    let mut pending_bytes = 0usize;
    let mut stderr_buf = String::new();
    let grace = tokio::time::sleep(Duration::from_millis(200));
    tokio::pin!(grace);

    let close_reason = loop {
        tokio::select! {
            maybe = rx.recv() => {
                match maybe {
                    Some((stream, line)) => {
                        if stream == Some("stderr") {
                            if stderr_buf.len() < 4096 {
                                if !stderr_buf.is_empty() {
                                    stderr_buf.push('\n');
                                }
                                stderr_buf.push_str(&line);
                            }
                            if stderr_live {
                                if !send_line(&mut socket, Some("stderr"), line).await {
                                    break "send_failed";
                                }
                            } else {
                                pending_bytes += line.len();
                                pending_stderr.push(line);
                                if pending_stderr.len() >= 64 || pending_bytes >= 16 * 1024 {
                                    if !flush_stderr(&mut socket, &mut pending_stderr).await {
                                        break "send_failed";
                                    }
                                    pending_bytes = 0;
                                    stderr_live = true;
                                }
                            }
                        } else {
                            stdout_seen = true;
                            if !stderr_live {
                                if !flush_stderr(&mut socket, &mut pending_stderr).await {
                                    break "send_failed";
                                }
                                pending_bytes = 0;
                                stderr_live = true;
                            }
                            if !send_line(&mut socket, None, line).await {
                                break "send_failed";
                            }
                        }
                    }
                    None => {
                        break if exit_failed == Some(true) {
                            "process_failed"
                        } else {
                            "stream_end"
                        };
                    }
                }
            }
            _ = &mut grace, if !stderr_live => {
                if !flush_stderr(&mut socket, &mut pending_stderr).await {
                    break "send_failed";
                }
                pending_bytes = 0;
                stderr_live = true;
            }
            status = child.wait(), if !exited => {
                exited = true;
                exit_failed = Some(match status {
                    Ok(status) => !status.success(),
                    Err(_) => true,
                });
            }
            invalidated = monitor.wait_invalidated() => {
                if invalidated {
                    break "session_invalid";
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Close(_))) => break "client_close",
                    None => break "client_disconnect",
                    Some(Err(_)) => break "client_error",
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break "send_failed";
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    out_task.abort();
    err_task.abort();
    if !exited {
        let _ = child.kill().await;
        if let Ok(status) = child.wait().await {
            exit_failed = Some(!status.success());
        }
    }

    if matches!(close_reason, "process_failed" | "stream_end") {
        if exit_failed == Some(true) && !stdout_seen && !stderr_live {
            // 容器不存在等 CLI 立即失败的情况：只发送一帧错误后关闭。
            pending_stderr.clear();
            let detail = clean(&stderr_buf);
            let message = t!("docker.docker_command_failed", detail = detail).to_string();
            let _ = send_json(
                &mut socket,
                &json!({"error": "docker_command_failed", "message": message}),
            )
            .await;
        } else {
            if !pending_stderr.is_empty() {
                let _ = flush_stderr(&mut socket, &mut pending_stderr).await;
            }
            if exit_failed == Some(true) {
                let detail = clean(&stderr_buf);
                let message = t!("docker.docker_command_failed", detail = detail).to_string();
                let _ = send_json(
                    &mut socket,
                    &json!({"error": "docker_command_failed", "message": message}),
                )
                .await;
            }
        }
    }

    tracing::debug!(container = %id, reason = close_reason, "docker logs stream closed");
    if close_reason != "send_failed" {
        let _ = socket.send(Message::Close(None)).await;
    }
}
