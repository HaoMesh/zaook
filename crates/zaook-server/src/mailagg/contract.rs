//! `MailBackend` 共享契约：虚拟后端与真实 IMAP/SMTP 后端运行同一套断言。

use super::{
    backend::MailBackend,
    model::{AccountRow, FolderInfo, OutgoingMessage, SendOutcome},
};

pub struct ContractFixture {
    pub account: AccountRow,
    pub inbox: FolderInfo,
    pub plain_uid: u32,
    pub html_only_uid: u32,
    pub accepted_recipient: String,
    pub rejected_recipient: String,
}

/// 同一套契约断言，确保虚拟与真实实现语义不漂移。
pub async fn run_contract(backend: &dyn MailBackend, case: &ContractFixture) {
    let folders = backend.list_folders(&case.account).await.unwrap();
    assert!(
        folders.iter().any(|f| f.name == case.inbox.name),
        "INBOX missing"
    );

    let headers = backend
        .sync_headers(&case.account, &case.inbox, 0)
        .await
        .unwrap();
    assert!(!headers.is_empty(), "no headers returned");
    assert!(
        headers.iter().any(|h| h.uid == case.plain_uid),
        "plain text header missing"
    );

    let plain = backend
        .fetch_body(&case.account, &case.inbox, case.plain_uid)
        .await
        .unwrap();
    assert!(!plain.body_text.trim().is_empty(), "plain text body empty");
    assert!(
        !plain.body_text.contains("<p>"),
        "HTML leaked into plain body"
    );

    let degraded = backend
        .fetch_body(&case.account, &case.inbox, case.html_only_uid)
        .await
        .unwrap();
    assert!(
        degraded.body_text.contains("安全提醒") || degraded.body_text.contains("Plain"),
        "HTML-only degradation lost content: {}",
        degraded.body_text
    );
    assert!(!degraded.body_text.contains("alert('xss')"));
    assert!(!degraded.body_text.contains("<img"));

    backend
        .set_flags(
            &case.account,
            &case.inbox,
            case.plain_uid,
            "\\Seen \\Flagged",
        )
        .await
        .unwrap();
    backend
        .move_message(&case.account, &case.inbox, case.plain_uid, "Trash")
        .await
        .unwrap();

    let accepted = backend
        .send(
            &case.account,
            &OutgoingMessage {
                from: case.account.email.clone(),
                to_addrs: case.accepted_recipient.clone(),
                subject: "契约测试".into(),
                body_text: "纯文本正文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(accepted, SendOutcome::Accepted);

    let failed = backend
        .send(
            &case.account,
            &OutgoingMessage {
                from: case.account.email.clone(),
                to_addrs: case.rejected_recipient.clone(),
                subject: "契约拒绝".into(),
                body_text: "纯文本正文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(failed, SendOutcome::Failed(_)),
        "expected Failed, got {failed:?}"
    );

    let test = backend.test_connection(&case.account).await.unwrap();
    assert!(test.imap_ok, "IMAP test failed: {}", test.imap_error);
}
