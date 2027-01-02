//! 合并队列：按目标分支全局串行；门禁 `bash scripts/check.sh` 通过才 `--no-ff` 合并，
//! 门禁失败不修改主仓库，合并冲突由 merge_into_main 中止并经 `notify.rs` 通知。

use std::sync::Arc;

use serde_json::json;
use tokio::sync::{Mutex, broadcast};

use crate::{
    agents::{
        AgentError,
        model::{AgentRepo, MergeJob, Room, RoomEvent, RoomMember},
        store,
        worktree::{
            aggregate_isolated, boundary_violations, clean_head, current_branch, head_commit,
            is_clean, isolated_branch_name, merge_into_main, parse_gate_command, run_bound_gate,
            run_gate, validate_repo_root, validate_worktree_path, verify_gate_script,
        },
    },
    auth::now_unix,
    db::Db,
    error::AppError,
    notify::{self, Message, NotifyConfig},
};

const GATE_OUTPUT_LIMIT: usize = 32 * 1024;

/// 绑定完整提交而非可移动分支或短 SHA。审批时不运行门禁，亦不把日志写入 Bot。
#[derive(serde::Serialize, PartialEq, Eq)]
pub(crate) struct MergeApproval {
    room: Room,
    job: MergeJob,
    attempt: i64,
    pub repo: AgentRepo,
    pub head: String,
    pub base: String,
}

