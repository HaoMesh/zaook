mod api;
mod apps;
mod audit;
mod auth;
mod backup;
mod certificate;
mod config;
mod database;
mod db;
mod diskscan;
mod docker;
mod error;
mod files;
mod firewall;
mod mail;
mod metrics;
mod modules;
mod network;
mod notify;
mod ops;
mod ssh;
mod syslog;
mod tasks;
mod terminal;
mod website;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

use axum::{
    Router,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use clap::{Parser, Subcommand};
use rust_embed::RustEmbed;
use rust_i18n::t;
use serde_json::json;
use sha2::{Digest, Sha256};
use tower_http::{
    compression::CompressionLayer,
    cors::{AllowOrigin, CorsLayer},
    trace::TraceLayer,
};
use tracing::info;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::{
    api::AppState,
    audit::write_audit,
    auth::{hash_password_async, validate_password},
    config::{Config, LoggingConfig, ensure_dir},
    db::Db,
    error::AppError,
};

rust_i18n::i18n!("locales", fallback = "zh-CN");

#[derive(RustEmbed)]
#[folder = "dist/"]
struct WebAssets;

#[derive(Parser, Debug)]
#[command(
    name = "zaook-server",
    version,
    about = "zaook 单机服务器运维面板服务端"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// 配置文件路径（默认：开发模式 ./.zaook-dev/config.toml，发布版 /etc/zaook/config.toml）
    #[arg(long, env = "ZAOOK_CONFIG", value_name = "PATH", global = true)]
    config: Option<PathBuf>,

    /// 数据目录：把 config.toml、zaook.db、logs/ 统一放到该目录下
    #[arg(long, env = "ZAOOK_DATA_DIR", value_name = "DIR", global = true)]
    data_dir: Option<PathBuf>,

    /// 监听地址（覆盖配置文件 server.host）
    #[arg(long, env = "ZAOOK_HOST", value_name = "HOST", global = true)]
    host: Option<String>,

    /// 监听端口（覆盖配置文件 server.port）
    #[arg(long, env = "ZAOOK_PORT", value_name = "PORT", global = true)]
    port: Option<u16>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 在线备份数据库和配置文件
    Backup {
        /// 不存在或为空的备份目录
        #[arg(long, value_name = "DIR")]
        output: PathBuf,
    },
    /// 从备份恢复数据（请先停止面板服务）
    Restore {
        /// 包含 manifest.json 的备份目录
        #[arg(long, value_name = "DIR")]
        from: PathBuf,
        /// 确认覆盖现有数据
        #[arg(long)]
        yes: bool,
        /// 同时恢复备份中的配置文件
        #[arg(long)]
        restore_config: bool,
    },
    /// 检查配置、数据库完整性、目录权限及监听端口
    Check,
    /// 重置指定用户密码并清除其全部登录会话
    ResetPassword {
        /// 要重置的用户名
        #[arg(long, value_name = "NAME")]
        username: String,
        /// 新密码（至少 8 位）
        #[arg(long, value_name = "PASSWORD")]
        password: String,
    },
}

/// Initializes stdout + rolling daily file logging. The returned guard must
/// stay alive for the process lifetime so buffered file lines are flushed.
fn init_logging(
    logging: &LoggingConfig,
) -> Result<tracing_appender::non_blocking::WorkerGuard, AppError> {
    use tracing_appender::rolling::{Builder, Rotation};

    ensure_dir(&logging.dir, 0o750)?;
    let file_appender = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix("zaook.log")
        .max_log_files(logging.max_files)
        .build(&logging.dir)
        .map_err(|e| AppError::Internal(format!("初始化日志失败：{e}")))?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        let lvl = logging.level.to_ascii_lowercase();
        tracing_subscriber::EnvFilter::new(format!("zaook_server={lvl},tower_http={lvl}"))
    });

    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stdout)
                .with_ansi(true),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(non_blocking)
                .with_ansi(false),
        )
        .init();

    Ok(guard)
}

