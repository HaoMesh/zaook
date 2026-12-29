//! SQLite 只存公有证书和密钥文件引用。证书路径也是站点换绑、发现同步的稳定标识。
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{AppError, CertInfo, Material, now_unix, validity};
use crate::db::Db;

fn from_row(row: &Row<'_>) -> rusqlite::Result<CertInfo> {
    let valid_to = row.get("valid_to")?;
    let (days_left, status) = validity(valid_to, now_unix());
    let source: String = row.get("source")?;
    let key_path: String = row.get("key_path")?;
    let discovered = row.get("discovered")?;
    let json = |column: &str| -> rusqlite::Result<String> { row.get(column) };
    Ok(CertInfo {
        id: row.get("id")?,
        name: row.get("name")?,
        path: row.get("cert_path")?,
        subject: row.get("subject")?,
        issuer: row.get("issuer")?,
        primary_domain: row.get("primary_domain")?,
        san_domains: serde_json::from_str(&json("san_domains")?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        key_type: row.get("key_type")?,
        valid_from: row.get("valid_from")?,
        valid_to,
        days_left,
        status,
        managed: source == "selfsigned" && !discovered,
        discovered,
        source,
        has_key: !key_path.is_empty(),
        key_path,
        auto_renew: row.get("auto_renew")?,
        website_ids: serde_json::from_str(&json("website_ids")?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        created_at: row.get("created_at")?,
    })
}

pub(super) fn get(conn: &Connection, id: i64) -> Result<CertInfo, AppError> {
    conn.query_row("SELECT * FROM ssl_certificates WHERE id=?1", [id], from_row)
        .optional()?
        .ok_or_else(|| {
            AppError::api(
                axum::http::StatusCode::NOT_FOUND,
                "certificate_not_found",
                "证书不存在",
            )
        })
}

pub(super) async fn load(db: &Db, id: i64) -> Result<CertInfo, AppError> {
    db.with_conn(move |conn| get(conn, id)).await
}

pub(super) async fn list(db: &Db) -> Result<Vec<CertInfo>, AppError> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare("SELECT * FROM ssl_certificates ORDER BY valid_to, id")?;
        Ok(stmt.query_map([], from_row)?.collect::<Result<_, _>>()?)
    })
    .await
}

// 非扫描来源只能在受控目录中生成；刷新元数据不改变 ID、创建时间、绑定和续签策略。
pub(super) fn save(conn: &Connection, material: &Material) -> Result<i64, AppError> {
    let c = &material.info;
    Ok(conn.query_row(
        "INSERT INTO ssl_certificates
        (name,primary_domain,san_domains,subject,issuer,key_type,cert_pem,cert_path,key_path,
         valid_from,valid_to,source,discovered,created_at,website_ids)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,
                (SELECT json_group_array(id) FROM websites WHERE ssl_cert=?8))
        ON CONFLICT(cert_path) DO UPDATE SET
          primary_domain=excluded.primary_domain, san_domains=excluded.san_domains,
          subject=excluded.subject, issuer=excluded.issuer, key_type=excluded.key_type,
          cert_pem=excluded.cert_pem, key_path=excluded.key_path,
          valid_from=excluded.valid_from, valid_to=excluded.valid_to
        WHERE discovered=excluded.discovered AND source=excluded.source
        RETURNING id",
        params![
            c.name,
            c.primary_domain,
            serde_json::json!(c.san_domains).to_string(),
            c.subject,
            c.issuer,
            c.key_type,
            material.pem,
            c.path,
            c.key_path,
            c.valid_from,
            c.valid_to,
            c.source,
            c.discovered,
            now_unix()
        ],
        |row| row.get(0),
    )?)
}

pub(super) async fn sync(db: &Db, found: Vec<Material>) -> Result<(), AppError> {
    if found.is_empty() {
        return Ok(());
    }
    db.with_conn(move |conn| {
        let tx = conn.unchecked_transaction()?;
        for material in found {
            let c = &material.info;
            let unchanged: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM ssl_certificates
                 WHERE cert_path=?1 AND cert_pem=?2 AND key_path=?3)",
                params![c.path, material.pem, c.key_path],
                |row| row.get(0),
            )?;
            if !unchanged {
                save(&tx, &material)?;
            }
        }
        tx.commit()?;
        Ok(())
    })
    .await
}
