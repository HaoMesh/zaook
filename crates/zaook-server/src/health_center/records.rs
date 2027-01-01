use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    api::AppState,
    backup_center::{BackupJob, safe_archive_path},
    error::AppError,
};

use super::{Finding, unknown};

const DAY: i64 = 86_400;

pub(super) async fn backup(state: &AppState) -> Finding {
    // The backup row is persisted after the archive is written; checking the
    // file only confirms presence, never that a restore succeeded.
    let now = crate::auth::now_unix();
    let db_path = state.config.storage.db_path.clone();
    let result: Result<Finding, AppError> = state
        .db
        .with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT MIN(finished_at) FROM backup_jobs WHERE status = 'completed' \
             AND finished_at <= ?1",
            )?;
            let baseline: Option<i64> = stmt.query_row(params![now], |row| row.get(0))?;
            let mut stmt = conn.prepare(
                "SELECT id, kind, name, filename, size_bytes, status, created_at, finished_at \
             FROM backup_jobs ORDER BY created_at DESC, id DESC LIMIT 1",
            )?;
            let latest: Option<BackupJob> = stmt
                .query_row([], |row| {
                    Ok(BackupJob {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        target_id: String::new(),
                        name: row.get(2)?,
                        filename: row.get(3)?,
                        size_bytes: row.get::<_, i64>(4)? as u64,
                        status: row.get(5)?,
                        created_at: row.get(6)?,
                        finished_at: row.get(7)?,
                        note: String::new(),
                    })
                })
                .optional()?;
            let Some(job) = latest else {
                return Ok((
                    "warning",
                    "尚未创建 backups 归档，请创建并妥善保管副本。".into(),
                ));
            };
            let present = safe_archive_path(&db_path, &job.filename)
                .ok()
                .and_then(|path| std::fs::metadata(path).ok())
                .is_some_and(|meta| meta.is_file() && meta.len() > 0);
            let mut detail = format!("最近记录：{}（{}）。", job.name, job.kind);
            if job.status != "completed" {
                detail.push_str(&format!("记录状态为 {}，请检查备份任务。", job.status));
                return Ok(("warning", detail));
            }
            if !present {
                detail.push_str("归档文件缺失或为空，请重新创建备份。");
                return Ok(("critical", detail));
            }
            let age_days = (now - job.created_at) / DAY;
            let status = if age_days >= 7 { "warning" } else { "ok" };
            if status == "warning" {
                detail.push_str(&format!("已超过 {age_days} 天，请检查备份策略。"));
            } else {
                detail.push_str("归档存在，记录为已完成；恢复能力仍需通过恢复演练确认。");
            }
            if let Some(first) = baseline
                && now - first >= 30 * DAY
            {
                detail.push_str("最早的完成记录已超过 30 天，请确认留存周期。");
            }
            for (kind, label) in [
                ("system", "系统"),
                ("website", "站点"),
                ("database", "数据库"),
            ] {
                let row = conn
                    .query_row(
                        "SELECT name, created_at, \
                         (SELECT COUNT(*) FROM backup_remote_copies WHERE backup_id=backup_jobs.id) \
                         FROM backup_jobs WHERE kind=?1 AND status='completed' \
                         ORDER BY created_at DESC, id DESC LIMIT 1",
                        [kind],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
                    )
                    .optional()?;
                if let Some((name, created, copies)) = row {
                    let age = (now - created) / DAY;
                    detail.push_str(&format!(
                        "{label}最近成功：{name}（{age} 天前，远程副本 {copies} 份）。"
                    ));
                } else {
                    detail.push_str(&format!("{label}暂无成功备份。"));
                }
            }
            let drill = conn
                .query_row(
                    "SELECT status, failure FROM backup_drill_reports ORDER BY id DESC LIMIT 1",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            match drill {
                Some((drill_status, failure))
                    if failure.is_none() && drill_status == "verified_only" =>
                {
                    detail.push_str("最近演练通过，归档内容已校验（非实际恢复）。");
                }
                Some((_drill_status, Some(failure))) => {
                    detail.push_str(&format!("最近演练失败：{failure}。"));
                }
                Some((drill_status, None)) => {
                    detail.push_str(&format!("最近演练状态 {drill_status}，需核对恢复能力。"));
                }
                None => detail.push_str("尚未执行恢复演练。"),
            }
            Ok((status, detail))
        })
        .await;
    result.unwrap_or_else(|_| unknown("无法读取备份记录，请检查 backups 页面。"))
}

