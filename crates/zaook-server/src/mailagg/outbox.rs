//! 草稿与发送队列状态机：撤销窗口（10s）、失败重试、`unknown` 不自动重发。

use crate::{
    auth::{now_unix, random_hex},
    error::AppError,
};

use super::{
    MailService, UNDO_WINDOW_SEC,
    backend::sanitize_error,
    model::{DraftInput, OutboxItem, OutgoingMessage, SendInput, SendOutcome},
};

const MAX_ATTEMPTS: i64 = 3;

/// 入队发送；相同幂等键直接返回既有队列项，避免重复发信。
pub async fn enqueue(service: &MailService, input: &SendInput) -> Result<OutboxItem, AppError> {
    input.validate()?;
    let key = if input.idempotency_key.trim().is_empty() {
        format!("send-{}", random_hex(12))
    } else {
        input.idempotency_key.trim().to_string()
    };
    if let Some(existing) = service.store.find_outbox_by_key(&key).await? {
        return Ok(existing);
    }
    let account = service
        .store
        .get_account(input.account_id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_account_not_found", "账号不存在"))?;
    if !account.enabled {
        return Err(super::model::invalid(
            "mail_account_disabled",
            "发件账号已停用",
        ));
    }

    let attachments_json = service
        .store
        .canonicalize_attachment_refs(&input.attachments_json)
        .await?;
    let draft_input = DraftInput {
        account_id: input.account_id,
        in_reply_to: String::new(),
        to_addrs: input.to_addrs.clone(),
        cc_addrs: input.cc_addrs.clone(),
        bcc_addrs: input.bcc_addrs.clone(),
        subject: input.subject.clone(),
        body_text: input.body_text.clone(),
        attachments_json: attachments_json.clone(),
    };
    draft_input.validate()?;
    let draft_id = if let Some(id) = input.draft_id {
        if let Some(draft) = service.store.get_draft(id).await? {
            let merged = DraftInput {
                account_id: input.account_id,
                in_reply_to: draft.in_reply_to,
                to_addrs: if input.to_addrs.is_empty() {
                    draft.to_addrs
                } else {
                    input.to_addrs.clone()
                },
                cc_addrs: if input.cc_addrs.is_empty() {
                    draft.cc_addrs
                } else {
                    input.cc_addrs.clone()
                },
                bcc_addrs: if input.bcc_addrs.is_empty() {
                    draft.bcc_addrs
                } else {
                    input.bcc_addrs.clone()
                },
                subject: if input.subject.is_empty() {
                    draft.subject
                } else {
                    input.subject.clone()
                },
                body_text: if input.body_text.is_empty() {
                    draft.body_text
                } else {
                    input.body_text.clone()
                },
                attachments_json: if attachments_json == "[]" {
                    draft.attachments_json
                } else {
                    attachments_json.clone()
                },
            };
            service.store.update_draft(id, &merged).await?;
            Some(id)
        } else {
            Some(service.store.create_draft(&draft_input).await?.id)
        }
    } else {
        Some(service.store.create_draft(&draft_input).await?.id)
    };

    let window = input
        .undo_window_sec
        .unwrap_or(UNDO_WINDOW_SEC)
        .clamp(0, 60);
    service
        .store
        .create_outbox(
            draft_id,
            input.account_id,
            &key,
            now_unix() + window,
            &attachments_json,
        )
        .await
}

/// 撤销窗口内取消发送。
pub async fn cancel(service: &MailService, id: i64) -> Result<OutboxItem, AppError> {
    service.store.cancel_outbox(id).await?;
    service
        .store
        .get_outbox_item(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_outbox_not_found", "队列项不存在"))
}

/// 显式重试明确失败的邮件；`unknown` 状态禁止自动/手动重试以免重复投递。
pub async fn retry(service: &MailService, id: i64) -> Result<OutboxItem, AppError> {
    let item = service
        .store
        .get_outbox_item(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_outbox_not_found", "队列项不存在"))?;
    if item.status != "failed" || item.attempts >= MAX_ATTEMPTS {
        return Err(super::model::invalid(
            "mail_retry_not_allowed",
            "仅明确失败且重试次数未超限的邮件可重试；unknown 状态需人工确认",
        ));
    }
    service
        .store
        .update_outbox(id, "queued", item.attempts, "", None)
        .await?;
    service
        .store
        .get_outbox_item(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_outbox_not_found", "队列项不存在"))
}

/// 后台任务：处理到期发送与失败重试。
pub async fn drain_due(service: &MailService) -> Result<(), AppError> {
    drain_while_enabled(service, || true).await
}

pub(super) async fn drain_while_enabled(
    service: &MailService,
    enabled: impl Fn() -> bool,
) -> Result<(), AppError> {
    let due = service.store.due_outbox(now_unix()).await?;
    for id in due {
        if !enabled() {
            break;
        }
        let _ = process_item(service, id).await;
    }
    Ok(())
}

async fn process_item(service: &MailService, id: i64) -> Result<(), AppError> {
    let item = service
        .store
        .get_outbox_item(id)
        .await?
        .ok_or_else(|| super::model::not_found("mail_outbox_not_found", "队列项不存在"))?;
    if !matches!(item.status.as_str(), "queued" | "failed") {
        return Ok(());
    }
    let draft = match item.draft_id {
        Some(did) => service.store.get_draft(did).await?,
        None => None,
    };
    let Some(draft) = draft else {
        service
            .store
            .update_outbox(id, "failed", item.attempts + 1, "草稿内容不存在", None)
            .await?;
        return Ok(());
    };
    let Some(account) = service.store.get_account(item.account_id).await? else {
        service
            .store
            .update_outbox(id, "failed", item.attempts + 1, "发件账号不存在", None)
            .await?;
        return Ok(());
    };
    let attachments = match service
        .store
        .load_upload_attachments(&item.attachments_json)
        .await
    {
        Ok(attachments) => attachments,
        Err(e) => {
            service
                .store
                .update_outbox(id, "failed", item.attempts + 1, &e.public_message(), None)
                .await?;
            return Err(e);
        }
    };
    service
        .store
        .update_outbox(id, "sending", item.attempts + 1, "", None)
        .await?;

    let outgoing = OutgoingMessage {
        from: if account.username.contains('@') {
            account.username.clone()
        } else {
            account.email.clone()
        },
        to_addrs: draft.to_addrs.clone(),
        cc_addrs: draft.cc_addrs.clone(),
        bcc_addrs: draft.bcc_addrs.clone(),
        subject: draft.subject.clone(),
        body_text: draft.body_text.clone(),
        attachments,
        idempotency_key: item.idempotency_key.clone(),
    };
    let outcome = match service.backend.send(&account, &outgoing).await {
        Ok(outcome) => outcome,
        Err(e) => SendOutcome::Unknown(e.message.clone()),
    };
    match outcome {
        SendOutcome::Accepted => {
            if let Ok(mail) = super::smtp_client::build_message(&outgoing) {
                let _ = service
                    .backend
                    .append_sent(&account, &mail.formatted())
                    .await;
            }
            service
                .store
                .update_outbox(id, "accepted", item.attempts + 1, "", Some(now_unix()))
                .await?;
            if item.draft_id.is_some() {
                let _ = service.store.delete_draft(draft.id).await;
            }
            Ok(())
        }
        SendOutcome::Failed(msg) => {
            let err = sanitize_error(&msg);
            service
                .store
                .update_outbox(id, "failed", item.attempts + 1, &err, None)
                .await?;
            Ok(())
        }
        SendOutcome::Unknown(msg) => {
            // 网络中断或超时不得自动重发，需人工确认，避免重复投递。
            let err = sanitize_error(&msg);
            service
                .store
                .update_outbox(id, "unknown", item.attempts, &err, None)
                .await?;
            Ok(())
        }
    }
}

/// 供单元测试直接驱动状态机（不依赖后台循环）。
pub async fn process_once(service: &MailService, id: i64) -> Result<(), AppError> {
    process_item(service, id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::mailagg::{fixtures, model::SendInput, store::MailStore};
    use std::fs;

    fn temp_service(name: &str) -> (MailService, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("zaook-outbox-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("panel.db");
        let db = Db::open(&path).unwrap();
        let secrets = crate::secret::SecretStore::from_hex(&hex::encode([4u8; 32])).unwrap();
        let backend = std::sync::Arc::new(fixtures::FixtureBackend::new());
        let service = MailService {
            db: db.clone(),
            store: MailStore::new(db, dir.clone()),
            secrets,
            backend: backend.clone(),
            data_dir: dir.clone(),
            fixtures: true,
        };
        (service, dir)
    }

    #[tokio::test]
    async fn interrupted_send_requires_confirmation_even_after_repeated_recovery() {
        let (service, dir) = temp_service("restart");
        let (account, _) = fixtures::fixture_account_inputs().remove(0);
        let input = SendInput {
            account_id: service.store.create_account(&account, "").await.unwrap().id,
            idempotency_key: "interrupted".into(),
            to_addrs: "team@example.com".into(),
            subject: "重启".into(),
            body_text: "正文".into(),
            undo_window_sec: Some(0),
            ..Default::default()
        };
        let id = enqueue(&service, &input).await.unwrap().id;
        service
            .store
            .update_outbox(id, "sending", 1, "", None)
            .await
            .unwrap();
        assert_eq!(service.store.recover_sending_outbox().await.unwrap(), 1);
        assert_eq!(service.store.recover_sending_outbox().await.unwrap(), 0);
        assert!(
            service
                .store
                .due_outbox(now_unix())
                .await
                .unwrap()
                .is_empty()
        );
        drain_due(&service).await.unwrap();
        assert!(retry(&service, id).await.is_err());
        let item = enqueue(&service, &input).await.unwrap();
        assert_eq!(item.id, id);
        assert_eq!(item.status, "unknown");
        assert_eq!(item.attempts, 1);
        assert!(item.last_error.contains("人工确认"));
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn queued_upload_disappearing_fails_before_smtp() {
        let (service, dir) = temp_service("upload");
        let store = &service.store;
        let (account, _) = fixtures::fixture_account_inputs().remove(0);
        let upload = store
            .save_upload("file.txt", "text/plain", b"data")
            .await
            .unwrap();
        let input = SendInput {
            account_id: store.create_account(&account, "").await.unwrap().id,
            to_addrs: "team@example.com".into(),
            subject: "附件".into(),
            body_text: "正文".into(),
            attachments_json: serde_json::to_string(&[&upload]).unwrap(),
            undo_window_sec: Some(0),
            ..Default::default()
        };
        let item = enqueue(&service, &input).await.unwrap();
        fs::remove_file(
            dir.join("mail/uploads")
                .join(format!("{}.bin", upload.token)),
        )
        .unwrap();
        let err = process_once(&service, item.id).await.unwrap_err();
        assert_eq!(err.code(), "mail_upload_not_found");
        let failed = store.get_outbox_item(item.id).await.unwrap().unwrap();
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.last_error, "附件不存在或已过期，请重新上传");
        assert!(failed.sent_at.is_none());
        service
            .db
            .with_conn(|conn| {
                conn.execute("DELETE FROM mail_uploads", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let err = store
            .load_upload_attachments(&item.attachments_json)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "mail_upload_not_found");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn undo_cancel_and_state_transitions() {
        let (service, dir) = temp_service("state");
        let (mut input, _) = fixtures::fixture_account_inputs().remove(0);
        input.validate().unwrap();
        let acc = service.store.create_account(&input, "").await.unwrap();
        let queued = enqueue(
            &service,
            &SendInput {
                account_id: acc.id,
                to_addrs: "team@example.com".into(),
                subject: "撤销测试".into(),
                body_text: "正文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(queued.status, "queued");
        assert!(queued.can_cancel);
        let canceled = cancel(&service, queued.id).await.unwrap();
        assert_eq!(canceled.status, "canceled");

        let accepted = enqueue(
            &service,
            &SendInput {
                account_id: acc.id,
                idempotency_key: "idem-accepted".into(),
                to_addrs: "team@example.com".into(),
                subject: "已接受".into(),
                body_text: "正文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        process_once(&service, accepted.id).await.unwrap();
        assert_eq!(
            service
                .store
                .get_outbox_item(accepted.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "accepted"
        );

        let unknown = enqueue(
            &service,
            &SendInput {
                account_id: acc.id,
                idempotency_key: "idem-unknown".into(),
                to_addrs: "unknown@example.com".into(),
                subject: "未知结果".into(),
                body_text: "正文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        process_once(&service, unknown.id).await.unwrap();
        assert_eq!(
            service
                .store
                .get_outbox_item(unknown.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "unknown"
        );
        assert!(retry(&service, unknown.id).await.is_err());

        let failed = enqueue(
            &service,
            &SendInput {
                account_id: acc.id,
                idempotency_key: "idem-failed".into(),
                to_addrs: "reject@example.com".into(),
                subject: "明确失败".into(),
                body_text: "正文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        process_once(&service, failed.id).await.unwrap();
        assert_eq!(
            service
                .store
                .get_outbox_item(failed.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "failed"
        );
        assert!(retry(&service, failed.id).await.is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
