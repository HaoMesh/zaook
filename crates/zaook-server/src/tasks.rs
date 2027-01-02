//! 后台任务中心：统一记录长耗时任务的运行状态，供前端轮询展示。

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use rusqlite::params;
use serde::Serialize;
use tokio::runtime::Handle;

use crate::{db::Db, error::AppError};

/// 已完成任务最多保留的条数，超出后淘汰最早完成的一条。
pub const MAX_FINISHED_TASKS: usize = 100;

/// 随首次持久化惰性创建，不纳入 `db.rs` 的 SCHEMA 快照。
const BACKGROUND_TASKS_TABLE: &str = "CREATE TABLE IF NOT EXISTS background_tasks (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    target TEXT NOT NULL,
    status TEXT NOT NULL,
    progress INTEGER,
    detail TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    ref_id TEXT
)";

const INTERRUPTED_DETAIL: &str =
    "服务重启导致任务结果未知，已标记为中断；请操作者核对后决定是否重试";

#[derive(Debug, Clone, Serialize)]
pub struct TaskItem {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub target: String,
    pub status: String,
    pub progress: Option<u8>,
    pub detail: String,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub cancellable: bool,
    pub ref_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskList {
    pub items: Vec<TaskItem>,
    pub running: usize,
    pub total: usize,
}

/// 新任务的句柄，调用方用 id 更新进度或结束任务。
/// 最后一个句柄提前释放时，尚未结束的任务会被标记为失败。
#[derive(Debug, Clone)]
pub struct TaskHandle {
    pub id: String,
    _lifetime: Arc<TaskLifetime>,
}

#[derive(Debug)]
struct TaskLifetime {
    registry: Weak<Mutex<TaskState>>,
    seq: u64,
    finished: AtomicBool,
}

impl Drop for TaskLifetime {
    fn drop(&mut self) {
        if !self.finished.load(Ordering::Relaxed)
            && let Some(registry) = self.registry.upgrade()
        {
            let detail = rust_i18n::t!("tasks.failed").to_string();
            finish_task(&registry, self.seq, "failed".into(), detail);
        }
    }
}

#[derive(Clone, Default)]
pub struct TaskManager {
    inner: Arc<Mutex<TaskState>>,
}

#[derive(Clone, Default)]
struct TaskPersistence {
    db: Option<Db>,
    queue: Arc<Mutex<Option<VecDeque<TaskWrite>>>>,
}

#[derive(Default)]
struct TaskState {
    seq: u64,
    last_started_at_ms: u64,
    running: HashMap<u64, TaskRecord>,
    finished: VecDeque<Arc<TaskItem>>,
    persistence: TaskPersistence,
}

struct TaskRecord {
    item: Arc<TaskItem>,
    started: Instant,
    lifetime: Weak<TaskLifetime>,
}

enum TaskWrite {
    Upsert(Arc<TaskItem>, Option<Arc<TaskItem>>),
    Delete(Vec<String>),
}

impl TaskManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 可选绑定数据库；未绑定时所有持久化写入直接跳过。
    pub fn attach_db(&self, db: crate::db::Db) {
        lock(&self.inner).persistence.db = Some(db);
    }