#[tokio::main]
async fn main() {
    rust_i18n::set_locale("zh-CN");

    let cli = Cli::try_parse().unwrap_or_else(|err| {
        if !err.use_stderr() {
            err.exit();
        }
        let reason = match err.kind() {
            clap::error::ErrorKind::MissingRequiredArgument => "缺少必填参数",
            _ => "命令行参数错误",
        };
        eprintln!("{reason}：\n{err}");
        std::process::exit(1);
    });

    let failure = match &cli.command {
        Some(Commands::Backup { .. }) => "备份失败",
        Some(Commands::Restore { .. }) => "恢复失败",
        Some(Commands::Check) => "[fail] 自检失败",
        _ => "zaook-server failed",
    };
    if let Err(err) = run(cli).await {
        eprintln!("{failure}: {err}");
        std::process::exit(1);
    }
}

async fn reset_password_command(db: &Db, username: &str, password: &str) -> Result<(), AppError> {
    let username = username.trim();
    validate_password(password)?;
    let user = db.find_user_by_username(username).await?.ok_or_else(|| {
        AppError::api(
            StatusCode::NOT_FOUND,
            "user_not_found",
            t!("errors.user_not_found").to_string(),
        )
    })?;
    let hash = hash_password_async(password.to_string()).await?;
    db.update_password(user.id, hash).await?;
    let revoked = db.delete_user_sessions(user.id).await? as u64;
    let _ = write_audit(
        db,
        "cli",
        "127.0.0.1",
        "password.reset",
        username,
        "success",
        &json!({ "revoked_sessions": revoked }),
        0,
    )
    .await?;
    println!(
        "{}",
        t!(
            "server.reset_password_ok",
            username = username,
            revoked = revoked
        )
    );
    Ok(())
}

