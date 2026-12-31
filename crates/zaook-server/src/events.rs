//! In-panel hub inbox: approval requests, run attention states and trigger fires.
//! Events stay in the local database and are scoped to a single user.

use axum::{
    Json, Router,
    extract::{Path, Query},
    routing::{get, post},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    api::{ApiResponse, AppState},
    db::Db,
    error::AppError,
    hub::Access,
    hub_common::{clip, not_found, now_unix},
};

const MAX_EVENTS_PER_USER: i64 = 500;
const MAX_TITLE: usize = 120;
const MAX_DETAIL: usize = 600;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/events", get(list_events))
        .route("/events/read-all", post(read_all))
        .route("/events/{id}/read", post(read_one))
}

/// New inbox entry. Most callers start with `NewEvent::new` and set related IDs.
#[derive(Debug, Clone)]
pub(crate) struct NewEvent {
    pub user_id: i64,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub level: String,
    pub bot_id: Option<i64>,
    pub run_id: Option<i64>,
    pub approval_id: Option<i64>,
    pub connection_id: Option<i64>,
    pub trigger_id: Option<i64>,
    /// Non-empty key suppresses duplicate events for the same user.
    pub dedupe_key: String,
}

impl NewEvent {
    pub(crate) fn new(user_id: i64, kind: &str, title: impl Into<String>, level: &str) -> Self {
        Self {
            user_id,
            kind: kind.to_string(),
            title: title.into(),
            detail: String::new(),
            level: level.to_string(),
            bot_id: None,
            run_id: None,
            approval_id: None,
            connection_id: None,
            trigger_id: None,
            dedupe_key: String::new(),
        }
    }
}

fn clean_level(level: &str) -> &'static str {
    match level {
        "warning" => "warning",
        "error" => "error",
        _ => "info",
    }
}

/// Persist an inbox entry. Failures are returned so callers can decide whether
/// the originating operation must still succeed (audit/inbox is not a lock).
pub(crate) async fn push(db: &Db, event: NewEvent) -> Result<(), AppError> {
    let title = clip(&event.title, MAX_TITLE);
    if title.is_empty() {
        return Ok(());
    }
    let detail = clip(&event.detail, MAX_DETAIL);
    let kind = clip(&event.kind, 64);
    let dedupe = clip(&event.dedupe_key, 160);
    let level = clean_level(&event.level);
    let now = now_unix();
    db.with_conn(move |conn| -> Result<(), AppError> {
        if !dedupe.is_empty() {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM hub_events WHERE user_id=?1 AND dedupe_key=?2)",
                params![event.user_id, dedupe],
                |row| row.get(0),
            )?;
            if exists {
                return Ok(());
            }
        }
        conn.execute(
            "INSERT INTO hub_events
             (user_id, kind, title, detail, level, bot_id, run_id, approval_id, connection_id, trigger_id, dedupe_key, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                event.user_id,
                kind,
                title,
                detail,
                level,
                event.bot_id,
                event.run_id,
                event.approval_id,
                event.connection_id,
                event.trigger_id,
                dedupe,
                now,
            ],
        )?;
        prune(conn, event.user_id)?;
        Ok(())
    })
    .await
}

fn prune(conn: &Connection, user_id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM hub_events
         WHERE user_id=?1 AND id <= (
             SELECT id FROM hub_events WHERE user_id=?1
             ORDER BY id DESC LIMIT 1 OFFSET ?2
         )",
        params![user_id, MAX_EVENTS_PER_USER],
    )?;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    #[serde(default)]
    unread: Option<bool>,
    #[serde(default)]
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct HubEvent {
    id: i64,
    kind: String,
    title: String,
    detail: String,
    level: String,
    bot_id: Option<i64>,
    run_id: Option<i64>,
    approval_id: Option<i64>,
    connection_id: Option<i64>,
    trigger_id: Option<i64>,
    read_at: Option<i64>,
    created_at: i64,
}

async fn unread_count(db: &Db, user_id: i64) -> Result<i64, AppError> {
    db.with_conn(move |conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM hub_events WHERE user_id=?1 AND read_at IS NULL",
            [user_id],
            |row| row.get(0),
        )?)
    })
    .await
}

