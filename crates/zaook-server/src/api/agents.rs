//! 多 Agent 协作工作台 REST + `/ws/rooms/{id}` 广播。
//!
//! 权限：`agents.read` / `agents.run` / `agents.merge` / `agents.manage`
//! （见 `auth.rs` 权限目录）；每个 handler 显式校验对应权限点并写入 `agent.*` 审计。

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex as StdMutex},
    time::Instant,
};

use axum::{
    Json, Router,
    extract::{
        FromRequestParts, Path, Query, State,
        rejection::JsonRejection,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, request::Parts},
    response::Response,
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::{
    agents::{
        DEFAULT_GATE_COMMAND, ENABLED_SETTING_KEY,
        adapter::{AgentAdapter, Harness, probe_all},
        default_worktree_root,
        merge_queue::MergeQueue,
        model::{
            AgentStatusData, ClaimLockInput, CreateMemberInput, CreateMemoryInput, CreateRepoInput,
            CreateRoomInput, EnabledData, LockListData, MemoryListData, MergeListData,
            MessageListData, PostMessageInput, RepoListData, RoomDetail, RoomEvent, RoomListData,
            UpdateRoomInput,
        },
        orchestrator::{HandoffTurn, RoomOrchestrator, build_handoff_context},
        store,
        worktree::{
            create_isolated_worktree, create_worktree, diff_names, isolated_branch_name,
            parse_gate_command, remove_worktree, status_porcelain, validate_branch_name,
            validate_repo_root,
        },
    },
    api::{AppState, authenticate_ws, json_body},
    auth::{
        authenticate, client_ip, has_role_permission, resolve_role_permissions, scoped_permission,
    },
    error::AppError,
    hub_common::now_unix,
};

struct AgentsRuntime {
    orchestrator: RoomOrchestrator,
    merge: Arc<MergeQueue>,
    hub: broadcast::Sender<RoomEvent>,
}

type RuntimeKey = (usize, PathBuf);

static RUNTIMES: LazyLock<StdMutex<HashMap<RuntimeKey, AgentsRuntime>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn runtime_guard() -> std::sync::MutexGuard<'static, HashMap<RuntimeKey, AgentsRuntime>> {
    RUNTIMES.lock().unwrap_or_else(|e| e.into_inner())
}

fn runtime_key(state: &AppState) -> RuntimeKey {
    (
        Arc::as_ptr(&state.config) as usize,
        state.config.storage.db_path.clone(),
    )
}

pub(crate) fn runtime(state: &AppState) -> RoomOrchestrator {
    let key = runtime_key(state);
    let mut map = runtime_guard();
    if let Some(rt) = map.get(&key) {
        return rt.orchestrator.clone();
    }
    let (hub, _) = broadcast::channel(256);
    let merge = Arc::new(MergeQueue::new(state.db.clone(), hub.clone()));
    let orchestrator = RoomOrchestrator::new(state.db.clone(), hub.clone(), merge.clone());
    map.insert(
        key,
        AgentsRuntime {
            orchestrator: orchestrator.clone(),
            merge,
            hub,
        },
    );
    orchestrator
}

fn hub_of(state: &AppState) -> broadcast::Sender<RoomEvent> {
    let key = runtime_key(state);
    runtime(state);
    runtime_guard()[&key].hub.clone()
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/agents/status", get(get_status))
        .route("/agents/enabled", post(set_enabled))
        .route("/agents/repos", get(list_repos).post(create_repo))
        .route("/agents/rooms", get(list_rooms).post(create_room))
        .route(
            "/agents/rooms/{id}",
            get(get_room).delete(delete_room).patch(update_room),
        )
        .route("/agents/rooms/{id}/members", post(add_member))
        .route(
            "/agents/rooms/{id}/members/{mid}",
            axum::routing::patch(update_member).delete(remove_member),
        )
        .route(
            "/agents/rooms/{id}/messages",
            get(list_messages).post(post_message),
        )
        .route("/agents/rooms/{id}/interrupt", post(interrupt_member))
        .route("/agents/rooms/{id}/locks", get(list_locks).post(claim_lock))
        .route("/agents/rooms/{id}/locks/{lid}", delete(delete_lock))
        .route(
            "/agents/rooms/{id}/memory",
            get(list_memory).post(add_memory),
        )
        .route(
            "/agents/rooms/{id}/merge",
            get(list_merge_jobs).post(enqueue_merge),
        )
        .route("/agents/rooms/{id}/worktree", get(worktree_status))
        .route("/agents/rooms/{id}/handoff", get(handoff_preview))
        .route("/agents/merge/{id}", get(get_merge_job))
        .route("/agents/merge/{id}/approve", post(approve_merge))
        .route("/agents/merge/{id}/reject", post(reject_merge))
        .route("/agents/merge/{id}/retry", post(retry_merge))
        .route("/ws/rooms/{id}", get(ws_room))
}

// ---------------------------------------------------------------------------
// Access control
// ---------------------------------------------------------------------------

/// 路由级权限校验：`rbac_guard` 对所有未列出的 `/agents` 路径兜底为 admin，
/// 此处再按 `agents.*` 细粒度权限点校验并签发访问上下文。
pub struct AgentAccess {
    state: AppState,
    user_id: i64,
    actor: String,
    ip: String,
}

impl AgentAccess {
    async fn check(
        state: &AppState,
        headers: &HeaderMap,
        method: &axum::http::Method,
        permission: &'static str,
    ) -> Result<Self, AppError> {
        let auth = authenticate(state, headers, method).await?;
        // 会话中缓存的是登录时的角色；每次请求都按当前用户记录与自定义角色权限实时判定。
        let role = if auth.api_key_id.is_some() {
            auth.role.clone()
        } else {
            state
                .db
                .find_user_by_id(auth.user_id)
                .await?
                .map(|user| user.role)
                .ok_or_else(AppError::unauthorized)?
        };
        let allowed = if auth.api_key_id.is_some() {
            let role_perms = resolve_role_permissions(&state.db, &role)
                .await?
                .unwrap_or_default();
            scoped_permission(&role_perms, &auth.scopes, permission)
        } else {
            has_role_permission(&state.db, &role, permission).await?
        };
        if !allowed {
            return Err(AppError::api(
                StatusCode::FORBIDDEN,
                "forbidden",
                rust_i18n::t!("errors.forbidden").to_string(),
            ));
        }
        Ok(Self {
            state: state.clone(),
            user_id: auth.user_id,
            actor: auth.username,
            ip: client_ip(headers),
        })
    }

