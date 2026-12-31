//! Read-only evidence shared by the panel and explicitly authorized Bot tools.
//! Reports contain only fixed text and measurements, never raw diagnostic strings.

use axum::{Json, Router, routing::get};
use futures_util::future::join_all;
use serde::Serialize;

use crate::{
    api::{ApiResponse, AppState},
    auth::now_unix,
    error::AppError,
    hub::Access,
    metrics::Sample,
    ops::ServiceInfo,
};

mod machine;
mod records;
mod runtime;
mod services;
mod sites;

type Check = (&'static str, &'static str, &'static str);
type Finding = (&'static str, String);

pub(crate) const CHECKS: &[(&str, &str, &str)] = &[
    ("system.health.read", "面板与数据库", "system.read"),
    ("metrics.read", "处理器与内存", "metrics.read"),
    ("disk.usage.read", "磁盘空间", "metrics.read"),
    ("disk.inodes.read", "根分区 inode", "metrics.read"),
    ("services.list", "系统服务", "ops.read"),
    ("services.dependencies.read", "服务依赖", "ops.read"),
    ("service.logs.read", "服务日志错误", "ops.read"),
    ("processes.list", "进程资源热点", "ops.read"),
    ("ports.list", "监听端口", "ports.read"),
    ("website.health.read", "网站本机 HTTP", "websites.read"),
    ("docker.usage.read", "Docker 磁盘用量", "docker.read"),
    ("firewall.status.read", "防火墙运行状态", "firewalls.read"),
    ("ssh.status.read", "SSH 配置风险", "ssh.read"),
    ("backup.status.read", "最近备份", "backups.read"),
    (
        "certificates.expiry.read",
        "证书有效期",
        "certificates.read",
    ),
    ("apps.status.read", "应用操作", "apps.read"),
    ("remote_servers.read", "远程服务器", "servers.read"),
];

// The panel can summarize all of the signed-in user's accounts. A Bot may only
// inspect explicitly delegated IDs via its separate connections.list tool.
const CONNECTIONS: Check = ("connections.status.read", "外部连接", "connections.read");

#[derive(Debug, Serialize)]
pub(crate) struct HealthCheck {
    pub id: String,
    pub title: String,
    pub status: String,
    pub detail: String,
    pub checked_at: i64,
}

impl HealthCheck {
    fn new((id, title, _): Check, (status, detail): Finding) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            status: status.into(),
            detail,
            checked_at: now_unix(),
        }
    }
}

#[derive(Serialize)]
struct Report {
    items: Vec<HealthCheck>,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/health-center", get(report))
}

async fn report(access: Access) -> Result<Json<ApiResponse<Report>>, AppError> {
    let selected: Vec<_> = CHECKS
        .iter()
        .copied()
        .filter(|check| access.allows(check.2))
        .collect();
    let mut items = collect(&access, &selected).await;
    if access.allows(CONNECTIONS.2) {
        let user_id = access.user_id;
        let finding = access
            .state
            .db
            .with_conn(move |conn| Ok(records::connections(conn, user_id)))
            .await
            .unwrap_or_else(|_| unknown("无法读取连接记录，请在连接中心检查。"));
        items.push(HealthCheck::new(CONNECTIONS, finding));
    }
    Ok(Json(ApiResponse {
        data: Report { items },
    }))
}

fn unknown(detail: &str) -> Finding {
    ("unknown", detail.into())
}

fn authorize(ids: &[String], allows: impl Fn(&str) -> bool) -> Result<Vec<Check>, AppError> {
    let denied = || AppError::forbidden("health_check_forbidden", "无权执行所选检查".into());
    if ids.len() > CHECKS.len() {
        return Err(denied());
    }
    let mut selected = Vec::with_capacity(ids.len());
    for id in ids {
        let &check = CHECKS
            .iter()
            .find(|check| check.0 == id)
            .ok_or_else(denied)?;
        if !allows(check.2) || selected.contains(&check) {
            return Err(denied());
        }
        selected.push(check);
    }
    Ok(selected)
}

