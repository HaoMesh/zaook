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
    tooling::{self, SkillSpec, ToolOutcome, ToolSpec},
};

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
type RunTools = (Vec<String>, Vec<i64>, Map<String, Value>);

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
        "{runtime}|{destination}|{connection_id:?}|{revision:?}|{prompt}"
    ))
}

fn tool_arguments_hash(
    plan: &tooling::WritePlan,
    bot_id: i64,
    run_id: i64,
) -> Result<String, AppError> {
    Ok(sha256_hex(&format!(
        "tool|{}|{}|{}|{}|{}",
        plan.tool_id,
        encode(&plan.params)?,
        bot_id,
        run_id,
        plan.classification
    )))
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
}

#[derive(Debug, Serialize)]
struct ConnectionChoice {
    id: i64,
    name: String,
    kind: String,
}

const BOT_COLUMNS: &str = "id, name, description, enabled, runtime, connection_id, tools_json, connection_ids_json, instructions, skills_json, memory_enabled";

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
                    created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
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
                    now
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
                    skills_json=?9, memory_enabled=?10, updated_at=?11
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
                    auth.user_id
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
            json!({"name": bot.name}),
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
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM bot_sessions WHERE user_id=?1 AND bot_id=?2",
                params![user_id, bot_id],
                |row| row.get(0),
            )?;
            if count >= MAX_SESSIONS {
                return Err(bad("session_limit", "该 Bot 的会话数量已达上限"));
            }
            let id = insert_session(conn, bot_id, user_id, &title)?;
            load_session(conn, user_id, id)?.ok_or_else(not_found)
        })
        .await?;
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
}

const RUN_COLUMNS: &str = "id, session_id, bot_id, status, content, output, destination, created_at, finished_at, trigger, trigger_id, retry_of, skill_id, approval_id, events_json";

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
        run.tool_calls = load_tool_calls(conn, run.id)?;
    }
    Ok(run)
}

