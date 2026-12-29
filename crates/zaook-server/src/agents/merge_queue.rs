//! 合并队列：按目标分支全局串行；门禁 `bash scripts/check.sh` 通过才 `--no-ff` 合并，
//! 失败 `git reset --hard` 回滚并经 `notify.rs` 通知；支持人工审批与强隔离汇总。

use std::{path::PathBuf, sync::Arc};

use serde_json::json;
use tokio::sync::{Mutex, broadcast};

use crate::{
    agents::{
        model::{MergeJob, RoomEvent},
        store,
        worktree::{
            aggregate_isolated, current_branch, is_clean, isolated_branch_name,
            isolated_worktree_path, merge_into_main, reset_hard, run_gate, validate_repo_root,
        },
    },
    auth::now_unix,
    db::Db,
    error::AppError,
    notify::{self, Message, NotifyConfig},
};

const GATE_OUTPUT_LIMIT: usize = 32 * 1024;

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

    /// 入队：先汇总强隔离成员变更并确认房间 worktree 干净；按房间 `auto_merge` 决定是否自动执行。
    pub async fn enqueue(&self, room_id: i64) -> Result<MergeJob, AppError> {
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
        let room_cwd = PathBuf::from(&room.worktree_path);
        if !room_cwd.is_dir() {
            return Err(AppError::Validation("room worktree missing".into()));
        }
        let members = store::list_members(&self.db, room_id).await?;
        for member in members.iter().filter(|m| m.isolated_worktree.is_some()) {
            let iso_cwd = if let Some(iso) = member.isolated_worktree.clone() {
                PathBuf::from(iso)
            } else {
                isolated_worktree_path(&repo.worktree_root, room.id, member.id)
                    .map_err(AppError::from)?
            };
            if iso_cwd.is_dir() {
                let branch = isolated_branch_name(room.id, member.id);
                aggregate_isolated(
                    &repo_root,
                    &room_cwd,
                    &iso_cwd,
                    &branch,
                    &member.display_name,
                )
                .await
                .map_err(|e| AppError::Validation(format!("isolated aggregation failed: {e}")))?;
            }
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
            tokio::spawn(async move {
                q.process(job.id).await;
            });
        }
        Ok(job)
    }

    /// 执行门禁 → 合并 → 失败回滚与通知。
    pub async fn process(&self, job_id: i64) {
        let Ok(Some(job)) = store::get_merge_job(&self.db, job_id).await else {
            return;
        };
        if !matches!(job.status.as_str(), "queued" | "awaiting_approval") {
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

        let repo_root = PathBuf::from(&repo.root);
        let worktree = PathBuf::from(&room.worktree_path);
        let _ = store::update_merge_job(&self.db, job.id, "gating", None, None, false).await;
        self.broadcast(room.id, "merge", json!({"id": job.id, "status": "gating"}));

        let gate = run_gate(&worktree, &repo.gate_command).await;
        let gate_text = match &gate {
            Ok(out) => format!(
                "exit={}\n{}",
                out.code,
                crate::agents::orchestrator::truncate_utf8(&out.combined(), GATE_OUTPUT_LIMIT)
            ),
            Err(err) => format!("gate error: {err}"),
        };
        let gate_ok = matches!(&gate, Ok(out) if out.ok());
        let _ = store::update_merge_job(
            &self.db,
            job.id,
            if gate_ok { "merging" } else { "rolled_back" },
            Some(&gate_text),
            if gate_ok { None } else { Some("gate failed") },
            !gate_ok,
        )
        .await;

        if !gate_ok {
            let _ = reset_hard(&repo_root, "HEAD").await;
            self.finish_failed(room.id, job.id, &repo.name, "门禁失败", &gate_text)
                .await;
            return;
        }

        let msg = format!("merge: room {} ({})", room.name, room.branch);
        let merged = merge_into_main(&repo_root, &room.branch, &room.base_branch, &msg).await;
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
                let _ = reset_hard(&repo_root, "HEAD").await;
                self.finish_failed(
                    room.id,
                    job.id,
                    &repo.name,
                    "合并冲突/失败",
                    &err.to_string(),
                )
                .await;
            }
        }
    }

    async fn finish_failed(
        &self,
        room_id: i64,
        job_id: i64,
        repo_name: &str,
        reason: &str,
        detail: &str,
    ) {
        let job =
            store::update_merge_job(&self.db, job_id, "rolled_back", None, Some(detail), true)
                .await;
        if let Ok(job) = job {
            self.broadcast(
                room_id,
                "merge",
                serde_json::to_value(&job).unwrap_or(json!({})),
            );
        }
        let title = format!("Agent 合并回滚：{repo_name}");
        let body = format!(
            "队列 #{job_id} {reason}，已执行 git reset --hard 回滚。\n{}",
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
        let job = store::update_merge_job(&self.db, job_id, "queued", None, None, false).await?;
        self.broadcast(
            job.room_id,
            "merge",
            serde_json::to_value(&job).unwrap_or(json!({})),
        );
        let q = self.clone();
        tokio::spawn(async move {
            q.process(job_id).await;
        });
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
        if store::has_active_merge_for_base(&self.db, &room.base_branch).await? {
            return Err(AppError::api(
                axum::http::StatusCode::CONFLICT,
                "merge_in_progress",
                "another merge for this base branch is active",
            ));
        }
        let status = if room.auto_merge {
            "queued"
        } else {
            "awaiting_approval"
        };
        let job = store::update_merge_job(&self.db, job_id, status, None, None, false).await?;
        self.broadcast(
            job.room_id,
            "merge",
            serde_json::to_value(&job).unwrap_or(json!({})),
        );
        if status == "queued" {
            let q = self.clone();
            tokio::spawn(async move {
                q.process(job_id).await;
            });
        }
        Ok(job)
    }

    pub fn now() -> i64 {
        now_unix()
    }
}

/// 供测试验证状态迁移的纯判定。
pub fn can_transition(from: &str, to: &str) -> bool {
    match from {
        "queued" => matches!(to, "gating" | "failed"),
        "gating" => matches!(to, "merging" | "rolled_back"),
        "merging" => matches!(to, "merged" | "rolled_back"),
        "awaiting_approval" => matches!(to, "queued" | "failed"),
        "failed" | "rolled_back" => to == "queued",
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
