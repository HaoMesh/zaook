//! 网络快照与防火墙接口。文件系统遍历和 getifaddrs 不占用异步工作线程。
mod collect;
mod connections;
mod firewall;
mod firewalld;
mod nft;
mod rules;
#[cfg(test)]
mod tests;
mod ufw;

pub(crate) use firewall::WRITE_LOCK as FIREWALL_WRITE_LOCK;
pub(crate) use firewalld::parse_firewalld;
pub(crate) use rules::{FirewallRule, valid_ports, valid_source};
pub(crate) use ufw::parse_ufw;

use std::{io, path::Path};

use axum::{
    Json, Router,
    extract::{Query, rejection::QueryRejection},
    http::StatusCode,
    routing::{get, post},
};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    error::AppError,
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/network/summary", get(summary))
        .route("/network/interfaces", get(interfaces))
        .route("/network/routes", get(route_table))
        .route("/network/connections", get(connection_list))
        .route("/network/firewall", get(firewall_status))
        .route("/network/firewall/rules", post(firewall::change))
}

pub(crate) fn firewall_backend() -> Option<&'static str> {
    match firewall::Firewall::detect() {
        firewall::Firewall::None => None,
        tool => Some(tool.name()),
    }
}

type Reply<T> = Result<Json<ApiResponse<T>>, AppError>;

fn ok<T>(data: T) -> Reply<T> {
    Ok(Json(ApiResponse { data }))
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(|e| {
            tracing::warn!(kind = ?e.kind(), "network collection failed");
            AppError::api(
                StatusCode::SERVICE_UNAVAILABLE,
                "network_read_failed",
                t!("network.read_failed"),
            )
        })
}

#[derive(Serialize)]
struct Summary {
    #[serde(flatten)]
    host: collect::HostSummary,
    firewall: firewall::FirewallStatus,
}

async fn summary(_access: FileAccess) -> Reply<Summary> {
    let host = blocking(|| {
        collect::summary(
            Path::new("/proc"),
            Path::new("/sys/class/net"),
            collect::addresses()?,
        )
    });
    let tool = firewall::Firewall::detect();
    let (host, firewall) = tokio::join!(host, tool.status());
    ok(Summary {
        host: host?,
        firewall,
    })
}

#[derive(Serialize)]
struct Interfaces {
    items: Vec<collect::InterfaceView>,
}

async fn interfaces(_access: FileAccess) -> Reply<Interfaces> {
    let items =
        blocking(|| collect::interfaces(Path::new("/sys/class/net"), collect::addresses()?))
            .await?;
    ok(Interfaces { items })
}

async fn route_table(_access: FileAccess) -> Reply<collect::RouteTable> {
    ok(blocking(|| collect::routes(Path::new("/proc/net"))).await?)
}

fn invalid_query(_: QueryRejection) -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "network_invalid_query",
        t!("network.invalid_query"),
    )
}

async fn connection_list(
    _access: FileAccess,
    query: Result<Query<connections::Filter>, QueryRejection>,
) -> Reply<connections::Connections> {
    let Query(filter) = query.map_err(invalid_query)?;
    ok(blocking(move || connections::list(Path::new("/proc"), filter)).await?)
}

#[derive(Default, Deserialize)]
struct FirewallQuery {
    zone: Option<String>,
}

async fn firewall_status(
    _access: FileAccess,
    query: Result<Query<FirewallQuery>, QueryRejection>,
) -> Reply<firewall::FirewallStatus> {
    let Query(query) = query.map_err(invalid_query)?;
    let tool = firewall::Firewall::detect();
    ok(tool.status_in_zone(query.zone.as_deref()).await?)
}