fn failed_run(run: &Run, now: i64, message: &str) -> Run {
    let mut failed = run.clone();
    failed.status = "failed".into();
    failed.finished_at = Some(now);
    failed.approval_id = None;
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
    run: &Run,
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
            run.bot_id,
            run.id,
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

/// Claim the unique idempotency row that reserves a single write execution.
#[allow(clippy::too_many_arguments)]
fn claim_waiting_tool_call(
    conn: &Connection,
    user_id: i64,
    run: &Run,
    tool_id: &str,
    classification: &str,
    idem: &str,
    summary: &str,
    started_at: i64,
) -> Result<ToolCallView, AppError> {
    if let Some(existing) = conn
        .query_row(
            "SELECT id, tool_id, classification, status, summary, alert, evidence_json, started_at, finished_at
             FROM bot_tool_calls WHERE user_id=?1 AND idempotency_key=?2",
            params![user_id, idem],
            tool_call_from_row,
        )
        .optional()?
    {
        return Ok(existing);
    }
    insert_tool_call(
        conn,
        user_id,
        run,
        tool_id,
        classification,
        "needs_approval",
        idem,
        summary,
        "",
        &[],
        started_at,
        None,
    )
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
    conn.execute(
        "UPDATE bot_tool_calls SET status=?1, summary=?2, alert=?3, evidence_json=?4, finished_at=?5 WHERE id=?6",
        params![
            status,
            clip(summary, 1000),
            alert,
            encode(&evidence.to_vec())?,
            finished_at,
            id
        ],
    )?;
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
        finish_task(state, run.id);
        return;
    }
    match result {
        Ok(Stage::Waiting) => {
            let save = run.clone();
            let db = state.db.clone();
            let token = token.clone();
            let saved = db
                .with_conn(move |conn| save_run_unless_cancelled(conn, &save, None, &token))
                .await
                .unwrap_or(false);
            if saved && let Some(approval_id) = run.approval_id {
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
            finish_task(state, run.id);
        }
        Ok(Stage::Done) => {
            run.finished_at.get_or_insert_with(now_unix);
            let save = run.clone();
            let db = state.db.clone();
            let token = token.clone();
            let saved = db
                .with_conn(move |conn| {
                    save_run_unless_cancelled(conn, &save, save.finished_at, &token)
                })
                .await
                .unwrap_or(false);
            if saved {
                after_run_finished(state, bot, &run).await;
            }
            finish_task(state, run.id);
        }
        Err(error) => {
            if token.is_cancelled() {
                finish_task(state, run.id);
                return;
            }
            let message = error.public_message();
            run = failed_run(&run, now_unix(), &message);
            let save = run.clone();
            let db = state.db.clone();
            let token = token.clone();
            let saved = db
                .with_conn(move |conn| {
                    save_run_unless_cancelled(conn, &save, save.finished_at, &token)
                })
                .await
                .unwrap_or(false);
            if saved {
                after_run_finished(state, bot, &run).await;
            }
            finish_task(state, run.id);
        }
    }
}

fn finish_task(state: &AppState, run_id: i64) {
    state.bot_tasks.lock().unwrap().remove(&run_id);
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
        "succeeded" if run.trigger != "manual" => (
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
    event.detail = clip(&run.output, 300);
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
             WHERE user_id=?1 AND bot_id=?2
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
    let read_total = run
        .tool_calls
        .iter()
        .filter(|call| call.classification == "read" && call.status != "needs_approval")
        .count();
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
    let mut footer = format!("\n\n巡检结果：共 {read_total} 项工具");
    if critical > 0 {
        footer.push_str(&format!(
            "；发现 {critical} 项严重问题、{warning} 项警告，建议优先到健康中心处理。"
        ));
    } else if warning > 0 {
        footer.push_str(&format!("；发现 {warning} 项警告，请留意。"));
    } else {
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
    run.status = if failed > 0 {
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

fn pending_tool_approval_id(
    conn: &Connection,
    user_id: i64,
    run_id: i64,
    tool_id: &str,
) -> Result<Option<i64>, AppError> {
    Ok(conn
        .query_row(
            "SELECT id FROM bot_approvals
             WHERE user_id=?1 AND run_id=?2 AND tool_id=?3
               AND kind='tool_call' AND status='pending'
             ORDER BY id DESC LIMIT 1",
            params![user_id, run_id, tool_id],
            |row| row.get(0),
        )
        .optional()?)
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
        clip(&run.content, 2000),
        clip(&run.output, MAX_REPORT_PROMPT)
    );
    if !instructions.trim().is_empty() {
        prompt.push_str("\n\n角色与指令：\n");
        prompt.push_str(&clip(instructions, MAX_INSTRUCTIONS));
    }
    if !memories.is_empty() {
        prompt.push_str("\n\n已知记忆（用户维护与历史摘要）：\n");
        for item in memories {
            prompt.push_str("- ");
            prompt.push_str(&clip(item, 500));
            prompt.push('\n');
        }
    }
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
            move |conn| -> Result<String, AppError> {
                Ok(conn
                    .query_row(
                        "SELECT title FROM bot_sessions WHERE id=?1",
                        [session_id],
                        |row| row.get(0),
                    )
                    .unwrap_or_default())
            }
        })
        .await?;
    let prompt = build_model_prompt(run, &session_title, &memories, &bot.instructions);
    let arguments_hash =
        model_share_hash(&runtime, &destination, bot.connection_id, revision, &prompt);
    let now = now_unix();
    let db = state.db.clone();
    let run_id = run.id;
    let bot_id = bot.id;
    let user_id = access.user_id;
    let bot_connection_id = bot.connection_id;
    let destination_db = destination.clone();
    let runtime_db = runtime.clone();
    let summary_text = format!("把巡检报告发送给 {}", destination);
    let token = cancel.clone();
    let approval_id = db
        .with_conn(move |conn| -> Result<i64, AppError> {
            if token.is_cancelled() {
                return Err(cancelled_error());
            }
            let changed = conn.execute(
                "UPDATE bot_runs SET status='waiting_approval', destination=?1
                 WHERE id=?2 AND status='running'",
                params![destination_db, run_id],
            )?;
            if changed != 1 {
                return Err(cancelled_error());
            }
            insert_approval(
                conn,
                run_id,
                bot_id,
                user_id,
                "model_share",
                &runtime_db,
                &destination_db,
                "",
                "",
                "",
                &summary_text,
                bot_connection_id,
                revision,
                &arguments_hash,
                &prompt,
                now,
            )
        })
        .await?;
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    run.approval_id = Some(approval_id);
    run.destination = destination.clone();
    run.status = "waiting_approval".into();
    append_output(
        run,
        &format!(
            "\n\n待确认：批准后将把以上巡检证据、角色指令与已知记忆发送到 {destination}，不包含任何凭据。请点击「批准发送」或「拒绝」。"
        ),
    );
    push_event(
        run,
        "approval",
        &format!("等待批准发送摘要至 {destination}"),
    );
    Ok(Stage::Waiting)
}

/// Execute selected tools from `start_index`. Read tools execute immediately;
/// the first write tool without a completed call creates an approval and pauses.
async fn execute_run(
    access: &Access,
    state: &AppState,
    bot: &Bot,
    run: &mut Run,
    start_index: usize,
    cancel: &Arc<CancelToken>,
) -> Result<Stage, AppError> {
    let run_id = run.id;
    let user_id = access.user_id;
    let db = state.db.clone();
    let (tools, connection_ids, tool_params) = db
        .with_conn(move |conn| -> Result<RunTools, AppError> {
            let raw: (String, String, String) = conn.query_row(
                "SELECT tools_json, connection_ids_json, tool_params_json FROM bot_runs WHERE id=?1 AND user_id=?2",
                params![run_id, user_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            Ok((
                parse_string_list(&raw.0),
                parse_i64_list(&raw.1),
                parse_object(&raw.2),
            ))
        })
        .await?;

    for (index, tool) in tools.iter().enumerate().skip(start_index) {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let Some(spec) = tooling::find(tool) else {
            push_event(run, "error", &format!("工具不存在：{tool}"));
            continue;
        };
        if !tooling::available(access, &spec) {
            push_event(
                run,
                "error",
                &format!("当前角色无权使用工具：{}", spec.title),
            );
            append_output(run, &format!("{}：当前角色无权执行", spec.title));
            continue;
        }
        if spec.classification == "read" {
            let started_at = now_unix();
            match tooling::execute_read(access, state, tool, &connection_ids).await {
                Ok(outcome) => {
                    let alert = alert_from_outcome(&outcome);
                    let call = db
                        .with_conn({
                            let run_snapshot = run.clone();
                            let tool = tool.clone();
                            let outcome = outcome.clone();
                            move |conn| {
                                insert_tool_call(
                                    conn,
                                    user_id,
                                    &run_snapshot,
                                    &tool,
                                    "read",
                                    outcome.status,
                                    "",
                                    &outcome.summary,
                                    alert,
                                    &outcome.evidence,
                                    started_at,
                                    Some(now_unix()),
                                )
                            }
                        })
                        .await?;
                    run.tool_calls.push(call);
                    push_tool_event(run, tool, &outcome.summary, outcome.status);
                    append_output(
                        run,
                        &format!(
                            "{}：{}｜{}",
                            spec.title,
                            outcome.status,
                            clip(&outcome.summary, 240)
                        ),
                    );
                }
                Err(error) => {
                    let message = clip(&error.public_message(), 400);
                    let call = db
                        .with_conn({
                            let run_snapshot = run.clone();
                            let tool = tool.clone();
                            let message = message.clone();
                            move |conn| {
                                insert_tool_call(
                                    conn,
                                    user_id,
                                    &run_snapshot,
                                    &tool,
                                    "read",
                                    "failed",
                                    "",
                                    &message,
                                    "unknown",
                                    &[],
                                    started_at,
                                    Some(now_unix()),
                                )
                            }
                        })
                        .await?;
                    run.tool_calls.push(call);
                    push_tool_event(run, tool, &format!("{}：执行失败", spec.title), "failed");
                    append_output(
                        run,
                        &format!("{}：执行失败｜{}", spec.title, clip(&message, 240)),
                    );
                }
            }
            continue;
        }

        // Write / sensitive_write tool: execute only once per run+tool, always
        // after an explicit approval tied to normalized parameters.
        let idem = format!("run:{run_id}:{tool}");
        let existing: Option<(i64, String, String)> = db
            .with_conn({
                let idem = idem.clone();
                let user_id = access.user_id;
                move |conn| -> Result<Option<(i64, String, String)>, AppError> {
                    Ok(conn
                        .query_row(
                            "SELECT id, status, summary FROM bot_tool_calls
                             WHERE user_id=?1 AND idempotency_key=?2",
                            params![user_id, idem],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .optional()?)
                }
            })
            .await?;
        let existing_status = existing.as_ref().map(|(_, status, _)| status.as_str());
        if let Some((call_id, status, summary)) = &existing
            && matches!(status.as_str(), "succeeded" | "failed" | "unknown")
        {
            push_event(
                run,
                "step",
                &format!("{}：此前已执行（{status}）", spec.title),
            );
            let _ = call_id;
            let _ = summary;
            continue;
        }
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        if matches!(existing_status, Some("needs_approval" | "denied")) {
            // Reuse the pending approval row if one exists; otherwise recreate.
            let pending: Option<i64> = db
                .with_conn({
                    let run_id = run.id;
                    let tool = tool.clone();
                    move |conn| pending_tool_approval_id(conn, user_id, run_id, &tool)
                })
                .await?;
            if let Some(approval_id) = pending {
                run.approval_id = Some(approval_id);
                run.status = "waiting_approval".into();
                return Ok(Stage::Waiting);
            }
        }
        let params = tool_params.get(tool).cloned().unwrap_or_else(|| json!({}));
        let plan = tooling::plan_write(tool, &params)?;
        let canonical = encode(&plan.params)?;
        let arguments_hash = tool_arguments_hash(&plan, bot.id, run.id)?;
        let now = now_unix();
        let started_at = now_unix();
        let bot_id = bot.id;
        let user_id = access.user_id;
        let tool_id_db = plan.tool_id.clone();
        let classification = plan.classification.to_string();
        let params_json = canonical.clone();
        let summary_db = plan.summary.clone();
        let resource = plan.resource.clone();
        let token = cancel.clone();
        let (approval_id, call) = db
            .with_conn({
                let run_snapshot = run.clone();
                let idem = idem.clone();
                move |conn| -> Result<(i64, ToolCallView), AppError> {
                    if token.is_cancelled() {
                        return Err(cancelled_error());
                    }
                    if let Some(existing) =
                        pending_tool_approval_id(conn, user_id, run_snapshot.id, &tool_id_db)?
                    {
                        let call = claim_waiting_tool_call(
                            conn,
                            user_id,
                            &run_snapshot,
                            &tool_id_db,
                            &classification,
                            &idem,
                            &summary_db,
                            started_at,
                        )?;
                        return Ok((existing, call));
                    }
                    let changed = conn.execute(
                        "UPDATE bot_runs SET status='waiting_approval', destination=?1
                         WHERE id=?2 AND status='running'",
                        params![resource, run_snapshot.id],
                    )?;
                    if changed != 1 {
                        return Err(cancelled_error());
                    }
                    let approval_id = insert_approval(
                        conn,
                        run_snapshot.id,
                        bot_id,
                        user_id,
                        "tool_call",
                        "",
                        &resource,
                        &tool_id_db,
                        &classification,
                        &params_json,
                        &summary_db,
                        None,
                        None,
                        &arguments_hash,
                        "",
                        now,
                    )?;
                    let call = claim_waiting_tool_call(
                        conn,
                        user_id,
                        &run_snapshot,
                        &tool_id_db,
                        &classification,
                        &idem,
                        &summary_db,
                        started_at,
                    )?;
                    Ok((approval_id, call))
                }
            })
            .await?;
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        if !run.tool_calls.iter().any(|item| item.id == call.id) {
            run.tool_calls.push(call);
        }
        let _ = index;
        run.approval_id = Some(approval_id);
        run.destination = plan.resource.clone();
        run.status = "waiting_approval".into();
        append_output(
            run,
            &format!(
                "\n\n待确认：工具「{}」{} 需要审批后执行。请到审批中心或本页点击「批准」/「拒绝」。",
                spec.title, plan.summary
            ),
        );
        push_event(
            run,
            "approval",
            &format!("等待批准执行 {}：{}", plan.tool_id, plan.summary),
        );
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
    tool_params: BTreeMap<String, Value>,
}

struct PreparedSelection {
    tools: Vec<String>,
    params: Map<String, Value>,
    skill_id: String,
}

fn prepare_selection(
    access: &Access,
    bot: &Bot,
    requested: Option<&[String]>,
    skill: Option<&str>,
    raw_params: &BTreeMap<String, Value>,
) -> Result<PreparedSelection, AppError> {
    let catalog = tooling::catalog();
    let allowed: Vec<&ToolSpec> = catalog
        .iter()
        .filter(|spec| tooling::available(access, spec))
        .collect();
    let bot_tools: BTreeSet<&str> = bot.tools.iter().map(String::as_str).collect();
    let mut chosen: Vec<String> = match requested {
        Some(list) => {
            if list.is_empty() {
                return Err(bad("bot_tool_denied", "请至少选择一个已授权工具"));
            }
            for id in list {
                if !bot_tools.contains(id.as_str()) || !allowed.iter().any(|spec| spec.id == *id) {
                    return Err(bad(
                        "bot_tool_denied",
                        format!("工具未授权或当前角色不可用：{id}"),
                    ));
                }
            }
            allowed
                .iter()
                .filter(|spec| list.iter().any(|id| id == &spec.id))
                .map(|spec| spec.id.clone())
                .collect()
        }
        None => {
            let skill = skill.filter(|id| !id.trim().is_empty());
            if let Some(skill_id) = skill {
                if !bot.skills.iter().any(|id| id == skill_id) {
                    return Err(bad("bot_skill_invalid", "该技能未在 Bot 启用"));
                }
                let spec = tooling::skills()
                    .into_iter()
                    .find(|item| item.id == skill_id)
                    .ok_or_else(|| bad("bot_skill_invalid", "技能不存在"))?;
                let wanted: BTreeSet<&str> =
                    spec.default_tools.iter().map(String::as_str).collect();
                allowed
                    .iter()
                    .filter(|spec| {
                        wanted.contains(spec.id.as_str()) && bot_tools.contains(spec.id.as_str())
                    })
                    .map(|spec| spec.id.clone())
                    .collect::<Vec<_>>()
            } else {
                allowed
                    .iter()
                    .filter(|spec| bot_tools.contains(spec.id.as_str()))
                    .map(|spec| spec.id.clone())
                    .collect()
            }
        }
    };
    let skill_id = skill.unwrap_or("").trim().to_string();
    if chosen.is_empty() {
        return Err(bad("bot_tool_denied", "没有可用的授权工具"));
    }
    // Reject unknown parameter targets explicitly.
    for key in raw_params.keys() {
        if !chosen.iter().any(|id| id == key) {
            return Err(bad(
                "bot_tool_params_invalid",
                format!("参数对应的工具未在本次执行中：{key}"),
            ));
        }
    }
    let mut params_out = Map::new();
    for id in &chosen {
        let spec = allowed
            .iter()
            .find(|spec| spec.id == *id)
            .ok_or_else(|| bad("bot_tool_denied", "工具不可用"))?;
        if spec.classification == "read" {
            if raw_params.contains_key(id) {
                return Err(bad(
                    "bot_tool_params_invalid",
                    format!("只读工具不接受参数：{id}"),
                ));
            }
            continue;
        }
        let params = raw_params.get(id).cloned().unwrap_or_else(|| json!({}));
        if !params.is_object() {
            return Err(bad("bot_tool_params_invalid", "工具参数应为对象"));
        }
        let plan = tooling::plan_write(id, &params)
            .map_err(|error| bad("bot_tool_params_invalid", error.public_message()))?;
        params_out.insert(id.clone(), plan.params);
    }
    chosen.retain(|id| tooling::find(id).is_some());
    Ok(PreparedSelection {
        tools: chosen,
        params: params_out,
        skill_id,
    })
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
            encode(&vec![RunEvent {
                kind: "step".into(),
                detail: format!("开始执行：{} 项工具", selection.tools.len()),
                at: now,
                tool_id: String::new(),
                status: None,
            }])?,
            encode(&selection.tools)?,
            encode(&bot.connection_ids)?,
            encode(&selection.params)?,
            trigger,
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
                let bot = load_bot(conn, auth.user_id, session.bot_id)?.ok_or_else(not_found)?;
                if !bot.enabled {
                    return Err(bad("bot_disabled", "Bot 已停用"));
                }
                check_run_limit(conn, auth.user_id, session_id)?;
                let selection = prepare_selection(
                    &auth,
                    &bot,
                    input.tools.as_deref(),
                    input.skill.as_deref(),
                    &input.tool_params,
                )?;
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
    start_run_task(auth.clone(), auth.state.clone(), bot, run);
    let _ = auth;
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
                run.tool_calls = load_tool_calls(conn, run.id)?;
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
                let session_exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bot_sessions WHERE id=?1 AND user_id=?2)",
                    params![old.session_id, auth.user_id],
                    |row| row.get(0),
                )?;
                if !session_exists {
                    return Err(not_found());
                }
                check_run_limit(conn, auth.user_id, old.session_id)?;
                let raw: (String, String, String) = conn.query_row(
                    "SELECT tools_json, connection_ids_json, tool_params_json FROM bot_runs WHERE id=?1",
                    [old.id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                let tools = parse_string_list(&raw.0);
                let params_map = parse_object(&raw.2);
                let mut raw_params = BTreeMap::new();
                for tool in &tools {
                    if let Some(value) = params_map.get(tool) {
                        raw_params.insert(tool.clone(), value.clone());
                    }
                }
                // Re-validate tool permissions and parameters against the current bot.
                let selection = prepare_selection(
                    &auth,
                    &bot,
                    Some(&tools),
                    if old.skill_id.is_empty() {
                        None
                    } else {
                        Some(old.skill_id.as_str())
                    },
                    &raw_params,
                )?;
                let _ = &raw.1;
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
    start_run_task(auth.clone(), auth.state.clone(), bot, new_run);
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
                    (clip(&prompt, 600), None)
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
        tool_id: String,
        summary: String,
        params: Value,
        claimed_call_id: i64,
        existing_done: bool,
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
        });
        append_output(&mut denied, "\n\n已拒绝执行该工具，本次运行已取消。");
    } else {
        denied.events.push(RunEvent {
            kind: "denied".into(),
            detail: "用户拒绝发送巡检内容".into(),
            at: now,
            tool_id: String::new(),
            status: None,
        });
        append_output(&mut denied, "\n\n已拒绝向模型发送巡检内容。");
    }
    denied
}

#[allow(clippy::too_many_arguments)]
fn invalidate_approval_tx(
    conn: &Connection,
    user_id: i64,
    approval_id: i64,
    run_id: i64,
    tool_id: &str,
    detail: &str,
    output: &str,
    now: i64,
) -> Result<(), AppError> {
    conn.execute(
        "UPDATE bot_approvals SET status='expired', decided_at=?1 WHERE id=?2 AND status='pending'",
        params![now, approval_id],
    )?;
    let mut stale = load_run(conn, user_id, run_id)?.ok_or_else(not_found)?;
    stale.status = "needs_attention".into();
    stale.finished_at = Some(now);
    stale.approval_id = None;
    append_output(&mut stale, output);
    stale.events.push(RunEvent {
        kind: "approval_invalid".into(),
        detail: clip(detail, MAX_DETAIL),
        at: now,
        tool_id: tool_id.to_string(),
        status: None,
    });
    save_run(conn, &stale, Some(now))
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
    state
        .bot_tasks
        .lock()
        .unwrap()
        .insert(run.id, token.clone());
    if token.is_cancelled()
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
        let denied = denied_approval_run(&run, &approval, now);
        save_run(conn, &denied, Some(now))?;
        let reloaded = load_run(conn, user_id, run.id)?.ok_or_else(not_found)?;
        return Ok((reloaded, ApprovalDecision::Denied));
    }

    if approval.kind == "model_share" {
        let expected_hash = model_share_hash(
            &approval.runtime,
            &expected_destination,
            approval.connection_id,
            approval.connection_revision,
            &approval.prompt,
        );
        if expected_hash != approval.arguments_hash {
            return Err(stale_approval());
        }
        if (approval.connection_revision.is_some() && !credential_valid)
            || (is_cli_runtime(&approval.runtime) && !access.allows("users.manage"))
        {
            invalidate_approval_tx(
                conn,
                user_id,
                approval.id,
                run.id,
                "",
                "凭据或权限已变更",
                "\n\n账号凭据或权限已变更，本次审批已失效，请重新发起巡检后确认。",
                now,
            )?;
            let reloaded = load_run(conn, user_id, run.id)?.ok_or_else(not_found)?;
            return Ok((reloaded, ApprovalDecision::Invalidated));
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
        });
        save_run(conn, &approved_run, None)?;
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

    let spec = tooling::find(&approval.tool_id).ok_or_else(|| bad("invalid_tool", "工具不存在"))?;
    let params = Value::Object(parse_object(&approval.params_json));
    let plan = tooling::plan_write(&approval.tool_id, &params)?;
    if tool_arguments_hash(&plan, approval.bot_id, approval.run_id)? != approval.arguments_hash {
        return Err(stale_approval());
    }
    if spec.classification == "read" || !tooling::available(access, &spec) {
        invalidate_approval_tx(
            conn,
            user_id,
            approval.id,
            run.id,
            &approval.tool_id,
            "工具权限已变更",
            "\n\n权限或工具定义已变更，本次审批无法执行。",
            now,
        )?;
        let reloaded = load_run(conn, user_id, run.id)?.ok_or_else(not_found)?;
        return Ok((reloaded, ApprovalDecision::Invalidated));
    }
    let rows = conn.execute(
        "UPDATE bot_approvals SET status='approved', decided_at=?1 WHERE id=?2 AND status='pending'",
        params![now, approval.id],
    )?;
    if rows != 1 {
        return Err(stale_approval());
    }
    let idem = format!("run:{}:{}", approval.run_id, plan.tool_id);
    let existing_done: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_tool_calls
         WHERE user_id=?1 AND idempotency_key=?2
           AND status IN ('succeeded','failed','unknown'))",
        params![user_id, idem],
        |row| row.get(0),
    )?;
    // Claim the unique idempotency row before any write can execute.
    let claimed = claim_waiting_tool_call(
        conn,
        user_id,
        &run,
        &plan.tool_id,
        plan.classification,
        &idem,
        &plan.summary,
        now,
    )
    .map_err(|_| stale_approval())?;
    let mut save_approved = run.clone();
    save_approved.status = "running".into();
    save_approved.approval_id = None;
    save_approved.destination = plan.resource.clone();
    save_approved.events.push(RunEvent {
        kind: "approval_decision".into(),
        detail: format!("已批准执行工具：{}", plan.summary),
        at: now,
        tool_id: plan.tool_id.clone(),
        status: Some("approved".into()),
    });
    append_output(
        &mut save_approved,
        &format!("\n\n已批准执行：{}", plan.summary),
    );
    save_run(conn, &save_approved, None)?;
    let reloaded = load_run(conn, user_id, run.id)?.ok_or_else(not_found)?;
    Ok((
        reloaded,
        ApprovalDecision::ToolCall {
            bot_id: approval.bot_id,
            tool_id: plan.tool_id.clone(),
            summary: plan.summary.clone(),
            params: plan.params.clone(),
            claimed_call_id: claimed.id,
            existing_done,
        },
    ))
}