impl MergeApproval {
    pub(crate) fn valid_gate(command: &str) -> bool {
        let Ok(parts) = parse_gate_command(command) else {
            return false;
        };
        if command.len() > 160 || command != parts.join(" ") {
            return false;
        }
        match parts[0].as_str() {
            "bash" => parts[1]
                .strip_prefix("scripts/")
                .and_then(|s| s.strip_suffix(".sh"))
                .is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                }),
            "cargo" => parts[2..].iter().all(|s| {
                matches!(
                    s.as_str(),
                    "--locked"
                        | "--workspace"
                        | "--all-targets"
                        | "--all-features"
                        | "--check"
                        | "--all"
                        | "--lib"
                        | "--offline"
                        | "--frozen"
                )
            }),
            _ => false,
        }
    }

    pub(crate) async fn load(db: &Db, room_id: i64, job_id: i64) -> Result<Self, AppError> {
        let invalid = || {
            AppError::Validation("指定房间没有该待审批合并任务，或门禁、工作树不符合要求".into())
        };
        let room = store::get_room(db, room_id)
            .await?
            .filter(|r| r.status == "active")
            .ok_or_else(invalid)?;
        let attempt = store::merge_attempt(db, job_id).await?;
        let job = store::get_merge_job(db, job_id)
            .await?
            .filter(|j| {
                j.room_id == room.id
                    && j.repo_id == room.repo_id
                    && j.branch == room.branch
                    && j.status == "awaiting_approval"
            })
            .ok_or_else(invalid)?;
        let repo = store::get_repo(db, room.repo_id)
            .await?
            .filter(|r| Self::valid_gate(&r.gate_command))
            .ok_or_else(invalid)?;
        let (head, base) = Self::heads(&repo, &room).await.map_err(|_| invalid())?;
        Ok(Self {
            room,
            job,
            attempt,
            repo,
            head,
            base,
        })
    }

    async fn heads(repo: &AgentRepo, room: &Room) -> Result<(String, String), AgentError> {
        let root = validate_repo_root(&repo.root)?;
        let cwd = validate_worktree_path(room.worktree_path.as_ref(), repo.worktree_root.as_ref())?;
        let head = clean_head(&cwd, &room.branch).await?;
        let base = clean_head(&root, &room.base_branch).await?;
        let source = super::worktree::run_git(
            &root,
            &[
                "--no-replace-objects",
                "rev-parse",
                "--verify",
                &format!("refs/heads/{}^{{commit}}", room.branch),
            ],
        )
        .await?;
        if !source.ok() || source.stdout.trim() != head {
            return Err(AgentError::Validation("源提交与登记仓库不一致".into()));
        }
        Ok((head, base))
    }

    async fn verify(&self, state: &crate::api::AppState) -> Result<(), AgentError> {
        let stale = || AgentError::Validation("审批后工作台开关、房间、仓库或提交已变化".into());
        let (head, base) = Self::heads(&self.repo, &self.room).await?;
        if head != self.head
            || base != self.base
            || !state.modules.is_enabled("agents")
            || !store::enabled(&state.db).await.map_err(|_| stale())?
            || store::get_room(&state.db, self.room.id)
                .await
                .map_err(|_| stale())?
                .as_ref()
                != Some(&self.room)
            || store::get_repo(&state.db, self.repo.id)
                .await
                .map_err(|_| stale())?
                .as_ref()
                != Some(&self.repo)
        {
            return Err(stale());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct MergeQueue {
    db: Db,
    hub: broadcast::Sender<RoomEvent>,
    branch_locks: Arc<Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>>,
}

impl MergeQueue {
    pub fn new(db: Db, hub: broadcast::Sender<RoomEvent>) -> Self {
        Self {
            db,
            hub,
            branch_locks: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    fn broadcast(&self, room_id: i64, kind: &str, data: serde_json::Value) {
        let _ = self.hub.send(RoomEvent {
            room_id,
            kind: kind.to_string(),
            data,
        });
    }

    async fn branch_lock(&self, base: &str) -> Arc<Mutex<()>> {
        let mut map = self.branch_locks.lock().await;
        map.entry(base.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub(super) async fn aggregate_member(
        &self,
        repo: &AgentRepo,
        room: &Room,
        member: &RoomMember,
    ) -> Result<(), AgentError> {
        let lock = self.branch_lock(&room.base_branch).await;
        let _guard = lock.lock().await;
        self.aggregate_locked(repo, room, member).await
    }

    async fn aggregate_locked(
        &self,
        repo: &AgentRepo,
        room: &Room,
        member: &RoomMember,
    ) -> Result<(), AgentError> {
        let Some(path) = &member.isolated_worktree else {
            return Ok(());
        };
        let root = validate_repo_root(&repo.root)?;
        let room_cwd =
            validate_worktree_path(room.worktree_path.as_ref(), repo.worktree_root.as_ref())?;
        let cwd = validate_worktree_path(path.as_ref(), repo.worktree_root.as_ref())?;
        let branch = isolated_branch_name(room.id, member.id);
        if current_branch(&room_cwd).await? != room.branch || current_branch(&cwd).await? != branch
        {
            return Err(AgentError::Validation("unexpected worktree branch".into()));
        }
        let locks = store::list_locks(&self.db, room.id)
            .await
            .map_err(|err| AgentError::Io(err.to_string()))?;
        let violations = boundary_violations(&cwd, &locks, member.id).await?;
        if !violations.is_empty() {
            return Err(AgentError::Validation(format!(
                "文件所有权越界：成员 {} 修改了未声明所有权的文件: {}",
                member.display_name,
                violations.join(", ")
            )));
        }
        if let Some(conflict) =
            aggregate_isolated(&root, &room_cwd, &cwd, &branch, &member.display_name).await?
        {
            return Err(AgentError::Validation(format!(
                "强隔离汇总冲突: {conflict}"
            )));
        }
        Ok(())
    }

    /// 入队：先汇总强隔离成员变更并确认房间 worktree 干净；按房间 `auto_merge` 决定是否自动执行。
    pub async fn enqueue(&self, room_id: i64) -> Result<MergeJob, AppError> {
        self.enqueue_inner(room_id, None).await
    }

    pub(crate) async fn enqueue_as(
        &self,
        state: &crate::api::AppState,
        actor: Option<i64>,
        room_id: i64,
    ) -> Result<MergeJob, AppError> {
        self.enqueue_inner(room_id, actor.map(|id| (id, state)))
            .await
    }

    async fn enqueue_inner(
        &self,
        room_id: i64,
        actor: Option<(i64, &crate::api::AppState)>,
    ) -> Result<MergeJob, AppError> {
        if !store::enabled(&self.db).await? {
            return Err(AppError::api(
                axum::http::StatusCode::CONFLICT,
                "agents_disabled",
                "multi-agent workbench is disabled",
            ));
        }
        let room = store::get_room(&self.db, room_id).await?.ok_or_else(|| {
            AppError::api(
                axum::http::StatusCode::NOT_FOUND,
                "room_not_found",
                "room not found",
            )
        })?;
        let repo = store::get_repo(&self.db, room.repo_id)
            .await?
            .ok_or_else(|| AppError::Internal("missing repo".into()))?;
        let repo_root = validate_repo_root(&repo.root).map_err(AppError::from)?;
        let lock = self.branch_lock(&room.base_branch).await;
        let _guard = lock.lock().await;
        if let Some((actor_id, state)) = actor
            && !store::actor_can(&state.db, actor_id, "agents.merge").await
        {
            return Err(AppError::forbidden(
                "tool_forbidden",
                "当前角色无权发起合并，或权限已撤销".into(),
            ));
        }
        if store::has_active_merge_for_base(&self.db, &room.base_branch).await? {
            return Err(AppError::api(
                axum::http::StatusCode::CONFLICT,
                "merge_in_progress",
                format!(
                    "a merge targeting `{}` is already in progress",
                    room.base_branch
                ),
            ));
        }
        let room_cwd =
            validate_worktree_path(room.worktree_path.as_ref(), repo.worktree_root.as_ref())?;
        if !room_cwd.is_dir() {
            return Err(AppError::Validation("room worktree missing".into()));
        }
        let members = store::list_members(&self.db, room_id).await?;
        for member in &members {
            self.aggregate_locked(&repo, &room, member).await?;
        }
        if !is_clean(&room_cwd).await.map_err(AppError::from)? {
            return Err(AppError::Validation(
                "room worktree has uncommitted changes; commit or clean before merging".into(),
            ));
        }
        let head = current_branch(&repo_root).await.map_err(AppError::from)?;
        if head != room.base_branch {
            return Err(AppError::Validation(format!(
                "main repo HEAD is `{head}`, expected `{}`",
                room.base_branch
            )));
        }
        let status = if room.auto_merge {
            "queued"
        } else {
            "awaiting_approval"
        };
        let job = store::create_merge_job(&self.db, room_id, repo.id, &room.branch, status).await?;
        self.broadcast(
            room_id,
            "merge",
            serde_json::to_value(&job).unwrap_or(json!({})),
        );
        let _ = store::insert_message(
            &self.db,
            room_id,
            None,
            "merge",
            &format!(
                "合并任务 #{} 已入队（门禁: {}，模式: {}）",
                job.id, repo.gate_command, status
            ),
            &[],
            None,
            None,
            false,
        )
        .await;
        if status == "queued" {
            let q = self.clone();
            match actor {
                Some((actor_id, state)) => {
                    let owned = (*state).clone();
                    tokio::spawn(async move {
                        q.process_actor(job.id, owned, actor_id).await;
                    });
                }
                None => {
                    tokio::spawn(async move {
                        q.process(job.id).await;
                    });
                }
            }
        }
        Ok(job)
    }

    /// 执行门禁 → 合并 → 失败回滚与通知。
    pub async fn process(&self, job_id: i64) {
        let Ok(Some(job)) = store::get_merge_job(&self.db, job_id).await else {
            return;
        };
        if job.status != "queued" {
            return;
        }
        let Ok(Some(room)) = store::get_room(&self.db, job.room_id).await else {
            return;
        };
        let Ok(Some(repo)) = store::get_repo(&self.db, job.repo_id).await else {
            return;
        };
        let lock = self.branch_lock(&room.base_branch).await;
        let _guard = lock.lock().await;

        self.process_locked(&job, &room, &repo, None, None).await;
    }

    async fn process_actor(&self, job_id: i64, state: crate::api::AppState, actor: i64) {
        let Ok(Some(job)) = store::get_merge_job(&self.db, job_id).await else {
            return;
        };
        if job.status != "queued" {
            return;
        }
        let Ok(Some(room)) = store::get_room(&self.db, job.room_id).await else {
            return;
        };
        let Ok(Some(repo)) = store::get_repo(&self.db, job.repo_id).await else {
            return;
        };
        let lock = self.branch_lock(&room.base_branch).await;
        let _guard = lock.lock().await;
        self.process_locked(&job, &room, &repo, None, Some((actor, &state)))
            .await;
    }

    /// 使用与 REST 相同的分支锁、状态迁移、门禁、回滚及通知。等待终态，避免将排队误报为合并成功。
    pub(crate) async fn approve_bound(
        &self,
        state: &crate::api::AppState,
        approval: MergeApproval,
        actor: Option<i64>,
    ) -> Result<MergeJob, AppError> {
        let lock = self.branch_lock(&approval.room.base_branch).await;
        let _guard = lock.lock().await;
        let stale = || AppError::Validation("审批目标已变化，请重新申请合并".into());
        if let Some(actor_id) = actor
            && !store::actor_can(&state.db, actor_id, "agents.merge").await
        {
            return Err(AppError::forbidden(
                "tool_forbidden",
                "当前角色无权批准合并，或权限已撤销".into(),
            ));
        }
        approval.verify(state).await.map_err(|_| stale())?;
        if store::get_merge_job(&self.db, approval.job.id)
            .await?
            .as_ref()
            != Some(&approval.job)
        {
            return Err(stale());
        }
        let queued = self
            .queue_approved(approval.job.id, Some(approval.attempt), actor)
            .await?;
        self.process_locked(
            &queued,
            &approval.room,
            &approval.repo,
            Some((state, &approval)),
            actor.map(|id| (id, state)),
        )
        .await;
        store::get_merge_job(&self.db, queued.id)
            .await?
            .ok_or_else(stale)
    }

    async fn process_locked(
        &self,
        job: &MergeJob,
        room: &Room,
        repo: &AgentRepo,
        approval: Option<(&crate::api::AppState, &MergeApproval)>,
        actor: Option<(i64, &crate::api::AppState)>,
    ) {
        if let Some((actor_id, state)) = actor
            && !store::actor_can(&state.db, actor_id, "agents.merge").await
        {
            let detail = "审批者权限已撤销，合并已拒绝";
            if let Ok(failed) =
                store::update_merge_job(&self.db, job.id, "failed", None, Some(detail), true).await
            {
                self.broadcast(
                    room.id,
                    "merge",
                    serde_json::to_value(&failed).unwrap_or(json!({})),
                );
            }
            return;
        }
        if let Err(err) =
            store::update_merge_job(&self.db, job.id, "gating", None, None, false).await
        {
            tracing::warn!(job_id = job.id, code = err.code(), "merge claim failed");
            return;
        }
        self.broadcast(room.id, "merge", json!({"id": job.id, "status": "gating"}));

        let gate = async {
            let root = validate_repo_root(&repo.root)?;
            let cwd =
                validate_worktree_path(room.worktree_path.as_ref(), repo.worktree_root.as_ref())?;
            if current_branch(&cwd).await? != room.branch || !is_clean(&cwd).await? {
                return Err(AgentError::Validation(
                    "room branch changed or dirty".into(),
                ));
            }
            let head = head_commit(&cwd).await?;
            let (out, base, source) = if let Some((state, bound)) = approval {
                if head != bound.head {
                    return Err(AgentError::Validation("审批提交已变化".into()));
                }
                if let Some((actor_id, actor_state)) = actor
                    && !store::actor_can(&actor_state.db, actor_id, "agents.merge").await
                {
                    return Err(AgentError::Validation("审批者权限已撤销".into()));
                }
                bound.verify(state).await?;
                let out = run_bound_gate(
                    &root,
                    repo.worktree_root.as_ref(),
                    &bound.head,
                    &repo.gate_command,
                    state,
                )
                .await?;
                (out, bound.base.clone(), bound.head.clone())
            } else {
                if let Some((actor_id, actor_state)) = actor
                    && !store::actor_can(&actor_state.db, actor_id, "agents.merge").await
                {
                    return Err(AgentError::Validation("审批者权限已撤销".into()));
                }
                verify_gate_script(&cwd, &head, &repo.gate_command).await?;
                if current_branch(&root).await? != room.base_branch {
                    return Err(AgentError::Validation(
                        "main repo branch changed before gate".into(),
                    ));
                }
                let base = head_commit(&root).await?;
                let out = run_gate(&cwd, &repo.gate_command).await?;
                (out, base, head.clone())
            };
            if out.ok()
                && (head_commit(&cwd).await? != head
                    || current_branch(&cwd).await? != room.branch
                    || !is_clean(&cwd).await?)
            {
                return Err(AgentError::Validation("room changed during gate".into()));
            }
            if out.ok() && approval.is_none() {
                verify_gate_script(&cwd, &head, &repo.gate_command).await?;
                if current_branch(&root).await? != room.base_branch
                    || head_commit(&root).await? != base
                {
                    return Err(AgentError::Validation("目标分支提交已变化".into()));
                }
            }
            Ok((root, out, base, source))
        }
        .await;
        let gate_text = match &gate {
            Ok((_, out, _, _)) => format!(
                "exit={}\n{}",
                out.code,
                crate::agents::orchestrator::truncate_utf8(&out.combined(), GATE_OUTPUT_LIMIT)
            ),
            Err(err) => format!("gate error: {err}"),
        };
        let (repo_root, base, source) = match gate {
            Ok((root, out, base, source)) if out.ok() => (root, base, source),
            _ => {
                self.finish_failed(job, &repo.name, "门禁失败", &gate_text, &gate_text)
                    .await;
                return;
            }
        };
        if let Err(err) =
            store::update_merge_job(&self.db, job.id, "merging", Some(&gate_text), None, false)
                .await
        {
            tracing::error!(job_id = job.id, code = err.code(), "cannot persist merge gate result");
            return;
        }
        self.broadcast(room.id, "merge", json!({"id": job.id, "status": "merging"}));
        let msg = format!("merge: room {} ({})", room.name, room.branch);
        let merged = async {
            if let Some((actor_id, actor_state)) = actor
                && !store::actor_can(&actor_state.db, actor_id, "agents.merge").await
            {
                return Err(AgentError::Validation("审批者权限已撤销".into()));
            }
            if let Some((state, bound)) = approval {
                bound.verify(state).await?;
                merge_into_main(
                    &repo_root,
                    &bound.head,
                    &room.base_branch,
                    &msg,
                    Some(&bound.base),
                )
                .await
            } else {
                if current_branch(&repo_root).await? != room.base_branch
                    || head_commit(&repo_root).await? != base
                {
                    return Err(AgentError::Validation("目标分支提交已变化".into()));
                }
                merge_into_main(&repo_root, &source, &room.base_branch, &msg, Some(&base)).await
            }
        }
        .await;
        match merged {
            Ok(()) => {
                let done = store::update_merge_job(
                    &self.db,
                    job.id,
                    "merged",
                    Some(&gate_text),
                    None,
                    true,
                )
                .await;
                if let Ok(done) = done {
                    self.broadcast(
                        room.id,
                        "merge",
                        serde_json::to_value(&done).unwrap_or(json!({})),
                    );
                    let _ = store::insert_message(
                        &self.db,
                        room.id,
                        None,
                        "merge",
                        &format!(
                            "门禁通过，{} 已合并到 {}（queue #{}）",
                            room.branch, room.base_branch, job.id
                        ),
                        &[],
                        None,
                        None,
                        false,
                    )
                    .await;
                }
            }
            Err(err) => {
                self.finish_failed(
                    job,
                    &repo.name,
                    "合并冲突/失败",
                    &gate_text,
                    &err.to_string(),
                )
                .await;
            }
        }
    }

    async fn finish_failed(
        &self,
        job: &MergeJob,
        repo_name: &str,
        reason: &str,
        gate_text: &str,
        detail: &str,
    ) {
        let job_id = job.id;
        let room_id = job.room_id;
        let result = store::update_merge_job(
            &self.db,
            job_id,
            "rolled_back",
            Some(gate_text),
            Some(detail),
            true,
        )
        .await;
        match result {
            Ok(done) => self.broadcast(room_id, "merge", json!(done)),
            Err(err) => {
                tracing::error!(job_id, code = err.code(), "cannot persist merge failure");
                return;
            }
        }
        let title = format!("Agent 合并回滚：{repo_name}");
        let body = format!(
            "队列 #{job_id} {reason}，未合并到目标分支。\n{}",
            crate::agents::orchestrator::truncate_utf8(detail, 1200)
        );
        let _ = store::insert_message(
            &self.db,
            room_id,
            None,
            "merge",
            &format!("{title}\n{body}"),
            &[],
            None,
            None,
            false,
        )
        .await;
        self.notify(&title, &body).await;
    }

    /// 复用 notify.rs 的多通道推送。
    pub async fn notify(&self, title: &str, body: &str) {
        let config = NotifyConfig::load(&self.db).await;
        let channels: Vec<notify::Channel> = config
            .channels
            .iter()
            .filter(|c| c.enabled)
            .cloned()
            .collect();
        for channel in channels {
            let msg = Message {
                title: title.to_string(),
                body: body.to_string(),
            };
            let _ = tokio::task::spawn_blocking(move || {
                notify::deliver(&channel, "agent.merge_rolled_back", &msg, None)
            })
            .await;
        }
    }

    pub async fn approve(&self, job_id: i64) -> Result<MergeJob, AppError> {
        self.approve_inner(job_id, None).await
    }

    pub(crate) async fn approve_as(
        &self,
        state: &crate::api::AppState,
        actor: Option<i64>,
        job_id: i64,
    ) -> Result<MergeJob, AppError> {
        self.approve_inner(job_id, actor.map(|id| (id, state)))
            .await
    }

    async fn approve_inner(
        &self,
        job_id: i64,
        actor: Option<(i64, &crate::api::AppState)>,
    ) -> Result<MergeJob, AppError> {
        let job = store::get_merge_job(&self.db, job_id)
            .await?
            .ok_or_else(|| {
                AppError::api(
                    axum::http::StatusCode::NOT_FOUND,
                    "merge_not_found",
                    "job not found",
                )
            })?;
        if job.status != "awaiting_approval" {
            return Err(AppError::Validation(format!(
                "job status is `{}`, cannot approve",
                job.status
            )));
        }
        if let Some((actor_id, state)) = actor
            && !store::actor_can(&state.db, actor_id, "agents.merge").await
        {
            return Err(AppError::forbidden(
                "tool_forbidden",
                "当前角色无权批准合并，或权限已撤销".into(),
            ));
        }
        let job = self
            .queue_approved(job_id, None, actor.map(|(id, _)| id))
            .await?;
        let q = self.clone();
        match actor {
            Some((actor_id, state)) => {
                let owned = (*state).clone();
                tokio::spawn(async move {
                    q.process_actor(job_id, owned, actor_id).await;
                });
            }
            None => {
                tokio::spawn(async move {
                    q.process(job_id).await;
                });
            }
        }
        Ok(job)
    }

    async fn queue_approved(
        &self,
        job_id: i64,
        attempt: Option<i64>,
        actor: Option<i64>,
    ) -> Result<MergeJob, AppError> {
        let job = store::transition_merge_job(
            &self.db,
            job_id,
            store::MergeGuard {
                from: "awaiting_approval",
                attempt,
                actor,
            },
            "queued",
        )
        .await?;
        self.broadcast(
            job.room_id,
            "merge",
            serde_json::to_value(&job).unwrap_or(json!({})),
        );
        Ok(job)
    }

    pub async fn reject(&self, job_id: i64, reason: &str) -> Result<MergeJob, AppError> {
        let job = store::get_merge_job(&self.db, job_id)
            .await?
            .ok_or_else(|| {
                AppError::api(
                    axum::http::StatusCode::NOT_FOUND,
                    "merge_not_found",
                    "job not found",
                )
            })?;
        if !matches!(job.status.as_str(), "awaiting_approval" | "queued") {
            return Err(AppError::Validation(format!(
                "job status is `{}`",
                job.status
            )));
        }
        let err = format!(
            "rejected: {}",
            crate::agents::orchestrator::truncate_utf8(reason, 400)
        );
        let job =
            store::update_merge_job(&self.db, job_id, "failed", None, Some(&err), true).await?;
        self.broadcast(
            job.room_id,
            "merge",
            serde_json::to_value(&job).unwrap_or(json!({})),
        );
        Ok(job)
    }

    pub async fn retry(&self, job_id: i64) -> Result<MergeJob, AppError> {
        self.retry_inner(job_id, None).await
    }

    pub(crate) async fn retry_as(
        &self,
        state: &crate::api::AppState,
        actor: Option<i64>,
        job_id: i64,
    ) -> Result<MergeJob, AppError> {
        self.retry_inner(job_id, actor.map(|id| (id, state))).await
    }

    async fn retry_inner(
        &self,
        job_id: i64,
        actor: Option<(i64, &crate::api::AppState)>,
    ) -> Result<MergeJob, AppError> {
        let job = store::get_merge_job(&self.db, job_id)
            .await?
            .ok_or_else(|| {
                AppError::api(
                    axum::http::StatusCode::NOT_FOUND,
                    "merge_not_found",
                    "job not found",
                )
            })?;
        if !matches!(job.status.as_str(), "failed" | "rolled_back") {
            return Err(AppError::Validation(format!(
                "job status is `{}`",
                job.status
            )));
        }
        let room = store::get_room(&self.db, job.room_id)
            .await?
            .ok_or_else(|| AppError::Internal("missing room".into()))?;
        let lock = self.branch_lock(&room.base_branch).await;
        let _guard = lock.lock().await;
        if let Some((actor_id, state)) = actor
            && !store::actor_can(&state.db, actor_id, "agents.merge").await
        {
            return Err(AppError::forbidden(
                "tool_forbidden",
                "当前角色无权重试合并，或权限已撤销".into(),
            ));
        }
        let status = if room.auto_merge {
            "queued"
        } else {
            "awaiting_approval"
        };
        let from = if job.status == "failed" {
            "failed"
        } else {
            "rolled_back"
        };
        let job = store::transition_merge_job(
            &self.db,
            job_id,
            store::MergeGuard {
                from,
                attempt: None,
                actor: actor.map(|(id, _)| id),
            },
            status,
        )
        .await?;
        self.broadcast(
            job.room_id,
            "merge",
            serde_json::to_value(&job).unwrap_or(json!({})),
        );
        if status == "queued" {
            let q = self.clone();
            match actor {
                Some((actor_id, state)) => {
                    let owned = (*state).clone();
                    tokio::spawn(async move {
                        q.process_actor(job_id, owned, actor_id).await;
                    });
                }
                None => {
                    tokio::spawn(async move {
                        q.process(job_id).await;
                    });
                }
            }
        }
        Ok(job)
    }

    pub fn now() -> i64 {
        now_unix()
    }
}

/// 合并任务允许的状态迁移。
pub fn can_transition(from: &str, to: &str) -> bool {
    match from {
        "queued" => matches!(to, "gating" | "failed"),
        "gating" => matches!(to, "merging" | "rolled_back"),
        "merging" => matches!(to, "merged" | "rolled_back"),
        "awaiting_approval" => matches!(to, "queued" | "failed"),
        "failed" | "rolled_back" => matches!(to, "queued" | "awaiting_approval"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_state_transitions() {
        assert!(can_transition("queued", "gating"));
        assert!(can_transition("gating", "rolled_back"));
        assert!(can_transition("merging", "merged"));
        assert!(can_transition("awaiting_approval", "queued"));
        assert!(can_transition("rolled_back", "queued"));
        assert!(!can_transition("merged", "queued"));
        assert!(!can_transition("gating", "merged"));
    }

    #[tokio::test]
    async fn per_branch_lock_serializes() {
        let db = crate::agents::store::temp_db("merge-lock");
        let (hub, _) = broadcast::channel(8);
        let queue = MergeQueue::new(db, hub);
        let a = queue.branch_lock("main").await;
        let b = queue.branch_lock("main").await;
        assert!(Arc::ptr_eq(&a, &b));
        let c = queue.branch_lock("develop").await;
        assert!(!Arc::ptr_eq(&a, &c));
    }
}
