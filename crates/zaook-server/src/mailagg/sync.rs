//! 每账号后台同步 worker：文件夹发现、UIDVALIDITY 校验、游标推进与错误退避。

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use tokio::sync::Notify;

use crate::{api::AppState, auth::now_unix, error::AppError, modules::ModuleRegistry};

use super::{
    MailService, SYNC_BATCH_SIZE,
    backend::sanitize_error,
    model::{Folder, FolderInfo, MessageDetail},
    outbox,
};

/// AppState 的所有克隆共享一个任务；任务自身不持有 AppState。
pub(crate) struct MailWorker {
    pub(crate) service: Arc<MailService>,
    notify: Arc<Notify>,
    task: OnceLock<tokio::task::JoinHandle<()>>,
}

impl MailWorker {
    pub(crate) fn new(service: MailService) -> Self {
        Self {
            service: Arc::new(service),
            notify: Arc::new(Notify::new()),
            task: OnceLock::new(),
        }
    }

    pub(crate) fn kick(&self) {
        self.notify.notify_one();
    }
}

impl Drop for MailWorker {
    fn drop(&mut self) {
        if let Some(task) = self.task.get() {
            task.abort();
        }
    }
}

pub fn ensure_worker(state: &AppState) {
    let worker = &state.mail_worker;
    worker.task.get_or_init(|| {
        tokio::spawn(worker_loop(
            worker.service.clone(),
            worker.notify.clone(),
            state.modules.clone(),
        ))
    });
}

