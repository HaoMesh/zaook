use super::{
    AppError, Path, ScanResult, StatusCode, TreeNode, bad, error, lock_unpoisoned,
    vault::{Bin, NAME, Original, Stamp, Vault},
};
use crate::{
    api::{ApiResponse, AppState, json_body},
    auth::{now_unix, random_hex},
    db::Db,
    hub::{Access, user_access},
    hub_common::encode,
    resource_scope,
};
use axum::{
    Json, Router,
    extract::rejection::JsonRejection,
    routing::{get, post},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};

const DAY: i64 = 86400;
const BATCH: usize = 500;
const MAX_ACTIVE: usize = 1000;
const DEFAULT_RECYCLE_DAYS: i64 = 30;
pub(crate) const RECYCLE_SUFFIX: &str = ".recycle.json";

// One process-wide gate for all quarantine and recycle operations. File
// deletions are synchronous (`spawn_blocking`), so they cannot share the
// per-request `Access` that holds `Vault::gate`.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static STATE: RwLock<Option<AppState>> = RwLock::new(None);

fn set_state(state: Option<AppState>) {
    *STATE.write().unwrap_or_else(|e| e.into_inner()) = state;
}

fn state() -> Option<AppState> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
pub(crate) fn set_recycle_state(state: Option<AppState>) {
    set_state(state);
}

pub(crate) fn recycle_enabled() -> bool {
    state().is_some_and(|s| s.modules.is_enabled("files"))
}

pub(crate) fn quarantine_routes() -> Router<AppState> {
    Router::new()
        .route("/files/quarantine", get(list).post(store))
        .route("/files/quarantine/plan", post(plan))
        .route("/files/quarantine/restore", post(restore))
        .route("/files/quarantine/purge", post(purge))
        .route("/files/quarantine/retention", post(retention))
}

type Body<T> = Result<Json<T>, JsonRejection>;
type Response<T> = Result<Json<ApiResponse<T>>, AppError>;

fn state_vault(state: &AppState) -> Result<Arc<Vault>, AppError> {
    state
        .diskscan
        .vault
        .clone()
        .ok_or_else(|| AppError::Internal("quarantine not configured".into()))
}

fn vault(access: &Access) -> Result<Arc<Vault>, AppError> {
    state_vault(&access.state)
}

// Matches Vault::register's data_dir resolution so the sidecar directory is
// always the same `.zaook-quarantine` that Vault::open pins.
fn recycle_dir(state: &AppState) -> Result<PathBuf, AppError> {
    let data_dir = state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or(super::Path::new("."));
    let absolute = if data_dir.as_os_str().is_empty() {
        std::env::current_dir()?
    } else {
        std::path::absolute(data_dir)?
    };
    let data = match fs::canonicalize(&absolute) {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => absolute,
        Err(e) => return Err(e.into()),
    };
    Ok(data.join(NAME))
}

fn conflict(message: &'static str) -> AppError {
    AppError::api(StatusCode::CONFLICT, "quarantine_conflict", message)
}

fn confirm(yes: bool) -> Result<(), AppError> {
    if !yes {
        return Err(bad("confirm_required"));
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| AppError::Internal(format!("quarantine: {e}")))?
}

async fn authorize(access: &Access, path: &str) -> Result<(), AppError> {
    if !access.allows("files.write") || !access.state.modules.is_enabled("files") {
        return Err(resource_scope::forbidden());
    }
    resource_scope::check_resource_access(
        &access.state.db,
        access.user_id,
        &access.role,
        "files",
        path,
        "manage",
    )
    .await
}

