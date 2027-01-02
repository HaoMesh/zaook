//! 持久化 DAO：所有表由 `db.rs` 迁移 21 创建；此处只做参数化查询与级联清理。

use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::{
    agents::{
        DEFAULT_GATE_COMMAND, ENABLED_SETTING_KEY,
        model::{
            AgentRepo, ClaimLockInput, CreateMemberInput, CreateMemoryInput, CreateRepoInput,
            CreateRoomInput, FileLock, MergeJob, Room, RoomDetail, RoomMember, RoomMemory,
            RoomMessage, UpdateRoomInput,
        },
    },
    db::Db,
    error::AppError,
};

fn now() -> i64 {
    crate::hub_common::now_unix()
}

pub async fn enabled(db: &Db) -> Result<bool, AppError> {
    db.with_conn(enabled_on).await
}

fn role_allows_on(c: &rusqlite::Connection, role: &str, permission: &str) -> bool {
    let perms: Vec<String> = if let Some(perms) = crate::auth::builtin_role_permissions(role) {
        perms
    } else {
        c.query_row(
            "SELECT permissions_json FROM roles WHERE name = ?1",
            params![role],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .map(|raw| crate::auth::parse_permissions_json(&raw))
        .unwrap_or_default()
    };
    ["agents.read", permission]
        .iter()
        .all(|need| perms.iter().any(|p| p == "*" || p == need))
}

fn actor_can_on(c: &rusqlite::Connection, user_id: i64, permission: &str) -> bool {
    if user_id <= 0 {
        return false;
    }
    let role: Option<String> = c
        .query_row(
            "SELECT role FROM users WHERE id = ?1",
            params![user_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    role.is_some_and(|role| role_allows_on(c, &role, permission))
}

/// 执行时按数据库中的当前用户角色重新判定，不沿用登录会话缓存的角色或旧权限。
pub(super) async fn actor_can(db: &Db, user_id: i64, permission: &str) -> bool {
    let permission = permission.to_string();
    db.with_conn(move |c| -> Result<bool, AppError> { Ok(actor_can_on(c, user_id, &permission)) })
        .await
        .unwrap_or(false)
}

/// `None` 表示没有 Bot/个人会话操作者（自动合并等内部流程）；有操作者时必须实时有权限。
pub(super) async fn actor_allows(db: &Db, actor: Option<i64>, permission: &str) -> bool {
    match actor {
        None => true,
        Some(user_id) => actor_can(db, user_id, permission).await,
    }
}

fn enabled_on(c: &rusqlite::Connection) -> Result<bool, AppError> {
    let value: Option<String> = c
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![ENABLED_SETTING_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(value.as_deref() == Some("true"))
}

pub async fn set_enabled(db: &Db, on: bool) -> Result<bool, AppError> {
    let value = if on { "true" } else { "false" };
    db.with_conn(move |c| -> Result<bool, AppError> {
        c.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![ENABLED_SETTING_KEY, value, now()],
        )?;
        Ok(on)
    })
    .await
}

fn row_repo(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentRepo> {
    Ok(AgentRepo {
        id: r.get(0)?,
        name: r.get(1)?,
        root: r.get(2)?,
        default_branch: r.get(3)?,
        worktree_root: r.get(4)?,
        gate_command: r.get(5)?,
        created_at: r.get(6)?,
    })
}

fn row_room(r: &rusqlite::Row<'_>) -> rusqlite::Result<Room> {
    Ok(Room {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        name: r.get(2)?,
        branch: r.get(3)?,
        base_branch: r.get(4)?,
        worktree_path: r.get(5)?,
        mode: r.get(6)?,
        auto_merge: r.get::<_, i64>(7)? != 0,
        status: r.get(8)?,
        created_at: r.get(9)?,
    })
}

fn row_member(r: &rusqlite::Row<'_>) -> rusqlite::Result<RoomMember> {
    Ok(RoomMember {
        id: r.get(0)?,
        room_id: r.get(1)?,
        display_name: r.get(2)?,
        harness: r.get(3)?,
        model: r.get(4)?,
        role_prompt: r.get(5)?,
        isolated_worktree: r.get(6)?,
        is_leader: r.get::<_, i64>(7)? != 0,
        native_session_id: r.get(8)?,
        status: r.get(9)?,
        budget_tokens: r.get(10)?,
        used_tokens: r.get(11)?,
        created_at: r.get(12)?,
    })
}

fn row_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<RoomMessage> {
    let mentions: String = r.get(5)?;
    Ok(RoomMessage {
        id: r.get(0)?,
        room_id: r.get(1)?,
        member_id: r.get(2)?,
        role: r.get(3)?,
        content: r.get(4)?,
        mentions: serde_json::from_str(&mentions).unwrap_or_default(),
        parent_message_id: r.get(6)?,
        parent_task_id: r.get(7)?,
        silent: r.get::<_, i64>(8)? != 0,
        created_at: r.get(9)?,
    })
}

fn row_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<RoomMemory> {
    Ok(RoomMemory {
        id: r.get(0)?,
        room_id: r.get(1)?,
        kind: r.get(2)?,
        content: r.get(3)?,
        created_at: r.get(4)?,
    })
}

fn row_lock(r: &rusqlite::Row<'_>) -> rusqlite::Result<FileLock> {
    Ok(FileLock {
        id: r.get(0)?,
        room_id: r.get(1)?,
        member_id: r.get(2)?,
        path_glob: r.get(3)?,
        created_at: r.get(4)?,
    })
}

fn row_merge(r: &rusqlite::Row<'_>) -> rusqlite::Result<MergeJob> {
    Ok(MergeJob {
        id: r.get(0)?,
        room_id: r.get(1)?,
        repo_id: r.get(2)?,
        branch: r.get(3)?,
        status: r.get(4)?,
        gate_output: r.get(5)?,
        error: r.get(6)?,
        created_at: r.get(7)?,
        finished_at: r.get(8)?,
    })
}

// ---------------------------------------------------------------------------
// Repos
// ---------------------------------------------------------------------------

pub async fn list_repos(db: &Db) -> Result<Vec<AgentRepo>, AppError> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT id, name, root, default_branch, worktree_root, gate_command, created_at
             FROM agent_repos ORDER BY id",
        )?;
        let rows = stmt.query_map([], row_repo)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
    .await
}

pub async fn get_repo(db: &Db, id: i64) -> Result<Option<AgentRepo>, AppError> {
    db.with_conn(move |c| repo_on(c, id)).await
}

fn repo_on(c: &rusqlite::Connection, id: i64) -> Result<Option<AgentRepo>, AppError> {
    c.query_row(
        "SELECT id, name, root, default_branch, worktree_root, gate_command, created_at
             FROM agent_repos WHERE id = ?1",
        params![id],
        row_repo,
    )
    .optional()
    .map_err(Into::into)
}

pub async fn create_repo(db: &Db, input: &CreateRepoInput) -> Result<AgentRepo, AppError> {
    let name = input.name.trim().to_string();
    let root = input.root.trim().to_string();
    let default_branch = input.default_branch.trim().to_string();
    let worktree_root = if input.worktree_root.trim().is_empty() {
        crate::agents::default_worktree_root(&input.root)
    } else {
        input.worktree_root.trim().to_string()
    };
    let gate_command = if input.gate_command.trim().is_empty() {
        DEFAULT_GATE_COMMAND.to_string()
    } else {
        input.gate_command.trim().to_string()
    };
    db.with_conn(move |c| -> Result<AgentRepo, AppError> {
        c.execute(
            "INSERT INTO agent_repos (name, root, default_branch, worktree_root, gate_command, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![name, root, default_branch, worktree_root, gate_command, now()],
        )?;
        let id = c.last_insert_rowid();
        c.query_row(
            "SELECT id, name, root, default_branch, worktree_root, gate_command, created_at
             FROM agent_repos WHERE id = ?1",
            params![id],
            row_repo,
        )
        .map_err(Into::into)
    })
    .await
}

// ---------------------------------------------------------------------------
// Rooms
// ---------------------------------------------------------------------------

pub async fn list_rooms(db: &Db) -> Result<Vec<Room>, AppError> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT id, repo_id, name, branch, base_branch, worktree_path, mode, auto_merge, status, created_at
             FROM rooms ORDER BY id",
        )?;
        stmt.query_map([], row_room)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
    .await
}

