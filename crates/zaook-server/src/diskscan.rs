use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize, Serializer};

use crate::error::AppError;
use crate::tasks::TaskItem;

mod cleanup;
pub(crate) mod quarantine;
mod vault;
pub use cleanup::{CleanupGroup, CleanupItem};
pub(crate) use quarantine::{quarantine_routes, spawn_retention};
pub(crate) use vault::{guard_file_path, is_vault};

const MAX_ACTIVE_SCANS: usize = 2;
const MAX_FINISHED_SCANS: usize = 4;
const WORKER_COUNT: usize = 4;
const PROGRESS_FLUSH_BATCH: u64 = 64;
const TOP_FILES_LIMIT: usize = 50;
const TOP_DIRS_LIMIT: usize = 50;
const MAX_CHILDREN_PER_DIR: usize = 16;
const PRUNE_HIGH_WATERMARK: usize = 64;
const MAX_TREE_NODES: usize = 240;
const MAX_ERROR_PATHS: usize = 200;
const OTHER_LABEL: &str = "其他";

#[derive(Debug, Deserialize)]
pub struct StartBody {
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct StartResponse {
    pub scan_id: String,
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct ScanIdQuery {
    #[serde(default)]
    pub id: String,
}

#[derive(Debug, Deserialize)]
pub struct CancelBody {
    pub scan_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanStatus {
    pub scan_id: String,
    pub state: &'static str,
    pub scanned_files: u64,
    pub scanned_dirs: u64,
    pub scanned_bytes: u64,
    pub elapsed_ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanResult {
    pub scan_id: String,
    pub root: String,
    pub state: &'static str,
    pub total_allocated: u64,
    pub total_apparent: u64,
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub hardlinks_deduped: u64,
    pub errors: u64,
    pub error_paths: Vec<String>,
    pub elapsed_ms: u64,
    pub tree: TreeNode,
    pub largest_files: Vec<LargeFile>,
    pub largest_dirs: Vec<LargeDir>,
    pub cleanup_groups: Vec<CleanupGroup>,
}

fn serialize_arc_str<S: Serializer>(path: &Arc<str>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(path)
}

#[derive(Debug, Clone, Serialize)]
pub struct TreeNode {
    pub name: String,
    #[serde(serialize_with = "serialize_arc_str")]
    pub path: Arc<str>,
    pub size: u64,
    pub apparent: u64,
    pub files: u64,
    pub is_dir: bool,
    pub children: Vec<TreeNode>,
}

#[derive(Debug, Clone, Serialize, Eq, PartialEq)]
pub struct LargeFile {
    #[serde(serialize_with = "serialize_arc_str")]
    pub path: Arc<str>,
    pub size: u64,
    pub apparent: u64,
}

#[derive(Debug, Clone, Serialize, Eq, PartialEq)]
pub struct LargeDir {
    #[serde(serialize_with = "serialize_arc_str")]
    pub path: Arc<str>,
    pub allocated: u64,
    pub apparent: u64,
    pub files: u64,
}

#[derive(Clone)]
pub struct ScanManager {
    inner: Arc<Mutex<ManagerState>>,
    vault: Option<Arc<vault::Vault>>,
}

struct ManagerState {
    active: Vec<Arc<ActiveScan>>,
    finished: VecDeque<FinishedScan>,
}

struct ActiveScan {
    scan_id: String,
    root_path: String,
    started_at_ms: u64,
    started_at: Instant,
    cancel: AtomicBool,
    scanned_files: AtomicU64,
    scanned_dirs: AtomicU64,
    scanned_bytes: AtomicU64,
}

impl ActiveScan {
    fn new(scan_id: String, root_path: String) -> Self {
        Self {
            scan_id,
            root_path,
            started_at_ms: crate::tasks::now_ms(),
            started_at: Instant::now(),
            cancel: AtomicBool::new(false),
            scanned_files: AtomicU64::new(0),
            scanned_dirs: AtomicU64::new(0),
            scanned_bytes: AtomicU64::new(0),
        }
    }
}

struct FinishedScan {
    scan_id: String,
    root_path: String,
    started_at_ms: u64,
    status: ScanStatus,
    result: Option<ScanResult>,
}

impl Default for ScanManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanManager {
    pub(crate) fn with_data_dir(data_dir: &Path) -> Result<Self, AppError> {
        Ok(Self {
            vault: Some(vault::Vault::register(data_dir)?),
            ..Self::new()
        })
    }

    pub fn new() -> Self {
        Self {
            vault: None,
            inner: Arc::new(Mutex::new(ManagerState {
                active: Vec::new(),
                finished: VecDeque::new(),
            })),
        }
    }

    pub fn start(&self, raw_path: &str) -> Result<StartResponse, AppError> {
        let (canonical_path, canonical_str, root_dev) = validate_root_path(raw_path)?;

        let active = {
            let mut state = lock_unpoisoned(&self.inner);
            if let Some(existing) = state.active.iter().find(|s| s.root_path == canonical_str) {
                return Ok(StartResponse {
                    scan_id: existing.scan_id.clone(),
                    path: existing.root_path.clone(),
                });
            }
            if state.active.len() >= MAX_ACTIVE_SCANS {
                return Err(error(StatusCode::TOO_MANY_REQUESTS, "scan_busy"));
            }

            let scan_id = crate::auth::random_hex(16);
            let active = Arc::new(ActiveScan::new(scan_id, canonical_str.clone()));
            state.active.push(Arc::clone(&active));
            active
        };

        let scan_id = active.scan_id.clone();
        let manager = self.clone();
        let active_for_thread = Arc::clone(&active);
        let thread_name = format!("diskscan-{}", &scan_id[..8.min(scan_id.len())]);

        if let Err(e) = thread::Builder::new().name(thread_name).spawn(move || {
            run_coordinator(manager, active_for_thread, canonical_path, root_dev);
        }) {
            let elapsed_ms = active.started_at.elapsed().as_millis() as u64;
            self.finish_scan(FinishedScan {
                scan_id: scan_id.clone(),
                root_path: active.root_path.clone(),
                started_at_ms: active.started_at_ms,
                status: ScanStatus {
                    scan_id,
                    state: "failed",
                    scanned_files: 0,
                    scanned_dirs: 0,
                    scanned_bytes: 0,
                    elapsed_ms,
                    error: Some(format!("failed to spawn scan coordinator: {e}")),
                },
                result: None,
            });
            return Err(io_error(e));
        }

        Ok(StartResponse {
            scan_id,
            path: canonical_str,
        })
    }

    pub fn status(&self, id: &str) -> Result<ScanStatus, AppError> {
        if id.is_empty() {
            return Err(error(StatusCode::NOT_FOUND, "scan_not_found"));
        }

        let state = lock_unpoisoned(&self.inner);
        if let Some(active) = state.active.iter().find(|s| s.scan_id == id) {
            return Ok(ScanStatus {
                scan_id: active.scan_id.clone(),
                state: "running",
                scanned_files: active.scanned_files.load(AtomicOrdering::Relaxed),
                scanned_dirs: active.scanned_dirs.load(AtomicOrdering::Relaxed),
                scanned_bytes: active.scanned_bytes.load(AtomicOrdering::Relaxed),
                elapsed_ms: active.started_at.elapsed().as_millis() as u64,
                error: None,
            });
        }
        if let Some(finished) = state.finished.iter().find(|s| s.scan_id == id) {
            return Ok(finished.status.clone());
        }

        Err(error(StatusCode::NOT_FOUND, "scan_not_found"))
    }

    /// 契约：
    /// - 未知 id -> 404 `scan_not_found`
    /// - `state == "running"` -> 409 CONFLICT + code `scan_running`
    /// - `state == "cancelled"` -> 409 CONFLICT + code `scan_cancelled`
    /// - `state == "failed"` -> 409 CONFLICT + code `scan_failed`
    /// - `state == "done"` -> 返回 `ScanResult`
    pub fn result(&self, id: &str) -> Result<ScanResult, AppError> {
        if id.is_empty() {
            return Err(error(StatusCode::NOT_FOUND, "scan_not_found"));
        }

        let state = lock_unpoisoned(&self.inner);
        if state.active.iter().any(|s| s.scan_id == id) {
            return Err(error(StatusCode::CONFLICT, "scan_running"));
        }
        if let Some(finished) = state.finished.iter().find(|s| s.scan_id == id) {
            return match finished.status.state {
                "done" => finished
                    .result
                    .clone()
                    .ok_or_else(|| error(StatusCode::CONFLICT, "scan_failed")),
                "cancelled" => Err(error(StatusCode::CONFLICT, "scan_cancelled")),
                _ => Err(error(StatusCode::CONFLICT, "scan_failed")),
            };
        }

        Err(error(StatusCode::NOT_FOUND, "scan_not_found"))
    }

    pub fn cancel(&self, id: &str) -> Result<(), AppError> {
        if id.is_empty() {
            return Err(error(StatusCode::NOT_FOUND, "scan_not_found"));
        }

        let state = lock_unpoisoned(&self.inner);
        if let Some(active) = state.active.iter().find(|s| s.scan_id == id) {
            active.cancel.store(true, AtomicOrdering::Release);
            return Ok(());
        }
        if state.finished.iter().any(|s| s.scan_id == id) {
            return Ok(());
        }

        Err(error(StatusCode::NOT_FOUND, "scan_not_found"))
    }

    /// 后台任务中心快照：含运行中与最近结束的扫描，排序交给调用方。
    pub fn task_snapshots(&self) -> Vec<TaskItem> {
        let state = lock_unpoisoned(&self.inner);
        let mut items = Vec::with_capacity(state.active.len() + state.finished.len());
        for scan in &state.active {
            let files = scan.scanned_files.load(AtomicOrdering::Relaxed);
            let dirs = scan.scanned_dirs.load(AtomicOrdering::Relaxed);
            let bytes = scan.scanned_bytes.load(AtomicOrdering::Relaxed);
            items.push(TaskItem {
                id: format!("scan:{}", scan.scan_id),
                kind: "disk_scan".to_string(),
                title: rust_i18n::t!("tasks.title_disk_scan").to_string(),
                target: scan.root_path.clone(),
                status: "running".to_string(),
                progress: None,
                detail: rust_i18n::t!(
                    "tasks.scan_detail",
                    files = files,
                    dirs = dirs,
                    bytes = bytes
                )
                .to_string(),
                started_at_ms: scan.started_at_ms,
                finished_at_ms: None,
                elapsed_ms: scan.started_at.elapsed().as_millis() as u64,
                cancellable: true,
                ref_id: Some(scan.scan_id.clone()),
            });
        }
        for scan in &state.finished {
            let status = &scan.status;
            let (state_name, detail) = match status.state {
                "done" => (
                    "done",
                    rust_i18n::t!(
                        "tasks.scan_done",
                        files = status.scanned_files,
                        dirs = status.scanned_dirs,
                        bytes = status.scanned_bytes
                    )
                    .to_string(),
                ),
                "cancelled" => (
                    "cancelled",
                    rust_i18n::t!("tasks.scan_cancelled").to_string(),
                ),
                _ => ("failed", rust_i18n::t!("tasks.scan_failed").to_string()),
            };
            items.push(TaskItem {
                id: format!("scan:{}", scan.scan_id),
                kind: "disk_scan".to_string(),
                title: rust_i18n::t!("tasks.title_disk_scan").to_string(),
                target: scan.root_path.clone(),
                status: state_name.to_string(),
                progress: (state_name == "done").then_some(100),
                detail,
                started_at_ms: scan.started_at_ms,
                finished_at_ms: Some(scan.started_at_ms.saturating_add(status.elapsed_ms)),
                elapsed_ms: status.elapsed_ms,
                cancellable: false,
                ref_id: Some(scan.scan_id.clone()),
            });
        }
        items
    }

    /// 清空已结束扫描，运行中扫描不受影响。
    pub fn clear_finished(&self) -> usize {
        let mut state = lock_unpoisoned(&self.inner);
        let cleared = state.finished.len();
        state.finished.clear();
        cleared
    }

    fn finish_scan(&self, finished: FinishedScan) {
        let mut state = lock_unpoisoned(&self.inner);
        state.active.retain(|s| s.scan_id != finished.scan_id);
        state.finished.push_back(finished);
        while state.finished.len() > MAX_FINISHED_SCANS {
            state.finished.pop_front();
        }
    }
}

fn error(status: StatusCode, code: &'static str) -> AppError {
    let key = format!("files.{code}");
    AppError::api(status, code, rust_i18n::t!(key.as_str()).to_string())
}

fn bad(code: &'static str) -> AppError {
    error(StatusCode::BAD_REQUEST, code)
}

fn io_error(e: io::Error) -> AppError {
    match e.kind() {
        io::ErrorKind::NotFound => error(StatusCode::NOT_FOUND, "file_not_found"),
        io::ErrorKind::AlreadyExists => error(StatusCode::CONFLICT, "target_exists"),
        io::ErrorKind::PermissionDenied => error(StatusCode::FORBIDDEN, "permission_denied"),
        io::ErrorKind::NotADirectory => bad("not_directory"),
        io::ErrorKind::IsADirectory => bad("is_directory"),
        _ => {
            tracing::error!(error = %e, "filesystem operation failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "file_io_error")
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn validate_root_path(raw_path: &str) -> Result<(PathBuf, String, u64), AppError> {
    if raw_path.is_empty() || !raw_path.starts_with('/') || raw_path.contains('\0') {
        return Err(bad("invalid_path"));
    }

    let canonical = vault::scan_path(raw_path)?;
    let meta = fs::symlink_metadata(&canonical).map_err(io_error)?;
    if !meta.is_dir() {
        return Err(bad("not_directory"));
    }

    let canonical_str = canonical
        .to_str()
        .ok_or_else(|| bad("invalid_path"))?
        .to_string();

    Ok((canonical, canonical_str, meta.dev()))
}

fn other_path(parent_path: &str) -> Arc<str> {
    if parent_path == "/" {
        Arc::from("/…")
    } else {
        format!("{parent_path}/…").into()
    }
}

fn node_name(path: &Path, fallback: &str) -> String {
    if fallback == "/" {
        "/".to_string()
    } else {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| fallback.to_string())
    }
}

// --- Top-K 最小堆 ---

#[derive(Clone, Eq, PartialEq)]
struct MinLargeFile(LargeFile);

impl Ord for MinLargeFile {
    fn cmp(&self, other: &Self) -> Ordering {
        // 目标最终顺序：size 降序, apparent 降序, path 升序
        // BinaryHeap 为大顶堆，这里反转顺序使堆顶始终为“最差”元素便于淘汰
        other
            .0
            .size
            .cmp(&self.0.size)
            .then_with(|| other.0.apparent.cmp(&self.0.apparent))
            .then_with(|| self.0.path.cmp(&other.0.path))
    }
}

impl PartialOrd for MinLargeFile {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct TopFiles {
    heap: BinaryHeap<MinLargeFile>,
}

impl TopFiles {
    fn new() -> Self {
        Self {
            heap: BinaryHeap::with_capacity(TOP_FILES_LIMIT + 1),
        }
    }

    fn push(&mut self, item: LargeFile) {
        let wrapped = MinLargeFile(item);
        if self.heap.len() < TOP_FILES_LIMIT {
            self.heap.push(wrapped);
        } else if let Some(worst) = self.heap.peek()
            && wrapped < *worst
        {
            self.heap.pop();
            self.heap.push(wrapped);
        }
    }

    fn merge(&mut self, other: TopFiles) {
        for item in other.heap {
            self.push(item.0);
        }
    }

    fn into_sorted_vec(self) -> Vec<LargeFile> {
        self.heap
            .into_sorted_vec()
            .into_iter()
            .map(|m| m.0)
            .collect()
    }
}

#[derive(Clone, Eq, PartialEq)]
struct MinLargeDir(LargeDir);

impl Ord for MinLargeDir {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .0
            .allocated
            .cmp(&self.0.allocated)
            .then_with(|| other.0.apparent.cmp(&self.0.apparent))
            .then_with(|| self.0.path.cmp(&other.0.path))
    }
}

impl PartialOrd for MinLargeDir {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct TopDirs {
    heap: BinaryHeap<MinLargeDir>,
}

impl TopDirs {
    fn new() -> Self {
        Self {
            heap: BinaryHeap::with_capacity(TOP_DIRS_LIMIT + 1),
        }
    }

    fn push(&mut self, item: LargeDir) {
        let wrapped = MinLargeDir(item);
        if self.heap.len() < TOP_DIRS_LIMIT {
            self.heap.push(wrapped);
        } else if let Some(worst) = self.heap.peek()
            && wrapped < *worst
        {
            self.heap.pop();
            self.heap.push(wrapped);
        }
    }

    fn into_sorted_vec(self) -> Vec<LargeDir> {
        self.heap
            .into_sorted_vec()
            .into_iter()
            .map(|m| m.0)
            .collect()
    }
}

// --- 并发扫描共享状态 ---

struct DirTask {
    id: usize,
    path: PathBuf,
    display_path: Arc<str>,
}

struct WorkQueue {
    queue: VecDeque<DirTask>,
    active_workers: usize,
    closed: bool,
}

struct DirRecord {
    parent: Option<usize>,
    name: String,
    path: Arc<str>,
    allocated: u64,
    apparent: u64,
    files: u64,
    pending_children: usize,
    scanned: bool,
    children: Vec<TreeNode>,
}

struct AggregationState {
    scan_root: Arc<str>,
    dirs: Vec<DirRecord>,
    top_dirs: TopDirs,
    top_files: TopFiles,
    cleanup_candidates: Vec<cleanup::CleanupCandidate>,
    total_allocated: u64,
    total_apparent: u64,
    files: u64,
    dirs_visited: u64,
    symlinks: u64,
    hardlinks_deduped: u64,
    errors: u64,
    error_paths: Vec<String>,
}

struct SharedScanState {
    active: Arc<ActiveScan>,
    root_dev: u64,
    work_queue: Mutex<WorkQueue>,
    work_cvar: Condvar,
    hardlinks: Mutex<HashSet<(u64, u64)>>,
    next_error_path: AtomicUsize,
    agg: Mutex<AggregationState>,
    worker_panicked: AtomicBool,
}

struct LocalErrors<'a> {
    count: u64,
    next_path: &'a AtomicUsize,
    paths: Vec<(usize, String)>,
}

impl<'a> LocalErrors<'a> {
    fn new(next_path: &'a AtomicUsize) -> Self {
        Self {
            count: 0,
            next_path,
            paths: Vec::new(),
        }
    }

    fn unreadable(&mut self, path: impl FnOnce() -> String) {
        self.count += 1;
        // 仅在出错时竞争全局序号，满额后不再分配路径。
        if self.next_path.load(AtomicOrdering::Relaxed) < MAX_ERROR_PATHS {
            let index = self.next_path.fetch_add(1, AtomicOrdering::Relaxed);
            if index < MAX_ERROR_PATHS {
                self.paths.push((index, path()));
            }
        }
    }

    fn merge_paths_into(self, paths: &mut Vec<String>) {
        // 按发现时的序号回填，避免 worker 退出顺序影响列表顺序。
        let len = self
            .next_path
            .load(AtomicOrdering::Relaxed)
            .min(MAX_ERROR_PATHS);
        paths.resize_with(len, String::new);
        for (index, path) in self.paths {
            paths[index] = path;
        }
    }
}

fn entry_metadata(
    entry: io::Result<fs::DirEntry>,
    dir_path: &str,
    errors: &mut LocalErrors<'_>,
) -> Option<(PathBuf, fs::Metadata)> {
    let entry = entry
        .inspect_err(|_| errors.unreadable(|| dir_path.to_owned()))
        .ok()?;
    let name = entry.file_name();
    let path = Path::new(dir_path).join(&name);
    if name == vault::NAME && is_vault(&path) {
        return None;
    }
    if path.to_str().is_none() {
        errors.unreadable(|| path.to_string_lossy().into_owned());
        return None;
    }
    let meta = entry
        .metadata()
        .inspect_err(|_| errors.unreadable(|| path.to_string_lossy().into_owned()))
        .ok()?;
    Some((path, meta))
}

struct LocalProgress<'a> {
    active: &'a ActiveScan,
    d_files: u64,
    d_dirs: u64,
    d_bytes: u64,
    d_entries: u64,
}

impl<'a> LocalProgress<'a> {
    fn new(active: &'a ActiveScan) -> Self {
        Self {
            active,
            d_files: 0,
            d_dirs: 0,
            d_bytes: 0,
            d_entries: 0,
        }
    }

    fn record_entry(&mut self, files: u64, bytes: u64) {
        self.d_files += files;
        self.d_bytes += bytes;
        self.d_entries += 1;
        if self.d_entries >= PROGRESS_FLUSH_BATCH {
            self.flush();
        }
    }

    fn record_dir(&mut self) {
        self.d_dirs += 1;
    }

    fn flush(&mut self) {
        if self.d_files > 0 {
            self.active
                .scanned_files
                .fetch_add(self.d_files, AtomicOrdering::Relaxed);
            self.d_files = 0;
        }
        if self.d_dirs > 0 {
            self.active
                .scanned_dirs
                .fetch_add(self.d_dirs, AtomicOrdering::Relaxed);
            self.d_dirs = 0;
        }
        if self.d_bytes > 0 {
            self.active
                .scanned_bytes
                .fetch_add(self.d_bytes, AtomicOrdering::Relaxed);
            self.d_bytes = 0;
        }
        self.d_entries = 0;
    }
}

impl Drop for LocalProgress<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

struct ActiveWorkerGuard<'a>(&'a SharedScanState);

impl Drop for ActiveWorkerGuard<'_> {
    fn drop(&mut self) {
        let mut wq = lock_unpoisoned(&self.0.work_queue);
        wq.active_workers = wq.active_workers.saturating_sub(1);
        if (wq.queue.is_empty() && wq.active_workers == 0)
            || self.0.active.cancel.load(AtomicOrdering::Acquire)
        {
            wq.closed = true;
        }
        self.0.work_cvar.notify_all();
    }
}

fn run_coordinator(
    manager: ScanManager,
    active: Arc<ActiveScan>,
    root_path: PathBuf,
    root_dev: u64,
) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute_scan(&active, root_path, root_dev)
    }));

