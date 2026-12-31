//! Docker CLI 执行层。只有固定的子命令和已校验的参数可进入命令行。
mod compose;
mod logs;
mod resources;
#[cfg(test)]
mod tests;

use std::{
    ffi::{OsStr, OsString},
    io,
    process::Stdio,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
    routing::{get, post},
};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    time::timeout,
};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    audit::sanitize_text,
    error::AppError,
};

pub(crate) fn routes() -> Router<AppState> {
    // UTF-8 文本经 JSON 转义后最多膨胀六倍，另留路径等字段空间。
    let limit = DefaultBodyLimit::max(4 * 1024 * 1024);
    Router::new()
        .route("/docker/summary", get(resources::summary))
        .route("/docker/containers", get(resources::containers))
        .route(
            "/docker/containers/{id}/action",
            post(resources::container_action),
        )
        .route(
            "/docker/containers/{id}/remove",
            post(resources::remove_container),
        )
        .route("/docker/containers/{id}/logs", get(logs::snapshot))
        .route("/docker/containers/{id}/logs/download", get(logs::download))
        .route("/ws/docker/logs/{id}", get(logs::websocket))
        .route("/docker/images", get(resources::images))
        .route("/docker/images/pull", post(resources::pull_image))
        .route("/docker/images/{id}/remove", post(resources::remove_image))
        .route("/docker/networks", get(resources::networks))
        .route(
            "/docker/networks/{id}/remove",
            post(resources::remove_network),
        )
        .route("/docker/volumes", get(resources::volumes))
        .route(
            "/docker/volumes/{name}/remove",
            post(resources::remove_volume),
        )
        .route("/docker/volumes/prune", post(resources::volume_prune))
        .route("/docker/prune", post(resources::prune))
        .route("/docker/compose", get(compose::list))
        .route("/docker/compose/create", post(compose::create).layer(limit))
        .route(
            "/docker/compose/file",
            get(compose::file).put(compose::save).layer(limit),
        )
        .route("/docker/compose/diff", post(compose::diff).layer(limit))
        .route("/docker/compose/rollback", post(compose::rollback))
        .route("/docker/compose/backups", get(compose::backups))
        .route("/docker/compose/{project}/action", post(compose::action))
}

type Payload<T> = Result<Json<T>, JsonRejection>;
type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

#[derive(Serialize)]
struct Items<T> {
    items: Vec<T>,
}

fn ok<T>(data: T) -> Reply<T> {
    Ok(Json(ApiResponse { data }))
}

#[derive(Deserialize)]
struct Action {
    action: String,
    #[serde(default)]
    confirm: bool,
}

fn error(status: StatusCode, code: &'static str) -> AppError {
    let key = format!("docker.{code}");
    AppError::api(status, code, t!(key.as_str()).to_string())
}

fn bad(code: &'static str) -> AppError {
    error(StatusCode::BAD_REQUEST, code)
}

fn check_id(id: &str) -> Result<(), AppError> {
    if id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        Ok(())
    } else {
        Err(bad("docker_invalid_id"))
    }
}

fn confirm(confirmed: bool) -> Result<(), AppError> {
    if !confirmed {
        return Err(error(StatusCode::CONFLICT, "confirm_required"));
    }
    Ok(())
}

const QUERY: Duration = Duration::from_secs(10);
const ACTION: Duration = Duration::from_secs(120);
const JSON: &str = "{{json .}}";

pub(crate) fn binary() -> OsString {
    std::env::var_os("DOCKER_BIN")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "docker".into())
}

fn command_with(bin: &OsStr, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    cmd
}

fn command(args: &[&str]) -> Command {
    command_with(&binary(), args)
}

fn unavailable_message(missing: bool) -> String {
    if missing {
        t!("docker.missing").to_string()
    } else {
        t!("docker.docker_unavailable").to_string()
    }
}

fn unavailable(missing: bool) -> AppError {
    AppError::api(
        StatusCode::SERVICE_UNAVAILABLE,
        "docker_unavailable",
        unavailable_message(missing),
    )
}

pub(super) fn error_message(err: &AppError) -> String {
    match err {
        AppError::Api { message, .. } => message.clone(),
        _ => t!("docker.docker_unavailable").to_string(),
    }
}

pub(super) fn short_id(id: &str) -> String {
    let raw = id.strip_prefix("sha256:").unwrap_or(id);
    raw.chars().take(12).collect()
}

fn spawn(mut cmd: Command) -> Result<Child, AppError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| unavailable(e.kind() == io::ErrorKind::NotFound))
}

fn clean(text: &str) -> String {
    sanitize_text(text.trim()).chars().take(2000).collect()
}

#[derive(Clone, Copy)]
enum Failure {
    Command,
    ImageRemove,
    Validate,
}