async fn worker_loop(service: Arc<MailService>, notify: Arc<Notify>, modules: Arc<ModuleRegistry>) {
    let enabled = || modules.is_enabled("mail");
    let mut recovered = false;
    loop {
        if enabled() {
            if !recovered {
                match service.store.recover_sending_outbox().await {
                    Ok(_) => recovered = true,
                    Err(e) => tracing::warn!(code = e.code(), "mail outbox recovery failed"),
                }
            }
            if recovered && enabled() {
                let _ = outbox::drain_while_enabled(&service, enabled).await;
                // 保留虚拟后端确定性同步失败样本，避免后台同步覆盖演示状态。
                if !service.fixtures && enabled() {
                    let _ = sync_while_enabled(&service, enabled).await;
                }
            }
        }
        tokio::select! {
            _ = notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// 同步所有到达间隔的启用账号。
pub async fn sync_due_accounts(service: &MailService) -> Result<(), AppError> {
    sync_while_enabled(service, || true).await
}

async fn sync_while_enabled(
    service: &MailService,
    enabled: impl Fn() -> bool,
) -> Result<(), AppError> {
    let accounts = service.store.list_accounts().await?;
    let now = now_unix();
    for account in accounts {
        if !enabled() {
            break;
        }
        if !account.enabled || account.imap_host.is_empty() {
            continue;
        }
        let due = account.last_sync_at.is_none_or(|last| {
            now - last
                >= account
                    .sync_interval_sec
                    .max(super::DEFAULT_SYNC_INTERVAL_SEC)
        });
        if due && let Err(e) = sync_account(service, account.id).await {
            tracing::warn!(account_id = account.id, code = e.code(), "mail sync failed");
        }
    }
    Ok(())
}

/// 立即同步单个账号（文件夹 + 游标 + 批量邮件头）。
pub async fn sync_account(service: &MailService, account_id: i64) -> Result<(), AppError> {
    let Some(account) = service.store.get_account(account_id).await? else {
        return Err(super::model::not_found(
            "mail_account_not_found",
            "账号不存在",
        ));
    };
    if !account.enabled {
        return Ok(());
    }
    let result = sync_account_inner(service, &account).await;
    match result {
        Ok(()) => {
            service
                .store
                .set_sync_state(account_id, Some(now_unix()), "")
                .await
        }
        Err(e) => {
            let message = sanitize_error(&e);
            service
                .store
                .set_sync_state(account_id, Some(now_unix()), &message)
                .await?;
            Err(AppError::api(
                axum::http::StatusCode::BAD_GATEWAY,
                "mail_sync_failed",
                message,
            ))
        }
    }
}

async fn sync_account_inner(
    service: &MailService,
    account: &super::model::AccountRow,
) -> Result<(), AppError> {
    let folders = service.backend.list_folders(account).await.map_err(|e| {
        AppError::api(
            axum::http::StatusCode::BAD_GATEWAY,
            "mail_sync_failed",
            e.message,
        )
    })?;
    for info in folders {
        sync_folder(service, account, &info).await?;
    }
    let _ = service
        .store
        .prune_cache(account.id, account.cache_limit_mb)
        .await;
    Ok(())
}

async fn sync_folder(
    service: &MailService,
    account: &super::model::AccountRow,
    info: &FolderInfo,
) -> Result<(), AppError> {
    let existing = service.store.folder_by_name(account.id, &info.name).await?;
    let folder_id = if let Some(ref folder) = existing {
        if info.uidvalidity > 0 && folder.uidvalidity > 0 && info.uidvalidity != folder.uidvalidity
        {
            // UIDVALIDITY 变化意味着 UID 全部失效，清空本地缓存后重新增量同步。
            service
                .db
                .with_conn({
                    let fid = folder.id;
                    move |conn| {
                        conn.execute("DELETE FROM mail_messages WHERE folder_id=?1", [fid])?;
                        Ok(())
                    }
                })
                .await?;
            service.store.update_folder_counts(folder.id).await?;
        }
        folder.id
    } else {
        service.store.upsert_folder(account.id, info, 0, 0).await?
    };
    let since_uid = max_uid(service, folder_id).await?;
    let headers = service
        .backend
        .sync_headers(account, info, since_uid)
        .await
        .map_err(|e| {
            AppError::api(
                axum::http::StatusCode::BAD_GATEWAY,
                "mail_sync_failed",
                e.message,
            )
        })?;
    for chunk in headers.chunks(SYNC_BATCH_SIZE) {
        for header in chunk {
            service
                .store
                .upsert_header(account.id, folder_id, header)
                .await?;
        }
    }
    let _ = service.store.upsert_folder(account.id, info, 0, 0).await;
    service.store.update_folder_counts(folder_id).await
}

async fn max_uid(service: &MailService, folder_id: i64) -> Result<u32, AppError> {
    service
        .db
        .with_conn(move |conn| {
            let val: i64 = conn.query_row(
                "SELECT COALESCE(MAX(uid), 0) FROM mail_messages WHERE folder_id=?1",
                [folder_id],
                |r| r.get(0),
            )?;
            Ok(val.clamp(0, u32::MAX as i64) as u32)
        })
        .await
}

/// 按需拉取正文并缓存；已缓存直接返回。
pub async fn message_detail(service: &MailService, id: i64) -> Result<MessageDetail, AppError> {
    let detail = service
        .store
        .get_message(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_message_not_found", "邮件不存在"))?;
    if detail.item.body_state == "cached" {
        return Ok(detail);
    }
    let account = service
        .store
        .get_account(detail.item.account_id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_account_not_found", "账号不存在"))?;
    let folder = service
        .store
        .list_folders(Some(detail.item.account_id))
        .await?
        .into_iter()
        .find(|f| f.id == detail.item.folder_id)
        .ok_or_else(|| super::model::not_found("mail_folder_not_found", "文件夹不存在"))?;
    let info = FolderInfo {
        name: folder.name.clone(),
        special_use: folder.special_use.clone(),
        uidvalidity: folder.uidvalidity,
        uidnext: folder.uidnext,
    };
    let parsed = service
        .backend
        .fetch_body(&account, &info, detail.item.uid as u32)
        .await
        .map_err(|e| {
            AppError::api(
                axum::http::StatusCode::BAD_GATEWAY,
                "mail_body_failed",
                e.message,
            )
        })?;
    service
        .store
        .set_message_body_cache(id, account.id, &parsed.body_text, &parsed.attachments)
        .await?;
    let _ = service
        .store
        .prune_cache(account.id, account.cache_limit_mb)
        .await;
    service
        .store
        .get_message(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_message_not_found", "邮件不存在"))
}

/// 按当前标记字符串写回 IMAP（仅支持 \Seen 与 \Flagged）。
pub async fn update_message_flags(
    service: &MailService,
    id: i64,
    seen: Option<bool>,
    flagged: Option<bool>,
) -> Result<(), AppError> {
    let detail = service
        .store
        .get_message(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_message_not_found", "邮件不存在"))?;
    let mut flags: Vec<String> = detail
        .item
        .flags
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if let Some(seen) = seen {
        let marker = "\\Seen".to_string();
        if seen && !flags.contains(&marker) {
            flags.push(marker);
        } else if !seen {
            flags.retain(|f| f != "\\Seen");
        }
    }
    if let Some(flagged) = flagged {
        let marker = "\\Flagged".to_string();
        if flagged && !flags.contains(&marker) {
            flags.push(marker);
        } else if !flagged {
            flags.retain(|f| f != "\\Flagged");
        }
    }
    let new_flags = flags.join(" ");
    if new_flags != detail.item.flags {
        let account = service
            .store
            .get_account(detail.item.account_id)
            .await?
            .ok_or_else(|| super::model::not_found("mail_account_not_found", "账号不存在"))?;
        let folder: Folder = service
            .store
            .list_folders(Some(detail.item.account_id))
            .await?
            .into_iter()
            .find(|f| f.id == detail.item.folder_id)
            .ok_or_else(|| super::model::not_found("mail_folder_not_found", "文件夹不存在"))?;
        let info = FolderInfo {
            name: folder.name.clone(),
            special_use: folder.special_use,
            uidvalidity: folder.uidvalidity,
            uidnext: folder.uidnext,
        };
        // 只写回已读/星标变化，尽量使用最小集合，避免服务端标记差异。
        let remote_flags = if seen == Some(false) {
            ""
        } else if flagged == Some(true) && seen.is_none() {
            "\\Flagged"
        } else {
            new_flags.as_str()
        };
        if let Err(e) = service
            .backend
            .set_flags(&account, &info, detail.item.uid as u32, remote_flags)
            .await
        {
            return Err(AppError::api(
                axum::http::StatusCode::BAD_GATEWAY,
                "mail_flags_failed",
                e.message,
            ));
        }
        service.store.update_flags(id, &new_flags).await?;
    }
    Ok(())
}

/// 删除邮件：优先移动到 Trash，若无垃圾箱则本地直接删除。
pub async fn delete_message(service: &MailService, id: i64) -> Result<(), AppError> {
    let detail = service
        .store
        .get_message(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_message_not_found", "邮件不存在"))?;
    let folders = service
        .store
        .list_folders(Some(detail.item.account_id))
        .await?;
    let trash = folders.iter().find(|f| f.special_use == "trash");
    if let Some(trash) = trash {
        if trash.id == detail.item.folder_id {
            service.store.delete_message(id).await?;
            return Ok(());
        }
        let account = service
            .store
            .get_account(detail.item.account_id)
            .await?
            .ok_or_else(|| super::model::not_found("mail_account_not_found", "账号不存在"))?;
        let source = folders
            .iter()
            .find(|f| f.id == detail.item.folder_id)
            .unwrap();
        let info = FolderInfo {
            name: source.name.clone(),
            special_use: source.special_use.clone(),
            uidvalidity: source.uidvalidity,
            uidnext: source.uidnext,
        };
        if let Err(e) = service
            .backend
            .move_message(&account, &info, detail.item.uid as u32, &trash.name)
            .await
        {
            return Err(AppError::api(
                axum::http::StatusCode::BAD_GATEWAY,
                "mail_move_failed",
                e.message,
            ));
        }
        service.store.move_message(id, trash.id).await?;
    } else {
        service.store.delete_message(id).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, db::Db, metrics::MetricsHub};

    #[tokio::test]
    async fn router_startup_shares_one_worker_across_state_clones() {
        let dir =
            std::env::temp_dir().join(format!("zaook-mail-worker-{}", crate::auth::random_hex(8)));
        let resolved =
            Config::load_or_init(Some(&dir.join("panel.toml")), Some(&dir.join("data"))).unwrap();
        let db = Db::open(&resolved.config.storage.db_path).unwrap();
        let state = AppState::new(resolved.config, resolved.config_path, db, MetricsHub::new())
            .await
            .unwrap();
        let _router = crate::api_router(state.clone());
        let task = state.mail_worker.task.get().unwrap();
        assert!(!task.is_finished());
        let cloned = state.clone();
        ensure_worker(&cloned);
        assert_eq!(task.id(), cloned.mail_worker.task.get().unwrap().id());
        let _ = std::fs::remove_dir_all(dir);
    }
}