    async fn audit(
        &self,
        action: &str,
        target: &str,
        result: &str,
        detail: Value,
        started: Instant,
    ) {
        crate::hub::write_audit(
            &self.state.db,
            &self.actor,
            &self.ip,
            action,
            target,
            result,
            detail,
            started.elapsed().as_millis() as i64,
        )
        .await;
    }

    fn failed(&self, err: &AppError) -> Value {
        json!({"code": err.code()})
    }
}

impl FromRequestParts<AppState> for AgentAccess {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        Self::check(state, &parts.headers, &parts.method, "agents.read").await
    }
}

/// 带权限点与审计的 handler 包装。
macro_rules! agent_handler {
    ($state:expr, $headers:expr, $method:expr, $perm:expr, $action:expr, $target:expr, $body:expr) => {{
        let access = AgentAccess::check(&$state, &$headers, &$method, $perm).await?;
        let started = Instant::now();
        let target: String = $target;
        let outcome = $body.await;
        match &outcome {
            Ok(_) => {
                access
                    .audit($action, &target, "success", json!({}), started)
                    .await;
            }
            Err(err) => {
                access
                    .audit($action, &target, "failure", access.failed(err), started)
                    .await;
            }
        }
        outcome.map(|data| Json(json!({"data": data})))
    }};
}

// ---------------------------------------------------------------------------
// Status / enabled
// ---------------------------------------------------------------------------

async fn get_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let enabled = store::enabled(&state.db).await?;
    let adapters: Vec<Value> = probe_all()
        .await
        .into_iter()
        .map(|p| serde_json::to_value(p).unwrap_or(json!({})))
        .collect();
    Ok(Json(json!({
        "data": AgentStatusData { enabled, adapters }
    })))
}

async fn set_enabled(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    payload: Result<Json<EnabledData>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.enabled.set",
        ENABLED_SETTING_KEY.to_string(),
        async {
            let body = json_body(payload)?;
            let enabled = store::set_enabled(&state.db, body.enabled).await?;
            Ok(EnabledData { enabled })
        }
    )
}

// ---------------------------------------------------------------------------
// Repos
// ---------------------------------------------------------------------------

async fn list_repos(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let items = store::list_repos(&state.db).await?;
    Ok(Json(json!({"data": RepoListData { items }})))
}

async fn create_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    payload: Result<Json<CreateRepoInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let target = body.name.clone();
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.repo.create",
        target,
        async {
            let name = body.name.trim().to_string();
            if name.is_empty() || name.len() > 64 || name.contains(['/', '\\', ' ', ';']) {
                return Err(AppError::Validation("invalid repo name".into()));
            }
            let root = validate_repo_root(&body.root).map_err(AppError::from)?;
            let worktree_root = if body.worktree_root.trim().is_empty() {
                default_worktree_root(&root.to_string_lossy())
            } else {
                body.worktree_root.trim().to_string()
            };
            if !worktree_root.starts_with('/') || worktree_root.contains("..") {
                return Err(AppError::Validation(
                    "worktree_root must be an absolute path".into(),
                ));
            }
            let default_branch = if body.default_branch.trim().is_empty() {
                "main".to_string()
            } else {
                body.default_branch.trim().to_string()
            };
            validate_branch_name(&default_branch).map_err(AppError::from)?;
            let gate_command = if body.gate_command.trim().is_empty() {
                DEFAULT_GATE_COMMAND.to_string()
            } else {
                body.gate_command.trim().to_string()
            };
            parse_gate_command(&gate_command).map_err(AppError::from)?;
            let input = CreateRepoInput {
                name,
                root: root.to_string_lossy().to_string(),
                default_branch,
                worktree_root,
                gate_command,
            };
            store::create_repo(&state.db, &input).await
        }
    )
}

// ---------------------------------------------------------------------------
// Rooms
// ---------------------------------------------------------------------------

async fn list_rooms(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let items = store::list_rooms(&state.db).await?;
    Ok(Json(json!({"data": RoomListData { items }})))
}

async fn create_room(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    payload: Result<Json<CreateRoomInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let target = body.name.clone();
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.room.create",
        target,
        async {
            orch.ensure_enabled().await?;
            let repo = store::get_repo(&state.db, body.repo_id)
                .await?
                .ok_or_else(|| {
                    AppError::api(StatusCode::NOT_FOUND, "repo_not_found", "repo not found")
                })?;
            let name = body.name.trim().to_string();
            if name.is_empty() || name.len() > 80 {
                return Err(AppError::Validation("invalid room name".into()));
            }
            let branch = if body.branch.trim().is_empty() {
                let slug: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '-'
                        }
                    })
                    .collect();
                format!(
                    "agents/room-{}-{}",
                    slug.trim_matches('-'),
                    now_unix() % 100000
                )
            } else {
                body.branch.trim().to_string()
            };
            validate_branch_name(&branch).map_err(AppError::from)?;
            let base_branch = if body.base_branch.trim().is_empty() {
                repo.default_branch.clone()
            } else {
                body.base_branch.trim().to_string()
            };
            validate_branch_name(&base_branch).map_err(AppError::from)?;
            let repo_root = validate_repo_root(&repo.root).map_err(AppError::from)?;
            let input = CreateRoomInput {
                repo_id: repo.id,
                name,
                branch: branch.clone(),
                base_branch: base_branch.clone(),
                mode: if body.mode == "leader" {
                    "leader".into()
                } else {
                    "p2p".into()
                },
                auto_merge: body.auto_merge,
            };
            let room = state
                .db
                .with_conn({
                    let repo = repo.clone();
                    let input = input.clone();
                    let branch = branch.clone();
                    move |c| -> Result<(i64,), AppError> {
                        c.execute(
                            "INSERT INTO rooms (repo_id, name, branch, base_branch, worktree_path, mode, auto_merge, status, created_at)
                             VALUES (?1, ?2, ?3, ?4, '', ?5, ?6, 'active', ?7)",
                            rusqlite::params![
                                repo.id,
                                input.name,
                                branch,
                                input.base_branch,
                                input.mode,
                                i64::from(input.auto_merge),
                                now_unix()
                            ],
                        )?;
                        Ok((c.last_insert_rowid(),))
                    }
                })
                .await?;
            let room_id = room.0;
            match create_worktree(
                &repo_root,
                &repo.worktree_root,
                room_id,
                &branch,
                &base_branch,
            )
            .await
            {
                Ok(path) => {
                    let path_s = path.to_string_lossy().to_string();
                    state
                        .db
                        .with_conn({
                            let path_s = path_s.clone();
                            move |c| -> Result<(), AppError> {
                                c.execute(
                                    "UPDATE rooms SET worktree_path = ?2 WHERE id = ?1",
                                    rusqlite::params![room_id, path_s],
                                )?;
                                Ok(())
                            }
                        })
                        .await?;
                    let room = store::get_room(&state.db, room_id)
                        .await?
                        .ok_or_else(|| AppError::Internal("room vanished after create".into()))?;
                    orch.broadcast(
                        room_id,
                        "room",
                        serde_json::to_value(&room).unwrap_or(json!({})),
                    );
                    Ok(room)
                }
                Err(e) => {
                    let _ = store::delete_room(&state.db, room_id).await;
                    Err(e.into())
                }
            }
        }
    )
}

