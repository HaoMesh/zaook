use super::*;
use crate::{
    events::{self, NewEvent},
    hub::user_access,
};
use rusqlite::Connection;
use std::{fmt::Write, time::Duration};

pub(super) fn update_provider(
    c: &Connection,
    id: i64,
    check: &cloudflare::Check,
) -> rusqlite::Result<()> {
    // An intermittent network error is not evidence of a new token lifetime.
    if !matches!(check.status, "verified" | "limited") {
        return Ok(());
    }
    let rate = check.observation.rate.as_ref();
    c.execute("INSERT INTO connection_usage(connection_id,token_expires_at,api_remaining,api_limit,api_window,api_resets_at)
        VALUES(?1,unixepoch(?2),?3,?4,?5,?6) ON CONFLICT(connection_id) DO UPDATE SET
        token_expires_at=excluded.token_expires_at,api_remaining=excluded.api_remaining,
        api_limit=excluded.api_limit,api_window=excluded.api_window,api_resets_at=excluded.api_resets_at",
        params![id,check.observation.expires_on,rate.map(|r|r.remaining),rate.map(|r|r.limit),rate.map(|r|r.window),rate.map(|r|r.resets_at)])?;
    Ok(())
}

struct Snapshot {
    status: String,
    used: Option<i64>,
    limit: Option<i64>,
    days: Option<i64>,
    token_expiry: Option<i64>,
    rate: Option<cloudflare::Rate>,
    muse: Option<muse::Allowance>,
    now: i64,
}

impl Snapshot {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let now = row.get("now")?;
        let rate = match row.get::<_, Option<i64>>("api_resets_at")? {
            Some(resets_at) if resets_at > now => Some(cloudflare::Rate {
                remaining: row.get("api_remaining")?,
                limit: row.get("api_limit")?,
                window: row.get("api_window")?,
                resets_at,
            }),
            _ => None,
        };
        Ok(Self {
            status: row.get("status")?,
            used: row.get("quota_used")?,
            limit: row.get("quota_limit")?,
            days: row.get("days_left")?,
            token_expiry: row.get("token_expires_at")?,
            muse: row
                .get::<_, Option<String>>("allowance_json")?
                .and_then(|raw| serde_json::from_str(&raw).ok()),
            rate,
            now,
        })
    }
    fn token_days(&self) -> Option<i64> {
        self.token_expiry.map(|ts| {
            if ts <= self.now {
                -1
            } else {
                (ts - self.now + 86399) / 86400
            }
        })
    }
    fn health(&self) -> &'static str {
        let days = self.days.into_iter().chain(self.token_days()).min();
        let mut health = compute_health(&self.status, self.used, self.limit, days);
        if let Some(allowance) = self.muse {
            for (_, period) in allowance.current(self.now) {
                if period.used_percent >= 100.0 {
                    return "critical";
                }
                if period.used_percent >= 90.0 && health != "critical" {
                    health = "warning";
                }
            }
        }
        if let Some(rate) = &self.rate {
            if rate.remaining == 0 {
                return "critical";
            }
            if health != "critical" && near_limit(rate.limit - rate.remaining, rate.limit) {
                return "warning";
            }
        }
        health
    }
}

