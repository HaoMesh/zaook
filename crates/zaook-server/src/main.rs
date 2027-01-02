use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use axum::{
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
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

use zaook_server::{
    api::{self, AppState},
    api_headers, api_router,
    audit::write_audit,
    auth::{hash_password_async, validate_password},
    backup, common_headers,
    config::{Config, LoggingConfig, ensure_dir},
    db::Db,
    error::AppError,
    metrics,
    secret::{SecretStore, verify_existing_secrets},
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
    /// 离线检查或重置数据库（重置前请停止服务）
    Db {
        #[command(subcommand)]
        command: DbCommand,
    },
    /// 检查配置、数据库完整性、目录权限及监听端口
    Check,
    /// 清除面板安全入口和 IP 白名单，重启服务生效
    ResetAccess,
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

#[derive(Subcommand, Debug)]
enum DbCommand {
    /// 只读检查数据库结构、完整性与外键
    Check,
    /// 归档当前数据库及 WAL 文件并初始化全新数据库
    Reset {
        /// 确认归档旧数据库并创建全新数据库
        #[arg(long)]
        yes: bool,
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
        eprintln!("{reason}，请使用 --help 查看参数说明");
        std::process::exit(1);
    });

    let failure = match &cli.command {
        Some(Commands::Backup { .. }) => "备份失败",
        Some(Commands::Restore { .. }) => "恢复失败",
        Some(Commands::Db {
            command: DbCommand::Reset { .. },
        }) => "数据库重置失败",
        Some(Commands::Db { .. }) => "数据库检查失败",
        Some(Commands::Check) => "[fail] 自检失败",
        _ => "zaook-server failed",
    };
    if let Err(err) = run(cli).await {
        eprintln!("{failure} [{}]", err.code());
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

/// 校验已有数据库密文与当前主密钥的一致性：已有 `v1:` 密文但主密钥缺失或不匹配时
/// 中止启动，绝不生成新密钥；只有无密文的首次空库允许初始化主密钥。
fn ensure_startup_secrets(db_path: &Path) -> Result<(), AppError> {
    let data_dir = db_path.parent().unwrap_or_else(|| Path::new("."));
    match SecretStore::open_existing(data_dir) {
        Ok(store) => verify_existing_secrets(db_path, Some(&store)),
        Err(err) => {
            verify_existing_secrets(db_path, None)?;
            SecretStore::open(data_dir).map_err(|_| err)?;
            Ok(())
        }
    }
}

async fn run(cli: Cli) -> Result<(), AppError> {
    let mut resolved = match &cli.command {
        Some(Commands::Restore { yes: false, .. }) => {
            return Err(AppError::Validation(
                "恢复会覆盖现有数据，请加 --yes 确认".into(),
            ));
        }
        Some(Commands::Db {
            command: DbCommand::Reset { yes: false },
        }) => {
            return Err(AppError::Validation(
                "重置数据库会替换当前数据库，请加 --yes 确认；原数据库会被归档保留".into(),
            ));
        }
        Some(
            Commands::Backup { .. }
            | Commands::Restore { .. }
            | Commands::Check
            | Commands::Db { .. },
        ) => Config::load_readonly(cli.config.as_deref(), cli.data_dir.as_deref())?,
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
    api::PANEL_PORT.store(cfg.server.port, std::sync::atomic::Ordering::Relaxed);

    match cli.command {
        Some(Commands::Db { command }) => {
            let db_path = resolved.config.storage.db_path.clone();
            match command {
                DbCommand::Reset { yes } => {
                    let summary = zaook_server::db::reset(db_path.clone(), yes).await?;
                    match summary.archive {
                        Some(archive) => println!(
                            "数据库已重置；原数据库及 WAL 文件已归档保留：{}",
                            archive.display()
                        ),
                        None => println!("数据库不存在，已初始化全新数据库：{}", db_path.display()),
                    }
                    if cfg!(debug_assertions) {
                        let db = Db::open_async(db_path.clone()).await?;
                        if db.ensure_dev_admin().await? {
                            println!("开发环境已创建默认管理员 admin");
                        }
                    }
                    return Ok(());
                }
                DbCommand::Check => {
                    let shown = db_path.clone();
                    let report = tokio::task::spawn_blocking(move || {
                        zaook_server::db::check_database(&db_path)
                    })
                    .await
                    .map_err(|e| AppError::Internal(format!("db check task failed: {e}")))??;
                    println!(
                        "[ok] 数据库检查通过：{}（{} 字节，结构版本 {}）",
                        shown.display(),
                        report.size,
                        report.schema_epoch
                    );
                    return Ok(());
                }
            }
        }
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
        Some(Commands::ResetAccess) => {
            let db = Db::open_existing_async(cfg.storage.db_path.clone()).await?;
            ensure_startup_secrets(&cfg.storage.db_path)?;
            zaook_server::panel_access::reset(&db).await?;
            println!("已清除安全入口和 IP 白名单，请重启面板服务");
            return Ok(());
        }
        Some(Commands::ResetPassword { username, password }) => {
            let db = Db::open_existing_async(cfg.storage.db_path.clone()).await?;
            ensure_startup_secrets(&cfg.storage.db_path)?;
            return reset_password_command(&db, &username, &password).await;
        }
        None => {}
    }

    let cfg = resolved.config;
    let db = Db::open_existing_async(cfg.storage.db_path.clone()).await?;
    ensure_startup_secrets(&cfg.storage.db_path)?;
    let _log_guard = init_logging(&cfg.logging)?;

    info!(
        version = env!("CARGO_PKG_VERSION"),
        config_path = %resolved.config_path.display(),
        created_default_config = resolved.using_defaults,
        "zaook-server booting"
    );
    if cfg!(debug_assertions) && db.ensure_dev_admin().await? {
        info!("开发环境已创建默认管理员 admin，仅 debug 构建生效");
    }

    let journal = db.journal_mode().await.unwrap_or_else(|e| {
        tracing::warn!(code = e.code(), "failed to read sqlite journal_mode during startup");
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
    zaook_server::cron::start_scheduler(state.clone());
    zaook_server::certificate::start_scheduler(state.clone());
    let app = api_router(state.clone())
        .fallback(static_handler)
        .layer(CompressionLayer::new())
        .layer(cors)
        .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::extract::Request| {
            // WebSocket 请求可通过查询参数传递 Token。
            tracing::debug_span!("request", method = %request.method(), version = ?request.version())
        }));
    let app = zaook_server::panel_access::protect(app, &state);

    let listener = tokio::net::TcpListener::bind((bind_host.as_str(), bind_port))
        .await
        .map_err(|e| AppError::Config(format!("bind {bind_host}:{bind_port} failed: {e}")))?;
    let local_addr: SocketAddr = listener.local_addr()?;

    info!("{}", t!("server.starting", addr = local_addr.to_string()));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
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

    #[tokio::test]
    async fn startup_secret_check_aborts_on_ciphertext_and_initializes_empty_db() {
        use std::fs;

        let dir =
            std::env::temp_dir().join(format!("zaook-startup-secrets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let prior = std::env::var_os("ZAOOK_MASTER_KEY");
        unsafe { std::env::remove_var("ZAOOK_MASTER_KEY") };

        let db_path = dir.join("zaook.db");
        let db = Db::open_existing(&db_path).unwrap();
        let cipher = SecretStore::from_hex(&"07".repeat(32))
            .unwrap()
            .encrypt("private")
            .unwrap();
        db.set_setting(
            "security.ext_auth",
            &json!({ "oidc": { "client_secret_enc": cipher } }).to_string(),
        )
        .await
        .unwrap();
        drop(db);

        assert!(ensure_startup_secrets(&db_path).is_err());
        assert!(
            !dir.join("master.key").exists(),
            "已有密文不得静默生成主密钥"
        );

        let fresh = dir.join("fresh/zaook.db");
        let _ = Db::open_existing(&fresh).unwrap();
        ensure_startup_secrets(&fresh).unwrap();
        assert!(fresh.parent().unwrap().join("master.key").exists());

        if let Some(value) = prior {
            unsafe { std::env::set_var("ZAOOK_MASTER_KEY", value) };
        }
        let _ = fs::remove_dir_all(&dir);
    }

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