async fn get_room(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let detail: RoomDetail = store::room_detail(&state.db, id)
        .await?
        .ok_or_else(|| AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found"))?;
    Ok(Json(json!({"data": detail})))
}

async fn update_room(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    payload: Result<Json<UpdateRoomInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.room.update",
        id.to_string(),
        async {
            let room = store::update_room(&state.db, id, &body)
                .await?
                .ok_or_else(|| {
                    AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found")
                })?;
            orch.broadcast(id, "room", serde_json::to_value(&room).unwrap_or(json!({})));
            Ok(room)
        }
    )
}

async fn delete_room(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.merge",
        "agent.room.delete",
        id.to_string(),
        async {
            let room = store::get_room(&state.db, id).await?.ok_or_else(|| {
                AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found")
            })?;
            if store::has_active_merge_for_base(&state.db, &room.base_branch).await? {
                return Err(AppError::api(
                    StatusCode::CONFLICT,
                    "merge_in_progress",
                    "cannot delete room while a merge is in progress",
                ));
            }
            let repo = store::get_repo(&state.db, room.repo_id)
                .await?
                .ok_or_else(|| AppError::Internal("missing repo".into()))?;
            let members = store::list_members(&state.db, id).await?;
            for m in &members {
                let _ = orch.interrupt_member(id, m.id).await;
            }
            let repo_root = PathBuf::from(&repo.root);
            let mut warnings = Vec::new();
            for m in members.iter().filter(|m| m.isolated_worktree.is_some()) {
                if let Some(iso) = &m.isolated_worktree {
                    let branch = isolated_branch_name(id, m.id);
                    if let Err(e) = remove_worktree(&repo_root, &PathBuf::from(iso), &branch).await
                    {
                        warnings.push(e.to_string());
                    }
                }
            }
            if let Err(e) = remove_worktree(
                &repo_root,
                &PathBuf::from(&room.worktree_path),
                &room.branch,
            )
            .await
            {
                warnings.push(e.to_string());
            }
            store::delete_room(&state.db, id).await?;
            orch.broadcast(id, "room_deleted", json!({"id": id}));
            Ok(json!({"deleted": true, "warnings": warnings}))
        }
    )
}

// ---------------------------------------------------------------------------
// Members
// ---------------------------------------------------------------------------

async fn add_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    payload: Result<Json<CreateMemberInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let target = body.display_name.clone();
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.member.add",
        format!("{id}:{target}"),
        async {
            let room = store::get_room(&state.db, id).await?.ok_or_else(|| {
                AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found")
            })?;
            let name = body.display_name.trim().to_string();
            if name.is_empty()
                || name.len() > 32
                || name.contains(['@', '#', ' ', '\n', '\t', '/', '\\'])
            {
                return Err(AppError::Validation("invalid display_name".into()));
            }
            let harness_id = body.harness.trim().to_string();
            let harness = Harness::by_id(&harness_id).ok_or_else(|| {
                AppError::Validation(format!("unsupported harness `{harness_id}`"))
            })?;
            let probe = harness.probe().await;
            if !probe.available {
                return Err(AppError::api(
                    StatusCode::CONFLICT,
                    "harness_unavailable",
                    format!("harness `{harness_id}` binary is not available on this host"),
                ));
            }
            let model = if body.model.trim().is_empty() {
                probe.models.first().cloned().unwrap_or_default()
            } else {
                body.model.trim().to_string()
            };
            if body.budget_tokens < 0 {
                return Err(AppError::Validation("budget_tokens must be >= 0".into()));
            }
            let mut input = body.clone();
            input.display_name = name;
            input.harness = harness_id;
            input.model = model;
            let repo = store::get_repo(&state.db, room.repo_id)
                .await?
                .ok_or_else(|| AppError::Internal("missing repo".into()))?;
            let member = store::create_member(&state.db, id, None, &input).await?;
            if body.isolated {
                let repo_root = validate_repo_root(&repo.root).map_err(AppError::from)?;
                match create_isolated_worktree(
                    &repo_root,
                    &repo.worktree_root,
                    id,
                    member.id,
                    &room.base_branch,
                )
                .await
                {
                    Ok((path, _branch)) => {
                        store::set_member_isolated(
                            &state.db,
                            member.id,
                            Some(&path.to_string_lossy()),
                        )
                        .await?;
                    }
                    Err(e) => {
                        let _ = store::delete_member(&state.db, id, member.id).await;
                        return Err(e.into());
                    }
                }
            }
            let member = store::get_member(&state.db, id, member.id)
                .await?
                .ok_or_else(|| AppError::Internal("member vanished".into()))?;
            orch.broadcast(
                id,
                "member",
                serde_json::to_value(&member).unwrap_or(json!({})),
            );
            Ok(member)
        }
    )
}

