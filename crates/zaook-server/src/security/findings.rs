//! ARTEX 风格证据化安全发现与复测闭环。
//!
//! 每次安全体检（`run_scan`）结束后按 `(user_id, code)` 自动派生与更新安全发现，
//! 绑定真实证据文本与证据强度（POE），支持人工备注、合法状态转移、重新扫描复测与脱敏 JSON 导出。

use std::{collections::BTreeMap, time::Instant};

use axum::{
    Json,
    extract::{Path as AxumPath, Query, rejection::JsonRejection, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{ScanItem, bad_request, build_scan_report, invalid};
use crate::{
    api::{ApiResponse, FileAccess},
    audit::{sanitize_json, sanitize_text},
    auth::now_unix,
    db::Db,
    error::AppError,
};

pub(super) const VALID_SEVERITIES: [&str; 5] = ["critical", "high", "medium", "low", "info"];
#[cfg(test)]
pub(super) const VALID_POES: [&str; 3] = ["direct", "inferred", "unknown"];
pub(super) const VALID_STATUSES: [&str; 5] =
    ["open", "verified", "fixed", "cannot_confirm", "ignored"];
#[cfg(test)]
pub(super) const VALID_OUTCOMES: [&str; 3] = ["still_reproducible", "fixed", "cannot_confirm"];

/// 动态检查项：在 `build_scan_report` 中问题消失时会直接省略该条目。
const KNOWN_DYNAMIC_CODES: [&str; 1] = ["pending_ban_plans"];

const UNCERTAIN_PHRASES: [&str; 8] = [
    "未检测到",
    "不代表",
    "无法确认",
    "不可用",
    "未知",
    "unknown",
    "unavailable",
    "inferred",
];

const DIRECT_STATE_PHRASES: [&str; 4] = [
    "当前未启用",
    "面板监听",
    "对任意来源放行",
    "默认允许所有入站",
];

const FINDING_COLUMNS: &str = "id, user_id, code, title, severity, evidence, poe, status, first_seen_at, last_checked_at, retest_count, notes";
const RETEST_COLUMNS: &str = "id, finding_id, user_id, outcome, evidence, scan_id, created_at";
const MAX_RETESTS_PER_FINDING: usize = 50;
const MAX_NOTES_CHARS: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct FindingRetest {
    pub id: i64,
    pub finding_id: i64,
    pub outcome: String,
    pub evidence: String,
    pub scan_id: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct SecurityFinding {
    pub id: i64,
    pub code: String,
    pub title: String,
    pub severity: String,
    pub evidence: String,
    pub poe: String,
    pub status: String,
    pub first_seen_at: i64,
    pub last_checked_at: i64,
    pub retest_count: i64,
    pub notes: String,
    pub latest_retest: Option<FindingRetest>,
    pub retests: Vec<FindingRetest>,
}

#[derive(Debug, Clone)]
struct FindingRow {
    id: i64,
    #[allow(dead_code)]
    user_id: i64,
    code: String,
    title: String,
    severity: String,
    evidence: String,
    poe: String,
    status: String,
    first_seen_at: i64,
    last_checked_at: i64,
    retest_count: i64,
    notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DerivedFinding {
    pub code: String,
    pub title: String,
    pub severity: String,
    pub evidence: String,
    pub poe: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub(super) struct SyncSummary {
    pub created: usize,
    pub updated: usize,
    pub total: usize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FindingsQuery {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub severity: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateFindingInput {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

fn finding_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FindingRow> {
    Ok(FindingRow {
        id: row.get(0)?,
        user_id: row.get(1)?,
        code: row.get(2)?,
        title: row.get(3)?,
        severity: row.get(4)?,
        evidence: row.get(5)?,
        poe: row.get(6)?,
        status: row.get(7)?,
        first_seen_at: row.get(8)?,
        last_checked_at: row.get(9)?,
        retest_count: row.get(10)?,
        notes: row.get(11)?,
    })
}

fn retest_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FindingRetest> {
    Ok(FindingRetest {
        id: row.get(0)?,
        finding_id: row.get(1)?,
        outcome: row.get(3)?,
        evidence: row.get(4)?,
        scan_id: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn normalize_severity(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if VALID_SEVERITIES.contains(&lower.as_str()) {
        lower
    } else {
        "info".to_string()
    }
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "critical" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 4,
    }
}

fn has_directive_assignment(detail: &str) -> bool {
    let bytes = detail.as_bytes();
    for (idx, b) in bytes.iter().enumerate() {
        if *b != b'=' {
            continue;
        }
        let has_key_before = idx > 0
            && (bytes[idx - 1].is_ascii_alphanumeric()
                || bytes[idx - 1] == b'_'
                || bytes[idx - 1] == b'-');
        let after = detail[idx + 1..].trim_start();
        let has_val_after = after
            .chars()
            .next()
            .is_some_and(|ch| !matches!(ch, ';' | '；' | ',' | '，'));
        if has_key_before && has_val_after {
            return true;
        }
    }
    false
}

fn has_concrete_target_list(detail: &str) -> bool {
    for sep in ['：', ':'] {
        if let Some((_, tail)) = detail.split_once(sep)
            && !tail.trim().is_empty()
        {
            return true;
        }
    }
    false
}

fn classify_poe(code: &str, detail: &str) -> &'static str {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return "unknown";
    }
    let lower = trimmed.to_ascii_lowercase();
    if UNCERTAIN_PHRASES
        .iter()
        .any(|phrase| trimmed.contains(phrase) || lower.contains(phrase))
    {
        return "inferred";
    }
    if has_directive_assignment(trimmed)
        || has_concrete_target_list(trimmed)
        || DIRECT_STATE_PHRASES
            .iter()
            .any(|phrase| trimmed.contains(phrase))
        || (code == "pending_ban_plans"
            && trimmed.starts_with(|c: char| c.is_ascii_digit())
            && trimmed.contains("dry-run"))
    {
        return "direct";
    }
    "inferred"
}

pub(super) fn initial_status(poe: &str, evidence: &str) -> &'static str {
    if poe == "direct" && !evidence.trim().is_empty() {
        "verified"
    } else {
        "open"
    }
}

pub(super) fn derive_finding(item: &ScanItem) -> Option<DerivedFinding> {
    if item.status == "pass" {
        return None;
    }
    let code = item.id.trim();
    if code.is_empty() {
        return None;
    }
    let title = sanitize_export_text(item.title.trim());
    let title = if title.is_empty() {
        code.to_string()
    } else {
        title
    };
    let severity = normalize_severity(&item.severity);
    let detail = sanitize_export_text(item.detail.trim());
    let (evidence, poe) = if detail.is_empty() {
        (String::new(), "unknown".to_string())
    } else {
        let poe = classify_poe(code, &detail).to_string();
        (format!("[{code}] {detail}"), poe)
    };
    Some(DerivedFinding {
        code: code.to_string(),
        title,
        severity,
        evidence,
        poe,
    })
}

pub(super) fn validate_status_transition(
    current: &str,
    next: &str,
    evidence: &str,
    poe: &str,
) -> Result<(), AppError> {
    if !VALID_STATUSES.contains(&next) {
        return Err(invalid(
            "invalid_finding_status",
            "安全发现状态无效，允许：open / verified / fixed / cannot_confirm / ignored",
        ));
    }
    if next == "verified" && (evidence.trim().is_empty() || poe == "unknown") {
        return Err(invalid(
            "evidence_required_for_verified",
            "缺少有效直接或推断证据（POE 为 unknown 或证据为空），不可标记为已验证（verified）",
        ));
    }
    if current == next {
        return Ok(());
    }
    let allowed = match current {
        "open" => matches!(next, "verified" | "cannot_confirm" | "ignored"),
        "verified" => matches!(next, "fixed" | "cannot_confirm" | "ignored" | "open"),
        "cannot_confirm" => matches!(next, "open" | "verified" | "ignored"),
        "fixed" => matches!(next, "open" | "verified"),
        "ignored" => matches!(next, "open" | "verified"),
        _ => false,
    };
    if !allowed {
        return Err(invalid(
            "invalid_status_transition",
            "不允许执行该状态转移，请按发现生命周期流转",
        ));
    }
    Ok(())
}

/// 将本次扫描结果派生并 upsert 到当前用户的 `security_findings` 表中。
/// 未再命中的旧发现不会自动删除，留给复测流程确认。
pub(super) async fn sync_from_scan(
    db: &Db,
    user_id: i64,
    items: &[ScanItem],
    now: i64,
) -> Result<SyncSummary, AppError> {
    let derived: Vec<DerivedFinding> = items.iter().filter_map(derive_finding).collect();
    let total = derived.len();
    db.with_conn(move |conn| -> Result<SyncSummary, AppError> {
        let tx = conn.unchecked_transaction()?;
        let mut created = 0usize;
        let mut updated = 0usize;
        for d in &derived {
            let existing: Option<(i64, String, String, String)> = tx
                .query_row(
                    "SELECT id, evidence, poe, status FROM security_findings WHERE user_id = ?1 AND code = ?2",
                    params![user_id, d.code],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            match existing {
                None => {
                    let status = initial_status(&d.poe, &d.evidence);
                    tx.execute(
                        "INSERT INTO security_findings
                         (user_id, code, title, severity, evidence, poe, status, first_seen_at, last_checked_at, retest_count, notes)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, 0, '')",
                        params![user_id, d.code, d.title, d.severity, d.evidence, d.poe, status, now],
                    )?;
                    created += 1;
                }
                Some((id, old_evidence, old_poe, old_status)) => {
                    let (eff_evidence, eff_poe) = if d.evidence.trim().is_empty() {
                        (old_evidence.as_str(), old_poe.as_str())
                    } else {
                        (d.evidence.as_str(), d.poe.as_str())
                    };
                    let next_status = match old_status.as_str() {
                        "ignored" => "ignored",
                        "fixed" | "cannot_confirm" => initial_status(eff_poe, eff_evidence),
                        "open" if d.poe == "direct" && !d.evidence.trim().is_empty() => "verified",
                        other => other,
                    };
                    tx.execute(
                        "UPDATE security_findings
                         SET title = ?1, severity = ?2, evidence = ?3, poe = ?4, status = ?5, last_checked_at = ?6
                         WHERE id = ?7 AND user_id = ?8",
                        params![d.title, d.severity, eff_evidence, eff_poe, next_status, now, id, user_id],
                    )?;
                    updated += 1;
                }
            }
        }
        tx.commit()?;
        Ok(SyncSummary {
            created,
            updated,
            total,
        })
    })
    .await
}

fn load_retests_map(
    conn: &rusqlite::Connection,
    user_id: i64,
    finding_id: Option<i64>,
) -> Result<BTreeMap<i64, Vec<FindingRetest>>, AppError> {
    let mut map: BTreeMap<i64, Vec<FindingRetest>> = BTreeMap::new();
    let rows: Vec<FindingRetest> = if let Some(fid) = finding_id {
        let mut stmt = conn.prepare(&format!(
            "SELECT {RETEST_COLUMNS} FROM security_finding_retests
             WHERE user_id = ?1 AND finding_id = ?2
             ORDER BY id DESC LIMIT ?3"
        ))?;
        stmt.query_map(
            params![user_id, fid, MAX_RETESTS_PER_FINDING as i64],
            retest_from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = conn.prepare(&format!(
            "SELECT {RETEST_COLUMNS} FROM security_finding_retests
             WHERE user_id = ?1
             ORDER BY id DESC"
        ))?;
        stmt.query_map(params![user_id], retest_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for r in rows {
        let list = map.entry(r.finding_id).or_default();
        if finding_id.is_some() || list.len() < MAX_RETESTS_PER_FINDING {
            list.push(r);
        }
    }
    Ok(map)
}

fn attach_retests(
    rows: Vec<FindingRow>,
    retests_map: &mut BTreeMap<i64, Vec<FindingRetest>>,
) -> Vec<SecurityFinding> {
    let mut items: Vec<SecurityFinding> = rows
        .into_iter()
        .map(|row| {
            let retests = retests_map.remove(&row.id).unwrap_or_default();
            let latest_retest = retests.first().cloned();
            SecurityFinding {
                id: row.id,
                code: row.code,
                title: row.title,
                severity: row.severity,
                evidence: row.evidence,
                poe: row.poe,
                status: row.status,
                first_seen_at: row.first_seen_at,
                last_checked_at: row.last_checked_at,
                retest_count: row.retest_count,
                notes: row.notes,
                latest_retest,
                retests,
            }
        })
        .collect();
    items.sort_by(|a, b| {
        severity_rank(&a.severity)
            .cmp(&severity_rank(&b.severity))
            .then_with(|| b.last_checked_at.cmp(&a.last_checked_at))
            .then_with(|| b.id.cmp(&a.id))
    });
    items
}

fn build_summary(findings: &[SecurityFinding]) -> Value {
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_severity: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_poe: BTreeMap<String, usize> = BTreeMap::new();
    for s in VALID_STATUSES {
        by_status.insert(s.to_string(), 0);
    }
    for s in VALID_SEVERITIES {
        by_severity.insert(s.to_string(), 0);
    }
    for p in ["direct", "inferred", "unknown"] {
        by_poe.insert(p.to_string(), 0);
    }
    let mut total_retests = 0i64;
    for f in findings {
        *by_status.entry(f.status.clone()).or_insert(0) += 1;
        *by_severity.entry(f.severity.clone()).or_insert(0) += 1;
        *by_poe.entry(f.poe.clone()).or_insert(0) += 1;
        total_retests = total_retests.saturating_add(f.retest_count);
    }
    json!({
        "total": findings.len(),
        "total_retests": total_retests,
        "by_status": by_status,
        "by_severity": by_severity,
        "by_poe": by_poe,
    })
}

async fn get_finding_with_retests(
    db: &Db,
    user_id: i64,
    id: i64,
) -> Result<Option<SecurityFinding>, AppError> {
    db.with_conn(move |conn| -> Result<Option<SecurityFinding>, AppError> {
        let row = conn
            .query_row(
                &format!(
                    "SELECT {FINDING_COLUMNS} FROM security_findings WHERE id = ?1 AND user_id = ?2"
                ),
                params![id, user_id],
                finding_from_row,
            )
            .optional()?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut map = load_retests_map(conn, user_id, Some(id))?;
        Ok(attach_retests(vec![row], &mut map).into_iter().next())
    })
    .await
}

fn validate_filter_value<'a>(
    raw: &'a str,
    allowed: &[&str],
    code: &'static str,
    msg: &'static str,
) -> Result<Option<&'a str>, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if allowed.contains(&trimmed) {
        Ok(Some(trimmed))
    } else {
        Err(invalid(code, msg))
    }
}

pub(super) async fn list(
    access: FileAccess,
    query: Result<Query<FindingsQuery>, QueryRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let Query(query) = query.map_err(|_| invalid("bad_request", "查询参数格式错误"))?;
    let status_filter = validate_filter_value(
        &query.status,
        &VALID_STATUSES,
        "invalid_finding_status",
        "状态筛选参数无效",
    )?
    .map(str::to_owned);
    let severity_filter = validate_filter_value(
        &query.severity,
        &VALID_SEVERITIES,
        "invalid_finding_severity",
        "严重级别筛选参数无效",
    )?
    .map(str::to_owned);
    let user_id = access.user_id;
    let items = access
        .state
        .db
        .with_conn(move |conn| -> Result<Vec<SecurityFinding>, AppError> {
            let mut sql =
                format!("SELECT {FINDING_COLUMNS} FROM security_findings WHERE user_id = ?1");
            let mut binds: Vec<rusqlite::types::Value> = vec![user_id.into()];
            if let Some(status) = status_filter {
                sql.push_str(" AND status = ?");
                binds.push(status.into());
            }
            if let Some(severity) = severity_filter {
                sql.push_str(" AND severity = ?");
                binds.push(severity.into());
            }
            sql.push_str(" ORDER BY last_checked_at DESC, id DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(binds), finding_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut retests = load_retests_map(conn, user_id, None)?;
            Ok(attach_retests(rows, &mut retests))
        })
        .await?;
    let summary = build_summary(&items);
    Ok(Json(ApiResponse {
        data: json!({
            "items": items,
            "summary": summary,
        }),
    }))
}

fn validate_notes(raw: &str) -> Result<String, AppError> {
    if raw.chars().count() > MAX_NOTES_CHARS {
        return Err(invalid("invalid_notes", "备注长度不能超过 2000 个字符"));
    }
    if raw.chars().any(|c| c.is_control() && c != '\n') {
        return Err(invalid("invalid_notes", "备注不能包含控制字符"));
    }
    Ok(sanitize_export_text(raw.trim()))
}

pub(super) async fn update(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Result<Json<UpdateFindingInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let input = payload.map_err(bad_request)?.0;
    if input.status.is_none() && input.notes.is_none() {
        return Err(invalid(
            "bad_request",
            "请至少提供 status 或 notes 其中一个字段",
        ));
    }
    let user_id = access.user_id;
    let db = access.state.db.clone();
    let current = db
        .with_conn(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT {FINDING_COLUMNS} FROM security_findings WHERE id = ?1 AND user_id = ?2"
                ),
                params![id, user_id],
                finding_from_row,
            )
            .optional()
            .map_err(Into::into)
        })
        .await?;
    let Some(current) = current else {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "not_found",
            "安全发现不存在",
        ));
    };

    let next_status = match input.status.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            validate_status_transition(&current.status, trimmed, &current.evidence, &current.poe)?;
            trimmed.to_string()
        }
        None => current.status.clone(),
    };
    let next_notes = match input.notes.as_deref() {
        Some(raw) => validate_notes(raw)?,
        None => current.notes.clone(),
    };
    let prev_status = current.status.clone();
    let code = current.code.clone();
    let status_for_db = next_status.clone();
    let notes_for_db = next_notes.clone();
    let update_res = db
        .with_conn(move |conn| -> Result<(), AppError> {
            conn.execute(
                "UPDATE security_findings SET status = ?1, notes = ?2 WHERE id = ?3 AND user_id = ?4",
                params![status_for_db, notes_for_db, id, user_id],
            )?;
            Ok(())
        })
        .await;
    let result = match update_res {
        Ok(()) => match get_finding_with_retests(&db, user_id, id).await? {
            Some(finding) => Ok(json!(finding)),
            None => Err(AppError::api(
                StatusCode::NOT_FOUND,
                "not_found",
                "安全发现不存在",
            )),
        },
        Err(e) => Err(e),
    };
    let detail = json!({
        "finding_id": id,
        "code": code,
        "from_status": prev_status,
        "to_status": next_status,
        "notes_updated": input.notes.is_some(),
    });
    let data = access
        .audited(
            "security.finding.update",
            &format!("finding:{id}:{code}"),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

/// 将单次复测扫描结果（成功或失败）写入复测历史并更新发现状态与计数。
/// 保留原有非空 `evidence` 与全部历史记录。
pub(super) async fn apply_retest_outcome(
    db: &Db,
    user_id: i64,
    finding_id: i64,
    scan_result: Result<(Option<i64>, Vec<ScanItem>), String>,
    now: i64,
) -> Result<(SecurityFinding, FindingRetest), AppError> {
    let outcome_data = scan_result;
    db.with_conn(move |conn| -> Result<(SecurityFinding, FindingRetest), AppError> {
        let tx = conn.unchecked_transaction()?;
        let finding = tx
            .query_row(
                &format!("SELECT {FINDING_COLUMNS} FROM security_findings WHERE id = ?1 AND user_id = ?2"),
                params![finding_id, user_id],
                finding_from_row,
            )
            .optional()?
            .ok_or_else(|| {
                AppError::api(StatusCode::NOT_FOUND, "not_found", "安全发现不存在")
            })?;

        let (scan_id, outcome, retest_evidence, new_status, new_poe) = match outcome_data {
            Err(reason) => (
                None,
                "cannot_confirm",
                format!("复测扫描失败：{}", sanitize_export_text(&reason)),
                "cannot_confirm",
                finding.poe.clone(),
            ),
            Ok((scan_id, items)) => {
                if let Some(it) = items.iter().find(|it| it.id.trim() == finding.code) {
                    if it.status == "pass" {
                        let detail = sanitize_export_text(it.detail.trim());
                        let ev = if detail.is_empty() {
                            format!("[{}] 复测检查已通过", finding.code)
                        } else {
                            format!("[{}] 复测已通过：{detail}", finding.code)
                        };
                        (scan_id, "fixed", ev, "fixed", finding.poe.clone())
                    } else {
                        let derived = derive_finding(it);
                        match derived {
                            Some(d) if !d.evidence.trim().is_empty() => {
                                let status = if d.poe == "direct" || finding.status == "verified" {
                                    "verified"
                                } else {
                                    "open"
                                };
                                (scan_id, "still_reproducible", d.evidence, status, d.poe)
                            }
                            _ => (
                                scan_id,
                                "cannot_confirm",
                                format!("[{}] 复测扫描未返回有效证据", finding.code),
                                "cannot_confirm",
                                finding.poe.clone(),
                            ),
                        }
                    }
                } else if KNOWN_DYNAMIC_CODES.contains(&finding.code.as_str()) {
                    (
                        scan_id,
                        "fixed",
                        format!("[{}] 复测未再检出待处理项", finding.code),
                        "fixed",
                        finding.poe.clone(),
                    )
                } else {
                    (
                        scan_id,
                        "cannot_confirm",
                        format!("[{}] 复测扫描未覆盖该检查项，证据不足", finding.code),
                        "cannot_confirm",
                        finding.poe.clone(),
                    )
                }
            }
        };

        tx.execute(
            "INSERT INTO security_finding_retests (finding_id, user_id, outcome, evidence, scan_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![finding_id, user_id, outcome, retest_evidence, scan_id, now],
        )?;
        let retest_id = tx.last_insert_rowid();

        tx.execute(
            "UPDATE security_findings
             SET status = ?1,
                 last_checked_at = ?2,
                 retest_count = retest_count + 1,
                 evidence = CASE WHEN evidence = '' AND ?3 = 'still_reproducible' AND ?4 <> '' THEN ?4 ELSE evidence END,
                 poe = CASE WHEN evidence = '' AND ?3 = 'still_reproducible' AND ?4 <> '' THEN ?5 ELSE poe END
             WHERE id = ?6 AND user_id = ?7",
            params![new_status, now, outcome, retest_evidence, new_poe, finding_id, user_id],
        )?;

        let retest = tx.query_row(
            &format!("SELECT {RETEST_COLUMNS} FROM security_finding_retests WHERE id = ?1"),
            params![retest_id],
            retest_from_row,
        )?;
        let updated_row = tx.query_row(
            &format!("SELECT {FINDING_COLUMNS} FROM security_findings WHERE id = ?1 AND user_id = ?2"),
            params![finding_id, user_id],
            finding_from_row,
        )?;
        let mut retests_map = load_retests_map(&tx, user_id, Some(finding_id))?;
        let updated = attach_retests(vec![updated_row], &mut retests_map)
            .into_iter()
            .next()
            .ok_or_else(|| AppError::Internal("retest updated finding missing".into()))?;
        tx.commit()?;
        Ok((updated, retest))
    })
    .await
}

pub(super) async fn retest(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let user_id = access.user_id;
    let state = access.state.clone();
    let existing = state
        .db
        .with_conn(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT {FINDING_COLUMNS} FROM security_findings WHERE id = ?1 AND user_id = ?2"
                ),
                params![id, user_id],
                finding_from_row,
            )
            .optional()
            .map_err(Into::into)
        })
        .await?;
    let Some(existing) = existing else {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "not_found",
            "安全发现不存在",
        ));
    };

    let scan_started_at = now_unix();
    let scan_result = match build_scan_report(&state).await {
        Ok(items) => {
            let score = super::scan_score(&items);
            let finished_at = now_unix();
            let payload = serde_json::to_string(&items).unwrap_or_else(|_| "[]".into());
            let db = state.db.clone();
            let scan_id = db
                .with_conn(move |c| -> Result<i64, AppError> {
                    c.execute(
                        "INSERT INTO security_scans (started_at, finished_at, score, items_json, status)
                         VALUES (?1, ?2, ?3, ?4, 'completed')",
                        params![scan_started_at, finished_at, score, payload],
                    )?;
                    Ok(c.last_insert_rowid())
                })
                .await?;
            Ok((Some(scan_id), items))
        }
        Err(err) => {
            let db = state.db.clone();
            let finished_at = now_unix();
            let _ = db
                .with_conn(move |c| {
                    c.execute(
                        "INSERT INTO security_scans (started_at, finished_at, score, items_json, status)
                         VALUES (?1, ?2, 0, '[]', 'failed')",
                        params![scan_started_at, finished_at],
                    )?;
                    Ok(())
                })
                .await;
            Err(format!("{}: {err}", err.code()))
        }
    };

    let now = now_unix();
    let apply_res = apply_retest_outcome(&state.db, user_id, id, scan_result, now).await;
    let (detail, result) = match apply_res {
        Ok((finding, retest)) => (
            json!({
                "finding_id": id,
                "code": existing.code,
                "outcome": retest.outcome,
                "scan_id": retest.scan_id,
                "status": finding.status,
                "retest_count": finding.retest_count,
            }),
            Ok(json!({
                "finding": finding,
                "retest": retest,
            })),
        ),
        Err(err) => (
            json!({
                "finding_id": id,
                "code": existing.code,
            }),
            Err(err),
        ),
    };
    let data = access
        .audited(
            "security.finding.retest",
            &format!("finding:{id}:{}", existing.code),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(begin) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..begin]);
        let after_begin = &rest[begin..];
        let header_end = after_begin.find("-----");
        if header_end.is_some()
            && let Some(end_marker) = after_begin.find("-----END ")
            && let Some(close_rel) = after_begin[end_marker + 9..].find("-----")
        {
            out.push_str("[REDACTED_PRIVATE_KEY]");
            rest = &after_begin[end_marker + 9 + close_rel + 5..];
            continue;
        }
        out.push_str("[REDACTED_PRIVATE_KEY]");
        rest = "";
        break;
    }
    out.push_str(rest);
    out
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn redact_ci_markers(input: &str) -> String {
    const MARKERS: [&str; 19] = [
        "access_token=",
        "access_token:",
        "refresh_token=",
        "refresh_token:",
        "secret_key=",
        "secret_key:",
        "private_key=",
        "private_key:",
        "api_key=",
        "api_key:",
        "passphrase=",
        "passphrase:",
        "password=",
        "password:",
        "passwd=",
        "passwd:",
        "token=",
        "token:",
        "secret=",
    ];
    const HEADER_MARKERS: [&str; 4] = ["secret:", "authorization:", "cookie:", "bearer "];

    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let lower = rest.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut best: Option<(usize, usize)> = None;
        for marker in MARKERS.iter().chain(HEADER_MARKERS.iter()) {
            let mut offset = 0;
            while let Some(rel) = lower[offset..].find(marker) {
                let idx = offset + rel;
                let left_ok = idx == 0 || !is_word_char(bytes[idx - 1]);
                if left_ok {
                    if best.is_none_or(|(b_idx, b_len)| {
                        idx < b_idx || (idx == b_idx && marker.len() > b_len)
                    }) {
                        best = Some((idx, marker.len()));
                    }
                    break;
                }
                offset = idx + marker.len();
            }
        }
        let Some((idx, len)) = best else {
            out.push_str(rest);
            break;
        };
        let end_marker = idx + len;
        // 确保不会因 ASCII lower 长度差异越界
        if !rest.is_char_boundary(idx) || !rest.is_char_boundary(end_marker) {
            out.push_str(rest);
            break;
        }
        out.push_str(&rest[..end_marker]);
        let tail = &rest[end_marker..];
        let trimmed = tail.trim_start_matches([' ', '\t']);
        let ws_len = tail.len() - trimmed.len();
        out.push_str(&tail[..ws_len]);
        let mut after_scheme = trimmed;
        if rest[idx..end_marker].eq_ignore_ascii_case("authorization:") {
            let trimmed_lower = trimmed.to_ascii_lowercase();
            for scheme in ["bearer ", "basic ", "token "] {
                if trimmed_lower.starts_with(scheme) {
                    out.push_str(&trimmed[..scheme.len()]);
                    after_scheme = trimmed[scheme.len()..].trim_start_matches([' ', '\t']);
                    break;
                }
            }
        }
        out.push_str("***");
        let val_end = after_scheme
            .find(['&', ';', ' ', '\t', '\n', '\r', ','])
            .unwrap_or(after_scheme.len());
        rest = &after_scheme[val_end..];
    }
    out
}

