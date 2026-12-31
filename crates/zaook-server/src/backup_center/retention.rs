//! Only a completed archive owned by the same schedule and target can expire.
//! Manual backups, rollback snapshots and pre-migration archives have no owner.
use rusqlite::{TransactionBehavior, params};

use super::{AppError, AppState, BackupJob, center_root, delete_job, open_conn, safe_archive_path};

pub(crate) fn record_and_prune(
    state: &AppState,
    schedule: i64,
    backup: &BackupJob,
    keep: u32,
) -> Result<usize, AppError> {
    let mut conn = open_conn(state)?;
    let db_path = &state.config.storage.db_path;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A deleted schedule must never reclaim archives; the backup remains manual.
    let bound = tx.execute(
        "UPDATE backup_jobs SET cron_job_id = ?1 WHERE id = ?2 AND filename = ?3
         AND status = 'completed' AND cron_job_id IS NULL
         AND EXISTS (SELECT 1 FROM cron_jobs WHERE id = ?1 AND kind = 'backup')",
        params![schedule, backup.id, backup.filename],
    )?;
    if keep == 0 || bound == 0 {
        tx.commit()?;
        return Ok(0);
    }
    let new_file = safe_archive_path(db_path, &backup.filename)?;
    let meta = new_file.metadata()?;
    if !meta.is_file() || meta.len() != backup.size_bytes {
        return Err(AppError::Validation("新备份未完整落盘，已取消清理".into()));
    }
    let victims = {
        let mut query = tx.prepare(
            "SELECT id, filename FROM backup_jobs
             WHERE cron_job_id = ?1 AND kind = ?2 AND target_id = ?3 AND status = 'completed'
               AND id <= ?4 ORDER BY id DESC LIMIT -1 OFFSET ?5",
        )?;
        query
            .query_map(
                params![schedule, backup.kind, backup.target_id, backup.id, keep],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?
    };
    let root = center_root(db_path)?;
    let mut removed = 0;
    let mut failed = 0;
    for (id, filename) in victims {
        // Validate before unlinking; a previously removed file only needs its DB row removed.
        let result = match root.join(&filename).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            _ => safe_archive_path(db_path, &filename)
                .and_then(|path| std::fs::remove_file(path).map_err(Into::into)),
        };
        if let Err(error) = result {
            tracing::warn!(schedule, archive = id, %error, "backup retention failed");
            failed += 1;
            continue;
        }
        delete_job(&tx, id)?;
        removed += 1;
    }
    tx.commit()?;
    if failed > 0 {
        return Err(AppError::Validation(format!(
            "已清理 {removed} 份，另有 {failed} 份备份清理失败"
        )));
    }
    Ok(removed)
}
