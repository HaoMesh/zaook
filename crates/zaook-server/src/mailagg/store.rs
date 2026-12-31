//! SQLite 元数据 DAO 与本地 blob 缓存（含 FTS5 搜索、LIKE 回退与 LRU 清理）。

use std::{fs, path::PathBuf};

use rusqlite::{OptionalExtension, params};

use crate::{auth::now_unix, db::Db, error::AppError};

use super::MAX_BODY_BYTES;
use super::model::{
    Account, AccountInput, AccountRow, AttachmentMeta, Draft, DraftInput, Folder, HeaderInfo,
    MessageDetail, MessageItem, MessageQuery, OutboxItem, Paged, ParsedAttachment,
    sanitize_filename,
};

#[derive(Clone)]
pub struct MailStore {
    pub db: Db,
    pub data_dir: PathBuf,
}

impl MailStore {
    pub fn new(db: Db, data_dir: PathBuf) -> Self {
        Self { db, data_dir }
    }

    fn blob_dir(&self, account_id: i64) -> PathBuf {
        self.data_dir.join("mail").join(account_id.to_string())
    }

    fn blob_abs(&self, account_id: i64, rel: &str) -> PathBuf {
        let name = sanitize_filename(rel);
        self.blob_dir(account_id).join(name)
    }

    pub fn write_blob(&self, account_id: i64, rel: &str, data: &[u8]) -> Result<String, AppError> {
        let name = sanitize_filename(rel);
        let dir = self.blob_dir(account_id);
        fs::create_dir_all(&dir)?;
        let path = dir.join(&name);
        fs::write(path, data)?;
        Ok(name)
    }

    pub fn read_blob(&self, account_id: i64, rel: &str) -> Result<Vec<u8>, AppError> {
        let path = self.blob_abs(account_id, rel);
        fs::read(&path).map_err(|_| {
            AppError::api(
                axum::http::StatusCode::NOT_FOUND,
                "mail_blob_missing",
                "本地缓存文件不存在",
            )
        })
    }

    pub fn remove_account_blobs(&self, account_id: i64) {
        let _ = fs::remove_dir_all(self.blob_dir(account_id));
    }

    // -----------------------------------------------------------------------
    // 账号
    // -----------------------------------------------------------------------