pub async fn get_room(db: &Db, id: i64) -> Result<Option<Room>, AppError> {
    db.with_conn(move |c| room_on(c, id)).await
}

fn room_on(c: &rusqlite::Connection, id: i64) -> Result<Option<Room>, AppError> {
    c.query_row(
            "SELECT id, repo_id, name, branch, base_branch, worktree_path, mode, auto_merge, status, created_at
             FROM rooms WHERE id = ?1",
            params![id],
            row_room,
        )
        .optional()
        .map_err(Into::into)
}

pub async fn create_room(
    db: &Db,
    repo: &AgentRepo,
    input: &CreateRoomInput,
    branch: &str,
    worktree_path: &str,
) -> Result<Room, AppError> {
    let name = input.name.trim().to_string();
    let base_branch = input.base_branch.trim().to_string();
    let mode = if input.mode == "leader" {
        "leader"
    } else {
        "p2p"
    }
    .to_string();
    let auto_merge = i64::from(input.auto_merge);
    let repo_id = repo.id;
    let branch = branch.to_string();
    let worktree_path = worktree_path.to_string();
    db.with_conn(move |c| -> Result<Room, AppError> {
        c.execute(
            "INSERT INTO rooms (repo_id, name, branch, base_branch, worktree_path, mode, auto_merge, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8)",
            params![repo_id, name, branch, base_branch, worktree_path, mode, auto_merge, now()],
        )?;
        let id = c.last_insert_rowid();
        c.query_row(
            "SELECT id, repo_id, name, branch, base_branch, worktree_path, mode, auto_merge, status, created_at
             FROM rooms WHERE id = ?1",
            params![id],
            row_room,
        )
        .map_err(Into::into)
    })
    .await
}

pub async fn update_room(
    db: &Db,
    id: i64,
    input: &UpdateRoomInput,
) -> Result<Option<Room>, AppError> {
    let mode = input.mode.clone();
    let auto_merge = input.auto_merge;
    let status = input.status.clone();
    db.with_conn(move |c| -> Result<Option<Room>, AppError> {
        let existing = c
            .query_row(
                "SELECT id, repo_id, name, branch, base_branch, worktree_path, mode, auto_merge, status, created_at
                 FROM rooms WHERE id = ?1",
                params![id],
                row_room,
            )
            .optional()?;
        let Some(mut room) = existing else { return Ok(None) };
        if let Some(m) = mode {
            if m != "p2p" && m != "leader" {
                return Err(AppError::Validation("mode must be p2p or leader".into()));
            }
            room.mode = m;
        }
        if let Some(a) = auto_merge {
            room.auto_merge = a;
        }
        if let Some(s) = status {
            if !matches!(s.as_str(), "active" | "paused" | "merging" | "archived") {
                return Err(AppError::Validation("invalid room status".into()));
            }
            room.status = s;
        }
        c.execute(
            "UPDATE rooms SET mode = ?2, auto_merge = ?3, status = ?4 WHERE id = ?1",
            params![id, room.mode, i64::from(room.auto_merge), room.status],
        )?;
        Ok(Some(room))
    })
    .await
}