pub(super) fn certificates(conn: &Connection, now: i64) -> Finding {
    let rows = conn
        .prepare("SELECT name, valid_to FROM ssl_certificates ORDER BY valid_to ASC LIMIT 32")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        });
    let Ok(rows) = rows else {
        return unknown("无法读取证书记录，请检查证书中心。");
    };
    if rows.is_empty() {
        return ("warning", "未登记证书，请检查证书中心。".into());
    }
    let mut expired = 0;
    let mut soon = 0;
    let mut earliest = i64::MAX;
    for (_, valid_to) in &rows {
        earliest = earliest.min(*valid_to);
        if *valid_to <= now {
            expired += 1;
        } else if *valid_to <= now + 30 * DAY {
            soon += 1;
        }
    }
    let status = if expired > 0 {
        "critical"
    } else if soon > 0 {
        "warning"
    } else {
        "ok"
    };
    let mut detail = format!(
        "已检查 {} 张证书，过期 {} 张，30 天内到期 {} 张。",
        rows.len(),
        expired,
        soon,
    );
    if status != "ok" {
        detail.push_str("请在证书中心续签或更新。");
    } else if earliest != i64::MAX {
        detail.push_str(&format!(
            "最近的到期日距今约 {} 天。",
            (earliest - now) / DAY
        ));
    }
    (status, detail)
}

pub(super) fn apps(conn: &Connection, now: i64) -> Finding {
    let rows = conn
        .prepare(
            "SELECT state, COUNT(*) FROM app_operations \
             WHERE created_at >= ?1 GROUP BY state",
        )
        .and_then(|mut stmt| {
            stmt.query_map(params![now - 7 * DAY], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        });
    let Ok(rows) = rows else {
        return unknown("无法读取应用操作记录，请检查应用中心。");
    };
    let count = |state: &str| -> i64 {
        rows.iter()
            .filter(|(s, _)| s == state)
            .map(|(_, n)| *n)
            .sum()
    };
    let failed = count("failed");
    let running = count("running");
    let succeeded = count("succeeded");
    let status = if failed > 0 {
        "warning"
    } else if running > 0 || succeeded > 0 {
        "ok"
    } else {
        "unknown"
    };
    let mut detail =
        format!("近 7 天应用操作：成功 {succeeded} 次，失败 {failed} 次，运行中 {running} 次。",);
    if failed > 0 {
        detail.push_str("请在应用中心查看失败步骤。");
    } else if status == "unknown" {
        detail = "近 7 天没有应用操作记录，状态尚未验证。".into();
    }
    (status, detail)
}

pub(super) fn remote_servers(conn: &Connection, user_id: i64) -> Result<Finding, AppError> {
    let summary = crate::servers::load_summary(conn, user_id)?;
    if summary.total == 0 {
        return Ok(unknown("尚未添加远程服务器。"));
    }
    let mut detail = format!(
        "共 {} 台，正常 {} 台，异常 {} 台，未知 {} 台。",
        summary.total, summary.ok, summary.error, summary.unknown
    );
    let status = if summary.error > 0 {
        let (id, time): (i64, Option<String>) = conn.query_row(
            "SELECT id, datetime(last_check_at, 'unixepoch') FROM servers
             WHERE user_id = ?1 AND last_status = 'error'
             ORDER BY last_check_at DESC, id DESC LIMIT 1",
            [user_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        detail.push_str(&format!("最近异常节点 #{id}"));
        if let Some(time) = time {
            detail.push_str(&format!("，检查时间 {time} UTC"));
        }
        detail.push('。');
        "warning"
    } else if summary.unknown > 0 {
        "unknown"
    } else {
        "ok"
    };
    Ok((status, detail))
}

pub(super) fn connections(conn: &Connection, user_id: i64) -> Finding {
    use crate::connections::{ACCOUNT_TABLES, SUMMARY, account_health};
    let mut enabled = 0;
    let mut critical = 0;
    let mut warning = 0;
    let mut unverified = 0;
    let mut total = 0;
    let result = (|| -> rusqlite::Result<()> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {SUMMARY},enabled FROM {ACCOUNT_TABLES} WHERE user_id=?1"
        ))?;
        let mut rows = stmt.query([user_id])?;
        while let Some(row) = rows.next()? {
            total += 1;
            if !row.get::<_, bool>("enabled")? {
                continue;
            }
            enabled += 1;
            match account_health(row)? {
                "critical" => critical += 1,
                "warning" => warning += 1,
                "ok" => {}
                _ => unverified += 1,
            }
        }
        Ok(())
    })();
    if result.is_err() {
        return unknown("无法读取连接记录，请在服务账号中检查。");
    }
    if total == 0 {
        return ("unknown", "尚未配置外部连接，可在服务账号中添加。".into());
    }
    let status = if critical > 0 {
        "critical"
    } else if warning > 0 {
        "warning"
    } else if enabled == 0 {
        "disabled"
    } else if unverified == enabled {
        "unknown"
    } else {
        "ok"
    };
    let mut detail = format!(
        "已配置 {} 个连接，启用 {} 个；异常 {} 个，需关注 {} 个，未验证 {} 个。",
        total, enabled, critical, warning, unverified,
    );
    if status != "ok" && enabled > 0 {
        detail.push_str("请在连接中心核对状态、额度与有效期。");
    }
    (status, detail)
}

