//! Read-only resource inventory and daily digests. Queries project only display fields.
use std::time::Duration;

use axum::{
    Json, Router,
    extract::Query,
    routing::{get, put},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    api::{self, ApiResponse, AppState},
    error::AppError,
    events::{self, NewEvent},
    hub::{self, Access},
    hub_common::{bad, clip, encode, now_unix},
    resource_scope::allowed_resource_ids,
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/health-center/resources", get(inventory))
        .route("/health-center/daily", get(daily))
        .route("/events/daily-subscription", put(subscribe))
}

#[derive(Serialize)]
struct Resource {
    kind: &'static str,
    id: String,
    name: String,
    detail: String,
    status: String,
}

#[derive(Default, Serialize)]
struct Inventory {
    items: Vec<Resource>,
    limited: Vec<&'static str>,
    docker_unavailable: bool,
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
}

const GROUP_LIMIT: usize = 200;

impl Inventory {
    fn add(
        &mut self,
        kind: &'static str,
        id: String,
        name: String,
        detail: String,
        status: String,
    ) {
        self.items.push(Resource {
            kind,
            id,
            name: clip(&name, 160),
            detail: clip(&detail, 180),
            status,
        });
    }

    // Each static query returns a name, a safe description and a state. Restrict
    // visibility inside SQL before applying search or pagination limits.
    fn group(
        &mut self,
        conn: &Connection,
        kind: &'static str,
        query: &'static str,
        args: impl rusqlite::Params,
    ) -> Result<(), AppError> {
        let mut stmt = conn.prepare(query)?;
        let mut rows = stmt.query(args)?;
        let start = self.items.len();
        while let Some(row) = rows.next()? {
            if self.items.len() - start == GROUP_LIMIT {
                self.limited.push(kind);
                break;
            }
            self.add(kind, row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        }
        Ok(())
    }
}

/// An absent scope and a wildcard both mean unrestricted read access.
async fn scope(access: &Access, kind: &str) -> Result<Option<String>, AppError> {
    let ids = allowed_resource_ids(&access.state.db, access.user_id, &access.role, kind).await?;
    ids.filter(|list| !list.iter().any(|v| v == "*"))
        .map(|list| encode(&list))
        .transpose()
}

async fn inventory(
    access: Access,
    Query(query): Query<Search>,
) -> Result<Json<ApiResponse<Inventory>>, AppError> {
    let q = query.q.trim().to_ascii_lowercase();
    if q.chars().count() > 100 {
        return Err(bad("resource_query_too_long", "最多搜索 100 个字符"));
    }
    let state = &access.state;
    let sites = access.allows("websites.read") && state.modules.is_enabled("website");
    let databases = access.allows("databases.read") && state.modules.is_enabled("database");
    let servers = access.allows("servers.read");
    let site_scope = if sites {
        scope(&access, "website").await?
    } else {
        None
    };
    let db_scope = if databases {
        scope(&access, "database").await?
    } else {
        None
    };
    let server_scope = if servers {
        scope(&access, "server").await?
    } else {
        None
    };
    let auth = access.clone();
    let needle = q.clone();
    let mut data = state.db.with_conn(move |conn| {
        let mut out = Inventory::default();
        let hostname = api::hostname();
        let q = needle.as_str();
        let modules = &auth.state.modules;
        let uid = auth.user_id;
        if hostname.to_ascii_lowercase().contains(q) {
            out.add("server", "local".into(), hostname, format!("zaook {} · {}", env!("CARGO_PKG_VERSION"),std::env::consts::ARCH), "online".into());
        }
        if servers {
            out.group(
                conn,
                "server",
                "SELECT CAST(id AS TEXT), name,
                    CASE WHEN group_name <> '' THEN group_name || ' · ' || username || '@' || host || ':' || port
                         ELSE username || '@' || host || ':' || port END,
                    last_status
                 FROM servers
                 WHERE user_id = ?1
                   AND (?3 IS NULL OR name IN (SELECT value FROM json_each(?3)) OR CAST(id AS TEXT) IN (SELECT value FROM json_each(?3)))
                   AND (instr(lower(name), ?2) OR instr(lower(host), ?2) OR instr(lower(group_name), ?2))
                 ORDER BY id DESC",
                params![uid, q, server_scope],
            )?;
        }
        if sites {
            out.group(conn,"website", "SELECT CAST(id AS TEXT),name,COALESCE((SELECT group_concat(value, ' · ') FROM json_each(websites.domains)),''),CASE enabled WHEN 1 THEN 'enabled' ELSE 'disabled' END
                FROM websites WHERE (?2 IS NULL OR name IN (SELECT value FROM json_each(?2))
                  OR EXISTS(SELECT 1 FROM json_each(websites.domains) d JOIN json_each(?2) a ON d.value=a.value))
                AND (instr(lower(name),?1) OR instr(lower(domains),?1)) ORDER BY id DESC", params![q, site_scope])?;
        }
        if databases {
            out.group(conn,"database", "SELECT CAST(id AS TEXT),name,driver,'registered' FROM database_instances
                WHERE (?2 IS NULL OR name IN (SELECT value FROM json_each(?2))) AND instr(lower(name),?1) ORDER BY id DESC", params![q,db_scope])?;
        }
        if auth.allows("apps.read") {
            out.group(conn,"app", "SELECT id, display_name, trim(driver || ' ' || version),'registered' FROM app_instances
                WHERE instr(lower(display_name),?1) OR instr(lower(app_id),?1) ORDER BY updated_at DESC,id", [q])?;
        }
        if auth.allows("certificates.read") && modules.is_enabled("certificate") {
            out.group(conn,"certificate", "SELECT CAST(id AS TEXT),name,primary_domain,
                CASE WHEN valid_to<=?2 THEN 'critical' WHEN valid_from>?2 OR valid_to<=?2+2592000 THEN 'warning' ELSE 'valid' END
                FROM ssl_certificates WHERE instr(lower(name),?1) OR instr(lower(primary_domain),?1) ORDER BY valid_to,id",params![q,now_unix()])?;
        }
        if auth.allows("backups.read") && modules.is_enabled("backups") {
            out.group(conn,"backup", "SELECT CAST(id AS TEXT),name,kind,status FROM backup_jobs WHERE instr(lower(name),?1) ORDER BY created_at DESC,id DESC",[q])?;
        }
        if auth.allows("mail.read") && modules.is_enabled("mail") {
            out.group(conn,"mail", "SELECT CAST(id AS TEXT),name,provider,
                CASE WHEN enabled=0 THEN 'disabled' WHEN last_error<>'' THEN 'warning' WHEN last_sync_at IS NULL THEN 'unknown' ELSE 'synced' END
                FROM mail_accounts WHERE instr(lower(name),?1) ORDER BY id DESC",[q])?;
        }
        if auth.allows("bots.read") {
            out.group(conn,"bot", "SELECT CAST(id AS TEXT),name,runtime,CASE enabled WHEN 1 THEN 'enabled' ELSE 'disabled' END
                FROM bots WHERE user_id=?1 AND instr(lower(name),?2) ORDER BY id DESC",params![uid,q])?;
        }
        if auth.allows("connections.read") {
            use crate::connections::{ACCOUNT_TABLES,SUMMARY,account_health};
            let mut stmt = conn.prepare(&format!("SELECT {SUMMARY}, name, enabled FROM {ACCOUNT_TABLES}
                WHERE user_id=?1 AND (instr(lower(name),?2) OR instr(kind,?2)) ORDER BY id DESC"))?;
            let mut rows = stmt.query(params![uid,q])?;
            let start = out.items.len();
            while let Some(r) = rows.next()? {
                if out.items.len()-start == GROUP_LIMIT { out.limited.push("connection"); break; }
                let status = if r.get::<_,bool>("enabled")? { account_health(r)? } else { "disabled" };
                out.add("connection",r.get::<_,i64>("id")?.to_string(),r.get("name")?,r.get("kind")?,status.into());
            }
        }
        Ok(out)
    }).await?;
    if access.allows("docker.read") && state.modules.is_enabled("docker") {
        let ids = allowed_resource_ids(&state.db, access.user_id, &access.role, "docker").await?;
        match tokio::time::timeout(
            Duration::from_secs(3),
            crate::docker::inventory(ids.as_deref()),
        )
        .await
        {
            Ok(Ok(containers)) => {
                let start = data.items.len();
                for (id, name, status) in containers {
                    if !name.to_ascii_lowercase().contains(&q) && !id.contains(&q) {
                        continue;
                    }
                    if data.items.len() - start == GROUP_LIMIT {
                        data.limited.push("container");
                        break;
                    }
                    data.add("container", id, name, "Docker".into(), status);
                }
            }
            _ => data.docker_unavailable = true,
        }
    }
    Ok(Json(ApiResponse { data }))
}

const DAY: i64 = 86_400;
fn midnight(now: i64) -> i64 {
    now - (now + 8 * 3600).rem_euclid(DAY)
}

#[derive(Serialize)]
struct Line {
    kind: &'static str,
    detail: String,
    attention: bool,
}

#[derive(Serialize)]
struct Digest {
    date: String,
    lines: Vec<Line>,
    subscribed: Option<bool>,
}

#[derive(Default, Deserialize)]
struct DayQuery {
    #[serde(default)]
    days_ago: u8,
}

fn digest(conn: &Connection, access: &Access, start: i64) -> Result<Digest, AppError> {
    let end = start + DAY;
    let uid = access.user_id;
    let enabled = |module| access.state.modules.is_enabled(module);
    let date = conn.query_row("SELECT date(?1,'unixepoch','+8 hours')", [start], |r| {
        r.get(0)
    })?;
    let mut lines = Vec::new();
    let mut add = |kind, detail, attention| {
        lines.push(Line {
            kind,
            detail,
            attention,
        })
    };
    if enabled("monitor") && access.allows("metrics.read") {
        let (n, cpu, mem, disk): (i64,Option<f64>,Option<f64>,Option<f64>) = conn.query_row(
            "SELECT COUNT(*),MAX(cpu_percent), MAX(100.0*mem_used_bytes/NULLIF(mem_total_bytes,0)),
             MAX(100.0*disk_used_bytes/NULLIF(disk_total_bytes,0)) FROM metric_samples WHERE ts>=?1 AND ts<?2",
            [start,end], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        let pct = |v: Option<f64>| v.map_or_else(|| "无数据".into(), |v| format!("{v:.1}%"));
        let info = if n == 0 {
            "暂无留存样本".into()
        } else {
            format!(
                "{n} 个样本 · 峰值 CPU {}、内存 {}、磁盘 {}",
                pct(cpu),
                pct(mem),
                pct(disk)
            )
        };
        add(
            "metrics",
            info,
            [cpu, mem, disk].into_iter().flatten().any(|v| v >= 90.0),
        );
    }
    if enabled("monitor") && access.allows("monitor.read") {
        let (fired, failed): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COUNT(*) FILTER(WHERE failed>0) FROM alert_events
            WHERE created_at>=?1 AND created_at<?2 AND event='firing'",
            [start, end],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        add(
            "alerts",
            format!("触发 {fired} 次，投递有失败 {failed} 次"),
            fired > 0,
        );
    }
    if enabled("backups") && access.allows("backups.read") {
        let (n, ok): (i64, i64) = conn.query_row(
            "SELECT COUNT(*),COUNT(*) FILTER(WHERE status='completed') FROM backup_jobs
             WHERE created_at>=?1 AND created_at<?2",
            [start, end],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        add("backup", format!("归档记录 {n} 条，完成 {ok} 条"), n != ok);
    }
    if access.allows("connections.read") {
        let (n, issues): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COUNT(*) FILTER(WHERE h.health IN ('warning','critical'))
            FROM connection_history h JOIN connections a ON a.id=h.connection_id
            WHERE a.user_id=?1 AND h.recorded_at>=?2 AND h.recorded_at<?3",
            params![uid, start, end],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        add(
            "connection",
            format!("账号记录 {n} 条，需关注 {issues} 条"),
            issues > 0,
        );
    }
    let subscribed = if access.allows("bots.read") {
        let (n,issues): (i64,i64) = conn.query_row("SELECT COUNT(*), COUNT(*) FILTER(WHERE status IN ('failed','needs_attention','unknown'))
            FROM bot_runs WHERE user_id=?1 AND created_at>=?2 AND created_at<?3",params![uid,start,end], |r| Ok((r.get(0)?,r.get(1)?)))?;
        add(
            "bot",
            format!("运行 {n} 次，失败或需处理 {issues} 次"),
            issues > 0,
        );
        Some(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM daily_subscriptions WHERE user_id=?1)",
            [uid],
            |r| r.get(0),
        )?)
    } else {
        None
    };
    Ok(Digest {
        date,
        lines,
        subscribed,
    })
}

async fn daily(
    access: Access,
    Query(query): Query<DayQuery>,
) -> Result<Json<ApiResponse<Digest>>, AppError> {
    if query.days_ago > 30 {
        return Err(bad("invalid_day", "仅支持今天和此前 30 天"));
    }
    let start = midnight(now_unix()) - i64::from(query.days_ago) * DAY;
    let db = access.state.db.clone();
    let data = db.with_conn(move |c| digest(c, &access, start)).await?;
    Ok(Json(ApiResponse { data }))
}

#[derive(Deserialize)]
struct Subscription {
    enabled: bool,
}

async fn subscribe(
    access: Access,
    Json(input): Json<Subscription>,
) -> Result<Json<ApiResponse<api::OkData>>, AppError> {
    if !access.allows("system.read") {
        return Err(AppError::forbidden("forbidden", "无权查看资源中心".into()));
    }
    let uid = access.user_id;
    let on = input.enabled;
    access
        .state
        .db
        .with_conn(move |c| {
            if on {
                c.execute(
                    "INSERT OR IGNORE INTO daily_subscriptions (user_id,next_day) VALUES (?1,?2)",
                    params![uid, midnight(now_unix()) + DAY],
                )?;
            } else {
                c.execute("DELETE FROM daily_subscriptions WHERE user_id=?1", [uid])?;
            }
            Ok(())
        })
        .await?;
    access
        .audit(
            "daily.subscription",
            "daily",
            "success",
            json!({"enabled":on}),
        )
        .await;
    Ok(Json(ApiResponse {
        data: api::OkData { ok: true },
    }))
}

async fn deliver(state: &AppState, uid: i64, today: i64) -> Result<(), AppError> {
    let access = hub::user_access(state, uid).await?;
    if access.allows("bots.read") && access.allows("system.read") {
        let report = state
            .db
            .with_conn(move |c| digest(c, &access, today - DAY))
            .await?;
        if report.subscribed != Some(true) {
            return Ok(());
        }
        let warning = report.lines.iter().any(|row| row.attention);
        let mut event = NewEvent::new(
            uid,
            "daily.report",
            format!("运维日报 · {}", report.date),
            if warning { "warning" } else { "info" },
        );
        event.detail = report
            .lines
            .into_iter()
            .map(|line| {
                let category = match line.kind {
                    "metrics" => "资源",
                    "alerts" => "告警",
                    "backup" => "备份",
                    "connection" => "账号",
                    "bot" => "Bot",
                    _ => unreachable!(),
                };
                format!("{category}：{}", line.detail)
            })
            .collect::<Vec<_>>()
            .join("；");
        event.dedupe_key = format!("daily:{today}");
        events::push(&state.db, event).await?;
    }
    state
        .db
        .with_conn(move |c| {
            c.execute(
                "UPDATE daily_subscriptions SET next_day=?2 WHERE user_id=?1 AND next_day<=?3",
                params![uid, today + DAY, today],
            )?;
            Ok(())
        })
        .await
}

async fn deliver_due(state: &AppState, now: i64) -> Result<(), AppError> {
    let today = midnight(now);
    let users = state
        .db
        .with_conn(move |conn| {
            let mut stmt =
                conn.prepare("SELECT user_id FROM daily_subscriptions WHERE next_day<=?1")?;
            Ok(stmt
                .query_map([today], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    for uid in users {
        if let Err(e) = deliver(state, uid, today).await {
            tracing::warn!(code = e.code(), "日报生成失败");
        }
    }
    Ok(())
}

pub(crate) fn spawn_daily(state: AppState) {
    tokio::spawn(async move {
        loop {
            let now = now_unix();
            if let Err(e) = deliver_due(&state, now).await {
                tracing::warn!(code = e.code(), "日报订阅读取失败");
            }
            let until_midnight = (midnight(now) + DAY - now) as u64;
            tokio::time::sleep(Duration::from_secs(until_midnight.min(3600))).await;
        }
    });
}

#[cfg(test)]
mod tests;
