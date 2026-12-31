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
        let days = (valid_to - now) / DAY;
        if days < 0 {
            expired += 1;
        } else if days <= 30 {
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

pub(super) fn connections(conn: &Connection, user_id: i64, now: i64) -> Finding {
    let rows = conn
        .prepare(
            "SELECT status, enabled, expires_on, quota_used, quota_limit \
             FROM connections WHERE user_id = ?1",
        )
        .and_then(|mut stmt| {
            stmt.query_map(params![user_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        });
    let Ok(rows) = rows else {
        return unknown("无法读取连接记录，请检查连接中心。");
    };
    if rows.is_empty() {
        return ("unknown", "尚未配置外部连接，可在连接中心添加。".into());
    }
    let today = sql_date(now);
    let mut enabled = 0;
    let mut critical = 0;
    let mut warning = 0;
    let mut unverified = 0;
    for (status, is_enabled, expires_on, used, limit) in &rows {
        if *is_enabled != 1 {
            continue;
        }
        enabled += 1;
        let mut rank = match status.as_str() {
            "invalid" => 2,
            "limited" | "error" => 1,
            "verified" => 0,
            _ => {
                unverified += 1;
                0
            }
        };
        if let Some(expiry) = expires_on {
            if expiry.as_str() < today.as_str() {
                rank = rank.max(2);
            } else if expiry.as_str() <= date_plus_days(now, 7).as_str() {
                rank = rank.max(1);
            }
        }
        if let (Some(used), Some(limit)) = (used, limit)
            && *limit > 0
        {
            let pct = *used as f64 * 100.0 / *limit as f64;
            if pct >= 100.0 {
                rank = rank.max(2);
            } else if pct >= 90.0 {
                rank = rank.max(1);
            }
        }
        match rank {
            2 => critical += 1,
            1 => warning += 1,
            _ => {}
        }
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
        rows.len(),
        enabled,
        critical,
        warning,
        unverified,
    );
    if status != "ok" && enabled > 0 {
        detail.push_str("请在连接中心核对状态、额度与有效期。");
    }
    (status, detail)
}

fn sql_date(now: i64) -> String {
    // civil_from_days, days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = now.div_euclid(DAY) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

fn date_plus_days(now: i64, days: i64) -> String {
    sql_date(now + days * DAY)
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
        conn.execute("INSERT INTO ssl_certificates VALUES ('c', ?1)", [now - DAY])
            .unwrap();
        assert_eq!(certificates(&conn, now).0, "critical");
    }

    #[test]
    fn connections_report_expiry_and_quota_without_identity_leakage() {
        let conn = mem_db(
            "CREATE TABLE connections (user_id INTEGER, status TEXT, enabled INTEGER, \
             expires_on TEXT, quota_used INTEGER, quota_limit INTEGER);",
        );
        let now = 1_700_000_000;
        assert_eq!(connections(&conn, 3, now).0, "unknown");
        conn.execute(
            "INSERT INTO connections VALUES (3, 'verified', 1, NULL, NULL, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO connections VALUES (4, 'invalid', 1, NULL, NULL, NULL)",
            [],
        )
        .unwrap();
        let finding = connections(&conn, 3, now);
        assert_eq!(finding.0, "ok");
        assert!(!finding.1.contains("invalid"));
        conn.execute(
            "UPDATE connections SET expires_on = ?1 WHERE user_id = 3",
            [date_plus_days(now, 3)],
        )
        .unwrap();
        assert_eq!(connections(&conn, 3, now).0, "warning");
        conn.execute(
            "UPDATE connections SET expires_on = NULL, quota_used = 95, quota_limit = 100 WHERE user_id = 3",
            [],
        ).unwrap();
        assert_eq!(connections(&conn, 3, now).0, "warning");
        assert_eq!(sql_date(now), "2023-11-14");
        assert_eq!(date_plus_days(now, 7), "2023-11-21");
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