impl Failure {
    fn error(self, stderr: &str) -> AppError {
        let detail = clean(stderr);
        let message = match self {
            Self::Command => t!("docker.docker_command_failed", detail = detail),
            Self::ImageRemove => t!("docker.image_remove_failed", detail = detail),
            Self::Validate => t!("docker.compose_validate_failed", detail = detail),
        };
        if matches!(self, Self::Validate) {
            AppError::api(
                StatusCode::BAD_REQUEST,
                "compose_validate_failed",
                message.to_string(),
            )
        } else {
            AppError::api(
                StatusCode::CONFLICT,
                "docker_command_failed",
                message.to_string(),
            )
        }
    }
}

#[derive(Debug)]
struct Output {
    stdout: String,
    stderr: String,
}

impl Output {
    fn message(&self) -> String {
        clean(&format!("{}\n{}", self.stdout.trim(), self.stderr.trim()))
    }

    fn merged(mut self) -> String {
        if self.stdout.is_empty() {
            return self.stderr;
        }
        if !self.stderr.is_empty() {
            if !self.stdout.ends_with('\n') {
                self.stdout.push('\n');
            }
            self.stdout.push_str(&self.stderr);
        }
        self.stdout
    }
}

// 动作输出只用于短消息；超出保留量仍排空管道，不让 CLI 阻塞。
async fn capture(
    mut reader: impl AsyncReadExt + Unpin,
    bytes: &mut Vec<u8>,
    limit: u64,
) -> io::Result<()> {
    (&mut reader).take(limit).read_to_end(bytes).await?;
    tokio::io::copy(&mut reader, &mut tokio::io::sink()).await?;
    Ok(())
}

async fn run(cmd: Command, duration: Duration, failure: Failure) -> Result<Output, AppError> {
    let mut child = spawn(cmd)?;
    let out = child.stdout.take().expect("piped stdout");
    let err = child.stderr.take().expect("piped stderr");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let limit = if duration >= ACTION {
        64 * 1024
    } else {
        u64::MAX
    };
    let result = timeout(duration, async {
        tokio::try_join!(
            child.wait(),
            capture(out, &mut stdout, limit),
            capture(err, &mut stderr, limit)
        )
    })
    .await;
    let stderr = String::from_utf8_lossy(&stderr);
    match result {
        Ok(Ok((status, _, _))) if status.success() => Ok(Output {
            stdout: String::from_utf8(stdout)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
            stderr: stderr.into_owned(),
        }),
        Ok(Ok(_)) => Err(failure.error(&stderr)),
        other => {
            let _ = child.kill().await;
            let reason = match other {
                Ok(Err(e)) => e.to_string(),
                _ => t!("docker.timeout").to_string(),
            };
            Err(failure.error(&format!("{reason} {stderr}")))
        }
    }
}

async fn query(args: &[&str]) -> Result<String, AppError> {
    Ok(run(command(args), QUERY, Failure::Command).await?.stdout)
}

/// Probes the daemon; `Err(true)` means the CLI itself is missing.
async fn probe() -> Result<(), bool> {
    match query(&["version", "--format", "{{.Server.Version}}"]).await {
        Ok(v) if !v.trim().is_empty() => Ok(()),
        Err(e) if e.code() == "docker_unavailable" => Err(true),
        _ => Err(false),
    }
}

async fn available() -> Result<(), AppError> {
    probe().await.map_err(unavailable)
}

fn container_not_running() -> AppError {
    AppError::api(
        StatusCode::CONFLICT,
        "container_not_running",
        t!("terminal.container_not_running").to_string(),
    )
}

/// Same resource identifiers as the Docker page, without commands or paths.
pub(crate) async fn inventory(
    allowed: Option<&[String]>,
) -> Result<Vec<(String, String, String)>, AppError> {
    Ok(resources::containers_list()
        .await?
        .into_iter()
        .filter(|item| {
            allowed.is_none_or(|ids| {
                ids.iter().any(|key| {
                    key == "*" || key == &item.id || key == &item.short_id || key == &item.name
                })
            })
        })
        .map(|item| (item.short_id, item.name, item.state))
        .collect())
}

pub(crate) async fn check_terminal(id: &str) -> Result<(), AppError> {
    check_id(id)?;
    available().await?;
    match query(&["inspect", "-f", "{{.State.Running}}", id]).await {
        Ok(running) if running.trim() == "true" => Ok(()),
        Ok(_) => Err(container_not_running()),
        Err(err) if err.code() == "docker_unavailable" => Err(err),
        Err(_) => Err(container_not_running()),
    }
}

/// 先校验登录和 Cookie CSRF，再探测 Docker；summary 和 WS 有各自的降级响应。
struct DockerAccess(FileAccess);

impl FromRequestParts<AppState> for DockerAccess {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let access = FileAccess::from_request_parts(parts, state).await?;
        available().await?;
        Ok(Self(access))
    }
}

impl DockerAccess {
    // 客户端断开也要完成已发起的写操作和审计。detail 只由调用者显式构造，不记录输出。
    async fn change(
        self,
        action: String,
        target: String,
        detail: Value,
        job: impl Future<Output = Result<Value, AppError>> + Send + 'static,
    ) -> Reply {
        tokio::spawn(async move {
            let started = Instant::now();
            let result = job.await;
            ok(self
                .0
                .audited(&action, &target, detail, started, result)
                .await?)
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
    }
}