    /// 重启对账：把上次进程遗留的运行中任务标记为 interrupted，
    /// 保留目标、时间与进度，不自动重试任何写操作。
    pub async fn recover_on_startup(&self) {
        let Some(db) = lock(&self.inner).persistence.db.clone() else {
            return;
        };
        let (recovered, seq, last_started, recovered_at) = match db
            .with_conn(|c| {
                c.execute_batch(BACKGROUND_TASKS_TABLE)?;
                let tx =
                    rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
                let (seq, last_started) = {
                    let mut stmt = tx.prepare("SELECT id, started_at_ms FROM background_tasks")?;
                    let mut rows = stmt.query([])?;
                    let (mut seq, mut last_started) = (0, 0);
                    while let Some(row) = rows.next()? {
                        if let Some(current) = task_seq(&row.get::<_, String>(0)?) {
                            seq = seq.max(current);
                        }
                        last_started = last_started.max(row.get::<_, i64>(1)?);
                    }
                    (seq, last_started as u64)
                };
                let interrupted_at_ms = now_ms() as i64;
                tx.execute(
                    "UPDATE background_tasks SET status = 'interrupted',
                         detail = CASE WHEN detail = '' THEN ?1 ELSE ?1 || '（重启前：' || detail || '）' END,
                         finished_at_ms = MAX(?2, started_at_ms)
                     WHERE status = 'running'",
                    params![INTERRUPTED_DETAIL, interrupted_at_ms],
                )?;
                tx.execute(
                    "DELETE FROM background_tasks WHERE id IN (
                         SELECT id FROM background_tasks
                         ORDER BY COALESCE(finished_at_ms, ?1) DESC, started_at_ms DESC, id DESC
                         LIMIT -1 OFFSET ?2
                     )",
                    params![interrupted_at_ms, MAX_FINISHED_TASKS as i64],
                )?;
                let mut stmt = tx.prepare(
                    "SELECT id, kind, title, target, status, progress, detail, started_at_ms, finished_at_ms, ref_id
                     FROM background_tasks ORDER BY COALESCE(finished_at_ms, ?1), started_at_ms, id",
                )?;
                let rows = stmt
                    .query_map([interrupted_at_ms], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<i64>>(5)?.map(|v| v.clamp(0, 100) as u8),
                            r.get::<_, String>(6)?,
                            r.get::<_, i64>(7)?,
                            r.get::<_, Option<i64>>(8)?,
                            r.get::<_, Option<String>>(9)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                tx.commit()?;
                Ok((rows, seq, last_started, interrupted_at_ms))
            })
            .await
        {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(code = err.code(), "background task recovery failed");
                return;
            }
        };

        let mut state = lock(&self.inner);
        state.seq = state.seq.max(seq);
        state.last_started_at_ms = state.last_started_at_ms.max(last_started);
        for (
            id,
            kind,
            title,
            target,
            status,
            progress,
            detail,
            started_at_ms,
            finished_at_ms,
            ref_id,
        ) in recovered
        {
            let started_at_ms = started_at_ms.max(0) as u64;
            let finished_at_ms =
                (finished_at_ms.unwrap_or(recovered_at).max(0) as u64).max(started_at_ms);
            if state.running.values().any(|r| r.item.id == id)
                || state.finished.iter().any(|item| item.id == id)
            {
                continue;
            }
            let item = Arc::new(TaskItem {
                id,
                kind,
                title,
                target,
                status,
                progress,
                detail,
                started_at_ms,
                finished_at_ms: Some(finished_at_ms),
                elapsed_ms: finished_at_ms - started_at_ms,
                cancellable: false,
                ref_id,
            });
            if state.finished.len() == MAX_FINISHED_TASKS {
                state.finished.pop_front();
            }
            state.finished.push_back(item);
        }
    }

    pub fn start(
        &self,
        kind: &str,
        title: impl Into<String>,
        target: impl Into<String>,
    ) -> TaskHandle {
        let kind = kind.to_owned();
        let title = title.into();
        let target = target.into();
        let status = "running".to_owned();
        let started = Instant::now();
        let started_at_ms = now_ms();

        let (worker, handle) = {
            let mut state = lock(&self.inner);
            state.seq += 1;
            let seq = state.seq;
            let id = format!("task-{seq}");
            let started_at_ms = started_at_ms.max(state.last_started_at_ms.saturating_add(1));
            state.last_started_at_ms = started_at_ms;
            let lifetime = Arc::new(TaskLifetime {
                registry: Arc::downgrade(&self.inner),
                seq,
                finished: AtomicBool::new(false),
            });
            let item = Arc::new(TaskItem {
                id: id.clone(),
                kind,
                title,
                target,
                status,
                progress: None,
                detail: String::new(),
                started_at_ms,
                finished_at_ms: None,
                elapsed_ms: 0,
                cancellable: false,
                ref_id: None,
            });
            state.running.insert(
                seq,
                TaskRecord {
                    item: Arc::clone(&item),
                    started,
                    lifetime: Arc::downgrade(&lifetime),
                },
            );
            (
                enqueue(&state.persistence, TaskWrite::Upsert(item, None)),
                TaskHandle {
                    id,
                    _lifetime: lifetime,
                },
            )
        };
        persist(worker);
        handle
    }

    pub fn update_progress(&self, id: &str, progress: Option<u8>, detail: impl Into<String>) {
        let Some(seq) = task_seq(id) else {
            return;
        };
        let progress = progress.map(|value| value.min(100));
        let detail = detail.into();
        let worker = {
            let mut state = lock(&self.inner);
            let Some(record) = state.running.get_mut(&seq) else {
                return;
            };
            let item = Arc::make_mut(&mut record.item);
            item.progress = progress;
            item.detail = detail;
            let item = Arc::clone(&record.item);
            enqueue(&state.persistence, TaskWrite::Upsert(item, None))
        };
        persist(worker);
    }

    pub fn succeed(&self, id: &str, detail: impl Into<String>) {
        if let Some(seq) = task_seq(id) {
            finish_task(&self.inner, seq, "done".into(), detail.into());
        }
    }

    pub fn fail(&self, id: &str, detail: impl Into<String>) {
        if let Some(seq) = task_seq(id) {
            finish_task(&self.inner, seq, "failed".into(), detail.into());
        }
    }

    pub fn list(&self) -> Vec<TaskItem> {
        let snapshots = {
            let state = lock(&self.inner);
            let mut snapshots = Vec::with_capacity(state.running.len() + state.finished.len());
            snapshots.extend(
                state
                    .running
                    .values()
                    .map(|record| (Arc::clone(&record.item), Some(record.started))),
            );
            snapshots.extend(state.finished.iter().map(|item| (Arc::clone(item), None)));
            snapshots
        };
        let now = Instant::now();
        let mut items: Vec<_> = snapshots
            .into_iter()
            .map(|(item, started)| {
                let mut item = Arc::unwrap_or_clone(item);
                if let Some(started) = started {
                    item.elapsed_ms = now.duration_since(started).as_millis() as u64;
                }
                item
            })
            .collect();
        sort_items(&mut items);
        items
    }

    pub fn clear_finished(&self) -> usize {
        let (worker, count) = {
            let mut state = lock(&self.inner);
            let count = state.finished.len();
            if count == 0 {
                return 0;
            }
            let finished = std::mem::take(&mut state.finished);
            let worker = if state.persistence.db.is_some() {
                let ids = finished
                    .into_iter()
                    .map(|item| match Arc::try_unwrap(item) {
                        Ok(item) => item.id,
                        Err(item) => item.id.clone(),
                    })
                    .collect();
                enqueue(&state.persistence, TaskWrite::Delete(ids))
            } else {
                None
            };
            (worker, count)
        };
        persist(worker);
        count
    }

    /// 是否仍存在该 id 的任务（运行中或已结束）。
    pub fn contains(&self, id: &str) -> bool {
        let Some(seq) = task_seq(id) else {
            return false;
        };
        let state = lock(&self.inner);
        state.running.contains_key(&seq) || state.finished.iter().any(|item| item.id == id)
    }
}

