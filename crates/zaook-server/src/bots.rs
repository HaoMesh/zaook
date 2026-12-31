//! 独立运维 Bot：个人会话、分角色指令、连接器工具授权、记忆、运行时间线。
//!
//! 工具能力由 `crate::tooling` 定义；读工具按权限直接执行，写工具必须逐次审批。
//! 非本地摘要只有在用户批准精确内容后才转发给已配置的模型。

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    api::{ApiResponse, AppState, json_body},
    db::Db,
    error::AppError,
    events::{self, NewEvent},
    hub::{self, Access},
    hub_common::{
        bad, clean_optional, clean_text, clip, default_true, encode, now_unix, parse_i64_list,
        parse_id, parse_json, parse_object, parse_string_list, sha256_hex,
    },
    tooling::{
        self, SkillSpec, ToolOutcome, ToolSpec,
        intercept::{self, GateDecision},
    },
};

mod gate;
use gate::{record_gate, tool_arguments_hash};
mod plan;
use plan::{ApprovalDisclosure, WEBHOOK_SESSION, prepare_selection, require_run};

const APPROVAL_TTL: i64 = 15 * 60;
const MAX_NAME: usize = 64;
const MAX_DESCRIPTION: usize = 300;
const MAX_INSTRUCTIONS: usize = 4000;
const MAX_TITLE: usize = 120;
const MAX_MESSAGE: usize = 4000;
const MAX_MEMORY: usize = 2000;
const MAX_MEMORY_PER_BOT: i64 = 200;
const MAX_AUTO_SUMMARIES: i64 = 30;
const MAX_SESSIONS: i64 = 100;
const MAX_RUNS: i64 = 500;
const MAX_DETAIL: usize = 600;
const MAX_OUTPUT: usize = 24 * 1024;
const MAX_REPORT_PROMPT: usize = MAX_OUTPUT;
const MAX_MEMORY_CONTEXT: usize = 8;
type BotSelection = (Vec<String>, Vec<i64>, Option<i64>, String, Vec<String>);
type RunTools = (Vec<i64>, Map<String, Value>);

#[derive(Default)]
pub(crate) struct CancelToken(AtomicBool);

impl CancelToken {
    fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub(crate) type Tasks = Mutex<std::collections::HashMap<i64, Arc<CancelToken>>>;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/bots", get(list_bots).post(create_bot))
        .route("/bots/{id}", put(update_bot).delete(delete_bot))
        .route(
            "/bots/{id}/sessions",
            get(list_sessions).post(create_session),
        )
        .route("/bots/{id}/memory", get(list_memory).post(create_memory))
        .route(
            "/bot-sessions/{id}",
            get(session_detail)
                .put(rename_session)
                .delete(delete_session),
        )
        .route("/bot-sessions/{id}/messages", post(create_run))
        .route("/bot-runs/{id}", get(run_detail))
        .route("/bot-runs/{id}/cancel", post(cancel_run))
        .route("/bot-runs/{id}/retry", post(retry_run))
        .route("/bot-memory/{id}", put(update_memory).delete(delete_memory))
        .route("/approvals", get(list_approvals))
        .route("/approvals/{id}/approve", post(approve_approval))
        .route("/approvals/{id}/deny", post(deny_approval))
}

fn not_found() -> AppError {
    crate::hub_common::not_found("bot_not_found", "记录不存在或无权访问")
}

fn stale_approval() -> AppError {
    AppError::api(
        StatusCode::CONFLICT,
        "approval_stale",
        "审批不存在、已失效或运行已结束".to_string(),
    )
}

fn cancelled_error() -> AppError {
    AppError::api(
        StatusCode::REQUEST_TIMEOUT,
        "bot_cancelled",
        "运行已取消".to_string(),
    )
}

fn is_cli_runtime(runtime: &str) -> bool {
    matches!(runtime, "omp" | "agy" | "codex")
}

fn model_share_hash(
    runtime: &str,
    destination: &str,
    connection_id: Option<i64>,
    revision: Option<i64>,
    prompt: &str,
) -> String {
    sha256_hex(&format!(
        "explicit-history-v1|{runtime}|{destination}|{connection_id:?}|{revision:?}|{prompt}"
    ))
}

fn map_db_error(err: rusqlite::Error) -> AppError {
    if let rusqlite::Error::SqliteFailure(sqlite, Some(message)) = &err
        && sqlite.code == rusqlite::ErrorCode::ConstraintViolation
    {
        if message.contains("FOREIGN KEY constraint failed") {
            return AppError::api(
                StatusCode::CONFLICT,
                "connection_in_use",
                "该账号已被 Bot 使用，请先解除绑定或删除 Bot。".to_string(),
            );
        }
        if message.contains("bots.user_id, bots.name") {
            return AppError::api(
                StatusCode::CONFLICT,
                "bot_name_exists",
                "已存在同名 Bot".to_string(),
            );
        }
        if message.contains("bot_triggers.bot_id, bot_triggers.name") {
            return AppError::api(
                StatusCode::CONFLICT,
                "trigger_name_exists",
                "已存在同名触发器".to_string(),
            );
        }
    }
    err.into()
}

fn parse_events(raw: &str) -> Vec<RunEvent> {
    parse_json(raw)
}

fn default_local() -> String {
    "local".into()
}