    pub async fn list_accounts(&self) -> Result<Vec<AccountRow>, AppError> {
        self.db
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, name, email, provider, imap_host, imap_port, imap_tls,
                            smtp_host, smtp_port, smtp_tls, pop3_host, pop3_port,
                            username, password_enc, enabled, sync_interval_sec, cache_limit_mb,
                            last_sync_at, last_error, created_at, updated_at
                     FROM mail_accounts ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map([], account_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn get_account(&self, id: i64) -> Result<Option<AccountRow>, AppError> {
        self.db
            .with_conn(move |conn| {
                conn.query_row(
                    "SELECT id, name, email, provider, imap_host, imap_port, imap_tls,
                            smtp_host, smtp_port, smtp_tls, pop3_host, pop3_port,
                            username, password_enc, enabled, sync_interval_sec, cache_limit_mb,
                            last_sync_at, last_error, created_at, updated_at
                     FROM mail_accounts WHERE id = ?1",
                    params![id],
                    account_from_row,
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn account_dtos(&self) -> Result<Vec<Account>, AppError> {
        Ok(self
            .list_accounts()
            .await?
            .iter()
            .map(AccountRow::to_dto)
            .collect())
    }

    pub async fn create_account(
        &self,
        input: &AccountInput,
        password_enc: &str,
    ) -> Result<AccountRow, AppError> {
        let input = input.clone();
        let password_enc = password_enc.to_string();
        self.db
            .with_conn(move |conn| {
                let now = now_unix();
                conn.execute(
                    "INSERT INTO mail_accounts
                     (name, email, provider, imap_host, imap_port, imap_tls,
                      smtp_host, smtp_port, smtp_tls, pop3_host, pop3_port,
                      username, password_enc, enabled, sync_interval_sec, cache_limit_mb,
                      last_sync_at, last_error, created_at, updated_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,NULL,'',?17,?17)",
                    params![
                        input.name,
                        input.email,
                        if input.provider.is_empty() { "custom" } else { &input.provider },
                        input.imap_host,
                        input.imap_port.unwrap_or(993) as i64,
                        input.imap_tls,
                        input.smtp_host,
                        input.smtp_port.unwrap_or(465) as i64,
                        input.smtp_tls,
                        input.pop3_host,
                        input.pop3_port.unwrap_or(995) as i64,
                        input.username,
                        password_enc,
                        input.enabled as i64,
                        input.sync_interval_sec.unwrap_or(super::DEFAULT_SYNC_INTERVAL_SEC),
                        input.cache_limit_mb.unwrap_or(super::DEFAULT_CACHE_LIMIT_MB),
                        now,
                    ],
                )?;
                let id = conn.last_insert_rowid();
                conn.query_row(
                    "SELECT id, name, email, provider, imap_host, imap_port, imap_tls,
                            smtp_host, smtp_port, smtp_tls, pop3_host, pop3_port,
                            username, password_enc, enabled, sync_interval_sec, cache_limit_mb,
                            last_sync_at, last_error, created_at, updated_at
                     FROM mail_accounts WHERE id = ?1",
                    params![id],
                    account_from_row,
                )
                .map_err(Into::into)
            })
            .await
    }

    pub async fn update_account(
        &self,
        id: i64,
        input: &AccountInput,
        password_enc: Option<&str>,
    ) -> Result<AccountRow, AppError> {
        let input = input.clone();
        let password_enc = password_enc.map(str::to_string);
        self.db
            .with_conn(move |conn| {
                let existing: String = conn.query_row(
                    "SELECT password_enc FROM mail_accounts WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )?;
                let final_enc = password_enc.unwrap_or(existing);
                let changed = conn.execute(
                    "UPDATE mail_accounts SET name=?1, email=?2, provider=?3,
                        imap_host=?4, imap_port=?5, imap_tls=?6,
                        smtp_host=?7, smtp_port=?8, smtp_tls=?9,
                        pop3_host=?10, pop3_port=?11, username=?12, password_enc=?13,
                        enabled=?14, sync_interval_sec=?15, cache_limit_mb=?16, updated_at=?17
                     WHERE id=?18",
                    params![
                        input.name,
                        input.email,
                        if input.provider.is_empty() {
                            "custom"
                        } else {
                            &input.provider
                        },
                        input.imap_host,
                        input.imap_port.unwrap_or(993) as i64,
                        input.imap_tls,
                        input.smtp_host,
                        input.smtp_port.unwrap_or(465) as i64,
                        input.smtp_tls,
                        input.pop3_host,
                        input.pop3_port.unwrap_or(995) as i64,
                        input.username,
                        final_enc,
                        input.enabled as i64,
                        input
                            .sync_interval_sec
                            .unwrap_or(super::DEFAULT_SYNC_INTERVAL_SEC),
                        input
                            .cache_limit_mb
                            .unwrap_or(super::DEFAULT_CACHE_LIMIT_MB),
                        now_unix(),
                        id,
                    ],
                )?;
                if changed == 0 {
                    return Err(super::model::not_found(
                        "mail_account_not_found",
                        "账号不存在",
                    ));
                }
                conn.query_row(
                    "SELECT id, name, email, provider, imap_host, imap_port, imap_tls,
                            smtp_host, smtp_port, smtp_tls, pop3_host, pop3_port,
                            username, password_enc, enabled, sync_interval_sec, cache_limit_mb,
                            last_sync_at, last_error, created_at, updated_at
                     FROM mail_accounts WHERE id = ?1",
                    params![id],
                    account_from_row,
                )
                .map_err(Into::into)
            })
            .await
    }

    pub async fn delete_account(&self, id: i64) -> Result<bool, AppError> {
        let removed = self
            .db
            .with_conn(move |conn| {
                Ok(conn.execute("DELETE FROM mail_accounts WHERE id = ?1", params![id])? > 0)
            })
            .await?;
        if removed {
            self.remove_account_blobs(id);
        }
        Ok(removed)
    }

    pub async fn set_sync_state(
        &self,
        account_id: i64,
        last_sync_at: Option<i64>,
        last_error: &str,
    ) -> Result<(), AppError> {
        let last_error = last_error.to_string();
        self.db
            .with_conn(move |conn| {
                conn.execute(
                    "UPDATE mail_accounts SET last_sync_at=?1, last_error=?2, updated_at=?3 WHERE id=?4",
                    params![last_sync_at, last_error, now_unix(), account_id],
                )?;
                Ok(())
            })
            .await
    }

    // -----------------------------------------------------------------------
    // 文件夹
    // -----------------------------------------------------------------------

    pub async fn list_folders(&self, account_id: Option<i64>) -> Result<Vec<Folder>, AppError> {
        self.db
            .with_conn(move |conn| {
                let sql = if account_id.is_some() {
                    "SELECT id, account_id, name, special_use, uidvalidity, uidnext, unread, total, last_synced_at \
                     FROM mail_folders WHERE account_id=?1 ORDER BY \
                     CASE special_use WHEN 'inbox' THEN 0 WHEN 'sent' THEN 1 WHEN 'drafts' THEN 2 \
                     WHEN 'trash' THEN 3 ELSE 4 END, name ASC"
                } else {
                    "SELECT id, account_id, name, special_use, uidvalidity, uidnext, unread, total, last_synced_at \
                     FROM mail_folders ORDER BY account_id, \
                     CASE special_use WHEN 'inbox' THEN 0 WHEN 'sent' THEN 1 WHEN 'drafts' THEN 2 \
                     WHEN 'trash' THEN 3 ELSE 4 END, name ASC"
                };
                let mut stmt = conn.prepare(sql)?;
                let rows = if let Some(id) = account_id {
                    stmt.query_map(params![id], folder_from_row)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                } else {
                    stmt.query_map([], folder_from_row)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                Ok(rows)
            })
            .await
    }

    pub async fn upsert_folder(
        &self,
        account_id: i64,
        info: &super::model::FolderInfo,
        unread: i64,
        total: i64,
    ) -> Result<i64, AppError> {
        let info = info.clone();
        self.db
            .with_conn(move |conn| {
                conn.execute(
                    "INSERT INTO mail_folders (account_id, name, special_use, uidvalidity, uidnext, unread, total, last_synced_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
                     ON CONFLICT(account_id, name) DO UPDATE SET
                       special_use=excluded.special_use, uidvalidity=excluded.uidvalidity,
                       uidnext=excluded.uidnext, unread=excluded.unread, total=excluded.total,
                       last_synced_at=excluded.last_synced_at",
                    params![
                        account_id,
                        info.name,
                        info.special_use,
                        info.uidvalidity,
                        info.uidnext,
                        unread,
                        total,
                        now_unix()
                    ],
                )?;
                let id: i64 = conn.query_row(
                    "SELECT id FROM mail_folders WHERE account_id=?1 AND name=?2",
                    params![account_id, info.name],
                    |r| r.get(0),
                )?;
                Ok(id)
            })
            .await
    }

    pub async fn update_folder_counts(&self, folder_id: i64) -> Result<(), AppError> {
        self.db
            .with_conn(move |conn| {
                conn.execute(
                    "UPDATE mail_folders SET
                       total=(SELECT COUNT(*) FROM mail_messages WHERE folder_id=?1),
                       unread=(SELECT COUNT(*) FROM mail_messages WHERE folder_id=?1 AND flags NOT LIKE '%\\Seen%')
                     WHERE id=?1",
                    params![folder_id],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn folder_by_name(
        &self,
        account_id: i64,
        name: &str,
    ) -> Result<Option<Folder>, AppError> {
        let name = name.to_string();
        self.db
            .with_conn(move |conn| {
                conn.query_row(
                    "SELECT id, account_id, name, special_use, uidvalidity, uidnext, unread, total, last_synced_at \
                     FROM mail_folders WHERE account_id=?1 AND name=?2",
                    params![account_id, name],
                    folder_from_row,
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    // -----------------------------------------------------------------------
    // 邮件头 / 正文 / 附件
    // -----------------------------------------------------------------------

    pub async fn upsert_header(
        &self,
        account_id: i64,
        folder_id: i64,
        header: &HeaderInfo,
    ) -> Result<i64, AppError> {
        let header = header.clone();
        self.db
            .with_conn(move |conn| {
                conn.execute(
                    "INSERT INTO mail_messages
                     (account_id, folder_id, uid, message_id, subject, from_addr, to_addrs, cc_addrs,
                      date_ts, size, snippet, flags, has_attachments, body_state, body_path, headers_json, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'none','',?14,?15)
                     ON CONFLICT(account_id, folder_id, uid) DO UPDATE SET
                       message_id=excluded.message_id, subject=excluded.subject,
                       from_addr=excluded.from_addr, to_addrs=excluded.to_addrs,
                       cc_addrs=excluded.cc_addrs, date_ts=excluded.date_ts,
                       size=excluded.size, flags=excluded.flags,
                       has_attachments=excluded.has_attachments, headers_json=excluded.headers_json",
                    params![
                        account_id,
                        folder_id,
                        header.uid as i64,
                        header.message_id,
                        header.subject,
                        header.from_addr,
                        header.to_addrs,
                        header.cc_addrs,
                        header.date_ts,
                        header.size,
                        header.snippet,
                        header.flags,
                        header.has_attachments as i64,
                        header.headers_json,
                        now_unix()
                    ],
                )?;
                let id: i64 = conn.query_row(
                    "SELECT id FROM mail_messages WHERE account_id=?1 AND folder_id=?2 AND uid=?3",
                    params![account_id, folder_id, header.uid as i64],
                    |r| r.get(0),
                )?;
                Ok(id)
            })
            .await
    }

    pub async fn set_message_body_cache(
        &self,
        message_id: i64,
        account_id: i64,
        body_text: &str,
        attachments: &[ParsedAttachment],
    ) -> Result<(), AppError> {
        let snippet = super::mime::snippet(body_text, 180);
        let rel = format!("body-{message_id}.txt");
        let body_bytes = body_text.as_bytes();
        if body_bytes.len() > MAX_BODY_BYTES {
            return Err(super::model::invalid(
                "mail_body_too_large",
                "正文超过缓存上限",
            ));
        }
        let store = self.clone();
        store.write_blob(account_id, &rel, body_bytes)?;
        let attachments = attachments.to_vec();
        self.db
            .with_conn(move |conn| {
                conn.execute(
                    "UPDATE mail_messages SET body_state='cached', body_path=?1, snippet=?2 WHERE id=?3",
                    params![rel, snippet, message_id],
                )?;
                conn.execute("DELETE FROM mail_attachments WHERE message_id=?1", params![message_id])?;
                for (idx, att) in attachments.iter().enumerate() {
                    let candidate = format!("att-{message_id}-{idx}.bin");
                    store.write_blob(account_id, &candidate, &att.data)?;
                    conn.execute(
                        "INSERT INTO mail_attachments (message_id, filename, mime, size, cid, storage_path)
                         VALUES (?1,?2,?3,?4,?5,?6)",
                        params![
                            message_id,
                            att.filename,
                            att.mime,
                            att.size,
                            att.cid,
                            candidate
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn list_messages(
        &self,
        query: &MessageQuery,
    ) -> Result<Paged<MessageItem>, AppError> {
        let (page, page_size) = query.normalized();
        let account_id = query.account_id;
        let folder_id = query.folder_id;
        let unread = query.unread;
        let search = query
            .search
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.db
            .with_conn(move |conn| {
                let mut sql = String::from(
                    "SELECT m.id, m.account_id, m.folder_id, f.name, m.uid, m.message_id,
                            m.subject, m.from_addr, m.to_addrs, m.cc_addrs,
                            m.date_ts, m.size, m.snippet, m.flags, m.has_attachments, m.body_state
                     FROM mail_messages m JOIN mail_folders f ON f.id = m.folder_id WHERE 1=1",
                );
                let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
                if let Some(id) = account_id {
                    sql.push_str(" AND m.account_id=?");
                    let index = params_vec.len() + 1;
                    params_vec.push(Box::new(id));
                    sql.push_str(&format!("{index}"));
                }
                if let Some(id) = folder_id {
                    sql.push_str(" AND m.folder_id=?");
                    let index = params_vec.len() + 1;
                    params_vec.push(Box::new(id));
                    sql.push_str(&format!("{index}"));
                }
                if let Some(true) = unread {
                    sql.push_str(" AND m.flags NOT LIKE '%\\Seen%'");
                } else if let Some(false) = unread {
                    sql.push_str(" AND m.flags LIKE '%\\Seen%'");
                }
                if let Some(term) = &search {
                    if let Some(match_expr) = fts_match(term) {
                        sql.push_str(
                            " AND m.id IN (SELECT rowid FROM mail_messages_fts WHERE mail_messages_fts MATCH ?)",
                        );
                        params_vec.push(Box::new(match_expr));
                    } else {
                        let like = format!("%{}%", escape_like(term));
                        sql.push_str(
                            " AND (m.subject LIKE ? ESCAPE '\\' OR m.from_addr LIKE ? ESCAPE '\\' \
                             OR m.to_addrs LIKE ? ESCAPE '\\' OR m.snippet LIKE ? ESCAPE '\\')",
                        );
                        for _ in 0..4 {
                            params_vec.push(Box::new(like.clone()));
                        }
                    }
                }
                let count_sql = format!("SELECT COUNT(*) FROM ({sql})");
                let param_refs: Vec<&dyn rusqlite::ToSql> =
                    params_vec.iter().map(|p| p.as_ref()).collect();
                let total: i64 = conn.query_row(&count_sql, param_refs.as_slice(), |r| r.get(0))?;
                sql.push_str(" ORDER BY m.date_ts DESC, m.id DESC LIMIT ? OFFSET ?");
                params_vec.push(Box::new(page_size));
                params_vec.push(Box::new((page - 1) * page_size));
                let refs: Vec<&dyn rusqlite::ToSql> =
                    params_vec.iter().map(|p| p.as_ref()).collect();
                let mut stmt = conn.prepare(&sql)?;
                let items = stmt
                    .query_map(refs.as_slice(), message_item_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Paged {
                    items,
                    total,
                    page,
                    page_size,
                })
            })
            .await
    }

    pub async fn get_message(&self, id: i64) -> Result<Option<MessageDetail>, AppError> {
        let store = self.clone();
        self.db
            .with_conn(move |conn| {
                let item = conn
                    .query_row(
                        "SELECT m.id, m.account_id, m.folder_id, f.name, m.uid, m.message_id,
                                m.subject, m.from_addr, m.to_addrs, m.cc_addrs,
                                m.date_ts, m.size, m.snippet, m.flags, m.has_attachments, m.body_state
                         FROM mail_messages m JOIN mail_folders f ON f.id=m.folder_id WHERE m.id=?1",
                        params![id],
                        message_item_from_row,
                    )
                    .optional()?;
                let Some(item) = item else {
                    return Ok(None);
                };
                let body_text = if item.body_state == "cached" {
                    let rel: String = conn.query_row(
                        "SELECT body_path FROM mail_messages WHERE id=?1",
                        params![id],
                        |r| r.get(0),
                    )?;
                    store
                        .read_blob(item.account_id, &rel)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let mut stmt = conn.prepare(
                    "SELECT id, message_id, filename, mime, size, cid, storage_path
                     FROM mail_attachments WHERE message_id=?1 ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map(params![id], |r| {
                        Ok((
                            AttachmentMeta {
                                id: r.get(0)?,
                                message_id: r.get(1)?,
                                filename: r.get(2)?,
                                mime: r.get(3)?,
                                size: r.get(4)?,
                                cid: r.get(5)?,
                            },
                            r.get::<_, String>(6)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let attachments: Vec<AttachmentMeta> = rows
                    .iter()
                    .filter(|(_, path)| store.read_blob(item.account_id, path).is_ok())
                    .map(|(meta, _)| meta.clone())
                    .collect();
                Ok(Some(MessageDetail {
                    item,
                    body_text,
                    attachments,
                }))
            })
            .await
    }

    pub async fn update_flags(&self, id: i64, flags: &str) -> Result<(), AppError> {
        let flags = flags.to_string();
        let folder_id = self
            .db
            .with_conn(move |conn| {
                let folder_id: i64 = conn.query_row(
                    "SELECT folder_id FROM mail_messages WHERE id=?1",
                    params![id],
                    |r| r.get(0),
                )?;
                conn.execute(
                    "UPDATE mail_messages SET flags=?1 WHERE id=?2",
                    params![flags, id],
                )?;
                Ok(folder_id)
            })
            .await?;
        self.update_folder_counts(folder_id).await
    }

    pub async fn move_message(&self, id: i64, target_folder_id: i64) -> Result<(), AppError> {
        let old_folder = self
            .db
            .with_conn(move |conn| {
                let old: i64 = conn.query_row(
                    "SELECT folder_id FROM mail_messages WHERE id=?1",
                    params![id],
                    |r| r.get(0),
                )?;
                conn.execute(
                    "UPDATE mail_messages SET folder_id=?1 WHERE id=?2",
                    params![target_folder_id, id],
                )?;
                Ok(old)
            })
            .await?;
        self.update_folder_counts(old_folder).await?;
        self.update_folder_counts(target_folder_id).await
    }

    pub async fn delete_message(&self, id: i64) -> Result<bool, AppError> {
        let folder = self
            .db
            .with_conn(move |conn| {
                let folder: Option<i64> = conn
                    .query_row(
                        "SELECT folder_id FROM mail_messages WHERE id=?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if folder.is_some() {
                    conn.execute("DELETE FROM mail_messages WHERE id=?1", params![id])?;
                }
                Ok(folder)
            })
            .await?;
        if let Some(folder) = folder {
            self.update_folder_counts(folder).await?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn get_attachment(
        &self,
        id: i64,
    ) -> Result<Option<(AttachmentMeta, Vec<u8>)>, AppError> {
        let store = self.clone();
        self.db
            .with_conn(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT a.id, a.message_id, a.filename, a.mime, a.size, a.cid,
                                a.storage_path, m.account_id
                         FROM mail_attachments a JOIN mail_messages m ON m.id=a.message_id
                         WHERE a.id=?1",
                        params![id],
                        |r| {
                            Ok((
                                AttachmentMeta {
                                    id: r.get(0)?,
                                    message_id: r.get(1)?,
                                    filename: r.get(2)?,
                                    mime: r.get(3)?,
                                    size: r.get(4)?,
                                    cid: r.get(5)?,
                                },
                                r.get::<_, String>(6)?,
                                r.get::<_, i64>(7)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((meta, path, account_id)) = row else {
                    return Ok(None);
                };
                let data = store.read_blob(account_id, &path)?;
                Ok(Some((meta, data)))
            })
            .await
    }

    /// 缓存上限与 LRU 清理：按最后访问顺序删除最早的正文/附件 blob。
    pub async fn prune_cache(&self, account_id: i64, limit_mb: i64) -> Result<u64, AppError> {
        let limit_bytes = (limit_mb.max(10) as u64) * 1024 * 1024;
        let dir = self.blob_dir(account_id);
        let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
        let Ok(read_dir) = fs::read_dir(&dir) else {
            return Ok(0);
        };
        let mut total = 0u64;
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let len = meta.len();
            total = total.saturating_add(len);
            let accessed = meta
                .accessed()
                .unwrap_or(meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH));
            entries.push((path, len, accessed));
        }
        if total <= limit_bytes {
            return Ok(0);
        }
        entries.sort_by_key(|(_, _, t)| *t);
        let mut freed = 0u64;
        for (path, len, _) in entries {
            if total.saturating_sub(freed) <= limit_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                freed = freed.saturating_add(len);
            }
        }
        // 正文/附件删除后同步数据库状态，避免读取失效缓存。
        self.db
            .with_conn(move |conn| {
                let rows: Vec<(i64, String)> = conn
                    .prepare("SELECT id, body_path FROM mail_messages WHERE account_id=?1 AND body_state='cached'")
                    .and_then(|mut s| {
                        s.query_map(params![account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })?;
                let mut stmt = conn.prepare("SELECT id, storage_path FROM mail_attachments")?;
                let att_rows = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (id, path) in rows {
                    if !dir.join(sanitize_filename(&path)).exists() {
                        conn.execute(
                            "UPDATE mail_messages SET body_state='none', body_path='' WHERE id=?1",
                            params![id],
                        )?;
                    }
                }
                for (id, path) in att_rows {
                    if !dir.join(sanitize_filename(&path)).exists() {
                        conn.execute("DELETE FROM mail_attachments WHERE id=?1", params![id])?;
                    }
                }
                Ok(())
            })
            .await?;
        Ok(freed)
    }

    // -----------------------------------------------------------------------
    // 草稿
    // -----------------------------------------------------------------------

    pub async fn list_drafts(&self, account_id: Option<i64>) -> Result<Vec<Draft>, AppError> {
        self.db
            .with_conn(move |conn| {
                let base = "SELECT id, account_id, in_reply_to, to_addrs, cc_addrs, bcc_addrs,
                                  subject, body_text, body_html, attachments_json, updated_at
                           FROM mail_drafts";
                let sql = if account_id.is_some() {
                    format!("{base} WHERE account_id=?1 ORDER BY updated_at DESC")
                } else {
                    format!("{base} ORDER BY updated_at DESC")
                };
                let mut stmt = conn.prepare(&sql)?;
                let rows = if let Some(id) = account_id {
                    stmt.query_map(params![id], draft_from_row)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                } else {
                    stmt.query_map([], draft_from_row)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                Ok(rows)
            })
            .await
    }

    pub async fn get_draft(&self, id: i64) -> Result<Option<Draft>, AppError> {
        self.db
            .with_conn(move |conn| {
                conn.query_row(
                    "SELECT id, account_id, in_reply_to, to_addrs, cc_addrs, bcc_addrs,
                            subject, body_text, body_html, attachments_json, updated_at
                     FROM mail_drafts WHERE id=?1",
                    params![id],
                    draft_from_row,
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn create_draft(&self, input: &DraftInput) -> Result<Draft, AppError> {
        let input = input.clone();
        self.db
            .with_conn(move |conn| {
                let now = now_unix();
                conn.execute(
                    "INSERT INTO mail_drafts
                     (account_id, in_reply_to, to_addrs, cc_addrs, bcc_addrs, subject,
                      body_text, body_html, attachments_json, updated_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,'',?8,?9)",
                    params![
                        input.account_id,
                        input.in_reply_to,
                        input.to_addrs,
                        input.cc_addrs,
                        input.bcc_addrs,
                        input.subject,
                        input.body_text,
                        if input.attachments_json.is_empty() {
                            "[]"
                        } else {
                            &input.attachments_json
                        },
                        now
                    ],
                )?;
                let id = conn.last_insert_rowid();
                conn.query_row(
                    "SELECT id, account_id, in_reply_to, to_addrs, cc_addrs, bcc_addrs,
                            subject, body_text, body_html, attachments_json, updated_at
                     FROM mail_drafts WHERE id=?1",
                    params![id],
                    draft_from_row,
                )
                .map_err(Into::into)
            })
            .await
    }

    pub async fn update_draft(&self, id: i64, input: &DraftInput) -> Result<Draft, AppError> {
        let input = input.clone();
        self.db
            .with_conn(move |conn| {
                let changed = conn.execute(
                    "UPDATE mail_drafts SET account_id=?1, in_reply_to=?2, to_addrs=?3, cc_addrs=?4,
                        bcc_addrs=?5, subject=?6, body_text=?7, attachments_json=?8, updated_at=?9
                     WHERE id=?10",
                    params![
                        input.account_id,
                        input.in_reply_to,
                        input.to_addrs,
                        input.cc_addrs,
                        input.bcc_addrs,
                        input.subject,
                        input.body_text,
                        if input.attachments_json.is_empty() { "[]" } else { &input.attachments_json },
                        now_unix(),
                        id
                    ],
                )?;
                if changed == 0 {
                    return Err(super::model::not_found("mail_draft_not_found", "草稿不存在"));
                }
                conn.query_row(
                    "SELECT id, account_id, in_reply_to, to_addrs, cc_addrs, bcc_addrs,
                            subject, body_text, body_html, attachments_json, updated_at
                     FROM mail_drafts WHERE id=?1",
                    params![id],
                    draft_from_row,
                )
                .map_err(Into::into)
            })
            .await
    }

    pub async fn delete_draft(&self, id: i64) -> Result<bool, AppError> {
        self.db
            .with_conn(move |conn| {
                Ok(conn.execute("DELETE FROM mail_drafts WHERE id=?1", params![id])? > 0)
            })
            .await
    }

    // -----------------------------------------------------------------------
    // 上传附件（草稿 / 待发邮件引用 token）
    // -----------------------------------------------------------------------

    fn upload_dir(&self) -> PathBuf {
        self.data_dir.join("mail").join("uploads")
    }

    pub async fn save_upload(
        &self,
        filename: &str,
        mime: &str,
        data: &[u8],
    ) -> Result<super::model::AttachmentRef, AppError> {
        let token = crate::auth::random_hex(16);
        let name = super::model::sanitize_filename(filename);
        let mime = if mime.contains('/') {
            mime.to_string()
        } else {
            "application/octet-stream".to_string()
        };
        let dir = self.upload_dir();
        fs::create_dir_all(&dir)?;
        let storage_path = format!("{token}.bin");
        fs::write(dir.join(&storage_path), data)?;
        let size = data.len() as i64;
        let token_key = token.clone();
        let name_key = name.clone();
        let mime_key = mime.clone();
        self.db
            .with_conn(move |conn| {
                conn.execute(
                    "INSERT INTO mail_uploads (token, filename, mime, size, storage_path, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![token_key, name_key, mime_key, size, storage_path, now_unix()],
                )?;
                Ok(())
            })
            .await?;
        Ok(super::model::AttachmentRef {
            token,
            filename: name,
            mime,
            size,
        })
    }

    pub async fn get_upload(
        &self,
        token: &str,
    ) -> Result<Option<(super::model::AttachmentRef, Vec<u8>)>, AppError> {
        if token.is_empty() || token.len() > 128 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let store = self.clone();
        let token = token.to_string();
        self.db
            .with_conn(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT token, filename, mime, size, storage_path FROM mail_uploads WHERE token=?1",
                        params![token],
                        |r| {
                            Ok((
                                super::model::AttachmentRef {
                                    token: r.get(0)?,
                                    filename: r.get(1)?,
                                    mime: r.get(2)?,
                                    size: r.get(3)?,
                                },
                                r.get::<_, String>(4)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((meta, storage_path)) = row else {
                    return Ok(None);
                };
                let path = store.upload_dir().join(super::model::sanitize_filename(&storage_path));
                let data = match fs::read(path) {
                    Ok(data) => data,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e.into()),
                };
                Ok(Some((meta, data)))
            })
            .await
    }

    /// 将客户端提交的附件引用规范化为数据库已登记的 token / 文件名 / 大小。
    pub async fn canonicalize_attachment_refs(&self, raw: &str) -> Result<String, AppError> {
        let refs = super::model::parse_attachment_refs(raw)?;
        let mut canonical = Vec::with_capacity(refs.len());
        for r in refs {
            let Some((meta, _)) = self.get_upload(&r.token).await? else {
                return Err(super::model::invalid(
                    "mail_upload_not_found",
                    "附件不存在或已过期，请重新上传",
                ));
            };
            canonical.push(meta);
        }
        serde_json::to_string(&canonical)
            .map_err(|e| AppError::Internal(format!("serialize attachments: {e}")))
    }

    pub async fn load_upload_attachments(
        &self,
        raw: &str,
    ) -> Result<Vec<super::model::ParsedAttachment>, AppError> {
        let refs = super::model::parse_attachment_refs(raw)?;
        let mut out = Vec::with_capacity(refs.len());
        for r in refs {
            let Some((meta, data)) = self.get_upload(&r.token).await? else {
                return Err(super::model::invalid(
                    "mail_upload_not_found",
                    "附件不存在或已过期，请重新上传",
                ));
            };
            out.push(super::model::ParsedAttachment {
                filename: meta.filename,
                mime: meta.mime,
                size: meta.size,
                cid: String::new(),
                data,
            });
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 发送队列
    // -----------------------------------------------------------------------

    pub async fn list_outbox(&self, account_id: Option<i64>) -> Result<Vec<OutboxItem>, AppError> {
        let undo = super::UNDO_WINDOW_SEC;
        self.db
            .with_conn(move |conn| {
                let base = "SELECT o.id, o.draft_id, o.account_id, a.name, o.idempotency_key,
                                  o.attachments_json, o.status, o.attempts, o.scheduled_at, o.last_error, o.sent_at,
                                  o.created_at, COALESCE(d.to_addrs, ''), COALESCE(d.subject, ''),
                                  COALESCE(d.body_text, '')
                           FROM mail_outbox o
                           LEFT JOIN mail_drafts d ON d.id=o.draft_id
                           JOIN mail_accounts a ON a.id=o.account_id";
                let sql = if account_id.is_some() {
                    format!("{base} WHERE o.account_id=?1 ORDER BY o.id DESC LIMIT 100")
                } else {
                    format!("{base} ORDER BY o.id DESC LIMIT 100")
                };
                let mut stmt = conn.prepare(&sql)?;
                let rows = if let Some(id) = account_id {
                    stmt.query_map(params![id], |r| outbox_from_row(r, undo))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                } else {
                    stmt.query_map([], |r| outbox_from_row(r, undo))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                Ok(rows)
            })
            .await
    }

    pub async fn find_outbox_by_key(&self, key: &str) -> Result<Option<OutboxItem>, AppError> {
        let key = key.to_string();
        let undo = super::UNDO_WINDOW_SEC;
        self.db
            .with_conn(move |conn| {
                conn.query_row(
                    "SELECT o.id, o.draft_id, o.account_id, a.name, o.idempotency_key,
                            o.attachments_json, o.status, o.attempts, o.scheduled_at, o.last_error, o.sent_at,
                            o.created_at, COALESCE(d.to_addrs, ''), COALESCE(d.subject, ''),
                            COALESCE(d.body_text, '')
                     FROM mail_outbox o
                     LEFT JOIN mail_drafts d ON d.id=o.draft_id
                     JOIN mail_accounts a ON a.id=o.account_id
                     WHERE o.idempotency_key=?1",
                    params![key],
                    |r| outbox_from_row(r, undo),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn get_outbox_item(&self, id: i64) -> Result<Option<OutboxItem>, AppError> {
        let undo = super::UNDO_WINDOW_SEC;
        self.db
            .with_conn(move |conn| {
                conn.query_row(
                    "SELECT o.id, o.draft_id, o.account_id, a.name, o.idempotency_key,
                            o.attachments_json, o.status, o.attempts, o.scheduled_at, o.last_error, o.sent_at,
                            o.created_at, COALESCE(d.to_addrs, ''), COALESCE(d.subject, ''),
                            COALESCE(d.body_text, '')
                     FROM mail_outbox o
                     LEFT JOIN mail_drafts d ON d.id=o.draft_id
                     JOIN mail_accounts a ON a.id=o.account_id
                     WHERE o.id=?1",
                    params![id],
                    |r| outbox_from_row(r, undo),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn create_outbox(
        &self,
        draft_id: Option<i64>,
        account_id: i64,
        idempotency_key: &str,
        scheduled_at: i64,
        attachments_json: &str,
    ) -> Result<OutboxItem, AppError> {
        let idempotency_key = idempotency_key.to_string();
        let attachments_json = attachments_json.to_string();
        let id = self
            .db
            .with_conn(move |conn| {
                let now = now_unix();
                conn.execute(
                    "INSERT INTO mail_outbox
                     (draft_id, account_id, idempotency_key, attachments_json, status, attempts, scheduled_at,
                      last_error, sent_at, created_at)
                     VALUES (?1,?2,?3,?4,'queued',0,?5,'',NULL,?6)",
                    params![draft_id, account_id, idempotency_key, attachments_json, scheduled_at, now],
                )?;
                let id = conn.last_insert_rowid();
                Ok(id)
            })
            .await?;
        let undo = super::UNDO_WINDOW_SEC;
        self.db
            .with_conn(move |conn| {
                conn.query_row(
                    "SELECT o.id, o.draft_id, o.account_id, a.name, o.idempotency_key,
                            o.attachments_json, o.status, o.attempts, o.scheduled_at, o.last_error, o.sent_at,
                            o.created_at, COALESCE(d.to_addrs, ''), COALESCE(d.subject, ''),
                            COALESCE(d.body_text, '')
                     FROM mail_outbox o
                     LEFT JOIN mail_drafts d ON d.id=o.draft_id
                     JOIN mail_accounts a ON a.id=o.account_id
                     WHERE o.id=?1",
                    params![id],
                    |r| outbox_from_row(r, undo),
                )
                .map_err(Into::into)
            })
            .await
    }

    pub async fn update_outbox(
        &self,
        id: i64,
        status: &str,
        attempts: i64,
        last_error: &str,
        sent_at: Option<i64>,
    ) -> Result<(), AppError> {
        let status = status.to_string();
        let last_error = last_error.to_string();
        self.db
            .with_conn(move |conn| {
                conn.execute(
                    "UPDATE mail_outbox SET status=?1, attempts=?2, last_error=?3, sent_at=?4 WHERE id=?5",
                    params![status, attempts, last_error, sent_at, id],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn cancel_outbox(&self, id: i64) -> Result<(), AppError> {
        let now = now_unix();
        self.db
            .with_conn(move |conn| {
                let changed = conn.execute(
                    "UPDATE mail_outbox SET status='canceled' WHERE id=?1 AND status='queued' AND scheduled_at>?2",
                    params![id, now],
                )?;
                if changed == 0 {
                    return Err(super::model::invalid(
                        "mail_undo_expired",
                        "已超出 10 秒撤销窗口或邮件已发送，无法撤销",
                    ));
                }
                Ok(())
            })
            .await
    }

    /// 重启后无法判断 SMTP 是否已投递，保留尝试次数并转为人工确认。
    pub async fn recover_sending_outbox(&self) -> Result<usize, AppError> {
        self.db
            .with_conn(move |conn| {
                let changed = conn.execute(
                    "UPDATE mail_outbox SET status='unknown', last_error='发送过程在服务重启时中断，请人工确认是否已投递' WHERE status='sending'",
                    [],
                )?;
                Ok(changed)
            })
            .await
    }

    pub async fn due_outbox(&self, now: i64) -> Result<Vec<i64>, AppError> {
        self.db
            .with_conn(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id FROM mail_outbox
                     WHERE (status='queued' AND scheduled_at<=?1)
                        OR (status='failed' AND attempts<3 AND last_error NOT LIKE '%unknown%')
                     ORDER BY id ASC LIMIT 20",
                )?;
                let ids = stmt
                    .query_map(params![now], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                Ok(ids)
            })
            .await
    }

    // -----------------------------------------------------------------------
    // 虚拟数据快照注入（仅 dev fixtures）
    // -----------------------------------------------------------------------

    pub async fn clear_mailagg_tables(&self) -> Result<(), AppError> {
        self.db
            .with_conn(|conn| {
                conn.execute_batch(
                    "DELETE FROM mail_outbox;
                     DELETE FROM mail_drafts;
                     DELETE FROM mail_attachments;
                     DELETE FROM mail_messages;
                     DELETE FROM mail_folders;
                     DELETE FROM mail_accounts;",
                )?;
                Ok(())
            })
            .await
    }

    pub fn blob_dir_for(&self, account_id: i64) -> PathBuf {
        self.blob_dir(account_id)
    }
}

fn account_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AccountRow> {
    Ok(AccountRow {
        id: r.get(0)?,
        name: r.get(1)?,
        email: r.get(2)?,
        provider: r.get(3)?,
        imap_host: r.get(4)?,
        imap_port: r.get(5)?,
        imap_tls: r.get(6)?,
        smtp_host: r.get(7)?,
        smtp_port: r.get(8)?,
        smtp_tls: r.get(9)?,
        pop3_host: r.get(10)?,
        pop3_port: r.get(11)?,
        username: r.get(12)?,
        password_enc: r.get(13)?,
        enabled: r.get::<_, i64>(14)? != 0,
        sync_interval_sec: r.get(15)?,
        cache_limit_mb: r.get(16)?,
        last_sync_at: r.get(17)?,
        last_error: r.get(18)?,
        created_at: r.get(19)?,
        updated_at: r.get(20)?,
    })
}

fn folder_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Folder> {
    Ok(Folder {
        id: r.get(0)?,
        account_id: r.get(1)?,
        name: r.get(2)?,
        special_use: r.get(3)?,
        uidvalidity: r.get(4)?,
        uidnext: r.get(5)?,
        unread: r.get(6)?,
        total: r.get(7)?,
        last_synced_at: r.get(8)?,
    })
}

fn message_item_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageItem> {
    Ok(MessageItem {
        id: r.get(0)?,
        account_id: r.get(1)?,
        folder_id: r.get(2)?,
        folder_name: r.get(3)?,
        uid: r.get(4)?,
        message_id: r.get(5)?,
        subject: r.get(6)?,
        from_addr: r.get(7)?,
        to_addrs: r.get(8)?,
        cc_addrs: r.get(9)?,
        date_ts: r.get(10)?,
        size: r.get(11)?,
        snippet: r.get(12)?,
        flags: r.get(13)?,
        has_attachments: r.get::<_, i64>(14)? != 0,
        body_state: r.get(15)?,
    })
}

fn draft_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Draft> {
    Ok(Draft {
        id: r.get(0)?,
        account_id: r.get(1)?,
        in_reply_to: r.get(2)?,
        to_addrs: r.get(3)?,
        cc_addrs: r.get(4)?,
        bcc_addrs: r.get(5)?,
        subject: r.get(6)?,
        body_text: r.get(7)?,
        body_html: r.get(8)?,
        attachments_json: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

fn outbox_from_row(r: &rusqlite::Row<'_>, undo: i64) -> rusqlite::Result<OutboxItem> {
    let status: String = r.get(6)?;
    let scheduled_at: i64 = r.get(8)?;
    Ok(OutboxItem {
        id: r.get(0)?,
        draft_id: r.get(1)?,
        account_id: r.get(2)?,
        account_name: r.get(3)?,
        idempotency_key: r.get(4)?,
        attachments_json: r.get(5)?,
        status: status.clone(),
        attempts: r.get(7)?,
        scheduled_at,
        can_cancel: status == "queued" && scheduled_at > now_unix(),
        last_error: r.get(9)?,
        sent_at: r.get(10)?,
        created_at: r.get(11)?,
        to_addrs: r.get(12)?,
        subject: r.get(13)?,
        body_text: r.get(14)?,
        undo_window_sec: undo,
    })
}

fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// 构造安全的 FTS5 MATCH 表达式；短词或含特殊字符时返回 `None` 以回退 LIKE。
fn fts_match(term: &str) -> Option<String> {
    let chars: Vec<char> = term.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3
        || !chars
            .iter()
            .all(|c| c.is_alphanumeric() || *c as u32 >= 0x4E00)
    {
        return None;
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in term.chars() {
        if ch.is_alphanumeric() || ch as u32 >= 0x4E00 {
            current.push(ch);
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.is_empty() {
        return None;
    }
    let parts: Vec<String> = tokens
        .into_iter()
        .filter(|t| t.chars().count() >= 2 || t.is_ascii())
        .map(|t| format!("\"{}\"*", t.replace('"', "")))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" AND "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zaook-mail-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("panel.db")
    }

    #[tokio::test]
    async fn crud_search_and_cascade_delete() {
        let path = temp_db("crud");
        let db = Db::open(&path).unwrap();
        let store = MailStore::new(db.clone(), path.parent().unwrap().to_path_buf());
        let mut input = AccountInput {
            name: "Work".into(),
            email: "alice@example.com".into(),
            imap_host: "imap.example.com".into(),
            smtp_host: "smtp.example.com".into(),
            username: "alice@example.com".into(),
            enabled: true,
            ..Default::default()
        };
        input.validate().unwrap();
        let acc = store.create_account(&input, "v1:enc").await.unwrap();
        assert!(acc.to_dto().has_password);
        let fid = store
            .upsert_folder(
                acc.id,
                &super::super::model::FolderInfo {
                    name: "INBOX".into(),
                    special_use: "inbox".into(),
                    uidvalidity: 1,
                    uidnext: 10,
                },
                0,
                0,
            )
            .await
            .unwrap();
        let mid = store
            .upsert_header(
                acc.id,
                fid,
                &HeaderInfo {
                    uid: 7,
                    message_id: "m1@example.com".into(),
                    subject: "季度报告与预算".into(),
                    from_addr: "Bob <bob@example.com>".into(),
                    to_addrs: "alice@example.com".into(),
                    cc_addrs: String::new(),
                    date_ts: 1000,
                    size: 512,
                    snippet: "请查收附件".into(),
                    flags: String::new(),
                    has_attachments: true,
                    headers_json: "{}".into(),
                },
            )
            .await
            .unwrap();
        store.update_folder_counts(fid).await.unwrap();
        assert_eq!(store.list_folders(Some(acc.id)).await.unwrap()[0].unread, 1);
        let fts = store
            .list_messages(&MessageQuery {
                account_id: Some(acc.id),
                search: Some("季度报告".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(fts.total, 1);
        assert_eq!(fts.items[0].id, mid);
        let like = store
            .list_messages(&MessageQuery {
                search: Some("查收".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(like.total, 1);
        let body = "完整正文：你好世界";
        store
            .set_message_body_cache(
                mid,
                acc.id,
                body,
                &[ParsedAttachment {
                    filename: "data.txt".into(),
                    mime: "text/plain".into(),
                    size: 4,
                    cid: String::new(),
                    data: b"test".to_vec(),
                }],
            )
            .await
            .unwrap();
        let detail = store.get_message(mid).await.unwrap().unwrap();
        assert_eq!(detail.body_text, body);
        assert_eq!(detail.attachments.len(), 1);
        let (_, data) = store
            .get_attachment(detail.attachments[0].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(data, b"test");
        assert!(store.delete_account(acc.id).await.unwrap());
        assert!(store.get_message(mid).await.unwrap().is_none());
        assert!(store.list_folders(None).await.unwrap().is_empty());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn fts_query_and_like_escaping() {
        assert_eq!(fts_match("Go"), None);
        assert_eq!(fts_match("100%"), None);
        assert!(
            fts_match("quarterly report")
                .unwrap()
                .contains("\"quarterly\"*")
        );
        assert_eq!(escape_like("a%b_c\\d"), "a\\%b\\_c\\\\d");
    }
}