fn task_seq(id: &str) -> Option<u64> {
    let digits = id.strip_prefix("task-")?;
    if digits.starts_with(['+', '0']) {
        return None;
    }
    digits.parse().ok()
}

fn finish_task(registry: &Mutex<TaskState>, seq: u64, status: String, detail: String) {
    let worker = {
        let mut state = lock(registry);
        let Some(mut record) = state.running.remove(&seq) else {
            return;
        };
        if let Some(lifetime) = record.lifetime.upgrade() {
            lifetime.finished.store(true, Ordering::Relaxed);
        }

        let item = Arc::make_mut(&mut record.item);
        if status == "done" {
            item.progress = Some(100);
        }
        item.status = status;
        item.detail = detail;
        item.finished_at_ms = Some(now_ms().max(item.started_at_ms));
        item.elapsed_ms = record.started.elapsed().as_millis() as u64;
        let evicted = if state.finished.len() == MAX_FINISHED_TASKS {
            state.finished.pop_front()
        } else {
            None
        };
        state.finished.push_back(record.item.clone());
        enqueue(&state.persistence, TaskWrite::Upsert(record.item, evicted))
    };
    persist(worker);
}

// Enqueue while holding the registry lock so database writes follow state transitions.
fn enqueue(persistence: &TaskPersistence, write: TaskWrite) -> Option<TaskPersistence> {
    persistence.db.as_ref()?;
    let mut queue = lock(&persistence.queue);
    if let Some(pending) = queue.as_mut() {
        if let (Some(TaskWrite::Upsert(previous, None)), TaskWrite::Upsert(item, _)) =
            (pending.back(), &write)
            && previous.id == item.id
        {
            pending.pop_back();
        }
        pending.push_back(write);
        return None;
    }
    *queue = Some(VecDeque::from([write]));
    Some(persistence.clone())
}

