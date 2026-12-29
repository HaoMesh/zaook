//! 后台任务中心：统一记录长耗时任务的运行状态，供前端轮询展示。

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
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
#[derive(Debug, Clone)]
pub struct TaskHandle {
    pub id: String,
}

#[derive(Clone, Default)]
pub struct TaskManager {
    inner: Arc<Mutex<TaskState>>,
}

#[derive(Default)]
struct TaskState {
    seq: u64,
    last_started_at_ms: u64,
    running: Vec<TaskRecord>,
    finished: VecDeque<TaskItem>,
}

struct TaskRecord {
    item: TaskItem,
    started: Instant,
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
        let mut state = lock(&self.inner);
        state.seq += 1;
        let id = format!("task-{}", state.seq);
        // 同一毫秒内连续启动时也保证 started_at_ms 严格递增，列表排序稳定。
        let started_at_ms = now_ms().max(state.last_started_at_ms.saturating_add(1));
        state.last_started_at_ms = started_at_ms;
        state.running.push(TaskRecord {
            item: TaskItem {
                id: id.clone(),
                kind: kind.to_string(),
                title: title.into(),
                target: target.into(),
                status: "running".to_string(),
                progress: None,
                detail: String::new(),
                started_at_ms,
                finished_at_ms: None,
                elapsed_ms: 0,
                cancellable: false,
                ref_id: None,
            },
            started: Instant::now(),
        });
        TaskHandle { id }
    }

    pub fn update_progress(&self, id: &str, progress: Option<u8>, detail: impl Into<String>) {
        let mut state = lock(&self.inner);
        if let Some(record) = state.running.iter_mut().find(|record| record.item.id == id) {
            record.item.progress = progress.map(|value| value.min(100));
            record.item.detail = detail.into();
        }
    }

    pub fn succeed(&self, id: &str, detail: impl Into<String>) {
        self.finish(id, "done", detail.into());
    }

    pub fn fail(&self, id: &str, detail: impl Into<String>) {
        self.finish(id, "failed", detail.into());
    }

    fn finish(&self, id: &str, status: &'static str, detail: String) {
        let mut state = lock(&self.inner);
        let Some(index) = state.running.iter().position(|record| record.item.id == id) else {
            return;
        };
        let record = state.running.remove(index);
        let elapsed_ms = record.started.elapsed().as_millis() as u64;
        let mut item = record.item;
        item.status = status.to_string();
        item.detail = detail;
        item.finished_at_ms = Some(now_ms().max(item.started_at_ms));
        item.elapsed_ms = elapsed_ms;
        item.cancellable = false;
        if status == "done" {
            item.progress = Some(100);
        }
        state.finished.push_back(item);
        while state.finished.len() > MAX_FINISHED_TASKS {
            state.finished.pop_front();
        }
    }

    pub fn list(&self) -> Vec<TaskItem> {
        let mut items = {
            let state = lock(&self.inner);
            let mut items = Vec::with_capacity(state.running.len() + state.finished.len());
            for record in &state.running {
                let mut item = record.item.clone();
                item.elapsed_ms = record.started.elapsed().as_millis() as u64;
                items.push(item);
            }
            items.extend(state.finished.iter().cloned());
            items
        };
        sort_items(&mut items);
        items
    }

    pub fn clear_finished(&self) -> usize {
        let mut state = lock(&self.inner);
        let cleared = state.finished.len();
        state.finished.clear();
        cleared
    }

    /// 是否仍存在该 id 的任务（运行中或已结束）。
    pub fn contains(&self, id: &str) -> bool {
        let state = lock(&self.inner);
        state.running.iter().any(|record| record.item.id == id)
            || state.finished.iter().any(|item| item.id == id)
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
