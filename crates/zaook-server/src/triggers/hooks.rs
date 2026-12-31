//! 面板内部 Webhook。调用方只能提供用于去重的事件编号，不能指定任务、工具或参数。
use axum::extract::DefaultBodyLimit;
use rusqlite::{Transaction, TransactionBehavior};

use super::{
    Access, ApiResponse, AppError, AppState, AxumPath, Connection, Deserialize, Json,
    JsonRejection, MAX_TRIGGERS_PER_BOT, OptionalExtension, Router, Serialize, StatusCode, Value,
    bot_owned, cooldown_active, default_cooldown, default_true, get, hub_not_found, json,
    json_body, now_unix, params, parse_id, post, validate_name, validate_task,
};
use crate::hub_common::{bad, sha256_hex};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/bots/{id}/hooks", get(list).post(create))
        .route("/bots/{id}/hooks/{hook_id}", post(update).delete(remove))
        .layer(DefaultBodyLimit::max(8192))
        .route(
            "/triggers/hooks/{id}/run",
            post(run).layer(DefaultBodyLimit::max(1024)),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    name: String,
    #[serde(default)]
    task: String,
    #[serde(default = "default_cooldown")]
    cooldown_secs: i64,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Serialize)]
struct Hook {
    id: i64,
    name: String,
    task: String,
    cooldown_secs: i64,
    enabled: bool,
    last_fired_at: Option<i64>,
    last_run_id: Option<i64>,
}

#[derive(Serialize)]
struct Hooks {
    items: Vec<Hook>,
    bot_enabled: bool,
    can_manage: bool,
    can_run: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    event_id: String,
}

impl Delivery {
    fn fingerprint(&self) -> Result<String, AppError> {
        if !(1..=128).contains(&self.event_id.len())
            || !self
                .event_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
        {
            return Err(bad(
                "invalid_event_id",
                "事件编号须为 1–128 位英文字母、数字或 . _ : -",
            ));
        }
        Ok(sha256_hex(&self.event_id))
    }
}

#[derive(Debug, Serialize)]
struct Receipt {
    run_id: Option<i64>,
    duplicate: bool,
}

fn not_found() -> AppError {
    hub_not_found("hook_not_found", "Webhook 或 Bot 不存在或无权访问")
}

