//! Personal service profiles. Mail stays in the existing permission-gated mail store.
mod cloudflare;
mod monitoring;
mod muse;
mod operations;

pub(crate) fn spawn_reminders(state: AppState) {
    monitoring::spawn(state);
}

use axum::{
    Json, Router,
    extract::{Path, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::{OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, json_body},
    db::Db,
    error::AppError,
    hub::Access,
};

type Reply = Result<Json<ApiResponse<Value>>, AppError>;
type Payload = Result<Json<Input>, JsonRejection>;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/connections", get(list).post(create))
        .route("/connections/{id}", put(update).delete(remove))
        .route("/connections/{id}/test", post(test_connection))
        .route("/connections/{id}/rotate", post(operations::rotate))
        .route("/connections/{id}/usage/import", post(operations::import))
        .route("/connections/{id}/usage/muse", post(muse::import))
        .route("/connections/{id}/checks", get(list_checks))
}

fn unavailable() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "connection_unavailable",
        "连接不存在或不可用",
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    revision: Option<i64>,
    kind: String,
    name: String,
    #[serde(default)]
    account: String,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default)]
    model: String,
    #[serde(default)]
    token: String,
    quota_used: Option<i64>,
    quota_limit: Option<i64>,
    #[serde(default)]
    quota_unit: String,
    #[serde(default)]
    quota_period: String,
    #[serde(default)]
    quota_reset_on: Option<String>,
    #[serde(default)]
    quota_source: String,
    #[serde(default)]
    resource_scope: String,
    expires_on: Option<String>,
}

fn enabled() -> bool {
    true
}

fn validate_token(token: &str) -> Result<(), AppError> {
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|c| c.is_ascii_graphic()) {
        return Err(AppError::Validation(
            "令牌应为 1 至 4096 个不含空白的可打印 ASCII 字符".into(),
        ));
    }
    Ok(())
}

fn validate_quota(
    used: Option<i64>,
    limit: Option<i64>,
    unit: &str,
    period: &str,
) -> Result<(), AppError> {
    if !matches!(
        unit,
        "次" | "积分" | "Token" | "MB" | "GB" | "分钟" | "个" | "%"
    ) {
        return Err(AppError::Validation("请选择有效的额度单位".into()));
    }
    const MAX: i64 = 9_007_199_254_740_991;
    if limit.is_some_and(|n| !(1..=MAX).contains(&n))
        || used.is_some_and(|n| !(0..=MAX).contains(&n))
        || (unit == "%" && limit.is_some_and(|n| n != 100))
    {
        return Err(AppError::Validation(
            "上限须为正整数，百分比上限为 100，已用量须为非负整数，均不超过 9007199254740991"
                .into(),
        ));
    }
    if !matches!(period, "none" | "day" | "month" | "one_time") {
        return Err(AppError::Validation("请选择有效的额度周期".into()));
    }
    Ok(())
}

