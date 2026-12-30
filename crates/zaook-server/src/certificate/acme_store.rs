//! 内置 ACME 账户、DNS 凭据与订单的 SQLite 存储。
//! 账户私钥与 DNS 凭据均经 SecretStore 加密后落库，响应只返回元信息。
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;

use crate::{db::Db, error::AppError, secret::SecretStore};

#[derive(Clone, Debug, Serialize)]
pub struct AcmeAccountView {
    pub id: i64,
    pub name: String,
    pub directory_url: String,
    pub email: String,
    pub account_url: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct DnsAccountView {
    pub id: i64,
    pub name: String,
    pub provider: String,
    pub has_credentials: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct AcmeOrderView {
    pub id: i64,
    pub certificate_id: Option<i64>,
    pub account_id: i64,
    pub dns_account_id: Option<i64>,
    pub name: String,
    pub domains: Vec<String>,
    pub challenge: String,
    pub status: String,
    pub detail: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone)]
pub struct AcmeAccountRecord {
    pub view: AcmeAccountView,
    pub key_pem: String,
}

#[derive(Clone)]
pub struct DnsAccountRecord {
    pub view: DnsAccountView,
    pub credentials: String,
}

fn account_from_row(row: &Row<'_>) -> rusqlite::Result<AcmeAccountView> {
    Ok(AcmeAccountView {
        id: row.get("id")?,
        name: row.get("name")?,
        directory_url: row.get("directory_url")?,
        email: row.get("email")?,
        account_url: row.get("account_url")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn dns_from_row(row: &Row<'_>) -> rusqlite::Result<DnsAccountView> {
    let credentials: String = row.get("credentials")?;
    Ok(DnsAccountView {
        id: row.get("id")?,
        name: row.get("name")?,
        provider: row.get("provider")?,
        has_credentials: !credentials.is_empty(),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn order_from_row(row: &Row<'_>) -> rusqlite::Result<AcmeOrderView> {
    let domains: String = row.get("domains")?;
    Ok(AcmeOrderView {
        id: row.get("id")?,
        certificate_id: row.get("certificate_id")?,
        account_id: row.get("account_id")?,
        dns_account_id: row.get("dns_account_id")?,
        name: row.get("name")?,
        domains: serde_json::from_str(&domains).unwrap_or_default(),
        challenge: row.get("challenge")?,
        status: row.get("status")?,
        detail: row.get("detail")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub async fn list_accounts(db: &Db) -> Result<Vec<AcmeAccountView>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id,name,directory_url,email,account_url,created_at,updated_at
             FROM ssl_acme_accounts ORDER BY id",
        )?;
        Ok(stmt
            .query_map([], account_from_row)?
            .collect::<Result<_, _>>()?)
    })
    .await
}

pub async fn get_account(
    db: &Db,
    id: i64,
    secrets: &SecretStore,
) -> Result<AcmeAccountRecord, AppError> {
    let (view, encrypted) = db
        .with_conn(move |conn| {
            conn.query_row(
                "SELECT id,name,directory_url,email,account_url,created_at,updated_at,key_pem
                 FROM ssl_acme_accounts WHERE id=?1",
                [id],
                |row| Ok((account_from_row(row)?, row.get::<_, String>("key_pem")?)),
            )
            .optional()?
            .ok_or_else(|| {
                AppError::api(
                    axum::http::StatusCode::NOT_FOUND,
                    "acme_account_not_found",
                    "ACME 账户不存在",
                )
            })
        })
        .await?;
    let key_pem = secrets.decrypt(&encrypted)?;
    Ok(AcmeAccountRecord { view, key_pem })
}

pub async fn insert_account(
    db: &Db,
    secrets: &SecretStore,
    name: &str,
    directory_url: &str,
    email: &str,
    key_pem: &str,
) -> Result<AcmeAccountView, AppError> {
    let encrypted = secrets.encrypt(key_pem)?;
    let name = name.to_owned();
    let directory_url = directory_url.to_owned();
    let email = email.to_owned();
    db.with_conn(move |conn| {
        let now = super::now_unix();
        conn.execute(
            "INSERT INTO ssl_acme_accounts
             (name,directory_url,email,account_url,key_pem,created_at,updated_at)
             VALUES (?1,?2,?3,'',?4,?5,?5)",
            params![name, directory_url, email, encrypted, now],
        )
        .map_err(|e| duplicate(e, "ACME 账户名称已存在"))?;
        let id = conn.last_insert_rowid();
        conn.query_row(
            "SELECT id,name,directory_url,email,account_url,created_at,updated_at
             FROM ssl_acme_accounts WHERE id=?1",
            [id],
            account_from_row,
        )
        .map_err(AppError::from)
    })
    .await
}

pub async fn update_account(
    db: &Db,
    id: i64,
    name: &str,
    directory_url: &str,
    email: &str,
) -> Result<AcmeAccountView, AppError> {
    let name = name.to_owned();
    let directory_url = directory_url.to_owned();
    let email = email.to_owned();
    db.with_conn(move |conn| {
        let changed = conn
            .execute(
                "UPDATE ssl_acme_accounts SET name=?1,directory_url=?2,email=?3,
                 account_url=CASE WHEN directory_url=?2 THEN account_url ELSE '' END,
                 updated_at=?4 WHERE id=?5",
                params![name, directory_url, email, super::now_unix(), id],
            )
            .map_err(|e| duplicate(e, "ACME 账户名称已存在"))?;
        if changed == 0 {
            return Err(not_found("ACME 账户不存在"));
        }
        conn.query_row(
            "SELECT id,name,directory_url,email,account_url,created_at,updated_at
             FROM ssl_acme_accounts WHERE id=?1",
            [id],
            account_from_row,
        )
        .map_err(AppError::from)
    })
    .await
}

pub async fn set_account_url(db: &Db, id: i64, account_url: &str) -> Result<(), AppError> {
    let account_url = account_url.to_owned();
    db.with_conn(move |conn| {
        conn.execute(
            "UPDATE ssl_acme_accounts SET account_url=?1,updated_at=?2 WHERE id=?3",
            params![account_url, super::now_unix(), id],
        )?;
        Ok(())
    })
    .await
}

pub async fn delete_account(db: &Db, id: i64) -> Result<(), AppError> {
    db.with_conn(move |conn| {
        let used: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM ssl_acme_orders WHERE account_id=?1 AND status IN ('pending','processing'))",
            [id],
            |row| row.get(0),
        )?;
        if used {
            return Err(AppError::api(
                axum::http::StatusCode::CONFLICT,
                "acme_account_in_use",
                "该账户仍有进行中的 ACME 订单",
            ));
        }
        let changed = conn.execute("DELETE FROM ssl_acme_accounts WHERE id=?1", [id])?;
        if changed == 0 {
            return Err(not_found("ACME 账户不存在"));
        }
        Ok(())
    })
    .await
}

pub async fn list_dns_accounts(db: &Db) -> Result<Vec<DnsAccountView>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id,name,provider,credentials,created_at,updated_at
             FROM ssl_dns_accounts ORDER BY id",
        )?;
        Ok(stmt
            .query_map([], dns_from_row)?
            .collect::<Result<_, _>>()?)
    })
    .await
}