/// 数据库写入失败只记警告，内存中的任务状态始终保持一致。
fn persist(worker: Option<TaskPersistence>) {
    let Some(TaskPersistence {
        db: Some(db),
        queue,
    }) = worker
    else {
        return;
    };
    let worker_queue = Arc::clone(&queue);
    let fut = async move {
        loop {
            let write = {
                let mut pending = lock(&worker_queue);
                let Some(write) = pending.as_mut().and_then(VecDeque::pop_front) else {
                    *pending = None;
                    return;
                };
                write
            };
            persist_write(&db, write).await;
        }
    };
    if let Ok(handle) = Handle::try_current() {
        handle.spawn(fut);
    } else if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        runtime.block_on(fut);
    } else {
        *lock(&queue) = None;
        tracing::warn!("background task persistence runtime unavailable");
    }
}

async fn persist_write(db: &Db, write: TaskWrite) {
    let result = db
        .with_conn(move |c| {
            c.execute_batch(BACKGROUND_TASKS_TABLE)?;
            let tx = c.unchecked_transaction()?;
            match write {
                TaskWrite::Upsert(item, evicted) => {
                    tx.execute(
                        "INSERT INTO background_tasks
                         (id, kind, title, target, status, progress, detail, started_at_ms, finished_at_ms, ref_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                         ON CONFLICT(id) DO UPDATE SET
                           status = excluded.status,
                           progress = excluded.progress,
                           detail = excluded.detail,
                           finished_at_ms = excluded.finished_at_ms",
                        params![
                            item.id,
                            item.kind,
                            item.title,
                            item.target,
                            item.status,
                            item.progress.map(i64::from),
                            item.detail,
                            item.started_at_ms as i64,
                            item.finished_at_ms.map(|ms| ms as i64),
                            item.ref_id,
                        ],
                    )?;
                    if let Some(evicted) = evicted {
                        tx.execute("DELETE FROM background_tasks WHERE id = ?1", [evicted.id.as_str()])?;
                    }
                }
                TaskWrite::Delete(ids) => {
                    for id in ids {
                        tx.execute("DELETE FROM background_tasks WHERE id = ?1", [id])?;
                    }
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await;
    if let Err(err) = result {
        tracing::warn!(code = err.code(), "background task persistence failed");
    }
}

/// 运行中的任务排在最前，同类任务按开始时间倒序。
pub fn sort_items(items: &mut [TaskItem]) {
    items.sort_by(|left, right| {
        let left_running = left.status == "running";
        let right_running = right.status == "running";
        right_running
            .cmp(&left_running)
            .then_with(|| right.started_at_ms.cmp(&left.started_at_ms))
    });
}

/// 失败任务对外展示的简短说明，内部错误只保留通用文案。
pub fn failure_text(error: &AppError) -> String {
    match error {
        AppError::Api { message, .. } => message.clone(),
        _ => rust_i18n::t!("tasks.failed").to_string(),
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_marks_tasks_done_or_failed() {
        let manager = TaskManager::new();
        let done = manager.start("backup", "创建系统备份", "/tmp/zaook.db");
        let failed = manager.start("file_upload", "文件上传", "/tmp/a.bin");
        manager.update_progress(&done.id, Some(40), "正在写入");
        manager.succeed(&done.id, "备份完成");
        manager.fail(&failed.id, "上传失败");

        let items = manager.list();
        assert_eq!(items.len(), 2);
        let done = items.iter().find(|item| item.id == done.id).unwrap();
        assert_eq!(done.status, "done");
        assert_eq!(done.detail, "备份完成");
        assert_eq!(done.progress, Some(100));
        assert!(done.finished_at_ms.is_some());
        assert!(!done.cancellable);
        let failed = items.iter().find(|item| item.id == failed.id).unwrap();
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.detail, "上传失败");
        assert!(failed.finished_at_ms.is_some());
        assert_eq!(failed.progress, None);

        // 已结束任务再次结束时忽略，不会产生重复条目。
        manager.succeed(&done.id, "重复");
        assert_eq!(manager.list().len(), 2);
    }

    #[tokio::test]
    async fn aborting_task_owner_cleans_up_only_after_the_last_handle() {
        let manager = TaskManager::new();
        let task = manager.start("file_upload", "upload", "/tmp/file");
        manager.update_progress(&task.id, Some(20), "writing");

        let id = task.id.clone();
        let lease = task.clone();
        let (ready, started) = tokio::sync::oneshot::channel();
        let owner = tokio::spawn(async move {
            let _lease = lease;
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        started.await.unwrap();
        drop(task);
        assert_eq!(manager.list()[0].status, "running");

        owner.abort();
        assert!(owner.await.unwrap_err().is_cancelled());
        manager.succeed(&id, "late result");
        let items = manager.list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, id);
        assert_eq!(items[0].status, "failed");
        assert_eq!(items[0].progress, Some(20));
        assert!(items[0].finished_at_ms.is_some());
        assert_eq!(manager.clear_finished(), 1);
        assert!(!manager.contains(&id));
    }

    #[test]
    fn last_handle_drop_completion_and_clear_do_not_resurrect_tasks() {
        let manager = TaskManager::new();
        let task = manager.start("backup", "backup", "/tmp/db");
        let id = task.id.clone();
        let ready = std::sync::Barrier::new(3);
        let cleared = std::thread::scope(|scope| {
            let ready_ref = &ready;
            scope.spawn(move || {
                ready_ref.wait();
                drop(task);
            });
            scope.spawn(|| {
                ready.wait();
                manager.succeed(&id, "done");
            });
            ready.wait();
            manager.clear_finished()
        });

        let items = manager.list();
        assert_eq!(cleared + items.len(), 1);
        if let [item] = items.as_slice() {
            assert_eq!(item.id, id);
            assert!(matches!(item.status.as_str(), "done" | "failed"));
        }
        manager.clear_finished();
        manager.fail(&id, "late error");
        assert!(!manager.contains(&id));
    }

    #[test]
    fn slow_progress_formatting_does_not_block_completion() {
        use std::{sync::mpsc, time::Duration};

        struct Detail {
            entered: mpsc::Sender<()>,
            release: mpsc::Receiver<()>,
        }
        impl From<Detail> for String {
            fn from(detail: Detail) -> Self {
                detail.entered.send(()).unwrap();
                detail.release.recv_timeout(Duration::from_secs(2)).unwrap();
                "late progress".into()
            }
        }

        let manager = TaskManager::new();
        let task = manager.start("backup", "backup", "/tmp/db");
        let (entered, formatting) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let (completed, finished) = mpsc::channel();
        std::thread::scope(|scope| {
            let manager_ref = &manager;
            let id = task.id.as_str();
            scope.spawn(move || {
                manager_ref.update_progress(id, Some(30), Detail { entered, release })
            });
            formatting.recv_timeout(Duration::from_secs(1)).unwrap();
            scope.spawn(move || {
                manager_ref.succeed(id, "complete");
                completed.send(()).unwrap();
            });
            let result = finished.recv_timeout(Duration::from_secs(1));
            resume.send(()).unwrap();
            result.expect("completion must not wait for formatting");
        });
        let items = manager.list();
        assert_eq!(items[0].detail, "complete");
        assert_eq!(items[0].progress, Some(100));
    }

    #[test]
    fn task_ids_require_the_canonical_spelling() {
        let manager = TaskManager::new();
        let task = manager.start("backup", "backup", "/tmp/db");
        for alias in [
            "task-01",
            "task-+1",
            "task-1 ",
            "1",
            "task-18446744073709551616",
        ] {
            assert!(!manager.contains(alias));
            manager.update_progress(alias, Some(99), "wrong task");
            manager.fail(alias, "wrong task");
        }
        let items = manager.list();
        assert_eq!(items[0].id, task.id);
        assert_eq!(items[0].status, "running");
        assert_eq!(items[0].progress, None);
    }

    #[test]
    fn list_puts_running_first_and_newest_first() {
        let manager = TaskManager::new();
        let first = manager.start("backup", "创建系统备份", "/tmp/a.db");
        let second = manager.start("file_upload", "文件上传", "/tmp/b.bin");
        manager.succeed(&first.id, "完成");

        let items = manager.list();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id.as_str(), second.id.as_str());
        assert_eq!(items[0].status, "running");
        assert_eq!(items[1].id.as_str(), first.id.as_str());

        manager.succeed(&second.id, "完成");
        let items = manager.list();
        assert_eq!(items[0].id.as_str(), second.id.as_str());
        assert_eq!(items[1].id.as_str(), first.id.as_str());
    }

    #[test]
    fn finished_tasks_are_capped_at_hundred() {
        let manager = TaskManager::new();
        let mut ids = Vec::new();
        for index in 0..105 {
            let handle = manager.start("file_upload", "文件上传", format!("/tmp/{index}"));
            manager.succeed(&handle.id, "完成");
            ids.push(handle.id);
        }
        let items = manager.list();
        assert_eq!(items.len(), MAX_FINISHED_TASKS);
        assert_eq!(items[0].id.as_str(), ids[104].as_str());
        assert_eq!(items[items.len() - 1].id.as_str(), ids[5].as_str());
        assert!(!items.iter().any(|item| ids[..5].contains(&item.id)));
    }

    #[test]
    fn clear_finished_keeps_running_tasks() {
        let manager = TaskManager::new();
        let running = manager.start("backup", "创建系统备份", "/tmp/a.db");
        let done = manager.start("file_upload", "文件上传", "/tmp/b.bin");
        manager.succeed(&done.id, "完成");

        assert_eq!(manager.clear_finished(), 1);
        let items = manager.list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.as_str(), running.id.as_str());
        assert_eq!(items[0].status, "running");

        assert_eq!(manager.clear_finished(), 0);
        manager.fail(&running.id, "失败");
        assert_eq!(manager.list().len(), 1);
    }

    #[test]
    fn persisted_tasks_recover_as_interrupted_after_restart() {
        let db = crate::agents::store::temp_db("task-restart");
        let manager = TaskManager::new();
        manager.attach_db(db.clone());
        let done = manager.start("backup", "创建系统备份", "/tmp/a.db");
        let running = manager.start("file_upload", "文件上传", "/tmp/b.bin");
        manager.update_progress(&running.id, Some(45), "写入中");
        manager.succeed(&done.id, "备份完成");
        let started_at_ms = manager
            .list()
            .into_iter()
            .find(|item| item.id == running.id)
            .unwrap()
            .started_at_ms;

        let restarted = TaskManager::new();
        restarted.attach_db(db.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(restarted.recover_on_startup());

        let items = restarted.list();
        assert_eq!(items.len(), 2);
        let interrupted = items.iter().find(|item| item.id == "task-2").unwrap();
        assert_eq!(interrupted.status, "interrupted");
        assert_eq!(interrupted.title, "文件上传");
        assert_eq!(interrupted.target, "/tmp/b.bin");
        assert_eq!(interrupted.progress, Some(45));
        assert_eq!(interrupted.started_at_ms, started_at_ms);
        assert!(interrupted.finished_at_ms.is_some());
        assert!(interrupted.detail.contains("服务重启"));
        assert!(interrupted.detail.contains("核对"));
        assert!(interrupted.detail.contains("写入中"));
        let restarted_again = TaskManager::new();
        restarted_again.attach_db(db);
        runtime.block_on(restarted_again.recover_on_startup());
        let items = restarted_again.list();
        let saved = items.iter().find(|item| item.id == interrupted.id).unwrap();
        assert_eq!(saved.detail, interrupted.detail);
        assert_eq!(saved.finished_at_ms, interrupted.finished_at_ms);
        let done = items.iter().find(|item| item.id == done.id).unwrap();
        assert_eq!(done.status, "done");
        assert_eq!(done.detail, "备份完成");
        let fresh = restarted.start("backup", "新任务", "/tmp/c.db");
        assert_ne!(fresh.id, interrupted.id);
    }

    #[test]
    fn dropped_handle_persists_failure_and_clear_deletes_rows() {
        let db = crate::agents::store::temp_db("task-clear");
        let manager = TaskManager::new();
        manager.attach_db(db.clone());
        let abandoned = manager.start("backup", "abandoned", "/tmp/a.db");
        let finished = manager.start("file_upload", "finished", "/tmp/b.bin");
        manager.succeed(&finished.id, "完成");
        assert_eq!(manager.clear_finished(), 1);
        drop(abandoned);

        let restarted = TaskManager::new();
        restarted.attach_db(db.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(restarted.recover_on_startup());
        runtime.block_on(restarted.recover_on_startup());

        let items = restarted.list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "task-1");
        assert_eq!(items[0].status, "failed");
        assert_eq!(items[0].target, "/tmp/a.db");
    }
}