    let elapsed_ms = active.started_at.elapsed().as_millis() as u64;
    let finished = match outcome {
        Ok(ScanOutcome::Done(mut result)) => {
            result.elapsed_ms = elapsed_ms;
            let status = ScanStatus {
                scan_id: active.scan_id.clone(),
                state: "done",
                scanned_files: result.files,
                scanned_dirs: result.dirs,
                scanned_bytes: result.total_allocated,
                elapsed_ms,
                error: None,
            };
            FinishedScan {
                scan_id: active.scan_id.clone(),
                root_path: active.root_path.clone(),
                started_at_ms: active.started_at_ms,
                status,
                result: Some(result),
            }
        }
        Ok(ScanOutcome::Cancelled) => FinishedScan {
            scan_id: active.scan_id.clone(),
            root_path: active.root_path.clone(),
            started_at_ms: active.started_at_ms,
            status: ScanStatus {
                scan_id: active.scan_id.clone(),
                state: "cancelled",
                scanned_files: active.scanned_files.load(AtomicOrdering::Relaxed),
                scanned_dirs: active.scanned_dirs.load(AtomicOrdering::Relaxed),
                scanned_bytes: active.scanned_bytes.load(AtomicOrdering::Relaxed),
                elapsed_ms,
                error: None,
            },
            result: None,
        },
        Ok(ScanOutcome::Failed(msg)) => {
            tracing::error!(scan_id = %active.scan_id, error = %msg, "disk scan failed");
            FinishedScan {
                scan_id: active.scan_id.clone(),
                root_path: active.root_path.clone(),
                started_at_ms: active.started_at_ms,
                status: ScanStatus {
                    scan_id: active.scan_id.clone(),
                    state: "failed",
                    scanned_files: active.scanned_files.load(AtomicOrdering::Relaxed),
                    scanned_dirs: active.scanned_dirs.load(AtomicOrdering::Relaxed),
                    scanned_bytes: active.scanned_bytes.load(AtomicOrdering::Relaxed),
                    elapsed_ms,
                    error: Some(msg),
                },
                result: None,
            }
        }
        Err(_) => {
            tracing::error!(scan_id = %active.scan_id, "disk scan coordinator panicked");
            FinishedScan {
                scan_id: active.scan_id.clone(),
                root_path: active.root_path.clone(),
                started_at_ms: active.started_at_ms,
                status: ScanStatus {
                    scan_id: active.scan_id.clone(),
                    state: "failed",
                    scanned_files: active.scanned_files.load(AtomicOrdering::Relaxed),
                    scanned_dirs: active.scanned_dirs.load(AtomicOrdering::Relaxed),
                    scanned_bytes: active.scanned_bytes.load(AtomicOrdering::Relaxed),
                    elapsed_ms,
                    error: Some("internal scan panic".to_string()),
                },
                result: None,
            }
        }
    };

