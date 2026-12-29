//! 后台任务中心：统一记录长耗时任务的运行状态，供前端轮询展示。

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::error::AppError;

/// 已完成任务最多保留的条数，超出后淘汰最早完成的一条。
pub const MAX_FINISHED_TASKS: usize = 100;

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

#[derive(Default)]
struct TaskState {
    seq: u64,
    last_started_at_ms: u64,
    running: HashMap<u64, TaskRecord>,
    finished: VecDeque<Arc<TaskItem>>,
}

struct TaskRecord {
    item: Arc<TaskItem>,
    started: Instant,
    lifetime: Weak<TaskLifetime>,
}

impl TaskManager {
    pub fn new() -> Self {
        Self::default()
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
        state.running.insert(
            seq,
            TaskRecord {
                item: Arc::new(TaskItem {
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
                }),
                started,
                lifetime: Arc::downgrade(&lifetime),
            },
        );
        TaskHandle {
            id,
            _lifetime: lifetime,
        }
    }

    pub fn update_progress(&self, id: &str, progress: Option<u8>, detail: impl Into<String>) {
        let Some(seq) = task_seq(id) else {
            return;
        };
        let progress = progress.map(|value| value.min(100));
        let detail = detail.into();
        let replaced = {
            let mut state = lock(&self.inner);
            state.running.get_mut(&seq).map(|record| {
                let item = Arc::make_mut(&mut record.item);
                item.progress = progress;
                std::mem::replace(&mut item.detail, detail)
            })
        };
        drop(replaced);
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
        let finished = std::mem::take(&mut lock(&self.inner).finished);
        finished.len()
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
    let evicted = {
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
        state.finished.push_back(record.item);
        evicted
    };
    drop(evicted);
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
}