async fn days(db: &Db, owner: i64) -> Result<u16, AppError> {
    db.with_conn(move |c| {
        Ok(c.query_row(
            "SELECT days FROM disk_retention WHERE user_id = ?",
            [owner],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    days: u16,
    confirm: bool,
}

async fn retention(access: Access, payload: Body<Policy>) -> Response<Value> {
    let body = json_body(payload)?;
    confirm(body.confirm)?;
    if body.days > 365 {
        return Err(bad("bad_request"));
    }
    let _guard = GATE.lock().await;
    let owner = access.user_id;
    let result = access.state.db.with_conn(move |c| {
        let tx = c.unchecked_transaction()?;
        tx.execute("INSERT INTO disk_retention(user_id, days) VALUES (?1,?2) ON CONFLICT(user_id) DO UPDATE SET days=excluded.days", params![owner, body.days])?;
        // Turning it back on never silently re-enrols previously stored items.
        if body.days == 0 {
            tx.execute("UPDATE disk_quarantine SET expires_at=NULL WHERE user_id=? AND status='stored'", [owner])?;
        }
        tx.commit()?;
        Ok(())
    }).await;
    access
        .audit(
            "files.quarantine_retention",
            "",
            if result.is_ok() { "success" } else { "failure" },
            json!({"days":body.days}),
        )
        .await;
    result?;
    Ok(Json(ApiResponse {
        data: json!({"ok": true}),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRequest {
    scan_id: String,
    paths: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Planned {
    path: String,
    stamp: Stamp,
}

#[derive(Serialize)]
struct Plan {
    scan_id: String,
    days: u16,
    items: Vec<Planned>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    scan_id: String,
    items: Vec<Planned>,
    confirm: bool,
    days: u16,
}

fn tree_size(node: &TreeNode, path: &str) -> Option<u64> {
    if node.path.as_ref() == path {
        return Some(node.size);
    }
    node.children
        .iter()
        .find_map(|child| tree_size(child, path))
}

fn scan_size(report: &ScanResult, path: &str) -> Option<u64> {
    if super::cleanup::is_protected_path(path, &report.root)
        || !Path::new(path).starts_with(&report.root)
    {
        return None;
    }
    report
        .cleanup_groups
        .iter()
        .flat_map(|g| &g.items)
        .find(|i| i.path.as_ref() == path)
        .map(|i| i.allocated)
        .or_else(|| {
            report
                .largest_files
                .iter()
                .find(|i| i.path.as_ref() == path)
                .map(|i| i.size)
        })
        .or_else(|| {
            report
                .largest_dirs
                .iter()
                .find(|i| i.path.as_ref() == path)
                .map(|i| i.allocated)
        })
        .or_else(|| tree_size(&report.tree, path))
}

fn check_batch(paths: &[&str]) -> Result<(), AppError> {
    if !(1..=BATCH).contains(&paths.len()) {
        return Err(bad("bad_request"));
    }
    let set: HashSet<_> = paths.iter().copied().collect();
    if set.len() != paths.len()
        || paths.iter().any(|path| {
            path.match_indices('/')
                .any(|(n, _)| set.contains(&path[..n]))
        })
    {
        return Err(conflict("不能重复选择同一路径或同时隔离父子项。"));
    }
    Ok(())
}

async fn selection(access: &Access, scan_id: &str, paths: Vec<&str>) -> Result<Vec<u64>, AppError> {
    check_batch(&paths)?;
    let root = vault(access)?;
    for path in &paths {
        root.check_original(path)?;
        authorize(access, path).await?;
    }
    let scans = lock_unpoisoned(&access.state.diskscan.inner);
    let report = scans
        .finished
        .iter()
        .find(|s| s.scan_id == scan_id)
        .and_then(|s| s.result.as_ref())
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "scan_not_found"))?;
    paths
        .iter()
        .map(|p| scan_size(report, p).ok_or_else(|| bad("invalid_path")))
        .collect()
}

async fn plan(access: Access, payload: Body<PlanRequest>) -> Response<Plan> {
    let body = json_body(payload)?;
    selection(
        &access,
        &body.scan_id,
        body.paths.iter().map(String::as_str).collect(),
    )
    .await?;
    let items = blocking(move || {
        body.paths
            .into_iter()
            .map(|path| {
                let stamp = Original::open(&path)?.stamp()?;
                Ok(Planned { path, stamp })
            })
            .collect()
    })
    .await?;
    Ok(Json(ApiResponse {
        data: Plan {
            scan_id: body.scan_id,
            days: days(&access.state.db, access.user_id).await?,
            items,
        },
    }))
}

#[derive(Clone, Serialize)]
struct Entry {
    id: String,
    original: String,
    allocated: i64,
    created_at: i64,
    expires_at: Option<i64>,
    status: String,
    updated_at: i64,
    before_bytes: Option<i64>,
    after_bytes: Option<i64>,
    error: Option<String>,
    #[serde(skip)]
    stamp: String,
}

const COLUMNS: &str = "id,original,allocated,created_at,expires_at,status,updated_at,before_bytes,after_bytes,error,stamp";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: r.get(0)?,
        original: r.get(1)?,
        allocated: r.get(2)?,
        created_at: r.get(3)?,
        expires_at: r.get(4)?,
        status: r.get(5)?,
        updated_at: r.get(6)?,
        before_bytes: r.get(7)?,
        after_bytes: r.get(8)?,
        error: r.get(9)?,
        stamp: r.get(10)?,
    })
}

#[derive(Serialize)]
struct Inventory {
    days: u16,
    can_write: bool,
    items: Vec<Entry>,
}

async fn list(access: Access) -> Response<Inventory> {
    let owner = access.user_id;
    let db = &access.state.db;
    let mut entries = db.with_conn(move |c| {
        let mut stmt = c.prepare(&format!("SELECT {COLUMNS} FROM disk_quarantine
             WHERE user_id=?1 AND (status NOT IN ('purged','expired','restored') OR id IN (
                 SELECT id FROM disk_quarantine WHERE user_id=?1 AND status IN ('purged','expired','restored')
                 ORDER BY updated_at DESC,rowid DESC LIMIT 20)) ORDER BY updated_at DESC,rowid DESC"))?;
        Ok(stmt.query_map([owner],row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await?;
    // Plain file deletions use sidecar manifests in the same vault; expose
    // them through the existing quarantine inventory and restore/purge routes.
    let st = access.state.clone();
    entries.extend(
        blocking(move || recycle_entries(&st))
            .await?
            .into_iter()
            .map(|(_, item)| item),
    );
    let items = if resource_scope::allowed_resource_ids(db, owner, &access.role, "files")
        .await?
        .is_none()
    {
        entries
    } else {
        let mut allowed = Vec::new();
        for item in entries {
            if resource_scope::is_resource_allowed(
                db,
                owner,
                &access.role,
                "files",
                &item.original,
                "read",
            )
            .await?
            {
                allowed.push(item);
            }
        }
        allowed
    };
    Ok(Json(ApiResponse {
        data: Inventory {
            days: days(db, owner).await?,
            can_write: access.allows("files.write"),
            items,
        },
    }))
}

// ---------------------------------------------------------------------------
// Recycle bin for plain file deletions. Uses the same Vault/Bin paths, Stamp
// identity and expiry worker as scan-based quarantine. Sidecar manifests are
// created exclusively before rename, so no existing quarantined item is ever
// overwritten, and unfinished moves remain visible for recovery.
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(crate) struct RecycleMeta {
    pub(crate) id: String,
    pub(crate) original: String,
    pub(crate) size: u64,
    pub(crate) created_at: i64,
    pub(crate) expires_at: Option<i64>,
    pub(crate) stamp: String,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn recycle_meta_path(dir: &super::Path, id: &str) -> Result<PathBuf, AppError> {
    if !valid_id(id) {
        return Err(bad("invalid_path"));
    }
    Ok(dir.join(format!("{id}{RECYCLE_SUFFIX}")))
}

fn create_manifest(path: &super::Path, bytes: &[u8]) -> Result<(), AppError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                conflict("回收站中已存在该隔离项，未覆盖。")
            } else {
                tracing::error!(error = %e, "recycle manifest failed");
                AppError::api(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "file_io_error",
                    rust_i18n::t!("files.file_io_error").to_string(),
                )
            }
        })?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn recycle_entry(dir: &super::Path, id: &str) -> Result<Option<(RecycleMeta, Entry)>, AppError> {
    let path = recycle_meta_path(dir, id)?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(AppError::from(e)),
    };
    let meta: RecycleMeta = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Internal("corrupt recycle manifest".into()))?;
    let entry = Entry {
        id: meta.id.clone(),
        original: meta.original.clone(),
        allocated: i64::try_from(meta.size).map_err(|_| conflict("隔离对象大小超出存储范围"))?,
        created_at: meta.created_at,
        expires_at: meta.expires_at,
        status: "stored".into(),
        updated_at: meta.created_at,
        before_bytes: None,
        after_bytes: None,
        error: None,
        stamp: meta.stamp.clone(),
    };
    Ok(Some((meta, entry)))
}

fn recycle_entries_in(dir: &super::Path) -> Result<Vec<(RecycleMeta, Entry)>, AppError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(AppError::from(e)),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_suffix(RECYCLE_SUFFIX) else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        if let Some(item) = recycle_entry(dir, id)? {
            out.push(item);
        }
    }
    out.sort_by(|a, b| {
        b.1.created_at
            .cmp(&a.1.created_at)
            .then_with(|| b.0.id.cmp(&a.0.id))
    });
    Ok(out)
}

fn recycle_entries(state: &AppState) -> Result<Vec<(RecycleMeta, Entry)>, AppError> {
    recycle_entries_in(&recycle_dir(state)?)
}

pub(crate) fn recycle_put(raw: &str) -> Result<String, AppError> {
    let id = random_hex(16);
    recycle_put_as(&id, raw)?;
    Ok(id)
}

pub(crate) fn recycle_put_as(id: &str, raw: &str) -> Result<(), AppError> {
    if !valid_id(id) {
        return Err(bad("invalid_path"));
    }
    let _guard = GATE.blocking_lock();
    let state = state().ok_or_else(|| AppError::Internal("quarantine not configured".into()))?;
    let root = state_vault(&state)?;
    root.check_original(raw)?;
    let dir = recycle_dir(&state)?;
    let bin = root.open(true)?;
    let original = Original::open(raw)?;
    let stamp = original.stamp()?;
    let meta_path = recycle_meta_path(&dir, id)?;
    if bin.exists(id)? || meta_path.exists() {
        return Err(conflict("回收站中已存在该隔离项，未覆盖。"));
    }
    let existing = recycle_entries_in(&dir)?;
    if existing.len() >= MAX_ACTIVE {
        return Err(conflict("隔离区最多保留 1000 项，请先恢复或清除部分对象。"));
    }
    if existing.iter().any(|(meta, _)| meta.original == raw) {
        return Err(conflict("该路径已在回收站中。"));
    }
    let at = now_unix();
    let meta = RecycleMeta {
        id: id.into(),
        original: raw.into(),
        size: stamp.size,
        created_at: at,
        expires_at: Some(at + DEFAULT_RECYCLE_DAYS * DAY),
        stamp: encode(&stamp)?,
    };
    let bytes = serde_json::to_vec(&meta).map_err(|_| bad("invalid_path"))?;
    create_manifest(&meta_path, &bytes)?;
    let result = bin.preflight(&original, stamp).and_then(|_| {
        let updated = bin.put(id, &original, stamp)?;
        if !bin.exists(id)? {
            return Err(conflict("隔离对象状态不一致，请检查清单。"));
        }
        let updated_meta = RecycleMeta {
            stamp: encode(&updated)?,
            ..meta
        };
        let updated_bytes = serde_json::to_vec(&updated_meta).map_err(|_| bad("invalid_path"))?;
        fs::write(&meta_path, &updated_bytes).map_err(AppError::from)?;
        Ok(())
    });
    if let Err(e) = result {
        let _ = fs::remove_file(&meta_path);
        return Err(e);
    }
    Ok(())
}

fn recycle_apply(id: &str, op: Op) -> Result<(), AppError> {
    let _guard = GATE.blocking_lock();
    let state = state().ok_or_else(|| AppError::Internal("quarantine not configured".into()))?;
    let root = state_vault(&state)?;
    let dir = recycle_dir(&state)?;
    let Some((_, mut item)) = recycle_entry(&dir, id)? else {
        return Err(error(StatusCode::NOT_FOUND, "file_not_found"));
    };
    let bin = root.open(false)?;
    act(&bin, op, &mut item)?;
    fs::remove_file(recycle_meta_path(&dir, id)?).map_err(AppError::from)?;
    Ok(())
}

pub(crate) fn recycle_restore(id: &str) -> Result<(), AppError> {
    recycle_apply(id, Op::Restore)
}

async fn recycle_apply_locked(
    access: &Access,
    root: &Arc<Vault>,
    item: &Entry,
    op: Op,
) -> Result<(), AppError> {
    let dir = recycle_dir(&access.state)?;
    let id = item.id.clone();
    let original = item.original.clone();
    let mut item = Entry::clone(item);
    let open = root.clone();
    let result = blocking(move || Ok(act(&open.open(false)?, op, &mut item))).await?;
    if result.is_ok() {
        let path = recycle_meta_path(&dir, &id)?;
        blocking(move || fs::remove_file(path).map_err(AppError::from)).await?;
    }
    access
        .audit(
            op.action(),
            &original,
            if result.is_ok() { "success" } else { "failure" },
            json!({"id":id,"recycle":true}),
        )
        .await;
    result
}

async fn recycle_sweep(state: &AppState) -> Result<(), AppError> {
    let root = state_vault(state)?;
    let _guard = GATE.lock().await;
    let dir = recycle_dir(state)?;
    let db = state.db.clone();
    let policy = db
        .with_conn(move |c| {
            Ok(
                c.query_row("SELECT MAX(days) FROM disk_retention", [], |r| {
                    r.get::<_, Option<i64>>(0)
                })
                .optional()?
                .flatten(),
            )
        })
        .await?;
    let effective_days = policy.unwrap_or(DEFAULT_RECYCLE_DAYS);
    let now = now_unix();
    blocking(move || {
        let items = recycle_entries_in(&dir)?;
        if items.is_empty() {
            return Ok(());
        }
        let bin = root.open(false)?;
        for (meta, mut item) in items {
            let Some(expires) = (effective_days > 0).then(|| {
                meta.created_at
                    .saturating_add(effective_days.saturating_mul(DAY))
            }) else {
                continue;
            };
            if expires > now || expires < meta.created_at.saturating_add(DAY) {
                continue;
            }
            match act(&bin, Op::Expire, &mut item) {
                Ok(()) => {
                    let _ = fs::remove_file(recycle_meta_path(&dir, &meta.id)?);
                }
                Err(e) => tracing::warn!(id = %meta.id, code = e.code(), "回收站过期清理未完成"),
            }
        }
        Ok(())
    })
    .await
}

// A committed intent always precedes rename/unlink. Unfinished operations are
// visible for recovery, never selected by the automatic worker.
async fn journal(db: &Db, owner: i64, item: &Entry) -> Result<(), AppError> {
    let id = item.id.clone();
    let original = item.original.clone();
    let stamp = item.stamp.clone();
    let allocated = item.allocated;
    let at = item.created_at;
    let expires = item.expires_at;
    db.with_conn(move |c| {
        c.execute("INSERT INTO disk_quarantine(id,user_id,original,stamp,allocated,created_at,updated_at,expires_at,status) VALUES (?1,?2,?3,?4,?5,?6,?6,?7,'moving')",params![id,owner,original,stamp,allocated,at,expires])?;
        Ok(())
    }).await
}

async fn finish(db: &Db, owner: i64, item: Entry) -> Result<(), AppError> {
    db.with_conn(move |c| {
        c.execute("UPDATE disk_quarantine SET status=?1,stamp=?2,updated_at=?3,before_bytes=?4,after_bytes=?5,error=?6 WHERE user_id=?7 AND id=?8", params![item.status,item.stamp,now_unix(),item.before_bytes,item.after_bytes,item.error,owner,item.id])?;
        Ok(())
    }).await
}

#[derive(Clone, Copy)]
enum Op {
    Put,
    Restore,
    Purge,
    Expire,
}
impl Op {
    fn action(self) -> &'static str {
        match self {
            Self::Put => "files.quarantine",
            Self::Restore => "files.quarantine_restore",
            Self::Purge => "files.quarantine_purge",
            Self::Expire => "files.quarantine_expire",
        }
    }
    fn status(self) -> &'static str {
        match self {
            Self::Put => "stored",
            Self::Restore => "restored",
            Self::Purge => "purged",
            Self::Expire => "expired",
        }
    }
}

fn act(bin: &Bin, op: Op, item: &mut Entry) -> Result<(), AppError> {
    let stamp: Stamp = serde_json::from_str(&item.stamp).map_err(|_| bad("invalid_path"))?;
    item.before_bytes = Some(bin.available()?);
    match op {
        Op::Put => {
            item.stamp = encode(&bin.put(&item.id, &Original::open(&item.original)?, stamp)?)?
        }
        Op::Restore => bin.restore(&item.id, stamp, &Original::open(&item.original)?)?,
        Op::Purge | Op::Expire => bin.purge(&item.id, stamp, matches!(op, Op::Expire))?,
    }
    if bin.exists(&item.id)? != matches!(op, Op::Put) {
        return Err(conflict("隔离对象状态不一致，请检查清单。"));
    }
    Ok(())
}

async fn perform(access: &Access, bin: Arc<Bin>, mut item: Entry, op: Op) -> Result<(), AppError> {
    let db = &access.state.db;
    let owner = access.user_id;
    if matches!(op, Op::Put) {
        journal(db, owner, &item).await?;
    } else {
        let id = item.id.clone();
        let status = if matches!(op, Op::Restore) {
            "restoring"
        } else {
            "purging"
        };
        db.with_conn(move |c| {
            c.execute(
                "UPDATE disk_quarantine SET status=?1,updated_at=?2 WHERE user_id=?3 AND id=?4",
                params![status, now_unix(), owner, id],
            )?;
            Ok(())
        })
        .await?;
    }
    let (item, result, absent) = blocking(move || {
        item.before_bytes = None;
        item.after_bytes = None;
        let result = act(&bin, op, &mut item);
        let absent =
            result.is_err() && matches!(op, Op::Put) && matches!(bin.exists(&item.id), Ok(false));
        if item.before_bytes.is_some() {
            item.after_bytes = bin.available().ok();
        }
        item.error = result.as_ref().err().map(AppError::public_message);
        item.status = if result.is_ok() {
            op.status()
        } else if matches!(op, Op::Restore) && item.status == "stored" {
            "stored"
        } else {
            "failed"
        }
        .into();
        Ok((item, result, absent))
    })
    .await?;
    let detail = json!({"id":item.id, "before_bytes": item.before_bytes, "after_bytes":item.after_bytes, "error":item.error});
    let target = item.original.clone();
    if absent {
        db.with_conn(move |c| {
            c.execute(
                "DELETE FROM disk_quarantine WHERE id=?1 AND user_id=?2 AND status='moving'",
                params![item.id, owner],
            )?;
            Ok(())
        })
        .await?;
    } else {
        finish(db, owner, item).await?;
    }
    access
        .audit(
            op.action(),
            &target,
            if result.is_ok() { "success" } else { "failure" },
            detail,
        )
        .await;
    result
}

async fn put_batch(access: Access, body: Store) -> Result<(), AppError> {
    let root = vault(&access)?;
    let _guard = GATE.lock().await;
    let sizes = selection(
        &access,
        &body.scan_id,
        body.items.iter().map(|i| i.path.as_str()).collect(),
    )
    .await?;
    let owner = access.user_id;
    let db = &access.state.db;
    if days(db, owner).await? != body.days {
        return Err(conflict("过期计划已变更，请重新确认。"));
    }
    let active: i64 = db.with_conn(move |c| Ok(c.query_row("SELECT COUNT(*) FROM disk_quarantine WHERE user_id=? AND status NOT IN ('purged','expired','restored')", [owner], |r| r.get(0))?)).await?;
    if active > (MAX_ACTIVE - sizes.len()) as i64 {
        return Err(conflict("隔离区最多保留 1000 项，请先恢复或清除部分对象。"));
    }
    let open = root.clone();
    let (bin, items) = blocking(move || {
        let bin = Arc::new(open.open(true)?);
        for item in &body.items {
            bin.preflight(&Original::open(&item.path)?, item.stamp)?;
        }
        Ok((bin, body.items))
    })
    .await?;
    for (item, allocated) in items.into_iter().zip(sizes) {
        authorize(&access, &item.path).await?;
        let at = now_unix();
        let entry = Entry {
            id: random_hex(16),
            original: item.path,
            allocated: i64::try_from(allocated)
                .map_err(|_| conflict("隔离对象大小超出存储范围"))?,
            stamp: encode(&item.stamp)?,
            created_at: at,
            updated_at: at,
            expires_at: (body.days > 0).then_some(at + i64::from(body.days) * DAY),
            status: "moving".into(),
            before_bytes: None,
            after_bytes: None,
            error: None,
        };
        perform(&access, bin.clone(), entry, Op::Put).await?;
    }
    Ok(())
}

// Finish journal writes even if the client navigates away mid-operation.
async fn execute(
    job: impl Future<Output = Result<(), AppError>> + Send + 'static,
) -> Response<Value> {
    tokio::spawn(job)
        .await
        .map_err(|e| AppError::Internal(format!("quarantine task: {e}")))??;
    Ok(Json(ApiResponse {
        data: json!({"ok":true}),
    }))
}

async fn store(access: Access, payload: Body<Store>) -> Response<Value> {
    let body = json_body(payload)?;
    confirm(body.confirm)?;
    execute(put_batch(access, body)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: String,
    confirm: bool,
}

async fn restore(access: Access, payload: Body<Target>) -> Response<Value> {
    let body = json_body(payload)?;
    confirm(body.confirm)?;
    execute(change(access, body.id, Op::Restore)).await
}

async fn purge(access: Access, payload: Body<Target>) -> Response<Value> {
    let body = json_body(payload)?;
    confirm(body.confirm)?;
    execute(change(access, body.id, Op::Purge)).await
}

async fn change(access: Access, id: String, op: Op) -> Result<(), AppError> {
    let root = vault(&access)?;
    let _guard = GATE.lock().await;
    change_locked(&access, &root, id, op).await
}

async fn change_locked(
    access: &Access,
    root: &Arc<Vault>,
    id: String,
    op: Op,
) -> Result<(), AppError> {
    let db = &access.state.db;
    let owner = access.user_id;
    let lookup = id.clone();
    let stored = db.with_conn(move |c| Ok(c.query_row(&format!("SELECT {COLUMNS} FROM disk_quarantine WHERE user_id=?1 AND id=?2 AND status NOT IN ('restored','purged','expired')"),params![owner,lookup],row).optional()?)).await?;
    let (item, recycled) = match stored {
        Some(item) => (item, false),
        None => {
            let st = access.state.clone();
            let entry = blocking(move || {
                recycle_entries(&st)
                    .map(|items| items.into_iter().find(|(m, _)| m.id == id).map(|(_, e)| e))
            })
            .await?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "file_not_found"))?;
            (entry, true)
        }
    };
    if recycled {
        root.check_original(&item.original)?;
        authorize(access, &item.original).await?;
        return recycle_apply_locked(access, root, &item, op).await;
    }
    if matches!(op, Op::Expire)
        && (item.status != "stored"
            || item
                .expires_at
                .is_none_or(|ts| ts < item.created_at.saturating_add(DAY) || ts > now_unix())
            || days(db, owner).await? == 0)
    {
        return Ok(());
    }
    root.check_original(&item.original)?;
    authorize(access, &item.original).await?;
    let open = root.clone();
    let bin = blocking(move || open.open(false)).await?;
    // A crash may occur after the filesystem commit but before the final
    // journal write. A repeated manual operation may acknowledge that result,
    // never recreate a missing object or delete anything at the original path.
    if !matches!(op, Op::Expire) && item.status != "stored" {
        let key = item.id.clone();
        let original = item.original.clone();
        let stamp: Stamp = serde_json::from_str(&item.stamp).map_err(|_| bad("invalid_path"))?;
        let (bin, missing) = blocking(move || {
            let missing = !bin.exists(&key)?;
            if missing && matches!(op, Op::Restore) {
                Original::open(&original)?.verify_identity(stamp)?;
            }
            Ok((bin, missing))
        })
        .await?;
        if missing {
            let mut item = item;
            item.status = op.status().to_owned();
            item.error = Some("隔离对象已不在库中，已核销中断记录；未执行新的文件操作。".into());
            item.before_bytes = None;
            item.after_bytes = None;
            access
                .audit(
                    op.action(),
                    &item.original,
                    "success",
                    json!({"id":item.id,"reconciled":true}),
                )
                .await;
            return finish(db, owner, item).await;
        }
        return perform(access, Arc::new(bin), item, op).await;
    }
    perform(access, Arc::new(bin), item, op).await
}

async fn sweep(state: &AppState) -> Result<(), AppError> {
    if !state.modules.is_enabled("files") {
        return Ok(());
    }
    let now = now_unix();
    let mut cursor = 0i64;
    loop {
        let batch = state.db.with_conn(move |c| {
            let mut query = c.prepare("SELECT q.rowid,q.user_id,q.id FROM disk_quarantine q JOIN disk_retention p ON p.user_id=q.user_id WHERE q.rowid>?1 AND q.status='stored' AND q.expires_at<=?2 AND p.days>0 ORDER BY q.rowid LIMIT 64")?;
            Ok(query.query_map(params![cursor,now], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
        }).await?;
        if batch.is_empty() {
            recycle_sweep(state).await?;
            return Ok(());
        }
        for (rowid, owner, id) in batch {
            cursor = rowid;
            if !state.modules.is_enabled("files") {
                return Ok(());
            }
            let Some(root) = &state.diskscan.vault else {
                return Err(AppError::Internal("quarantine not configured".into()));
            };
            let _guard = GATE.lock().await;
            let access = user_access(state, owner).await?;
            if let Err(e) = change_locked(&access, root, id, Op::Expire).await {
                tracing::warn!(owner, code = e.code(), "隔离区过期清理未完成");
            }
        }
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;

pub(crate) fn spawn_retention(state: AppState) {
    // In tests, synthetic AppState instances are created across many parallel
    // cases; only the recycle fixture may publish the process-wide gate.
    #[cfg(not(test))]
    set_state(Some(state.clone()));
    #[cfg(test)]
    let _ = &state;
    tokio::spawn(async move {
        loop {
            if let Err(e) = sweep(&state).await {
                tracing::warn!(code = e.code(), "隔离区计划检查失败");
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
}