    manager.finish_scan(finished);
}

#[allow(clippy::large_enum_variant)]
enum ScanOutcome {
    Done(ScanResult),
    Cancelled,
    Failed(String),
}

fn execute_scan(active: &Arc<ActiveScan>, root_path: PathBuf, root_dev: u64) -> ScanOutcome {
    let root_str: Arc<str> = Arc::from(active.root_path.as_str());
    let root_name = node_name(&root_path, &root_str);

    let mut initial_queue = VecDeque::new();
    initial_queue.push_back(DirTask {
        id: 0,
        path: root_path,
        display_path: Arc::clone(&root_str),
    });

    let root_record = DirRecord {
        parent: None,
        name: root_name,
        path: Arc::clone(&root_str),
        allocated: 0,
        apparent: 0,
        files: 0,
        pending_children: 0,
        scanned: false,
        children: Vec::new(),
    };

    let shared = Arc::new(SharedScanState {
        active: Arc::clone(active),
        root_dev,
        work_queue: Mutex::new(WorkQueue {
            queue: initial_queue,
            active_workers: 0,
            closed: false,
        }),
        work_cvar: Condvar::new(),
        hardlinks: Mutex::new(HashSet::new()),
        next_error_path: AtomicUsize::new(0),
        agg: Mutex::new(AggregationState {
            scan_root: root_str,
            dirs: vec![root_record],
            top_dirs: TopDirs::new(),
            top_files: TopFiles::new(),
            cleanup_candidates: Vec::new(),
            total_allocated: 0,
            total_apparent: 0,
            files: 0,
            dirs_visited: 0,
            symlinks: 0,
            hardlinks_deduped: 0,
            errors: 0,
            error_paths: Vec::new(),
        }),
        worker_panicked: AtomicBool::new(false),
    });

    let mut handles = Vec::with_capacity(WORKER_COUNT);
    for idx in 0..WORKER_COUNT {
        let shared_clone = Arc::clone(&shared);
        let name = format!(
            "diskscan-{}-w{idx}",
            &active.scan_id[..8.min(active.scan_id.len())]
        );
        match thread::Builder::new().name(name).spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker_loop(&shared_clone);
            }));
            if res.is_err() {
                shared_clone
                    .worker_panicked
                    .store(true, AtomicOrdering::Release);
                shared_clone
                    .active
                    .cancel
                    .store(true, AtomicOrdering::Release);
                let mut wq = lock_unpoisoned(&shared_clone.work_queue);
                wq.closed = true;
                shared_clone.work_cvar.notify_all();
            }
        }) {
            Ok(h) => handles.push(h),
            Err(e) => {
                if handles.is_empty() {
                    return ScanOutcome::Failed(format!("failed to spawn scan workers: {e}"));
                }
                tracing::warn!(error = %e, "spawning extra disk scan worker failed, continuing with fewer workers");
                break;
            }
        }
    }

    let mut join_panicked = false;
    for handle in handles {
        if handle.join().is_err() {
            join_panicked = true;
        }
    }

    if shared.worker_panicked.load(AtomicOrdering::Acquire) || join_panicked {
        return ScanOutcome::Failed("scan worker panicked".to_string());
    }
    if active.cancel.load(AtomicOrdering::Acquire) {
        return ScanOutcome::Cancelled;
    }

    let mut agg = lock_unpoisoned(&shared.agg);
    let root_rec = agg.dirs.swap_remove(0);
    let raw_tree = TreeNode {
        name: root_rec.name,
        path: root_rec.path,
        size: root_rec.allocated,
        apparent: root_rec.apparent,
        files: root_rec.files,
        is_dir: true,
        children: root_rec.children,
    };
    let tree = prune_tree_budget(raw_tree, MAX_TREE_NODES);

    let top_files = std::mem::replace(&mut agg.top_files, TopFiles::new()).into_sorted_vec();
    let top_dirs = std::mem::replace(&mut agg.top_dirs, TopDirs::new()).into_sorted_vec();
    let cleanup_candidates = std::mem::take(&mut agg.cleanup_candidates);
    let cleanup_groups =
        cleanup::build_cleanup_groups(cleanup_candidates, cleanup::CLEANUP_ITEMS_PER_GROUP_LIMIT);

    ScanOutcome::Done(ScanResult {
        scan_id: active.scan_id.clone(),
        root: active.root_path.clone(),
        state: "done",
        total_allocated: agg.total_allocated,
        total_apparent: agg.total_apparent,
        files: agg.files,
        dirs: agg.dirs_visited,
        symlinks: agg.symlinks,
        hardlinks_deduped: agg.hardlinks_deduped,
        errors: agg.errors,
        error_paths: std::mem::take(&mut agg.error_paths),
        elapsed_ms: 0,
        tree,
        largest_files: top_files,
        largest_dirs: top_dirs,
        cleanup_groups,
    })
}