// Account identifiers are visible labels, never a second credential input.
fn looks_like_credential(account: &str) -> bool {
    let value = account.trim();
    let lower = value.to_ascii_lowercase();
    [
        "bearer ",
        "basic ",
        "sk-",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "cfat_",
        "eyj",
        "-----begin ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        || value.contains([':', '=', '/', '\\'])
        || (value.len() >= 36
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            && value.bytes().any(|b| b.is_ascii_uppercase())
            && value.bytes().any(|b| b.is_ascii_lowercase()))
}

impl Input {
    fn validate(&mut self, creating: bool) -> Result<(), AppError> {
        let invalid = |msg: &str| AppError::Validation(msg.to_owned());
        if self.name.trim().is_empty()
            || self.name.trim().chars().count() > 64
            || self.name.contains(char::is_control)
        {
            return Err(invalid("连接名称应为 1 至 64 个字符"));
        }
        if self.account.chars().count() > 128 || self.account.contains(char::is_control) {
            return Err(invalid("账号标识应为单行，最多 128 个字符"));
        }
        if looks_like_credential(&self.account)
            || (!self.token.is_empty() && self.account.trim() == self.token)
        {
            return Err(invalid("账号标识只接受公开 ID 或别名，不要填写令牌或密钥"));
        }
        match self.kind.as_str() {
            "cloudflare" | "llm" => {
                if creating || !self.token.is_empty() {
                    validate_token(&self.token)?;
                }
            }
            "muse" | "bot" => {
                if !self.token.is_empty() {
                    return Err(invalid("手动记录的账号不接收令牌"));
                }
            }
            _ => return Err(invalid("不支持此连接类型")),
        }
        if self.kind == "llm" {
            if self.model.is_empty()
                || self.model.len() > 160
                || self.model.contains("://")
                || !self
                    .model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-+/:@".contains(&b))
            {
                return Err(invalid("请填写有效的模型 ID"));
            }
        } else if !self.model.is_empty() {
            return Err(invalid("只有模型服务可设置模型 ID"));
        }
        if self.quota_unit.is_empty() {
            self.quota_unit = "次".into();
        }
        if self.quota_period.is_empty() {
            self.quota_period = "none".into();
        }
        validate_quota(
            self.quota_used,
            self.quota_limit,
            &self.quota_unit,
            &self.quota_period,
        )?;
        if self.quota_source.is_empty() {
            self.quota_source = "manual".into();
        }
        match self.quota_source.as_str() {
            "manual" => {}
            "api" => return Err(invalid("额度来源 api 由系统保留，请使用 manual")),
            _ => return Err(invalid("请选择有效的额度来源")),
        }
        if self
            .quota_reset_on
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            self.quota_reset_on = None;
        }
        if self
            .expires_on
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            self.expires_on = None;
        }
        if self.resource_scope.trim().chars().count() > 256
            || self.resource_scope.contains(char::is_control)
        {
            return Err(invalid("资源范围应为单行，最多 256 个字符"));
        }
        Ok(())
    }
}

fn validate_iso_date(c: &rusqlite::Connection, date: &str, label: &str) -> Result<(), AppError> {
    let valid: bool = c.query_row(
        "SELECT date(?1, '+0 days') IS ?1 AND length(?1)=10 AND ?1 >= '0001-01-01'",
        [date],
        |row| row.get(0),
    )?;
    if !valid || date.len() != 10 {
        return Err(AppError::Validation(format!(
            "{label}须为有效的 YYYY-MM-DD 日期"
        )));
    }
    Ok(())
}

async fn save(db: &Db, owner: i64, id: Option<i64>, mut input: Input) -> Result<i64, AppError> {
    input.validate(id.is_none())?;
    let store = db.clone();
    db.with_conn(move |c| {
        if let Some(date) = &input.expires_on {
            validate_iso_date(c, date, "到期日")?;
        }
        if let Some(date) = &input.quota_reset_on {
            validate_iso_date(c, date, "额度重置日")?;
        }
        let enc = if input.token.is_empty() {
            String::new()
        } else {
            store.secret_store()?.encrypt(&input.token)?
        };
        let status = if matches!(input.kind.as_str(), "bot" | "muse") {
            "manual"
        } else {
            "unverified"
        };
        let tx = c.unchecked_transaction()?;
        if let Some(id) = id {
            operations::guard(&tx, owner, id, input.revision)?;
            if input.kind == "muse" {
                tx.execute("DELETE FROM muse_allowances WHERE connection_id=?2 AND EXISTS(
                    SELECT 1 FROM connections WHERE user_id=?1 AND id=?2 AND account<>?3)",
                    params![owner,id,input.account.trim()])?;
            }
            // Only a change to the actual quota clears the offline import provenance.
            tx.execute(
                "UPDATE connection_usage SET imported_at=NULL WHERE connection_id=?2 AND EXISTS(
                 SELECT 1 FROM connections WHERE user_id=?1 AND id=?2 AND
                 (quota_used IS NOT ?3 OR quota_limit IS NOT ?4 OR quota_unit<>?5 OR quota_period<>?6 OR quota_reset_on IS NOT ?7))",
                params![owner,id,input.quota_used,input.quota_limit,input.quota_unit,input.quota_period,input.quota_reset_on],
            )?;
            // Immutable kind prevents a label change from moving a credential to another service.
            let changed = tx.execute(
                "UPDATE connections SET name=?4,account=?5,enabled=?6,model=?7,
                    quota_used=?8,quota_limit=?9,quota_unit=?10,quota_period=?11,
                    quota_reset_on=?12,quota_source=?13,resource_scope=?14,expires_on=?15,
                    revision=revision+1
                 WHERE user_id=?1 AND id=?2 AND kind=?3",
                params![
                    owner,
                    id,
                    input.kind,
                    input.name.trim(),
                    input.account.trim(),
                    input.enabled,
                    input.model,
                    input.quota_used,
                    input.quota_limit,
                    input.quota_unit,
                    input.quota_period,
                    input.quota_reset_on,
                    input.quota_source,
                    input.resource_scope.trim(),
                    input.expires_on
                ],
            )?;
            if changed != 1 {
                return Err(unavailable());
            }
            let action = if enc.is_empty() {
                "编辑连接"
            } else {
                operations::replace_token(&tx, owner, id, &enc)?;
                "凭据已轮换"
            };
            monitoring::observe(&tx, owner, id, Some(action))?;
            tx.commit()?;
            return Ok(id);
        }
        tx.execute(
            "INSERT INTO connections (user_id,kind,name,account,enabled,model,quota_used,
                quota_limit,quota_unit,quota_period,quota_reset_on,quota_source,resource_scope,
                expires_on,token_enc,status)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                owner,
                input.kind,
                input.name.trim(),
                input.account.trim(),
                input.enabled,
                input.model,
                input.quota_used,
                input.quota_limit,
                input.quota_unit,
                input.quota_period,
                input.quota_reset_on,
                input.quota_source,
                input.resource_scope.trim(),
                input.expires_on,
                enc,
                status
            ],
        )?;
        let id = tx.last_insert_rowid();
        monitoring::observe(&tx, owner, id, Some("创建连接"))?;
        tx.commit()?;
        Ok(id)
    })
    .await
}