async fn run(cli: Cli) -> Result<(), AppError> {
    let mut resolved = match &cli.command {
        Some(Commands::Restore { yes: false, .. }) => {
            return Err(AppError::Validation(
                "恢复会覆盖现有数据，请加 --yes 确认".into(),
            ));
        }
        Some(Commands::Backup { .. } | Commands::Restore { .. } | Commands::Check) => {
            Config::load_readonly(cli.config.as_deref(), cli.data_dir.as_deref())?
        }
        _ => Config::load_or_init(cli.config.as_deref(), cli.data_dir.as_deref())?,
    };
    let cfg = &mut resolved.config;

    // Environment override for local dev scripts: ZAOOK_ADDR=host:port.
    if cli.host.is_none()
        && cli.port.is_none()
        && let Ok(addr) = std::env::var("ZAOOK_ADDR")
        && let Some((host, port)) = addr.rsplit_once(':')
        && let Ok(port) = port.parse::<u16>()
    {
        cfg.server.host = host.to_string();
        cfg.server.port = port;
    }
    if let Some(host) = cli.host {
        cfg.server.host = host;
    }
    if let Some(port) = cli.port {
        cfg.server.port = port;
    }
    cfg.validate()?;

    match cli.command {
        Some(Commands::Backup { output }) => {
            let size = backup::backup(&resolved, &output)?;
            println!(
                "备份成功：{}，数据库 {size} 字节，面板版本 {}",
                output.display(),
                env!("CARGO_PKG_VERSION")
            );
            return Ok(());
        }
        Some(Commands::Restore {
            from,
            restore_config,
            ..
        }) => {
            let summary = backup::restore(&resolved, &from, restore_config).await?;
            println!(
                "恢复成功：{}，面板版本 {}，原数据库备份：{}，配置{}，原配置备份：{}",
                from.display(),
                summary.panel_version,
                summary
                    .pre_restore_backup
                    .as_deref()
                    .map_or_else(|| "无".into(), |p| p.display().to_string()),
                if summary.config_restored {
                    "已恢复"
                } else {
                    "未改动"
                },
                summary
                    .pre_restore_config
                    .as_deref()
                    .map_or_else(|| "无".into(), |p| p.display().to_string()),
            );
            return Ok(());
        }
        Some(Commands::Check) => return backup::check(&resolved).await,
        Some(Commands::ResetPassword { username, password }) => {
            let db = Db::open_async(cfg.storage.db_path.clone()).await?;
            return reset_password_command(&db, &username, &password).await;
        }
        None => {}
    }

    let cfg = resolved.config;
    let db = Db::open_async(cfg.storage.db_path.clone()).await?;
    let _log_guard = init_logging(&cfg.logging)?;

    info!(
        version = env!("CARGO_PKG_VERSION"),
        config_path = %resolved.config_path.display(),
        created_default_config = resolved.using_defaults,
        "zaook-server booting"
    );

    let journal = db.journal_mode().await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to read sqlite journal_mode during startup");
        "unknown".to_string()
    });
    info!(db_path = %cfg.storage.db_path.display(), journal_mode = %journal, "database ready");

    let bind_host = cfg.server.host.clone();
    let bind_port = cfg.server.port;

    let mut cors = CorsLayer::new()
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::ACCEPT,
            HeaderName::from_static("x-csrf-token"),
        ]);
    if !cfg.security.cors_origins.is_empty() {
        let origins: Vec<HeaderValue> = cfg
            .security
            .cors_origins
            .iter()
            .filter_map(|origin| HeaderValue::from_str(origin).ok())
            .collect();
        if !origins.is_empty() {
            cors = cors
                .allow_origin(AllowOrigin::list(origins))
                .allow_credentials(true);
        }
    }

    let metrics_hub = metrics::MetricsHub::new();
    let state = AppState::new(cfg, resolved.config_path, db, metrics_hub).await?;
    state.supervisor.sync_monitor(
        state.modules.is_enabled("monitor"),
        state.metrics.clone(),
        state.db.clone(),
    );
    let app = api_router(state)
        .fallback(static_handler)
        .layer(CompressionLayer::new())
        .layer(cors)
        .layer(TraceLayer::new_for_http());

    let listener = tokio::net::TcpListener::bind((bind_host.as_str(), bind_port))
        .await
        .map_err(|e| AppError::Config(format!("bind {bind_host}:{bind_port} failed: {e}")))?;
    let local_addr: SocketAddr = listener.local_addr()?;

    info!("{}", t!("server.starting", addr = local_addr.to_string()));
    axum::serve(listener, app).await?;
    Ok(())
}