fn worker_loop(shared: &SharedScanState) {
    let mut progress = LocalProgress::new(&shared.active);
    let mut local_top_files = TopFiles::new();
    let mut local_cleanup_candidates: Vec<cleanup::CleanupCandidate> = Vec::new();
    let mut local_total_allocated: u64 = 0;
    let mut local_total_apparent: u64 = 0;
    let mut local_files: u64 = 0;
    let mut local_dirs_visited: u64 = 0;
    let mut local_symlinks: u64 = 0;
    let mut local_hardlinks_deduped: u64 = 0;
    let mut local_errors = LocalErrors::new(&shared.next_error_path);

    loop {
        let task = {
            let mut wq = lock_unpoisoned(&shared.work_queue);
            loop {
                if shared.active.cancel.load(AtomicOrdering::Acquire) {
                    wq.closed = true;
                    shared.work_cvar.notify_all();
                    break None;
                }
                if let Some(t) = wq.queue.pop_front() {
                    wq.active_workers += 1;
                    break Some(t);
                }
                if wq.active_workers == 0 || wq.closed {
                    wq.closed = true;
                    shared.work_cvar.notify_all();
                    break None;
                }
                let (guard, _) = shared
                    .work_cvar
                    .wait_timeout(wq, Duration::from_millis(50))
                    .unwrap_or_else(|e| e.into_inner());
                wq = guard;
            }
        };

        let Some(task) = task else {
            break;
        };

        let _worker_guard = ActiveWorkerGuard(shared);

        let dir_path_str = task.display_path.as_ref();
        let mut dir_allocated: u64 = 0;
        let mut dir_apparent: u64 = 0;
        let mut dir_files: u64 = 0;
        let mut direct_nodes: Vec<TreeNode> = Vec::new();
        let mut child_subdirs = Vec::new();

        match vault::read_scan_dir(&task.path) {
            Ok(read_dir) => {
                local_dirs_visited += 1;
                progress.record_dir();

                for entry_res in read_dir {
                    if shared.active.cancel.load(AtomicOrdering::Relaxed) {
                        break;
                    }

                    let Some((entry_path, meta)) =
                        entry_metadata(entry_res, dir_path_str, &mut local_errors)
                    else {
                        continue;
                    };

                    let ft = meta.file_type();
                    if ft.is_dir() {
                        if meta.dev() != shared.root_dev {
                            local_errors.count += 1;
                            continue;
                        }
                        let path_str: Arc<str> = Arc::from(entry_path.to_string_lossy().as_ref());
                        let name = node_name(&entry_path, &path_str);
                        child_subdirs.push((name, path_str, entry_path));
                        continue;
                    }
                    if !ft.is_file() && !ft.is_symlink() {
                        continue;
                    }
                    if ft.is_file() && meta.nlink() > 1 {
                        let mut hardlinks = lock_unpoisoned(&shared.hardlinks);
                        if !hardlinks.insert((meta.dev(), meta.ino())) {
                            local_hardlinks_deduped += 1;
                            continue;
                        }
                    }

                    let allocated = meta.blocks().saturating_mul(512);
                    let apparent = meta.size();
                    let path_str: Arc<str> = Arc::from(entry_path.to_string_lossy().as_ref());
                    let name = node_name(&entry_path, &path_str);
                    let files = u64::from(ft.is_file());
                    if ft.is_symlink() {
                        local_symlinks += 1;
                    } else {
                        local_top_files.push(LargeFile {
                            path: Arc::clone(&path_str),
                            size: allocated,
                            apparent,
                        });

                        if let Some((group, reason)) = cleanup::match_file_rule(
                            &path_str,
                            &name,
                            allocated,
                            apparent,
                            &shared.active.root_path,
                            cleanup::DEFAULT_MEDIA_THRESHOLD,
                        ) {
                            local_cleanup_candidates.push(cleanup::CleanupCandidate {
                                group,
                                item: CleanupItem {
                                    path: Arc::clone(&path_str),
                                    name: name.clone(),
                                    allocated,
                                    apparent,
                                    files: 1,
                                    is_dir: false,
                                    reason: reason.to_string(),
                                },
                            });
                        }
                    }

                    local_files += files;
                    local_total_allocated = local_total_allocated.saturating_add(allocated);
                    local_total_apparent = local_total_apparent.saturating_add(apparent);
                    dir_allocated = dir_allocated.saturating_add(allocated);
                    dir_apparent = dir_apparent.saturating_add(apparent);
                    dir_files += files;
                    progress.record_entry(files, allocated);

                    direct_nodes.push(TreeNode {
                        name,
                        path: path_str,
                        size: allocated,
                        apparent,
                        files,
                        is_dir: false,
                        children: Vec::new(),
                    });
                    if direct_nodes.len() >= PRUNE_HIGH_WATERMARK {
                        direct_nodes = prune_children(dir_path_str, direct_nodes);
                    }
                }
            }
            Err(_) => local_errors.unreadable(|| dir_path_str.to_owned()),
        }

        progress.flush();

        if shared.active.cancel.load(AtomicOrdering::Acquire) {
            break;
        }

        direct_nodes = prune_children(dir_path_str, direct_nodes);

        // 第一步：注册子目录并记录 pending_children（必须在入队前完成，且此时 scanned 仍为 false）
        let mut new_tasks = Vec::with_capacity(child_subdirs.len());
        if !child_subdirs.is_empty() {
            let mut agg = lock_unpoisoned(&shared.agg);
            for (name, path_str, entry_path) in child_subdirs {
                let child_id = agg.dirs.len();
                agg.dirs.push(DirRecord {
                    parent: Some(task.id),
                    name,
                    path: Arc::clone(&path_str),
                    allocated: 0,
                    apparent: 0,
                    files: 0,
                    pending_children: 0,
                    scanned: false,
                    children: Vec::new(),
                });
                new_tasks.push(DirTask {
                    id: child_id,
                    path: entry_path,
                    display_path: path_str,
                });
            }
            agg.dirs[task.id].pending_children += new_tasks.len();
        }

        // 第二步：将子目录推入工作队列（不与 agg 锁同时持有，杜绝死锁）
        if !new_tasks.is_empty() {
            let mut wq = lock_unpoisoned(&shared.work_queue);
            for t in new_tasks {
                wq.queue.push_back(t);
            }
            shared.work_cvar.notify_all();
        }

        // 第三步：提交当前目录统计并尝试自底向上折叠已完成的子树
        {
            let mut agg = lock_unpoisoned(&shared.agg);
            {
                let rec = &mut agg.dirs[task.id];
                rec.allocated = rec.allocated.saturating_add(dir_allocated);
                rec.apparent = rec.apparent.saturating_add(dir_apparent);
                rec.files += dir_files;
                rec.children.extend(direct_nodes);
                rec.scanned = true;
            }
            collapse_completed_dirs(&mut agg, task.id);
        }
    }

    progress.flush();

    // 线程退出前合并本地累计指标与 top_files
    let mut agg = lock_unpoisoned(&shared.agg);
    agg.total_allocated = agg.total_allocated.saturating_add(local_total_allocated);
    agg.total_apparent = agg.total_apparent.saturating_add(local_total_apparent);
    agg.files += local_files;
    agg.dirs_visited += local_dirs_visited;
    agg.symlinks += local_symlinks;
    agg.hardlinks_deduped += local_hardlinks_deduped;
    agg.errors += local_errors.count;
    local_errors.merge_paths_into(&mut agg.error_paths);
    agg.top_files.merge(local_top_files);
    agg.cleanup_candidates.extend(local_cleanup_candidates);
}