/// 导出前对自由文本做强脱敏：保留 `PermitRootLogin=yes` / `PasswordAuthentication=yes` /
/// `PermitEmptyPasswords=yes` 等配置指令，同时擦除私钥块、口令、令牌、Cookie 与 Bearer 凭证。
pub(super) fn sanitize_export_text(raw: &str) -> String {
    let no_pem = redact_pem_blocks(raw);
    let no_markers = redact_ci_markers(&no_pem);
    sanitize_text(&no_markers)
}

pub(super) async fn export(access: FileAccess) -> Result<Response, AppError> {
    let user_id = access.user_id;
    let exported_at = now_unix();
    let payload = access
        .state
        .db
        .with_conn(move |conn| -> Result<Value, AppError> {
            let mut f_stmt = conn.prepare(&format!(
                "SELECT {FINDING_COLUMNS} FROM security_findings WHERE user_id = ?1 ORDER BY last_checked_at DESC, id DESC"
            ))?;
            let f_rows = f_stmt
                .query_map(params![user_id], finding_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut r_stmt = conn.prepare(&format!(
                "SELECT {RETEST_COLUMNS} FROM security_finding_retests WHERE user_id = ?1 ORDER BY id DESC"
            ))?;
            let mut all_retests: Vec<FindingRetest> = r_stmt
                .query_map(params![user_id], retest_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for r in &mut all_retests {
                r.evidence = sanitize_export_text(&r.evidence);
            }

            let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
            let mut by_severity: BTreeMap<String, usize> = BTreeMap::new();
            let mut by_poe: BTreeMap<String, usize> = BTreeMap::new();
            let mut by_outcome: BTreeMap<String, usize> = BTreeMap::new();
            for s in VALID_STATUSES {
                by_status.insert(s.to_string(), 0);
            }
            for s in VALID_SEVERITIES {
                by_severity.insert(s.to_string(), 0);
            }
            for p in ["direct", "inferred", "unknown"] {
                by_poe.insert(p.to_string(), 0);
            }
            for o in ["still_reproducible", "fixed", "cannot_confirm"] {
                by_outcome.insert(o.to_string(), 0);
            }

            let mut findings_json = Vec::with_capacity(f_rows.len());
            let mut sorted_rows = f_rows;
            sorted_rows.sort_by(|a, b| {
                severity_rank(&a.severity)
                    .cmp(&severity_rank(&b.severity))
                    .then_with(|| b.last_checked_at.cmp(&a.last_checked_at))
                    .then_with(|| b.id.cmp(&a.id))
            });
            for row in sorted_rows {
                *by_status.entry(row.status.clone()).or_insert(0) += 1;
                *by_severity.entry(row.severity.clone()).or_insert(0) += 1;
                *by_poe.entry(row.poe.clone()).or_insert(0) += 1;
                findings_json.push(json!({
                    "id": row.id,
                    "code": sanitize_export_text(&row.code),
                    "title": sanitize_export_text(&row.title),
                    "severity": row.severity,
                    "evidence": sanitize_export_text(&row.evidence),
                    "poe": row.poe,
                    "status": row.status,
                    "first_seen_at": row.first_seen_at,
                    "last_checked_at": row.last_checked_at,
                    "retest_count": row.retest_count,
                    "notes": sanitize_export_text(&row.notes),
                }));
            }

            let retests_json: Vec<Value> = all_retests
                .into_iter()
                .map(|r| {
                    *by_outcome.entry(r.outcome.clone()).or_insert(0) += 1;
                    json!({
                        "id": r.id,
                        "finding_id": r.finding_id,
                        "outcome": r.outcome,
                        "evidence": r.evidence,
                        "scan_id": r.scan_id,
                        "created_at": r.created_at,
                    })
                })
                .collect();

            Ok(sanitize_json(&json!({
                "exported_at": exported_at,
                "summary": {
                    "total_findings": findings_json.len(),
                    "total_retests": retests_json.len(),
                    "by_status": by_status,
                    "by_severity": by_severity,
                    "by_poe": by_poe,
                    "by_retest_outcome": by_outcome,
                },
                "findings": findings_json,
                "retests": retests_json,
            })))
        })
        .await?;

    let body = serde_json::to_vec_pretty(&payload)
        .map_err(|e| AppError::Internal(format!("serialize findings export: {e}")))?;
    let filename = format!("zaook-security-findings-{exported_at}.json");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .map_err(|e| AppError::Internal(format!("findings export filename: {e}")))?,
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok((headers, body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::AppState, auth::sha256_hex, config::Config, metrics::MetricsHub, security::item,
    };
    use tokio::net::{TcpListener, TcpStream};

    struct TestApp {
        root: std::path::PathBuf,
        state: AppState,
        addr: std::net::SocketAddr,
        admin_id: i64,
        operator_id: i64,
    }

    impl TestApp {
        async fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "zaook-findings-{label}-{}-{}",
                std::process::id(),
                crate::auth::random_hex(6)
            ));
            let resolved =
                Config::load_or_init(Some(&root.join("panel.toml")), Some(&root.join("data")))
                    .unwrap();
            let db = Db::open(&resolved.config.storage.db_path).unwrap();
            let now = now_unix();
            let admin_id = db
                .create_user_with_role("admin".into(), "!".into(), "admin", now)
                .await
                .unwrap();
            let operator_id = db
                .create_user_with_role("ops".into(), "!".into(), "operator", now)
                .await
                .unwrap();
            let viewer_id = db
                .create_user_with_role("viewer".into(), "!".into(), "viewer", now)
                .await
                .unwrap();
            for (uid, tok) in [
                (admin_id, "tok-admin"),
                (operator_id, "tok-ops"),
                (viewer_id, "tok-viewer"),
            ] {
                db.create_session(
                    uid,
                    sha256_hex(tok),
                    "csrf".into(),
                    "127.0.0.1".into(),
                    "test".into(),
                    now,
                    now + 3600,
                )
                .await
                .unwrap();
            }
            let state = AppState::new(resolved.config, resolved.config_path, db, MetricsHub::new())
                .await
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = crate::api_router(state.clone());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self {
                root,
                state,
                addr,
                admin_id,
                operator_id,
            }
        }

        async fn req(
            &self,
            method: &str,
            path: &str,
            token: &str,
            body: &str,
        ) -> (u16, String, Vec<u8>) {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let ct = if body.is_empty() {
                ""
            } else {
                "Content-Type: application/json\r\n"
            };
            let req = format!(
                "{method} /api/v1{path} HTTP/1.0\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nX-CSRF-Token: csrf\r\n{ct}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.unwrap();
            let end = raw.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
            let payload = raw.split_off(end + 4);
            let head = String::from_utf8(raw).unwrap();
            let status: u16 = head
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse()
                .unwrap();
            (status, head, payload)
        }
    }

    impl Drop for TestApp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[tokio::test]
    async fn schema_additive_tables_and_constraints_enforced() {
        let app = TestApp::new("schema").await;
        let db = &app.state.db;
        let uid = app.admin_id;
        let res = db
            .with_conn(move |c| {
                c.execute(
                    "INSERT INTO security_findings
                     (user_id, code, title, severity, evidence, poe, status, first_seen_at, last_checked_at)
                     VALUES (?1, 'c1', 't', 'bogus', 'ev', 'direct', 'open', 1, 1)",
                    params![uid],
                )
                .map_err(Into::into)
            })
            .await;
        assert!(res.is_err(), "invalid severity CHECK must fail");

        let bad_poe = db
            .with_conn(move |c| {
                c.execute(
                    "INSERT INTO security_findings
                     (user_id, code, title, severity, evidence, poe, status, first_seen_at, last_checked_at)
                     VALUES (?1, 'c2', 't', 'high', 'ev', 'guessed', 'open', 1, 1)",
                    params![uid],
                )
                .map_err(Into::into)
            })
            .await;
        assert!(bad_poe.is_err(), "invalid poe CHECK must fail");

        let bad_status = db
            .with_conn(move |c| {
                c.execute(
                    "INSERT INTO security_findings
                     (user_id, code, title, severity, evidence, poe, status, first_seen_at, last_checked_at)
                     VALUES (?1, 'c3', 't', 'high', 'ev', 'direct', 'closed', 1, 1)",
                    params![uid],
                )
                .map_err(Into::into)
            })
            .await;
        assert!(bad_status.is_err(), "invalid status CHECK must fail");

        // Verify valid values accepted & cascade delete removes retests
        assert!(VALID_POES.contains(&"direct"));
        assert!(VALID_OUTCOMES.contains(&"still_reproducible"));
        let fid = db
            .with_conn(move |c| -> Result<i64, AppError> {
                c.execute(
                    "INSERT INTO security_findings
                     (user_id, code, title, severity, evidence, poe, status, first_seen_at, last_checked_at)
                     VALUES (?1, 'c_ok', 'ok', 'low', 'ev', 'inferred', 'open', 1, 1)",
                    params![uid],
                )?;
                let id = c.last_insert_rowid();
                c.execute(
                    "INSERT INTO security_finding_retests (finding_id, user_id, outcome, evidence, created_at)
                     VALUES (?1, ?2, 'fixed', 'retest ev', 2)",
                    params![id, uid],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        let bad_outcome = db
            .with_conn(move |c| {
                c.execute(
                    "INSERT INTO security_finding_retests (finding_id, user_id, outcome, evidence, created_at)
                     VALUES (?1, ?2, 'maybe', 'ev', 3)",
                    params![fid, uid],
                )
                .map_err(Into::into)
            })
            .await;
        assert!(bad_outcome.is_err(), "invalid outcome CHECK must fail");

        // Reopening an existing epoch-1 DB without these tables must recreate them via FEATURE_SCHEMA.
        let db_path = app.root.join("data").join("zaook.db");
        let db_path = if db_path.exists() {
            db_path
        } else {
            let cfg = Config::load_or_init(
                Some(&app.root.join("panel.toml")),
                Some(&app.root.join("data")),
            )
            .unwrap();
            cfg.config.storage.db_path
        };
        db.with_conn(|c| {
            c.execute_batch("DROP TABLE security_finding_retests; DROP TABLE security_findings;")
                .map_err(Into::into)
        })
        .await
        .unwrap();
        let reopened = Db::open(&db_path).unwrap();
        let count: i64 = reopened
            .with_conn(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('security_findings', 'security_finding_retests')",
                    [],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        assert_eq!(
            count, 2,
            "FEATURE_SCHEMA must recreate additive tables on reopen"
        );
    }

    #[tokio::test]
    async fn derive_and_upsert_handles_poe_evidence_and_preserves_missing() {
        let app = TestApp::new("upsert").await;
        let db = &app.state.db;
        let items = vec![
            item(
                "pass_item",
                "OK",
                "info",
                "pass",
                "PermitRootLogin=no",
                "",
                None,
            ),
            item(
                "ssh_root_login",
                "SSH root 登录",
                "high",
                "fail",
                "PermitRootLogin=yes，允许 root 登录",
                "",
                None,
            ),
            item(
                "firewall_status",
                "仅检测到 nftables",
                "medium",
                "warning",
                "面板专属入站规则不代表全局防火墙策略已启用。",
                "",
                None,
            ),
            item("empty_ev", "无证据告警", "low", "warning", "   ", "", None),
        ];
        let s1 = sync_from_scan(db, app.admin_id, &items, 100).await.unwrap();
        assert_eq!(
            s1,
            SyncSummary {
                created: 3,
                updated: 0,
                total: 3
            }
        );

        let f_root = derive_finding(&items[1]).unwrap();
        assert_eq!(f_root.poe, "direct");
        assert_eq!(initial_status(&f_root.poe, &f_root.evidence), "verified");
        let f_nft = derive_finding(&items[2]).unwrap();
        assert_eq!(f_nft.poe, "inferred");
        assert_eq!(initial_status(&f_nft.poe, &f_nft.evidence), "open");
        let f_empty = derive_finding(&items[3]).unwrap();
        assert_eq!(f_empty.poe, "unknown");
        assert!(f_empty.evidence.is_empty());
        assert_eq!(initial_status(&f_empty.poe, &f_empty.evidence), "open");

        // Repeat scan: omits empty_ev, updates ssh_root_login evidence, upgrades firewall_status? No, still inferred.
        let items2 = vec![item(
            "ssh_root_login",
            "SSH root 登录仍启用",
            "critical",
            "fail",
            "PermitRootLogin=yes，再次命中",
            "",
            None,
        )];
        let s2 = sync_from_scan(db, app.admin_id, &items2, 200)
            .await
            .unwrap();
        assert_eq!(
            s2,
            SyncSummary {
                created: 0,
                updated: 1,
                total: 1
            }
        );

        let (status, _, body) = app.req("GET", "/security/findings", "tok-admin", "").await;
        assert_eq!(status, 200);
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        let list = parsed["data"]["items"].as_array().unwrap();
        assert_eq!(list.len(), 3, "missing findings must not be auto-deleted");
        let ssh = list.iter().find(|v| v["code"] == "ssh_root_login").unwrap();
        assert_eq!(ssh["severity"], "critical");
        assert_eq!(ssh["first_seen_at"], 100);
        assert_eq!(ssh["last_checked_at"], 200);
        assert!(ssh["evidence"].as_str().unwrap().contains("再次命中"));
        assert_eq!(ssh["status"], "verified");
        assert_eq!(ssh["poe"], "direct");
        let empty = list.iter().find(|v| v["code"] == "empty_ev").unwrap();
        assert_eq!(empty["poe"], "unknown");
        assert_eq!(empty["status"], "open");
    }

    #[tokio::test]
    async fn status_transitions_and_verified_evidence_guard() {
        let app = TestApp::new("transitions").await;
        let db = &app.state.db;
        let items = vec![
            item("empty_ev", "无证据", "low", "warning", "", "", None),
            item(
                "inferred_ev",
                "推断项",
                "medium",
                "warning",
                "策略提示需要人工复核。",
                "",
                None,
            ),
            item(
                "direct_ev",
                "直接项",
                "high",
                "fail",
                "PermitRootLogin=yes",
                "",
                None,
            ),
        ];
        sync_from_scan(db, app.admin_id, &items, 100).await.unwrap();
        let (_, _, body) = app.req("GET", "/security/findings", "tok-admin", "").await;
        let list: Value = serde_json::from_slice(&body).unwrap();
        let find_id = |code: &str| {
            list["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["code"] == code)
                .unwrap()["id"]
                .as_i64()
                .unwrap()
        };
        let empty_id = find_id("empty_ev");
        let inferred_id = find_id("inferred_ev");
        let direct_id = find_id("direct_ev");

        // Cannot verify finding with empty evidence / unknown POE
        let (st, _, body) = app
            .req(
                "PATCH",
                &format!("/security/findings/{empty_id}"),
                "tok-admin",
                r#"{"status":"verified"}"#,
            )
            .await;
        assert_eq!(st, 400);
        assert!(String::from_utf8_lossy(&body).contains("evidence_required_for_verified"));

        // Invalid transition: open -> fixed
        let (st, _, body) = app
            .req(
                "PATCH",
                &format!("/security/findings/{inferred_id}"),
                "tok-admin",
                r#"{"status":"fixed"}"#,
            )
            .await;
        assert_eq!(st, 400);
        assert!(String::from_utf8_lossy(&body).contains("invalid_status_transition"));

        // Unknown status
        let (st, _, body) = app
            .req(
                "PATCH",
                &format!("/security/findings/{inferred_id}"),
                "tok-admin",
                r#"{"status":"bogus"}"#,
            )
            .await;
        assert_eq!(st, 400);
        assert!(String::from_utf8_lossy(&body).contains("invalid_finding_status"));

        // Valid: inferred open -> verified with notes
        let (st, _, body) = app
            .req(
                "PATCH",
                &format!("/security/findings/{inferred_id}"),
                "tok-admin",
                r#"{"status":"verified","notes":"人工确认完毕"}"#,
            )
            .await;
        assert_eq!(st, 200);
        let updated: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(updated["data"]["status"], "verified");
        assert_eq!(updated["data"]["notes"], "人工确认完毕");

        // Valid: direct verified -> fixed; invalid: fixed -> ignored
        let (st, _, _) = app
            .req(
                "PATCH",
                &format!("/security/findings/{direct_id}"),
                "tok-admin",
                r#"{"status":"fixed"}"#,
            )
            .await;
        assert_eq!(st, 200);
        let (st, _, body) = app
            .req(
                "PATCH",
                &format!("/security/findings/{direct_id}"),
                "tok-admin",
                r#"{"status":"ignored"}"#,
            )
            .await;
        assert_eq!(st, 400);
        assert!(String::from_utf8_lossy(&body).contains("invalid_status_transition"));

        // Verify audit entry written for security.finding.update
        let audits: i64 = db
            .with_conn(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action = 'security.finding.update' AND result = 'success'",
                    [],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        assert_eq!(audits, 2);
    }

    #[tokio::test]
    async fn retest_covers_all_three_outcomes_and_preserves_history() {
        let app = TestApp::new("retest").await;
        let db = &app.state.db;
        let items = vec![
            item(
                "ssh_root_login",
                "SSH root",
                "high",
                "fail",
                "PermitRootLogin=yes",
                "",
                None,
            ),
            item(
                "pending_ban_plans",
                "待确认封禁",
                "low",
                "warning",
                "2 条登录/SSH 爆破封禁计划处于 dry-run 状态，尚未写入防火墙。",
                "",
                None,
            ),
        ];
        sync_from_scan(db, app.admin_id, &items, 100).await.unwrap();
        let (_, _, body) = app.req("GET", "/security/findings", "tok-admin", "").await;
        let list: Value = serde_json::from_slice(&body).unwrap();
        let find_id = |code: &str| {
            list["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["code"] == code)
                .unwrap()["id"]
                .as_i64()
                .unwrap()
        };
        let ssh_id = find_id("ssh_root_login");
        let ban_id = find_id("pending_ban_plans");

        // 1. still_reproducible
        let (f1, r1) = apply_retest_outcome(
            db,
            app.admin_id,
            ssh_id,
            Ok((
                Some(10),
                vec![item(
                    "ssh_root_login",
                    "SSH root",
                    "high",
                    "fail",
                    "PermitRootLogin=yes; 复测仍命中",
                    "",
                    None,
                )],
            )),
            200,
        )
        .await
        .unwrap();
        assert_eq!(r1.outcome, "still_reproducible");
        assert_eq!(r1.scan_id, Some(10));
        assert_eq!(f1.status, "verified");
        assert_eq!(f1.retest_count, 1);
        assert_eq!(
            f1.evidence, "[ssh_root_login] PermitRootLogin=yes",
            "original evidence must be preserved"
        );

        // 2. cannot_confirm (scan failure)
        let (f2, r2) = apply_retest_outcome(
            db,
            app.admin_id,
            ssh_id,
            Err("command_failed: timeout".into()),
            300,
        )
        .await
        .unwrap();
        assert_eq!(r2.outcome, "cannot_confirm");
        assert_eq!(r2.scan_id, None);
        assert_eq!(f2.status, "cannot_confirm");
        assert_eq!(f2.retest_count, 2);
        assert_eq!(f2.retests.len(), 2, "history preserved");

        // 3. fixed (explicit pass item)
        let (f3, r3) = apply_retest_outcome(
            db,
            app.admin_id,
            ssh_id,
            Ok((
                Some(11),
                vec![item(
                    "ssh_root_login",
                    "SSH root",
                    "info",
                    "pass",
                    "PermitRootLogin=no",
                    "",
                    None,
                )],
            )),
            400,
        )
        .await
        .unwrap();
        assert_eq!(r3.outcome, "fixed");
        assert_eq!(f3.status, "fixed");
        assert_eq!(f3.retest_count, 3);
        assert_eq!(f3.retests.len(), 3);
        assert_eq!(f3.latest_retest.as_ref().unwrap().id, r3.id);

        // 4. fixed (dynamic omitted item pending_ban_plans)
        let (fb, rb) = apply_retest_outcome(db, app.admin_id, ban_id, Ok((Some(12), vec![])), 450)
            .await
            .unwrap();
        assert_eq!(rb.outcome, "fixed");
        assert_eq!(fb.status, "fixed");

        // 5. HTTP POST /security/findings/{id}/retest triggers real scan + audit
        let (st, _, body) = app
            .req(
                "POST",
                &format!("/security/findings/{ssh_id}/retest"),
                "tok-admin",
                "{}",
            )
            .await;
        assert_eq!(st, 200);
        let res: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(res["data"]["finding"]["retest_count"], 4);
        assert!(res["data"]["retest"]["scan_id"].as_i64().is_some());
        let audits: i64 = db
            .with_conn(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action = 'security.finding.retest' AND result = 'success'",
                    [],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        assert_eq!(audits, 1);
    }

    #[tokio::test]
    async fn user_isolation_export_desensitization_and_rbac() {
        let app = TestApp::new("isolation").await;
        let db = &app.state.db;
        let secret_detail = "PermitRootLogin=yes password=supersecret token=tok123 api_key=key999 Authorization: Bearer bbb999 Cookie: sid=ccc999 -----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----";
        sync_from_scan(
            db,
            app.admin_id,
            &[item(
                "ssh_root_login",
                "Admin finding",
                "high",
                "fail",
                secret_detail,
                "",
                None,
            )],
            100,
        )
        .await
        .unwrap();
        sync_from_scan(
            db,
            app.operator_id,
            &[item(
                "ssh_root_login",
                "Ops finding",
                "medium",
                "warning",
                "PasswordAuthentication=yes",
                "",
                None,
            )],
            100,
        )
        .await
        .unwrap();

        let (_, _, admin_body) = app.req("GET", "/security/findings", "tok-admin", "").await;
        let admin_json: Value = serde_json::from_slice(&admin_body).unwrap();
        let admin_fid = admin_json["data"]["items"][0]["id"].as_i64().unwrap();

        let (_, _, ops_body) = app.req("GET", "/security/findings", "tok-ops", "").await;
        let ops_json: Value = serde_json::from_slice(&ops_body).unwrap();
        assert_eq!(ops_json["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(ops_json["data"]["items"][0]["title"], "Ops finding");

        // Cross-user PATCH & retest must return 404
        let (st, _, _) = app
            .req(
                "PATCH",
                &format!("/security/findings/{admin_fid}"),
                "tok-ops",
                r#"{"notes":"hijack"}"#,
            )
            .await;
        assert_eq!(st, 404);
        let (st, _, _) = app
            .req(
                "POST",
                &format!("/security/findings/{admin_fid}/retest"),
                "tok-ops",
                "{}",
            )
            .await;
        assert_eq!(st, 404);

        // Export desensitization
        let (st, head, body) = app
            .req("GET", "/security/findings/export", "tok-admin", "")
            .await;
        assert_eq!(st, 200);
        assert!(
            head.to_ascii_lowercase()
                .contains("attachment; filename=\"zaook-security-findings-")
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("x-content-type-options: nosniff")
        );
        let text = String::from_utf8(body).unwrap();
        for leaked in [
            "supersecret",
            "tok123",
            "key999",
            "bbb999",
            "ccc999",
            "MIIE",
        ] {
            assert!(!text.contains(leaked), "export leaked secret: {leaked}");
        }
        assert!(text.contains("PermitRootLogin=yes"));
        assert!(text.contains("[REDACTED_PRIVATE_KEY]"));
        let exp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(exp["summary"]["total_findings"], 1);
        assert!(exp["findings"][0].get("user_id").is_none());

        // Ops export also keeps PasswordAuthentication=yes and isolates from admin
        let (st, _, ops_exp_body) = app
            .req("GET", "/security/findings/export", "tok-ops", "")
            .await;
        assert_eq!(st, 200);
        let ops_exp_text = String::from_utf8(ops_exp_body).unwrap();
        assert!(ops_exp_text.contains("PasswordAuthentication=yes"));
        assert!(!ops_exp_text.contains("Admin finding"));

        // RBAC: viewer can read & export, cannot patch or retest
        let (st, _, _) = app.req("GET", "/security/findings", "tok-viewer", "").await;
        assert_eq!(st, 200);
        let (st, _, _) = app
            .req("GET", "/security/findings/export", "tok-viewer", "")
            .await;
        assert_eq!(st, 200);
        let (st, _, _) = app
            .req(
                "PATCH",
                &format!("/security/findings/{admin_fid}"),
                "tok-viewer",
                r#"{"notes":"nope"}"#,
            )
            .await;
        assert_eq!(st, 403);
        let (st, _, _) = app
            .req(
                "POST",
                &format!("/security/findings/{admin_fid}/retest"),
                "tok-viewer",
                "{}",
            )
            .await;
        assert_eq!(st, 403);
    }

    #[test]
    fn sanitize_export_text_preserves_ssh_directives_and_redacts_secrets() {
        let raw = "PermitEmptyPasswords=yes PasswordAuthentication=yes password=abc SECRET=xyz token: 123";
        let clean = sanitize_export_text(raw);
        assert!(clean.contains("PermitEmptyPasswords=yes"));
        assert!(clean.contains("PasswordAuthentication=yes"));
        assert!(!clean.contains("abc"));
        assert!(!clean.contains("xyz"));
        assert!(!clean.contains("123"));
    }

    #[tokio::test]
    async fn run_scan_endpoint_syncs_findings_and_writes_sync_audit() {
        let app = TestApp::new("scan_sync").await;
        let (st, _, _) = app.req("POST", "/security/scan", "tok-admin", "{}").await;
        assert_eq!(st, 200);
        let audits: i64 = app
            .state
            .db
            .with_conn(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action = 'security.finding.sync' AND result = 'success'",
                    [],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        assert_eq!(audits, 1);
    }
}