fn api_router(state: AppState) -> Router {
    let api_routes = Router::new()
        .route("/health", get(api::health))
        .route("/auth/status", get(api::auth_status))
        .route("/auth/login", post(api::login))
        .route("/auth/logout", post(api::logout))
        .route("/auth/password", post(api::change_password))
        .route("/auth/totp/setup", post(api::totp_setup))
        .route("/auth/totp/enable", post(api::totp_enable))
        .route("/auth/totp/disable", post(api::totp_disable))
        .route("/users", get(api::list_users).post(api::create_user))
        .route(
            "/users/{id}",
            put(api::update_user).delete(api::delete_user),
        )
        .route("/users/{id}/password", post(api::reset_user_password))
        .route("/auth/sessions", get(api::list_sessions))
        .route(
            "/auth/sessions/revoke-others",
            post(api::revoke_other_sessions),
        )
        .route("/auth/sessions/{id}", delete(api::delete_session))
        .route("/onboarding/setup", post(api::onboarding_setup))
        .route("/system/info", get(api::system_info))
        .route(
            "/system/backups",
            get(api::list_backups).post(api::create_backup),
        )
        .route("/system/backups/{name}/download", get(api::download_backup))
        .route("/system/check", get(api::system_check))
        .route("/system/version", get(api::system_version))
        .route("/settings", get(api::get_settings).put(api::put_settings))
        .route("/audit/logs", get(api::audit_logs))
        .route("/system/metrics", get(api::system_metrics))
        .route("/system/metrics/history", get(api::metrics_history))
        .route(
            "/system/metrics/alerts",
            get(api::get_alerts).put(api::put_alerts),
        )
        .route(
            "/system/metrics/alerts/notify",
            get(api::get_alert_notify).put(api::put_alert_notify),
        )
        .route(
            "/system/metrics/alerts/notify/test",
            post(api::test_alert_notify),
        )
        .route("/processes", get(api::list_processes))
        .route("/processes/signal", post(api::batch_signal_process))
        .route("/processes/occupying", get(api::occupying_processes))
        .route("/processes/{pid}", get(api::process_detail))
        .route("/processes/{pid}/signal", post(api::signal_process))
        .route("/processes/{pid}/nice", post(api::nice_process))
        .route("/processes/{pid}/affinity", post(api::affinity_process))
        .route("/ports", get(api::list_ports))
        .route("/ports/{port}/connections", get(api::port_connections))
        .route("/ports/{port}/disconnect", post(api::disconnect_port))
        .route("/services", get(api::list_services))
        .route("/services/{unit}/action", post(api::service_action))
        .route("/services/{unit}/journal", get(api::service_journal))
        .route(
            "/services/{unit}/unit",
            get(api::get_unit).put(api::put_unit),
        )
        .route("/services/{unit}/unit/rollback", post(api::rollback_unit))
        .route("/cron", get(api::get_cron).put(api::save_cron))
        .route("/cron/validate", post(api::validate_cron))
        .route("/cron/toggle", post(api::toggle_cron))
        .route("/files/list", get(api::list_files))
        .route("/files/find", get(api::find_files))
        .route("/files/stat", get(api::stat_file))
        .route("/files/read", get(api::read_file))
        .route(
            "/files/write",
            // 2 MiB 文本经 JSON 转义后最多膨胀 6 倍，另留路径和字段空间。
            axum::routing::put(api::write_file)
                .layer(axum::extract::DefaultBodyLimit::max(13 * 1024 * 1024)),
        )
        .route(
            "/files/upload",
            axum::routing::put(api::upload_file).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/files/mkdir", post(api::mkdir_file))
        .route("/files/new-file", post(api::new_file))
        .route("/files/rename", post(api::rename_file))
        .route("/files/batch-rename", post(api::batch_rename_files))
        .route("/files/chmod", post(api::chmod_file))
        .route("/files/delete-plan", post(api::plan_delete_files))
        .route("/files/delete", post(api::delete_files))
        .route("/files/copy", post(api::copy_files))
        .route("/files/move", post(api::move_files))
        .route("/files/preview", get(api::preview_file))
        .route("/files/download", get(api::download_file))
        .route("/files/archive", post(api::archive_files))
        .route("/files/extract", post(api::extract_files))
        .route("/files/scan/start", post(api::start_disk_scan))
        .route("/files/scan/status", get(api::disk_scan_status))
        .route("/files/scan/result", get(api::disk_scan_result))
        .route("/files/scan/cancel", post(api::cancel_disk_scan))
        .route("/tasks", get(api::list_tasks))
        .route("/tasks/{id}/cancel", post(api::cancel_task))
        .route("/tasks/clear", post(api::clear_tasks))
        .route(
            "/terminal/sessions",
            post(api::create_terminal_session).get(api::list_terminal_sessions),
        )
        .route(
            "/terminal/sessions/{id}",
            delete(api::delete_terminal_session),
        )
        .route(
            "/terminal/sessions/{id}/record/start",
            post(api::start_terminal_recording),
        )
        .route(
            "/terminal/sessions/{id}/record/stop",
            post(api::stop_terminal_recording),
        )
        .route("/terminal/recordings", get(api::list_terminal_recordings))
        .route(
            "/terminal/recordings/{name}",
            get(api::get_terminal_recording),
        )
        .route("/ws/echo", get(api::ws_handler))
        .route("/ws/metrics", get(api::ws_metrics_handler))
        .route("/ws/services/journal", get(api::ws_service_journal_handler))
        .route("/ws/terminal", get(api::ws_terminal_handler))
        .merge(docker::routes())
        .merge(network::routes())
        .merge(website::routes())
        .merge(certificate::routes())
        .merge(database::routes())
        .merge(firewall::routes())
        .merge(ssh::routes())
        .merge(syslog::routes())
        .merge(mail::routes())
        .fallback(api::api_not_found)
        .layer(axum::middleware::from_fn_with_state(
            state.modules.clone(),
            modules::module_guard,
        ))
        // 管理接口属于核心模块，不能被 /modules/sample 等业务前缀锁住。
        .route("/modules", get(api::list_modules))
        .route("/modules/{id}", get(api::get_module))
        .route("/modules/{id}/enable", post(api::enable_module))
        .route("/modules/{id}/disable", post(api::disable_module))
        .route(
            "/modules/{id}/config",
            axum::routing::put(api::configure_module),
        )
        .route("/modules/{id}/check", post(api::check_module))
        .merge(apps::api::routes())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::rbac_guard,
        ))
        .layer(axum::middleware::map_response(api_headers));

    Router::new().nest("/api/v1", api_routes).with_state(state)
}