async fn decide_approval(
    access: Access,
    raw_id: &str,
    approved: bool,
) -> Result<Json<ApiResponse<Run>>, AppError> {
    let approval_id = parse_id(raw_id)?;
    let now = now_unix();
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
                decide_approval_tx(
                    conn,
                    &access,
                    &state,
                    &token,
                    user_id,
                    approval_id,
                    approved,
                    now,
                    credential_valid,
                )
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
                    json!({"run_id": run.id, "kind": approval.kind}),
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
            return Ok(Json(ApiResponse { data: run }));
        }
        _ => {}
    }

    match decision {
        ApprovalDecision::ModelShare {
            runtime,
            prompt,
            destination,
            connection_id,
            revision,
        } => {
            let run_id = run.id;
            let state = state.clone();
            let token = token.clone();
            tokio::spawn(async move {
                let result = crate::bot_runtime::summarize(
                    &state.db,
                    user_id,
                    &runtime,
                    connection_id,
                    revision,
                    &prompt,
                )
                .await;
                if token.is_cancelled() {
                    finish_task(&state, run_id);
                    return;
                }
                let mut current = match state
                    .db
                    .with_conn(move |conn| load_run(conn, user_id, run_id))
                    .await
                {
                    Ok(Some(run)) => run,
                    _ => {
                        finish_task(&state, run_id);
                        return;
                    }
                };
                if token.is_cancelled() || !is_run_active(&state.db, run_id).await {
                    finish_task(&state, run_id);
                    return;
                }
                let bot = match state
                    .db
                    .with_conn(move |conn| load_bot(conn, user_id, current.bot_id))
                    .await
                {
                    Ok(Some(bot)) => bot,
                    _ => {
                        current = failed_run(&current, now_unix(), "Bot 不存在");
                        let save = current.clone();
                        let token = token.clone();
                        let db = state.db.clone();
                        let _ = db
                            .with_conn(move |conn| {
                                save_run_unless_cancelled(conn, &save, save.finished_at, &token)
                            })
                            .await;
                        finish_task(&state, run_id);
                        return;
                    }
                };
                match result {
                    Ok(summary) => {
                        current.status = "succeeded".into();
                        current.finished_at = Some(now_unix());
                        append_output(
                            &mut current,
                            &format!("\n\n模型摘要：\n{}", clip(&summary, 8000)),
                        );
                        push_event(
                            &mut current,
                            "summary",
                            &format!("摘要已生成：{destination}"),
                        );
                        if let Ok(true) = store_run_memory(&state.db, &bot, &current, user_id).await
                        {
                            push_event(&mut current, "memory", "已记录本次运行摘要记忆");
                        }
                    }
                    Err(error) => {
                        let message = error.public_message();
                        let status =
                            if matches!(error.code(), "bot_summary_timeout" | "bot_summary_failed")
                            {
                                "needs_attention"
                            } else {
                                "failed"
                            };
                        current.status = status.into();
                        current.finished_at = Some(now_unix());
                        append_output(
                            &mut current,
                            &format!("\n\n摘要生成失败：{}", clip(&message, 400)),
                        );
                        push_event(&mut current, "error", &message);
                    }
                }
                let save = current.clone();
                let token = token.clone();
                let db = state.db.clone();
                let saved = db
                    .with_conn(move |conn| {
                        save_run_unless_cancelled(conn, &save, save.finished_at, &token)
                    })
                    .await
                    .unwrap_or(false);
                if saved {
                    after_run_finished(&state, &bot, &current).await;
                }
                finish_task(&state, run_id);
            });
            access
                .audit(
                    "bot.approval.approve",
                    &approval_id.to_string(),
                    "success",
                    json!({"run_id": run.id, "kind": "model_share", "runtime": approval.runtime}),
                )
                .await;
            Ok(Json(ApiResponse { data: run }))
        }
        ApprovalDecision::ToolCall {
            bot_id,
            tool_id,
            summary,
            params,
            claimed_call_id,
            existing_done,
        } => {
            let run_id = run.id;
            let state = state.clone();
            let token = token.clone();
            tokio::spawn(async move {
                let access = match hub::user_access(&state, user_id).await {
                    Ok(access) => access,
                    Err(error) => {
                        let message = error.public_message();
                        let current = state
                            .db
                            .with_conn(move |conn| load_run(conn, user_id, run_id))
                            .await
                            .ok()
                            .flatten();
                        if let Some(current) = current {
                            let bot = state
                                .db
                                .with_conn(move |conn| load_bot(conn, user_id, current.bot_id))
                                .await
                                .ok()
                                .flatten();
                            let failed = failed_run(&current, now_unix(), &message);
                            let save = failed.clone();
                            let token = token.clone();
                            let db = state.db.clone();
                            let _ = db
                                .with_conn(move |conn| {
                                    save_run_unless_cancelled(conn, &save, save.finished_at, &token)
                                })
                                .await;
                            if let Some(bot) = bot {
                                after_run_finished(&state, &bot, &failed).await;
                            }
                        }
                        finish_task(&state, run_id);
                        return;
                    }
                };
                let mut current = match state
                    .db
                    .with_conn(move |conn| load_run(conn, user_id, run_id))
                    .await
                {
                    Ok(Some(run)) => run,
                    _ => {
                        finish_task(&state, run_id);
                        return;
                    }
                };
                if token.is_cancelled() || !is_run_active(&state.db, run_id).await {
                    finish_task(&state, run_id);
                    return;
                }
                let bot = match state
                    .db
                    .with_conn(move |conn| load_bot(conn, user_id, bot_id))
                    .await
                {
                    Ok(Some(bot)) => bot,
                    _ => {
                        let failed = failed_run(&current, now_unix(), "Bot 不存在");
                        let save = failed.clone();
                        let token = token.clone();
                        let db = state.db.clone();
                        let _ = db
                            .with_conn(move |conn| {
                                save_run_unless_cancelled(conn, &save, save.finished_at, &token)
                            })
                            .await;
                        finish_task(&state, run_id);
                        return;
                    }
                };
                let outcome = if existing_done {
                    None
                } else {
                    if token.is_cancelled() {
                        finish_task(&state, run_id);
                        return;
                    }
                    Some(
                        tooling::execute_write(&access, &state, &tool_id, &params)
                            .await
                            .unwrap_or_else(|error| ToolOutcome {
                                status: "failed",
                                summary: error.public_message(),
                                evidence: Vec::new(),
                                alert: Some("critical".into()),
                            }),
                    )
                };
                if token.is_cancelled() {
                    finish_task(&state, run_id);
                    return;
                }
                if let Some(outcome) = outcome {
                    let now_done = now_unix();
                    let alert = alert_from_outcome(&outcome);
                    let outcome_status = match outcome.status {
                        "succeeded" | "failed" | "unknown" => outcome.status,
                        _ => "failed",
                    };
                    let db = state.db.clone();
                    let token_check = token.clone();
                    let saved_call = db
                        .with_conn({
                            let outcome = outcome.clone();
                            let outcome_status = outcome_status.to_string();
                            let alert = alert.to_string();
                            move |conn| -> Result<bool, AppError> {
                                if token_check.is_cancelled() || !run_is_active(conn, run_id)? {
                                    return Ok(false);
                                }
                                update_tool_call(
                                    conn,
                                    claimed_call_id,
                                    &outcome_status,
                                    &outcome.summary,
                                    &alert,
                                    &outcome.evidence,
                                    now_done,
                                )?;
                                Ok(true)
                            }
                        })
                        .await
                        .unwrap_or(false);
                    if !saved_call {
                        finish_task(&state, run_id);
                        return;
                    }
                    if let Some(call) = current
                        .tool_calls
                        .iter_mut()
                        .find(|call| call.id == claimed_call_id)
                    {
                        call.status = outcome_status.to_string();
                        call.summary = clip(&outcome.summary, 1000);
                        call.alert = alert.to_string();
                        call.evidence = outcome.evidence.clone();
                        call.finished_at = Some(now_done);
                    }
                    push_tool_event(&mut current, &tool_id, &outcome.summary, outcome_status);
                    append_output(
                        &mut current,
                        &format!(
                            "\n工具「{summary}」执行结果：{outcome_status}｜{}",
                            clip(&outcome.summary, 400)
                        ),
                    );
                    if outcome_status != "succeeded" {
                        current.status = if outcome_status == "unknown" {
                            "needs_attention".into()
                        } else {
                            "failed".into()
                        };
                        current.finished_at = Some(now_unix());
                        let save = current.clone();
                        let token = token.clone();
                        let db = state.db.clone();
                        let saved = db
                            .with_conn(move |conn| {
                                save_run_unless_cancelled(conn, &save, save.finished_at, &token)
                            })
                            .await
                            .unwrap_or(false);
                        if saved {
                            after_run_finished(&state, &bot, &current).await;
                        }
                        finish_task(&state, run_id);
                        return;
                    }
                } else {
                    push_event(
                        &mut current,
                        "step",
                        &format!("{}：此前已执行（幂等键已匹配）", tool_id),
                    );
                    append_output(&mut current, "\n\n该工具此前已执行，跳过重复执行。");
                }
                let tools = state
                    .db
                    .with_conn({
                        let state_user = user_id;
                        move |conn| -> Result<Vec<String>, AppError> {
                            let raw: String = conn.query_row(
                                "SELECT tools_json FROM bot_runs WHERE id=?1 AND user_id=?2",
                                params![run_id, state_user],
                                |row| row.get(0),
                            )?;
                            Ok(parse_string_list(&raw))
                        }
                    })
                    .await
                    .unwrap_or_default();
                let next_index = tools
                    .iter()
                    .position(|item| item == &tool_id)
                    .map(|index| index + 1)
                    .unwrap_or(tools.len());
                let result =
                    execute_run(&access, &state, &bot, &mut current, next_index, &token).await;
                handle_stage_result(&access, &state, &bot, current, result, &token).await;
            });
            access
                .audit(
                    "bot.approval.approve",
                    &approval_id.to_string(),
                    "success",
                    json!({"run_id": run.id, "kind": "tool_call", "tool_id": approval.tool_id}),
                )
                .await;
            Ok(Json(ApiResponse { data: run }))
        }
        ApprovalDecision::Denied | ApprovalDecision::Invalidated => unreachable!(),
    }
}