pub(crate) async fn inspect(access: &Access, ids: &[String]) -> Result<Vec<HealthCheck>, AppError> {
    // Validate the entire selection before accessing even the first source.
    let selected = authorize(ids, |permission| access.allows(permission))?;
    Ok(collect(access, &selected).await)
}

async fn collect(access: &Access, selected: &[Check]) -> Vec<HealthCheck> {
    // At most one future per authorized registry entry. A slow local backend
    // must not multiply the report latency by the number of checks.
    let sample = if selected
        .iter()
        .any(|c| matches!(c.0, "metrics.read" | "disk.usage.read"))
    {
        access.state.metrics.latest_sample()
    } else {
        None
    };
    join_all(
        selected
            .iter()
            .map(|&check| collect_one(access, check, sample.as_ref())),
    )
    .await
}

async fn collect_one(access: &Access, check: Check, sample: Option<&Sample>) -> HealthCheck {
    let state = &access.state;
    let finding = match check.0 {
        "system.health.read" => machine::system(state).await,
        "metrics.read" | "disk.usage.read" => machine::sampled(check.0, sample, now_unix()),
        "disk.inodes.read" => tokio::task::spawn_blocking(machine::inodes)
            .await
            .unwrap_or_else(|_| unknown("无法采集 inode，请检查文件系统。")),
        "backup.status.read" if !state.modules.is_enabled("backups") => {
            ("disabled", "备份模块已停用，可在应用中心启用。".into())
        }
        "backup.status.read" => records::backup(state).await,
        "certificates.expiry.read" if !state.modules.is_enabled("certificate") => {
            ("disabled", "证书模块已停用，可在应用中心启用。".into())
        }
        "certificates.expiry.read" => state
            .db
            .with_conn(|conn| Ok(records::certificates(conn, now_unix())))
            .await
            .unwrap_or_else(|_| unknown("无法读取证书记录，请检查证书中心。")),
        "apps.status.read" => state
            .db
            .with_conn(|conn| Ok(records::apps(conn, now_unix())))
            .await
            .unwrap_or_else(|_| unknown("无法读取应用操作记录，请检查应用中心。")),
        "remote_servers.read" => {
            let user_id = access.user_id;
            state
                .db
                .with_conn(move |conn| records::remote_servers(conn, user_id))
                .await
                .unwrap_or_else(|_| unknown("无法读取远程服务器状态，请检查服务器列表。"))
        }
        _ => return runtime::inspect(access, check).await,
    };
    HealthCheck::new(check, finding)
}