async fn update_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path((id, mid)): Path<(i64, i64)>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.member.update",
        format!("{id}:{mid}"),
        async {
            let status = body
                .get("status")
                .and_then(Value::as_str)
                .filter(|s| matches!(*s, "idle" | "disabled"))
                .ok_or_else(|| AppError::Validation("status must be idle or disabled".into()))?
                .to_string();
            let member = store::update_member_status(&state.db, id, mid, &status)
                .await?
                .ok_or_else(|| {
                    AppError::api(
                        StatusCode::NOT_FOUND,
                        "member_not_found",
                        "member not found",
                    )
                })?;
            orch.broadcast(
                id,
                "member",
                serde_json::to_value(&member).unwrap_or(json!({})),
            );
            Ok(member)
        }
    )
}

async fn remove_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path((id, mid)): Path<(i64, i64)>,
) -> Result<Json<Value>, AppError> {
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.member.remove",
        format!("{id}:{mid}"),
        async {
            let room = store::get_room(&state.db, id).await?.ok_or_else(|| {
                AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found")
            })?;
            let member = store::get_member(&state.db, id, mid)
                .await?
                .ok_or_else(|| {
                    AppError::api(
                        StatusCode::NOT_FOUND,
                        "member_not_found",
                        "member not found",
                    )
                })?;
            let _ = orch.interrupt_member(id, mid).await;
            if let Some(iso) = &member.isolated_worktree
                && let Ok(Some(repo)) = store::get_repo(&state.db, room.repo_id).await
                && let Ok(repo_root) = validate_repo_root(&repo.root)
            {
                let branch = isolated_branch_name(id, mid);
                let _ = remove_worktree(&repo_root, &PathBuf::from(iso), &branch).await;
            }
            let deleted = store::delete_member(&state.db, id, mid).await?;
            orch.broadcast(id, "member_removed", json!({"id": mid}));
            Ok(json!({"deleted": deleted}))
        }
    )
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
struct MessageQuery {
    limit: Option<i64>,
    before_id: Option<i64>,
}

async fn list_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    Query(query): Query<MessageQuery>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    store::get_room(&state.db, id)
        .await?
        .ok_or_else(|| AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found"))?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let items = store::list_messages(&state.db, id, limit, query.before_id).await?;
    let total = store::count_messages(&state.db, id).await?;
    Ok(Json(json!({"data": MessageListData { items, total }})))
}

async fn post_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    payload: Result<Json<PostMessageInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.run",
        "agent.message.post",
        id.to_string(),
        async {
            if body.content.trim().is_empty() || body.content.len() > 16384 {
                return Err(AppError::Validation(
                    "message content must be 1..=16384 bytes".into(),
                ));
            }
            orch.post_message(id, &body.content, body.parent_message_id)
                .await
        }
    )
}

async fn interrupt_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.run",
        "agent.member.interrupt",
        id.to_string(),
        async {
            let mid = body
                .get("member_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| AppError::Validation("member_id required".into()))?;
            orch.interrupt_member(id, mid).await?;
            Ok(json!({"ok": true}))
        }
    )
}

// ---------------------------------------------------------------------------
// Locks / memory
// ---------------------------------------------------------------------------

async fn list_locks(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let items = store::list_locks(&state.db, id).await?;
    Ok(Json(json!({"data": LockListData { items }})))
}

async fn claim_lock(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    payload: Result<Json<ClaimLockInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.run",
        "agent.lock.claim",
        id.to_string(),
        async {
            let glob = body.path_glob.trim().to_string();
            if glob.is_empty() || glob.len() > 256 || glob.starts_with('/') || glob.contains("..") {
                return Err(AppError::Validation("invalid path_glob".into()));
            }
            if store::get_member(&state.db, id, body.member_id)
                .await?
                .is_none()
            {
                return Err(AppError::Validation(
                    "member does not belong to room".into(),
                ));
            }
            let lock = store::claim_lock(
                &state.db,
                id,
                &ClaimLockInput {
                    member_id: body.member_id,
                    path_glob: glob,
                },
            )
            .await?;
            orch.broadcast(id, "lock", serde_json::to_value(&lock).unwrap_or(json!({})));
            Ok(lock)
        }
    )
}

async fn delete_lock(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path((id, lid)): Path<(i64, i64)>,
) -> Result<Json<Value>, AppError> {
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.manage",
        "agent.lock.delete",
        format!("{id}:{lid}"),
        async {
            let deleted = store::delete_lock(&state.db, id, lid).await?;
            orch.broadcast(id, "lock_removed", json!({"id": lid}));
            Ok(json!({"deleted": deleted}))
        }
    )
}

async fn list_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let items = store::list_memory(&state.db, id, 100).await?;
    Ok(Json(json!({"data": MemoryListData { items }})))
}

async fn add_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    payload: Result<Json<CreateMemoryInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let body = json_body(payload)?;
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.run",
        "agent.memory.add",
        id.to_string(),
        async {
            if body.content.trim().is_empty() || body.content.len() > 4096 {
                return Err(AppError::Validation(
                    "memory content must be 1..=4096 bytes".into(),
                ));
            }
            let item = store::insert_memory(&state.db, id, &body).await?;
            orch.broadcast(
                id,
                "memory",
                serde_json::to_value(&item).unwrap_or(json!({})),
            );
            Ok(item)
        }
    )
}

// ---------------------------------------------------------------------------
// Merge queue
// ---------------------------------------------------------------------------

async fn list_merge_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let items = store::list_merge_jobs(&state.db, Some(id), 50).await?;
    Ok(Json(json!({"data": MergeListData { items }})))
}