async fn mark_approval_run_failure(state: &AppState, user_id: i64, run_id: i64, message: &str) {
    let db = state.db.clone();
    let token = state
        .bot_tasks
        .lock()
        .unwrap()
        .get(&run_id)
        .cloned()
        .unwrap_or_else(|| Arc::new(CancelToken::default()));
    let message = clip(message, 400);
    let _ = db
        .with_conn(move |conn| -> Result<(), AppError> {
            let Some(run) = load_run(conn, user_id, run_id)? else {
                return Ok(());
            };
            let failed = failed_run(&run, now_unix(), &message);
            save_run_unless_cancelled(conn, &failed, failed.finished_at, &token)?;
            Ok(())
        })
        .await;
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
            conn.execute(
                "UPDATE bot_approvals SET status='expired', decided_at=?1
                 WHERE id=?2 AND status='pending'",
                params![now, approval_id],
            )?;
            if let Some(mut run) = load_run(conn, user_id, run_id)?
                && run.status == "waiting_approval"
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

/// Start an automated run (interval or health trigger). Reuses one session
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
        _ => "schedule",
    }
    .to_string();
    let access = hub::user_access(state, user_id).await?;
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
                                        "SELECT EXISTS(SELECT 1 FROM bot_sessions WHERE id=?1 AND user_id=?2)",
                                        params![id, user_id],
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
                // Automated runs execute only read tools; write tools always require an
                // interactive, parameter-specific approval from the owner.
                let selection = PreparedSelection {
                    tools: tooling::catalog()
                        .iter()
                        .filter(|spec| {
                            spec.classification == "read"
                                && bot.tools.iter().any(|id| id == &spec.id)
                                && tooling::available(&access, spec)
                        })
                        .map(|spec| spec.id.clone())
                        .collect(),
                    params: Map::new(),
                    skill_id: String::new(),
                };
                if selection.tools.is_empty() {
                    return Ok(None);
                }
                let content = if task.trim().is_empty() {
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
            r#"{"name":"越权","tools":["mail.send"]}"#,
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
        assert!(list_b["data"]["skills"].as_array().unwrap().len() >= 6);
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
            let raw = approval_id.to_string();
            let (first, second) = tokio::join!(
                decide_approval(access, &raw, true),
                decide_approval(other, &raw, other_approved),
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
        let raw = approval_id.to_string();
        let (approve_result, cancel_result) = tokio::join!(
            decide_approval(access, &raw, true),
            cancel_run(cancel_access, AxumPath(run_id.to_string())),
        );
        assert!(approve_result.is_ok() || approve_result.unwrap_err().code() == "approval_stale");
        assert!(cancel_result.is_ok());
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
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
        };
        append_report_footer(&mut run);
        let prompt = build_model_prompt(&run, "每日巡检会话", &["已知偏好".into()], "角色指令");
        assert!(prompt.starts_with("会话：每日巡检会话\n\n任务：检查健康\n"));
        assert!(prompt.contains("巡检结果：共 0 项工具"));
        assert!(prompt.contains(run.output.trim()));
        assert!(prompt.contains("角色与指令：\n角色指令"));
        assert!(prompt.contains("已知记忆（用户维护与历史摘要）：\n- 已知偏好"));
        let hash = model_share_hash(
            "omp",
            &crate::bot_runtime::destination("omp"),
            None,
            None,
            &prompt,
        );
        assert_eq!(hash.len(), 64);
    }
}