async fn delete(db: &Db, owner: i64, id: i64) -> Result<(), AppError> {
    db.with_conn(move |c| {
        match c.execute(
            "DELETE FROM connections WHERE user_id=?1 AND id=?2",
            [owner, id],
        ) {
            Ok(0) => Err(unavailable()),
            Ok(_) => Ok(()),
            Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) => {
                Err(AppError::api(
                    StatusCode::CONFLICT,
                    "connection_in_use",
                    "请先在 Bot 设置中解除与此连接的绑定",
                ))
            }
            Err(e) => Err(e.into()),
        }
    })
    .await
}

// The Bot allowlist excludes all user-entered text except strictly validated quota units and dates.
pub(crate) const SUMMARY: &str =
    "id,kind,status,quota_used,quota_limit,quota_unit,quota_period,quota_reset_on,
    expires_on,CAST(julianday(expires_on) - julianday(date('now')) AS INTEGER) AS days_left,
    checked_at,zone_count,active_zones,revision,
    token_expires_at,api_remaining,api_limit,api_window,api_resets_at,unixepoch() AS now,
    allowance_json,source AS muse_source";

pub(crate) const ACCOUNT_TABLES: &str = "connections
    LEFT JOIN connection_usage ON connection_usage.connection_id=connections.id
    LEFT JOIN muse_allowances ON muse_allowances.connection_id=connections.id";

pub(crate) use monitoring::account_health;

fn near_limit(used: i64, limit: i64) -> bool {
    i128::from(used) * 10 >= i128::from(limit) * 9
}

fn compute_health(
    status: &str,
    used: Option<i64>,
    limit: Option<i64>,
    days: Option<i64>,
) -> &'static str {
    let usage = used.zip(limit);
    if status == "invalid" || days.is_some_and(|d| d < 0) || usage.is_some_and(|(u, l)| u >= l) {
        "critical"
    } else if matches!(status, "limited" | "error")
        || days.is_some_and(|d| d <= 7)
        || usage.is_some_and(|(u, l)| near_limit(u, l))
    {
        "warning"
    } else if status == "verified" {
        "ok"
    } else {
        "unknown"
    }
}

