//! 个人 Bot 触发器：定时、健康检查、面板 Webhook、手动立即执行及调度器。
//!
//! 触发器完全按个人会话归属隔离；健康检查项受所有者当前角色权限约束，
//! 调度执行沿用 `bots::start_triggered_run` 的会话复用、审批与并发保护。

mod hooks;

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, json_body},
    error::AppError,
    hub::Access,
    hub_common::{bad, default_true, encode, not_found as hub_not_found, now_unix, parse_id},
};

const MAX_TRIGGERS_PER_BOT: i64 = 10;
const MAX_NAME: usize = 64;
const MAX_TASK: usize = 500;
const MIN_INTERVAL_SECS: i64 = 300;
const MAX_INTERVAL_SECS: i64 = 2_592_000;
const MIN_COOLDOWN_SECS: i64 = 60;
const MAX_COOLDOWN_SECS: i64 = 86_400;
const DEFAULT_COOLDOWN_SECS: i64 = 1800;
const DEFAULT_INTERVAL_SECS: i64 = 3600;
const SCHEDULER_TICK_SECS: u64 = 30;
const SCHEDULER_START_DELAY_SECS: u64 = 5;

const TRIGGER_COLUMNS: &str = "id, bot_id, name, kind, enabled, interval_secs, check_ids_json, \
    condition, cooldown_secs, task, last_fired_at, next_run_at, created_at, updated_at, user_id";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/bots/{id}/triggers",
            get(list_triggers).post(create_trigger),
        )
        .route("/triggers/{id}", put(update_trigger).delete(delete_trigger))
        .route("/triggers/{id}/run", post(run_trigger))
        .merge(hooks::routes())
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Trigger {
    pub id: i64,
    pub bot_id: i64,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub interval_secs: Option<i64>,
    pub check_ids: Vec<String>,
    pub condition: String,
    pub cooldown_secs: i64,
    pub task: String,
    pub last_fired_at: Option<i64>,
    pub next_run_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing)]
    pub user_id: i64,
}

#[derive(Debug, Deserialize)]
struct TriggerInput {
    name: String,
    kind: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    interval_secs: Option<i64>,
    #[serde(default)]
    check_ids: Vec<String>,
    #[serde(default = "default_condition")]
    condition: String,
    #[serde(default = "default_cooldown")]
    cooldown_secs: i64,
    #[serde(default)]
    task: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Validated {
    name: String,
    kind: &'static str,
    enabled: bool,
    interval_secs: Option<i64>,
    check_ids: Vec<String>,
    condition: &'static str,
    cooldown_secs: i64,
    task: String,
}

#[derive(Debug, Serialize)]
struct TriggerListData {
    items: Vec<Trigger>,
}

#[derive(Debug, Serialize)]
struct ManualRunData {
    run_id: Option<i64>,
    skipped: Option<String>,
}

fn default_condition() -> String {
    "any_alert".into()
}

fn default_cooldown() -> i64 {
    DEFAULT_COOLDOWN_SECS
}

fn trigger_not_found() -> AppError {
    hub_not_found("trigger_not_found", "触发器或 Bot 不存在或无权访问")
}

fn map_trigger_error(err: rusqlite::Error) -> AppError {
    if let rusqlite::Error::SqliteFailure(sqlite, Some(message)) = &err
        && sqlite.code == rusqlite::ErrorCode::ConstraintViolation
        && message.contains("bot_triggers.bot_id, bot_triggers.name")
    {
        return AppError::api(
            StatusCode::CONFLICT,
            "trigger_name_exists",
            "该 Bot 下已存在同名触发器",
        );
    }
    err.into()
}

fn validate_name(name: &str) -> Result<&str, AppError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(bad(
            "invalid_trigger_name",
            format!("触发器名称不能为空且不超过 {MAX_NAME} 字"),
        ));
    }
    Ok(name)
}

fn validate_task(task: &str, cooldown_secs: i64) -> Result<&str, AppError> {
    if !(MIN_COOLDOWN_SECS..=MAX_COOLDOWN_SECS).contains(&cooldown_secs) {
        return Err(bad(
            "invalid_cooldown",
            format!("冷却时间需在 {MIN_COOLDOWN_SECS}..={MAX_COOLDOWN_SECS} 秒之间"),
        ));
    }
    let task = task.trim();
    if task.chars().count() > MAX_TASK {
        return Err(bad(
            "invalid_task",
            format!("任务描述不能超过 {MAX_TASK} 字"),
        ));
    }
    Ok(task)
}