fn collapse_completed_dirs(agg: &mut AggregationState, start_id: usize) {
    let mut current_id = start_id;
    loop {
        let rec = &mut agg.dirs[current_id];
        if !rec.scanned || rec.pending_children != 0 {
            break;
        }

        let allocated = rec.allocated;
        let apparent = rec.apparent;
        let files = rec.files;
        if let Some((group, reason)) = cleanup::match_dir_rule(&rec.path, &rec.name, &agg.scan_root)
        {
            agg.cleanup_candidates.push(cleanup::CleanupCandidate {
                group,
                item: CleanupItem {
                    path: Arc::clone(&rec.path),
                    name: rec.name.clone(),
                    allocated,
                    apparent,
                    files,
                    is_dir: true,
                    reason: reason.to_string(),
                },
            });
        }

        let pruned_children = prune_children(&rec.path, std::mem::take(&mut rec.children));
        agg.top_dirs.push(LargeDir {
            path: Arc::clone(&rec.path),
            allocated,
            apparent,
            files,
        });

        if let Some(parent_id) = rec.parent {
            let node = TreeNode {
                name: std::mem::take(&mut rec.name),
                path: std::mem::take(&mut rec.path),
                size: allocated,
                apparent,
                files,
                is_dir: true,
                children: pruned_children,
            };

            let parent = &mut agg.dirs[parent_id];
            parent.allocated = parent.allocated.saturating_add(allocated);
            parent.apparent = parent.apparent.saturating_add(apparent);
            parent.files += files;
            parent.children.push(node);
            if parent.children.len() >= PRUNE_HIGH_WATERMARK {
                let children = std::mem::take(&mut parent.children);
                parent.children = prune_children(&parent.path, children);
            }
            parent.pending_children = parent.pending_children.saturating_sub(1);
            current_id = parent_id;
        } else {
            // 根节点聚合完成：保留 children 供最终 240 节点预算裁剪。
            rec.children = pruned_children;
            break;
        }
    }
}

fn prune_children(parent_path: &str, mut items: Vec<TreeNode>) -> Vec<TreeNode> {
    let mut rest_size: u64 = 0;
    let mut rest_apparent: u64 = 0;
    let mut rest_files: u64 = 0;
    let mut other = None;
    let suffix = if parent_path == "/" { "…" } else { "/…" };
    for child in items.extract_if(.., |child| {
        !child.is_dir
            && child.name == OTHER_LABEL
            && child.path.strip_prefix(parent_path) == Some(suffix)
    }) {
        rest_size = rest_size.saturating_add(child.size);
        rest_apparent = rest_apparent.saturating_add(child.apparent);
        rest_files = rest_files.saturating_add(child.files);
        other = Some((child.name, child.path));
    }

    items.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| b.apparent.cmp(&a.apparent))
            .then_with(|| a.name.cmp(&b.name))
    });

    if other.is_none() && items.len() <= MAX_CHILDREN_PER_DIR {
        return items;
    }

    let keep = MAX_CHILDREN_PER_DIR - 1;
    if items.len() > keep {
        for extra in items.drain(keep..) {
            rest_size = rest_size.saturating_add(extra.size);
            rest_apparent = rest_apparent.saturating_add(extra.apparent);
            rest_files = rest_files.saturating_add(extra.files);
        }
    }

    let (name, path) = other.unwrap_or_else(|| (OTHER_LABEL.to_string(), other_path(parent_path)));
    items.push(TreeNode {
        name,
        path,
        size: rest_size,
        apparent: rest_apparent,
        files: rest_files,
        is_dir: false,
        children: Vec::new(),
    });
    items
}

struct FlatNode {
    name: String,
    path: Arc<str>,
    size: u64,
    apparent: u64,
    files: u64,
    is_dir: bool,
    orig_children: Vec<usize>,
    kept_children: Vec<usize>,
}

fn flatten_tree(node: TreeNode, arena: &mut Vec<FlatNode>) -> usize {
    let idx = arena.len();
    arena.push(FlatNode {
        name: node.name,
        path: node.path,
        size: node.size,
        apparent: node.apparent,
        files: node.files,
        is_dir: node.is_dir,
        orig_children: Vec::new(),
        kept_children: Vec::new(),
    });
    let mut child_indices = Vec::with_capacity(node.children.len());
    for child in node.children {
        child_indices.push(flatten_tree(child, arena));
    }
    arena[idx].orig_children = child_indices;
    idx
}

fn rebuild_tree(arena: &mut [FlatNode], idx: usize) -> TreeNode {
    let kept = std::mem::take(&mut arena[idx].kept_children);
    let children = kept.into_iter().map(|c| rebuild_tree(arena, c)).collect();
    TreeNode {
        name: std::mem::take(&mut arena[idx].name),
        path: std::mem::take(&mut arena[idx].path),
        size: arena[idx].size,
        apparent: arena[idx].apparent,
        files: arena[idx].files,
        is_dir: arena[idx].is_dir,
        children,
    }
}

fn prune_tree_budget(root: TreeNode, max_nodes: usize) -> TreeNode {
    if max_nodes <= 1 {
        return TreeNode {
            children: Vec::new(),
            ..root
        };
    }

    let mut arena = Vec::new();
    let root_idx = flatten_tree(root, &mut arena);

    let mut budget = max_nodes - 1;
    let mut heap: BinaryHeap<(u64, u64, usize)> = BinaryHeap::new();
    if arena[root_idx].is_dir && !arena[root_idx].orig_children.is_empty() {
        heap.push((arena[root_idx].size, arena[root_idx].apparent, root_idx));
    }

    while let Some((_, _, idx)) = heap.pop() {
        let orig = std::mem::take(&mut arena[idx].orig_children);
        let k = orig.len();
        if k == 0 || budget == 0 {
            continue;
        }

        if k <= budget {
            budget -= k;
            for &child_idx in &orig {
                if arena[child_idx].is_dir && !arena[child_idx].orig_children.is_empty() {
                    heap.push((arena[child_idx].size, arena[child_idx].apparent, child_idx));
                }
            }
            arena[idx].kept_children = orig;
        } else if budget >= 2 {
            let keep_n = budget - 1;
            let mut kept = orig[..keep_n].to_vec();
            let mut rest_size: u64 = 0;
            let mut rest_apparent: u64 = 0;
            let mut rest_files: u64 = 0;
            for &extra_idx in &orig[keep_n..] {
                rest_size = rest_size.saturating_add(arena[extra_idx].size);
                rest_apparent = rest_apparent.saturating_add(arena[extra_idx].apparent);
                rest_files = rest_files.saturating_add(arena[extra_idx].files);
            }
            let other_idx = arena.len();
            arena.push(FlatNode {
                name: OTHER_LABEL.to_string(),
                path: other_path(&arena[idx].path),
                size: rest_size,
                apparent: rest_apparent,
                files: rest_files,
                is_dir: false,
                orig_children: Vec::new(),
                kept_children: Vec::new(),
            });
            kept.push(other_idx);
            arena[idx].kept_children = kept;
            budget = 0;
        } else {
            // budget == 1：截断该层，避免只留一个孤立的「其他」节点
            arena[idx].kept_children.clear();
        }
    }

    rebuild_tree(&mut arena, root_idx)
}