pub(crate) fn account_health(row: &Row<'_>) -> rusqlite::Result<&'static str> {
    Ok(Snapshot::read(row)?.health())
}

pub(super) fn add_provider_view(row: &Row<'_>, item: &mut Value) -> rusqlite::Result<()> {
    let s = Snapshot::read(row)?;
    item["health"] = s.health().into();
    item["token_expires_at"] = s.token_expiry.into();
    item["token_days_left"] = s.token_days().into();
    if let Some(allowance) = s.muse {
        item["muse_allowance"] = json!(allowance);
        item["muse_source"] = row.get::<_, String>("muse_source")?.into();
        item["muse_window_active"] = (allowance.window.resets_at_ms > s.now * 1000).into();
        item["muse_weekly_active"] = (allowance.weekly.resets_at_ms > s.now * 1000).into();
    }
    if let Some(rate) = s.rate {
        item["api_rate"] = json!({"remaining":rate.remaining,"limit":rate.limit,"window":rate.window,"resets_at":rate.resets_at});
    }
    Ok(())
}

struct Alarm {
    kind: &'static str,
    threshold: String,
    level: &'static str,
    title: &'static str,
}

fn expiry(kind: &'static str, date: String, days: i64) -> Option<Alarm> {
    let title = match (kind, days) {
        (_, d) if d > 7 => return None,
        ("token", d) if d < 0 => "Cloudflare 令牌已到期",
        ("token", _) => "Cloudflare 令牌将在 7 天内到期",
        (_, d) if d < 0 => "服务账号已过期",
        (_, 0) => "服务账号今天到期（UTC）",
        _ => "服务账号将在 7 天内到期",
    };
    Some(Alarm {
        kind,
        level: if days < 0 { "error" } else { "warning" },
        threshold: date,
        title,
    })
}

fn quota(kind: &'static str, used: i64, limit: i64, cycle: String) -> Option<Alarm> {
    if !near_limit(used, limit) {
        return None;
    }
    let title = match (kind, used >= limit) {
        ("rate", true) => "Cloudflare API 窗口额度已用尽",
        ("rate", false) => "Cloudflare API 窗口已使用至少 90%",
        (_, true) => "服务账号额度已用尽",
        (_, false) => "服务账号额度已使用至少 90%",
    };
    Some(Alarm {
        kind,
        level: if used >= limit { "error" } else { "warning" },
        threshold: cycle,
        title,
    })
}

// Called inside the same transaction as the edit or verification. Retain only
// the current alarm per dimension, independent of edits to unrelated fields.
pub(super) fn observe(
    c: &Connection,
    owner: i64,
    id: i64,
    action: Option<&str>,
) -> rusqlite::Result<&'static str> {
    let mut stmt = c.prepare_cached(&format!("SELECT {SUMMARY},enabled,datetime(token_expires_at,'unixepoch') AS token_date FROM {ACCOUNT_TABLES} WHERE user_id=?1 AND id=?2"))?;
    let mut rows = stmt.query([owner, id])?;
    let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let s = Snapshot::read(row)?;
    let enabled: bool = row.get("enabled")?;
    let date: Option<String> = row.get("expires_on")?;
    let reset: Option<String> = row.get("quota_reset_on")?;
    let unit: String = row.get("quota_unit")?;
    let period: String = row.get("quota_period")?;
    let mut alarms = Vec::new();
    if enabled {
        if let (Some(date), Some(d)) = (&date, s.days)
            && d <= 7
        {
            alarms.extend(expiry("expiry", date.clone(), d));
        }
        if let (Some(ts), Some(d)) = (s.token_expiry, s.token_days())
            && d <= 7
        {
            alarms.extend(expiry("token", ts.to_string(), d));
        }
        if let (Some(u), Some(l)) = (s.used, s.limit)
            && near_limit(u, l)
        {
            alarms.extend(quota(
                "quota",
                u,
                l,
                format!(
                    "{l}:{unit}:{period}:{}",
                    reset.as_deref().unwrap_or_default()
                ),
            ));
        }
        if let Some(allowance) = s.muse {
            for (kind, period) in allowance.current(s.now) {
                if period.used_percent >= 90.0 {
                    let exceeded = period.used_percent >= 100.0;
                    alarms.push(Alarm {
                        kind,
                        threshold: period.resets_at_ms.to_string(),
                        level: if exceeded { "error" } else { "warning" },
                        title: match (kind, exceeded) {
                            ("muse_window", true) => "Muse Code 5 小时额度已用尽",
                            ("muse_window", false) => "Muse Code 5 小时额度已用至少 90%",
                            (_, true) => "Muse Code 周额度已用尽",
                            (_, false) => "Muse Code 周额度已用至少 90%",
                        },
                    });
                }
            }
        }
        if let Some(rate) = &s.rate {
            alarms.extend(quota(
                "rate",
                rate.limit - rate.remaining,
                rate.limit,
                format!("{}:{}", rate.limit, rate.resets_at),
            ));
        }
    }
    // Replacing only a changed threshold allocates a new episode id; unchanged
    // snapshots keep their delivery flag even after inbox retention pruning.
    let mut changed = false;
    for kind in [
        "expiry",
        "token",
        "quota",
        "rate",
        "muse_window",
        "muse_weekly",
    ] {
        let count = if let Some(a) = alarms.iter().find(|a| a.kind == kind) {
            c.prepare_cached("INSERT OR REPLACE INTO connection_reminders(connection_id,kind,threshold,level,title)
                SELECT ?1,?2,?3,?4,?5 WHERE NOT EXISTS(SELECT 1 FROM connection_reminders
                WHERE connection_id=?1 AND kind=?2 AND threshold=?3 AND level=?4 AND title=?5)")?
                .execute(params![id,kind,a.threshold,a.level,a.title])?
        } else {
            c.prepare_cached("DELETE FROM connection_reminders WHERE connection_id=?1 AND kind=?2")?
                .execute(params![id, kind])?
        };
        changed |= count != 0;
    }
    let health = s.health();
    if action.is_some() || changed {
        let mut detail = action.unwrap_or("提醒状态变化").to_owned();
        if !enabled {
            detail.push_str(" · 已停用");
        }
        if let Some(d) = date {
            let _ = write!(detail, " · 到期 {d}（UTC）");
        }
        if let Some(d) = row.get::<_, Option<String>>("token_date")? {
            let _ = write!(detail, " · 令牌到期 {d} UTC");
        }
        if let (Some(u), Some(l)) = (s.used, s.limit) {
            let _ = write!(detail, " · 已用 {u}/{l} {unit}");
        }
        if let Some(r) = s.rate {
            let _ = write!(detail, " · API 窗口剩余 {}/{} 次", r.remaining, r.limit);
        }
        for alarm in alarms {
            detail.push_str(" · ");
            detail.push_str(alarm.title);
        }
        c.execute("INSERT INTO connection_history(connection_id,status,health,detail,recorded_at) VALUES(?1,?2,?3,?4,?5)",params![id,s.status,health,detail,s.now])?;
        c.execute("DELETE FROM connection_history WHERE connection_id=?1 AND id <= (SELECT id FROM connection_history WHERE connection_id=?1 ORDER BY id DESC LIMIT 1 OFFSET 50)",[id])?;
    }
    Ok(health)
}

pub(super) async fn history(db: &Db, owner: i64, id: i64) -> Result<Vec<Value>, AppError> {
    db.with_conn(move |c|{
        let mut stmt=c.prepare("SELECT h.status,h.health,h.detail,h.recorded_at AS checked_at FROM connection_history h
            JOIN connections a ON a.id=h.connection_id WHERE a.user_id=?1 AND a.id=?2 ORDER BY h.id DESC LIMIT 20")?;
        Ok(stmt.query_map([owner,id],check_view)?.collect::<rusqlite::Result<_>>()?)
    }).await
}

pub(super) async fn deliver(db: &Db, owner: i64, id: i64) -> Result<(), AppError> {
    let events=db.with_conn(move |c| {
        let mut stmt=c.prepare("SELECT r.id,r.kind,r.level,r.title FROM connection_reminders r JOIN connections a ON a.id=r.connection_id
            WHERE a.user_id=?1 AND a.id=?2 AND a.enabled=1 AND r.delivered=0 ORDER BY r.id")?;
        Ok(stmt.query_map([owner,id],|row|{
            let episode:i64=row.get(0)?;
            let kind:String=row.get(1)?;
            let mut event=NewEvent::new(owner,&format!("connection.{kind}"),row.get::<_,String>(3)?,&row.get::<_,String>(2)?);
            event.connection_id=Some(id);
            event.detail=format!("服务账号 #{id} · 请在服务账号中核对当前状态与额度来源。");
            event.dedupe_key=format!("connection:{owner}:{id}:{episode}");
            Ok((episode,event))
        })?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await?;
    for (episode, event) in events {
        events::push(db, event).await?;
        db.with_conn(move |c| {
            c.execute("UPDATE connection_reminders SET delivered=1 WHERE id=?1 AND connection_id=?2 AND EXISTS(SELECT 1 FROM connections WHERE id=?2 AND user_id=?3)",[episode,id,owner])?;
            Ok(())
        }).await?;
    }
    Ok(())
}

pub(super) async fn notify(access: &Access, id: i64) {
    if access.allows("connections.read")
        && let Err(err) = deliver(&access.state.db, access.user_id, id).await
    {
        tracing::warn!(code = err.code(), "服务账号提醒写入失败");
    }
}

// Include accounts that were already over threshold before monitoring started.
// Integer division avoids overflow at the SQLite integer boundary.
const DUE:&str = "a.enabled=1 AND (
    a.expires_on <= date('now','+7 days') OR u.token_expires_at <= unixepoch()+604800
    OR (a.quota_used >= a.quota_limit - a.quota_limit/10 AND NOT EXISTS(
        SELECT 1 FROM connection_reminders r WHERE r.connection_id=a.id AND r.kind='quota'))
    OR EXISTS(SELECT 1 FROM connection_reminders r WHERE r.connection_id=a.id AND (r.delivered=0 OR r.kind IN ('rate','muse_window','muse_weekly'))))";

async fn tick(state: &AppState) -> Result<(), AppError> {
    let owners=state.db.with_conn(|c| {
        let mut stmt=c.prepare(&format!("SELECT DISTINCT user_id FROM connections a LEFT JOIN connection_usage u ON u.connection_id=a.id WHERE {DUE}"))?;
        Ok(stmt.query_map([],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await?;
    for owner in owners {
        let Ok(access) = user_access(state, owner).await else {
            continue;
        };
        if !access.allows("connections.read") {
            continue;
        }
        let pending=state.db.with_conn(move |c| {
            let tx=c.unchecked_transaction()?;
            let ids=tx.prepare(&format!("SELECT a.id FROM connections a LEFT JOIN connection_usage u ON u.connection_id=a.id WHERE user_id=?1 AND {DUE}"))?
                .query_map([owner],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for id in ids {observe(&tx,owner,id,None)?;}
            let pending=tx.prepare("SELECT DISTINCT connection_id FROM connection_reminders JOIN connections a ON a.id=connection_id WHERE a.user_id=?1 AND delivered=0")?
                .query_map([owner],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            tx.commit()?;
            Ok(pending)
        }).await;
        match pending {
            Ok(ids) => {
                for id in ids {
                    notify(&access, id).await;
                }
            }
            Err(err) => tracing::warn!(code = err.code(), "服务账号提醒扫描失败"),
        }
    }
    Ok(())
}

pub(super) fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(300));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Some(dir) =
                std::env::var_os("ZAOOK_MUSE_USAGE_DIR").map(std::path::PathBuf::from)
                && dir.is_absolute()
                && let Err(err) = muse::sync(&state, dir).await
            {
                tracing::warn!(code = err.code(), "Muse Code 用量同步失败");
            }
            if let Err(err) = tick(&state).await {
                tracing::warn!(code = err.code(), "服务账号提醒调度失败");
            }
        }
    });
}