fn common_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

async fn api_headers(mut response: Response) -> Response {
    common_headers(&mut response);
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

fn mime_from_path(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "bin" => "application/octet-stream",
        _ => "application/octet-stream",
    }
}

async fn static_handler(uri: Uri, headers: HeaderMap) -> Response {
    let raw_path = uri.path().trim_start_matches('/');
    if raw_path == "api" || raw_path.starts_with("api/") {
        return api_headers(api::api_not_found().await).await;
    }
    let path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());

    if let Some(asset) = WebAssets::get(path) {
        if path == "index.html" {
            return index_response(&asset.data);
        }
        return asset_response(path, asset.data.into_owned(), if_none_match);
    }

    // SPA fallback: non-asset routes return index.html
    if !path.contains('.')
        && let Some(index) = WebAssets::get("index.html")
    {
        return index_response(&index.data);
    }

    (StatusCode::NOT_FOUND, t!("server.not_found").to_string()).into_response()
}

fn index_response(data: &[u8]) -> Response {
    let html = String::from_utf8_lossy(data);
    let versioned = version_index(&html, env!("CARGO_PKG_VERSION"));
    asset_response("index.html", versioned.into_bytes(), None)
}

// 给 index.html 内引用的本地脚本 / 样式 / wasm / 数据文件追加 ?v=<版本>，
// 让新版本的前端绕过浏览器里旧版本可能已缓存的 immutable 资源。
fn version_index(html: &str, version: &str) -> String {
    let mut out = String::with_capacity(html.len() + 128);
    let mut rest = html;
    while let Some(start) = rest.find('"') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else {
            out.push('"');
            out.push_str(after);
            return out;
        };
        let value = &after[..end];
        out.push('"');
        out.push_str(value);
        if needs_version(value) {
            out.push_str("?v=");
            out.push_str(version);
        }
        out.push('"');
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn needs_version(value: &str) -> bool {
    !value.contains("://")
        && !value.contains('?')
        && !value.contains(' ')
        && [".js", ".css", ".wasm", ".bin"]
            .iter()
            .any(|ext| value.ends_with(ext))
}

// nsh 产物里的文件名后缀并非随内容变化，不能按 immutable 长期缓存；
// 统一改为 no-cache + ETag，升级后浏览器会拿到新 wasm，未变化时只回 304。
fn asset_etag(path: &str, body: &[u8]) -> String {
    static CACHE: LazyLock<Mutex<HashMap<String, String>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    if let Some(etag) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(path) {
        return etag.clone();
    }
    let digest = Sha256::digest(body);
    let etag = format!("\"{}\"", hex::encode(&digest[..12]));
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_owned(), etag.clone());
    etag
}