/// Resource identifiers for the health patrol inbox notifications. Only names
/// and IDs are included; raw diagnostic strings never leave the database.
fn resource_labels(rows: Vec<(i64, String)>) -> String {
    rows.into_iter()
        .map(|(id, name)| format!("#{id} {}", name.chars().take(48).collect::<String>()))
        .collect::<Vec<_>>()
        .join("、")
}

pub(super) fn certificate_resources(conn: &Connection, now: i64) -> String {
    let rows = conn
        .prepare(
            "SELECT id, name FROM ssl_certificates \
             WHERE valid_to <= ?1 ORDER BY valid_to ASC LIMIT 3",
        )
        .and_then(|mut stmt| {
            stmt.query_map([now + 30 * DAY], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        });
    rows.map(resource_labels).unwrap_or_default()
}

pub(super) fn backup_resource(conn: &Connection) -> String {
    let row = conn.query_row(
        "SELECT id, name FROM backup_jobs ORDER BY created_at DESC, id DESC LIMIT 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    );
    row.map(|entry| resource_labels(vec![entry]))
        .unwrap_or_default()
}

pub(super) fn website_resources(conn: &Connection) -> String {
    let rows = conn
        .prepare("SELECT id, name FROM websites WHERE enabled = 1 ORDER BY id LIMIT 8")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        });
    rows.map(resource_labels).unwrap_or_default()
}

/// `mailagg::sync` persists each account's last sync error in `mail_accounts`.
pub(super) fn mail_sync_patrol(conn: &Connection) -> (bool, String) {
    let rows = conn
        .prepare(
            "SELECT id, name FROM mail_accounts \
             WHERE enabled = 1 AND last_error <> '' ORDER BY id LIMIT 3",
        )
        .and_then(|mut stmt| {
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        });
    match rows {
        Ok(rows) if !rows.is_empty() => (true, resource_labels(rows)),
        _ => (false, String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db(sql: &str) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(sql).unwrap();
        conn
    }

    #[test]
    fn certificate_counts_separate_expired_from_upcoming() {
        let conn = mem_db("CREATE TABLE ssl_certificates (name TEXT, valid_to INTEGER);");
        let now = 1_700_000_000;
        assert_eq!(certificates(&conn, now).0, "warning");
        conn.execute(
            "INSERT INTO ssl_certificates VALUES ('a', ?1)",
            [now + 40 * DAY],
        )
        .unwrap();
        assert_eq!(certificates(&conn, now).0, "ok");
        conn.execute(
            "INSERT INTO ssl_certificates VALUES ('b', ?1)",
            [now + 20 * DAY],
        )
        .unwrap();
        assert_eq!(certificates(&conn, now).0, "warning");
        conn.execute("INSERT INTO ssl_certificates VALUES ('c', ?1)", [now - 1])
            .unwrap();
        assert_eq!(certificates(&conn, now).0, "critical");
    }

    #[test]
    fn connections_report_expiry_and_quota_without_identity_leakage() {
        let conn =
            mem_db("CREATE TABLE users(id INTEGER PRIMARY KEY); INSERT INTO users VALUES(3),(4);");
        conn.execute_batch(include_str!("../connections.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../connections/extra.sql"))
            .unwrap();
        assert_eq!(connections(&conn, 3).0, "unknown");
        conn.execute_batch(
            "INSERT INTO connections(user_id,kind,name,status) VALUES
            (3,'muse','private','verified'),(4,'muse','foreign','invalid');",
        )
        .unwrap();
        let finding = connections(&conn, 3);
        assert_eq!(finding.0, "ok");
        assert!(!finding.1.contains("private") && !finding.1.contains("foreign"));
        conn.execute(
            "UPDATE connections SET expires_on=date('now','+3 days') WHERE user_id=3",
            [],
        )
        .unwrap();
        assert_eq!(connections(&conn, 3).0, "warning");
        conn.execute(
            "UPDATE connections SET expires_on=NULL,quota_used=95,quota_limit=100 WHERE user_id=3",
            [],
        )
        .unwrap();
        assert_eq!(connections(&conn, 3).0, "warning");
        conn.execute("INSERT INTO connection_usage(connection_id,api_remaining,api_limit,api_window,api_resets_at)
            SELECT id,0,200,300,unixepoch()+300 FROM connections WHERE user_id=3",[]).unwrap();
        assert_eq!(connections(&conn, 3).0, "critical");
    }

    #[test]
    fn app_operations_distinguish_no_history_from_failures() {
        let conn = mem_db("CREATE TABLE app_operations (state TEXT, created_at INTEGER);");
        let now = 1_700_000_000;
        assert_eq!(apps(&conn, now).0, "unknown");
        conn.execute(
            "INSERT INTO app_operations VALUES ('succeeded', ?1)",
            [now - DAY],
        )
        .unwrap();
        assert_eq!(apps(&conn, now).0, "ok");
        conn.execute("INSERT INTO app_operations VALUES ('failed', ?1)", [now])
            .unwrap();
        assert_eq!(apps(&conn, now).0, "warning");
    }
}