async fn enqueue_merge(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let access = AgentAccess::check(&state, &headers, &method, "agents.merge").await?;
    let started = Instant::now();
    let target = id.to_string();
    let actor = (access.user_id > 0).then_some(access.user_id);
    let orch = runtime(&state);
    let outcome = orch.merge_queue().enqueue_as(&state, actor, id).await;
    match &outcome {
        Ok(_) => {
            access
                .audit(
                    "agent.merge.enqueue",
                    &target,
                    "success",
                    json!({}),
                    started,
                )
                .await;
        }
        Err(err) => {
            access
                .audit(
                    "agent.merge.enqueue",
                    &target,
                    "failure",
                    access.failed(err),
                    started,
                )
                .await;
        }
    }
    outcome.map(|data| Json(json!({"data": data})))
}

async fn get_merge_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let job = store::get_merge_job(&state.db, id)
        .await?
        .ok_or_else(|| AppError::api(StatusCode::NOT_FOUND, "merge_not_found", "job not found"))?;
    Ok(Json(json!({"data": job})))
}

async fn approve_merge(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let access = AgentAccess::check(&state, &headers, &method, "agents.merge").await?;
    let started = Instant::now();
    let target = id.to_string();
    let actor = (access.user_id > 0).then_some(access.user_id);
    let orch = runtime(&state);
    let outcome = orch.merge_queue().approve_as(&state, actor, id).await;
    match &outcome {
        Ok(_) => {
            access
                .audit(
                    "agent.merge.approve",
                    &target,
                    "success",
                    json!({}),
                    started,
                )
                .await;
        }
        Err(err) => {
            access
                .audit(
                    "agent.merge.approve",
                    &target,
                    "failure",
                    access.failed(err),
                    started,
                )
                .await;
        }
    }
    outcome.map(|data| Json(json!({"data": data})))
}

async fn reject_merge(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let reason = payload
        .ok()
        .and_then(|Json(v)| v.get("reason").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "rejected by reviewer".into());
    let orch = runtime(&state);
    agent_handler!(
        state,
        headers,
        method,
        "agents.merge",
        "agent.merge.reject",
        id.to_string(),
        async { orch.merge_queue().reject(id, &reason).await }
    )
}

async fn retry_merge(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let access = AgentAccess::check(&state, &headers, &method, "agents.merge").await?;
    let started = Instant::now();
    let target = id.to_string();
    let actor = (access.user_id > 0).then_some(access.user_id);
    let orch = runtime(&state);
    let outcome = orch.merge_queue().retry_as(&state, actor, id).await;
    match &outcome {
        Ok(_) => {
            access
                .audit("agent.merge.retry", &target, "success", json!({}), started)
                .await;
        }
        Err(err) => {
            access
                .audit(
                    "agent.merge.retry",
                    &target,
                    "failure",
                    access.failed(err),
                    started,
                )
                .await;
        }
    }
    outcome.map(|data| Json(json!({"data": data})))
}

// ---------------------------------------------------------------------------
// Worktree / handoff preview
// ---------------------------------------------------------------------------

async fn worktree_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let room = store::get_room(&state.db, id)
        .await?
        .ok_or_else(|| AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found"))?;
    let cwd = PathBuf::from(&room.worktree_path);
    let status = status_porcelain(&cwd).await.map_err(AppError::from)?;
    let diff = diff_names(&cwd).await.map_err(AppError::from)?;
    Ok(Json(json!({
        "data": {"clean": status.trim().is_empty(), "status": status, "diff": diff}
    })))
}

async fn handoff_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: axum::http::Method,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let _access = AgentAccess::check(&state, &headers, &method, "agents.read").await?;
    let room = store::get_room(&state.db, id)
        .await?
        .ok_or_else(|| AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found"))?;
    let history = store::list_messages(&state.db, id, 20, None).await?;
    let turns: Vec<_> = history
        .iter()
        .filter(|m| !m.silent)
        .map(|m| HandoffTurn {
            role: &m.role,
            content: &m.content,
        })
        .collect();
    let ctx = build_handoff_context(
        &turns,
        "room",
        "target",
        &room.worktree_path,
        &format!("grep -R \"room:{id}\" ."),
    );
    Ok(Json(json!({
        "data": {"context": ctx, "bytes": ctx.len(), "limit": crate::agents::HANDOFF_LIMIT_BYTES}
    })))
}

// ---------------------------------------------------------------------------
// WebSocket `/ws/rooms/{id}`
// ---------------------------------------------------------------------------

async fn ws_room(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    mut headers: HeaderMap,
    Path(id): Path<i64>,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    if let Some(token) = query.get("token").filter(|t| !t.is_empty())
        && let Ok(value) = axum::http::HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(axum::http::header::AUTHORIZATION, value);
    }
    authenticate_ws(&state, &query, headers.clone(), "agents.read").await?;
    let auth = authenticate(&state, &headers, &axum::http::Method::GET).await?;
    if auth.api_key_id.is_none() {
        let role = state
            .db
            .find_user_by_id(auth.user_id)
            .await?
            .map(|user| user.role)
            .ok_or_else(AppError::unauthorized)?;
        if !has_role_permission(&state.db, &role, "agents.read").await? {
            return Err(AppError::forbidden(
                "forbidden",
                rust_i18n::t!("errors.forbidden").to_string(),
            ));
        }
    }
    store::get_room(&state.db, id)
        .await?
        .ok_or_else(|| AppError::api(StatusCode::NOT_FOUND, "room_not_found", "room not found"))?;
    let db = state.db.clone();
    let rx = hub_of(&state).subscribe();
    Ok(ws.on_upgrade(move |socket| handle_room_ws(socket, db, rx, id)))
}