#[cfg(test)]
fn count_nodes(node: &TreeNode) -> usize {
    1 + node.children.iter().map(count_nodes).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use std::os::unix::fs::symlink;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    pub(super) struct TempDir {
        pub(super) path: PathBuf,
    }

    impl TempDir {
        pub(super) fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("zaook_diskscan_{label}_{pid}_{seq}"));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path_str(&self) -> String {
            self.path.to_str().expect("utf-8 temp path").to_string()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_bytes(path: &Path, size: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        let data = vec![b'x'; size];
        fs::write(path, data).expect("write test file");
    }

    pub(super) fn wait_done(manager: &ScanManager, scan_id: &str) -> ScanStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = manager.status(scan_id).expect("status should exist");
            if st.state != "running" {
                return st;
            }
            assert!(Instant::now() < deadline, "scan timed out");
            thread::sleep(Duration::from_millis(5));
        }
    }

    async fn extract_error(err: AppError) -> (StatusCode, String) {
        let resp = err.into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("read error body");
        let val: serde_json::Value = serde_json::from_slice(&bytes).expect("parse error json");
        let code = val["error"]["code"]
            .as_str()
            .expect("error.code string")
            .to_string();
        (status, code)
    }

    fn scan_tree(root: &Path, root_dev: u64) -> ScanResult {
        let active = Arc::new(ActiveScan::new(
            "test".to_string(),
            root.to_str().unwrap().to_string(),
        ));
        match execute_scan(&active, root.to_owned(), root_dev) {
            ScanOutcome::Done(result) => result,
            ScanOutcome::Cancelled => panic!("unexpected cancellation"),
            ScanOutcome::Failed(msg) => panic!("scan failed: {msg}"),
        }
    }

    #[test]
    fn test_error_paths_keep_first_200_and_count_all() {
        let next = AtomicUsize::new(0);
        let mut errors = LocalErrors::new(&next);
        for i in 0..225 {
            errors.unreadable(|| format!("/dir/{i}"));
        }
        assert_eq!(errors.count, 225);
        let mut paths = Vec::new();
        errors.merge_paths_into(&mut paths);
        let expected: Vec<_> = (0..200).map(|i| format!("/dir/{i}")).collect();
        assert_eq!(paths, expected);
    }

    #[test]
    fn test_error_paths_merge_in_discovery_order_across_workers() {
        let next = AtomicUsize::new(0);
        let mut workers: [_; WORKER_COUNT] = std::array::from_fn(|_| LocalErrors::new(&next));
        for i in 0..260 {
            workers[i % WORKER_COUNT].unreadable(|| format!("/file/{i}"));
        }

        // 交替发现、反向退出，后退出的 worker 也应保留先发现的路径。
        let mut paths = Vec::new();
        let mut total = 0;
        for worker in workers.into_iter().rev() {
            total += worker.count;
            worker.merge_paths_into(&mut paths);
        }
        assert_eq!(total, 260);
        let expected: Vec<_> = (0..200).map(|i| format!("/file/{i}")).collect();
        assert_eq!(paths, expected);
    }

    #[test]
    fn test_entry_and_metadata_errors_record_different_paths() {
        let tmp = TempDir::new("entry_errors");
        let dir = tmp.path_str();
        let file = tmp.path.join("removed");
        fs::File::create(&file).unwrap();
        let entry = fs::read_dir(&tmp.path).unwrap().next().unwrap().unwrap();
        fs::remove_file(&file).unwrap();

        let next = AtomicUsize::new(0);
        let mut errors = LocalErrors::new(&next);
        assert!(entry_metadata(Err(io::Error::other("read entry")), &dir, &mut errors).is_none());
        assert!(entry_metadata(Ok(entry), &dir, &mut errors).is_none());
        assert_eq!(errors.count, 2);
        let mut paths = Vec::new();
        errors.merge_paths_into(&mut paths);
        assert_eq!(paths, [dir, file.to_str().unwrap().to_owned()]);
    }

    #[test]
    fn test_read_dir_error_in_scan_result_json() {
        let tmp = TempDir::new("removed_root");
        let (path, root, dev) = validate_root_path(&tmp.path_str()).unwrap();
        drop(tmp); // 校验通过后、worker 打开目录前，目录被移除。
        let result = scan_tree(&path, dev);
        assert_eq!(result.errors, 1);
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["error_paths"], serde_json::json!([root]));
    }

    #[test]
    fn test_cross_device_skip_only_increments_errors() {
        let tmp = TempDir::new("other_device");
        let subdir = tmp.path.join("subdir");
        fs::create_dir(&subdir).unwrap();
        let other_dev = fs::metadata(subdir).unwrap().dev().wrapping_add(1);
        let result = scan_tree(&tmp.path, other_dev);
        assert_eq!(result.dirs, 1);
        assert_eq!(result.errors, 1);
        assert!(result.error_paths.is_empty());
    }

    #[test]
    fn test_paths_shared_by_tree_rankings_and_cleanup_serialize_as_strings() {
        let tmp = TempDir::new("shared_paths");
        fs::create_dir(tmp.path.join(".cache")).unwrap();
        write_bytes(&tmp.path.join("server.log"), 128);
        let manager = ScanManager::new();
        let started = manager.start(&tmp.path_str()).unwrap();
        assert_eq!(wait_done(&manager, &started.scan_id).state, "done");
        let result = manager.result(&started.scan_id).unwrap();

        let dir = result.tree.children.iter().find(|c| c.is_dir).unwrap();
        let file = result.tree.children.iter().find(|c| !c.is_dir).unwrap();
        let ranked_dir = result
            .largest_dirs
            .iter()
            .find(|d| d.path == dir.path)
            .unwrap();
        assert!(Arc::ptr_eq(&dir.path, &ranked_dir.path));
        assert!(Arc::ptr_eq(&file.path, &result.largest_files[0].path));
        assert!(Arc::ptr_eq(
            &dir.path,
            &result.cleanup_groups[0].items[0].path
        ));
        assert!(Arc::ptr_eq(
            &file.path,
            &result.cleanup_groups[1].items[0].path
        ));

        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["root"], started.path);
        assert_eq!(json["error_paths"], serde_json::json!([]));
        assert_eq!(json["tree"]["path"], started.path);
        assert_eq!(json["largest_files"][0]["path"], file.path.as_ref());
        assert!(
            json["largest_dirs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d["path"].is_string())
        );
        assert_eq!(
            json["cleanup_groups"][0]["items"][0]["path"],
            dir.path.as_ref()
        );
        assert_eq!(
            json["cleanup_groups"][1]["items"][0]["path"],
            file.path.as_ref()
        );
    }

    #[test]
    fn test_repeated_pruning_keeps_file_totals_and_top_50() {
        let tmp = TempDir::new("repeated_pruning");
        for i in 0..150 {
            fs::File::create(tmp.path.join(format!("f{i:03}"))).unwrap();
        }
        let result = scan_tree(&tmp.path, fs::metadata(&tmp.path).unwrap().dev());
        let children = &result.tree.children;
        assert_eq!(children.len(), 16);
        assert_eq!(children[15].name, OTHER_LABEL);
        assert_eq!(children[15].files, 135);
        assert_files_invariant(&result.tree);
        assert_eq!(result.largest_files.len(), 50);
        for (i, item) in result.largest_files.iter().enumerate() {
            assert!(item.path.ends_with(&format!("/f{i:03}")));
        }
    }

    fn empty_file_tree(label: &str, dirs: usize, files_per_dir: usize) -> TempDir {
        let tmp = TempDir::new(label);
        for d in 0..dirs {
            let dir = tmp.path.join(format!("d{d}"));
            fs::create_dir(&dir).unwrap();
            for f in 0..files_per_dir {
                fs::File::create(dir.join(format!("f{f}"))).unwrap();
            }
        }
        tmp
    }

    #[test]
    #[ignore = "creates 20,000 files to measure scan throughput"]
    fn scan_benchmark_four_workers() {
        let tmp = empty_file_tree("benchmark", 100, 200);
        let dev = fs::metadata(&tmp.path).unwrap().dev();
        let start = Instant::now();
        let result = scan_tree(&tmp.path, dev);
        let elapsed = start.elapsed();
        println!(
            "files={} elapsed_ms={} files_per_minute={:.0}",
            result.files,
            elapsed.as_millis(),
            result.files as f64 * 60.0 / elapsed.as_secs_f64()
        );
        assert_eq!(result.files, 20_000);
        assert_eq!(result.errors, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "creates 131,072 files to measure Linux RSS"]
    fn scan_131k_files_memory_budget() {
        fn rss_bytes() -> usize {
            let pages: usize = fs::read_to_string("/proc/self/statm")
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse()
                .unwrap();
            // SAFETY: sysconf 只查询当前系统的页大小，无指针参数。
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            assert!(page_size > 0);
            pages * page_size as usize
        }

        let tmp = empty_file_tree("memory", 256, 512);
        let dev = fs::metadata(&tmp.path).unwrap().dev();
        let before = rss_bytes();
        let result = scan_tree(&tmp.path, dev);
        let after = rss_bytes();
        let delta = after as i64 - before as i64;
        println!(
            "files={} rss_before={} rss_after={} rss_delta_bytes={} ({:.2} MiB)",
            result.files,
            before,
            after,
            delta,
            delta as f64 / (1024.0 * 1024.0)
        );
        assert_eq!(result.files, 131_072);
        assert_eq!(result.errors, 0);
        assert!(delta < 80 * 1024 * 1024, "RSS increased by {delta} bytes");
    }
    #[test]
    fn test_full_scan_with_hardlinks_and_symlinks() {
        let tmp = TempDir::new("full");
        let a_path = tmp.path.join("a.bin");
        let a_hl = tmp.path.join("a_hardlink.bin");
        let b_path = tmp.path.join("sub1/b.bin");
        let c_path = tmp.path.join("sub1/nested/c.bin");
        let sub2 = tmp.path.join("sub2");
        fs::create_dir_all(&sub2).unwrap();

        write_bytes(&a_path, 8192);
        fs::hard_link(&a_path, &a_hl).unwrap();
        write_bytes(&b_path, 16384);
        write_bytes(&c_path, 4096);
        // 指向父目录的循环符号链接 + 指向文件的符号链接
        symlink(&tmp.path, sub2.join("loop_to_root")).unwrap();
        symlink(&a_path, sub2.join("link_to_a")).unwrap();

        let manager = ScanManager::new();
        let started = manager.start(&tmp.path_str()).expect("start scan");
        let status = wait_done(&manager, &started.scan_id);
        assert_eq!(status.state, "done");

        let result = manager.result(&started.scan_id).expect("scan result");
        assert_eq!(result.state, "done");
        assert_eq!(result.files, 3);
        assert_eq!(result.dirs, 4);
        assert_eq!(result.symlinks, 2);
        assert_eq!(result.hardlinks_deduped, 1);
        assert_eq!(result.errors, 0);
        assert_eq!(result.total_allocated, result.tree.size);
        assert_eq!(result.total_apparent, result.tree.apparent);
        assert_eq!(result.tree.files, result.files);

        // largest_files 按 size 降序且不含硬链接重复项
        assert_eq!(result.largest_files.len(), 3);
        for pair in result.largest_files.windows(2) {
            assert!(pair[0].size >= pair[1].size);
        }
        let hl_count = result
            .largest_files
            .iter()
            .filter(|f| f.path.ends_with("/a.bin") || f.path.ends_with("/a_hardlink.bin"))
            .count();
        assert_eq!(hl_count, 1);

        // largest_dirs 按 allocated 降序
        assert_eq!(result.largest_dirs.len(), 4);
        for pair in result.largest_dirs.windows(2) {
            assert!(pair[0].allocated >= pair[1].allocated);
        }
    }

    #[test]
    fn test_children_pruning_and_240_node_budget() {
        // 1) 单目录 25 个文件裁剪为 16 个（15 + "其他"）
        let tmp_flat = TempDir::new("prune_flat");
        for i in 1..=25usize {
            write_bytes(&tmp_flat.path.join(format!("file_{i:02}.dat")), i * 4096);
        }

        let manager = ScanManager::new();
        let started = manager.start(&tmp_flat.path_str()).unwrap();
        let st = wait_done(&manager, &started.scan_id);
        assert_eq!(st.state, "done");

        let res = manager.result(&started.scan_id).unwrap();
        assert_eq!(res.tree.children.len(), 16);
        let last = res.tree.children.last().unwrap();
        assert_eq!(last.name, OTHER_LABEL);
        assert!(last.path.ends_with("/…"));
        assert!(!last.is_dir);

        let sum_size: u64 = res.tree.children.iter().map(|c| c.size).sum();
        let sum_apparent: u64 = res.tree.children.iter().map(|c| c.apparent).sum();
        assert_eq!(sum_size, res.tree.size);
        assert_eq!(sum_apparent, res.tree.apparent);

        // 2) 多层宽树（> 300 节点）裁剪后严格 <= 240 节点
        let tmp_wide = TempDir::new("prune_wide");
        for d1 in 0..15usize {
            for d2 in 0..15usize {
                for f in 0..2usize {
                    write_bytes(
                        &tmp_wide.path.join(format!("d{d1:02}/s{d2:02}/f{f}.bin")),
                        4096,
                    );
                }
            }
        }

        let started_w = manager.start(&tmp_wide.path_str()).unwrap();
        let st_w = wait_done(&manager, &started_w.scan_id);
        assert_eq!(st_w.state, "done");

        let res_w = manager.result(&started_w.scan_id).unwrap();
        let total_nodes = count_nodes(&res_w.tree);
        assert!(
            total_nodes <= MAX_TREE_NODES,
            "expected <= {MAX_TREE_NODES} nodes, got {total_nodes}"
        );
        assert_eq!(res_w.tree.size, res_w.total_allocated);
        assert_eq!(res_w.tree.apparent, res_w.total_apparent);
    }

    #[tokio::test]
    async fn test_path_validation() {
        let tmp = TempDir::new("validate");
        let file_path = tmp.path.join("regular.txt");
        write_bytes(&file_path, 128);

        let manager = ScanManager::new();

        let (st, code) = extract_error(manager.start("relative/path").unwrap_err()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(code, "invalid_path");

        let (st, code) = extract_error(manager.start("").unwrap_err()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(code, "invalid_path");

        let (st, code) = extract_error(manager.start("/tmp/bad\0path").unwrap_err()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(code, "invalid_path");

        let missing = tmp.path.join("does_not_exist_12345");
        let (st, code) = extract_error(manager.start(missing.to_str().unwrap()).unwrap_err()).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(code, "file_not_found");

        let (st, code) =
            extract_error(manager.start(file_path.to_str().unwrap()).unwrap_err()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(code, "not_directory");
    }

    #[test]
    fn test_cancel_scan() {
        let tmp = TempDir::new("cancel");
        for d in 0..10usize {
            for f in 0..20usize {
                write_bytes(&tmp.path.join(format!("d{d}/f{f}.bin")), 1024);
            }
        }

        let manager = ScanManager::new();
        let started = manager.start(&tmp.path_str()).unwrap();
        manager.cancel(&started.scan_id).unwrap();

        let st = wait_done(&manager, &started.scan_id);
        assert!(
            st.state == "cancelled" || st.state == "done",
            "unexpected final state: {}",
            st.state
        );
    }

    #[tokio::test]
    async fn test_state_machine_dedup_and_eviction() {
        let manager = ScanManager::new();

        // 未知 id -> 404 scan_not_found
        for err in [
            manager.status("unknown_id").unwrap_err(),
            manager.result("unknown_id").unwrap_err(),
            manager.cancel("unknown_id").unwrap_err(),
        ] {
            let (st, code) = extract_error(err).await;
            assert_eq!(st, StatusCode::NOT_FOUND);
            assert_eq!(code, "scan_not_found");
        }

        // 构造运行中任务，测试 result -> 409 scan_running、同路径去重与并发上限 429 scan_busy
        let tmp1 = TempDir::new("sm1");
        let tmp2 = TempDir::new("sm2");
        let tmp3 = TempDir::new("sm3");
        let canon1 = fs::canonicalize(&tmp1.path)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let canon2 = fs::canonicalize(&tmp2.path)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        {
            let mut state = lock_unpoisoned(&manager.inner);
            state.active.push(Arc::new(ActiveScan::new(
                "running_id_1".to_string(),
                canon1.clone(),
            )));
        }

        let (st, code) = extract_error(manager.result("running_id_1").unwrap_err()).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(code, "scan_running");

        // 同路径去重：复用同一个 scan_id
        let dedup = manager.start(&tmp1.path_str()).unwrap();
        assert_eq!(dedup.scan_id, "running_id_1");
        assert_eq!(dedup.path, canon1);

        // 填满第 2 个并发槽位，第 3 个应返回 429 scan_busy
        {
            let mut state = lock_unpoisoned(&manager.inner);
            state.active.push(Arc::new(ActiveScan::new(
                "running_id_2".to_string(),
                canon2,
            )));
        }
        let (st, code) = extract_error(manager.start(&tmp3.path_str()).unwrap_err()).await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(code, "scan_busy");

        // 清理合成 running 任务，写入一个 cancelled 任务测试 409 scan_cancelled
        manager.finish_scan(FinishedScan {
            scan_id: "running_id_1".to_string(),
            root_path: "/tmp".to_string(),
            started_at_ms: 0,
            status: ScanStatus {
                scan_id: "running_id_1".to_string(),
                state: "cancelled",
                scanned_files: 0,
                scanned_dirs: 0,
                scanned_bytes: 0,
                elapsed_ms: 1,
                error: None,
            },
            result: None,
        });
        {
            let mut state = lock_unpoisoned(&manager.inner);
            state.active.clear();
        }

        let (st, code) = extract_error(manager.result("running_id_1").unwrap_err()).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(code, "scan_cancelled");
        // 已结束任务 cancel 应返回 Ok(())
        manager.cancel("running_id_1").unwrap();

        // 连续完成 5 个真实扫描，验证超过 4 个后最早完成的 id 被淘汰
        let mut ids = Vec::new();
        for i in 0..5usize {
            let d = TempDir::new(&format!("evict_{i}"));
            write_bytes(&d.path.join("x.bin"), 4096);
            let s = manager.start(&d.path_str()).unwrap();
            let final_st = wait_done(&manager, &s.scan_id);
            assert_eq!(final_st.state, "done");
            ids.push(s.scan_id);
        }

        let (st, code) = extract_error(manager.status(&ids[0]).unwrap_err()).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(code, "scan_not_found");

        for id in &ids[1..] {
            let s = manager.status(id).unwrap();
            assert_eq!(s.state, "done");
        }
    }

    fn assert_files_invariant(node: &TreeNode) {
        if !node.children.is_empty() {
            let child_sum: u64 = node.children.iter().map(|c| c.files).sum();
            assert_eq!(
                child_sum, node.files,
                "children files sum mismatch at {}",
                node.path
            );
            for child in &node.children {
                assert_files_invariant(child);
            }
        }
    }

    #[test]
    fn test_tree_node_files_aggregation() {
        let tmp = TempDir::new("files_agg");
        write_bytes(&tmp.path.join("a.txt"), 128);
        write_bytes(&tmp.path.join("sub/b.txt"), 256);
        write_bytes(&tmp.path.join("sub/c.txt"), 512);
        fs::create_dir_all(tmp.path.join("empty_dir")).unwrap();

        let manager = ScanManager::new();
        let started = manager.start(&tmp.path_str()).expect("start scan");
        let status = wait_done(&manager, &started.scan_id);
        assert_eq!(status.state, "done");

        let result = manager.result(&started.scan_id).expect("scan result");
        assert_eq!(result.files, 3);
        assert_eq!(result.tree.files, 3);
        assert_files_invariant(&result.tree);

        let a = result
            .tree
            .children
            .iter()
            .find(|c| c.name == "a.txt")
            .expect("a.txt node");
        assert!(!a.is_dir);
        assert_eq!(a.files, 1);

        let sub = result
            .tree
            .children
            .iter()
            .find(|c| c.name == "sub")
            .expect("sub node");
        assert!(sub.is_dir);
        assert_eq!(sub.files, 2);
        assert_eq!(sub.children.len(), 2);
        for name in ["b.txt", "c.txt"] {
            let leaf = sub
                .children
                .iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("{name} node"));
            assert!(!leaf.is_dir);
            assert_eq!(leaf.files, 1);
        }

        let empty_dir = result
            .tree
            .children
            .iter()
            .find(|c| c.name == "empty_dir")
            .expect("empty_dir node");
        assert!(empty_dir.is_dir);
        assert_eq!(empty_dir.files, 0);
    }

    #[test]
    fn test_prune_tree_budget_preserves_files() {
        // 1) prune_children: 20 file nodes -> 15 kept + "其他" (files == 5)
        let flat_children: Vec<TreeNode> = (1..=20u64)
            .map(|i| TreeNode {
                name: format!("f{i:02}"),
                path: format!("/r/f{i:02}").into(),
                size: (21 - i) * 100,
                apparent: (21 - i) * 100,
                files: 1,
                is_dir: false,
                children: Vec::new(),
            })
            .collect();
        let pruned_flat = prune_children("/r", flat_children);
        assert_eq!(pruned_flat.len(), MAX_CHILDREN_PER_DIR);
        let other = pruned_flat.last().unwrap();
        assert_eq!(other.name, OTHER_LABEL);
        assert_eq!(other.files, 5);
        assert_eq!(pruned_flat.iter().map(|c| c.files).sum::<u64>(), 20);

        // Helper to build synthetic nested tree with root files=10 and 4 child dirs (4, 3, 2, 1)
        let make_nested = || {
            let make_dir = |idx: u64, count: u64| {
                let leaves: Vec<TreeNode> = (0..count)
                    .map(|j| TreeNode {
                        name: format!("f{j}"),
                        path: format!("/root/d{idx}/f{j}").into(),
                        size: 100,
                        apparent: 100,
                        files: 1,
                        is_dir: false,
                        children: Vec::new(),
                    })
                    .collect();
                TreeNode {
                    name: format!("d{idx}"),
                    path: format!("/root/d{idx}").into(),
                    size: count * 100,
                    apparent: count * 100,
                    files: count,
                    is_dir: true,
                    children: leaves,
                }
            };
            TreeNode {
                name: "root".to_string(),
                path: Arc::from("/root"),
                size: 1000,
                apparent: 1000,
                files: 10,
                is_dir: true,
                children: vec![
                    make_dir(1, 4),
                    make_dir(2, 3),
                    make_dir(3, 2),
                    make_dir(4, 1),
                ],
            }
        };

        // 2) max_nodes = 5: root expands all 4 dirs, leaves truncated
        let t5 = prune_tree_budget(make_nested(), 5);
        assert_eq!(t5.files, 10);
        assert_eq!(t5.children.len(), 4);
        assert_eq!(
            t5.children.iter().map(|c| c.files).collect::<Vec<_>>(),
            vec![4, 3, 2, 1]
        );
        assert_files_invariant(&t5);

        // 3) max_nodes = 4 (budget >= 2 "其他" merge): keeps 2 dirs (4, 3) + "其他" (files == 3)
        let t4 = prune_tree_budget(make_nested(), 4);
        assert_eq!(t4.files, 10);
        assert_eq!(t4.children.len(), 3);
        assert_eq!(t4.children[0].files, 4);
        assert_eq!(t4.children[1].files, 3);
        assert_eq!(t4.children[2].name, OTHER_LABEL);
        assert_eq!(t4.children[2].files, 3);
        assert_files_invariant(&t4);

        // 4) max_nodes = 1: children cleared, root.files preserved
        let t1 = prune_tree_budget(make_nested(), 1);
        assert!(t1.children.is_empty());
        assert_eq!(t1.files, 10);
    }

    #[test]
    fn test_execute_scan_cleanup_groups_end_to_end() {
        let tmp = TempDir::new("cleanup_e2e");
        write_bytes(&tmp.path.join("__pycache__/mod.pyc"), 2048);
        write_bytes(&tmp.path.join("app/node_modules/pkg/index.js"), 4096);
        write_bytes(&tmp.path.join("app/node_modules/pkg/dist/bundle.js"), 4096);
        write_bytes(&tmp.path.join("app/node_modules/debug.log"), 1024);
        write_bytes(&tmp.path.join("logs/server.log"), 3072);
        write_bytes(&tmp.path.join(".venv/lib/site.py"), 512);
        write_bytes(&tmp.path.join("src/main.rs"), 256);

        let manager = ScanManager::new();
        let started = manager.start(&tmp.path_str()).expect("start scan");
        let status = wait_done(&manager, &started.scan_id);
        assert_eq!(status.state, "done");

        let result = manager.result(&started.scan_id).expect("scan result");
        let group_ids: Vec<&str> = result.cleanup_groups.iter().map(|g| g.id).collect();
        assert_eq!(group_ids, vec!["cache", "build", "toolchain", "code"]);

        let cache = &result.cleanup_groups[0];
        assert_eq!(cache.item_count, 1);
        assert_eq!(cache.items[0].name, "__pycache__");
        assert!(cache.items[0].is_dir);
        assert_eq!(cache.items[0].files, 1);
        assert_eq!(
            cache.items[0].allocated,
            fs::metadata(tmp.path.join("__pycache__/mod.pyc"))
                .unwrap()
                .blocks()
                .saturating_mul(512)
        );

        let build = &result.cleanup_groups[1];
        assert_eq!(build.item_count, 1);
        assert_eq!(build.items[0].name, "node_modules");
        assert!(build.items[0].is_dir);
        assert_eq!(build.items[0].files, 3);
        let nm_expected = [
            "app/node_modules/pkg/index.js",
            "app/node_modules/pkg/dist/bundle.js",
            "app/node_modules/debug.log",
        ]
        .iter()
        .map(|rel| {
            fs::metadata(tmp.path.join(rel))
                .unwrap()
                .blocks()
                .saturating_mul(512)
        })
        .sum::<u64>();
        assert_eq!(build.items[0].allocated, nm_expected);
        assert_eq!(build.total_allocated, nm_expected);

        let toolchain = &result.cleanup_groups[2];
        assert_eq!(toolchain.item_count, 1);
        assert_eq!(toolchain.items[0].name, ".venv");
        assert_eq!(toolchain.items[0].files, 1);

        let code = &result.cleanup_groups[3];
        assert_eq!(code.item_count, 1);
        assert_eq!(code.items[0].name, "server.log");
        assert!(!code.items[0].is_dir);
        assert_eq!(code.items[0].files, 1);
        assert!(
            !code
                .items
                .iter()
                .any(|item| item.path.contains("node_modules"))
        );
    }
}
