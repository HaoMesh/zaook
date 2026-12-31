//! zaook-server 库目标：供 `--lib` 单元测试与二进制入口共享模块与路由表。
#![allow(dead_code)]

use axum::{
    Router, middleware,
    routing::{delete, get, post},
};

pub mod agents;
#[path = "api/agents.rs"]
pub mod agents_api;
pub mod alert;
pub mod api;
pub mod apps;
pub mod audit;
pub mod auth;
pub mod backup;
pub mod backup_center;
mod bot_runtime;
mod bots;
pub mod certificate;
mod channels;
pub mod config;
mod connections;
pub mod cron;
pub mod database;
pub mod db;
pub mod diskscan;
pub mod docker;
pub mod error;
pub mod events;
pub mod ext_auth;
pub mod files;
pub mod firewall;
pub mod ftp;
mod gpu;
mod health_center;
mod hub;
mod hub_common;
pub mod mail;
pub mod mailagg;
pub mod mcp_server;
pub mod metrics;
pub mod modules;
pub mod network;
pub mod notify;
pub mod ops;
pub mod panel_access;
pub mod rbac;
pub mod resource_scope;
mod resources;
pub mod secret;
pub mod security;
pub mod servers;
pub mod ssh;
pub mod syslog;
pub mod tasks;
pub mod terminal;
pub mod toolbox;
mod tooling;
mod triggers;
pub mod website;

rust_i18n::i18n!("locales", fallback = "zh-CN");

pub fn api_router(state: api::AppState) -> Router {
    mailagg::ensure_worker(&state);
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
            axum::routing::put(api::update_user).delete(api::delete_user),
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
        .route(
            "/settings/access",
            get(panel_access::get).put(panel_access::put),
        )
        .route("/audit/logs", get(api::audit_logs))
        .merge(gpu::routes())
        .route("/system/metrics", get(api::system_metrics))
        .route("/system/metrics/history", get(api::metrics_history))
        .route(
            "/system/metrics/history/export",
            get(api::metrics_history_export),
        )
        .route(
            "/system/metrics/config",
            get(api::get_metrics_config).put(api::put_metrics_config),
        )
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
        .merge(cron::routes())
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
        .merge(security::routes())
        .merge(servers::routes())
        .merge(ssh::routes())
        .merge(syslog::routes())
        .merge(mail::routes())
        .merge(mailagg::routes())
        .merge(ftp::routes())
        .merge(backup_center::routes())
        .merge(alert::routes())
        .merge(rbac::routes())
        .merge(resource_scope::routes())
        .merge(ext_auth::routes())
        .merge(toolbox::routes())
        .merge(agents::routes())
        .merge(connections::routes())
        .merge(channels::routes())
        .merge(health_center::routes())
        .merge(resources::routes())
        .merge(diskscan::quarantine_routes())
        .merge(bots::routes())
        .merge(tooling::routes())
        .merge(mcp_server::routes())
        .merge(triggers::routes())
        .merge(events::routes())
        .fallback(api::api_not_found)
        .layer(middleware::from_fn_with_state(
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
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::rbac_guard,
        ))
        .layer(middleware::map_response(api_headers));

    Router::new().nest("/api/v1", api_routes).with_state(state)
}

pub fn common_headers(response: &mut axum::response::Response) {
    use axum::http::{HeaderValue, header};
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

pub async fn api_headers(mut response: axum::response::Response) -> axum::response::Response {
    use axum::http::{HeaderValue, header};
    common_headers(&mut response);
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}