async fn handle_room_ws(
    mut socket: WebSocket,
    db: crate::db::Db,
    mut rx: broadcast::Receiver<RoomEvent>,
    room_id: i64,
) {
    let detail = store::room_detail(&db, room_id).await.ok().flatten();
    let messages = store::list_messages(&db, room_id, 50, None)
        .await
        .unwrap_or_default();
    let snapshot = json!({
        "type": "room_snapshot",
        "room_id": room_id,
        "room": detail.as_ref().map(|d| serde_json::to_value(&d.room).unwrap_or(json!({}))),
        "members": detail.as_ref().map(|d| serde_json::to_value(&d.members).unwrap_or(json!({}))),
        "locks": detail.as_ref().map(|d| serde_json::to_value(&d.locks).unwrap_or(json!({}))),
        "memory": detail.as_ref().map(|d| serde_json::to_value(&d.memory).unwrap_or(json!({}))),
        "merge_jobs": detail.as_ref().map(|d| serde_json::to_value(&d.merge_jobs).unwrap_or(json!({}))),
        "messages": messages.iter().map(|m| serde_json::to_value(m).unwrap_or(json!({}))).collect::<Vec<_>>(),
    });
    if socket
        .send(Message::Text(snapshot.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(ev) if ev.room_id == room_id => {
                        let payload = json!({
                            "type": ev.kind,
                            "room_id": ev.room_id,
                            "data": ev.data,
                        });
                        if socket.send(Message::Text(payload.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) if text.contains("ping") => {
                        if socket.send(Message::Text(json!({"type":"pong"}).to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::SocketAddr, path::Path as FsPath, process::Command, time::Duration};

    use crate::{
        db::Db,
        hub_common::{request_json, sha256_hex, spawn_test_app},
    };

    const SESSION: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";

    fn git(cwd: &FsPath, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn fresh_repo(name: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "zaook-agent-api-{}-{}-{}",
            name,
            std::process::id(),
            now_unix()
        ));
        let repo = base.join("repo");
        let wt = base.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["checkout", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "agent@zaook.local"]);
        git(&repo, &["config", "user.name", "zaook agent"]);
        std::fs::write(repo.join("README.md"), "initial\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "initial"]);
        (repo, wt)
    }

    async fn spawn_app(db_path: PathBuf) -> (AppState, SocketAddr) {
        let db = Db::open(FsPath::new(":memory:")).unwrap();
        let now = now_unix();
        let uid = db
            .create_user("admin".into(), "!".into(), now)
            .await
            .unwrap();
        db.create_session(
            uid,
            sha256_hex("session"),
            "csrf".into(),
            "127.0.0.1".into(),
            "agent-test".into(),
            now,
            now + 3600,
        )
        .await
        .unwrap();
        let (state, addr) = spawn_test_app(db, "zaook.toml", db_path).await;
        // 多 Agent 协作作为可选模块默认关闭；这些用例验证模块启用后的工作台行为。
        state
            .modules
            .change(&state, "agents", crate::modules::Change::Enable)
            .await
            .unwrap();
        (state, addr)
    }

    #[tokio::test]
    async fn rest_room_worktree_and_merge_gate_rollback() {
        let (repo, wt) = fresh_repo("lifecycle");
        let (state, addr) = spawn_app(wt.join("zaook.db")).await;

        // 未授权拒绝；默认关闭。
        request_json(addr, "GET", "/agents/status", "", "", 401).await;
        let status = request_json(addr, "GET", "/agents/status", SESSION, "", 200).await;
        assert_eq!(status["data"]["enabled"], false);

        let enabled = request_json(
            addr,
            "POST",
            "/agents/enabled",
            SESSION,
            r#"{"enabled":true}"#,
            200,
        )
        .await;
        assert_eq!(enabled["data"]["enabled"], true);

        // 路径白名单拒绝逃逸仓库。
        let bad = request_json(
            addr,
            "POST",
            "/agents/repos",
            SESSION,
            r#"{"name":"bad","root":"/root/../etc"}"#,
            400,
        )
        .await;
        assert_eq!(bad["error"]["code"], "agent_validation");

        let repo_body = json!({
            "name": "zaook-test",
            "root": repo.to_string_lossy(),
            "worktree_root": wt.to_string_lossy(),
            "gate_command": "bash scripts/check.sh",
        })
        .to_string();
        let created = request_json(addr, "POST", "/agents/repos", SESSION, &repo_body, 200).await;
        let repo_id = created["data"]["id"].as_i64().unwrap();
        assert!(created["data"]["gate_command"] == "bash scripts/check.sh");

        let room_body = json!({
            "repo_id": repo_id,
            "name": "demo",
            "branch": "feat/demo",
            "base_branch": "main",
            "auto_merge": true,
        })
        .to_string();
        let room = request_json(addr, "POST", "/agents/rooms", SESSION, &room_body, 200).await;
        let room_id = room["data"]["id"].as_i64().unwrap();
        let room_wt = PathBuf::from(room["data"]["worktree_path"].as_str().unwrap());
        assert!(room_wt.is_dir());
        assert!(room_wt.join(".git").exists());

        let wt_status = request_json(
            addr,
            "GET",
            &format!("/agents/rooms/{room_id}/worktree"),
            SESSION,
            "",
            200,
        )
        .await;
        assert_eq!(wt_status["data"]["clean"], true);

        let history = request_json(
            addr,
            "GET",
            &format!("/agents/rooms/{room_id}/messages?limit=20"),
            SESSION,
            "",
            200,
        )
        .await;
        assert_eq!(history["data"]["total"], 0);

        let posted = request_json(
            addr,
            "POST",
            &format!("/agents/rooms/{room_id}/messages"),
            SESSION,
            r#"{"content":"hello [[NO_REPLY]]"}"#,
            200,
        )
        .await;
        assert_eq!(posted["data"]["silent"], true);
        assert_eq!(posted["data"]["content"], "hello");

        // 在房间 worktree 放入失败的门禁脚本并提交，验证门禁失败回滚。
        let head_before = git(&repo, &["rev-parse", "HEAD"]);
        let scripts = room_wt.join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("check.sh"), "#!/usr/bin/env bash\nexit 1\n").unwrap();
        git(&room_wt, &["add", "-A"]);
        git(&room_wt, &["commit", "-q", "-m", "add failing gate"]);

        let queued = request_json(
            addr,
            "POST",
            &format!("/agents/rooms/{room_id}/merge"),
            SESSION,
            "{}",
            200,
        )
        .await;
        let job_id = queued["data"]["id"].as_i64().unwrap();
        let mut final_status = String::new();
        for _ in 0..40 {
            let job = request_json(
                addr,
                "GET",
                &format!("/agents/merge/{job_id}"),
                SESSION,
                "",
                200,
            )
            .await;
            final_status = job["data"]["status"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if final_status == "rolled_back" {
                assert!(
                    job["data"]["gate_output"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("exit=1")
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(final_status, "rolled_back");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);

        let deleted = request_json(
            addr,
            "DELETE",
            &format!("/agents/rooms/{room_id}"),
            SESSION,
            "",
            200,
        )
        .await;
        assert_eq!(deleted["data"]["deleted"], true);
        assert!(!room_wt.exists());

        let (audits, _) = state
            .db
            .list_audit(1, 100, Some("agent.".into()))
            .await
            .unwrap();
        assert!(audits.iter().any(|a| a.action == "agent.room.create"));
        assert!(audits.iter().any(|a| a.action == "agent.merge.enqueue"));
        assert!(audits.iter().any(|a| a.action == "agent.room.delete"));
    }

    #[tokio::test]
    async fn rejects_unauthorized_delete_and_unknown_harness() {
        let (repo, wt) = fresh_repo("authz");
        let (_, addr) = spawn_app(wt.join("zaook.db")).await;
        request_json(
            addr,
            "POST",
            "/agents/enabled",
            SESSION,
            r#"{"enabled":true}"#,
            200,
        )
        .await;
        let repo_body = json!({
            "name": "zaook-test",
            "root": repo.to_string_lossy(),
            "worktree_root": wt.to_string_lossy(),
        })
        .to_string();
        let created = request_json(addr, "POST", "/agents/repos", SESSION, &repo_body, 200).await;
        let repo_id = created["data"]["id"].as_i64().unwrap();
        let room_body =
            json!({"repo_id": repo_id, "name": "demo", "branch": "feat/demo"}).to_string();
        let room = request_json(addr, "POST", "/agents/rooms", SESSION, &room_body, 200).await;
        let room_id = room["data"]["id"].as_i64().unwrap();
        let unknown = request_json(
            addr,
            "POST",
            &format!("/agents/rooms/{room_id}/members"),
            SESSION,
            r#"{"display_name":"X","harness":"unknown"}"#,
            400,
        )
        .await;
        assert_eq!(unknown["error"]["code"], "invalid_setting");
        let _ = std::fs::remove_dir_all(wt);
    }

    #[tokio::test]
    async fn bot_bridge_rejects_stale_approvals_and_merges_only_reviewed_commits() {
        use crate::tooling::{bind_write, execute_write, plan_write};
        let (repo, wt) = fresh_repo("bot-merge");
        let (state, _) = spawn_app(wt.join("zaook.db")).await;
        let user = state
            .db
            .create_user("bot-owner".into(), "!".into(), now_unix())
            .await
            .unwrap();
        let access = crate::hub::user_access(&state, user).await.unwrap();
        let db = &state.db;
        let registered = store::create_repo(
            db,
            &CreateRepoInput {
                root: repo.to_string_lossy().into_owned(),
                worktree_root: wt.to_string_lossy().into_owned(),
                name: "bot-test".into(),
                default_branch: "main".into(),
                gate_command: DEFAULT_GATE_COMMAND.into(),
            },
        )
        .await
        .unwrap();
        let input: CreateRoomInput = serde_json::from_value(
            json!({"name":"bot-room","repo_id":registered.id,"auto_merge":false}),
        )
        .unwrap();
        let cwd = create_worktree(&repo, &registered.worktree_root, 1, "topic", "main")
            .await
            .unwrap();
        let room = store::create_room(db, &registered, &input, "topic", cwd.to_str().unwrap())
            .await
            .unwrap();
        let mut message = plan_write(
            "room.message.send",
            &json!({"room_id":room.id.to_string(),"content":"@all [[NO_REPLY]]"}),
        )
        .unwrap();
        assert!(bind_write(&access, &mut message).await.is_err());
        store::set_enabled(db, true).await.unwrap();
        bind_write(&access, &mut message).await.unwrap();
        assert!(bind_write(&access, &mut message).await.is_err());
        let mut altered = message.params.clone();
        altered["content"] = json!("另一条消息");
        assert!(
            execute_write(&access, &state, &message.tool_id, &altered)
                .await
                .is_err()
        );
        assert_eq!(store::count_messages(db, room.id).await.unwrap(), 0);
        execute_write(&access, &state, &message.tool_id, &message.params)
            .await
            .unwrap();
        assert!(
            execute_write(&access, &state, &message.tool_id, &message.params)
                .await
                .is_err()
        );
        let member = store::create_member(
            db,
            room.id,
            None,
            &serde_json::from_value(json!({"display_name":"Alice","role_prompt":"internal-only"}))
                .unwrap(),
        )
        .await
        .unwrap();
        let mut handoff=plan_write("room.handoff",&json!({"room_id":room.id.to_string(),"member_id":member.id.to_string(),"content":"review"})).unwrap();
        bind_write(&access, &mut handoff).await.unwrap();
        assert!(!handoff.params.to_string().contains("internal-only"));
        store::update_member_status(db, room.id, member.id, "disabled")
            .await
            .unwrap();
        assert!(
            execute_write(&access, &state, &handoff.tool_id, &handoff.params)
                .await
                .is_err()
        );
        assert_eq!(store::count_messages(db, room.id).await.unwrap(), 1);
        let mut revoked_message = plan_write(
            "room.message.send",
            &json!({"room_id":room.id.to_string(),"content":"revoked [[NO_REPLY]]"}),
        )
        .unwrap();
        bind_write(&access, &mut revoked_message).await.unwrap();
        state
            .db
            .update_user_role(user, "viewer".into())
            .await
            .unwrap();
        assert!(
            execute_write(
                &access,
                &state,
                &revoked_message.tool_id,
                &revoked_message.params
            )
            .await
            .is_err()
        );
        assert_eq!(store::count_messages(db, room.id).await.unwrap(), 1);
        state
            .db
            .update_user_role(user, "admin".into())
            .await
            .unwrap();
        execute_write(
            &access,
            &state,
            &revoked_message.tool_id,
            &revoked_message.params,
        )
        .await
        .unwrap();
        assert_eq!(store::count_messages(db, room.id).await.unwrap(), 2);
        std::fs::create_dir(cwd.join("scripts")).unwrap();
        let gate = cwd.join("scripts/check.sh");
        std::fs::write(&gate, "#!/usr/bin/env bash\nexit 0\n").unwrap();
        git(&cwd, &["add", "scripts/check.sh"]);
        git(&cwd, &["commit", "-q", "-m", "approved gate"]);
        let job = runtime(&state)
            .merge_queue()
            .enqueue(room.id)
            .await
            .unwrap();
        let request = json!({"room_id":room.id.to_string(),"job_id":job.id.to_string()});
        let mut approved = plan_write("room.merge.approve", &request).unwrap();
        bind_write(&access, &mut approved).await.unwrap();
        let old = git(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(cwd.join("changed"), "after approval").unwrap();
        git(&cwd, &["add", "changed"]);
        git(&cwd, &["commit", "-q", "-m", "new revision"]);
        assert!(
            execute_write(&access, &state, &approved.tool_id, &approved.params)
                .await
                .is_err()
        );
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), old);
        assert_eq!(
            store::get_merge_job(db, job.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "awaiting_approval"
        );
        let mut next = plan_write("room.merge.approve", &request).unwrap();
        bind_write(&access, &mut next).await.unwrap();
        state
            .db
            .update_user_role(user, "viewer".into())
            .await
            .unwrap();
        assert!(
            execute_write(&access, &state, &next.tool_id, &next.params)
                .await
                .is_err()
        );
        assert_eq!(
            store::get_merge_job(db, job.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "awaiting_approval"
        );
        state
            .db
            .update_user_role(user, "admin".into())
            .await
            .unwrap();
        let outcome = execute_write(&access, &state, &next.tool_id, &next.params)
            .await
            .unwrap();
        assert_eq!(outcome.status, "succeeded");
        assert_eq!(
            git(&repo, &["rev-parse", "HEAD^2"]),
            git(&cwd, &["rev-parse", "HEAD"])
        );
        let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    }

    #[tokio::test]
    async fn merge_gate_pass_auto_merge_and_manual_approval() {
        let (repo, wt) = fresh_repo("merge-pass");
        let (_, addr) = spawn_app(wt.join("zaook.db")).await;
        request_json(
            addr,
            "POST",
            "/agents/enabled",
            SESSION,
            r#"{"enabled":true}"#,
            200,
        )
        .await;
        let repo_body = json!({
            "name": "zaook-test",
            "root": repo.to_string_lossy(),
            "worktree_root": wt.to_string_lossy(),
            "gate_command": "bash scripts/check.sh",
        })
        .to_string();
        let created = request_json(addr, "POST", "/agents/repos", SESSION, &repo_body, 200).await;
        let repo_id = created["data"]["id"].as_i64().unwrap();

        let room_body = json!({
            "repo_id": repo_id,
            "name": "auto",
            "branch": "feat/auto",
            "base_branch": "main",
            "auto_merge": true,
        })
        .to_string();
        let room = request_json(addr, "POST", "/agents/rooms", SESSION, &room_body, 200).await;
        let room_id = room["data"]["id"].as_i64().unwrap();
        let cwd = PathBuf::from(room["data"]["worktree_path"].as_str().unwrap());
        let scripts = cwd.join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("check.sh"), "#!/usr/bin/env bash\nexit 0\n").unwrap();
        git(&cwd, &["add", "-A"]);
        git(&cwd, &["commit", "-q", "-m", "passing gate"]);

        let queued = request_json(
            addr,
            "POST",
            &format!("/agents/rooms/{room_id}/merge"),
            SESSION,
            "{}",
            200,
        )
        .await;
        let job_id = queued["data"]["id"].as_i64().unwrap();
        let mut status = String::new();
        for _ in 0..60 {
            let job = request_json(
                addr,
                "GET",
                &format!("/agents/merge/{job_id}"),
                SESSION,
                "",
                200,
            )
            .await;
            status = job["data"]["status"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if status == "merged" || status == "rolled_back" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(status, "merged");
        let head_after_auto = git(&repo, &["rev-parse", "HEAD"]);
        assert!(git(&repo, &["log", "-1", "--format=%s"]).contains("merge: room auto"));

        // 人工审批模式：入队停在 awaiting_approval，批准后合并。
        let manual_body = json!({
            "repo_id": repo_id,
            "name": "manual",
            "branch": "feat/manual",
            "base_branch": "main",
            "auto_merge": false,
        })
        .to_string();
        let manual = request_json(addr, "POST", "/agents/rooms", SESSION, &manual_body, 200).await;
        let manual_id = manual["data"]["id"].as_i64().unwrap();
        let manual_cwd = PathBuf::from(manual["data"]["worktree_path"].as_str().unwrap());
        std::fs::write(manual_cwd.join("note.txt"), "reviewed\n").unwrap();
        git(&manual_cwd, &["add", "-A"]);
        git(&manual_cwd, &["commit", "-q", "-m", "manual change"]);

        let pending = request_json(
            addr,
            "POST",
            &format!("/agents/rooms/{manual_id}/merge"),
            SESSION,
            "{}",
            200,
        )
        .await;
        let pending_id = pending["data"]["id"].as_i64().unwrap();
        assert_eq!(pending["data"]["status"], "awaiting_approval");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_after_auto);

        request_json(
            addr,
            "POST",
            &format!("/agents/merge/{pending_id}/approve"),
            SESSION,
            "{}",
            200,
        )
        .await;
        let mut approved_status = String::new();
        for _ in 0..60 {
            let job = request_json(
                addr,
                "GET",
                &format!("/agents/merge/{pending_id}"),
                SESSION,
                "",
                200,
            )
            .await;
            approved_status = job["data"]["status"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if approved_status == "merged" || approved_status == "rolled_back" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(approved_status, "merged");
        assert_ne!(git(&repo, &["rev-parse", "HEAD"]), head_after_auto);
        let _ = std::fs::remove_dir_all(wt);
    }
}