/// Pure validation of a submitted trigger against the known check catalog and
/// the owner's current permissions.
fn validate(input: &TriggerInput, allows: impl Fn(&str) -> bool) -> Result<Validated, AppError> {
    let name = validate_name(&input.name)?;
    let kind = match input.kind.as_str() {
        "interval" => "interval",
        "health" => "health",
        _ => return Err(bad("invalid_trigger_kind", "触发器类型无效")),
    };
    let condition = match input.condition.as_str() {
        "any_alert" => "any_alert",
        "any_critical" => "any_critical",
        _ => return Err(bad("invalid_trigger_condition", "健康检查条件无效")),
    };
    let task = validate_task(&input.task, input.cooldown_secs)?;
    let (interval_secs, check_ids) = if kind == "interval" {
        let secs = input
            .interval_secs
            .ok_or_else(|| bad("invalid_interval", "请填写触发间隔"))?;
        if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&secs) {
            return Err(bad(
                "invalid_interval",
                format!("触发间隔需在 {MIN_INTERVAL_SECS}..={MAX_INTERVAL_SECS} 秒之间"),
            ));
        }
        (Some(secs), Vec::new())
    } else {
        if input.check_ids.is_empty() {
            return Err(bad("invalid_check_ids", "请至少选择一项健康检查"));
        }
        let mut ids: Vec<String> = Vec::new();
        for raw in &input.check_ids {
            let id = raw.trim();
            let Some((_, _, permission)) = crate::health_center::CHECKS
                .iter()
                .find(|(check, _, _)| *check == id)
            else {
                return Err(bad("invalid_check_ids", "健康检查项无效"));
            };
            if !allows(permission) {
                return Err(AppError::forbidden(
                    "health_check_forbidden",
                    "无权执行所选检查".into(),
                ));
            }
            let owned = id.to_string();
            if !ids.contains(&owned) {
                ids.push(owned);
            }
        }
        (None, ids)
    };
    Ok(Validated {
        name: name.to_string(),
        kind,
        enabled: input.enabled,
        interval_secs,
        check_ids,
        condition,
        cooldown_secs: input.cooldown_secs,
        task: task.to_string(),
    })
}

/// Interval triggers fire only when `next_run_at` is set and has elapsed;
/// health triggers are schedule-independent and evaluated by their condition.
fn due(kind: &str, next_run_at: Option<i64>, now: i64) -> bool {
    if kind == "health" {
        return true;
    }
    next_run_at.is_some_and(|at| at <= now)
}

fn cooldown_active(last_fired_at: Option<i64>, cooldown_secs: i64, now: i64) -> bool {
    last_fired_at.is_some_and(|at| at.saturating_add(cooldown_secs) > now)
}

fn health_condition_met(condition: &str, statuses: &[&str]) -> bool {
    match condition {
        "any_critical" => statuses.contains(&"critical"),
        "any_alert" => statuses
            .iter()
            .any(|status| *status == "warning" || *status == "critical"),
        _ => false,
    }
}

fn run_task(name: &str, task: &str, manual: bool) -> String {
    let custom = task.trim();
    if !custom.is_empty() {
        return custom.to_string();
    }
    let prefix = if manual {
        "手动巡检"
    } else {
        "自动巡检"
    };
    format!("{prefix}：{name}")
}

fn trigger_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Trigger> {
    let check_ids_raw: String = row.get(6)?;
    let enabled: i64 = row.get(4)?;
    Ok(Trigger {
        id: row.get(0)?,
        bot_id: row.get(1)?,
        name: row.get(2)?,
        kind: row.get(3)?,
        enabled: enabled != 0,
        interval_secs: row.get(5)?,
        check_ids: serde_json::from_str(&check_ids_raw).unwrap_or_default(),
        condition: row.get(7)?,
        cooldown_secs: row.get(8)?,
        task: row.get(9)?,
        last_fired_at: row.get(10)?,
        next_run_at: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        user_id: row.get(14)?,
    })
}

fn load_trigger(conn: &Connection, user_id: i64, id: i64) -> Result<Option<Trigger>, AppError> {
    Ok(conn
        .query_row(
            &format!("SELECT {TRIGGER_COLUMNS} FROM bot_triggers WHERE id=?1 AND user_id=?2"),
            params![id, user_id],
            trigger_from_row,
        )
        .optional()?)
}

