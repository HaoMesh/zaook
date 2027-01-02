//! Isolated rehearsals never call the live restore, database clients or service commands.
use super::*;
use axum::{http::header, response::IntoResponse};
use std::time::Duration;

mod check;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/backups/drills", get(history))
        .route("/backups/drills/{id}/download", get(download_report))
        .route("/backups/{id}/drill", post(run_now))
        .route("/backups/{id}/drill-schedule", post(schedule))
}

#[derive(Serialize, Deserialize)]
struct Report {
    id: i64,
    job_id: i64,
    name: String,
    kind: String,
    scheduled: bool,
    started_at: i64,
    finished_at: i64,
    status: String,
    sha256: String,
    entries: usize,
    unpacked_bytes: u64,
    checks: Vec<String>,
    difference: String,
    failure: Option<String>,
}

impl Report {
    fn new(job: &BackupJob, scheduled: bool) -> Self {
        Self {
            id: 0,
            job_id: job.id,
            name: job.name.clone(),
            kind: job.kind.clone(),
            scheduled,
            started_at: now_unix(),
            finished_at: 0,
            status: "failed".into(),
            sha256: String::new(),
            entries: 0,
            unpacked_bytes: 0,
            checks: Vec::new(),
            difference: "未完成比较".into(),
            failure: None,
        }
    }
}

#[derive(Serialize)]
struct Schedule {
    job_id: i64,
    name: String,
    interval_days: i64,
    next_at: i64,
}

#[derive(Serialize)]
struct History {
    items: Vec<Report>,
    schedules: Vec<Schedule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Period {
    interval_days: i64,
}

fn decode(id: i64, raw: &str) -> Result<Report, AppError> {
    let mut report: Report =
        serde_json::from_str(raw).map_err(|_| AppError::Internal("演练报告损坏".into()))?;
    report.id = id;
    Ok(report)
}

fn read_history(conn: &Connection, owner: i64) -> Result<History, AppError> {
    let mut stmt = conn.prepare("SELECT id, report_json FROM backup_drill_reports WHERE owner_id=?1 ORDER BY id DESC LIMIT 100")?;
    let mut rows = stmt.query([owner])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        items.push(decode(
            row.get(0)?,
            row.get_ref(1)?
                .as_str()
                .map_err(|_| AppError::Internal("演练记录格式错误".into()))?,
        )?);
    }
    let mut schedules = conn.prepare("SELECT s.job_id, j.name, s.interval_days, s.next_at FROM backup_drill_schedules s JOIN backup_jobs j ON j.id=s.job_id WHERE s.owner_id=?1 ORDER BY s.next_at")?;
    let schedules = schedules
        .query_map([owner], |row| {
            Ok(Schedule {
                job_id: row.get(0)?,
                name: row.get(1)?,
                interval_days: row.get(2)?,
                next_at: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(History { items, schedules })
}

fn owner_id(access: &FileAccess) -> Result<i64, AppError> {
    if access.user_id <= 0 {
        return Err(AppError::forbidden(
            "backup_drill_owner",
            "演练记录和计划需要登录个人账号".into(),
        ));
    }
    Ok(access.user_id)
}

async fn history(access: FileAccess) -> Result<Json<ApiResponse<History>>, AppError> {
    let owner = owner_id(&access)?;
    let data = tokio::task::spawn_blocking(move || read_history(&open_conn(&access.state)?, owner))
        .await
        .map_err(|e| AppError::Internal(format!("drill history: {e}")))??;
    Ok(Json(ApiResponse { data }))
}

fn get_report(conn: &Connection, owner: i64, id: i64) -> Result<Report, AppError> {
    let raw: String = conn
        .query_row(
            "SELECT report_json FROM backup_drill_reports WHERE id=?1 AND owner_id=?2",
            params![id, owner],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(not_found)?;
    decode(id, &raw)
}

async fn download_report(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, AppError> {
    let id = parse_id(id)?;
    let owner = owner_id(&access)?;
    let state = access.state.clone();
    let report = access
        .run(
            "backups.drill.download",
            id.to_string(),
            json!({"report_id": id}),
            move || get_report(&open_conn(&state)?, owner, id),
        )
        .await?;
    Ok((
        [
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"backup-drill-{id}.json\""),
            ),
            (header::CACHE_CONTROL, "private, no-store".into()),
        ],
        Json(report),
    )
        .into_response())
}

fn ready(conn: &Connection, id: i64) -> Result<BackupJob, AppError> {
    let job = get_job(conn, id)?.ok_or_else(not_found)?;
    if job.status != "completed" {
        return Err(invalid("backup_not_ready", "只能演练已完成的本地备份"));
    }
    Ok(job)
}

fn save_period(
    conn: &Connection,
    owner: i64,
    id: i64,
    days: i64,
    now: i64,
) -> Result<(), AppError> {
    match days {
        0 => {
            conn.execute(
                "DELETE FROM backup_drill_schedules WHERE owner_id=?1 AND job_id=?2",
                params![owner, id],
            )?;
        }
        1 | 7 | 30 => {
            ready(conn, id)?;
            conn.execute("INSERT INTO backup_drill_schedules(owner_id,job_id,interval_days,next_at) VALUES (?1,?2,?3,?4)
                ON CONFLICT(owner_id,job_id) DO UPDATE SET interval_days=excluded.interval_days,next_at=excluded.next_at",
                params![owner,id,days,now+days*86400])?;
        }
        _ => {
            return Err(invalid(
                "backup_drill_period",
                "演练周期仅支持关闭或每 1、7、30 天",
            ));
        }
    }
    Ok(())
}

async fn schedule(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<Period>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let id = parse_id(id)?;
    let Json(period) = payload.map_err(bad_request)?;
    let days = period.interval_days;
    let owner = owner_id(&access)?;
    let state = access.state.clone();
    access
        .run(
            "backups.drill.schedule",
            id.to_string(),
            json!({"interval_days": days}),
            move || save_period(&open_conn(&state)?, owner, id, days, now_unix()),
        )
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"job_id": id,"interval_days": days}),
    }))
}