async fn list(
    access: Access,
    AxumPath(raw): AxumPath<String>,
) -> Result<Json<ApiResponse<Hooks>>, AppError> {
    let bot_id = parse_id(&raw)?;
    let user_id = access.user_id;
    let (items, bot_enabled) = access
        .state
        .db
        .with_conn(move |conn| {
            let enabled = conn
                .query_row(
                    "SELECT enabled FROM bots WHERE id=?1 AND user_id=?2",
                    [bot_id, user_id],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?
                .ok_or_else(not_found)?;
            let mut stmt = conn.prepare(
                "SELECT h.id, h.name, h.task, h.cooldown_secs, h.enabled, e.claimed_at, e.run_id
             FROM bot_hooks h LEFT JOIN bot_hook_events e ON e.id=(
                 SELECT id FROM bot_hook_events WHERE hook_id=h.id ORDER BY id DESC LIMIT 1
             ) WHERE h.bot_id=?1 AND h.user_id=?2 ORDER BY h.id DESC",
            )?;
            let items = stmt
                .query_map([bot_id, user_id], |row| {
                    Ok(Hook {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        task: row.get(2)?,
                        cooldown_secs: row.get(3)?,
                        enabled: row.get(4)?,
                        last_fired_at: row.get(5)?,
                        last_run_id: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((items, enabled))
        })
        .await?;
    Ok(Json(ApiResponse {
        data: Hooks {
            items,
            bot_enabled,
            can_manage: access.allows("bots.manage"),
            can_run: access.allows("bots.run"),
        },
    }))
}

fn save(
    conn: &Connection,
    user_id: i64,
    bot_id: i64,
    id: Option<i64>,
    settings: &Settings,
) -> Result<i64, AppError> {
    let name = validate_name(&settings.name)?;
    let task = validate_task(&settings.task, settings.cooldown_secs)?;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if !bot_owned(&tx, user_id, bot_id)? {
        return Err(not_found());
    }
    let changed = if let Some(id) = id {
        tx.execute(
            "UPDATE bot_hooks SET name=?1, task=?2, cooldown_secs=?3, enabled=?4
             WHERE id=?5 AND bot_id=?6 AND user_id=?7",
            params![
                name,
                task,
                settings.cooldown_secs,
                settings.enabled,
                id,
                bot_id,
                user_id
            ],
        )
    } else {
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM bot_hooks WHERE bot_id=?1",
            [bot_id],
            |row| row.get(0),
        )?;
        if count >= MAX_TRIGGERS_PER_BOT {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "hook_limit_reached",
                format!("每个 Bot 最多创建 {MAX_TRIGGERS_PER_BOT} 个 Webhook"),
            ));
        }
        tx.execute(
            "INSERT INTO bot_hooks (name, task, cooldown_secs, enabled, bot_id, user_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                name,
                task,
                settings.cooldown_secs,
                settings.enabled,
                bot_id,
                user_id
            ],
        )
    }
    .map_err(|err| {
        if let rusqlite::Error::SqliteFailure(e, _) = &err
            && e.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
        {
            AppError::api(
                StatusCode::CONFLICT,
                "hook_name_exists",
                "该 Bot 已有同名 Webhook",
            )
        } else {
            err.into()
        }
    })?;
    if changed == 0 {
        return Err(not_found());
    }
    let id = id.unwrap_or_else(|| tx.last_insert_rowid());
    tx.commit()?;
    Ok(id)
}

type Reply = Result<Json<ApiResponse<Value>>, AppError>;

async fn create(
    access: Access,
    AxumPath(raw): AxumPath<String>,
    payload: Result<Json<Settings>, JsonRejection>,
) -> Reply {
    store(access, parse_id(&raw)?, None, json_body(payload)?).await
}

async fn update(
    access: Access,
    AxumPath((bot, hook)): AxumPath<(String, String)>,
    payload: Result<Json<Settings>, JsonRejection>,
) -> Reply {
    store(
        access,
        parse_id(&bot)?,
        Some(parse_id(&hook)?),
        json_body(payload)?,
    )
    .await
}

async fn store(access: Access, bot_id: i64, id: Option<i64>, settings: Settings) -> Reply {
    let user_id = access.user_id;
    let action = if id.is_some() {
        "bot.hook.update"
    } else {
        "bot.hook.create"
    };
    let detail = json!({"bot_id": bot_id, "enabled": settings.enabled, "cooldown_secs": settings.cooldown_secs});
    let id = access
        .state
        .db
        .with_conn(move |conn| save(conn, user_id, bot_id, id, &settings))
        .await?;
    access
        .audit(action, &id.to_string(), "success", detail)
        .await;
    Ok(Json(ApiResponse {
        data: json!({"id": id}),
    }))
}

async fn remove(access: Access, AxumPath((bot, hook)): AxumPath<(String, String)>) -> Reply {
    let (bot_id, id, user_id) = (parse_id(&bot)?, parse_id(&hook)?, access.user_id);
    access
        .state
        .db
        .with_conn(move |conn| {
            if conn.execute(
                "DELETE FROM bot_hooks WHERE id=?1 AND bot_id=?2 AND user_id=?3
             AND EXISTS (SELECT 1 FROM bots WHERE id=?2 AND user_id=?3)",
                [id, bot_id, user_id],
            )? == 0
            {
                return Err(not_found());
            }
            Ok(())
        })
        .await?;
    access
        .audit(
            "bot.hook.delete",
            &id.to_string(),
            "success",
            json!({"bot_id": bot_id}),
        )
        .await;
    Ok(Json(ApiResponse {
        data: json!({"ok": true}),
    }))
}

#[derive(Debug)]
enum Claim {
    Duplicate(Option<i64>),
    Start {
        event: i64,
        bot_id: i64,
        task: String,
    },
}

// The committed receipt is both the idempotency key and the cooldown reservation.
// Never pass the receipt or any caller-controlled field to the Bot runner.
fn claim(
    conn: &Connection,
    user_id: i64,
    id: i64,
    hash: &str,
    now: i64,
) -> Result<Claim, AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let (bot_id, enabled, bot_enabled, cooldown, task) = tx
        .query_row(
            "SELECT h.bot_id, h.enabled, b.enabled, h.cooldown_secs,
                CASE WHEN h.task='' THEN 'Webhook 巡检：' || h.name ELSE h.task END
         FROM bot_hooks h JOIN bots b ON b.id=h.bot_id AND b.user_id=h.user_id
         WHERE h.id=?1 AND h.user_id=?2",
            [id, user_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(not_found)?;
    if !enabled || !bot_enabled {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "hook_disabled",
            "Webhook 或 Bot 已停用",
        ));
    }
    if let Some(run_id) = tx
        .query_row(
            "SELECT run_id FROM bot_hook_events WHERE hook_id=?1 AND event_hash=?2",
            params![id, hash],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(Claim::Duplicate(run_id));
    }
    let last = tx
        .query_row(
            "SELECT e.claimed_at, r.status IN ('queued','running','waiting_approval')
         FROM bot_hook_events e LEFT JOIN bot_runs r
           ON r.id=e.run_id AND r.bot_id=?2 AND r.user_id=?3
         WHERE e.hook_id=?1 ORDER BY e.id DESC LIMIT 1",
            [id, bot_id, user_id],
            |r| Ok((r.get(0)?, r.get::<_, Option<bool>>(1)?)),
        )
        .optional()?;
    if let Some((at, active)) = last {
        if cooldown_active(Some(at), cooldown, now) {
            return Err(AppError::api(
                StatusCode::TOO_MANY_REQUESTS,
                "hook_cooldown",
                "Webhook 冷却中，请稍后重试",
            ));
        }
        if active == Some(true) {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "hook_busy",
                "该 Webhook 的上次任务尚未结束",
            ));
        }
    }
    tx.execute(
        "INSERT INTO bot_hook_events (hook_id, event_hash, claimed_at) VALUES (?1, ?2, ?3)",
        params![id, hash, now],
    )?;
    let event = tx.last_insert_rowid();
    tx.commit()?;
    Ok(Claim::Start {
        event,
        bot_id,
        task,
    })
}