fn summary(row: &Row<'_>) -> rusqlite::Result<Value> {
    let status: String = row.get("status")?;
    let used: Option<i64> = row.get("quota_used")?;
    let limit: Option<i64> = row.get("quota_limit")?;
    let days: Option<i64> = row.get("days_left")?;
    let mut item = json!({
        "id":row.get::<_,i64>("id")?, "kind":row.get::<_,String>("kind")?, "status":status,
        "quota_used":used, "quota_limit":limit, "quota_unit":row.get::<_,String>("quota_unit")?,
        "quota_period":row.get::<_,String>("quota_period")?,
        "quota_reset_on":row.get::<_,Option<String>>("quota_reset_on")?,
        "expires_on":row.get::<_,Option<String>>("expires_on")?, "days_left":days,
        "checked_at":row.get::<_,Option<i64>>("checked_at")?,
        "zone_count":row.get::<_,Option<i64>>("zone_count")?, "active_zones":row.get::<_,Option<i64>>("active_zones")?,
        "revision":row.get::<_,i64>("revision")?,
    });
    monitoring::add_provider_view(row, &mut item)?;
    Ok(item)
}

pub(crate) async fn summaries(db: &Db, user_id: i64, ids: &[i64]) -> Result<Vec<Value>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = ids.to_vec();
    db.with_conn(move |c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {SUMMARY} FROM {ACCOUNT_TABLES}
            WHERE user_id=?1 AND id=?2 AND enabled=1 AND kind<>'llm'"
        ))?;
        ids.into_iter()
            .map(|id| {
                stmt.query_row([user_id, id], summary)
                    .optional()?
                    .ok_or_else(unavailable)
            })
            .collect()
    })
    .await
}

fn check_view(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "status": row.get::<_, String>("status")?,
        "health": row.get::<_, String>("health")?,
        "detail": row.get::<_, String>("detail")?,
        "checked_at": row.get::<_, i64>("checked_at")?,
    }))
}

async fn items(db: &Db, user_id: i64) -> Result<Vec<Value>, AppError> {
    db.with_conn(move |c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {SUMMARY},name,account,model,enabled,quota_source,resource_scope,imported_at
             FROM {ACCOUNT_TABLES}
             WHERE user_id=?1 ORDER BY id DESC"
        ))?;
        let mut latest_stmt = c.prepare(
            "SELECT status,health,detail,checked_at FROM connection_checks
            WHERE user_id=?1 AND connection_id=?2 ORDER BY id DESC LIMIT 1",
        )?;
        let mut out = Vec::new();
        let rows = stmt.query_map([user_id], |row| {
            let mut item = summary(row)?;
            if item["kind"] == "muse" {
                item["muse_filename"] =
                    format!("{}-{}.json", user_id, row.get::<_, i64>("id")?).into();
            }
            item["name"] = row.get::<_, String>("name")?.into();
            item["account"] = row.get::<_, String>("account")?.into();
            item["model"] = row.get::<_, String>("model")?.into();
            item["enabled"] = row.get::<_, bool>("enabled")?.into();
            item["quota_source"] = row.get::<_, String>("quota_source")?.into();
            item["resource_scope"] = row.get::<_, String>("resource_scope")?.into();
            item["imported_at"] = row.get::<_, Option<i64>>("imported_at")?.into();
            Ok((row.get::<_, i64>("id")?, item))
        })?;
        for row in rows {
            let (conn_id, mut item) = row?;
            let latest = latest_stmt
                .query_row([user_id, conn_id], check_view)
                .optional()?;
            item["latest_check"] = latest.unwrap_or(Value::Null);
            out.push(item);
        }
        Ok(out)
    })
    .await
}