pub async fn get_dns_account(
    db: &Db,
    id: i64,
    secrets: &SecretStore,
) -> Result<DnsAccountRecord, AppError> {
    let (view, encrypted) = db
        .with_conn(move |conn| {
            conn.query_row(
                "SELECT id,name,provider,credentials,created_at,updated_at
                 FROM ssl_dns_accounts WHERE id=?1",
                [id],
                |row| Ok((dns_from_row(row)?, row.get::<_, String>("credentials")?)),
            )
            .optional()?
            .ok_or_else(|| not_found("DNS 账户不存在"))
        })
        .await?;
    let credentials = secrets.decrypt(&encrypted)?;
    Ok(DnsAccountRecord { view, credentials })
}

pub async fn insert_dns_account(
    db: &Db,
    secrets: &SecretStore,
    name: &str,
    provider: &str,
    credentials: &str,
) -> Result<DnsAccountView, AppError> {
    let encrypted = secrets.encrypt(credentials)?;
    let name = name.to_owned();
    let provider = provider.to_owned();
    db.with_conn(move |conn| {
        let now = super::now_unix();
        conn.execute(
            "INSERT INTO ssl_dns_accounts (name,provider,credentials,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?4)",
            params![name, provider, encrypted, now],
        )
        .map_err(|e| duplicate(e, "DNS 账户名称已存在"))?;
        let id = conn.last_insert_rowid();
        conn.query_row(
            "SELECT id,name,provider,credentials,created_at,updated_at
             FROM ssl_dns_accounts WHERE id=?1",
            [id],
            dns_from_row,
        )
        .map_err(AppError::from)
    })
    .await
}