fn store(conn: &mut Connection, owner: i64, report: &mut Report) -> Result<(), AppError> {
    let raw =
        serde_json::to_string(report).map_err(|_| AppError::Internal("无法保存演练报告".into()))?;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO backup_drill_reports(owner_id, job_id, report_json) VALUES (?1,?2,?3)",
        params![owner, report.job_id, raw],
    )?;
    report.id = tx.last_insert_rowid();
    tx.execute("DELETE FROM backup_drill_reports WHERE owner_id=?1 AND id IN (SELECT id FROM backup_drill_reports WHERE owner_id=?1 ORDER BY id DESC LIMIT -1 OFFSET 100)",[owner])?;
    tx.commit()?;
    Ok(())
}

// Serialize bounded, disk-heavy runs across requests and scheduler ticks, without holding a DB transaction.
fn reserve(state: &AppState) -> Result<File, AppError> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent_dir(&state.config.storage.db_path).canonicalize()?)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(AppError::api(
            StatusCode::CONFLICT,
            "backup_drill_busy",
            "已有演练正在运行，请稍后再试",
        )),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn run(
    state: &AppState,
    conn: &mut Connection,
    owner: i64,
    job: &BackupJob,
    scheduled: bool,
) -> Result<Report, AppError> {
    let mut report = Report::new(job, scheduled);
    match check::rehearse(state, conn, job, &mut report) {
        Ok(status) => report.status = status.into(),
        Err(reason) => report.failure = Some(reason.into()),
    }
    report.finished_at = now_unix();
    store(conn, owner, &mut report)?;
    Ok(report)
}

async fn audit(state: &AppState, actor: &str, ip: &str, report: &Report, started: Instant) {
    let result = if report.failure.is_some() {
        "failure"
    } else {
        "success"
    };
    let detail =
        json!({"scheduled": report.scheduled,"report_id": report.id,"status": report.status});
    if let Err(e) = crate::audit::write_audit(
        &state.db,
        actor,
        ip,
        "backups.drill",
        &report.job_id.to_string(),
        result,
        &detail,
        started.elapsed().as_millis() as i64,
    )
    .await
    {
        tracing::error!(code = e.code(), job_id = report.job_id, "failed to audit backup drill");
    }
}