fn service_counts(items: &[ServiceInfo], allowed: Option<&[String]>) -> Finding {
    let mut total = 0;
    let mut active = 0;
    let mut failed = 0;
    for item in items {
        if allowed.is_some_and(|ids| !ids.iter().any(|id| id == "*" || id == &item.unit)) {
            continue;
        }
        total += 1;
        match item.active.as_str() {
            "active" => active += 1,
            "failed" => failed += 1,
            _ => {}
        }
    }
    if total == 0 {
        return unknown("当前权限范围内未发现服务，请检查服务列表与授权范围。");
    }
    let detail = format!("可见 {total} 个服务，活跃 {active} 个，失败 {failed} 个。");
    if failed > 0 {
        ("warning", detail + "请在服务列表中查看失败原因。")
    } else {
        ("ok", detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_selection_rejects_mixed_permissions_unknown_and_panel_only_checks() {
        let metrics = |permission: &str| permission == "metrics.read";
        assert!(authorize(&[], metrics).unwrap().is_empty());
        let disk = String::from("disk.usage.read");
        assert_eq!(
            authorize(std::slice::from_ref(&disk), metrics)
                .unwrap()
                .len(),
            1
        );
        for second in ["services.list", "unknown", "disk.usage.read"] {
            assert!(authorize(&[disk.clone(), second.into()], metrics).is_err());
        }
        assert!(authorize(&[CONNECTIONS.0.into()], |_| true).is_err());
    }

    #[test]
    fn ops_access_alone_cannot_collect_ports_or_other_modules() {
        let ops = |permission: &str| permission == "ops.read";
        for other in [
            "ports.list",
            "ssh.status.read",
            "firewall.status.read",
            "docker.usage.read",
            "website.health.read",
            "remote_servers.read",
        ] {
            assert!(authorize(&["services.dependencies.read".into(), other.into()], ops).is_err());
        }
        assert!(authorize(&["service.logs.read".into()], |p| p == "syslog.read").is_err());
    }

    #[tokio::test]
    async fn remote_server_report_and_tool_respect_owner_and_role() {
        use crate::{db::Db, hub::user_access, tooling};
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let now = now_unix();
        for (role, permissions) in [
            ("monitor", r#"["system.read","servers.read"]"#),
            ("limited", r#"["system.read"]"#),
        ] {
            db.create_role(role.into(), String::new(), permissions.into(), now)
                .await
                .unwrap();
        }
        let owner = db
            .create_user_with_role("owner".into(), "!".into(), "monitor", now)
            .await
            .unwrap();
        let other = db
            .create_user_with_role("other".into(), "!".into(), "limited", now)
            .await
            .unwrap();
        let dir = std::env::temp_dir().join(format!("zaook-health-servers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, _) =
            crate::hub_common::spawn_test_app(db, "zaook.toml", dir.join("zaook.db")).await;
        let access = user_access(&state, owner).await.unwrap();
        let denied = user_access(&state, other).await.unwrap();
        let id = "remote_servers.read";
        let ids = [id.to_string()];
        assert_eq!(inspect(&access, &ids).await.unwrap()[0].status, "unknown");
        state.db.with_conn(move |conn| {
            for (node, user, status, at) in [
                (1, owner, "ok", Some(100)),
                (2, owner, "unknown", None),
                (3, owner, "error", Some(300)),
                (4, owner, "error", Some(200)),
                (5, other, "error", Some(400)),
            ] {
                conn.execute("INSERT INTO servers(id,user_id,name,host,username,private_key_enc,created_at,updated_at,last_status,last_check_at,last_detail)
                    VALUES (?1,?2,'private-name-'||?1,'private-host','private-user','private-key',1,1,?3,?4,'private-error')",
                    rusqlite::params![node,user,status,at])?;
            }
            Ok(())
        }).await.unwrap();
        let report_items = report(access.clone()).await.unwrap().0.data.items;
        let check = report_items.iter().find(|item| item.id == id).unwrap();
        assert_eq!(check.status, "warning");
        assert_eq!(
            check.detail,
            "共 4 台，正常 1 台，异常 2 台，未知 1 台。最近异常节点 #3，检查时间 1970-01-01 00:05:00 UTC。"
        );
        let params = serde_json::json!({});
        let result = tooling::execute_read(&access, &state, id, &[], &params)
            .await
            .unwrap();
        assert!(result.summary.contains(&check.detail));
        assert!(
            report(denied.clone())
                .await
                .unwrap()
                .0
                .data
                .items
                .iter()
                .all(|item| item.id != id)
        );
        assert_eq!(
            inspect(&denied, &ids).await.unwrap_err().code(),
            "health_check_forbidden"
        );
        let err = tooling::execute_read(&denied, &state, id, &[], &params)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "tool_forbidden");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unauthorized_failed_services_cannot_affect_counts_or_leak_descriptions() {
        let unit = |name: &str, state: &str| ServiceInfo {
            unit: name.into(),
            load: "loaded".into(),
            active: state.into(),
            sub: String::new(),
            description: "private information".into(),
        };
        let items = [unit("a.service", "active"), unit("b.service", "failed")];
        let visible = service_counts(&items, Some(&["a.service".into()]));
        let all = service_counts(&items[..1], None);
        assert_eq!(visible.0, all.0);
        assert_eq!(visible.1, all.1);
        assert_eq!(visible.0, "ok");
        assert!(!visible.1.contains("private"));
        assert_eq!(service_counts(&items, Some(&[])).0, "unknown");
        assert_eq!(service_counts(&items, Some(&["*".into()])).0, "warning");
    }
}