async fn list_events(
    access: Access,
    Query(query): Query<EventsQuery>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let user_id = access.user_id;
    let unread = query.unread.unwrap_or(false);
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let (items, count) = access
        .state
        .db
        .with_conn(move |conn| -> Result<(Vec<HubEvent>, i64), AppError> {
            let mut stmt = conn.prepare(
                "SELECT id, kind, title, detail, level, bot_id, run_id, approval_id,
                        connection_id, trigger_id, read_at, created_at
                 FROM hub_events
                 WHERE user_id=?1 AND (?2 = 0 OR read_at IS NULL)
                 ORDER BY id DESC LIMIT ?3",
            )?;
            let items = stmt
                .query_map(params![user_id, i64::from(unread), limit], |row| {
                    Ok(HubEvent {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        title: row.get(2)?,
                        detail: row.get(3)?,
                        level: row.get(4)?,
                        bot_id: row.get(5)?,
                        run_id: row.get(6)?,
                        approval_id: row.get(7)?,
                        connection_id: row.get(8)?,
                        trigger_id: row.get(9)?,
                        read_at: row.get(10)?,
                        created_at: row.get(11)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM hub_events WHERE user_id=?1 AND read_at IS NULL",
                [user_id],
                |row| row.get(0),
            )?;
            Ok((items, count))
        })
        .await?;
    Ok(Json(ApiResponse {
        data: json!({ "items": items, "unread_count": count }),
    }))
}

async fn read_one(
    access: Access,
    Path(raw_id): Path<String>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let id = raw_id
        .parse::<i64>()
        .map_err(|_| AppError::Validation("无效的事件编号".into()))?;
    let user_id = access.user_id;
    let now = now_unix();
    let changed = access
        .state
        .db
        .with_conn(move |conn| -> Result<usize, AppError> {
            Ok(conn.execute(
                "UPDATE hub_events SET read_at=?1 WHERE id=?2 AND user_id=?3 AND read_at IS NULL",
                params![now, id, user_id],
            )?)
        })
        .await?;
    // Marking an already-read event is idempotent; unknown or foreign ids 404.
    if changed == 0 {
        let exists = access
            .state
            .db
            .with_conn(move |conn| -> Result<bool, AppError> {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM hub_events WHERE id=?1 AND user_id=?2)",
                    params![id, user_id],
                    |row| row.get(0),
                )?)
            })
            .await?;
        if !exists {
            return Err(not_found("event_not_found", "事件不存在"));
        }
    }
    let count = unread_count(&access.state.db, user_id).await?;
    Ok(Json(ApiResponse {
        data: json!({ "ok": true, "unread_count": count }),
    }))
}

async fn read_all(access: Access) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let user_id = access.user_id;
    let now = now_unix();
    let changed = access
        .state
        .db
        .with_conn(move |conn| -> Result<usize, AppError> {
            Ok(conn.execute(
                "UPDATE hub_events SET read_at=?1 WHERE user_id=?2 AND read_at IS NULL",
                params![now, user_id],
            )?)
        })
        .await?;
    let _ = changed;
    Ok(Json(ApiResponse {
        data: json!({ "ok": true, "unread_count": 0 }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    async fn test_db() -> Db {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.create_user("admin".into(), "!".into(), now_unix())
            .await
            .unwrap();
        db
    }

    #[tokio::test]
    async fn dedupe_and_unread_count_are_per_user() {
        let db = test_db().await;
        let second = db
            .create_user("second".into(), "!".into(), now_unix())
            .await
            .unwrap();
        assert_ne!(second, 1);

        let mut first = NewEvent::new(1, "run.finished", "巡检完成", "info");
        first.dedupe_key = "run:1".into();
        push(&db, first.clone()).await.unwrap();
        push(&db, first).await.unwrap();
        let mut other = NewEvent::new(second, "approval.requested", "待审批", "warning");
        other.dedupe_key = "run:1".into();
        push(&db, other).await.unwrap();

        let count: i64 = db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM hub_events WHERE user_id=1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(unread_count(&db, 1).await.unwrap(), 1);
        assert_eq!(unread_count(&db, second).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn pruning_keeps_newest_events_bounded() {
        let db = test_db().await;
        for index in 0..(MAX_EVENTS_PER_USER + 5) {
            let mut event = NewEvent::new(1, "run.finished", format!("event-{index}"), "info");
            event.detail = "x".into();
            push(&db, event).await.unwrap();
        }
        let seen: (i64, String) = db
            .with_conn(|conn| {
                let count: i64 =
                    conn.query_row("SELECT COUNT(*) FROM hub_events", [], |row| row.get(0))?;
                let oldest: String = conn.query_row(
                    "SELECT title FROM hub_events ORDER BY id LIMIT 1",
                    [],
                    |row| row.get(0),
                )?;
                Ok((count, oldest))
            })
            .await
            .unwrap();
        assert_eq!(seen.0, MAX_EVENTS_PER_USER);
        assert_eq!(seen.1, "event-5");
    }
}