pub async fn update_dns_account(
    db: &Db,
    secrets: &SecretStore,
    id: i64,
    name: &str,
    provider: &str,
    credentials: Option<&str>,
) -> Result<DnsAccountView, AppError> {
    let name = name.to_owned();
    let provider = provider.to_owned();
    let encrypted = credentials.map(|c| secrets.encrypt(c)).transpose()?;
    db.with_conn(move |conn| {
        let changed = if let Some(encrypted) = encrypted {
            conn.execute(
                "UPDATE ssl_dns_accounts SET name=?1,provider=?2,credentials=?3,updated_at=?4 WHERE id=?5",
                params![name, provider, encrypted, super::now_unix(), id],
            )
        } else {
            conn.execute(
                "UPDATE ssl_dns_accounts SET name=?1,provider=?2,updated_at=?3 WHERE id=?4",
                params![name, provider, super::now_unix(), id],
            )
        }
        .map_err(|e| duplicate(e, "DNS 账户名称已存在"))?;
        if changed == 0 {
            return Err(not_found("DNS 账户不存在"));
        }
        conn.query_row(
            "SELECT id,name,provider,credentials,created_at,updated_at
             FROM ssl_dns_accounts WHERE id=?1",
            [id],
            dns_from_row,
        )
        .map_err(AppError::from)
    })
    .await
}

pub async fn delete_dns_account(db: &Db, id: i64) -> Result<(), AppError> {
    db.with_conn(move |conn| {
        let changed = conn.execute("DELETE FROM ssl_dns_accounts WHERE id=?1", [id])?;
        if changed == 0 {
            return Err(not_found("DNS 账户不存在"));
        }
        Ok(())
    })
    .await
}

pub struct NewOrder<'a> {
    pub certificate_id: Option<i64>,
    pub account_id: i64,
    pub dns_account_id: Option<i64>,
    pub name: &'a str,
    pub domains: &'a [String],
    pub challenge: &'a str,
    pub status: &'a str,
    pub detail: &'a str,
}

pub async fn insert_order(db: &Db, order: NewOrder<'_>) -> Result<i64, AppError> {
    let NewOrder {
        certificate_id,
        account_id,
        dns_account_id,
        name,
        domains,
        challenge,
        status,
        detail,
    } = order;
    let name = name.to_owned();
    let domains = serde_json::to_string(domains).unwrap_or_else(|_| "[]".into());
    let challenge = challenge.to_owned();
    let status = status.to_owned();
    let detail = detail.to_owned();
    db.with_conn(move |conn| {
        let now = super::now_unix();
        conn.execute(
            "INSERT INTO ssl_acme_orders
             (certificate_id,account_id,dns_account_id,name,domains,challenge,status,detail,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)",
            params![
                certificate_id,
                account_id,
                dns_account_id,
                name,
                domains,
                challenge,
                status,
                detail,
                now
            ],
        )?;
        Ok(conn.last_insert_rowid())
    })
    .await
}

pub async fn update_order(
    db: &Db,
    id: i64,
    certificate_id: Option<i64>,
    status: &str,
    detail: &str,
) -> Result<(), AppError> {
    let status = status.to_owned();
    let detail = detail.to_owned();
    db.with_conn(move |conn| {
        conn.execute(
            "UPDATE ssl_acme_orders SET certificate_id=?1,status=?2,detail=?3,updated_at=?4 WHERE id=?5",
            params![certificate_id, status, detail, super::now_unix(), id],
        )?;
        Ok(())
    })
    .await
}

pub async fn list_orders(db: &Db, limit: usize) -> Result<Vec<AcmeOrderView>, AppError> {
    let limit = limit.clamp(1, 200) as i64;
    db.with_conn(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT id,certificate_id,account_id,dns_account_id,name,domains,challenge,status,detail,created_at,updated_at
             FROM ssl_acme_orders ORDER BY id DESC LIMIT ?1",
        )?;
        Ok(stmt.query_map([limit], order_from_row)?.collect::<Result<_, _>>()?)
    })
    .await
}

pub async fn latest_order_for_certificate(
    db: &Db,
    certificate_id: i64,
) -> Result<Option<AcmeOrderView>, AppError> {
    db.with_conn(move |conn| {
        Ok(conn
            .query_row(
                "SELECT id,certificate_id,account_id,dns_account_id,name,domains,challenge,status,detail,created_at,updated_at
                 FROM ssl_acme_orders WHERE certificate_id=?1 ORDER BY id DESC LIMIT 1",
                [certificate_id],
                order_from_row,
            )
            .optional()?)
    })
    .await
}

fn duplicate(error: rusqlite::Error, message: &'static str) -> AppError {
    if matches!(
        &error,
        rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::ConstraintViolation
    ) {
        AppError::api(axum::http::StatusCode::CONFLICT, "already_exists", message)
    } else {
        error.into()
    }
}

fn not_found(message: &'static str) -> AppError {
    AppError::api(axum::http::StatusCode::NOT_FOUND, "not_found", message)
}
