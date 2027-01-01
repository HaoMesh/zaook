//! Read-only evidence shared by the panel and explicitly authorized Bot tools.
//! Reports contain only fixed text and measurements, never raw diagnostic strings.

use std::{collections::BTreeMap, sync::Once, time::Duration};

use axum::{Json, Router, routing::get};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};

use crate::{
    api::{ApiResponse, AppState},
    auth::now_unix,
    db::Db,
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
    ensure_patrol(&access.state);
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
    ensure_patrol(&access.state);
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

// ---------------------------------------------------------------------------
// 定时健康巡检站内通知（保持 /health-center 报告只读）
// ---------------------------------------------------------------------------

const PATROL_SETTING_KEY: &str = "health_center.patrol_state";
const PATROL_INTERVAL_SECS: u64 = 300;
static PATROL_STARTED: Once = Once::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatrolTransition {
    None,
    Fired,
    Recovered,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PatrolEntry {
    abnormal: bool,
    generation: u64,
    resource: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PatrolState {
    entries: BTreeMap<String, PatrolEntry>,
}

impl PatrolState {
    /// First anomaly and first recovery each emit one event; repeats are deduped
    /// until the state flips, at which point a new generation avoids inbox dedupe.
    fn transition(
        &mut self,
        key: &str,
        abnormal: bool,
        resource: &str,
    ) -> (PatrolTransition, u64, String) {
        let entry = self.entries.entry(key.to_owned()).or_default();
        if entry.abnormal == abnormal {
            return (PatrolTransition::None, entry.generation, String::new());
        }
        entry.abnormal = abnormal;
        entry.generation = entry.generation.wrapping_add(1);
        let (transition, stored) = if abnormal {
            entry.resource = resource.to_owned();
            (PatrolTransition::Fired, entry.resource.clone())
        } else {
            (
                PatrolTransition::Recovered,
                std::mem::take(&mut entry.resource),
            )
        };
        (transition, entry.generation, stored)
    }
}

struct PatrolFinding {
    key: &'static str,
    title: &'static str,
    abnormal: bool,
    level: &'static str,
    resource: String,
    detail: String,
    entry: &'static str,
}

fn patrol_finding(
    key: &'static str,
    title: &'static str,
    finding: &Finding,
    resource: String,
    entry: &'static str,
) -> PatrolFinding {
    let abnormal = matches!(finding.0, "warning" | "critical");
    let level = if finding.0 == "critical" {
        "error"
    } else {
        "warning"
    };
    let detail = if abnormal {
        format!("{}（资源：{}）", finding.1, resource)
    } else {
        format!("{title}检查已恢复正常（资源：{resource}）。")
    };
    PatrolFinding {
        key,
        title,
        abnormal,
        level,
        resource,
        detail,
        entry,
    }
}

pub(crate) fn spawn_health_notifications(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(PATROL_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if let Err(error) = patrol_once(&state).await {
                tracing::warn!(code = error.code(), "health patrol notification failed");
            }
            ticker.tick().await;
        }
    });
}

fn ensure_patrol(state: &AppState) {
    // Existing AppState startup hooks live outside this module; start the patrol
    // once on the first health-center access or health-trigger evaluation.
    if !cfg!(test) {
        PATROL_STARTED.call_once(|| spawn_health_notifications(state));
    }
}

async fn admin_user_ids(db: &Db) -> Result<Vec<i64>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare("SELECT id FROM users WHERE role = 'admin' ORDER BY id")?;
        Ok(stmt
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .await
}

async fn patrol_findings(state: &AppState) -> Vec<PatrolFinding> {
    let now = now_unix();
    let db = &state.db;
    let mut findings = Vec::with_capacity(4);

    let cert = db
        .with_conn(move |conn| {
            let status = records::certificates(conn, now);
            let resource = records::certificate_resources(conn, now);
            Ok((status, resource))
        })
        .await
        .unwrap_or_else(|_| (unknown("无法读取证书记录，请检查证书中心。"), String::new()));
    findings.push(patrol_finding(
        "certificates",
        "证书有效期",
        &cert.0,
        cert.1,
        "证书中心（/certificates）",
    ));

    let backup_status = if state.modules.is_enabled("backups") {
        records::backup(state).await
    } else {
        ("disabled", "备份模块已停用。".into())
    };
    let backup_resource = db
        .with_conn(|conn| Ok(records::backup_resource(conn)))
        .await
        .unwrap_or_default();
    findings.push(patrol_finding(
        "backup",
        "最近备份",
        &backup_status,
        backup_resource,
        "备份中心（/backups）",
    ));

    let website_status = if state.modules.is_enabled("website") {
        sites::inspect(state, None).await
    } else {
        ("disabled", "网站模块已停用。".into())
    };
    let website_resource = db
        .with_conn(|conn| Ok(records::website_resources(conn)))
        .await
        .unwrap_or_default();
    findings.push(patrol_finding(
        "website",
        "网站本机 HTTP",
        &website_status,
        website_resource,
        "网站管理（/websites）",
    ));

    let mail = db
        .with_conn(|conn| Ok(records::mail_sync_patrol(conn)))
        .await
        .unwrap_or((false, String::new()));
    findings.push(PatrolFinding {
        key: "mail_sync",
        title: "邮件同步",
        abnormal: mail.0,
        level: "warning",
        resource: mail.1,
        detail: if mail.0 {
            "邮件账号最近一次同步记录了错误，请核对账号连接与凭据。".into()
        } else {
            "邮件同步检查已恢复正常。".into()
        },
        entry: "邮件 > 聚合邮箱账号",
    });
    findings
}

/// Apply one patrol pass to the hub inbox; safe to call repeatedly and from tests.
async fn apply_patrol(
    db: &Db,
    user_ids: &[i64],
    findings: &[PatrolFinding],
) -> Result<(), AppError> {
    let mut patrol: PatrolState = match db.get_setting(PATROL_SETTING_KEY).await? {
        Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        None => PatrolState::default(),
    };
    let mut changed = false;
    for finding in findings {
        let observed = if finding.resource.is_empty() {
            finding.key.to_owned()
        } else {
            finding.resource.clone()
        };
        let (transition, generation, stored) =
            patrol.transition(finding.key, finding.abnormal, &observed);
        if transition == PatrolTransition::None {
            continue;
        }
        changed = true;
        let phase = if transition == PatrolTransition::Fired {
            "fired"
        } else {
            "recovered"
        };
        let resource = if stored.is_empty() { observed } else { stored };
        let title = if phase == "fired" {
            format!("{}异常：{}", finding.title, resource)
        } else {
            format!("{}已恢复：{}", finding.title, resource)
        };
        let level = if phase == "fired" {
            finding.level
        } else {
            "info"
        };
        for &user_id in user_ids {
            let mut event =
                crate::events::NewEvent::new(user_id, "health.patrol", title.clone(), level);
            event.detail = if phase == "fired" {
                format!("{}请前往{}查看。", finding.detail, finding.entry)
            } else {
                format!("{title}请前往{}查看。", finding.entry)
            };
            event.dedupe_key = format!("health:{user_id}:{}:{phase}:{generation}", finding.key);
            crate::events::push(db, event).await?;
        }
    }
    if changed {
        db.set_setting(
            PATROL_SETTING_KEY,
            &serde_json::to_string(&patrol).unwrap_or_default(),
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn patrol_once(state: &AppState) -> Result<(), AppError> {
    let findings = patrol_findings(state).await;
    let admins = admin_user_ids(&state.db).await?;
    apply_patrol(&state.db, &admins, &findings).await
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

    #[tokio::test]
    async fn patrol_dedupes_persistent_anomalies_and_notifies_recovery() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let user = db
            .create_user("admin".into(), "!".into(), now_unix())
            .await
            .unwrap();
        let now = now_unix();
        db.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO ssl_certificates
                 (id, name, primary_domain, san_domains, subject, issuer, key_type, cert_pem, cert_path, valid_from, valid_to, source, created_at)
                 VALUES(7,'api.example','api.example','[]','CN=api.example','test','rsa','','/tmp/api.example.pem',?1,?2,'selfsigned',?1)",
                [now - 90 * 86_400, now - 1],
            )?;
            conn.execute(
                "INSERT INTO mail_accounts
                 (id, name, email, username, password_enc, enabled, last_error, created_at, updated_at)
                 VALUES(3,'work','work@example.com','work','',1,'private auth detail',?1,?1)",
                [now],
            )?;
            Ok(())
        })
        .await
        .unwrap();

        async fn findings(db: &Db) -> Vec<PatrolFinding> {
            let cert = db
                .with_conn(|conn| {
                    Ok((
                        records::certificates(conn, now_unix()),
                        records::certificate_resources(conn, now_unix()),
                    ))
                })
                .await
                .unwrap();
            let mail = db
                .with_conn(|conn| Ok(records::mail_sync_patrol(conn)))
                .await
                .unwrap();
            vec![
                patrol_finding(
                    "certificates",
                    "证书有效期",
                    &cert.0,
                    cert.1,
                    "证书中心（/certificates）",
                ),
                PatrolFinding {
                    key: "mail_sync",
                    title: "邮件同步",
                    abnormal: mail.0,
                    level: "warning",
                    resource: mail.1,
                    detail: "邮件账号最近一次同步记录了错误，请核对账号连接与凭据。".into(),
                    entry: "邮件 > 聚合邮箱账号",
                },
            ]
        }
        async fn inbox(db: &Db) -> Vec<(String, String)> {
            db.with_conn(|conn| {
                let mut stmt = conn.prepare("SELECT title, detail FROM hub_events ORDER BY id")?;
                Ok(stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
        }

        let abnormal = findings(&db).await;
        assert_eq!(abnormal[0].resource, "#7 api.example");
        assert_eq!(abnormal[1].resource, "#3 work");
        for _ in 0..3 {
            apply_patrol(&db, &[user], &abnormal).await.unwrap();
        }
        let rows = inbox(&db).await;
        assert_eq!(rows.len(), 2);
        assert!(rows[0].0.contains("#7 api.example") && rows[0].0.contains("异常"));
        assert!(rows[0].1.contains("证书中心（/certificates）"));
        assert!(rows[1].0.contains("#3 work"));
        assert!(!rows[1].1.contains("private auth detail"));

        db.with_conn(move |conn| {
            conn.execute(
                "UPDATE ssl_certificates SET valid_to=?1 WHERE id=7",
                [now + 90 * 86_400],
            )?;
            conn.execute("UPDATE mail_accounts SET last_error='' WHERE id=3", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let recovered = findings(&db).await;
        assert!(!recovered[0].abnormal && !recovered[1].abnormal);
        for _ in 0..2 {
            apply_patrol(&db, &[user], &recovered).await.unwrap();
        }
        let rows = inbox(&db).await;
        assert_eq!(rows.len(), 4);
        assert!(rows[2].0.contains("已恢复") && rows[2].0.contains("#7 api.example"));
        assert!(rows[3].0.contains("已恢复") && rows[3].0.contains("#3 work"));

        apply_patrol(&db, &[user], &abnormal).await.unwrap();
        assert_eq!(inbox(&db).await.len(), 6);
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