fn finish(conn: &Connection, event: i64, run_id: Option<i64>) -> Result<(), AppError> {
    if let Some(run_id) = run_id {
        conn.execute(
            "UPDATE bot_hook_events SET run_id=?1 WHERE id=?2",
            [run_id, event],
        )?;
    } else {
        // A definitive rejection must not consume the event or start a cooldown.
        conn.execute(
            "DELETE FROM bot_hook_events WHERE id=?1 AND run_id IS NULL",
            [event],
        )?;
    }
    Ok(())
}

async fn dispatch(access: &Access, id: i64, hash: String) -> Result<Receipt, AppError> {
    let user_id = access.user_id;
    let state = &access.state;
    if !crate::hub::user_access(state, user_id)
        .await?
        .allows("bots.run")
    {
        return Err(AppError::forbidden(
            "hook_forbidden",
            "当前账号无权运行 Bot".into(),
        ));
    }
    let claimed = state
        .db
        .with_conn(move |conn| claim(conn, user_id, id, &hash, now_unix()))
        .await?;
    let (event, bot_id, task) = match claimed {
        Claim::Duplicate(run_id) => {
            return Ok(Receipt {
                run_id,
                duplicate: true,
            });
        }
        Claim::Start {
            event,
            bot_id,
            task,
        } => (event, bot_id, task),
    };
    let result = match crate::bots::start_triggered_run(
        state, user_id, bot_id, None, "webhook", &task,
    )
    .await
    {
        Ok(Some(run)) => Ok(run.id),
        Ok(None) => Err(AppError::api(
            StatusCode::CONFLICT,
            "hook_unavailable",
            "已有任务正在执行或 Bot 没有可用的只读工具",
        )),
        Err(error) => Err(error),
    };
    let run_id = result.as_ref().ok().copied();
    state
        .db
        .with_conn(move |conn| finish(conn, event, run_id))
        .await?;
    Ok(Receipt {
        run_id: Some(result?),
        duplicate: false,
    })
}

async fn run(
    access: Access,
    AxumPath(raw): AxumPath<String>,
    payload: Result<Json<Delivery>, JsonRejection>,
) -> Result<Json<ApiResponse<Receipt>>, AppError> {
    let id = parse_id(&raw)?;
    let Json(delivery) = payload.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            AppError::api(
                StatusCode::PAYLOAD_TOO_LARGE,
                "hook_body_too_large",
                "Webhook 请求体不能超过 1024 字节",
            )
        } else {
            bad("invalid_hook_body", "请提交仅含 event_id 的 JSON 对象")
        }
    })?;
    let hash = delivery.fingerprint()?;
    // A disconnected client must not abandon a reservation or cancel a started run.
    tokio::spawn(async move {
        let result = dispatch(&access, id, hash).await;
        let (status, detail) = match &result {
            Ok(receipt) => ("success", json!(receipt)),
            Err(err) => ("failure", json!({"reason": err.code()})),
        };
        access
            .audit("bot.hook.run", &id.to_string(), status, detail)
            .await;
        result.map(|data| Json(ApiResponse { data }))
    })
    .await
    .map_err(|err| AppError::Internal(format!("Webhook 调度异常：{err}")))?
}

#[cfg(test)]
mod tests;