fn asset_response(path: &str, body: Vec<u8>, if_none_match: Option<&str>) -> Response {
    let etag = asset_etag(path, &body);
    let mut resp = Response::new(body.into());
    common_headers(&mut resp);
    resp.headers_mut()
        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    resp.headers_mut().insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_from_path(path)),
    );
    resp.headers_mut()
        .insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
    if path != "index.html" {
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        if if_none_match == Some(etag.as_str()) {
            *resp.status_mut() = StatusCode::NOT_MODIFIED;
            *resp.body_mut() = axum::body::Body::empty();
        }
    } else {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(concat!(
                "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; ",
                "style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; ",
                "font-src 'self' data:; connect-src 'self' ws: wss:; object-src 'none'; ",
                "frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
            )),
        );
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_and_assets_keep_distinct_security_and_cache_policies() {
        for path in ["index.html", "app.js", "app.wasm", "app.css"] {
            let response = asset_response(path, format!("body-{path}").into_bytes(), None);
            let headers = response.headers();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(
                headers["permissions-policy"],
                "camera=(), microphone=(), geolocation=()"
            );
            assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
            assert!(headers[header::ETAG].to_str().unwrap().starts_with('"'));
            if path == "index.html" {
                let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
                assert!(csp.contains("script-src 'self' 'wasm-unsafe-eval'"));
                assert!(csp.contains("frame-ancestors 'none'"));
            } else {
                assert!(!headers.contains_key(header::CONTENT_SECURITY_POLICY));
            }
        }
    }

    #[test]
    fn index_assets_get_version_query_but_other_strings_stay_untouched() {
        let html = r#"<link href="nsh-page.13ca3bf84b.css"><script src="nsh-start.c2514b10c2.js"></script><script id="nsh-app">{"wasm":"nsh.4a33bcb94e.wasm","glue":"./nsh-bindgen.176367a719.js","fonts":[],"url":"https://example.com/a.js"}</script>"#;
        let out = version_index(html, "1.2.3");
        assert!(out.contains(r#"href="nsh-page.13ca3bf84b.css?v=1.2.3""#));
        assert!(out.contains(r#"src="nsh-start.c2514b10c2.js?v=1.2.3""#));
        assert!(out.contains(r#""wasm":"nsh.4a33bcb94e.wasm?v=1.2.3""#));
        assert!(out.contains(r#""glue":"./nsh-bindgen.176367a719.js?v=1.2.3""#));
        assert!(out.contains(r#""fonts":[]"#));
        assert!(out.contains(r#"https://example.com/a.js"#));
        assert!(!out.contains("a.js?v="));
        assert_eq!(version_index("no quotes here", "1.2.3"), "no quotes here");
        assert_eq!(version_index("open \"quote", "1.2.3"), "open \"quote");
    }

    #[test]
    fn matching_etag_returns_not_modified_and_new_content_returns_body() {
        let body = b"console.log('v1')".to_vec();
        let first = asset_response("revalidate-a.js", body.clone(), None);
        assert_eq!(first.status(), StatusCode::OK);
        let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
        let cached = asset_response("revalidate-a.js", body.clone(), Some(&etag));
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cached.headers()[header::CACHE_CONTROL], "no-cache");
        let stale = asset_response(
            "revalidate-b.js",
            b"console.log('v2 with new bytes')".to_vec(),
            Some(&etag),
        );
        assert_eq!(stale.status(), StatusCode::OK);
        assert_ne!(stale.headers()[header::ETAG].to_str().unwrap(), etag);
        let html = asset_response("index.html", b"<html></html>".to_vec(), Some(&etag));
        assert_eq!(html.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn api_policy_covers_errors_and_preserves_upgrades() {
        for response in [
            axum::Json(json!({"data": "ok"})).into_response(),
            api::api_not_found().await,
        ] {
            let response = api_headers(response).await;
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
        let upgrade = Response::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, "websocket")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = api_headers(upgrade).await;
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(response.headers()[header::UPGRADE], "websocket");
        assert_eq!(response.headers()[header::CONNECTION], "upgrade");
    }
}