/// 删除房间并清理所有持久化引用（members/messages/memory/locks/merge_queue 级联）。
pub async fn delete_room(db: &Db, id: i64) -> Result<bool, AppError> {
    db.with_conn(move |c| -> Result<bool, AppError> {
        let changed = c.execute("DELETE FROM rooms WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    })
    .await
}

pub async fn room_detail(db: &Db, id: i64) -> Result<Option<RoomDetail>, AppError> {
    let room = get_room(db, id).await?;
    let Some(room) = room else { return Ok(None) };
    let repo = get_repo(db, room.repo_id)
        .await?
        .ok_or_else(|| AppError::Internal("room references missing repo".into()))?;
    let members = list_members(db, id).await?;
    let locks = list_locks(db, id).await?;
    let memory = list_memory(db, id, 100).await?;
    let merge_jobs = list_merge_jobs(db, Some(id), 50).await?;
    let status = serde_json::json!({
        "member_count": members.len(),
        "lock_count": locks.len(),
        "message_count": count_messages(db, id).await?,
        "merge_jobs": merge_jobs.len(),
    });
    Ok(Some(RoomDetail {
        room,
        repo,
        members,
        locks,
        memory,
        merge_jobs,
        status,
    }))
}

// ---------------------------------------------------------------------------
// Members
// ---------------------------------------------------------------------------

pub async fn list_members(db: &Db, room_id: i64) -> Result<Vec<RoomMember>, AppError> {
    db.with_conn(move |c| {
        let mut stmt = c.prepare(
            "SELECT id, room_id, display_name, harness, model, role_prompt, isolated_worktree,
                    is_leader, native_session_id, status, budget_tokens, used_tokens, created_at
             FROM room_members WHERE room_id = ?1 ORDER BY id",
        )?;
        stmt.query_map(params![room_id], row_member)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
    .await
}

pub async fn get_member(db: &Db, room_id: i64, id: i64) -> Result<Option<RoomMember>, AppError> {
    db.with_conn(move |c| member_on(c, room_id, id)).await
}

fn member_on(
    c: &rusqlite::Connection,
    room_id: i64,
    id: i64,
) -> Result<Option<RoomMember>, AppError> {
    c.query_row(
        "SELECT id, room_id, display_name, harness, model, role_prompt, isolated_worktree,
                    is_leader, native_session_id, status, budget_tokens, used_tokens, created_at
             FROM room_members WHERE room_id = ?1 AND id = ?2",
        params![room_id, id],
        row_member,
    )
    .optional()
    .map_err(Into::into)
}

pub async fn create_member(
    db: &Db,
    room_id: i64,
    isolated_worktree: Option<String>,
    input: &CreateMemberInput,
) -> Result<RoomMember, AppError> {
    let display_name = input.display_name.trim().to_string();
    let harness = input.harness.trim().to_string();
    let model = input.model.trim().to_string();
    let role_prompt = input.role_prompt.clone();
    let is_leader = i64::from(input.is_leader);
    let budget_tokens = input.budget_tokens.max(0);
    db.with_conn(move |c| -> Result<RoomMember, AppError> {
        c.execute(
            "INSERT INTO room_members
             (room_id, display_name, harness, model, role_prompt, isolated_worktree, is_leader, status, budget_tokens, used_tokens, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'idle', ?8, 0, ?9)",
            params![
                room_id,
                display_name,
                harness,
                model,
                role_prompt,
                isolated_worktree,
                is_leader,
                budget_tokens,
                now()
            ],
        )?;
        let id = c.last_insert_rowid();
        c.query_row(
            "SELECT id, room_id, display_name, harness, model, role_prompt, isolated_worktree,
                    is_leader, native_session_id, status, budget_tokens, used_tokens, created_at
             FROM room_members WHERE id = ?1",
            params![id],
            row_member,
        )
        .map_err(Into::into)
    })
    .await
}

pub async fn delete_member(db: &Db, room_id: i64, id: i64) -> Result<bool, AppError> {
    db.with_conn(move |c| -> Result<bool, AppError> {
        let changed = c.execute(
            "DELETE FROM room_members WHERE room_id = ?1 AND id = ?2",
            params![room_id, id],
        )?;
        Ok(changed > 0)
    })
    .await
}

pub async fn update_member_status(
    db: &Db,
    room_id: i64,
    id: i64,
    status: &str,
) -> Result<Option<RoomMember>, AppError> {
    let status = status.to_string();
    db.with_conn(move |c| -> Result<Option<RoomMember>, AppError> {
        let changed = c.execute(
            "UPDATE room_members SET status = ?3 WHERE room_id = ?1 AND id = ?2",
            params![room_id, id, status],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        c.query_row(
            "SELECT id, room_id, display_name, harness, model, role_prompt, isolated_worktree,
                    is_leader, native_session_id, status, budget_tokens, used_tokens, created_at
             FROM room_members WHERE id = ?1",
            params![id],
            row_member,
        )
        .optional()
        .map_err(Into::into)
    })
    .await
}

pub async fn set_member_isolated(db: &Db, id: i64, path: Option<&str>) -> Result<(), AppError> {
    let path = path.map(str::to_string);
    db.with_conn(move |c| -> Result<(), AppError> {
        c.execute(
            "UPDATE room_members SET isolated_worktree = ?2 WHERE id = ?1",
            params![id, path],
        )?;
        Ok(())
    })
    .await
}

pub async fn update_member_runtime(
    db: &Db,
    id: i64,
    status: &str,
    native_session_id: Option<&str>,
    used_tokens_delta: i64,
) -> Result<(), AppError> {
    let status = status.to_string();
    let session = native_session_id.map(str::to_string);
    db.with_conn(move |c| -> Result<(), AppError> {
        c.execute(
            "UPDATE room_members SET status = ?2,
                native_session_id = COALESCE(?3, native_session_id),
                used_tokens = used_tokens + ?4 WHERE id = ?1",
            params![id, status, session, used_tokens_delta.max(0)],
        )?;
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub async fn insert_message(
    db: &Db,
    room_id: i64,
    member_id: Option<i64>,
    role: &str,
    content: &str,
    mentions: &[i64],
    parent_message_id: Option<i64>,
    parent_task_id: Option<&str>,
    silent: bool,
) -> Result<RoomMessage, AppError> {
    let mentions = serde_json::to_string(mentions).unwrap_or_else(|_| "[]".into());
    let role = role.to_string();
    let content = content.to_string();
    let parent_task_id = parent_task_id.map(str::to_string);
    db.with_conn(move |c| -> Result<RoomMessage, AppError> {
        c.execute(
            "INSERT INTO room_messages
             (room_id, member_id, role, content, mentions, parent_message_id, parent_task_id, silent, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                room_id,
                member_id,
                role,
                content,
                mentions,
                parent_message_id,
                parent_task_id,
                i64::from(silent),
                now()
            ],
        )?;
        let id = c.last_insert_rowid();
        c.query_row(
            "SELECT id, room_id, member_id, role, content, mentions, parent_message_id,
                    parent_task_id, silent, created_at FROM room_messages WHERE id = ?1",
            params![id],
            row_message,
        )
        .map_err(Into::into)
    })
    .await
}

pub async fn list_messages(
    db: &Db,
    room_id: i64,
    limit: i64,
    before_id: Option<i64>,
) -> Result<Vec<RoomMessage>, AppError> {
    let limit = limit.clamp(1, 200);
    db.with_conn(move |c| messages_on(c, room_id, limit, before_id))
        .await
}

fn messages_on(
    c: &rusqlite::Connection,
    room_id: i64,
    limit: i64,
    before_id: Option<i64>,
) -> Result<Vec<RoomMessage>, AppError> {
    let mut items = if let Some(before) = before_id {
        let mut stmt = c.prepare(
            "SELECT id, room_id, member_id, role, content, mentions, parent_message_id,
                        parent_task_id, silent, created_at
                 FROM room_messages WHERE room_id = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3",
        )?;
        stmt.query_map(params![room_id, before, limit], row_message)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = c.prepare(
            "SELECT id, room_id, member_id, role, content, mentions, parent_message_id,
                        parent_task_id, silent, created_at
                 FROM room_messages WHERE room_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        stmt.query_map(params![room_id, limit], row_message)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    items.reverse();
    Ok(items)
}

#[derive(serde::Serialize, PartialEq)]
pub(super) struct DeliverySnapshot {
    pub room: Room,
    pub repo: AgentRepo,
    pub member: Option<RoomMember>,
    pub history: Vec<RoomMessage>,
    locks: Vec<FileLock>,
}

fn delivery_on(
    c: &rusqlite::Connection,
    room_id: i64,
    member_id: Option<i64>,
) -> Result<DeliverySnapshot, AppError> {
    let invalid = || AppError::Validation("房间不可用或接收成员不属于该房间、未就绪".into());
    if !enabled_on(c)? {
        return Err(invalid());
    }
    let room = room_on(c, room_id)?
        .filter(|r| r.status == "active")
        .ok_or_else(invalid)?;
    let repo = repo_on(c, room.repo_id)?.ok_or_else(invalid)?;
    let member = member_id
        .map(|id| {
            member_on(c, room_id, id)?
                .filter(|m| matches!(m.status.as_str(), "idle" | "error"))
                .ok_or_else(invalid)
        })
        .transpose()?;
    // 普通派发取最近 20 条再排除当前消息，此处尚未写入当前消息。
    let history = messages_on(c, room_id, if member.is_some() { 19 } else { 1 }, None)?;
    let locks = if member.is_some() {
        locks_on(c, room_id)?
    } else {
        vec![]
    };
    Ok(DeliverySnapshot {
        room,
        repo,
        member,
        history,
        locks,
    })
}

pub(super) async fn delivery_snapshot(
    db: &Db,
    room_id: i64,
    member_id: Option<i64>,
) -> Result<DeliverySnapshot, AppError> {
    db.with_conn(move |c| delivery_on(c, room_id, member_id))
        .await
}

/// 同一写事务复核读取的成员、权限边界和完整上下文；永不按正文重新解析接收者。
pub(super) async fn deliver(
    db: &Db,
    expected: DeliverySnapshot,
    content: String,
    actor: Option<i64>,
) -> Result<(DeliverySnapshot, RoomMessage), AppError> {
    db.with_conn(move |c| {
        let tx = rusqlite::Transaction::new_unchecked(c,rusqlite::TransactionBehavior::Immediate)?;
        let room_id=expected.room.id;
        let member_id=expected.member.as_ref().map(|m|m.id);
        if delivery_on(&tx, room_id,member_id)? != expected {
            return Err(AppError::Validation("房间或交接上下文已变化，请重新审批".into()));
        }
        if let Some(actor) = actor
            && !actor_can_on(&tx, actor, "agents.run")
        {
            return Err(AppError::forbidden(
                "tool_forbidden",
                "当前角色无权执行房间工具，或权限已撤销".into(),
            ));
        }
        let mentions = crate::hub_common::encode(&member_id.as_slice())?;
        let msg=tx.query_row("INSERT INTO room_messages(room_id, role, content, mentions, created_at)
              VALUES(?1,'user',?2,?3,?4) RETURNING id,room_id,member_id,role,content,mentions,parent_message_id,parent_task_id,silent,created_at",
            params![room_id,content,mentions,now()],row_message)?;
        tx.commit()?;
        Ok((expected,msg))
    }).await
}

pub async fn count_messages(db: &Db, room_id: i64) -> Result<i64, AppError> {
    db.with_conn(move |c| {
        c.query_row(
            "SELECT COUNT(*) FROM room_messages WHERE room_id = ?1",
            params![room_id],
            |r| r.get(0),
        )
        .map_err(Into::into)
    })
    .await
}

// ---------------------------------------------------------------------------
// Shared memory
// ---------------------------------------------------------------------------

pub async fn list_memory(db: &Db, room_id: i64, limit: i64) -> Result<Vec<RoomMemory>, AppError> {
    let limit = limit.clamp(1, 200);
    db.with_conn(move |c| {
        let mut stmt = c.prepare(
            "SELECT id, room_id, kind, content, created_at FROM room_memory
             WHERE room_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        stmt.query_map(params![room_id, limit], row_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
    .await
}

pub async fn insert_memory(
    db: &Db,
    room_id: i64,
    input: &CreateMemoryInput,
) -> Result<RoomMemory, AppError> {
    let kind = match input.kind.as_str() {
        "decision" | "artifact" | "note" => input.kind.clone(),
        _ => "note".to_string(),
    };
    let content = input.content.trim().to_string();
    db.with_conn(move |c| -> Result<RoomMemory, AppError> {
        c.execute(
            "INSERT INTO room_memory (room_id, kind, content, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![room_id, kind, content, now()],
        )?;
        let id = c.last_insert_rowid();
        c.query_row(
            "SELECT id, room_id, kind, content, created_at FROM room_memory WHERE id = ?1",
            params![id],
            row_memory,
        )
        .map_err(Into::into)
    })
    .await
}

// ---------------------------------------------------------------------------
// File locks
// ---------------------------------------------------------------------------

pub async fn list_locks(db: &Db, room_id: i64) -> Result<Vec<FileLock>, AppError> {
    db.with_conn(move |c| locks_on(c, room_id)).await
}

fn locks_on(c: &rusqlite::Connection, room_id: i64) -> Result<Vec<FileLock>, AppError> {
    let mut stmt = c.prepare(
        "SELECT id, room_id, member_id, path_glob, created_at FROM file_locks
             WHERE room_id = ?1 ORDER BY id",
    )?;
    stmt.query_map(params![room_id], row_lock)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub async fn claim_lock(
    db: &Db,
    room_id: i64,
    input: &ClaimLockInput,
) -> Result<FileLock, AppError> {
    let member_id = input.member_id;
    let glob = input.path_glob.trim().to_string();
    db.with_conn(move |c| -> Result<FileLock, AppError> {
        let owner: Option<i64> = c
            .query_row(
                "SELECT member_id FROM file_locks WHERE room_id = ?1 AND path_glob = ?2",
                params![room_id, glob],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(owner) = owner
            && owner != member_id
        {
            return Err(AppError::Validation(format!(
                "path_glob `{glob}` is owned by member {owner}"
            )));
        }
        c.execute(
            "INSERT INTO file_locks (room_id, member_id, path_glob, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(room_id, path_glob) DO UPDATE SET member_id = excluded.member_id",
            params![room_id, member_id, glob, now()],
        )?;
        let id: i64 = c.query_row(
            "SELECT id FROM file_locks WHERE room_id = ?1 AND path_glob = ?2",
            params![room_id, glob],
            |r| r.get(0),
        )?;
        c.query_row(
            "SELECT id, room_id, member_id, path_glob, created_at FROM file_locks WHERE id = ?1",
            params![id],
            row_lock,
        )
        .map_err(Into::into)
    })
    .await
}

pub async fn delete_lock(db: &Db, room_id: i64, id: i64) -> Result<bool, AppError> {
    db.with_conn(move |c| -> Result<bool, AppError> {
        let changed = c.execute(
            "DELETE FROM file_locks WHERE room_id = ?1 AND id = ?2",
            params![room_id, id],
        )?;
        Ok(changed > 0)
    })
    .await
}

// ---------------------------------------------------------------------------
// Merge queue
// ---------------------------------------------------------------------------

pub(crate) async fn pending_merges(db: &Db) -> Result<Vec<(i64, i64, String)>, AppError> {
    db.with_conn(|c|{
        let mut stmt = c.prepare("SELECT r.id,m.id,m.status FROM merge_queue m JOIN rooms r
            ON r.id=m.room_id AND r.repo_id=m.repo_id AND r.branch=m.branch
            WHERE m.status IN ('awaiting_approval','queued','gating','merging') ORDER BY m.id DESC LIMIT 12")?;
        stmt.query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }).await
}

pub async fn list_merge_jobs(
    db: &Db,
    room_id: Option<i64>,
    limit: i64,
) -> Result<Vec<MergeJob>, AppError> {
    let limit = limit.clamp(1, 200);
    db.with_conn(move |c| {
        if let Some(rid) = room_id {
            let mut stmt = c.prepare(
                "SELECT id, room_id, repo_id, branch, status, gate_output, error, created_at, finished_at
                 FROM merge_queue WHERE room_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            stmt.query_map(params![rid, limit], row_merge)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        } else {
            let mut stmt = c.prepare(
                "SELECT id, room_id, repo_id, branch, status, gate_output, error, created_at, finished_at
                 FROM merge_queue ORDER BY id DESC LIMIT ?1",
            )?;
            stmt.query_map(params![limit], row_merge)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
    })
    .await
}

pub async fn get_merge_job(db: &Db, id: i64) -> Result<Option<MergeJob>, AppError> {
    db.with_conn(move |c| {
        c.query_row(
            "SELECT id, room_id, repo_id, branch, status, gate_output, error, created_at, finished_at
             FROM merge_queue WHERE id = ?1",
            params![id],
            row_merge,
        )
        .optional()
        .map_err(Into::into)
    })
    .await
}

pub async fn create_merge_job(
    db: &Db,
    room_id: i64,
    repo_id: i64,
    branch: &str,
    status: &str,
) -> Result<MergeJob, AppError> {
    let branch = branch.to_string();
    let status = status.to_string();
    db.with_conn(move |c| -> Result<MergeJob, AppError> {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        ensure_base_available(&tx, room_id)?;
        let job = tx.query_row(
            "INSERT INTO merge_queue (room_id, repo_id, branch, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             RETURNING id, room_id, repo_id, branch, status, gate_output, error, created_at, finished_at",
            params![room_id, repo_id, branch, status, now()],
            row_merge,
        )?;
        tx.commit()?;
        Ok(job)
    })
    .await
}

fn active_merge(c: &rusqlite::Connection, base: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM merge_queue m JOIN rooms r ON r.id = m.room_id
         WHERE r.base_branch = ?1 AND m.status IN ('queued','gating','awaiting_approval','merging'))",
        params![base],
        |r| r.get(0),
    )
}

fn ensure_base_available(c: &rusqlite::Connection, room_id: i64) -> Result<(), AppError> {
    let base: String = c.query_row(
        "SELECT base_branch FROM rooms WHERE id = ?1",
        params![room_id],
        |r| r.get(0),
    )?;
    if active_merge(c, &base)? {
        return Err(AppError::api(
            axum::http::StatusCode::CONFLICT,
            "merge_in_progress",
            format!("a merge targeting `{base}` is already in progress"),
        ));
    }
    Ok(())
}

pub async fn has_active_merge_for_base(db: &Db, base: &str) -> Result<bool, AppError> {
    let base = base.to_string();
    db.with_conn(move |c| Ok(active_merge(c, &base)?)).await
}

/// 服务重启对账：释放残留活跃合并任务对目标分支的占用（claim），
/// 标记为失败并保留门禁输出、重试批次与原错误作为审计证据，不自动重试写操作。
/// 操作者核对后可经 `MergeQueue::retry` 决定是否重试。
pub async fn reconcile_interrupted_merges(db: &crate::db::Db) {
    const REASON: &str =
        "服务重启导致合并结果未知，已中断并释放目标分支占用；请操作者核对后决定是否重试";
    let result = db
        .with_conn(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let mut stmt = tx.prepare(
                "SELECT m.id, m.status, m.error, r.base_branch, r.branch
                 FROM merge_queue m JOIN rooms r ON r.id = m.room_id
                 WHERE m.status IN ('queued','gating','awaiting_approval','merging')
                 ORDER BY m.id",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            let ts = now();
            for (id, status, error, base, branch) in rows {
                let detail = format!(
                    "{}（重启前状态：{status}，目标分支：{base}，来源分支：{branch}）",
                    if error.is_empty() {
                        REASON.to_owned()
                    } else {
                        format!("{error}；{REASON}")
                    }
                );
                tx.execute(
                    "UPDATE merge_queue SET status = 'failed', error = ?2, finished_at = ?3
                     WHERE id = ?1",
                    params![id, detail, ts],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await;
    if let Err(err) = result {
        tracing::warn!(code = err.code(), "interrupted merge reconciliation failed");
    }
}

pub async fn update_merge_job(
    db: &Db,
    id: i64,
    status: &str,
    gate_output: Option<&str>,
    error: Option<&str>,
    finished: bool,
) -> Result<MergeJob, AppError> {
    write_merge_job(db, id, None, status, gate_output, error, finished).await
}

fn attempt_on(c: &rusqlite::Connection, id: i64) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT COALESCE((SELECT attempt FROM merge_attempts WHERE queue_id=?1),1)",
        [id],
        |r| r.get(0),
    )
}

pub(super) async fn merge_attempt(db: &Db, id: i64) -> Result<i64, AppError> {
    db.with_conn(move |c| Ok(attempt_on(c, id)?)).await
}

pub(super) struct MergeGuard {
    pub from: &'static str,
    pub attempt: Option<i64>,
    pub actor: Option<i64>,
}

pub(super) async fn transition_merge_job(
    db: &Db,
    id: i64,
    guard: MergeGuard,
    status: &str,
) -> Result<MergeJob, AppError> {
    write_merge_job(db, id, Some(guard), status, None, None, false).await
}

/// 同一写事务内校验审批、操作者、重试批次和分支占用，避免覆盖已完成的任务。
async fn write_merge_job(
    db: &Db,
    id: i64,
    guard: Option<MergeGuard>,
    status: &str,
    gate_output: Option<&str>,
    error: Option<&str>,
    finished: bool,
) -> Result<MergeJob, AppError> {
    let status = status.to_string();
    let gate_output = gate_output.map(str::to_string);
    let error = error.map(str::to_string);
    db.with_conn(move |c| {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let (room_id, from): (i64, String) = tx.query_row(
            "SELECT room_id, status FROM merge_queue WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if let Some(attempt) = guard.as_ref().and_then(|g| g.attempt)
            && (attempt_on(&tx,id)?!=attempt || !enabled_on(&tx)?) {
            return Err(AppError::Validation("合并任务已重试或工作台已禁用，请重新审批".into()));
        }
        if guard.as_ref().is_some_and(|g| g.from != from)
            || !super::merge_queue::can_transition(&from, &status)
        {
            return Err(AppError::Validation(format!(
                "cannot transition merge job from `{from}` to `{status}`"
            )));
        }
        if let Some(actor) = guard.and_then(|g| g.actor)
            && !actor_can_on(&tx, actor, "agents.merge")
        {
            return Err(AppError::forbidden(
                "tool_forbidden",
                "当前角色无权批准或重试合并，或权限已撤销".into(),
            ));
        }
        let retry = matches!(from.as_str(), "rolled_back" | "failed");
        if retry {
            ensure_base_available(&tx, room_id)?;
            tx.execute("INSERT INTO merge_attempts(queue_id,attempt) VALUES (?1,2)
                ON CONFLICT(queue_id) DO UPDATE SET attempt=attempt+1",[id])?;
        }
        let job = tx.query_row(
            "UPDATE merge_queue SET status = ?2,
                gate_output = CASE WHEN ?3 THEN '' ELSE COALESCE(?4, gate_output) END,
                error = COALESCE(?5, ''), finished_at = ?6
             WHERE id = ?1
             RETURNING id, room_id, repo_id, branch, status, gate_output, error, created_at, finished_at",
            params![id, status, retry, gate_output, error, finished.then(now)],
            row_merge,
        )?;
        tx.commit()?;
        Ok(job)
    })
    .await
}

/// 便于测试直接读取 mentions 字符串。
pub fn parse_mentions(raw: &str) -> Vec<i64> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
        .unwrap_or_default()
}

/// 在单元测试中创建临时数据库。
#[cfg(test)]
pub fn temp_db(name: &str) -> Db {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zaook-agents-{}-{}-{}",
        name,
        std::process::id(),
        seq
    ));
    Db::open(&dir.join("agents.db")).unwrap()
}

#[cfg(test)]
fn block_on<F: Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(fut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::model::{CreateRepoInput, CreateRoomInput};

    fn sample_repo(root: &str) -> CreateRepoInput {
        CreateRepoInput {
            name: "zaook".into(),
            root: root.into(),
            default_branch: "main".into(),
            worktree_root: String::new(),
            gate_command: String::new(),
        }
    }

    fn sample_room() -> CreateRoomInput {
        CreateRoomInput {
            repo_id: 1,
            name: "demo".into(),
            branch: "feat/demo".into(),
            base_branch: "main".into(),
            mode: "p2p".into(),
            auto_merge: true,
        }
    }

    fn sample_member(name: &str, harness: &str) -> CreateMemberInput {
        CreateMemberInput {
            display_name: name.into(),
            harness: harness.into(),
            model: "m".into(),
            role_prompt: String::new(),
            isolated: false,
            is_leader: false,
            budget_tokens: 0,
        }
    }

    #[test]
    fn enabled_defaults_false_and_toggles() {
        block_on(async {
            let db = temp_db("enabled");
            assert!(!enabled(&db).await.unwrap());
            assert!(set_enabled(&db, true).await.unwrap());
            assert!(enabled(&db).await.unwrap());
            assert!(!set_enabled(&db, false).await.unwrap());
            assert!(!enabled(&db).await.unwrap());
        });
    }

    #[test]
    fn room_delete_cascades_all_references() {
        block_on(async {
            let db = temp_db("cascade");
            let repo = create_repo(&db, &sample_repo("/root/zaook")).await.unwrap();
            let mut room_input = sample_room();
            room_input.repo_id = repo.id;
            let room = create_room(
                &db,
                &repo,
                &room_input,
                "feat/demo",
                "/root/zaook-worktrees/feat-demo",
            )
            .await
            .unwrap();
            let member = create_member(&db, room.id, None, &sample_member("A", "agy"))
                .await
                .unwrap();
            insert_message(
                &db,
                room.id,
                Some(member.id),
                "user",
                "hi",
                &[],
                None,
                None,
                false,
            )
            .await
            .unwrap();
            insert_memory(
                &db,
                room.id,
                &CreateMemoryInput {
                    kind: "decision".into(),
                    content: "D1".into(),
                },
            )
            .await
            .unwrap();
            claim_lock(
                &db,
                room.id,
                &ClaimLockInput {
                    member_id: member.id,
                    path_glob: "crates/**".into(),
                },
            )
            .await
            .unwrap();
            let detail = room_detail(&db, room.id).await.unwrap().unwrap();
            assert_eq!(detail.members.len(), 1);
            assert_eq!(detail.locks.len(), 1);
            assert_eq!(detail.memory.len(), 1);
            assert_eq!(detail.status["message_count"], 1);

            assert!(delete_room(&db, room.id).await.unwrap());
            assert!(list_members(&db, room.id).await.unwrap().is_empty());
            assert!(
                list_messages(&db, room.id, 20, None)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(list_locks(&db, room.id).await.unwrap().is_empty());
            assert!(list_memory(&db, room.id, 20).await.unwrap().is_empty());
        });
    }

    #[tokio::test]
    async fn room_delivery_is_bound_to_member_history_and_switch() {
        let db = temp_db("bot-delivery");
        let repo = create_repo(&db, &sample_repo("/repo")).await.unwrap();
        let room = create_room(&db, &repo, &sample_room(), "topic", "/room")
            .await
            .unwrap();
        let other = create_room(&db, &repo, &sample_room(), "other", "/other")
            .await
            .unwrap();
        let member = create_member(&db, room.id, None, &sample_member("Alice", "agy"))
            .await
            .unwrap();
        let snapshot = || delivery_snapshot(&db, room.id, Some(member.id));
        assert!(snapshot().await.is_err());
        set_enabled(&db, true).await.unwrap();
        assert!(
            delivery_snapshot(&db, other.id, Some(member.id))
                .await
                .is_err()
        );
        let before = snapshot().await.unwrap();
        let text = "# all\n@!Alice [[NO_REPLY]]";
        let plain = delivery_snapshot(&db, room.id, None).await.unwrap();
        let (_, msg) = deliver(&db, plain, text.into(), None).await.unwrap();
        assert_eq!(msg.content, text);
        assert!(msg.mentions.is_empty());
        assert!(!msg.silent);
        assert!(deliver(&db, before, "已过期".into(), None).await.is_err());
        let before = snapshot().await.unwrap();
        update_member_status(&db, room.id, member.id, "disabled")
            .await
            .unwrap();
        assert!(deliver(&db, before, "已禁用".into(), None).await.is_err());
        assert_eq!(count_messages(&db, room.id).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn merge_preview_filters_before_limiting_and_omits_sensitive_fields() {
        let db = temp_db("bot-preview");
        let repo = create_repo(&db, &sample_repo("/repo")).await.unwrap();
        for i in 0..14 {
            let mut input = sample_room();
            input.base_branch = format!("base-{i}");
            let room = create_room(
                &db,
                &repo,
                &input,
                &format!("private-{i}"),
                &format!("/room-{i}"),
            )
            .await
            .unwrap();
            create_merge_job(
                &db,
                room.id,
                repo.id,
                &room.branch,
                if i == 13 {
                    "merged"
                } else {
                    "awaiting_approval"
                },
            )
            .await
            .unwrap();
        }
        let pending = pending_merges(&db).await.unwrap();
        assert_eq!(pending.len(), 12);
        assert_eq!(pending[0], (13, 13, "awaiting_approval".to_owned()));
        assert_eq!(pending[11].0, 2);
    }

    #[tokio::test]
    async fn merge_claim_is_exclusive_and_retry_clears_results() {
        let db = temp_db("merge-claim");
        let repo = create_repo(&db, &sample_repo("/repo")).await.unwrap();
        let mut input = sample_room();
        input.auto_merge = false;
        let room = create_room(&db, &repo, &input, "feat/demo", "/room")
            .await
            .unwrap();
        let enqueue = || create_merge_job(&db, room.id, repo.id, &room.branch, "awaiting_approval");
        let (a, b) = tokio::join!(enqueue(), enqueue());
        assert_ne!(a.is_ok(), b.is_ok());
        let id = a.or(b).unwrap().id;
        let claim = || update_merge_job(&db, id, "gating", None, None, false);
        assert!(claim().await.is_err());
        update_merge_job(&db, id, "queued", None, None, false)
            .await
            .unwrap();
        let (a, b) = tokio::join!(claim(), claim());
        assert_ne!(a.is_ok(), b.is_ok());
        let failed = update_merge_job(
            &db,
            id,
            "rolled_back",
            Some("exit=1"),
            Some("gate failed"),
            true,
        )
        .await
        .unwrap();
        assert!(failed.finished_at.is_some());
        assert_eq!(failed.gate_output, "exit=1");
        let (hub, _) = tokio::sync::broadcast::channel(8);
        let queue = crate::agents::merge_queue::MergeQueue::new(db.clone(), hub);
        let retried = queue.retry(id).await.unwrap();
        assert_eq!(retried.status, "awaiting_approval");
        assert!(retried.error.is_empty());
        assert!(retried.gate_output.is_empty());
        assert!(retried.finished_at.is_none());
        set_enabled(&db, true).await.unwrap();
        assert_eq!(merge_attempt(&db, id).await.unwrap(), 2);
        assert!(
            transition_merge_job(
                &db,
                id,
                MergeGuard {
                    from: "awaiting_approval",
                    attempt: Some(1),
                    actor: None
                },
                "queued",
            )
            .await
            .is_err()
        );
        queue.process(id).await;
        assert_eq!(
            get_merge_job(&db, id).await.unwrap().unwrap().status,
            "awaiting_approval"
        );
        queue.reject(id, "not ready").await.unwrap();
        assert!(queue.approve(id).await.is_err());
        enqueue().await.unwrap();
        assert!(queue.retry(id).await.is_err());
    }

    #[tokio::test]
    async fn revoked_role_blocks_delivery_and_merge_transitions() {
        let db = temp_db("actor-revocation");
        let repo = create_repo(&db, &sample_repo("/repo")).await.unwrap();
        let mut room_input = sample_room();
        room_input.auto_merge = false;
        let room = create_room(&db, &repo, &room_input, "topic", "/room")
            .await
            .unwrap();
        let user = db
            .create_user_with_role("alice".into(), "!".into(), "operator", now())
            .await
            .unwrap();
        assert!(actor_can(&db, user, "agents.run").await);
        assert!(actor_can(&db, user, "agents.merge").await);
        assert!(!actor_can(&db, 0, "agents.merge").await);

        set_enabled(&db, true).await.unwrap();
        let snapshot = delivery_snapshot(&db, room.id, None).await.unwrap();
        db.update_user_role(user, "viewer".into()).await.unwrap();
        assert!(!actor_can(&db, user, "agents.run").await);
        assert!(!actor_can(&db, user, "agents.merge").await);
        assert!(
            deliver(&db, snapshot, "不应写入".into(), Some(user))
                .await
                .is_err()
        );
        assert_eq!(count_messages(&db, room.id).await.unwrap(), 0);
        let snapshot = delivery_snapshot(&db, room.id, None).await.unwrap();
        assert!(
            deliver(&db, snapshot, "未绑定操作者".into(), None)
                .await
                .is_ok()
        );

        let job = create_merge_job(&db, room.id, repo.id, &room.branch, "awaiting_approval")
            .await
            .unwrap();
        assert!(
            transition_merge_job(
                &db,
                job.id,
                MergeGuard {
                    from: "awaiting_approval",
                    attempt: None,
                    actor: Some(user)
                },
                "queued",
            )
            .await
            .is_err()
        );
        assert_eq!(
            get_merge_job(&db, job.id).await.unwrap().unwrap().status,
            "awaiting_approval"
        );

        // 自定义角色只给 agents.merge、缺少 agents.read 时仍不满足房间工具前置权限。
        db.create_role(
            "merger".into(),
            String::new(),
            r#"["agents.merge"]"#.into(),
            now(),
        )
        .await
        .unwrap();
        db.update_user_role(user, "merger".into()).await.unwrap();
        assert!(!actor_can(&db, user, "agents.merge").await);

        db.update_user_role(user, "operator".into()).await.unwrap();
        assert!(
            transition_merge_job(
                &db,
                job.id,
                MergeGuard {
                    from: "awaiting_approval",
                    attempt: None,
                    actor: Some(user)
                },
                "queued",
            )
            .await
            .is_ok()
        );
        assert_eq!(
            get_merge_job(&db, job.id).await.unwrap().unwrap().status,
            "queued"
        );
    }

    #[test]
    fn lock_conflict_rejected_and_merge_active_check() {
        block_on(async {
            let db = temp_db("lock-conflict");
            let repo = create_repo(&db, &sample_repo("/root/zaook")).await.unwrap();
            let mut room_input = sample_room();
            room_input.repo_id = repo.id;
            let room = create_room(
                &db,
                &repo,
                &room_input,
                "feat/demo",
                "/root/zaook-worktrees/feat-demo",
            )
            .await
            .unwrap();
            let a = create_member(&db, room.id, None, &sample_member("A", "agy"))
                .await
                .unwrap();
            let b = create_member(&db, room.id, None, &sample_member("B", "omp"))
                .await
                .unwrap();
            claim_lock(
                &db,
                room.id,
                &ClaimLockInput {
                    member_id: a.id,
                    path_glob: "src/*.rs".into(),
                },
            )
            .await
            .unwrap();
            assert!(
                claim_lock(
                    &db,
                    room.id,
                    &ClaimLockInput {
                        member_id: b.id,
                        path_glob: "src/*.rs".into(),
                    },
                )
                .await
                .is_err()
            );
            assert!(!has_active_merge_for_base(&db, "main").await.unwrap());
            create_merge_job(&db, room.id, repo.id, "feat/demo", "gating")
                .await
                .unwrap();
            assert!(has_active_merge_for_base(&db, "main").await.unwrap());
        });
    }

    #[tokio::test]
    async fn reconcile_interrupted_merges_releases_branch_claim_and_keeps_evidence() {
        let db = temp_db("merge-reconcile");
        let repo = create_repo(&db, &sample_repo("/repo")).await.unwrap();
        let room = create_room(&db, &repo, &sample_room(), "feat/demo", "/room")
            .await
            .unwrap();
        let member = create_member(&db, room.id, None, &sample_member("A", "agy"))
            .await
            .unwrap();
        claim_lock(
            &db,
            room.id,
            &ClaimLockInput {
                member_id: member.id,
                path_glob: "src/*.rs".into(),
            },
        )
        .await
        .unwrap();
        let job = create_merge_job(&db, room.id, repo.id, &room.branch, "queued")
            .await
            .unwrap();
        update_merge_job(
            &db,
            job.id,
            "gating",
            Some("exit=1"),
            Some("gate failed"),
            false,
        )
        .await
        .unwrap();
        assert!(has_active_merge_for_base(&db, "main").await.unwrap());

        reconcile_interrupted_merges(&db).await;

        let updated = get_merge_job(&db, job.id).await.unwrap().unwrap();
        assert_eq!(updated.status, "failed");
        assert!(updated.finished_at.is_some());
        assert_eq!(updated.gate_output, "exit=1");
        assert!(updated.error.contains("gate failed"));
        assert!(updated.error.contains("服务重启"));
        assert!(updated.error.contains("gating"));
        assert!(!has_active_merge_for_base(&db, "main").await.unwrap());
        assert_eq!(list_locks(&db, room.id).await.unwrap().len(), 1);

        let next = create_merge_job(&db, room.id, repo.id, &room.branch, "awaiting_approval")
            .await
            .unwrap();
        reconcile_interrupted_merges(&db).await;
        assert_eq!(
            get_merge_job(&db, job.id).await.unwrap().unwrap().error,
            updated.error
        );
        assert_eq!(
            get_merge_job(&db, next.id).await.unwrap().unwrap().status,
            "failed"
        );
    }
}