fn list_bot_triggers(
    conn: &Connection,
    user_id: i64,
    bot_id: i64,
) -> Result<Vec<Trigger>, AppError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TRIGGER_COLUMNS} FROM bot_triggers WHERE user_id=?1 AND bot_id=?2 ORDER BY id"
    ))?;
    let items = stmt
        .query_map(params![user_id, bot_id], trigger_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

fn prefixed_columns(alias: &str) -> String {
    TRIGGER_COLUMNS
        .split(", ")
        .map(|column| format!("{alias}.{column}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Enabled triggers whose bot is also enabled and owned by the same user.
fn load_due_triggers(conn: &Connection) -> Result<Vec<Trigger>, AppError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM bot_triggers t \
         JOIN bots b ON b.id = t.bot_id AND b.user_id = t.user_id AND b.enabled = 1 \
         WHERE t.enabled = 1 ORDER BY t.id",
        prefixed_columns("t")
    ))?;
    let items = stmt
        .query_map([], trigger_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

fn bot_owned(conn: &Connection, user_id: i64, bot_id: i64) -> Result<bool, AppError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM bots WHERE id=?1 AND user_id=?2",
            params![bot_id, user_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn count_bot_triggers(conn: &Connection, user_id: i64, bot_id: i64) -> Result<i64, AppError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM bot_triggers WHERE bot_id=?1 AND user_id=?2",
        params![bot_id, user_id],
        |row| row.get(0),
    )?)
}

#[derive(Clone, Copy)]
struct Preflight {
    id: i64,
    user_id: i64,
    health: bool,
    next_run_at: Option<i64>,
    last_fired_at: Option<i64>,
    cooldown_secs: i64,
}

impl From<&Trigger> for Preflight {
    fn from(trigger: &Trigger) -> Self {
        Self {
            id: trigger.id,
            user_id: trigger.user_id,
            health: trigger.kind == "health",
            next_run_at: trigger.next_run_at,
            last_fired_at: trigger.last_fired_at,
            cooldown_secs: trigger.cooldown_secs,
        }
    }
}

/// Cheap gates evaluated before any health inspection or run start.
fn ready_to_fire(conn: &Connection, preflight: Preflight, now: i64) -> Result<bool, AppError> {
    if !due(
        if preflight.health {
            "health"
        } else {
            "interval"
        },
        preflight.next_run_at,
        now,
    ) || cooldown_active(preflight.last_fired_at, preflight.cooldown_secs, now)
    {
        return Ok(false);
    }
    if preflight.health {
        let active: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_runs r \
             JOIN bot_triggers t ON t.session_id = r.session_id AND t.user_id = r.user_id \
             WHERE t.id=?1 AND t.user_id=?2 \
             AND r.status IN ('running','queued','waiting_approval'))",
            params![preflight.id, preflight.user_id],
            |row| row.get(0),
        )?;
        if active {
            return Ok(false);
        }
    }
    Ok(true)
}

fn insert_trigger(
    conn: &Connection,
    user_id: i64,
    bot_id: i64,
    valid: &Validated,
    now: i64,
) -> Result<Trigger, AppError> {
    if !bot_owned(conn, user_id, bot_id)? {
        return Err(trigger_not_found());
    }
    let next_run_at = if valid.kind == "interval" {
        Some(now.saturating_add(valid.interval_secs.unwrap_or(DEFAULT_INTERVAL_SECS)))
    } else {
        None
    };
    conn.execute(
        "INSERT INTO bot_triggers (user_id, bot_id, name, kind, enabled, interval_secs, \
         check_ids_json, condition, cooldown_secs, task, next_run_at, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
        params![
            user_id,
            bot_id,
            valid.name,
            valid.kind,
            i64::from(valid.enabled),
            valid.interval_secs,
            encode(&valid.check_ids)?,
            valid.condition,
            valid.cooldown_secs,
            valid.task,
            next_run_at,
            now,
        ],
    )
    .map_err(map_trigger_error)?;
    let id = conn.last_insert_rowid();
    load_trigger(conn, user_id, id)?.ok_or_else(trigger_not_found)
}

