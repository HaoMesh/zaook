use super::*;
use rusqlite::Connection;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rotation {
    pub revision: i64,
    pub token: String,
}

// The browser resolves JSON pointers locally. No provider document, endpoint,
// model, account label or credential belongs in this request or in the audit log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Usage {
    pub revision: i64,
    pub used: i64,
    pub limit: i64,
    pub unit: String,
    pub period: String,
    pub reset_on: Option<String>,
}

pub(super) fn guard(
    c: &Connection,
    owner: i64,
    id: i64,
    expected: Option<i64>,
) -> Result<(), AppError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let revision: i64 = c
        .query_row(
            "SELECT revision FROM connections WHERE user_id=?1 AND id=?2",
            [owner, id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(unavailable)?;
    if revision != expected {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "connection_changed",
            "连接已变更，请刷新后重试",
        ));
    }
    Ok(())
}

// Both rotation paths bump the revision inside their enclosing transaction.
// Only verification snapshots are invalidated, not the account's lifecycle log.
pub(super) fn replace_token(
    c: &Connection,
    owner: i64,
    id: i64,
    enc: &str,
) -> Result<(), AppError> {
    if c.execute("UPDATE connections SET token_enc=?3, status='unverified',checked_at=NULL,
        zone_count=NULL,active_zones=NULL WHERE user_id=?1 AND id=?2 AND kind IN ('cloudflare','llm')",
        params![owner,id,enc])? != 1 {return Err(unavailable());}
    c.execute(
        "DELETE FROM connection_checks WHERE user_id=?1 AND connection_id=?2",
        [owner, id],
    )?;
    c.execute(
        "UPDATE connection_usage SET token_expires_at=NULL,api_remaining=NULL,api_limit=NULL,
        api_window=NULL,api_resets_at=NULL WHERE connection_id=?1",
        [id],
    )?;
    Ok(())
}

pub(super) async fn rotate_token(
    db: &Db,
    owner: i64,
    id: i64,
    rotation: Rotation,
) -> Result<(), AppError> {
    validate_token(&rotation.token)?;
    let store = db.clone();
    db.with_conn(move |c| {
        let tx=c.unchecked_transaction()?;
        guard(&tx,owner,id,Some(rotation.revision))?;
        if tx.execute("UPDATE connections SET revision=revision+1 WHERE user_id=?1 AND id=?2 AND kind IN ('cloudflare','llm')",[owner,id])?==0 {
            return Err(unavailable());
        }
        let enc=store.secret_store()?.encrypt(&rotation.token)?;
        replace_token(&tx,owner,id,&enc)?;
        monitoring::observe(&tx,owner,id,Some("凭据已轮换"))?;
        tx.commit()?;
        Ok(())
    }).await
}

pub(super) async fn apply_usage(
    db: &Db,
    owner: i64,
    id: i64,
    usage: Usage,
) -> Result<(), AppError> {
    validate_quota(
        Some(usage.used),
        Some(usage.limit),
        &usage.unit,
        &usage.period,
    )?;
    db.with_conn(move |c| {
        let tx = c.unchecked_transaction()?;
        guard(&tx, owner, id, Some(usage.revision))?;
        if let Some(date) = &usage.reset_on {
            validate_iso_date(&tx, date, "额度重置日")?;
        }
        // Offline imports are user-supplied, never advertised as API results.
        tx.execute(
            "UPDATE connections SET quota_used=?3,quota_limit=?4,quota_unit=?5,quota_period=?6,
            quota_reset_on=?7,quota_source='manual',revision=revision+1 WHERE user_id=?1 AND id=?2",
            params![
                owner,
                id,
                usage.used,
                usage.limit,
                usage.unit,
                usage.period,
                usage.reset_on
            ],
        )?;
        tx.execute(
            "INSERT INTO connection_usage(connection_id,imported_at) VALUES(?1,unixepoch())
            ON CONFLICT(connection_id) DO UPDATE SET imported_at=excluded.imported_at",
            [id],
        )?;
        monitoring::observe(&tx, owner, id, Some("离线导入额度"))?;
        tx.commit()?;
        Ok(())
    })
    .await
}

async fn finish(access: Access, id: i64, action: &str, result: Result<(), AppError>) -> Reply {
    audit_result(&access, action, &id.to_string(), result.is_ok(), json!({})).await;
    result?;
    monitoring::notify(&access, id).await;
    Ok(Json(ApiResponse {
        data: json!({"id":id}),
    }))
}

pub(super) async fn rotate(
    access: Access,
    Path(id): Path<i64>,
    body: Result<Json<Rotation>, JsonRejection>,
) -> Reply {
    let result = rotate_token(&access.state.db, access.user_id, id, json_body(body)?).await;
    finish(access, id, "connections.rotate", result).await
}

pub(super) async fn import(
    access: Access,
    Path(id): Path<i64>,
    body: Result<Json<Usage>, JsonRejection>,
) -> Reply {
    let result = apply_usage(&access.state.db, access.user_id, id, json_body(body)?).await;
    finish(access, id, "connections.usage.import", result).await
}