async fn checks(db: &Db, owner: i64, id: i64) -> Result<Vec<Value>, AppError> {
    db.with_conn(move |c| {
        let exists: bool = c
            .query_row(
                "SELECT 1 FROM connections WHERE user_id=?1 AND id=?2",
                [owner, id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !exists {
            return Err(unavailable());
        }
        let mut stmt = c.prepare(
            "SELECT id,status,health,detail,checked_at FROM connection_checks
            WHERE user_id=?1 AND connection_id=?2 ORDER BY id DESC LIMIT 20",
        )?;
        let rows = stmt.query_map([owner, id], |r| {
            let mut item = check_view(r)?;
            item["id"] = r.get::<_, i64>("id")?.into();
            Ok(item)
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .await
}

async fn list_checks(access: Access, Path(id): Path<i64>) -> Reply {
    let items = checks(&access.state.db, access.user_id, id).await?;
    let history = monitoring::history(&access.state.db, access.user_id, id).await?;
    Ok(Json(ApiResponse {
        data: json!({"items": items,"history":history}),
    }))
}

async fn list(access: Access) -> Reply {
    let state = &access.state;
    let items = items(&state.db, access.user_id).await?;
    let mail = access.allows("mail.read") && state.modules.is_enabled("mail");
    let mut mailboxes = Vec::new();
    if mail {
        for m in state.mail_worker.service.store.account_dtos().await? {
            let status = if !m.enabled {
                "disabled"
            } else if !m.last_error.is_empty() {
                "error"
            } else if m.last_sync_at.is_some() {
                "synced"
            } else {
                "pending"
            };
            mailboxes.push(
                json!({"id":m.id, "name":m.name, "email":m.email, "provider":m.provider,
                "status":status, "last_sync_at":m.last_sync_at}),
            );
        }
    }
    Ok(Json(ApiResponse {
        data: json!({"items":items, "mailboxes":mailboxes, "mail_enabled":mail,
        "can_manage":access.allows("connections.manage")}),
    }))
}

async fn credentials(
    db: &Db,
    owner: i64,
    id: i64,
    kind: &'static str,
) -> Result<(String, String, i64), AppError> {
    let store = db.clone();
    db.with_conn(move |c| {
        let (model, token, revision): (String, String, i64) = c.query_row(
            "SELECT model,token_enc,revision FROM connections WHERE user_id=?1 AND id=?2 AND kind=?3 AND enabled=1",
            params![owner,id,kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?.ok_or_else(unavailable)?;
        Ok((model, store.secret_store()?.decrypt(&token)?, revision))
    }).await
}

pub(crate) async fn llm_credentials(
    db: &Db,
    user_id: i64,
    id: i64,
) -> Result<(String, String, i64), AppError> {
    credentials(db, user_id, id, "llm").await
}

fn check_detail(check: &cloudflare::Check) -> String {
    match check.status {
        "verified" => match (check.active, check.total) {
            (Some(active), Some(total)) => format!("令牌有效，活跃区域 {active}/{total}"),
            _ => "令牌有效".to_string(),
        },
        "limited" => match check.total {
            Some(total) => format!("令牌有效，可见区域 {total} 个（区域读取受限）"),
            None => "令牌有效，区域读取受限".to_string(),
        },
        "invalid" => "令牌失效或被拒绝".to_string(),
        _ => "验证失败，请稍后重试".to_string(),
    }
}

fn insert_and_prune_check(
    c: &rusqlite::Connection,
    owner: i64,
    id: i64,
    status: &str,
    health: &str,
    detail: &str,
    checked_at: i64,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO connection_checks (user_id,connection_id,status,health,detail,checked_at)
        VALUES (?1,?2,?3,?4,?5,?6)",
        params![owner, id, status, health, detail, checked_at],
    )?;
    c.execute(
        "DELETE FROM connection_checks
        WHERE connection_id=?1 AND id NOT IN (
            SELECT id FROM connection_checks
            WHERE connection_id=?1
            ORDER BY id DESC
            LIMIT 50
        )",
        [id],
    )?;
    Ok(())
}

async fn record_check(
    db: &Db,
    owner: i64,
    id: i64,
    revision: i64,
    check: cloudflare::Check,
) -> Result<&'static str, AppError> {
    db.with_conn(move |c| {
        let tx = c.unchecked_transaction()?;
        // A verification begun before a rotation cannot bless the replacement token.
        if tx.execute(
            "UPDATE connections SET checked_at=unixepoch(),status=?4,zone_count=?5,active_zones=?6
            WHERE user_id=?1 AND id=?2 AND revision=?3 AND kind='cloudflare' AND enabled=1",
            params![owner, id, revision, check.status, check.total, check.active],
        )? == 0
        {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "connection_changed",
                "连接已变更，请刷新后重新验证",
            ));
        }
        let checked_at = tx.query_row(
            "SELECT checked_at FROM connections WHERE user_id=?1 AND id=?2",
            [owner, id],
            |row| row.get(0),
        )?;
        let failed = matches!(check.status, "error" | "invalid");
        let row_status = if failed { "error" } else { check.status };
        let detail = check_detail(&check);
        monitoring::update_provider(&tx, id, &check)?;
        let current = monitoring::observe(&tx, owner, id, Some(&detail))?;
        let health = if failed { "critical" } else { current };
        insert_and_prune_check(&tx, owner, id, row_status, health, &detail, checked_at)?;
        tx.commit()?;
        Ok(check.status)
    })
    .await
}

async fn record_check_failure(db: &Db, owner: i64, id: i64, revision: i64, detail: String) {
    let _ = db
        .with_conn(move |c| {
            let exists: Option<i64> = c
                .query_row(
                    "SELECT unixepoch() FROM connections
                    WHERE user_id=?1 AND id=?2 AND kind='cloudflare' AND revision=?3",
                    params![owner, id, revision],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(now) = exists {
                insert_and_prune_check(c, owner, id, "error", "critical", &detail, now)?;
            }
            Ok(())
        })
        .await;
}

async fn audit_result(access: &Access, action: &str, target: &str, ok: bool, detail: Value) {
    access
        .audit(
            action,
            target,
            if ok { "success" } else { "failure" },
            detail,
        )
        .await;
}

async fn test_connection(access: Access, Path(id): Path<i64>) -> Reply {
    let db = &access.state.db;
    let attempt = async {
        let (_, token, revision) = credentials(db, access.user_id, id, "cloudflare").await?;
        let check = tokio::task::spawn_blocking(move || cloudflare::verify(&token))
            .await
            .map_err(|_| AppError::Internal("Cloudflare verification task failed".into()))?;
        Ok::<_, AppError>((
            revision,
            record_check(db, access.user_id, id, revision, check).await,
        ))
    }
    .await;
    let revision = attempt.as_ref().ok().map(|(rev, _)| *rev);
    let result = attempt.and_then(|(_, outcome)| outcome);
    if let Err(err) = &result
        && err.code() != "connection_changed"
        && let Some(revision) = revision
    {
        let detail: String = err.public_message().chars().take(240).collect();
        record_check_failure(db, access.user_id, id, revision, detail).await;
    }
    audit_result(
        &access,
        "connections.test",
        &id.to_string(),
        matches!(result, Ok("verified" | "limited")),
        json!({"status":result.as_ref().ok()}),
    )
    .await;
    let status = result?;
    monitoring::notify(&access, id).await;
    Ok(Json(ApiResponse {
        data: json!({"id":id, "status":status}),
    }))
}

async fn create(access: Access, payload: Payload) -> Reply {
    write_connection(access, None, json_body(payload)?).await
}

async fn update(access: Access, Path(id): Path<i64>, payload: Payload) -> Reply {
    write_connection(access, Some(id), json_body(payload)?).await
}

async fn write_connection(access: Access, id: Option<i64>, input: Input) -> Reply {
    let action = if id.is_none() {
        "connections.create"
    } else if !input.token.is_empty() {
        "connections.rotate"
    } else {
        "connections.update"
    };
    let result = save(&access.state.db, access.user_id, id, input).await;
    let target = result
        .as_ref()
        .ok()
        .copied()
        .or(id)
        .map(|n| n.to_string())
        .unwrap_or_default();
    audit_result(&access, action, &target, result.is_ok(), json!({})).await;
    let id = result?;
    monitoring::notify(&access, id).await;
    Ok(Json(ApiResponse {
        data: json!({"id":id}),
    }))
}

async fn remove(access: Access, Path(id): Path<i64>) -> Reply {
    let result = delete(&access.state.db, access.user_id, id).await;
    audit_result(
        &access,
        "connections.delete",
        &id.to_string(),
        result.is_ok(),
        json!({}),
    )
    .await;
    result?;
    Ok(Json(ApiResponse {
        data: json!({"id":id}),
    }))
}

#[cfg(test)]
mod tests;