fn replace_trigger(
    conn: &Connection,
    user_id: i64,
    id: i64,
    valid: &Validated,
    now: i64,
) -> Result<Option<Trigger>, AppError> {
    let Some(existing) = load_trigger(conn, user_id, id)? else {
        return Ok(None);
    };
    let next_run_at = if !valid.enabled || valid.kind == "health" {
        None
    } else if existing.next_run_at.is_none()
        || !existing.enabled
        || existing.interval_secs != valid.interval_secs
    {
        Some(now.saturating_add(valid.interval_secs.unwrap_or(DEFAULT_INTERVAL_SECS)))
    } else {
        existing.next_run_at
    };
    conn.execute(
        "UPDATE bot_triggers SET name=?1, kind=?2, enabled=?3, interval_secs=?4, \
         check_ids_json=?5, condition=?6, cooldown_secs=?7, task=?8, next_run_at=?9, \
         updated_at=?10 WHERE id=?11 AND user_id=?12",
        params![
            valid.name,
            valid.kind,
            i64::from(valid.enabled),
            valid.interval_secs,
            encode(&valid.check_ids)?,
            valid.condition,
            valid.cooldown_secs,
            valid.task,
            next_run_at,
            now,
            id,
            user_id,
        ],
    )
    .map_err(map_trigger_error)?;
    load_trigger(conn, user_id, id)
}

fn remove_trigger_row(
    conn: &Connection,
    user_id: i64,
    id: i64,
) -> Result<Option<Trigger>, AppError> {
    let Some(trigger) = load_trigger(conn, user_id, id)? else {
        return Ok(None);
    };
    conn.execute(
        "DELETE FROM bot_triggers WHERE id=?1 AND user_id=?2",
        params![id, user_id],
    )?;
    Ok(Some(trigger))
}

fn update_trigger_state(
    conn: &Connection,
    id: i64,
    last_fired_at: Option<i64>,
    next_run_at: Option<i64>,
) -> Result<(), AppError> {
    conn.execute(
        "UPDATE bot_triggers SET last_fired_at=?2, next_run_at=?3 WHERE id=?1",
        params![id, last_fired_at, next_run_at],
    )?;
    Ok(())
}

fn audit_detail(trigger: &Trigger) -> Value {
    json!({
        "bot_id": trigger.bot_id,
        "name": trigger.name,
        "kind": trigger.kind,
        "enabled": trigger.enabled,
        "interval_secs": trigger.interval_secs,
        "check_ids": trigger.check_ids,
        "condition": trigger.condition,
        "cooldown_secs": trigger.cooldown_secs,
    })
}