fn runtimes(access: &Access) -> Vec<String> {
    let mut out = vec!["local".to_string()];
    if crate::bot_runtime::available_for("llm", access.user_id) {
        out.push("llm".into());
    }
    if access.allows("users.manage") {
        for kind in ["omp", "agy", "codex"] {
            if crate::bot_runtime::available_for(kind, access.user_id) {
                out.push(kind.into());
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct Bot {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub runtime: String,
    pub connection_id: Option<i64>,
    pub tools: Vec<String>,
    pub connection_ids: Vec<i64>,
    pub instructions: String,
    pub skills: Vec<String>,
    pub memory_enabled: bool,
    pub max_tool_calls: i64,
}

#[derive(Debug, Deserialize)]
struct BotInput {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_local")]
    runtime: String,
    #[serde(default)]
    connection_id: Option<i64>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    connection_ids: Vec<i64>,
    #[serde(default)]
    instructions: String,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default = "default_true")]
    memory_enabled: bool,
    max_tool_calls: Option<i64>,
}

#[derive(Debug, Serialize)]
struct ConnectionChoice {
    id: i64,
    name: String,
    kind: String,
}

const BOT_COLUMNS: &str = "id, name, description, enabled, runtime, connection_id, tools_json, connection_ids_json, instructions, skills_json, memory_enabled, max_tool_calls";

fn bot_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bot> {
    Ok(Bot {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        enabled: row.get::<_, i64>(3)? != 0,
        runtime: row.get(4)?,
        connection_id: row.get(5)?,
        tools: parse_string_list(&row.get::<_, String>(6)?),
        connection_ids: parse_i64_list(&row.get::<_, String>(7)?),
        instructions: row.get(8)?,
        skills: parse_string_list(&row.get::<_, String>(9)?),
        memory_enabled: row.get::<_, i64>(10)? != 0,
        max_tool_calls: row.get(11)?,
    })
}

fn load_bot(conn: &Connection, user_id: i64, id: i64) -> Result<Option<Bot>, AppError> {
    conn.query_row(
        &format!("SELECT {BOT_COLUMNS} FROM bots WHERE id=?1 AND user_id=?2"),
        params![id, user_id],
        bot_from_row,
    )
    .optional()
    .map_err(Into::into)
}

fn connection_choices(conn: &Connection, user_id: i64) -> Result<Vec<ConnectionChoice>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, kind FROM connections WHERE user_id=?1 ORDER BY id DESC LIMIT 200",
    )?;
    let items = stmt
        .query_map([user_id], |row| {
            Ok(ConnectionChoice {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

fn sync_bot_connections(
    conn: &Connection,
    bot_id: i64,
    connection_ids: &[i64],
) -> Result<(), AppError> {
    conn.execute("DELETE FROM bot_connections WHERE bot_id=?1", [bot_id])?;
    for connection in connection_ids {
        conn.execute(
            "INSERT OR IGNORE INTO bot_connections (bot_id, connection_id) VALUES (?1, ?2)",
            params![bot_id, connection],
        )
        .map_err(map_db_error)?;
    }
    Ok(())
}

fn insert_session(
    conn: &Connection,
    bot_id: i64,
    user_id: i64,
    title: &str,
) -> Result<i64, AppError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM bot_sessions WHERE user_id=?1 AND bot_id=?2",
        params![user_id, bot_id],
        |row| row.get(0),
    )?;
    if count >= MAX_SESSIONS {
        return Err(bad("session_limit", "该 Bot 的会话数量已达上限"));
    }
    let now = now_unix();
    conn.execute(
        "INSERT INTO bot_sessions (bot_id, user_id, title, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4)",
        params![bot_id, user_id, title, now],
    )?;
    Ok(conn.last_insert_rowid())
}

fn owns_enabled_connection(
    conn: &Connection,
    user_id: i64,
    id: i64,
    kind: Option<&str>,
) -> Result<bool, AppError> {
    let found: Option<(String, i64)> = conn
        .query_row(
            "SELECT kind, enabled FROM connections WHERE id=?1 AND user_id=?2",
            params![id, user_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(found.is_some_and(|(k, enabled)| enabled != 0 && kind.is_none_or(|want| want == k)))
}

fn validate_bot(
    conn: &Connection,
    access: &Access,
    input: &BotInput,
) -> Result<BotSelection, AppError> {
    if input
        .max_tool_calls
        .is_some_and(|n| !(1..=100).contains(&n))
    {
        return Err(bad(
            "bot_budget_invalid",
            "单次运行工具调用上限须为 1 至 100",
        ));
    }
    let name = clean_text(&input.name, MAX_NAME)?;
    if name.chars().any(|c| c.is_control()) {
        return Err(bad("invalid_input", "Bot 名称不能包含控制字符"));
    }
    if input
        .description
        .chars()
        .any(|c| c.is_control() && c != '\n')
    {
        return Err(bad("invalid_input", "描述不能包含控制字符"));
    }
    let description = clean_optional(&input.description, MAX_DESCRIPTION, "描述")?;
    if input
        .instructions
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(bad("invalid_input", "指令包含不支持的控制字符"));
    }
    let instructions = clean_optional(&input.instructions, MAX_INSTRUCTIONS, "角色与指令")?;

    let runtime = input.runtime.as_str();
    let allowed_runtimes = runtimes(access);
    if !allowed_runtimes.iter().any(|r| r == runtime) {
        return Err(bad("bot_runtime_invalid", "当前账号不可使用此运行方式"));
    }
    let connection_id = if runtime == "llm" {
        let id = input
            .connection_id
            .ok_or_else(|| bad("bot_connection_invalid", "模型摘要需要选择模型连接"))?;
        if !owns_enabled_connection(conn, access.user_id, id, Some("llm"))? {
            return Err(bad(
                "bot_connection_invalid",
                "模型连接不存在、已停用或不是模型服务",
            ));
        }
        Some(id)
    } else {
        if input.connection_id.is_some() {
            return Err(bad(
                "bot_connection_invalid",
                "只有模型摘要运行方式可绑定模型连接",
            ));
        }
        None
    };

    let requested = input.tools.clone().unwrap_or_default();
    let catalog = tooling::catalog();
    let mut wanted: BTreeSet<String> = BTreeSet::new();
    let known: BTreeSet<&str> = catalog.iter().map(|spec| spec.id.as_str()).collect();
    for id in &requested {
        if !known.contains(id.as_str()) {
            return Err(bad(
                "bot_tool_denied",
                format!("工具不存在或不允许授权：{id}"),
            ));
        }
        let spec = tooling::find(id).ok_or_else(|| bad("bot_tool_denied", "工具不存在"))?;
        if !tooling::available(access, &spec) {
            return Err(bad(
                "bot_tool_denied",
                format!("当前角色无权使用工具：{}", spec.title),
            ));
        }
        wanted.insert(id.clone());
    }
    let tools: Vec<String> = catalog
        .iter()
        .filter(|spec| wanted.contains(&spec.id))
        .map(|spec| spec.id.clone())
        .collect();

    let known_skills: BTreeSet<String> = tooling::skills().into_iter().map(|s| s.id).collect();
    let mut seen_skills = BTreeSet::new();
    let mut skills = Vec::new();
    for id in &input.skills {
        if !known_skills.contains(id) {
            return Err(bad("bot_skill_invalid", format!("技能不存在：{id}")));
        }
        if seen_skills.insert(id.clone()) {
            skills.push(id.clone());
        }
    }

    let mut seen_connections = BTreeSet::new();
    let mut connection_ids = Vec::new();
    for id in &input.connection_ids {
        if !seen_connections.insert(*id) {
            continue;
        }
        if !owns_enabled_connection(conn, access.user_id, *id, None)? {
            return Err(bad(
                "bot_connection_invalid",
                "绑定的账号不存在、已停用或无权访问",
            ));
        }
        connection_ids.push(*id);
    }
    let _ = (name, description);
    Ok((tools, connection_ids, connection_id, instructions, skills))
}

async fn list_bots(access: Access) -> Result<Json<ApiResponse<Value>>, AppError> {
    let auth = access.clone();
    let db = auth.state.db.clone();
    let data = db
        .with_conn({
            let auth = auth.clone();
            move |conn| -> Result<Value, AppError> {
                let user_id = auth.user_id;
                let mut stmt = conn.prepare(&format!(
                    "SELECT {BOT_COLUMNS} FROM bots WHERE user_id=?1 ORDER BY id DESC"
                ))?;
                let items = stmt
                    .query_map([user_id], bot_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let tools: Vec<ToolSpec> = tooling::catalog()
                    .into_iter()
                    .filter(|spec| tooling::available(&auth, spec))
                    .collect();
                let connections = connection_choices(conn, user_id)?;
                let skills: Vec<SkillSpec> = tooling::skills();
                let connectors: Vec<Value> = tooling::connectors(&auth)
                    .into_iter()
                    .map(|c| json!({"id": c.id, "name": c.name}))
                    .collect();
                Ok(json!({
                    "items": items,
                    "tools": tools,
                    "runtimes": runtimes(&auth),
                    "connections": connections,
                    "skills": skills,
                    "runbooks": plan::runbooks().collect::<Vec<_>>(),
                    "connectors": connectors,
                }))
            }
        })
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn create_bot(
    access: Access,
    payload: Result<Json<BotInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Bot>>, AppError> {
    let input = json_body(payload)?;
    let auth = access.clone();
    let name = clean_text(&input.name, MAX_NAME)?;
    let description = clean_optional(&input.description, MAX_DESCRIPTION, "描述")?;
    let enabled = input.enabled;
    let runtime = input.runtime.clone();
    let memory_enabled = input.memory_enabled;
    let db = auth.state.db.clone();
    let bot = db
        .with_conn(move |conn| -> Result<Bot, AppError> {
            let (tools, connection_ids, connection_id, instructions, skills) =
                validate_bot(conn, &auth, &input)?;
            let now = now_unix();
            conn.execute(
                "INSERT INTO bots (user_id, name, description, enabled, runtime, connection_id,
                    tools_json, connection_ids_json, instructions, skills_json, memory_enabled,
                    created_at, updated_at, max_tool_calls)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?13)",
                params![
                    auth.user_id,
                    name,
                    description,
                    i64::from(enabled),
                    runtime,
                    connection_id,
                    encode(&tools)?,
                    encode(&connection_ids)?,
                    instructions,
                    encode(&skills)?,
                    i64::from(memory_enabled),
                    now,
                    input.max_tool_calls.unwrap_or(20)
                ],
            )
            .map_err(map_db_error)?;
            let id = conn.last_insert_rowid();
            sync_bot_connections(conn, id, &connection_ids)?;
            load_bot(conn, auth.user_id, id)?.ok_or_else(not_found)
        })
        .await?;
    access
        .audit(
            "bot.create",
            &bot.id.to_string(),
            "success",
            json!({"name": bot.name}),
        )
        .await;
    Ok(Json(ApiResponse { data: bot }))
}

async fn update_bot(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<BotInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Bot>>, AppError> {
    let id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let auth = access.clone();
    let name = clean_text(&input.name, MAX_NAME)?;
    if name.chars().any(|c| c.is_control()) {
        return Err(bad("invalid_input", "Bot 名称不能包含控制字符"));
    }
    let description = clean_optional(&input.description, MAX_DESCRIPTION, "描述")?;
    let enabled = input.enabled;
    let runtime = input.runtime.clone();
    let memory_enabled = input.memory_enabled;
    let db = auth.state.db.clone();
    let bot = db
        .with_conn(move |conn| -> Result<Bot, AppError> {
            if load_bot(conn, auth.user_id, id)?.is_none() {
                return Err(not_found());
            }
            let (tools, connection_ids, connection_id, instructions, skills) =
                validate_bot(conn, &auth, &input)?;
            conn.execute(
                "UPDATE bots SET name=?1, description=?2, enabled=?3, runtime=?4,
                    connection_id=?5, tools_json=?6, connection_ids_json=?7, instructions=?8,
                    skills_json=?9, memory_enabled=?10, updated_at=?11,
                    max_tool_calls=COALESCE(?14,max_tool_calls)
                 WHERE id=?12 AND user_id=?13",
                params![
                    name,
                    description,
                    i64::from(enabled),
                    runtime,
                    connection_id,
                    encode(&tools)?,
                    encode(&connection_ids)?,
                    instructions,
                    encode(&skills)?,
                    i64::from(memory_enabled),
                    now_unix(),
                    id,
                    auth.user_id,
                    input.max_tool_calls
                ],
            )
            .map_err(map_db_error)?;
            sync_bot_connections(conn, id, &connection_ids)?;
            load_bot(conn, auth.user_id, id)?.ok_or_else(not_found)
        })
        .await?;
    access
        .audit(
            "bot.update",
            &id.to_string(),
            "success",
            json!({"name": bot.name, "enabled": bot.enabled}),
        )
        .await;
    Ok(Json(ApiResponse { data: bot }))
}

async fn delete_bot(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let state = access.state.clone();
    let removed = db
        .with_conn(move |conn| -> Result<bool, AppError> {
            if load_bot(conn, user_id, id)?.is_none() {
                return Ok(false);
            }
            cancel_active_run_tokens(&state, conn, "bot_id", user_id, id)?;
            conn.execute(
                "DELETE FROM bots WHERE id=?1 AND user_id=?2",
                params![id, user_id],
            )
            .map_err(map_db_error)?;
            Ok(true)
        })
        .await?;
    if !removed {
        return Err(not_found());
    }
    access
        .audit("bot.delete", &id.to_string(), "success", json!({}))
        .await;
    Ok(Json(ApiResponse {
        data: json!({ "ok": true }),
    }))
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct Session {
    pub id: i64,
    pub bot_id: i64,
    pub title: String,
    pub summary: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub run_count: i64,
    pub last_run_status: Option<String>,
}

const SESSION_SELECT: &str = "SELECT s.id, s.bot_id, s.title, s.summary, s.created_at, s.updated_at,
    (SELECT COUNT(*) FROM bot_runs r WHERE r.session_id = s.id) AS run_count,
    (SELECT r.status FROM bot_runs r WHERE r.session_id = s.id ORDER BY r.id DESC LIMIT 1) AS last_run_status
    FROM bot_sessions s";

fn session_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get(0)?,
        bot_id: row.get(1)?,
        title: row.get(2)?,
        summary: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        run_count: row.get(6)?,
        last_run_status: row.get(7)?,
    })
}

fn load_session(conn: &Connection, user_id: i64, id: i64) -> Result<Option<Session>, AppError> {
    conn.query_row(
        &format!("{SESSION_SELECT} WHERE s.user_id=?1 AND s.id=?2"),
        params![user_id, id],
        session_from_row,
    )
    .optional()
    .map_err(Into::into)
}

async fn list_sessions(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let bot_id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let items = access
        .state
        .db
        .with_conn(move |conn| -> Result<Vec<Session>, AppError> {
            if load_bot(conn, user_id, bot_id)?.is_none() {
                return Err(not_found());
            }
            let mut stmt = conn.prepare(&format!(
                "{SESSION_SELECT} WHERE s.user_id=?1 AND s.bot_id=?2 ORDER BY s.updated_at DESC, s.id DESC"
            ))?;
            let items = stmt
                .query_map(params![user_id, bot_id], session_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(items)
        })
        .await?;
    Ok(Json(ApiResponse {
        data: json!({ "items": items }),
    }))
}

#[derive(Debug, Deserialize)]
struct SessionInput {
    title: String,
}

async fn create_session(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<SessionInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Session>>, AppError> {
    let bot_id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let title = clean_text(&input.title, MAX_TITLE)?;
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let session = db
        .with_conn(move |conn| -> Result<Session, AppError> {
            let bot = load_bot(conn, user_id, bot_id)?.ok_or_else(not_found)?;
            if !bot.enabled {
                return Err(bad("bot_disabled", "Bot 已停用"));
            }
            let id = insert_session(conn, bot_id, user_id, &title)?;
            load_session(conn, user_id, id)?.ok_or_else(not_found)
        })
        .await?;
    access
        .audit(
            "bot.session.create",
            &session.id.to_string(),
            "success",
            json!({"bot_id": bot_id, "title": session.title}),
        )
        .await;
    Ok(Json(ApiResponse { data: session }))
}

async fn rename_session(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<SessionInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Session>>, AppError> {
    let id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let title = clean_text(&input.title, MAX_TITLE)?;
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let session = db
        .with_conn(move |conn| -> Result<Session, AppError> {
            let changed = conn.execute(
                "UPDATE bot_sessions SET title=?1, updated_at=?2 WHERE id=?3 AND user_id=?4",
                params![title, now_unix(), id, user_id],
            )?;
            if changed == 0 {
                return Err(not_found());
            }
            load_session(conn, user_id, id)?.ok_or_else(not_found)
        })
        .await?;
    access
        .audit(
            "bot.session.rename",
            &session.id.to_string(),
            "success",
            json!({"title": session.title}),
        )
        .await;
    Ok(Json(ApiResponse { data: session }))
}

async fn delete_session(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let state = access.state.clone();
    let removed = db
        .with_conn(move |conn| -> Result<bool, AppError> {
            let session = load_session(conn, user_id, id)?.ok_or_else(not_found)?;
            cancel_active_run_tokens(&state, conn, "session_id", user_id, session.id)?;
            let changed = conn.execute(
                "DELETE FROM bot_sessions WHERE id=?1 AND user_id=?2",
                params![id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await?;
    if !removed {
        return Err(not_found());
    }
    access
        .audit("bot.session.delete", &id.to_string(), "success", json!({}))
        .await;
    Ok(Json(ApiResponse {
        data: json!({ "ok": true }),
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct RunEvent {
    pub kind: String,
    pub detail: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ToolCallView {
    pub id: i64,
    pub tool_id: String,
    pub classification: String,
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub alert: String,
    pub evidence: Vec<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Run {
    pub id: i64,
    pub session_id: i64,
    pub bot_id: i64,
    pub status: String,
    pub content: String,
    pub output: String,
    pub destination: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub trigger: String,
    pub trigger_id: Option<i64>,
    pub retry_of: Option<i64>,
    pub skill_id: String,
    pub approval_id: Option<i64>,
    pub events: Vec<RunEvent>,
    pub tool_calls: Vec<ToolCallView>,
    tools: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval: Option<ApprovalDisclosure>,
}

const RUN_COLUMNS: &str = "id, session_id, bot_id, status, content, output, destination, created_at, finished_at, trigger, trigger_id, retry_of, skill_id, approval_id, events_json, tools_json";

fn run_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get(0)?,
        session_id: row.get(1)?,
        bot_id: row.get(2)?,
        status: row.get(3)?,
        content: row.get(4)?,
        output: row.get(5)?,
        destination: row.get(6)?,
        created_at: row.get(7)?,
        finished_at: row.get(8)?,
        trigger: row.get(9)?,
        trigger_id: row.get(10)?,
        retry_of: row.get(11)?,
        skill_id: row.get(12)?,
        approval_id: row.get(13)?,
        events: parse_events(&row.get::<_, String>(14)?),
        tools: parse_string_list(&row.get::<_, String>(15)?),
        approval: None,
        tool_calls: Vec::new(),
    })
}

fn tool_call_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ToolCallView> {
    Ok(ToolCallView {
        id: row.get(0)?,
        tool_id: row.get(1)?,
        classification: row.get(2)?,
        status: row.get(3)?,
        summary: row.get(4)?,
        alert: row.get(5)?,
        evidence: parse_string_list(&row.get::<_, String>(6)?),
        started_at: row.get(7)?,
        finished_at: row.get(8)?,
    })
}

fn load_tool_calls(conn: &Connection, run_id: i64) -> Result<Vec<ToolCallView>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, tool_id, classification, status, summary, alert, evidence_json, started_at, finished_at
         FROM bot_tool_calls WHERE run_id=?1 ORDER BY id ASC",
    )?;
    let items = stmt
        .query_map([run_id], tool_call_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

fn load_run(conn: &Connection, user_id: i64, id: i64) -> Result<Option<Run>, AppError> {
    let mut run: Option<Run> = conn
        .query_row(
            &format!("SELECT {RUN_COLUMNS} FROM bot_runs WHERE user_id=?1 AND id=?2"),
            params![user_id, id],
            run_from_row,
        )
        .optional()?;
    if let Some(run) = &mut run {
        run.fill_details(conn, user_id)?;
    }
    Ok(run)
}

fn failed_run(run: &Run, now: i64, message: &str) -> Run {
    let mut failed = run.clone();
    failed.status = "failed".into();
    failed.finished_at = Some(now);
    failed.approval_id = None;
    failed.approval = None;
    append_output(
        &mut failed,
        &format!("\n\n运行失败：{}", clip(message, 400)),
    );
    push_event(&mut failed, "error", message);
    failed
}

fn cancelled_run(run: &Run, now: i64, detail: &str) -> Run {
    let mut cancelled = run.clone();
    cancelled.status = "cancelled".into();
    cancelled.finished_at = Some(now);
    cancelled.approval_id = None;
    cancelled.events.push(RunEvent {
        kind: "cancelled".into(),
        detail: clip(detail, MAX_DETAIL),
        at: now,
        tool_id: String::new(),
        status: None,
        decided_by: None,
        rule_id: None,
    });
    cancelled
}

fn save_run(conn: &Connection, run: &Run, finished_at: Option<i64>) -> Result<(), AppError> {
    let now = now_unix();
    conn.execute(
        "UPDATE bot_runs SET status=?1, output=?2, destination=?3, events_json=?4,
            approval_id=?5, finished_at=COALESCE(?6, finished_at)
         WHERE id=?7",
        params![
            run.status,
            clip(&run.output, MAX_OUTPUT),
            run.destination,
            encode(&run.events)?,
            run.approval_id,
            finished_at,
            run.id
        ],
    )?;
    conn.execute(
        "UPDATE bot_sessions SET updated_at=?1 WHERE id=?2",
        params![now, run.session_id],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_tool_call(
    conn: &Connection,
    user_id: i64,
    bot_id: i64,
    run_id: i64,
    tool_id: &str,
    classification: &str,
    status: &str,
    idem_key: &str,
    summary: &str,
    alert: &str,
    evidence: &[String],
    started_at: i64,
    finished_at: Option<i64>,
) -> Result<ToolCallView, AppError> {
    conn.execute(
        "INSERT INTO bot_tool_calls (user_id, bot_id, run_id, tool_id, classification, status,
            idempotency_key, summary, alert, evidence_json, started_at, finished_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            user_id,
            bot_id,
            run_id,
            tool_id,
            classification,
            status,
            idem_key,
            clip(summary, 1000),
            alert,
            encode(&evidence.to_vec())?,
            started_at,
            finished_at
        ],
    )?;
    Ok(ToolCallView {
        id: conn.last_insert_rowid(),
        tool_id: tool_id.to_string(),
        classification: classification.to_string(),
        status: status.to_string(),
        summary: clip(summary, 1000),
        alert: alert.to_string(),
        evidence: evidence.to_vec(),
        started_at,
        finished_at,
    })
}

fn update_tool_call(
    conn: &Connection,
    id: i64,
    status: &str,
    summary: &str,
    alert: &str,
    evidence: &[String],
    finished_at: i64,
) -> Result<(), AppError> {
    let changed = conn.execute(
        "UPDATE bot_tool_calls SET status=?1, summary=?2, alert=?3, evidence_json=?4, finished_at=?5 WHERE id=?6 AND status='unknown' AND finished_at IS NULL",
        params![
            status,
            clip(summary, 1000),
            alert,
            encode(&evidence.to_vec())?,
            finished_at,
            id
        ],
    )?;
    if changed != 1 {
        return Err(stale_approval());
    }
    Ok(())
}

fn push_event(run: &mut Run, kind: &str, detail: &str) {
    if run.events.len() >= 300 {
        return;
    }
    run.events.push(RunEvent {
        kind: kind.to_string(),
        detail: clip(detail, MAX_DETAIL),
        at: now_unix(),
        tool_id: String::new(),
        status: None,
        decided_by: None,
        rule_id: None,
    });
}

fn push_tool_event(run: &mut Run, tool_id: &str, detail: &str, status: &str) {
    if run.events.len() >= 300 {
        return;
    }
    let kind = if status == "failed" || status == "unknown" {
        "error"
    } else if status == "needs_approval" {
        "approval"
    } else {
        "tool_result"
    };
    run.events.push(RunEvent {
        kind: kind.to_string(),
        detail: clip(detail, MAX_DETAIL),
        at: now_unix(),
        tool_id: tool_id.to_string(),
        status: Some(status.to_string()),
        decided_by: None,
        rule_id: None,
    });
}

fn append_output(run: &mut Run, text: &str) {
    if !run.output.is_empty() && !run.output.ends_with('\n') {
        run.output.push('\n');
    }
    run.output.push_str(text);
    if run.output.chars().count() > MAX_OUTPUT {
        run.output = clip(&run.output, MAX_OUTPUT);
    }
}

fn alert_from_outcome(outcome: &ToolOutcome) -> &'static str {
    match outcome.alert.as_deref() {
        Some("critical") => "critical",
        Some("warning") => "warning",
        Some("unknown") => "unknown",
        Some("ok") => "ok",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    Waiting,
    Done,
}

/// Persist the created run and start its local/read tool execution.
fn start_run_task(access: Access, state: AppState, bot: Bot, run: Run) {
    let token = Arc::new(CancelToken::default());
    state
        .bot_tasks
        .lock()
        .unwrap()
        .insert(run.id, token.clone());
    tokio::spawn(async move {
        let mut current = run;
        let result = execute_run(&access, &state, &bot, &mut current, 0, &token).await;
        handle_stage_result(&access, &state, &bot, current, result, &token).await;
    });
}

async fn handle_stage_result(
    access: &Access,
    state: &AppState,
    bot: &Bot,
    mut run: Run,
    result: Result<Stage, AppError>,
    token: &Arc<CancelToken>,
) {
    if token.is_cancelled() {
        // cancel_run already persisted the cancelled state and event.
        finish_task(state, run.id, token);
        return;
    }
    match result {
        Ok(Stage::Waiting) => {
            // The pending decision and its run snapshot were committed together.
            if let Some(approval_id) = run.approval_id {
                let state_db = state.db.clone();
                let user_id = access.user_id;
                let bot_id = bot.id;
                let run_id = run.id;
                let title = format!("等待审批：{}", bot.name);
                let detail = clip(&run.output, 300);
                let _ = events::push(
                    &state_db,
                    NewEvent {
                        user_id,
                        kind: "approval.requested".into(),
                        title,
                        detail,
                        level: "warning".into(),
                        bot_id: Some(bot_id),
                        run_id: Some(run_id),
                        approval_id: Some(approval_id),
                        connection_id: None,
                        trigger_id: None,
                        dedupe_key: format!("approval:{approval_id}"),
                    },
                )
                .await;
            }
            finish_task(state, run.id, token);
        }
        result => {
            if let Err(error) = result {
                run = failed_run(&run, now_unix(), &error.public_message());
            }
            run.finished_at.get_or_insert_with(now_unix);
            let save = run.clone();
            let save_token = token.clone();
            let saved = state
                .db
                .with_conn(move |conn| {
                    save_run_unless_cancelled(conn, &save, save.finished_at, &save_token)
                })
                .await
                .unwrap_or(false);
            if saved {
                after_run_finished(state, bot, &run).await;
            }
            finish_task(state, run.id, token);
        }
    }
}

fn finish_task(state: &AppState, run_id: i64, token: &Arc<CancelToken>) {
    let mut tasks = state.bot_tasks.lock().unwrap();
    if tasks
        .get(&run_id)
        .is_some_and(|active| Arc::ptr_eq(active, token))
    {
        tasks.remove(&run_id);
    }
}

/// Cancel and drop in-memory tokens for active runs that are about to be deleted.
/// `column` is an internal column name ("bot_id" or "session_id").
fn cancel_active_run_tokens(
    state: &AppState,
    conn: &Connection,
    column: &str,
    user_id: i64,
    id: i64,
) -> Result<(), AppError> {
    let sql = format!(
        "SELECT id FROM bot_runs WHERE user_id=?1 AND {column}=?2 \
         AND status IN ('running','queued','waiting_approval')"
    );
    let mut stmt = conn.prepare(&sql)?;
    let ids = stmt
        .query_map(params![user_id, id], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut tasks = state.bot_tasks.lock().unwrap();
    for run_id in ids {
        if let Some(token) = tasks.get(&run_id) {
            token.cancel();
        }
        tasks.remove(&run_id);
    }
    Ok(())
}

fn run_is_active(conn: &Connection, run_id: i64) -> Result<bool, AppError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_runs WHERE id=?1 \
         AND status IN ('running','queued','waiting_approval'))",
        [run_id],
        |row| row.get(0),
    )?)
}

async fn is_run_active(db: &Db, run_id: i64) -> bool {
    db.with_conn(move |conn| run_is_active(conn, run_id))
        .await
        .unwrap_or(false)
}

/// Save a run only if the run is still active and its cancel token is clear.
fn save_run_unless_cancelled(
    conn: &Connection,
    run: &Run,
    finished_at: Option<i64>,
    token: &Arc<CancelToken>,
) -> Result<bool, AppError> {
    if token.is_cancelled() || !run_is_active(conn, run.id)? {
        return Ok(false);
    }
    save_run(conn, run, finished_at)?;
    Ok(true)
}

async fn after_run_finished(state: &AppState, bot: &Bot, run: &Run) {
    let db = state.db.clone();
    let user_id = run_owner(state, run.id).await.unwrap_or(0);
    if user_id == 0 {
        return;
    }
    let (kind, level, title) = match run.status.as_str() {
        "failed" => ("run.failed", "error", format!("运行失败：{}", bot.name)),
        "needs_attention" => (
            "run.needs_attention",
            "warning",
            format!("需要处理：{}", bot.name),
        ),
        "succeeded" if run.trigger != "manual" || run.has_event("webhook") => (
            "run.finished",
            "info",
            format!("自动巡检完成：{}", bot.name),
        ),
        _ => return,
    };
    let mut event = NewEvent::new(user_id, kind, title, level);
    event.bot_id = Some(bot.id);
    event.run_id = Some(run.id);
    event.trigger_id = run.trigger_id;
    event.detail = run
        .events
        .last()
        .filter(|e| e.kind == "tool_budget_exceeded")
        .map_or_else(|| clip(&run.output, 300), |e| e.detail.clone());
    event.dedupe_key = format!("run:{}:finished:{kind}", run.id);
    let _ = events::push(&db, event).await;
}

async fn run_owner(state: &AppState, run_id: i64) -> Option<i64> {
    state
        .db
        .with_conn(move |conn| -> Result<Option<i64>, AppError> {
            Ok(conn
                .query_row(
                    "SELECT user_id FROM bot_runs WHERE id=?1",
                    [run_id],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
        .ok()
        .flatten()
}

async fn store_run_memory(db: &Db, bot: &Bot, run: &Run, user_id: i64) -> Result<bool, AppError> {
    if !bot.memory_enabled || run.output.trim().is_empty() {
        return Ok(false);
    }
    // Summarize verified tool evidence and the conclusion, not intermediate
    // approval prompts, so stored memory stays concise and useful for models.
    let mut parts: Vec<String> = run
        .tool_calls
        .iter()
        .filter(|call| matches!(call.status.as_str(), "succeeded" | "failed" | "unknown"))
        .map(|call| {
            format!(
                "{}：{}｜{}",
                call.tool_id,
                call.status,
                clip(&call.summary, 240)
            )
        })
        .collect();
    let footer = run
        .output
        .rsplit_once("\n\n巡检结果：")
        .map(|(_, tail)| format!("巡检结果：{}", tail.trim()));
    if let Some(footer) = footer {
        parts.push(footer);
    }
    let content = clip(&parts.join("\n"), 600);
    let bot_id = bot.id;
    let run_id = run.id;
    let session_id = run.session_id;
    db.with_conn(move |conn| -> Result<bool, AppError> {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_memory WHERE user_id=?1 AND source_run_id=?2)",
            params![user_id, run_id],
            |row| row.get(0),
        )?;
        if exists {
            return Ok(false);
        }
        let now = now_unix();
        conn.execute(
            "INSERT INTO bot_memory (user_id, bot_id, session_id, kind, content, source_run_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'summary', ?4, ?5, ?6, ?6)",
            params![user_id, bot_id, session_id, content, run_id, now],
        )?;
        conn.execute(
            "DELETE FROM bot_memory
             WHERE user_id=?1 AND bot_id=?2 AND kind='summary' AND pinned=0 AND source_run_id IS NOT NULL
               AND id NOT IN (
                   SELECT id FROM bot_memory
                   WHERE user_id=?1 AND bot_id=?2 AND kind='summary' AND source_run_id IS NOT NULL
                   ORDER BY id DESC LIMIT ?3
               )",
            params![user_id, bot_id, MAX_AUTO_SUMMARIES],
        )?;
        Ok(true)
    })
    .await
}

async fn load_memory_context(db: &Db, bot: &Bot, user_id: i64) -> Result<Vec<String>, AppError> {
    if !bot.memory_enabled {
        return Ok(Vec::new());
    }
    let bot_id = bot.id;
    db.with_conn(move |conn| -> Result<Vec<String>, AppError> {
        let mut stmt = conn.prepare(
            "SELECT content FROM bot_memory
             WHERE user_id=?1 AND bot_id=?2 AND session_id IS NULL AND source_run_id IS NULL
             ORDER BY pinned DESC, updated_at DESC, id DESC LIMIT ?3",
        )?;
        let items = stmt
            .query_map(params![user_id, bot_id, MAX_MEMORY_CONTEXT as i64], |row| {
                row.get(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(items)
    })
    .await
}

fn append_report_footer(run: &mut Run) {
    let total = run.tool_calls.len();
    let critical = run
        .tool_calls
        .iter()
        .filter(|call| call.alert == "critical")
        .count();
    let warning = run
        .tool_calls
        .iter()
        .filter(|call| call.alert == "warning")
        .count();
    let failed = run
        .tool_calls
        .iter()
        .filter(|call| matches!(call.status.as_str(), "failed" | "unknown"))
        .count();
    let mut footer = format!("\n\n巡检结果：共 {total} 项工具");
    if critical > 0 {
        footer.push_str(&format!(
            "；发现 {critical} 项严重问题、{warning} 项警告，建议优先到健康中心处理。"
        ));
    } else if warning > 0 {
        footer.push_str(&format!("；发现 {warning} 项警告，请留意。"));
    } else if failed == 0 {
        footer.push_str("；未发现明显异常。");
    }
    if failed > 0 {
        footer.push_str(&format!(
            " 另有 {failed} 项工具执行失败或状态未知，请查看时间线。"
        ));
    }
    append_output(run, &footer);
}

async fn finalize_local(
    access: &Access,
    state: &AppState,
    bot: &Bot,
    run: &mut Run,
) -> Result<(), AppError> {
    let failed = run
        .tool_calls
        .iter()
        .filter(|call| matches!(call.status.as_str(), "failed" | "unknown"))
        .count();
    run.status = if failed > 0 || run.tool_calls.iter().any(|c| c.alert == "critical") {
        "needs_attention".into()
    } else {
        "succeeded".into()
    };
    run.finished_at = Some(now_unix());
    run.approval_id = None;
    append_report_footer(run);
    if store_run_memory(&state.db, bot, run, access.user_id).await? {
        push_event(run, "memory", "已记录本次运行摘要记忆");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_approval(
    conn: &Connection,
    run_id: i64,
    bot_id: i64,
    user_id: i64,
    kind: &str,
    runtime: &str,
    destination: &str,
    tool_id: &str,
    classification: &str,
    params_json: &str,
    summary: &str,
    connection_id: Option<i64>,
    connection_revision: Option<i64>,
    arguments_hash: &str,
    prompt: &str,
    now: i64,
) -> Result<i64, AppError> {
    conn.execute(
        "INSERT INTO bot_approvals (run_id, bot_id, user_id, kind, status, runtime,
            destination, tool_id, classification, params_json, summary, connection_id,
            connection_revision, arguments_hash, prompt, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            run_id,
            bot_id,
            user_id,
            kind,
            runtime,
            destination,
            tool_id,
            classification,
            params_json,
            summary,
            connection_id,
            connection_revision,
            arguments_hash,
            prompt,
            now,
            now + APPROVAL_TTL
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn build_model_prompt(
    run: &Run,
    session_title: &str,
    memories: &[String],
    instructions: &str,
) -> String {
    let mut prompt = format!(
        "会话：{}\n\n任务：{}\n\n巡检证据：\n{}",
        clip(session_title, MAX_TITLE),
        clip(&run.content, MAX_MESSAGE),
        clip(&run.output, MAX_REPORT_PROMPT)
    );
    if !instructions.trim().is_empty() {
        prompt.push_str("\n\n角色与指令：\n");
        prompt.push_str(&clip(instructions, MAX_INSTRUCTIONS));
    }
    if !memories.is_empty() {
        prompt.push_str("\n\n已知记忆（用户手动维护）：\n");
        for item in memories {
            prompt.push_str("- ");
            prompt.push_str(&clip(item, 500));
            prompt.push('\n');
        }
    }
    run.append_history(&mut prompt);
    prompt
}

/// Called once all selected tools have finished. Local bots finalize here;
/// model/CLI bots create a model_share approval that discloses the full report.
async fn complete_tools_stage(
    access: &Access,
    state: &AppState,
    bot: &Bot,
    run: &mut Run,
    cancel: &Arc<CancelToken>,
) -> Result<Stage, AppError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    if bot.runtime == "local" {
        finalize_local(access, state, bot, run).await?;
        return Ok(Stage::Done);
    }
    if is_cli_runtime(&bot.runtime) && !access.allows("users.manage") {
        return Err(bad("bot_runtime_invalid", "当前账号不可使用此运行方式"));
    }
    let runtime = bot.runtime.clone();
    let destination = crate::bot_runtime::destination(&runtime);
    let revision = if runtime == "llm" {
        let connection_id = bot
            .connection_id
            .ok_or_else(|| bad("bot_connection_invalid", "模型摘要缺少模型连接"))?;
        let (_, _, revision) =
            crate::connections::llm_credentials(&state.db, access.user_id, connection_id).await?;
        Some(revision)
    } else {
        None
    };
    // The footer is included in the disclosed report and in the approval hash.
    append_report_footer(run);
    let memories = load_memory_context(&state.db, bot, access.user_id).await?;
    let session_title: String = state
        .db
        .with_conn({
            let session_id = run.session_id;
            let bot_id = bot.id;
            let user_id = access.user_id;
            move |conn| -> Result<String, AppError> {
                conn.query_row(
                    "SELECT title FROM bot_sessions WHERE id=?1 AND bot_id=?2 AND user_id=?3",
                    params![session_id, bot_id, user_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(not_found)
            }
        })
        .await?;
    let prompt = build_model_prompt(run, &session_title, &memories, &bot.instructions);
    if prompt.len() > 32 * 1024 || prompt.contains('\0') {
        return Err(bad(
            "bot_prompt_invalid",
            "分享内容含无效字符或超过 32 KiB，未发送。请缩短任务、指令或减少历史后重新发起。",
        ));
    }
    let arguments_hash =
        model_share_hash(&runtime, &destination, bot.connection_id, revision, &prompt);
    let now = now_unix();
    let db = state.db.clone();
    let run_id = run.id;
    let bot_id = bot.id;
    let user_id = access.user_id;
    let bot_connection_id = bot.connection_id;
    let token = cancel.clone();
    run.destination = destination.clone();
    run.status = "waiting_approval".into();
    push_event(
        run,
        "approval",
        &format!("等待批准发送摘要至 {destination}"),
    );
    let mut snapshot = run.clone();
    run.approval_id = Some(
        db.with_conn(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let id = insert_approval(
                &tx,
                run_id,
                bot_id,
                user_id,
                "model_share",
                &runtime,
                &destination,
                "",
                "read",
                "{}",
                &format!("把巡检报告发送给 {destination}"),
                bot_connection_id,
                revision,
                &arguments_hash,
                &prompt,
                now,
            )?;
            snapshot.approval_id = Some(id);
            if !save_run_unless_cancelled(&tx, &snapshot, None, &token)? {
                return Err(cancelled_error());
            }
            tx.commit()?;
            Ok(id)
        })
        .await?,
    );
    Ok(Stage::Waiting)
}

/// Resume at the first unexecuted step. Only a matching, successful write decision
/// can advance past a write, and every later write gets its own bound approval.
fn stop_for_budget(run: &mut Run, limit: usize) {
    let reason = format!(
        "工具调用已达上限（{limit} 次），已停止后续步骤。请检查运行计划或调整 Bot 的调用上限。"
    );
    push_event(run, "tool_budget_exceeded", &reason);
    append_output(run, &reason);
    run.status = "needs_attention".into();
    run.finished_at = Some(now_unix());
}

async fn execute_run(
    access: &Access,
    state: &AppState,
    bot: &Bot,
    run: &mut Run,
    start_index: usize,
    cancel: &Arc<CancelToken>,
) -> Result<Stage, AppError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    require_run(access)?;
    let run_id = run.id;
    let user_id = access.user_id;
    let bot_id = bot.id;
    let db = &state.db;
    let (connection_ids, tool_params) = db.with_conn(move |conn| -> Result<RunTools, AppError> {
        let (ids, raw): (String, String) = conn.query_row(
            "SELECT connection_ids_json, tool_params_json FROM bot_runs WHERE id=?1 AND user_id=?2 AND bot_id=?3 AND status='running'",
            params![run_id, user_id, bot_id], |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((parse_i64_list(&ids), serde_json::from_str(&raw).map_err(|_| bad("bot_tool_params_invalid", "运行参数不可用"))?))
    }).await?;
    let fixed = run.has_event("runbook");
    if run.tools.is_empty()
        || start_index > run.tools.len()
        || start_index != run.tool_calls.len()
        || !bot.enabled
        || (run.tools.iter().any(|t| t == "connections.list")
            && connection_ids != bot.connection_ids)
    {
        return Err(bad(
            "bot_plan_invalid",
            "运行计划或授权已变更，已停止后续步骤",
        ));
    }
    for index in start_index..run.tools.len() {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let limit = usize::try_from(bot.max_tool_calls).unwrap_or(0);
        if run.tool_calls.len() >= limit {
            stop_for_budget(run, limit);
            return Ok(Stage::Done);
        }
        let tool = &run.tools[index];
        let spec = tooling::find(tool)
            .filter(|s| bot.tools.contains(tool) && tooling::available(access, s))
            .ok_or_else(|| {
                bad(
                    "bot_tool_denied",
                    format!("第 {} 步已不可用：{tool}，已停止后续步骤", index + 1),
                )
            })?;
        let step = format!("第 {}/{} 步 · {}", index + 1, run.tools.len(), spec.title);
        let started_at = now_unix();
        if spec.classification == "read" {
            let read_params = tool_params.get(tool).cloned().unwrap_or(Value::Null);
            let outcome = tooling::execute_read(access, state, tool, &connection_ids, &read_params)
                .await
                .unwrap_or_else(|error| ToolOutcome {
                    status: "failed",
                    summary: error.public_message(),
                    evidence: Vec::new(),
                    alert: Some("unknown".into()),
                });
            let alert = alert_from_outcome(&outcome);
            let status = outcome.status;
            let token = cancel.clone();
            let call = db
                .with_conn(move |conn| {
                    if token.is_cancelled() || !run_is_active(conn, run_id)? {
                        return Err(cancelled_error());
                    }
                    insert_tool_call(
                        conn,
                        user_id,
                        bot_id,
                        run_id,
                        &spec.id,
                        "read",
                        status,
                        "",
                        &outcome.summary,
                        alert,
                        &outcome.evidence,
                        started_at,
                        Some(now_unix()),
                    )
                })
                .await?;
            let detail = format!("{step}：{}", clip(&call.summary, 400));
            push_tool_event(run, &call.tool_id, &detail, status);
            append_output(run, &detail);
            run.tool_calls.push(call);
            if (fixed && (status != "succeeded" || matches!(alert, "critical" | "unknown")))
                || (status != "succeeded" && !tool_params.is_empty())
            {
                let reason = format!(
                    "{step} 结果异常或无法确认，运行已停止；剩余 {} 步未执行。请检查证据并处理后再重试。",
                    run.tools.len() - index - 1
                );
                push_event(run, "error", &reason);
                append_output(run, &reason);
                run.status = "needs_attention".into();
                run.finished_at = Some(now_unix());
                return Ok(Stage::Done);
            }
            continue;
        }
        if fixed || run.has_event("webhook") || run.trigger_id.is_some() {
            return Err(bad("bot_tool_denied", "自动巡检或固定 Runbook 不允许写入"));
        }
        let params = tool_params
            .get(tool)
            .ok_or_else(|| bad("bot_tool_params_invalid", "缺少已验证的工具参数"))?;
        let mut plan = tooling::plan_write(tool, params)?;
        let binding = tooling::bind_write(access, &mut plan).await;
        let mut snapshot = run.clone();
        let token = cancel.clone();
        let (updated, denial) = db
            .with_conn(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let rules = intercept::load_rules(&tx, user_id)?;
                let mut gate = intercept::evaluate(&spec, &rules, &plan.tool_id, &plan.params);
                if gate.decision != "deny"
                    && let Err(error) = binding
                {
                    gate = GateDecision::system_deny(error.public_message());
                }
                let arguments_hash =
                    tool_arguments_hash(&plan, bot_id, run_id, intercept::revision(&tx, user_id)?)?;
                record_gate(
                    &tx,
                    user_id,
                    &mut snapshot,
                    &plan.tool_id,
                    &arguments_hash,
                    &gate,
                )?;
                let denied = gate.decision == "deny";
                let now = now_unix();
                let call = insert_tool_call(
                    &tx,
                    user_id,
                    bot_id,
                    run_id,
                    &plan.tool_id,
                    plan.classification,
                    if denied { "denied" } else { "needs_approval" },
                    &format!("run:{run_id}:{}", plan.tool_id),
                    if denied { &gate.detail } else { &plan.summary },
                    "",
                    &[],
                    started_at,
                    denied.then_some(now),
                )?;
                snapshot.tool_calls.push(call);
                if !denied {
                    snapshot.status = "waiting_approval".into();
                    snapshot.destination = plan.resource.clone();
                    push_tool_event(
                        &mut snapshot,
                        &plan.tool_id,
                        &format!("{step} · 待审批：{}", plan.summary),
                        "needs_approval",
                    );
                    snapshot.approval_id = Some(insert_approval(
                        &tx,
                        run_id,
                        bot_id,
                        user_id,
                        "tool_call",
                        "",
                        &plan.resource,
                        &plan.tool_id,
                        plan.classification,
                        &encode(&plan.params)?,
                        &plan.summary,
                        None,
                        None,
                        &arguments_hash,
                        "",
                        now,
                    )?);
                }
                if !save_run_unless_cancelled(&tx, &snapshot, None, &token)? {
                    return Err(cancelled_error());
                }
                tx.commit()?;
                Ok((snapshot, denied.then_some(gate.detail)))
            })
            .await?;
        *run = updated;
        if let Some(detail) = denial {
            return Err(AppError::forbidden("tool_gate_denied", detail));
        }
        return Ok(Stage::Waiting);
    }
    complete_tools_stage(access, state, bot, run, cancel).await
}

#[derive(Debug, Deserialize)]
struct MessageInput {
    content: String,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    skill: Option<String>,
    #[serde(default)]
    runbook: bool,
    #[serde(default)]
    history_count: u8,
    #[serde(default)]
    share_history: bool,
    #[serde(default)]
    tool_params: BTreeMap<String, Value>,
}

struct PreparedSelection {
    tools: Vec<String>,
    params: Map<String, Value>,
    skill_id: String,
    runbook: bool,
    history_count: u8,
    share_history: bool,
}

#[allow(clippy::too_many_arguments)]
fn insert_run_row(
    conn: &Connection,
    user_id: i64,
    bot: &Bot,
    session_id: i64,
    content: &str,
    selection: &PreparedSelection,
    trigger: &str,
    trigger_id: Option<i64>,
    retry_of: Option<i64>,
) -> Result<Run, AppError> {
    let now = now_unix();
    conn.execute(
        "INSERT INTO bot_runs (bot_id, session_id, user_id, status, runtime, content, output,
            destination, events_json, tools_json, connection_ids_json, tool_params_json,
            trigger, trigger_id, retry_of, skill_id, created_at)
         VALUES (?1, ?2, ?3, 'running', ?4, ?5, '', '', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            bot.id,
            session_id,
            user_id,
            bot.runtime,
            content,
            encode(&selection.events(conn, user_id, bot.id, session_id, trigger, now)?)?,
            encode(&selection.tools)?,
            encode(&bot.connection_ids)?,
            encode(&selection.params)?,
            if trigger == "webhook" {
                "manual"
            } else {
                trigger
            },
            trigger_id,
            retry_of,
            selection.skill_id,
            now
        ],
    )?;
    let id = conn.last_insert_rowid();
    load_run(conn, user_id, id)?.ok_or_else(not_found)
}

fn check_run_limit(conn: &Connection, user_id: i64, session_id: i64) -> Result<(), AppError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM bot_runs WHERE user_id=?1 AND session_id=?2",
        params![user_id, session_id],
        |row| row.get(0),
    )?;
    if count >= MAX_RUNS {
        return Err(bad("run_limit", "该会话的运行记录已达上限"));
    }
    Ok(())
}

async fn create_run(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<MessageInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    let session_id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let content = clean_text(&input.content, MAX_MESSAGE)?;
    let auth = access.clone();
    let db = auth.state.db.clone();
    let (run, bot) = db
        .with_conn({
            let auth = auth.clone();
            move |conn| -> Result<(Run, Bot), AppError> {
                let session = conn
                    .query_row(
                        "SELECT id, bot_id, title, summary, created_at, updated_at, 0, NULL FROM bot_sessions WHERE user_id=?1 AND id=?2",
                        params![auth.user_id, session_id],
                        session_from_row,
                    )
                    .optional()?
                    .ok_or_else(not_found)?;
                if session.summary == WEBHOOK_SESSION {
                    return Err(bad("bot_session_automatic", "Webhook 专用会话不接受人工任务，请新建会话"));
                }
                let bot = load_bot(conn, auth.user_id, session.bot_id)?.ok_or_else(not_found)?;
                if !bot.enabled {
                    return Err(bad("bot_disabled", "Bot 已停用"));
                }
                check_run_limit(conn, auth.user_id, session_id)?;
                let mut selection = prepare_selection(
                    &auth,
                    &bot,
                    input.tools.as_deref(),
                    input.skill.as_deref(),
                    input.runbook,
                    &input.tool_params,
                )?;
                selection.set_history(&bot, input.history_count, input.share_history)?;
                let run = insert_run_row(
                    conn,
                    auth.user_id,
                    &bot,
                    session_id,
                    &content,
                    &selection,
                    "manual",
                    None,
                    None,
                )?;
                Ok((run, bot))
            }
        })
        .await?;
    let response = run.clone();
    start_run_task(auth, access.state.clone(), bot, run);
    access
        .audit(
            "bot.run.create",
            &response.id.to_string(),
            "success",
            json!({"bot_id": response.bot_id}),
        )
        .await;
    Ok(Json(ApiResponse { data: response }))
}

async fn session_detail(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let session_id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let (session, runs) = access
        .state
        .db
        .with_conn(move |conn| -> Result<(Session, Vec<Run>), AppError> {
            let session =
                load_session(conn, user_id, session_id)?.ok_or_else(not_found)?;
            let mut stmt = conn.prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM bot_runs WHERE user_id=?1 AND session_id=?2 ORDER BY id DESC LIMIT 100"
            ))?;
            let mut runs = stmt
                .query_map(params![user_id, session_id], run_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for run in &mut runs {
                run.fill_details(conn, user_id)?;
            }
            Ok((session, runs))
        })
        .await?;
    Ok(Json(ApiResponse {
        data: json!({ "session": session, "runs": runs }),
    }))
}

async fn run_detail(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    let id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let run = access
        .state
        .db
        .with_conn(move |conn| load_run(conn, user_id, id)?.ok_or_else(not_found))
        .await?;
    Ok(Json(ApiResponse { data: run }))
}

async fn cancel_run(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    let id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let state = access.state.clone();
    let db = state.db.clone();
    let run = db
        .with_conn(move |conn| -> Result<Run, AppError> {
            let run = load_run(conn, user_id, id)?.ok_or_else(not_found)?;
            if !matches!(
                run.status.as_str(),
                "running" | "queued" | "waiting_approval"
            ) {
                return Ok(run);
            }
            let now = now_unix();
            let changed = conn.execute(
                "UPDATE bot_runs SET status='cancelled'
                 WHERE id=?1 AND user_id=?2 AND status IN ('running','queued','waiting_approval')",
                params![id, user_id],
            )?;
            if changed != 1 {
                return load_run(conn, user_id, id)?.ok_or_else(not_found);
            }
            if let Some(approval_id) = run.approval_id {
                conn.execute(
                    "UPDATE bot_approvals SET status='denied', decided_at=?1
                     WHERE id=?2 AND status='pending'",
                    params![now, approval_id],
                )?;
            }
            conn.execute(
                "UPDATE bot_tool_calls SET status='cancelled', finished_at=?1
                 WHERE run_id=?2 AND status='needs_approval'",
                params![now, id],
            )?;
            let cancelled = cancelled_run(&run, now, "用户取消了本次运行");
            save_run(conn, &cancelled, Some(now))?;
            if let Some(token) = state.bot_tasks.lock().unwrap().get(&id) {
                token.cancel();
            }
            load_run(conn, user_id, id)?.ok_or_else(not_found)
        })
        .await?;
    access
        .audit("bot.run.cancel", &id.to_string(), "success", json!({}))
        .await;
    Ok(Json(ApiResponse { data: run }))
}

async fn retry_run(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    let old_id = parse_id(&raw_id)?;
    let auth = access.clone();
    let db = auth.state.db.clone();
    let (new_run, bot) = db
        .with_conn({
            let auth = auth.clone();
            move |conn| -> Result<(Run, Bot), AppError> {
                let old = load_run(conn, auth.user_id, old_id)?.ok_or_else(not_found)?;
                if matches!(
                    old.status.as_str(),
                    "running" | "queued" | "waiting_approval"
                ) {
                    return Err(bad("run_active", "运行尚未结束，不能重试"));
                }
                let bot = load_bot(conn, auth.user_id, old.bot_id)?.ok_or_else(not_found)?;
                if !bot.enabled {
                    return Err(bad("bot_disabled", "Bot 已停用"));
                }
                let session = load_session(conn, auth.user_id, old.session_id)?
                    .filter(|s| s.bot_id == bot.id).ok_or_else(not_found)?;
                if session.summary == WEBHOOK_SESSION {
                    return Err(bad("bot_session_automatic", "Webhook 专用会话不接受人工重试，请重新触发"));
                }
                check_run_limit(conn, auth.user_id, old.session_id)?;
                let (accounts, raw): (String, String) = conn.query_row(
                    "SELECT connection_ids_json, tool_params_json FROM bot_runs WHERE id=?1 AND user_id=?2",
                    params![old.id, auth.user_id], |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if old.tools.iter().any(|id| id == "connections.list") && parse_i64_list(&accounts) != bot.connection_ids {
                    return Err(bad("bot_connection_invalid", "连接范围已变更，请重新选择并发起运行"));
                }
                // A retry is a fresh request. It never carries forward permission to disclose history.
                let selection = prepare_selection(
                    &auth, &bot, Some(&old.tools), Some(&old.skill_id), old.has_event("runbook"),
                    &serde_json::from_str(&raw).map_err(|_| bad("bot_tool_params_invalid", "原工具参数不可用，请重新发起"))?,
                )?;
                let run = insert_run_row(
                    conn,
                    auth.user_id,
                    &bot,
                    old.session_id,
                    &old.content,
                    &selection,
                    "retry",
                    old.trigger_id,
                    Some(old.id),
                )?;
                Ok((run, bot))
            }
        })
        .await?;
    let response = new_run.clone();
    start_run_task(auth, access.state.clone(), bot, new_run);
    access
        .audit(
            "bot.run.retry",
            &response.id.to_string(),
            "success",
            json!({"retry_of": old_id}),
        )
        .await;
    Ok(Json(ApiResponse { data: response }))
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Memory {
    pub id: i64,
    pub bot_id: i64,
    pub session_id: Option<i64>,
    pub kind: String,
    pub content: String,
    pub source_run_id: Option<i64>,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

fn memory_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
    Ok(Memory {
        id: row.get(0)?,
        bot_id: row.get(1)?,
        session_id: row.get(2)?,
        kind: row.get(3)?,
        content: row.get(4)?,
        source_run_id: row.get(5)?,
        pinned: row.get::<_, i64>(6)? != 0,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

const MEMORY_COLUMNS: &str =
    "id, bot_id, session_id, kind, content, source_run_id, pinned, created_at, updated_at";

fn valid_memory_kind(kind: &str) -> bool {
    matches!(kind, "fact" | "preference" | "summary" | "instruction")
}

fn load_memory(conn: &Connection, user_id: i64, id: i64) -> Result<Option<Memory>, AppError> {
    conn.query_row(
        &format!("SELECT {MEMORY_COLUMNS} FROM bot_memory WHERE id=?1 AND user_id=?2"),
        params![id, user_id],
        memory_from_row,
    )
    .optional()
    .map_err(Into::into)
}

async fn list_memory(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let bot_id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let items = access
        .state
        .db
        .with_conn(move |conn| -> Result<Vec<Memory>, AppError> {
            if load_bot(conn, user_id, bot_id)?.is_none() {
                return Err(not_found());
            }
            let mut stmt = conn.prepare(&format!(
                "SELECT {MEMORY_COLUMNS} FROM bot_memory WHERE user_id=?1 AND bot_id=?2
                 ORDER BY pinned DESC, id DESC LIMIT ?3"
            ))?;
            let items = stmt
                .query_map(
                    params![user_id, bot_id, MAX_MEMORY_PER_BOT],
                    memory_from_row,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(items)
        })
        .await?;
    Ok(Json(ApiResponse {
        data: json!({ "items": items }),
    }))
}

#[derive(Debug, Deserialize)]
struct MemoryInput {
    content: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
}

async fn create_memory(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<MemoryInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Memory>>, AppError> {
    let bot_id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    let content = clean_text(&input.content, MAX_MEMORY)?;
    let kind = input.kind.unwrap_or_else(|| "fact".into());
    if !valid_memory_kind(&kind) {
        return Err(bad("memory_invalid", "不支持的记忆类型"));
    }
    let pinned = input.pinned.unwrap_or(false);
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let memory = db
        .with_conn(move |conn| -> Result<Memory, AppError> {
            if load_bot(conn, user_id, bot_id)?.is_none() {
                return Err(not_found());
            }
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM bot_memory WHERE user_id=?1 AND bot_id=?2",
                params![user_id, bot_id],
                |row| row.get(0),
            )?;
            if count >= MAX_MEMORY_PER_BOT {
                return Err(bad("memory_limit", "该 Bot 的记忆数量已达上限"));
            }
            let now = now_unix();
            conn.execute(
                "INSERT INTO bot_memory (user_id, bot_id, kind, content, pinned, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![user_id, bot_id, kind, content, i64::from(pinned), now],
            )?;
            let id = conn.last_insert_rowid();
            load_memory(conn, user_id, id)?.ok_or_else(not_found)
        })
        .await?;
    access
        .audit(
            "bot.memory.create",
            &memory.id.to_string(),
            "success",
            json!({"bot_id": bot_id, "kind": memory.kind}),
        )
        .await;
    Ok(Json(ApiResponse { data: memory }))
}

#[derive(Debug, Deserialize)]
struct MemoryUpdate {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
}

async fn update_memory(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
    payload: Result<Json<MemoryUpdate>, JsonRejection>,
) -> Result<Json<ApiResponse<Memory>>, AppError> {
    let id = parse_id(&raw_id)?;
    let input = json_body(payload)?;
    if input.content.is_none() && input.pinned.is_none() {
        return Err(bad("memory_invalid", "没有需要更新的内容"));
    }
    let content = match input.content {
        Some(value) => Some(clean_text(&value, MAX_MEMORY)?),
        None => None,
    };
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let memory = db
        .with_conn(move |conn| -> Result<Memory, AppError> {
            let current = load_memory(conn, user_id, id)?.ok_or_else(not_found)?;
            conn.execute(
                "UPDATE bot_memory SET content=?1, pinned=?2, updated_at=?3 WHERE id=?4 AND user_id=?5",
                params![
                    content.unwrap_or(current.content),
                    i64::from(input.pinned.unwrap_or(current.pinned)),
                    now_unix(),
                    id,
                    user_id
                ],
            )?;
            load_memory(conn, user_id, id)?.ok_or_else(not_found)
        })
        .await?;
    access
        .audit(
            "bot.memory.update",
            &memory.id.to_string(),
            "success",
            json!({"pinned": memory.pinned}),
        )
        .await;
    Ok(Json(ApiResponse { data: memory }))
}

async fn delete_memory(
    access: Access,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let id = parse_id(&raw_id)?;
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let removed = db
        .with_conn(move |conn| -> Result<bool, AppError> {
            let changed = conn.execute(
                "DELETE FROM bot_memory WHERE id=?1 AND user_id=?2",
                params![id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await?;
    if !removed {
        return Err(not_found());
    }
    access
        .audit("bot.memory.delete", &id.to_string(), "success", json!({}))
        .await;
    Ok(Json(ApiResponse {
        data: json!({ "ok": true }),
    }))
}

#[derive(Debug, Serialize)]
struct ApprovalView {
    id: i64,
    kind: String,
    status: String,
    bot_id: i64,
    bot_name: String,
    run_id: i64,
    tool_id: String,
    classification: String,
    runtime: String,
    destination: String,
    summary: String,
    preview: String,
    params: Option<Value>,
    created_at: i64,
    expires_at: i64,
    decided_at: Option<i64>,
    connection_id: Option<i64>,
    connection_revision: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ApprovalQuery {
    #[serde(default)]
    status: Option<String>,
}

async fn list_approvals(
    access: Access,
    Query(query): Query<ApprovalQuery>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let filter = query.status.as_deref().unwrap_or("pending");
    if !matches!(filter, "pending" | "all") {
        return Err(bad("invalid_input", "审批状态仅支持 pending 或 all"));
    }
    let _ = expire_approvals(&access.state.db).await;
    let user_id = access.user_id;
    let only_pending = filter == "pending";
    let (items, pending_count) = access
        .state
        .db
        .with_conn(move |conn| -> Result<(Vec<ApprovalView>, i64), AppError> {
            let mut stmt = conn.prepare(
                "SELECT a.id, a.kind, a.status, a.bot_id, b.name, a.run_id, a.tool_id,
                        a.classification, a.runtime, a.destination, a.summary, a.prompt,
                        a.params_json, a.created_at, a.expires_at, a.decided_at,
                        a.connection_id, a.connection_revision
                 FROM bot_approvals a JOIN bots b ON b.id=a.bot_id
                 WHERE a.user_id=?1 AND (?2 = 0 OR a.status = 'pending')
                 ORDER BY CASE a.status WHEN 'pending' THEN 0 ELSE 1 END, a.id DESC LIMIT 100",
            )?;
            let rows = stmt.query_map(params![user_id, i64::from(only_pending)], |row| {
                let kind: String = row.get(1)?;
                let prompt: String = row.get(11)?;
                let params_json: String = row.get(12)?;
                let (preview, params) = if kind == "model_share" {
                    (prompt, None)
                } else {
                    (
                        String::new(),
                        Some(Value::Object(parse_object(&params_json))),
                    )
                };
                Ok(ApprovalView {
                    id: row.get(0)?,
                    kind,
                    status: row.get(2)?,
                    bot_id: row.get(3)?,
                    bot_name: row.get(4)?,
                    run_id: row.get(5)?,
                    tool_id: row.get(6)?,
                    classification: row.get(7)?,
                    runtime: row.get(8)?,
                    destination: row.get(9)?,
                    summary: row.get(10)?,
                    preview,
                    params,
                    created_at: row.get(13)?,
                    expires_at: row.get(14)?,
                    decided_at: row.get(15)?,
                    connection_id: row.get(16)?,
                    connection_revision: row.get(17)?,
                })
            })?;
            let items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            let pending_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM bot_approvals WHERE user_id=?1 AND status='pending'",
                [user_id],
                |row| row.get(0),
            )?;
            Ok((items, pending_count))
        })
        .await?;
    Ok(Json(ApiResponse {
        data: json!({ "items": items, "pending_count": pending_count }),
    }))
}

#[derive(Debug)]
struct ApprovalRow {
    id: i64,
    run_id: i64,
    bot_id: i64,
    kind: String,
    status: String,
    runtime: String,
    destination: String,
    tool_id: String,
    classification: String,
    params_json: String,
    summary: String,
    connection_id: Option<i64>,
    connection_revision: Option<i64>,
    arguments_hash: String,
    prompt: String,
    expires_at: i64,
}

fn load_approval(
    conn: &Connection,
    user_id: i64,
    id: i64,
) -> Result<Option<ApprovalRow>, AppError> {
    conn.query_row(
        "SELECT id, run_id, bot_id, kind, status, runtime, destination, tool_id, classification,
                params_json, summary, connection_id, connection_revision, arguments_hash, prompt, expires_at
         FROM bot_approvals WHERE user_id=?1 AND id=?2",
        params![user_id, id],
        |row| {
            Ok(ApprovalRow {
                id: row.get(0)?,
                run_id: row.get(1)?,
                bot_id: row.get(2)?,
                kind: row.get(3)?,
                status: row.get(4)?,
                runtime: row.get(5)?,
                destination: row.get(6)?,
                tool_id: row.get(7)?,
                classification: row.get(8)?,
                params_json: row.get(9)?,
                summary: row.get(10)?,
                connection_id: row.get(11)?,
                connection_revision: row.get(12)?,
                arguments_hash: row.get(13)?,
                prompt: row.get(14)?,
                expires_at: row.get(15)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

async fn approve_approval(
    access: Access,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    decide_approval(access, &id, true).await
}

async fn deny_approval(
    access: Access,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    decide_approval(access, &id, false).await
}

enum ApprovalDecision {
    Denied,
    Invalidated,
    ModelShare {
        runtime: String,
        prompt: String,
        destination: String,
        connection_id: Option<i64>,
        revision: Option<i64>,
    },
    ToolCall {
        bot_id: i64,
        plan: tooling::WritePlan,
        arguments_hash: String,
        claimed_call_id: i64,
        next_index: usize,
    },
}

fn denied_approval_run(run: &Run, approval: &ApprovalRow, now: i64) -> Run {
    let mut denied = run.clone();
    denied.status = "cancelled".into();
    denied.finished_at = Some(now);
    denied.approval_id = None;
    if approval.kind == "tool_call" {
        denied.events.push(RunEvent {
            kind: "approval_decision".into(),
            detail: format!("已拒绝执行工具：{}", approval.tool_id),
            at: now,
            tool_id: approval.tool_id.clone(),
            status: Some("denied".into()),
            decided_by: Some("human".into()),
            rule_id: None,
        });
        append_output(&mut denied, "\n\n已拒绝执行该工具，本次运行已取消。");
    } else {
        denied.events.push(RunEvent {
            kind: "denied".into(),
            detail: "用户拒绝发送巡检内容".into(),
            at: now,
            tool_id: String::new(),
            status: None,
            decided_by: Some("human".into()),
            rule_id: None,
        });
        append_output(&mut denied, "\n\n已拒绝向模型发送巡检内容。");
    }
    denied
}

fn invalidate_approval_tx(
    conn: &Connection,
    user_id: i64,
    approval: &ApprovalRow,
    mut stale: Run,
    gate: GateDecision,
    now: i64,
) -> Result<(Run, ApprovalDecision), AppError> {
    conn.execute(
        "UPDATE bot_approvals SET status='expired', decided_at=?1 WHERE id=?2 AND status='pending'",
        params![now, approval.id],
    )?;
    if approval.kind == "tool_call" {
        conn.execute("UPDATE bot_tool_calls SET status='cancelled', finished_at=?1 WHERE run_id=?2 AND status='needs_approval'", params![now, stale.id])?;
        record_gate(
            conn,
            user_id,
            &mut stale,
            &approval.tool_id,
            &approval.arguments_hash,
            &gate,
        )?;
    }
    stale.status = "needs_attention".into();
    stale.finished_at = Some(now);
    stale.approval_id = None;
    append_output(&mut stale, &gate.detail);
    stale.events.push(RunEvent {
        kind: "approval_invalid".into(),
        detail: clip(&gate.detail, MAX_DETAIL),
        at: now,
        tool_id: approval.tool_id.clone(),
        status: None,
        decided_by: Some(gate.decided_by.into()),
        rule_id: gate.rule_id,
    });
    save_run(conn, &stale, Some(now))?;
    Ok((
        load_run(conn, user_id, stale.id)?.ok_or_else(not_found)?,
        ApprovalDecision::Invalidated,
    ))
}

/// Validate, claim and persist an approval decision in a single DB lock.
/// Only one concurrent decision can flip `status='pending'` and reach execution.
#[allow(clippy::too_many_arguments)]
fn decide_approval_tx(
    conn: &Connection,
    access: &Access,
    state: &AppState,
    token: &Arc<CancelToken>,
    user_id: i64,
    approval_id: i64,
    approved: bool,
    now: i64,
    credential_valid: bool,
) -> Result<(Run, ApprovalDecision), AppError> {
    let approval = load_approval(conn, user_id, approval_id)?.ok_or_else(not_found)?;
    let run = load_run(conn, user_id, approval.run_id)?.ok_or_else(not_found)?;
    if token.is_cancelled()
        || approval.bot_id != run.bot_id
        || run.approval_id != Some(approval.id)
        || approval.status != "pending"
        || approval.expires_at <= now
        || run.status != "waiting_approval"
    {
        return Err(stale_approval());
    }
    let expected_destination = crate::bot_runtime::destination(&approval.runtime);
    if approval.kind == "model_share" && approval.destination != expected_destination {
        return Err(stale_approval());
    }

    if !approved {
        let rows = conn.execute(
            "UPDATE bot_approvals SET status='denied', decided_at=?1 WHERE id=?2 AND status='pending'",
            params![now, approval.id],
        )?;
        if rows != 1 {
            return Err(stale_approval());
        }
        if approval.kind == "tool_call" {
            conn.execute(
                "UPDATE bot_tool_calls SET status='denied', finished_at=?1
                 WHERE run_id=?2 AND tool_id=?3 AND status='needs_approval'",
                params![now, run.id, approval.tool_id],
            )?;
        }
        let mut denied = denied_approval_run(&run, &approval, now);
        if approval.kind == "tool_call" {
            gate::human_decision(conn, user_id, &mut denied, &approval, false)?;
        }
        save_run(conn, &denied, Some(now))?;
        let reloaded = load_run(conn, user_id, run.id)?.ok_or_else(not_found)?;
        return Ok((reloaded, ApprovalDecision::Denied));
    }

    require_run(access)?;
    let bot = load_bot(conn, user_id, run.bot_id)?.ok_or_else(not_found)?;
    if approval.kind == "model_share" {
        let expected_hash = model_share_hash(
            &approval.runtime,
            &expected_destination,
            approval.connection_id,
            approval.connection_revision,
            &approval.prompt,
        );
        if expected_hash != approval.arguments_hash
            || !bot.enabled
            || bot.runtime != approval.runtime
            || bot.connection_id != approval.connection_id
            || (approval.connection_revision.is_some() && !credential_valid)
            || (is_cli_runtime(&approval.runtime) && !access.allows("users.manage"))
        {
            return invalidate_approval_tx(
                conn,
                user_id,
                &approval,
                run,
                GateDecision::system_deny(
                    "账号凭据或权限已变更，本次审批已失效，请重新发起巡检后确认。",
                ),
                now,
            );
        }
        let rows = conn.execute(
            "UPDATE bot_approvals SET status='approved', decided_at=?1 WHERE id=?2 AND status='pending'",
            params![now, approval.id],
        )?;
        if rows != 1 {
            return Err(stale_approval());
        }
        let mut approved_run = run.clone();
        approved_run.status = "running".into();
        approved_run.approval_id = None;
        approved_run.events.push(RunEvent {
            kind: "approval_decision".into(),
            detail: format!("已批准将巡检内容发送至 {}", approval.destination),
            at: now,
            tool_id: String::new(),
            status: Some("approved".into()),
            decided_by: Some("human".into()),
            rule_id: None,
        });
        save_run(conn, &approved_run, None)?;
        state
            .bot_tasks
            .lock()
            .unwrap()
            .insert(run.id, token.clone());
        let reloaded = load_run(conn, user_id, run.id)?.ok_or_else(not_found)?;
        return Ok((
            reloaded,
            ApprovalDecision::ModelShare {
                runtime: approval.runtime.clone(),
                prompt: approval.prompt.clone(),
                destination: approval.destination.clone(),
                connection_id: approval.connection_id,
                revision: approval.connection_revision,
            },
        ));
    }

    if !bot.enabled
        || !bot.tools.contains(&approval.tool_id)
        || run.has_event("runbook")
        || run.has_event("webhook")
        || run.trigger_id.is_some()
        || !tooling::find(&approval.tool_id).is_some_and(|spec| {
            matches!(spec.classification.as_str(), "write" | "sensitive_write")
                && spec.classification == approval.classification
                && tooling::available(access, &spec)
        })
    {
        return invalidate_approval_tx(
            conn,
            user_id,
            &approval,
            run,
            GateDecision::system_deny("权限或工具定义已变更，本次审批无法执行。"),
            now,
        );
    }
    let params: Value =
        serde_json::from_str(&approval.params_json).map_err(|_| stale_approval())?;
    let plan = tooling::plan_write(&approval.tool_id, &params)?;
    if plan.params != params
        || plan.resource != approval.destination
        || plan.summary != approval.summary
    {
        return Err(stale_approval());
    }
    if let Some(gate) = gate::recheck(
        conn,
        user_id,
        &plan,
        approval.bot_id,
        approval.run_id,
        &approval.arguments_hash,
    )? {
        return invalidate_approval_tx(conn, user_id, &approval, run, gate, now);
    }
    let claimed = run
        .tool_calls
        .last()
        .filter(|call| {
            call.status == "needs_approval"
                && call.tool_id == plan.tool_id
                && call.classification == plan.classification
        })
        .ok_or_else(stale_approval)?;
    let next_index = run.tool_calls.len();
    if run.tools.get(next_index - 1) != Some(&plan.tool_id)
        || run.tool_calls[..next_index - 1]
            .iter()
            .zip(&run.tools)
            .any(|(call, id)| call.tool_id != *id || call.status != "succeeded")
    {
        return Err(stale_approval());
    }
    let rows = conn.execute(
        "UPDATE bot_approvals SET status='approved', decided_at=?1 WHERE id=?2 AND status='pending'",
        params![now, approval.id],
    )?;
    if rows != 1 {
        return Err(stale_approval());
    }
    // The existing schema has no in-flight tool status. Reserve as unknown, not
    // pending or succeeded: a crash after dispatch must never look safe to replay.
    let reserved = conn.execute(
        "UPDATE bot_tool_calls SET status='unknown', arguments_hash=?1
         WHERE id=?2 AND user_id=?3 AND run_id=?4 AND bot_id=?5 AND tool_id=?6
           AND idempotency_key=?7 AND status='needs_approval'",
        params![
            approval.arguments_hash,
            claimed.id,
            user_id,
            run.id,
            bot.id,
            plan.tool_id,
            format!("run:{}:{}", run.id, plan.tool_id)
        ],
    )?;
    if reserved != 1 {
        return Err(stale_approval());
    }
    let mut save_approved = run.clone();
    gate::human_decision(conn, user_id, &mut save_approved, &approval, true)?;
    save_approved.status = "running".into();
    save_approved.approval_id = None;
    save_approved.destination = plan.resource.clone();
    save_approved.events.push(RunEvent {
        kind: "approval_decision".into(),
        detail: format!("已批准执行工具：{}", plan.summary),
        at: now,
        tool_id: plan.tool_id.clone(),
        status: Some("approved".into()),
        decided_by: Some("human".into()),
        rule_id: None,
    });
    append_output(
        &mut save_approved,
        &format!("\n\n已批准执行：{}", plan.summary),
    );
    save_run(conn, &save_approved, None)?;
    state
        .bot_tasks
        .lock()
        .unwrap()
        .insert(run.id, token.clone());
    let reloaded = load_run(conn, user_id, run.id)?.ok_or_else(not_found)?;
    Ok((
        reloaded,
        ApprovalDecision::ToolCall {
            bot_id: approval.bot_id,
            plan,
            arguments_hash: approval.arguments_hash,
            claimed_call_id: claimed.id,
            next_index,
        },
    ))
}

async fn decide_approval(
    access: Access,
    raw_id: &str,
    approved: bool,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    let approval_id = parse_id(raw_id)?;
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let state = access.state.clone();
    let approval = db
        .with_conn(move |conn| load_approval(conn, user_id, approval_id))
        .await?
        .ok_or_else(not_found)?;
    let credential_valid = if approved
        && approval.kind == "model_share"
        && approval.runtime == "llm"
        && approval.connection_id.is_some()
    {
        let connection_id = approval.connection_id.unwrap_or_default();
        matches!(
            crate::connections::llm_credentials(&db, user_id, connection_id).await,
            Ok((_, _, revision)) if Some(revision) == approval.connection_revision
        )
    } else {
        true
    };

    let token = Arc::new(CancelToken::default());
    let result = db
        .with_conn({
            let access = access.clone();
            let state = state.clone();
            let token = token.clone();
            move |conn| {
                let tx = conn.unchecked_transaction()?;
                let result = decide_approval_tx(
                    &tx,
                    &access,
                    &state,
                    &token,
                    user_id,
                    approval_id,
                    approved,
                    now_unix(),
                    credential_valid,
                )?;
                tx.commit()?;
                Ok(result)
            }
        })
        .await;
    let (run, decision) = match result {
        Ok(value) => value,
        Err(error) => {
            state
                .bot_tasks
                .lock()
                .unwrap()
                .retain(|_, t| !Arc::ptr_eq(t, &token));
            return Err(error);
        }
    };
    match &decision {
        ApprovalDecision::Denied => {
            state
                .bot_tasks
                .lock()
                .unwrap()
                .retain(|_, t| !Arc::ptr_eq(t, &token));
            access
                .audit(
                    "bot.approval.deny",
                    &approval_id.to_string(),
                    "success",
                    json!({"run_id": run.id, "kind": approval.kind, "decided_by": "human"}),
                )
                .await;
            return Ok(Json(ApiResponse { data: run }));
        }
        ApprovalDecision::Invalidated => {
            state
                .bot_tasks
                .lock()
                .unwrap()
                .retain(|_, t| !Arc::ptr_eq(t, &token));
            access
                .audit(
                    "bot.approval.invalidate",
                    &approval_id.to_string(),
                    "success",
                    json!({"run_id": run.id, "kind": approval.kind, "tool_id": approval.tool_id}),
                )
                .await;
            return Ok(Json(ApiResponse { data: run }));
        }
        _ => {}
    }

    let mut current = run.clone();
    tokio::spawn(async move {
        let run_id = current.id;
        let bot_id = current.bot_id;
        let context = async {
            let access = hub::user_access(&state, user_id).await?;
            require_run(&access)?;
            if !access.allows("bots.approve") {
                return Err(stale_approval());
            }
            let bot = state
                .db
                .with_conn(move |conn| load_bot(conn, user_id, bot_id))
                .await?
                .filter(|bot| bot.enabled)
                .ok_or_else(not_found)?;
            Ok::<_, AppError>((access, bot))
        }
        .await;
        let (access, bot) = match context {
            Ok(context) => context,
            Err(error) => {
                let failed = failed_run(&current, now_unix(), &error.public_message());
                let save_token = token.clone();
                let _ = state
                    .db
                    .with_conn(move |conn| {
                        save_run_unless_cancelled(conn, &failed, failed.finished_at, &save_token)
                    })
                    .await;
                finish_task(&state, run_id, &token);
                return;
            }
        };
        let result = resume_approved(&access, &state, &bot, &mut current, decision, &token).await;
        handle_stage_result(&access, &state, &bot, current, result, &token).await;
    });
    access.audit("bot.approval.approve", &approval_id.to_string(), "success",
        json!({"run_id": run.id, "kind": approval.kind, "tool_id": approval.tool_id, "runtime": approval.runtime, "decided_by": "human"})).await;
    Ok(Json(ApiResponse { data: run }))
}

async fn resume_approved(
    access: &Access,
    state: &AppState,
    bot: &Bot,
    run: &mut Run,
    decision: ApprovalDecision,
    token: &Arc<CancelToken>,
) -> Result<Stage, AppError> {
    let run_id = run.id;
    if token.is_cancelled() || !is_run_active(&state.db, run_id).await {
        return Err(cancelled_error());
    }
    match decision {
        ApprovalDecision::ModelShare {
            runtime,
            prompt,
            destination,
            connection_id,
            revision,
        } => {
            if bot.runtime != runtime
                || bot.connection_id != connection_id
                || (is_cli_runtime(&runtime) && !access.allows("users.manage"))
                || destination != crate::bot_runtime::destination(&runtime)
            {
                return Err(stale_approval());
            }
            let result = crate::bot_runtime::summarize(
                &state.db,
                access.user_id,
                &runtime,
                connection_id,
                revision,
                &prompt,
            )
            .await;
            if token.is_cancelled() {
                return Err(cancelled_error());
            }
            match result {
                Ok(summary) => {
                    run.status = if run
                        .tool_calls
                        .iter()
                        .any(|call| call.status != "succeeded" || call.alert == "critical")
                    {
                        "needs_attention"
                    } else {
                        "succeeded"
                    }
                    .into();
                    append_output(run, &format!("\n\n模型摘要：\n{}", clip(&summary, 8000)));
                    push_event(run, "summary", &format!("摘要已生成：{destination}"));
                    if store_run_memory(&state.db, bot, run, access.user_id).await? {
                        push_event(run, "memory", "已记录本次运行摘要记忆");
                    }
                }
                Err(error) => {
                    run.status =
                        if matches!(error.code(), "bot_summary_timeout" | "bot_summary_failed") {
                            "needs_attention"
                        } else {
                            "failed"
                        }
                        .into();
                    let message = error.public_message();
                    append_output(run, &format!("\n\n摘要生成失败：{}", clip(&message, 400)));
                    push_event(run, "error", &message);
                }
            }
            Ok(Stage::Done)
        }
        ApprovalDecision::ToolCall {
            bot_id,
            plan,
            arguments_hash,
            claimed_call_id,
            next_index,
        } => {
            if bot_id != bot.id
                || !bot.tools.contains(&plan.tool_id)
                || !tooling::find(&plan.tool_id).is_some_and(|s| tooling::available(access, &s))
            {
                return Err(stale_approval());
            }
            let Some(plan) =
                gate::dispatch_guard(access, bot, run, claimed_call_id, plan, arguments_hash)
                    .await?
            else {
                return Ok(Stage::Done);
            };
            if token.is_cancelled() {
                return Err(cancelled_error());
            }
            let tooling::WritePlan {
                tool_id,
                summary,
                params,
                ..
            } = plan;
            let outcome = tooling::execute_write(access, state, &tool_id, &params)
                .await
                .unwrap_or_else(|error| ToolOutcome {
                    status: "failed",
                    summary: error.public_message(),
                    evidence: Vec::new(),
                    alert: Some("critical".into()),
                });
            let status = match outcome.status {
                "succeeded" | "failed" | "unknown" => outcome.status,
                _ => "unknown",
            };
            let alert = alert_from_outcome(&outcome);
            let finished = now_unix();
            let outcome = state
                .db
                .with_conn(move |conn| {
                    update_tool_call(
                        conn,
                        claimed_call_id,
                        status,
                        &outcome.summary,
                        alert,
                        &outcome.evidence,
                        finished,
                    )?;
                    Ok(outcome)
                })
                .await?;
            if token.is_cancelled() {
                return Err(cancelled_error());
            }
            let call = run
                .tool_calls
                .last_mut()
                .filter(|call| call.id == claimed_call_id)
                .ok_or_else(stale_approval)?;
            call.status = status.into();
            call.summary = clip(&outcome.summary, 1000);
            call.alert = alert.into();
            call.evidence = outcome.evidence;
            call.finished_at = Some(finished);
            push_tool_event(run, &tool_id, &outcome.summary, status);
            append_output(
                run,
                &format!(
                    "第 {next_index}/{} 步 · {summary}：{status}｜{}",
                    run.tools.len(),
                    clip(&outcome.summary, 400)
                ),
            );
            if status != "succeeded" {
                run.status = if status == "unknown" {
                    "needs_attention"
                } else {
                    "failed"
                }
                .into();
                append_output(
                    run,
                    "写入未确认成功，后续步骤已停止。请先核实实际状态，避免重复操作。",
                );
                return Ok(Stage::Done);
            }
            execute_run(access, state, bot, run, next_index, token).await
        }
        ApprovalDecision::Denied | ApprovalDecision::Invalidated => unreachable!(),
    }
}

/// Mark expired approvals and their waiting runs as `needs_attention`.
pub(crate) async fn expire_approvals(db: &Db) -> Result<(), AppError> {
    let now = now_unix();
    let expired = db
        .with_conn(
            move |conn| -> Result<Vec<(i64, i64, i64, String)>, AppError> {
                let mut stmt = conn.prepare(
                    "SELECT id, run_id, user_id, kind FROM bot_approvals
                 WHERE status='pending' AND expires_at <= ?1 ORDER BY id ASC LIMIT 100",
                )?;
                let rows = stmt
                    .query_map([now], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            },
        )
        .await?;
    for (approval_id, run_id, user_id, kind) in expired {
        db.with_conn(move |conn| -> Result<(), AppError> {
            let changed = conn.execute(
                "UPDATE bot_approvals SET status='expired', decided_at=?1
                 WHERE id=?2 AND status='pending' AND expires_at <= ?1",
                params![now, approval_id],
            )?;
            if changed == 1
                && let Some(mut run) = load_run(conn, user_id, run_id)?
                && run.status == "waiting_approval"
                && run.approval_id == Some(approval_id)
            {
                run.status = "needs_attention".into();
                run.finished_at = Some(now);
                run.approval_id = None;
                append_output(&mut run, "\n\n审批已过期，本次操作未执行，请重新发起。");
                run.events.push(RunEvent {
                    kind: "approval_invalid".into(),
                    detail: "审批超过有效期，已自动失效".into(),
                    at: now,
                    tool_id: String::new(),
                    status: Some("expired".into()),
                    decided_by: Some("system".into()),
                    rule_id: None,
                });
                if kind == "tool_call" {
                    conn.execute(
                        "UPDATE bot_tool_calls SET status='cancelled', finished_at=?1
                         WHERE run_id=?2 AND status='needs_approval'",
                        params![now, run_id],
                    )?;
                }
                save_run(conn, &run, Some(now))?;
            }
            Ok(())
        })
        .await?;
    }
    // Bound approval history so disclosed prompts and approval views cannot grow forever.
    db.with_conn(move |conn| -> Result<(), AppError> {
        conn.execute(
            "DELETE FROM bot_approvals
             WHERE status <> 'pending'
               AND (created_at < ?1 OR id NOT IN (
                   SELECT id FROM bot_approvals
                   WHERE user_id = bot_approvals.user_id AND status <> 'pending'
                   ORDER BY id DESC LIMIT 200
               ))",
            [now - 30 * 24 * 3600],
        )?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Start an automated run (interval, health or webhook). Reuses one session
/// per trigger, skips when an active run exists and only executes read tools.
pub(crate) async fn start_triggered_run(
    state: &AppState,
    user_id: i64,
    bot_id: i64,
    trigger_id: Option<i64>,
    trigger_kind: &str,
    task: &str,
) -> Result<Option<Run>, AppError> {
    let trigger_kind = match trigger_kind {
        "manual" | "schedule" | "health" => trigger_kind,
        "webhook" if trigger_id.is_none() => trigger_kind,
        _ => return Err(bad("bot_trigger_invalid", "触发方式无效")),
    }
    .to_string();
    let access = hub::user_access(state, user_id).await?;
    require_run(&access)?;
    let db = state.db.clone();
    let task = task.to_string();
    // Session reuse, active-run check and insertion share one DB lock so
    // concurrent manual and scheduled triggers cannot launch duplicate runs.
    let built = db
        .with_conn({
            let access = access.clone();
            move |conn| -> Result<Option<(Run, Bot)>, AppError> {
                let bot = load_bot(conn, user_id, bot_id)?.ok_or_else(not_found)?;
                        if !bot.enabled {
                    return Err(bad("bot_disabled", "Bot 已停用"));
                }
                if is_cli_runtime(&bot.runtime) && !access.allows("users.manage") {
                    return Err(bad("bot_runtime_invalid", "当前账号不可使用此运行方式"));
                }
                let tools: Vec<_> = tooling::catalog().into_iter()
                    .filter(|s| s.classification == "read" && bot.tools.contains(&s.id) && tooling::available(&access, s))
                    .map(|s| s.id).collect();
                if tools.is_empty() { return Ok(None); }
                let selection = PreparedSelection { tools, params: Map::new(), skill_id: String::new(), runbook: false, history_count: 0, share_history: false };
                let (session_id, trigger_name) = match trigger_id {
                    Some(tid) => {
                        let row: Option<(Option<i64>, String)> = conn
                            .query_row(
                                "SELECT session_id, name FROM bot_triggers WHERE id=?1 AND user_id=?2 AND bot_id=?3",
                                params![tid, user_id, bot_id],
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            )
                            .optional()?;
                        let Some((session, name)) = row else {
                            return Err(not_found());
                        };
                        let session_id = match session {
                            Some(id)
                                if conn
                                    .query_row(
                                        "SELECT EXISTS(SELECT 1 FROM bot_sessions WHERE id=?1 AND user_id=?2 AND bot_id=?3 AND summary<>?4)",
                                        params![id, user_id, bot_id, WEBHOOK_SESSION],
                                        |row| row.get::<_, bool>(0),
                                    )? =>
                            {
                                id
                            }
                            _ => {
                                let title = clip(&format!("自动巡检 · {name}"), MAX_TITLE);
                                let id = insert_session(conn, bot_id, user_id, &title)?;
                                conn.execute(
                                    "UPDATE bot_triggers SET session_id=?1 WHERE id=?2 AND user_id=?3",
                                    params![id, tid, user_id],
                                )?;
                                id
                            }
                        };
                        (session_id, name)
                    }
                    None if trigger_kind == "webhook" => (plan::webhook_session(conn, user_id, bot_id)?, "Webhook".into()),
                    None => {
                        let title = clip("自动巡检 · 自动巡检", MAX_TITLE);
                        (insert_session(conn, bot_id, user_id, &title)?, "自动巡检".to_string())
                    }
                };
                let active: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bot_runs
                     WHERE user_id=?1 AND session_id=?2 AND status IN ('running','queued','waiting_approval'))",
                    params![user_id, session_id],
                    |row| row.get(0),
                )?;
                if active {
                    return Ok(None);
                }
                let content = if trigger_kind == "webhook" {
                    clip(&format!("Webhook 自动巡检：{}", task.trim()), MAX_MESSAGE)
                } else if task.trim().is_empty() {
                    format!("自动巡检：{trigger_name}")
                } else {
                    clip(task.trim(), MAX_MESSAGE)
                };
                check_run_limit(conn, user_id, session_id)?;
                let run = insert_run_row(
                    conn,
                    user_id,
                    &bot,
                    session_id,
                    &content,
                    &selection,
                    &trigger_kind,
                    trigger_id,
                    None,
                )?;
                Ok(Some((run, bot)))
            }
        })
        .await?;
    let Some((run, bot)) = built else {
        return Ok(None);
    };
    let response = run.clone();
    start_run_task(access, state.clone(), bot, run);
    Ok(Some(response))
}

pub(crate) async fn recover(db: &Db) -> Result<(), AppError> {
    let now = now_unix();
    db.with_conn(move |conn| -> Result<(), AppError> {
        conn.execute(
            "UPDATE bot_runs SET status='needs_attention', finished_at=?1
             WHERE status IN ('running','queued')",
            [now],
        )?;
        conn.execute(
            "UPDATE bot_approvals SET status='expired', decided_at=?1
             WHERE status='pending' AND expires_at <= ?1",
            [now],
        )?;
        conn.execute(
            "UPDATE bot_runs SET status='needs_attention', finished_at=?1, approval_id=NULL
             WHERE status='waiting_approval' AND approval_id IN (
                 SELECT id FROM bot_approvals WHERE status='expired'
             )",
            [now],
        )?;
        conn.execute(
            "UPDATE bot_tool_calls SET status='cancelled', finished_at=?1
             WHERE status='needs_approval' AND run_id IN (
                 SELECT id FROM bot_runs WHERE status='needs_attention'
             )",
            [now],
        )?;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub_common::{request_json, spawn_test_app};
    use std::{
        net::SocketAddr,
        path::{Path as FsPath, PathBuf},
    };

    const SESSION_A: &str = "Cookie: zaook_session=session-a\r\nX-CSRF-Token: csrf\r\n";
    const SESSION_B: &str = "Cookie: zaook_session=session-b\r\nX-CSRF-Token: csrf\r\n";

    async fn spawn_app(tag: &str) -> (AppState, SocketAddr, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("zaook-bot-stage2-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(FsPath::new(":memory:")).unwrap();
        let now = now_unix();
        let a = db
            .create_user("admin-a".into(), "!".into(), now)
            .await
            .unwrap();
        let b = db
            .create_user("admin-b".into(), "!".into(), now)
            .await
            .unwrap();
        for (uid, token) in [(a, "session-a"), (b, "session-b")] {
            db.create_session(
                uid,
                sha256_hex(token),
                "csrf".into(),
                "127.0.0.1".into(),
                "bot-test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
        }
        let (state, addr) = spawn_test_app(db, "zaook.toml", dir.join("zaook.db")).await;
        (state, addr, dir)
    }

    async fn create_bot(addr: SocketAddr, body: &str) -> i64 {
        let created = request_json(addr, "POST", "/bots", SESSION_A, body, 200).await;
        created["data"]["id"].as_i64().unwrap()
    }

    async fn create_session(addr: SocketAddr, bot_id: i64) -> i64 {
        let session = request_json(
            addr,
            "POST",
            &format!("/bots/{bot_id}/sessions"),
            SESSION_A,
            r#"{"title":"每日巡检"}"#,
            200,
        )
        .await;
        session["data"]["id"].as_i64().unwrap()
    }

    async fn wait_run(addr: SocketAddr, run_id: i64, until: &[&str]) -> Value {
        let mut detail = json!({});
        for _ in 0..80 {
            detail = request_json(
                addr,
                "GET",
                &format!("/bot-runs/{run_id}"),
                SESSION_A,
                "",
                200,
            )
            .await;
            let status = detail["data"]["status"].as_str().unwrap_or("");
            if until.contains(&status) {
                return detail;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        detail
    }

    #[tokio::test]
    async fn sessions_runs_and_approvals_are_owner_isolated() {
        let (_state, addr, dir) = spawn_app("isolation").await;

        request_json(addr, "GET", "/bots", "", "", 401).await;
        let created = request_json(
            addr,
            "POST",
            "/bots",
            SESSION_A,
            r#"{"name":"巡检","description":"每日巡检","tools":["system.health.read"]}"#,
            200,
        )
        .await;
        let bot_id = created["data"]["id"].as_i64().unwrap();
        assert_eq!(created["data"]["runtime"], "local");
        assert_eq!(created["data"]["memory_enabled"], true);

        let denied = request_json(
            addr,
            "POST",
            "/bots",
            SESSION_A,
            r#"{"name":"越权","tools":["mail.delete"]}"#,
            400,
        )
        .await;
        assert_eq!(denied["error"]["code"], "bot_tool_denied");

        let duplicate = request_json(
            addr,
            "POST",
            "/bots",
            SESSION_A,
            r#"{"name":"巡检","tools":["system.health.read"]}"#,
            409,
        )
        .await;
        assert_eq!(duplicate["error"]["code"], "bot_name_exists");

        let list_b = request_json(addr, "GET", "/bots", SESSION_B, "", 200).await;
        assert_eq!(list_b["data"]["items"].as_array().unwrap().len(), 0);
        let send = list_b["data"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["id"] == "mail.send")
            .unwrap();
        assert_eq!(send["classification"], "sensitive_write");
        assert_eq!(send["approval"], "always");
        let tool = list_b["data"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["id"] == "system.health.read")
            .cloned()
            .unwrap();
        assert!(tool.get("parameters").is_some());
        request_json(
            addr,
            "PUT",
            &format!("/bots/{bot_id}"),
            SESSION_B,
            r#"{"name":"篡改"}"#,
            404,
        )
        .await;
        request_json(
            addr,
            "DELETE",
            &format!("/bots/{bot_id}"),
            SESSION_B,
            "",
            404,
        )
        .await;

        let session_id = create_session(addr, bot_id).await;
        request_json(
            addr,
            "GET",
            &format!("/bot-sessions/{session_id}"),
            SESSION_B,
            "",
            404,
        )
        .await;
        let run = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"检查面板与数据库"}"#,
            200,
        )
        .await;
        let run_id = run["data"]["id"].as_i64().unwrap();
        let detail = wait_run(
            addr,
            run_id,
            &["succeeded", "failed", "needs_attention", "cancelled"],
        )
        .await;
        assert_eq!(detail["data"]["status"], "succeeded", "{detail}");
        assert!(
            detail["data"]["output"]
                .as_str()
                .unwrap()
                .contains("巡检结果")
        );
        assert!(!detail["data"]["tool_calls"].as_array().unwrap().is_empty());
        assert!(!detail["data"]["events"].as_array().unwrap().is_empty());
        request_json(
            addr,
            "GET",
            &format!("/bot-runs/{run_id}"),
            SESSION_B,
            "",
            404,
        )
        .await;
        request_json(
            addr,
            "POST",
            &format!("/bot-runs/{run_id}/cancel"),
            SESSION_B,
            "{}",
            404,
        )
        .await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn memory_crud_and_session_lifecycle_are_owner_scoped() {
        let (_state, addr, dir) = spawn_app("memory").await;
        let bot_id = create_bot(addr, r#"{"name":"记性","tools":["system.health.read"]}"#).await;

        let created = request_json(
            addr,
            "POST",
            &format!("/bots/{bot_id}/memory"),
            SESSION_A,
            r#"{"content":"偏好先查磁盘","kind":"preference","pinned":true}"#,
            200,
        )
        .await;
        let memory_id = created["data"]["id"].as_i64().unwrap();
        assert_eq!(created["data"]["pinned"], true);
        let list = request_json(
            addr,
            "GET",
            &format!("/bots/{bot_id}/memory"),
            SESSION_A,
            "",
            200,
        )
        .await;
        assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);

        let updated = request_json(
            addr,
            "PUT",
            &format!("/bot-memory/{memory_id}"),
            SESSION_A,
            r#"{"content":"偏好先查磁盘和 inode","pinned":false}"#,
            200,
        )
        .await;
        assert_eq!(updated["data"]["content"], "偏好先查磁盘和 inode");
        assert_eq!(updated["data"]["pinned"], false);
        request_json(
            addr,
            "PUT",
            &format!("/bot-memory/{memory_id}"),
            SESSION_B,
            r#"{"pinned":true}"#,
            404,
        )
        .await;
        request_json(
            addr,
            "GET",
            &format!("/bots/{bot_id}/memory"),
            SESSION_B,
            "",
            404,
        )
        .await;
        request_json(
            addr,
            "DELETE",
            &format!("/bot-memory/{memory_id}"),
            SESSION_A,
            "",
            200,
        )
        .await;

        let session_id = create_session(addr, bot_id).await;
        let renamed = request_json(
            addr,
            "PUT",
            &format!("/bot-sessions/{session_id}"),
            SESSION_A,
            r#"{"title":"已重命名"}"#,
            200,
        )
        .await;
        assert_eq!(renamed["data"]["title"], "已重命名");
        let run = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"执行巡检"}"#,
            200,
        )
        .await;
        let run_id = run["data"]["id"].as_i64().unwrap();
        let detail = wait_run(addr, run_id, &["succeeded", "failed", "needs_attention"]).await;
        let retried = request_json(
            addr,
            "POST",
            &format!("/bot-runs/{run_id}/retry"),
            SESSION_A,
            "{}",
            200,
        )
        .await;
        let retry_id = retried["data"]["id"].as_i64().unwrap();
        assert_ne!(retry_id, run_id);
        let retry_detail =
            wait_run(addr, retry_id, &["succeeded", "failed", "needs_attention"]).await;
        assert_eq!(retry_detail["data"]["retry_of"], run_id);
        assert_eq!(detail["data"]["status"], "succeeded");

        let deleted = request_json(
            addr,
            "DELETE",
            &format!("/bot-sessions/{session_id}"),
            SESSION_A,
            "",
            200,
        )
        .await;
        assert_eq!(deleted["data"]["ok"], true);
        request_json(
            addr,
            "GET",
            &format!("/bot-sessions/{session_id}"),
            SESSION_A,
            "",
            404,
        )
        .await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_tool_requires_parameter_bound_approval() {
        let (state, addr, dir) = spawn_app("write-approval").await;
        let bot_id = create_bot(addr, r#"{"name":"维护","tools":["service.restart"]}"#).await;
        let session_id = create_session(addr, bot_id).await;

        let invalid = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"bad unit"}}}"#,
            400,
        )
        .await;
        assert_eq!(invalid["error"]["code"], "bot_tool_params_invalid");

        let extra = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"nginx.service","extra":1}}}"#,
            400,
        )
        .await;
        assert_eq!(extra["error"]["code"], "bot_tool_params_invalid");

        let run = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启 nginx","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"nginx.service"}}}"#,
            200,
        )
        .await;
        let run_id = run["data"]["id"].as_i64().unwrap();
        let waiting = wait_run(addr, run_id, &["waiting_approval", "failed", "succeeded"]).await;
        assert_eq!(waiting["data"]["status"], "waiting_approval", "{waiting}");
        let approval_id = waiting["data"]["approval_id"].as_i64().unwrap();
        let calls = waiting["data"]["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["status"], "needs_approval");

        let approvals =
            request_json(addr, "GET", "/approvals?status=pending", SESSION_A, "", 200).await;
        assert_eq!(approvals["data"]["pending_count"], 1);
        let item = &approvals["data"]["items"][0];
        assert_eq!(item["kind"], "tool_call");
        assert_eq!(item["tool_id"], "service.restart");
        assert_eq!(item["params"]["unit"], "nginx.service");
        assert_eq!(item["bot_name"], "维护");

        let other = request_json(addr, "GET", "/approvals?status=all", SESSION_B, "", 200).await;
        assert_eq!(other["data"]["pending_count"], 0);
        assert_eq!(other["data"]["items"].as_array().unwrap().len(), 0);
        request_json(
            addr,
            "POST",
            &format!("/approvals/{approval_id}/approve"),
            SESSION_B,
            "{}",
            404,
        )
        .await;

        let denied = request_json(
            addr,
            "POST",
            &format!("/approvals/{approval_id}/deny"),
            SESSION_A,
            "{}",
            200,
        )
        .await;
        assert_eq!(denied["data"]["status"], "cancelled");
        assert_eq!(denied["data"]["tool_calls"][0]["status"], "denied");
        let history = request_json(addr, "GET", "/approvals?status=all", SESSION_A, "", 200).await;
        assert_eq!(history["data"]["items"][0]["status"], "denied");
        assert_eq!(history["data"]["pending_count"], 0);

        // Expiry: a pending approval past its deadline marks the run for attention.
        let run2 = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启 nginx","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"nginx.service"}}}"#,
            200,
        )
        .await;
        let run2_id = run2["data"]["id"].as_i64().unwrap();
        let waiting2 = wait_run(addr, run2_id, &["waiting_approval", "failed", "succeeded"]).await;
        assert_eq!(waiting2["data"]["status"], "waiting_approval");
        let approval2 = waiting2["data"]["approval_id"].as_i64().unwrap();
        let past = now_unix() - 60;
        state
            .db
            .with_conn(move |conn| -> Result<(), AppError> {
                conn.execute(
                    "UPDATE bot_approvals SET expires_at=?1 WHERE id=?2",
                    params![past, approval2],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        expire_approvals(&state.db).await.unwrap();
        let expired = request_json(
            addr,
            "GET",
            &format!("/bot-runs/{run2_id}"),
            SESSION_A,
            "",
            200,
        )
        .await;
        assert_eq!(expired["data"]["status"], "needs_attention");
        let history = request_json(addr, "GET", "/approvals?status=all", SESSION_A, "", 200).await;
        assert_eq!(history["data"]["items"][0]["status"], "expired");
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn setup_waiting_tool_run(
        state: &AppState,
        addr: SocketAddr,
        _bot_id: i64,
        session_id: i64,
    ) -> (i64, i64) {
        let run = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启 nginx","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"nginx.service"}}}"#,
            200,
        )
        .await;
        let run_id = run["data"]["id"].as_i64().unwrap();
        let waiting = wait_run(addr, run_id, &["waiting_approval", "failed", "succeeded"]).await;
        assert_eq!(waiting["data"]["status"], "waiting_approval", "{waiting}");
        let approval_id = waiting["data"]["approval_id"].as_i64().unwrap();
        assert!(run_owner(state, run_id).await.is_some());
        (run_id, approval_id)
    }

    #[tokio::test]
    async fn history_is_scoped_frozen_and_shared_only_by_explicit_opt_in() {
        let (state, addr, dir) = spawn_app("history-review").await;
        let bot = create_bot(addr, r#"{"name":"分轮","tools":["system.health.read"]}"#).await;
        let session = create_session(addr, bot).await;
        let other = create_session(addr, bot).await;
        let (uid, mut model_bot) = state.db.with_conn(move |conn| {
            let uid: i64 = conn.query_row("SELECT user_id FROM bots WHERE id=?1", [bot], |r| r.get(0))?;
            for (sid, task, result) in [(session,"oldest","outside-limit"), (session,"task-a","history-a"), (session,"task-b","history-b"), (other,"other-session","not-for-sharing")] {
                conn.execute("INSERT INTO bot_runs(user_id, bot_id, session_id, status, runtime, content, output, created_at, finished_at)
                    VALUES (?1,?2,?3,'succeeded','local',?4,?5,1,2)", params![uid,bot,sid,task,result])?;
            }
            conn.execute("INSERT INTO bot_memory(user_id,bot_id,kind,content,source_run_id,pinned,created_at,updated_at)
                VALUES (?1,?2,'summary','orphaned-auto-summary',100,1,1,1)", params![uid,bot])?;
            Ok((uid, load_bot(conn, uid, bot)?.unwrap()))
        }).await.unwrap();
        let access = hub::user_access(&state, uid).await.unwrap();
        // Prepare CLI approvals without granting them or invoking an external provider.
        model_bot.runtime = "omp".into();
        model_bot.instructions = "指令".repeat(350);
        for share in [false, true] {
            let mut selection =
                prepare_selection(&access, &model_bot, None, None, false, &BTreeMap::new())
                    .unwrap();
            selection.set_history(&model_bot, 2, share).unwrap();
            let bot = model_bot.clone();
            let mut run = state
                .db
                .with_conn(move |conn| {
                    insert_run_row(
                        conn,
                        uid,
                        &bot,
                        session,
                        "新任务",
                        &selection,
                        "manual",
                        None,
                        None,
                    )
                })
                .await
                .unwrap();
            let excerpts: Vec<_> = run
                .events
                .iter()
                .filter(|event| event.kind == "session_context")
                .collect();
            assert_eq!(excerpts.len(), 2);
            assert!(excerpts[0].detail.contains("history-a"));
            assert!(excerpts[1].detail.contains("history-b"));
            let token = Arc::new(CancelToken::default());
            run.output = "本轮报告".into();
            assert_eq!(
                complete_tools_stage(&access, &state, &model_bot, &mut run, &token)
                    .await
                    .unwrap(),
                Stage::Waiting
            );
            let listing =
                request_json(addr, "GET", "/approvals?status=pending", SESSION_A, "", 200).await;
            let preview = listing["data"]["items"][0]["preview"].as_str().unwrap();
            assert!(preview.contains(&model_bot.instructions));
            assert_eq!(preview.contains("history-a"), share);
            assert_eq!(preview.contains("history-b"), share);
            assert!(!preview.contains("not-for-sharing"));
            assert!(!preview.contains("orphaned-auto-summary"));
            assert!(!preview.contains("outside-limit"));
            let detail = request_json(
                addr,
                "GET",
                &format!("/bot-runs/{}", run.id),
                SESSION_A,
                "",
                200,
            )
            .await;
            assert_eq!(detail["data"]["approval"]["prompt"], preview);
            assert!(
                !detail["data"]["output"]
                    .as_str()
                    .unwrap()
                    .contains("history-")
            );
            request_json(
                addr,
                "POST",
                &format!("/approvals/{}/deny", run.approval_id.unwrap()),
                SESSION_A,
                "{}",
                200,
            )
            .await;
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    // Exercise the real atomic decision without dispatching a host service or backup.
    async fn claim_only(access: Access, approval_id: i64, approved: bool) -> Result<Run, AppError> {
        let db = access.state.db.clone();
        db.with_conn(move |conn| {
            let token = Arc::new(CancelToken::default());
            let tx = conn.unchecked_transaction()?;
            let (run, _) = decide_approval_tx(
                &tx,
                &access,
                &access.state,
                &token,
                access.user_id,
                approval_id,
                approved,
                now_unix(),
                true,
            )?;
            tx.commit()?;
            Ok(run)
        })
        .await
    }

    #[tokio::test]
    async fn consecutive_writes_pause_for_distinct_exact_approvals() {
        let (state, addr, dir) = spawn_app("two-writes").await;
        let bot = create_bot(
            addr,
            r#"{"name":"双审批","tools":["service.restart","backup.create"]}"#,
        )
        .await;
        let session = create_session(addr, bot).await;
        let response = request_json(addr, "POST", &format!("/bot-sessions/{session}/messages"), SESSION_A,
            r#"{"content":"维护","tools":["backup.create","service.restart"],"tool_params":{"backup.create":{"kind":"system","name":"planned"},"service.restart":{"unit":"nginx.service"}}}"#, 200).await;
        let id = response["data"]["id"].as_i64().unwrap();
        let waiting = wait_run(addr, id, &["waiting_approval", "failed"]).await;
        assert_eq!(waiting["data"]["approval"]["tool_id"], "backup.create");
        let first = waiting["data"]["approval_id"].as_i64().unwrap();
        let uid = run_owner(&state, id).await.unwrap();
        let access = hub::user_access(&state, uid).await.unwrap();
        let claimed = claim_only(access.clone(), first, true).await.unwrap();
        let call_id = claimed.tool_calls[0].id;
        let (bot, mut current) = state
            .db
            .with_conn(move |conn| {
                update_tool_call(
                    conn,
                    call_id,
                    "succeeded",
                    "备份已完成",
                    "ok",
                    &[],
                    now_unix(),
                )?;
                Ok((
                    load_bot(conn, uid, bot)?.unwrap(),
                    load_run(conn, uid, id)?.unwrap(),
                ))
            })
            .await
            .unwrap();
        let token = Arc::new(CancelToken::default());
        let next = current.tool_calls.len();
        assert_eq!(
            execute_run(&access, &state, &bot, &mut current, next, &token)
                .await
                .unwrap(),
            Stage::Waiting
        );
        let second = current.approval_id.unwrap();
        assert_ne!(first, second);
        assert_eq!(
            claim_only(access.clone(), first, true)
                .await
                .unwrap_err()
                .code(),
            "approval_stale"
        );
        let waiting =
            request_json(addr, "GET", &format!("/bot-runs/{id}"), SESSION_A, "", 200).await;
        assert_eq!(waiting["data"]["approval"]["tool_id"], "service.restart");
        assert_eq!(
            waiting["data"]["approval"]["params"],
            r#"{"unit":"nginx.service"}"#
        );
        let denied = claim_only(access, second, false).await.unwrap();
        assert_eq!(denied.tool_calls[0].status, "succeeded");
        assert_eq!(denied.tool_calls[1].status, "denied");
        assert_eq!(denied.status, "cancelled");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn runbook_rejects_partial_reordered_and_ungranted_steps() {
        let (_state, addr, dir) = spawn_app("runbook").await;
        let ordered = tooling::skills()
            .into_iter()
            .find(|s| s.id == "service_triage")
            .unwrap()
            .default_tools;
        let bot = create_bot(addr, &json!({"name":"固定步骤","skills":["service_triage","backup_review","full_inspection"],"tools":ordered}).to_string()).await;
        let session = create_session(addr, bot).await;
        let path = format!("/bot-sessions/{session}/messages");
        for body in [
            r#"{"content":"部分","skill":"service_triage","runbook":true,"tools":["services.list"]}"#,
            &json!({"content":"乱序","skill":"service_triage","runbook":true,"tools":ordered.iter().rev().collect::<Vec<_>>()}).to_string(),
            r#"{"content":"缺少授权","skill":"backup_review","runbook":true}"#,
            r#"{"content":"缺少授权","skill":"full_inspection","runbook":true}"#,
            r#"{"content":"未知技能","skill":"other","tools":["metrics.read"]}"#,
            r#"{"content":"重复","tools":["metrics.read","metrics.read"]}"#,
            r#"{"content":"不允许分享","share_history":true}"#,
            r#"{"content":"超限","history_count":4}"#,
        ] {
            request_json(addr, "POST", &path, SESSION_A, body, 400).await;
        }
        let history = request_json(
            addr,
            "GET",
            &format!("/bot-sessions/{session}"),
            SESSION_A,
            "",
            200,
        )
        .await;
        assert_eq!(history["data"]["runs"], json!([]));
        let response = request_json(
            addr,
            "POST",
            &path,
            SESSION_A,
            r#"{"content":"诊断","skill":"service_triage","runbook":true}"#,
            200,
        )
        .await;
        assert_eq!(response["data"]["tools"], json!(ordered));
        let id = response["data"]["id"].as_i64().unwrap();
        let finished = wait_run(addr, id, &["succeeded", "needs_attention"]).await;
        let calls = finished["data"]["tool_calls"].as_array().unwrap();
        assert!(!calls.is_empty());
        for (index, call) in calls.iter().enumerate() {
            assert_eq!(call["tool_id"], response["data"]["tools"][index]);
            if call["status"] != "succeeded"
                || matches!(call["alert"].as_str(), Some("critical" | "unknown"))
            {
                assert_eq!(finished["data"]["status"], "needs_attention");
                assert_eq!(calls.len(), index + 1);
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn webhook_rechecks_current_role_and_uses_a_dedicated_read_only_session() {
        let (state, addr, dir) = spawn_app("webhook").await;
        let bot = create_bot(
            addr,
            r#"{"name":"入口","tools":["system.health.read","service.restart"]}"#,
        )
        .await;
        let manual = create_session(addr, bot).await;
        let uid: i64 = state
            .db
            .with_conn(move |conn| {
                Ok(
                    conn.query_row("SELECT user_id FROM bots WHERE id=?1", [bot], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        let first = start_triggered_run(&state, uid, bot, None, "webhook", "健康巡检")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.tools, ["system.health.read"]);
        assert_eq!(first.trigger, "manual");
        assert!(first.has_event("webhook"));
        assert_ne!(first.session_id, manual);
        wait_run(addr, first.id, &["succeeded", "needs_attention"]).await;
        request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{}/messages", first.session_id),
            SESSION_A,
            r#"{"content":"人工","tools":["system.health.read"]}"#,
            400,
        )
        .await;
        let second = start_triggered_run(&state, uid, bot, None, "webhook", "巡检")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.session_id, first.session_id);
        wait_run(addr, second.id, &["succeeded", "needs_attention"]).await;
        state
            .db
            .with_conn(move |conn| {
                conn.execute("UPDATE users SET role='viewer' WHERE id=?1", [uid])?;
                Ok(())
            })
            .await
            .unwrap();
        let denied = start_triggered_run(&state, uid, bot, None, "webhook", "巡检")
            .await
            .unwrap_err();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn concurrent_approval_decisions_reject_second_write() {
        let (state, addr, dir) = spawn_app("concurrent-approval").await;
        let bot_id = create_bot(addr, r#"{"name":"并发审批","tools":["service.restart"]}"#).await;
        let session_id = create_session(addr, bot_id).await;

        for other_approved in [true, false] {
            let (run_id, approval_id) =
                setup_waiting_tool_run(&state, addr, bot_id, session_id).await;
            let user_id = run_owner(&state, run_id).await.unwrap();
            let access = hub::user_access(&state, user_id).await.unwrap();
            let other = access.clone();
            let (first, second) = tokio::join!(
                claim_only(access, approval_id, true),
                claim_only(other, approval_id, other_approved),
            );
            assert_eq!(
                usize::from(first.is_ok()) + usize::from(second.is_ok()),
                1,
                "exactly one concurrent decision may win"
            );
            let loser = if first.is_ok() {
                second.unwrap_err()
            } else {
                first.unwrap_err()
            };
            assert_eq!(loser.code(), "approval_stale");
            assert_eq!(loser.status(), StatusCode::CONFLICT);
            let approvals = state
                .db
                .with_conn(move |conn| -> Result<Vec<String>, AppError> {
                    let mut stmt = conn.prepare("SELECT status FROM bot_approvals WHERE id=?1")?;
                    Ok(stmt
                        .query_map([approval_id], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await
                .unwrap();
            assert_eq!(approvals.len(), 1);
            let calls = state
                .db
                .with_conn(move |conn| -> Result<Vec<String>, AppError> {
                    let mut stmt = conn.prepare(
                        "SELECT status FROM bot_tool_calls WHERE run_id=?1 AND idempotency_key<>''",
                    )?;
                    Ok(stmt
                        .query_map([run_id], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await
                .unwrap();
            assert!(calls.len() <= 1, "write must not be claimed twice");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancel_vs_approval_completion_never_overwrites_cancelled() {
        let (state, addr, dir) = spawn_app("cancel-completion").await;
        let bot_id = create_bot(addr, r#"{"name":"取消竞态","tools":["service.restart"]}"#).await;
        let session_id = create_session(addr, bot_id).await;
        let (run_id, approval_id) = setup_waiting_tool_run(&state, addr, bot_id, session_id).await;
        let user_id = run_owner(&state, run_id).await.unwrap();
        let access = hub::user_access(&state, user_id).await.unwrap();
        let cancel_access = access.clone();
        let (approve_result, cancel_result) = tokio::join!(
            claim_only(access, approval_id, true),
            cancel_run(cancel_access, AxumPath(run_id.to_string())),
        );
        assert!(cancel_result.is_ok());
        match approve_result {
            Ok(mut approved) => {
                let token = state
                    .bot_tasks
                    .lock()
                    .unwrap()
                    .get(&run_id)
                    .cloned()
                    .unwrap();
                assert!(token.is_cancelled());
                approved.status = "succeeded".into();
                assert!(
                    !state
                        .db
                        .with_conn(move |conn| save_run_unless_cancelled(
                            conn,
                            &approved,
                            Some(now_unix()),
                            &token
                        ))
                        .await
                        .unwrap()
                );
            }
            Err(error) => assert_eq!(error.code(), "approval_stale"),
        }
        let detail = request_json(
            addr,
            "GET",
            &format!("/bot-runs/{run_id}"),
            SESSION_A,
            "",
            200,
        )
        .await;
        assert_eq!(detail["data"]["status"], "cancelled", "{detail}");

        // Cancelling a finished run leaves its terminal status intact.
        let read_bot = create_bot(
            addr,
            r#"{"name":"只读完成","tools":["system.health.read"]}"#,
        )
        .await;
        let read_session = create_session(addr, read_bot).await;
        let created = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{read_session}/messages"),
            SESSION_A,
            r#"{"content":"检查健康"}"#,
            200,
        )
        .await;
        let done_id = created["data"]["id"].as_i64().unwrap();
        let done = wait_run(
            addr,
            done_id,
            &["succeeded", "failed", "needs_attention", "cancelled"],
        )
        .await;
        let before = done["data"]["status"].as_str().unwrap().to_string();
        let after = request_json(
            addr,
            "POST",
            &format!("/bot-runs/{done_id}/cancel"),
            SESSION_A,
            "{}",
            200,
        )
        .await;
        assert_eq!(after["data"]["status"], before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancel_before_approval_creation_prevents_approval() {
        let (state, addr, dir) = spawn_app("cancel-before-approval").await;
        let bot_id = create_bot(addr, r#"{"name":"取消在前","tools":["service.restart"]}"#).await;
        let session_id = create_session(addr, bot_id).await;
        let user_id: i64 = state
            .db
            .with_conn(move |conn| -> Result<i64, AppError> {
                Ok(
                    conn.query_row("SELECT id FROM users WHERE username='admin-a'", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        let access = hub::user_access(&state, user_id).await.unwrap();
        let mut raw_params = BTreeMap::new();
        raw_params.insert(
            "service.restart".to_string(),
            json!({"unit": "nginx.service"}),
        );
        let (run, bot) = state
            .db
            .with_conn({
                let access = access.clone();
                move |conn| -> Result<(Run, Bot), AppError> {
                    let bot = load_bot(conn, access.user_id, bot_id)?.ok_or_else(not_found)?;
                    let selection = prepare_selection(
                        &access,
                        &bot,
                        Some(&["service.restart".to_string()]),
                        None,
                        false,
                        &raw_params,
                    )?;
                    let run = insert_run_row(
                        conn,
                        access.user_id,
                        &bot,
                        session_id,
                        "重启 nginx",
                        &selection,
                        "manual",
                        None,
                        None,
                    )?;
                    Ok((run, bot))
                }
            })
            .await
            .unwrap();
        let token = Arc::new(CancelToken::default());
        token.cancel();
        let mut run_snapshot = run.clone();
        let result = execute_run(&access, &state, &bot, &mut run_snapshot, 0, &token).await;
        assert_eq!(result.unwrap_err().code(), "bot_cancelled");
        let mut model_bot = bot.clone();
        model_bot.runtime = "llm".into();
        let result =
            complete_tools_stage(&access, &state, &model_bot, &mut run_snapshot, &token).await;
        assert_eq!(result.unwrap_err().code(), "bot_cancelled");
        let count: i64 = state
            .db
            .with_conn(move |conn| -> Result<i64, AppError> {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM bot_approvals WHERE run_id=?1",
                    [run.id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(count, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_share_prompt_discloses_title_and_full_report() {
        assert_eq!(MAX_REPORT_PROMPT, MAX_OUTPUT);
        let mut run = Run {
            id: 1,
            session_id: 1,
            bot_id: 1,
            status: "running".into(),
            content: "检查健康".into(),
            output: String::new(),
            destination: String::new(),
            created_at: 0,
            finished_at: None,
            trigger: "manual".into(),
            trigger_id: None,
            retry_of: None,
            skill_id: String::new(),
            approval_id: None,
            events: Vec::new(),
            tool_calls: Vec::new(),
            tools: Vec::new(),
            approval: None,
        };
        append_report_footer(&mut run);
        let prompt = build_model_prompt(&run, "每日巡检会话", &["已知偏好".into()], "角色指令");
        assert!(prompt.starts_with("会话：每日巡检会话\n\n任务：检查健康\n"));
        assert!(prompt.contains("巡检结果：共 0 项工具"));
        assert!(prompt.contains(run.output.trim()));
        assert!(prompt.contains("角色与指令：\n角色指令"));
        assert!(prompt.contains("已知记忆（用户手动维护）：\n- 已知偏好"));
        let hash = model_share_hash(
            "omp",
            &crate::bot_runtime::destination("omp"),
            None,
            None,
            &prompt,
        );
        assert_eq!(hash.len(), 64);
    }

    #[tokio::test]
    async fn intercept_gate_denies_with_rule_attribution_and_respects_user_isolation() {
        let (state, addr, dir) = spawn_app("intercept-gate").await;
        let bot_id = create_bot(addr, r#"{"name":"门禁维护","tools":["service.restart"]}"#).await;
        let session_id = create_session(addr, bot_id).await;

        // User B creates a deny rule on service.restart; it must not affect User A.
        request_json(
            addr,
            "POST",
            "/tooling/intercept-rules",
            SESSION_B,
            r#"{"name":"别人禁用","kind":"tool","pattern":"service.restart","action":"deny","enabled":true}"#,
            200,
        )
        .await;

        let run1 = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启 nginx","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"nginx.service"}}}"#,
            200,
        )
        .await;
        let run1_id = run1["data"]["id"].as_i64().unwrap();
        let waiting1 = wait_run(addr, run1_id, &["waiting_approval", "failed"]).await;
        assert_eq!(waiting1["data"]["status"], "waiting_approval", "{waiting1}");
        let approval1 = waiting1["data"]["approval_id"].as_i64().unwrap();
        let gate_ev1 = waiting1["data"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "tool_gate")
            .unwrap();
        assert_eq!(gate_ev1["status"], "ask");
        assert_eq!(gate_ev1["decided_by"], "system");
        assert!(gate_ev1.get("rule_id").is_none());

        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "ask");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "system");
        assert_eq!(decisions["data"]["items"][0]["rule_id"], Value::Null);

        // Human denial attributes both tool_gate_decisions and RunEvent to human and audits it.
        let denied = request_json(
            addr,
            "POST",
            &format!("/approvals/{approval1}/deny"),
            SESSION_A,
            "{}",
            200,
        )
        .await;
        assert_eq!(denied["data"]["status"], "cancelled");
        assert!(
            denied["data"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "tool_gate"
                    && e["status"] == "deny"
                    && e["decided_by"] == "human")
        );
        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "deny");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "human");
        let deny_audited: i64 = state
            .db
            .with_conn(move |conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action='bot.approval.deny' AND target=?1 AND result='success'",
                    [approval1.to_string()],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(deny_audited, 1);

        // User A creates both an ask rule on service.restart and a deny prefix rule on nginx.service.
        let ask_rule_id = request_json(
            addr,
            "POST",
            "/tooling/intercept-rules",
            SESSION_A,
            r#"{"name":"重启前确认","kind":"tool","pattern":"service.restart","action":"ask","enabled":true}"#,
            200,
        )
        .await["data"]["id"]
            .as_i64()
            .unwrap();
        let deny_rule_id = request_json(
            addr,
            "POST",
            "/tooling/intercept-rules",
            SESSION_A,
            r#"{"name":"禁止重启生产","kind":"argv_prefix","pattern":["service.restart","nginx.service"],"action":"deny","enabled":true}"#,
            200,
        )
        .await["data"]["id"]
            .as_i64()
            .unwrap();

        // Deny wins over ask for nginx.service; no approval is created.
        let run2 = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启 nginx","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"nginx.service"}}}"#,
            200,
        )
        .await;
        let run2_id = run2["data"]["id"].as_i64().unwrap();
        let failed2 = wait_run(addr, run2_id, &["failed", "waiting_approval", "succeeded"]).await;
        assert_eq!(failed2["data"]["status"], "failed", "{failed2}");
        assert_eq!(failed2["data"]["approval_id"], Value::Null);
        assert_eq!(failed2["data"]["tool_calls"][0]["status"], "denied");
        let output2 = failed2["data"]["output"].as_str().unwrap();
        assert!(output2.contains("tool_gate_denied"), "{output2}");
        assert!(output2.contains("禁止重启生产"), "{output2}");
        let gate_ev2 = failed2["data"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "tool_gate")
            .unwrap();
        assert_eq!(gate_ev2["status"], "deny");
        assert_eq!(gate_ev2["decided_by"], "rule");
        assert_eq!(gate_ev2["rule_id"], deny_rule_id);
        assert!(
            gate_ev2["detail"]
                .as_str()
                .unwrap()
                .contains("tool_gate_denied")
        );
        assert!(
            gate_ev2["detail"]
                .as_str()
                .unwrap()
                .contains("禁止重启生产")
        );
        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "deny");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "rule");
        assert_eq!(decisions["data"]["items"][0]["rule_id"], deny_rule_id);

        // redis.service misses the nginx.service prefix rule but hits the ask tool rule.
        let run3 = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"重启 redis","tools":["service.restart"],"tool_params":{"service.restart":{"unit":"redis.service"}}}"#,
            200,
        )
        .await;
        let run3_id = run3["data"]["id"].as_i64().unwrap();
        let waiting3 = wait_run(addr, run3_id, &["waiting_approval", "failed"]).await;
        assert_eq!(waiting3["data"]["status"], "waiting_approval", "{waiting3}");
        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "ask");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "rule");
        assert_eq!(decisions["data"]["items"][0]["rule_id"], ask_rule_id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rule_change_invalidates_pending_approval_and_dispatch_guard_blocks_toctou() {
        let (state, addr, dir) = spawn_app("intercept-toctou").await;
        let bot_id = create_bot(
            addr,
            r#"{"name":"TOCTOU 防护","tools":["service.restart"]}"#,
        )
        .await;
        let session_id = create_session(addr, bot_id).await;

        // Case A: Adding a matching deny rule before approval claim invalidates the approval.
        let (_run_a, approval_a) = setup_waiting_tool_run(&state, addr, bot_id, session_id).await;
        let deny_id = request_json(
            addr,
            "POST",
            "/tooling/intercept-rules",
            SESSION_A,
            r#"{"name":"审批后禁止","kind":"argv_prefix","pattern":["service.restart","nginx.service"],"action":"deny","enabled":true}"#,
            200,
        )
        .await["data"]["id"]
            .as_i64()
            .unwrap();
        let res_a = request_json(
            addr,
            "POST",
            &format!("/approvals/{approval_a}/approve"),
            SESSION_A,
            "{}",
            200,
        )
        .await;
        assert_eq!(res_a["data"]["status"], "needs_attention", "{res_a}");
        let (status_a, invalid_audited): (String, i64) = state
            .db
            .with_conn(move |conn| {
                let status = conn.query_row(
                    "SELECT status FROM bot_approvals WHERE id=?1",
                    [approval_a],
                    |r| r.get(0),
                )?;
                let audited = conn.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action='bot.approval.invalidate' AND target=?1 AND result='success'",
                    [approval_a.to_string()],
                    |r| r.get(0),
                )?;
                Ok((status, audited))
            })
            .await
            .unwrap();
        assert_eq!(status_a, "expired");
        assert_eq!(invalid_audited, 1);
        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "deny");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "rule");
        assert_eq!(decisions["data"]["items"][0]["rule_id"], deny_id);

        // Remove deny rule for Cases B & C.
        request_json(
            addr,
            "DELETE",
            &format!("/tooling/intercept-rules/{deny_id}"),
            SESSION_A,
            "",
            200,
        )
        .await;

        // Case B: Unrelated rule add+delete bumps tool_gate_revisions and invalidates pending approval.
        let (_run_b, approval_b) = setup_waiting_tool_run(&state, addr, bot_id, session_id).await;
        let unrelated_id = request_json(
            addr,
            "POST",
            "/tooling/intercept-rules",
            SESSION_A,
            r#"{"name":"临时备份规则","kind":"tool","pattern":"backup.create","action":"ask","enabled":true}"#,
            200,
        )
        .await["data"]["id"]
            .as_i64()
            .unwrap();
        request_json(
            addr,
            "DELETE",
            &format!("/tooling/intercept-rules/{unrelated_id}"),
            SESSION_A,
            "",
            200,
        )
        .await;
        let res_b = request_json(
            addr,
            "POST",
            &format!("/approvals/{approval_b}/approve"),
            SESSION_A,
            "{}",
            200,
        )
        .await;
        assert_eq!(res_b["data"]["status"], "needs_attention", "{res_b}");
        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "deny");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "system");

        // Case C: Post-approval TOCTOU blocked by gate::dispatch_guard before broker execution.
        let (run_c, approval_c) = setup_waiting_tool_run(&state, addr, bot_id, session_id).await;
        let user_id = run_owner(&state, run_c).await.unwrap();
        let access = hub::user_access(&state, user_id).await.unwrap();
        let (mut claimed_run, decision, bot) = state
            .db
            .with_conn({
                let access = access.clone();
                let state = state.clone();
                move |conn| {
                    let token = Arc::new(CancelToken::default());
                    let tx = conn.unchecked_transaction()?;
                    let (run, decision) = decide_approval_tx(
                        &tx,
                        &access,
                        &state,
                        &token,
                        user_id,
                        approval_c,
                        true,
                        now_unix(),
                        true,
                    )?;
                    let bot = load_bot(&tx, user_id, bot_id)?.unwrap();
                    tx.commit()?;
                    Ok((run, decision, bot))
                }
            })
            .await
            .unwrap();
        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "allow");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "human");

        let post_deny_id = request_json(
            addr,
            "POST",
            "/tooling/intercept-rules",
            SESSION_A,
            r#"{"name":"派发前拦截","kind":"tool","pattern":"service.restart","action":"deny","enabled":true}"#,
            200,
        )
        .await["data"]["id"]
            .as_i64()
            .unwrap();

        let (plan, arguments_hash, claimed_call_id) = match decision {
            ApprovalDecision::ToolCall {
                plan,
                arguments_hash,
                claimed_call_id,
                ..
            } => (plan, arguments_hash, claimed_call_id),
            _ => panic!("expected tool call approval decision"),
        };
        let guarded = gate::dispatch_guard(
            &access,
            &bot,
            &mut claimed_run,
            claimed_call_id,
            plan,
            arguments_hash,
        )
        .await
        .unwrap();
        assert!(guarded.is_none());
        assert_eq!(claimed_run.status, "needs_attention");
        let call_status: String = state
            .db
            .with_conn(move |conn| {
                Ok(conn.query_row(
                    "SELECT status FROM bot_tool_calls WHERE id=?1",
                    [claimed_call_id],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(call_status, "denied");
        let decisions =
            request_json(addr, "GET", "/tooling/gate-decisions", SESSION_A, "", 200).await;
        assert_eq!(decisions["data"]["items"][0]["decision"], "deny");
        assert_eq!(decisions["data"]["items"][0]["decided_by"], "rule");
        assert_eq!(decisions["data"]["items"][0]["rule_id"], post_deny_id);
        let events = request_json(addr, "GET", "/events", SESSION_A, "", 200).await;
        assert!(
            events["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "run.needs_attention" && e["run_id"] == run_c),
            "{events}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bot_budget_cap_stops_run_with_needs_attention_and_notification() {
        let (_state, addr, dir) = spawn_app("budget-cap").await;
        for invalid in [0, 101] {
            let err = request_json(
                addr,
                "POST",
                "/bots",
                SESSION_A,
                &json!({"name": format!("越界{invalid}"), "tools": ["system.health.read"], "max_tool_calls": invalid}).to_string(),
                400,
            )
            .await;
            assert_eq!(err["error"]["code"], "bot_budget_invalid");
        }

        let created = request_json(
            addr,
            "POST",
            "/bots",
            SESSION_A,
            r#"{"name":"预算巡检","tools":["system.health.read","metrics.read"],"max_tool_calls":1}"#,
            200,
        )
        .await;
        let bot_id = created["data"]["id"].as_i64().unwrap();
        let bots = request_json(addr, "GET", "/bots", SESSION_A, "", 200).await;
        let entry = bots["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == bot_id)
            .unwrap();
        assert_eq!(entry["max_tool_calls"], 1);

        // Updating without max_tool_calls preserves the custom limit.
        let updated = request_json(
            addr,
            "PUT",
            &format!("/bots/{bot_id}"),
            SESSION_A,
            r#"{"name":"预算巡检","tools":["system.health.read","metrics.read"],"description":"保持上限"}"#,
            200,
        )
        .await;
        assert_eq!(updated["data"]["max_tool_calls"], 1);

        let session_id = create_session(addr, bot_id).await;
        let run = request_json(
            addr,
            "POST",
            &format!("/bot-sessions/{session_id}/messages"),
            SESSION_A,
            r#"{"content":"执行两项检查","tools":["system.health.read","metrics.read"]}"#,
            200,
        )
        .await;
        let run_id = run["data"]["id"].as_i64().unwrap();
        let finished = wait_run(addr, run_id, &["succeeded", "failed", "needs_attention"]).await;
        assert_eq!(finished["data"]["status"], "needs_attention", "{finished}");
        assert_eq!(finished["data"]["tool_calls"].as_array().unwrap().len(), 1);
        assert!(
            finished["data"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "tool_budget_exceeded"),
            "{finished}"
        );
        let events = request_json(addr, "GET", "/events", SESSION_A, "", 200).await;
        let alert = events["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "run.needs_attention" && e["run_id"] == run_id)
            .unwrap();
        assert!(
            alert["detail"].as_str().unwrap().contains("上限"),
            "{alert}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn latest_audit(state: &AppState, action: &str, target: &str) -> Value {
        let db = state.db.clone();
        let action = action.to_string();
        let target = target.to_string();
        db.with_conn(move |conn| -> Result<Value, AppError> {
            let raw: String = conn.query_row(
                "SELECT detail FROM audit_logs WHERE action=?1 AND target=?2 AND result='success'
                 ORDER BY id DESC LIMIT 1",
                params![action, target],
                |row| row.get(0),
            )?;
            Ok(serde_json::from_str(&raw).unwrap_or(Value::Null))
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn bot_enable_session_and_memory_changes_are_audited() {
        let (state, addr, dir) = spawn_app("audit-config").await;
        let bot_id = create_bot(
            addr,
            r#"{"name":"审计巡检","tools":["system.health.read"]}"#,
        )
        .await;
        let disabled = request_json(
            addr,
            "PUT",
            &format!("/bots/{bot_id}"),
            SESSION_A,
            r#"{"name":"审计巡检","tools":["system.health.read"],"enabled":false}"#,
            200,
        )
        .await;
        assert_eq!(disabled["data"]["enabled"], false);
        assert_eq!(
            latest_audit(&state, "bot.update", &bot_id.to_string()).await["enabled"],
            false
        );

        let enabled = request_json(
            addr,
            "PUT",
            &format!("/bots/{bot_id}"),
            SESSION_A,
            r#"{"name":"审计巡检","tools":["system.health.read"],"enabled":true}"#,
            200,
        )
        .await;
        assert_eq!(enabled["data"]["enabled"], true);
        assert_eq!(
            latest_audit(&state, "bot.update", &bot_id.to_string()).await["enabled"],
            true
        );

        let session_id = create_session(addr, bot_id).await;
        assert_eq!(
            latest_audit(&state, "bot.session.create", &session_id.to_string()).await["bot_id"],
            bot_id
        );
        let renamed = request_json(
            addr,
            "PUT",
            &format!("/bot-sessions/{session_id}"),
            SESSION_A,
            r#"{"title":"周末巡检"}"#,
            200,
        )
        .await;
        assert_eq!(renamed["data"]["title"], "周末巡检");
        assert_eq!(
            latest_audit(&state, "bot.session.rename", &session_id.to_string()).await["title"],
            "周末巡检"
        );

        let memory = request_json(
            addr,
            "POST",
            &format!("/bots/{bot_id}/memory"),
            SESSION_A,
            r#"{"content":"仅在周日重启","kind":"instruction"}"#,
            200,
        )
        .await;
        let memory_id = memory["data"]["id"].as_i64().unwrap();
        assert_eq!(
            latest_audit(&state, "bot.memory.create", &memory_id.to_string()).await["kind"],
            "instruction"
        );
        let pinned = request_json(
            addr,
            "PUT",
            &format!("/bot-memory/{memory_id}"),
            SESSION_A,
            r#"{"pinned":true}"#,
            200,
        )
        .await;
        assert_eq!(pinned["data"]["pinned"], true);
        assert_eq!(
            latest_audit(&state, "bot.memory.update", &memory_id.to_string()).await["pinned"],
            true
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