async fn run_now(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<Report>>, AppError> {
    let id = parse_id(id)?;
    let state = access.state.clone();
    let owner = owner_id(&access)?;
    let started = Instant::now();
    let result = tokio::task::spawn_blocking(move || {
        let _lock = reserve(&state)?;
        let mut conn = open_conn(&state)?;
        let job = ready(&conn, id)?;
        run(&state, &mut conn, owner, &job, false)
    })
    .await
    .map_err(|e| AppError::Internal(format!("drill: {e}")))?;
    let data = match result {
        Ok(report) => {
            audit(&access.state, &access.actor, &access.ip, &report, started).await;
            report
        }
        Err(e) => {
            access
                .audited("backups.drill", &id.to_string(), json!({}), started, Err(e))
                .await?
        }
    };
    Ok(Json(ApiResponse { data }))
}

fn claim(conn: &mut Connection, now: i64) -> Result<Option<(i64, BackupJob)>, AppError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let due = tx
        .query_row(
            "SELECT s.owner_id, s.job_id, u.role, r.permissions_json
           FROM backup_drill_schedules s JOIN users u ON u.id=s.owner_id
           LEFT JOIN roles r ON r.name=u.role WHERE s.next_at<=?1 ORDER BY s.next_at LIMIT 1",
            [now],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((owner, id, role, raw)) = due else {
        return Ok(None);
    };
    let permissions = crate::auth::builtin_role_permissions(&role)
        .unwrap_or_else(|| crate::auth::parse_permissions_json(raw.as_deref().unwrap_or("[]")));
    if !crate::auth::scoped_permission(&permissions, &[], "backups.manage") {
        save_period(&tx, owner, id, 0, now)?;
        tx.commit()?;
        return Ok(None);
    }
    let Some(kind) = get_job(&tx, id)?.map(|job| job.kind) else {
        save_period(&tx, owner, id, 0, now)?;
        tx.commit()?;
        return Ok(None);
    };
    let Some(job) = tx
        .query_row(
            "SELECT id, kind, target_id, name, filename, size_bytes, status, created_at, finished_at, note \
             FROM backup_jobs WHERE status='completed' AND kind=?1 ORDER BY created_at DESC, id DESC LIMIT 1",
            [&kind],
            |row| Ok(BackupJob {
                id: row.get(0)?,
                kind: row.get(1)?,
                target_id: row.get(2)?,
                name: row.get(3)?,
                filename: row.get(4)?,
                size_bytes: row.get::<_, i64>(5)? as u64,
                status: row.get(6)?,
                created_at: row.get(7)?,
                finished_at: row.get(8)?,
                note: row.get(9)?,
            }),
        )
        .optional()?
    else {
        save_period(&tx, owner, id, 0, now)?;
        tx.commit()?;
        return Ok(None);
    };
    if job.id != id {
        tx.execute(
            "UPDATE backup_drill_schedules SET job_id=?1 WHERE owner_id=?2 AND job_id=?3",
            params![job.id, owner, id],
        )?;
    }
    tx.execute(
        "UPDATE backup_drill_schedules SET next_at=?1+interval_days*86400 WHERE owner_id=?2 AND job_id=?3",
        params![now, owner, job.id],
    )?;
    tx.commit()?;
    Ok(Some((owner, job)))
}

fn tick(state: &AppState) -> Result<Option<(i64, Report)>, AppError> {
    let mut conn = open_conn(state)?;
    let now = now_unix();
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM backup_drill_schedules WHERE next_at<=?1)",
        [now],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    let _lock = reserve(state)?;
    let Some((owner, job)) = claim(&mut conn, now)? else {
        return Ok(None);
    };
    Ok(Some((owner, run(state, &mut conn, owner, &job, true)?)))
}

pub(crate) fn spawn_drills(state: AppState) {
    tokio::spawn(async move {
        loop {
            if state.modules.is_enabled("backups") {
                let worker = state.clone();
                let started = Instant::now();
                match tokio::task::spawn_blocking(move || tick(&worker)).await {
                    Ok(Ok(Some((owner, report)))) => {
                        audit(
                            &state,
                            &format!("drill:{owner}"),
                            "127.0.0.1",
                            &report,
                            started,
                        )
                        .await;
                        continue;
                    }
                    Ok(Ok(None)) => (),
                    Ok(Err(e)) => {
                        tracing::warn!(code = e.code(), "scheduled backup drill unavailable")
                    }
                    Err(e) => tracing::error!(panicked = e.is_panic(), "backup drill worker failed"),
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

#[cfg(test)]
mod tests;