async fn list_triggers(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<TriggerListData>>, AppError> {
    let bot_id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let items = access
        .state
        .db
        .with_conn(move |conn| -> Result<Vec<Trigger>, AppError> {
            if !bot_owned(conn, user_id, bot_id)? {
                return Err(trigger_not_found());
            }
            list_bot_triggers(conn, user_id, bot_id)
        })
        .await?;
    Ok(Json(ApiResponse {
        data: TriggerListData { items },
    }))
}

async fn create_trigger(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<TriggerInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Trigger>>, AppError> {
    let bot_id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let owner = crate::hub::user_access(&access.state, access.user_id).await?;
    let valid = validate(&input, |permission| owner.allows(permission))?;
    let now = now_unix();
    let (state, user_id) = (access.state.clone(), access.user_id);
    let trigger = state
        .db
        .with_conn(move |conn| -> Result<Trigger, AppError> {
            if !bot_owned(conn, user_id, bot_id)? {
                return Err(trigger_not_found());
            }
            if count_bot_triggers(conn, user_id, bot_id)? >= MAX_TRIGGERS_PER_BOT {
                return Err(AppError::api(
                    StatusCode::CONFLICT,
                    "trigger_limit_reached",
                    format!("每个 Bot 最多创建 {MAX_TRIGGERS_PER_BOT} 个触发器"),
                ));
            }
            insert_trigger(conn, user_id, bot_id, &valid, now)
        })
        .await?;
    access
        .audit(
            "bot.trigger.create",
            &trigger.id.to_string(),
            "success",
            audit_detail(&trigger),
        )
        .await;
    Ok(Json(ApiResponse { data: trigger }))
}

async fn update_trigger(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<TriggerInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Trigger>>, AppError> {
    let id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let owner = crate::hub::user_access(&access.state, access.user_id).await?;
    let valid = validate(&input, |permission| owner.allows(permission))?;
    let now = now_unix();
    let (state, user_id) = (access.state.clone(), access.user_id);
    let trigger = state
        .db
        .with_conn(move |conn| -> Result<Trigger, AppError> {
            replace_trigger(conn, user_id, id, &valid, now)?.ok_or_else(trigger_not_found)
        })
        .await?;
    access
        .audit(
            "bot.trigger.update",
            &trigger.id.to_string(),
            "success",
            audit_detail(&trigger),
        )
        .await;
    Ok(Json(ApiResponse { data: trigger }))
}

async fn delete_trigger(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let id = parse_id(&raw_id)?;
    let (state, user_id) = (access.state.clone(), access.user_id);
    let trigger = state
        .db
        .with_conn(move |conn| -> Result<Trigger, AppError> {
            remove_trigger_row(conn, user_id, id)?.ok_or_else(trigger_not_found)
        })
        .await?;
    access
        .audit(
            "bot.trigger.delete",
            &trigger.id.to_string(),
            "success",
            audit_detail(&trigger),
        )
        .await;
    Ok(Json(ApiResponse {
        data: json!({ "ok": true }),
    }))
}

async fn run_trigger(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<ManualRunData>>, AppError> {
    let id = parse_id(&raw_id)?;
    let (state, user_id) = (access.state.clone(), access.user_id);
    let trigger = state
        .db
        .with_conn(move |conn| -> Result<Trigger, AppError> {
            load_trigger(conn, user_id, id)?.ok_or_else(trigger_not_found)
        })
        .await?;
    let task = run_task(&trigger.name, &trigger.task, true);
    let result = crate::bots::start_triggered_run(
        &state,
        user_id,
        trigger.bot_id,
        Some(trigger.id),
        "manual",
        &task,
    )
    .await;
    let data = match result {
        Ok(Some(run)) => ManualRunData {
            run_id: Some(run.id),
            skipped: None,
        },
        Ok(None) => ManualRunData {
            run_id: None,
            skipped: Some("已有运行中的任务或 Bot 无可用工具".into()),
        },
        Err(error) => {
            access
                .audit(
                    "bot.trigger.run",
                    &trigger.id.to_string(),
                    "failure",
                    json!({"reason": error.code()}),
                )
                .await;
            return Err(error);
        }
    };
    access
        .audit(
            "bot.trigger.run",
            &trigger.id.to_string(),
            "success",
            json!({"run_id": data.run_id, "skipped": data.skipped}),
        )
        .await;
    Ok(Json(ApiResponse { data }))
}

/// Periodic maintenance: expire stale approvals and evaluate scheduled triggers.
/// Runs on its own task; errors are logged and never abort the loop.
pub(crate) fn spawn_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(SCHEDULER_TICK_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tokio::time::sleep(std::time::Duration::from_secs(SCHEDULER_START_DELAY_SECS)).await;
        loop {
            if let Err(error) = crate::bots::expire_approvals(&state.db).await {
                tracing::debug!(code = error.code(), "过期审批清理失败");
            }
            tick(&state).await;
            ticker.tick().await;
        }
    });
}

async fn refresh_trigger_state(
    state: &AppState,
    trigger_id: i64,
    last_fired_at: Option<i64>,
    next_run_at: Option<i64>,
    message: &'static str,
) {
    if let Err(error) = state
        .db
        .with_conn(move |conn| update_trigger_state(conn, trigger_id, last_fired_at, next_run_at))
        .await
    {
        tracing::debug!(trigger_id, code = error.code(), "{message}");
    }
}

/// One scheduler pass. Safe to call directly from tests without waiting.
pub(crate) async fn tick(state: &AppState) {
    let now = now_unix();
    let triggers = match state.db.with_conn(load_due_triggers).await {
        Ok(items) => items,
        Err(error) => {
            tracing::debug!(code = error.code(), "触发器列表读取失败");
            return;
        }
    };
    for trigger in triggers {
        let trigger_id = trigger.id;
        let preflight = Preflight::from(&trigger);
        let ready = state
            .db
            .with_conn(move |conn| ready_to_fire(conn, preflight, now))
            .await;
        match ready {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                tracing::debug!(trigger_id, code = error.code(), "触发器执行门槛读取失败");
                continue;
            }
        }
        if trigger.kind == "health" {
            let access = match crate::hub::user_access(state, trigger.user_id).await {
                Ok(access) => access,
                Err(error) => {
                    tracing::debug!(
                        trigger_id = trigger.id,
                        code = error.code(),
                        "触发器所有者权限读取失败"
                    );
                    continue;
                }
            };
            let items = match crate::health_center::inspect(&access, &trigger.check_ids).await {
                Ok(items) => items,
                Err(error) => {
                    tracing::debug!(
                        trigger_id = trigger.id,
                        code = error.code(),
                        "触发器健康检查被跳过"
                    );
                    continue;
                }
            };
            let statuses: Vec<&str> = items.iter().map(|item| item.status.as_str()).collect();
            if !health_condition_met(&trigger.condition, &statuses) {
                continue;
            }
        }
        let user_id = trigger.user_id;
        let bot_id = trigger.bot_id;
        let trigger_kind = if trigger.kind == "interval" {
            "schedule"
        } else {
            "health"
        };
        let task = run_task(&trigger.name, &trigger.task, false);
        let next_run_at = if trigger.kind == "interval" {
            Some(now.saturating_add(trigger.interval_secs.unwrap_or(DEFAULT_INTERVAL_SECS)))
        } else {
            None
        };
        let last_fired_at = trigger.last_fired_at;
        let result = crate::bots::start_triggered_run(
            state,
            user_id,
            bot_id,
            Some(trigger_id),
            trigger_kind,
            &task,
        )
        .await;
        match result {
            Ok(Some(run)) => {
                refresh_trigger_state(
                    state,
                    trigger_id,
                    Some(now),
                    next_run_at,
                    "触发器状态更新失败",
                )
                .await;
                let mut event = crate::events::NewEvent::new(
                    user_id,
                    "trigger.fired",
                    format!("定时巡检已发起：{}", trigger.name),
                    "info",
                );
                event.bot_id = Some(bot_id);
                event.run_id = Some(run.id);
                event.trigger_id = Some(trigger_id);
                if let Err(error) = crate::events::push(&state.db, event).await {
                    tracing::debug!(trigger_id, code = error.code(), "触发器提醒写入失败");
                }
            }
            Ok(None) => {
                if trigger.kind == "interval" {
                    refresh_trigger_state(
                        state,
                        trigger_id,
                        last_fired_at,
                        next_run_at,
                        "触发器下次执行时间更新失败",
                    )
                    .await;
                }
            }
            Err(error) => {
                tracing::debug!(trigger_id, code = error.code(), "触发执行失败");
                if trigger.kind == "interval" {
                    refresh_trigger_state(
                        state,
                        trigger_id,
                        last_fired_at,
                        next_run_at,
                        "触发器下次执行时间更新失败",
                    )
                    .await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use crate::db::Db;

    fn input(name: &str, kind: &str) -> TriggerInput {
        TriggerInput {
            name: name.into(),
            kind: kind.into(),
            enabled: true,
            interval_secs: Some(3600),
            check_ids: vec!["system.health.read".into()],
            condition: "any_alert".into(),
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            task: String::new(),
        }
    }

    fn interval_valid(name: &str, secs: i64) -> Validated {
        let mut data = input(name, "interval");
        data.interval_secs = Some(secs);
        validate(&data, |_| true).unwrap()
    }

    pub(super) async fn test_db() -> Db {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.create_user("owner".into(), "!".into(), now_unix())
            .await
            .unwrap();
        db.create_user("other".into(), "!".into(), now_unix())
            .await
            .unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO bots (user_id, name, enabled, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)",
                params![1, "owner-bot", now_unix()],
            )?;
            conn.execute(
                "INSERT INTO bots (user_id, name, enabled, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)",
                params![2, "other-bot", now_unix()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        db
    }

    #[test]
    fn validation_covers_all_branches() {
        let allow_all = |_: &str| true;
        let allow_none = |_: &str| false;

        let valid = validate(&input("每日巡检", "interval"), allow_all).unwrap();
        assert_eq!(valid.kind, "interval");
        assert_eq!(valid.interval_secs, Some(3600));
        assert!(valid.check_ids.is_empty());
        assert_eq!(valid.condition, "any_alert");
        assert_eq!(valid.cooldown_secs, DEFAULT_COOLDOWN_SECS);

        assert_eq!(
            validate(&input("  ", "interval"), allow_all)
                .unwrap_err()
                .code(),
            "invalid_trigger_name"
        );
        assert_eq!(
            validate(&input(&"x".repeat(MAX_NAME + 1), "interval"), allow_all)
                .unwrap_err()
                .code(),
            "invalid_trigger_name"
        );
        assert_eq!(
            validate(&input("巡检", "cron"), allow_all)
                .unwrap_err()
                .code(),
            "invalid_trigger_kind"
        );

        let mut bad_condition = input("巡检", "health");
        bad_condition.condition = "any_unknown".into();
        assert_eq!(
            validate(&bad_condition, allow_all).unwrap_err().code(),
            "invalid_trigger_condition"
        );

        let mut low_interval = input("巡检", "interval");
        low_interval.interval_secs = Some(299);
        assert_eq!(
            validate(&low_interval, allow_all).unwrap_err().code(),
            "invalid_interval"
        );
        let mut high_interval = input("巡检", "interval");
        high_interval.interval_secs = Some(2_592_001);
        assert_eq!(
            validate(&high_interval, allow_all).unwrap_err().code(),
            "invalid_interval"
        );
        let mut missing_interval = input("巡检", "interval");
        missing_interval.interval_secs = None;
        assert_eq!(
            validate(&missing_interval, allow_all).unwrap_err().code(),
            "invalid_interval"
        );

        let mut low_cooldown = input("巡检", "interval");
        low_cooldown.cooldown_secs = 59;
        assert_eq!(
            validate(&low_cooldown, allow_all).unwrap_err().code(),
            "invalid_cooldown"
        );
        let mut high_cooldown = input("巡检", "interval");
        high_cooldown.cooldown_secs = 86_401;
        assert_eq!(
            validate(&high_cooldown, allow_all).unwrap_err().code(),
            "invalid_cooldown"
        );
        let mut long_task = input("巡检", "interval");
        long_task.task = "x".repeat(MAX_TASK + 1);
        assert_eq!(
            validate(&long_task, allow_all).unwrap_err().code(),
            "invalid_task"
        );

        let mut health = input("健康检查", "health");
        health.check_ids.clear();
        assert_eq!(
            validate(&health, allow_all).unwrap_err().code(),
            "invalid_check_ids"
        );
        health.check_ids = vec!["not.a.check".into()];
        assert_eq!(
            validate(&health, allow_all).unwrap_err().code(),
            "invalid_check_ids"
        );
        health.check_ids = vec!["system.health.read".into(), " system.health.read ".into()];
        let deduped = validate(&health, allow_all).unwrap();
        assert_eq!(deduped.check_ids, vec!["system.health.read"]);
        assert_eq!(deduped.interval_secs, None);
        assert_eq!(
            validate(&health, allow_none).unwrap_err().code(),
            "health_check_forbidden"
        );
    }

    #[test]
    fn due_and_cooldown_logic() {
        assert!(!due("interval", None, 1000));
        assert!(!due("interval", Some(1001), 1000));
        assert!(due("interval", Some(1000), 1000));
        assert!(due("interval", Some(999), 1000));
        assert!(due("health", None, 1000));

        assert!(cooldown_active(Some(1000), 60, 1059));
        assert!(!cooldown_active(Some(1000), 60, 1060));
        assert!(!cooldown_active(None, 60, 1000));
    }

    #[test]
    fn health_condition_classifies_statuses() {
        assert!(!health_condition_met(
            "any_alert",
            &["ok", "unknown", "disabled"]
        ));
        assert!(health_condition_met("any_alert", &["ok", "warning"]));
        assert!(health_condition_met("any_alert", &["critical"]));
        assert!(!health_condition_met("any_critical", &["warning", "ok"]));
        assert!(health_condition_met(
            "any_critical",
            &["warning", "critical"]
        ));
        assert!(!health_condition_met("unknown", &["critical"]));
    }

    #[tokio::test]
    async fn trigger_crud_respects_owner_limits_and_schedule() {
        let db = test_db().await;
        let now = now_unix();
        let created = db
            .with_conn(move |conn| {
                insert_trigger(conn, 1, 1, &interval_valid("定时巡检", 3600), now)
            })
            .await
            .unwrap();
        assert_eq!(created.bot_id, 1);
        assert_eq!(created.next_run_at, Some(now + 3600));
        assert!(created.last_fired_at.is_none());

        let duplicate = db
            .with_conn(move |conn| {
                insert_trigger(conn, 1, 1, &interval_valid("定时巡检", 3600), now)
            })
            .await
            .unwrap_err();
        assert_eq!(duplicate.code(), "trigger_name_exists");

        let foreign = db
            .with_conn(move |conn| {
                insert_trigger(conn, 2, 1, &interval_valid("定时巡检", 3600), now)
            })
            .await
            .unwrap_err();
        assert_eq!(foreign.code(), "trigger_not_found");

        let mut other = interval_valid("他人触发器", 3600);
        other.enabled = false;
        db.with_conn(move |conn| insert_trigger(conn, 2, 2, &other, now))
            .await
            .unwrap();

        let items = db
            .with_conn(move |conn| list_bot_triggers(conn, 1, 1))
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, created.id);
        let hidden = db
            .with_conn(move |conn| load_trigger(conn, 2, created.id))
            .await
            .unwrap();
        assert!(hidden.is_none());

        let updated = db
            .with_conn(move |conn| {
                update_trigger_state(conn, created.id, Some(now), Some(now + 3600))?;
                let mut changed = input("定时巡检", "interval");
                changed.interval_secs = Some(7200);
                let valid2 = validate(&changed, |_| true)?;
                replace_trigger(conn, 1, created.id, &valid2, now + 10)
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.next_run_at, Some(now + 10 + 7200));
        assert_eq!(updated.last_fired_at, Some(now));

        let disabled = db
            .with_conn(move |conn| {
                let mut changed = input("定时巡检", "interval");
                changed.enabled = false;
                changed.interval_secs = Some(7200);
                let valid2 = validate(&changed, |_| true)?;
                replace_trigger(conn, 1, created.id, &valid2, now + 20)
            })
            .await
            .unwrap()
            .unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.next_run_at, None);

        let deleted = db
            .with_conn(move |conn| remove_trigger_row(conn, 1, created.id))
            .await
            .unwrap();
        assert_eq!(deleted.unwrap().id, created.id);
        assert!(
            db.with_conn(move |conn| remove_trigger_row(conn, 2, created.id))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn trigger_limit_is_scoped_to_owner_bot() {
        let db = test_db().await;
        let now = now_unix();
        for index in 0..MAX_TRIGGERS_PER_BOT {
            let valid = interval_valid(&format!("定时-{index}"), 3600);
            db.with_conn(move |conn| insert_trigger(conn, 1, 1, &valid, now))
                .await
                .unwrap();
        }
        assert_eq!(
            db.with_conn(move |conn| count_bot_triggers(conn, 1, 1))
                .await
                .unwrap(),
            MAX_TRIGGERS_PER_BOT
        );
        assert_eq!(
            db.with_conn(move |conn| count_bot_triggers(conn, 2, 1))
                .await
                .unwrap(),
            0
        );
        let foreign = db
            .with_conn(move |conn| {
                insert_trigger(conn, 2, 1, &interval_valid("他人触发器", 3600), now)
            })
            .await
            .unwrap_err();
        assert_eq!(foreign.code(), "trigger_not_found");
        let own = db
            .with_conn(move |conn| {
                insert_trigger(conn, 2, 2, &interval_valid("自己的触发器", 3600), now)
            })
            .await
            .unwrap();
        assert_eq!(own.user_id, 2);
    }

    #[tokio::test]
    async fn health_trigger_preflight_blocks_cooldown_and_active_runs() {
        let db = test_db().await;
        let now = now_unix();
        let valid = validate(&input("健康检查", "health"), |_| true).unwrap();
        let trigger = db
            .with_conn(move |conn| insert_trigger(conn, 1, 1, &valid, now))
            .await
            .unwrap();
        let first = Preflight::from(&trigger);
        assert!(
            db.with_conn(move |conn| ready_to_fire(conn, first, now))
                .await
                .unwrap()
        );

        let cooling = db
            .with_conn(move |conn| {
                update_trigger_state(conn, trigger.id, Some(now - 10), None)?;
                Ok(load_trigger(conn, 1, trigger.id)?.unwrap())
            })
            .await
            .unwrap();
        assert!(
            !db.with_conn(move |conn| ready_to_fire(conn, Preflight::from(&cooling), now))
                .await
                .unwrap()
        );

        db.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO bot_sessions (id, bot_id, user_id, title, created_at, updated_at)
                 VALUES (1, 1, 1, 'session', ?1, ?1)",
                [now],
            )?;
            conn.execute(
                "UPDATE bot_triggers SET session_id=1 WHERE id=?1",
                [trigger.id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let armed = db
            .with_conn(move |conn| {
                update_trigger_state(conn, trigger.id, None, None)?;
                Ok(load_trigger(conn, 1, trigger.id)?.unwrap())
            })
            .await
            .unwrap();
        let armed_preflight = Preflight::from(&armed);
        assert!(
            db.with_conn(move |conn| ready_to_fire(conn, armed_preflight, now))
                .await
                .unwrap()
        );

        db.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO bot_runs (bot_id, session_id, user_id, status, runtime, trigger_id, created_at)
                 VALUES (1, 1, 1, 'running', 'llm', ?1, ?2)",
                params![trigger.id, now],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            !db.with_conn(move |conn| ready_to_fire(conn, armed_preflight, now))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn due_triggers_exclude_disabled_and_foreign_bots() {
        let db = test_db().await;
        let now = now_unix();
        db.with_conn(move |conn| insert_trigger(conn, 1, 1, &interval_valid("启用", 3600), now))
            .await
            .unwrap();
        db.with_conn(|conn| {
            conn.execute("UPDATE bots SET enabled=0 WHERE id=1", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let loaded = db.with_conn(load_due_triggers).await.unwrap();
        assert!(loaded.is_empty());
    }
}
