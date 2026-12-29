//! 契约测试与本地 IMAP/SMTP 测试桩：同一套断言同时驱动虚拟与真实后端。

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

use crate::secret::SecretStore;

use super::{
    contract::{self, ContractFixture},
    fixtures,
    model::{AccountRow, FolderInfo},
    smtp_client::RealBackend,
};

const PLAIN_RAW: &[u8] = concat!(
    "From: Alice <alice@example.com>\r\n",
    "To: bob@example.com\r\n",
    "Subject: =?UTF-8?B?5rWL6K+V5Li76aKY?=\r\n",
    "Message-ID: <plain@example.com>\r\n",
    "MIME-Version: 1.0\r\n",
    "Content-Type: text/plain; charset=utf-8\r\n",
    "\r\n",
    "你好，这是一封纯文本邮件。\r\n"
)
.as_bytes();

const HTML_RAW: &[u8] = concat!(
    "From: news@example.com\r\n",
    "To: bob@example.com\r\n",
    "Subject: HTML only\r\n",
    "Message-ID: <html@example.com>\r\n",
    "MIME-Version: 1.0\r\n",
    "Content-Type: text/html; charset=utf-8\r\n",
    "\r\n",
    "<p>安全提醒</p><script>alert('xss')</script><img src=\"https://tracker.example/p.gif\">\r\n"
)
.as_bytes();

fn account_row(imap_port: u16, smtp_port: u16, password_enc: String) -> AccountRow {
    AccountRow {
        id: 1,
        name: "Stub".into(),
        email: "alice@example.com".into(),
        provider: "custom".into(),
        imap_host: "127.0.0.1".into(),
        imap_port: imap_port as i64,
        imap_tls: "none".into(),
        smtp_host: "127.0.0.1".into(),
        smtp_port: smtp_port as i64,
        smtp_tls: "none".into(),
        pop3_host: String::new(),
        pop3_port: 995,
        username: "alice@example.com".into(),
        password_enc,
        enabled: true,
        sync_interval_sec: 60,
        cache_limit_mb: 100,
        last_sync_at: None,
        last_error: String::new(),
        created_at: 0,
        updated_at: 0,
    }
}

fn headers_for(uid: u32, raw: &[u8]) -> Vec<u8> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let header = &raw[..split + 4];
    let mut out = format!(
        "* 1 FETCH (UID {uid} FLAGS (\\Seen) RFC822.SIZE {} BODY[HEADER] {{{}}}\r\n",
        raw.len(),
        header.len()
    )
    .into_bytes();
    out.extend_from_slice(header);
    out.extend_from_slice(b")\r\n");
    out
}

async fn imap_stub(listener: TcpListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        tokio::spawn(async move {
            let _ = handle_imap(stream).await;
        });
    }
}

async fn handle_imap(stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    reader
        .get_mut()
        .write_all(b"* OK [CAPABILITY IMAP4rev1 UIDPLUS MOVE] stub ready\r\n")
        .await?;
    let mut writer = Vec::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let (tag, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
        let upper = rest.to_ascii_uppercase();
        if upper.starts_with("LOGIN") {
            writer.extend_from_slice(format!("{tag} OK LOGIN completed\r\n").as_bytes());
        } else if upper.starts_with("CAPABILITY") {
            writer.extend_from_slice(b"* CAPABILITY IMAP4rev1 UIDPLUS MOVE\r\n");
            writer.extend_from_slice(format!("{tag} OK CAPABILITY completed\r\n").as_bytes());
        } else if upper.starts_with("LIST") {
            writer.extend_from_slice(b"* LIST (\\HasNoChildren \\Inbox) \"/\" \"INBOX\"\r\n");
            writer.extend_from_slice(b"* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent\"\r\n");
            writer.extend_from_slice(b"* LIST (\\HasNoChildren \\Trash) \"/\" \"Trash\"\r\n");
            writer.extend_from_slice(format!("{tag} OK LIST completed\r\n").as_bytes());
        } else if upper.starts_with("SELECT") {
            writer.extend_from_slice(b"* 2 EXISTS\r\n");
            writer.extend_from_slice(b"* OK [UIDVALIDITY 1001] UIDs valid\r\n");
            writer.extend_from_slice(b"* OK [UIDNEXT 10] Predicted next UID\r\n");
            writer.extend_from_slice(
                format!("{tag} OK [READ-WRITE] SELECT completed\r\n").as_bytes(),
            );
        } else if upper.starts_with("UID FETCH") && upper.contains("BODY.PEEK[]") {
            let uid = upper
                .split_whitespace()
                .nth(2)
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(7);
            let raw = if uid == 8 { HTML_RAW } else { PLAIN_RAW };
            writer.extend_from_slice(
                format!("* 1 FETCH (UID {uid} BODY[] {{{}}}\r\n", raw.len()).as_bytes(),
            );
            writer.extend_from_slice(raw);
            writer.extend_from_slice(b")\r\n");
            writer.extend_from_slice(format!("{tag} OK FETCH completed\r\n").as_bytes());
        } else if upper.starts_with("UID FETCH") {
            writer.extend_from_slice(&headers_for(7, PLAIN_RAW));
            writer.extend_from_slice(&headers_for(8, HTML_RAW));
            writer.extend_from_slice(format!("{tag} OK FETCH completed\r\n").as_bytes());
        } else if upper.starts_with("UID STORE")
            || upper.starts_with("UID MOVE")
            || upper.starts_with("EXPUNGE")
        {
            writer.extend_from_slice(format!("{tag} OK completed\r\n").as_bytes());
        } else if upper.starts_with("APPEND") {
            let size = line
                .split('{')
                .nth(1)
                .and_then(|s| s.split('}').next())
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            writer.extend_from_slice(b"+ Ready for literal data\r\n");
            let mut literal = vec![0u8; size];
            reader.read_exact(&mut literal).await?;
            writer.extend_from_slice(format!("{tag} OK APPEND completed\r\n").as_bytes());
        } else if upper.starts_with("LOGOUT") {
            writer.extend_from_slice(b"* BYE\r\n");
            writer.extend_from_slice(format!("{tag} OK LOGOUT completed\r\n").as_bytes());
            break;
        } else {
            writer.extend_from_slice(format!("{tag} OK completed\r\n").as_bytes());
        }
        reader.get_mut().write_all(&writer).await?;
        writer.clear();
    }
    Ok(())
}

async fn smtp_stub(listener: TcpListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        tokio::spawn(async move {
            let _ = handle_smtp(stream).await;
        });
    }
}

async fn handle_smtp(stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    reader.get_mut().write_all(b"220 stub ESMTP\r\n").await?;
    let mut reject_data = false;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(());
        }
        let upper = line.trim().to_ascii_uppercase();
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            reader
                .get_mut()
                .write_all(b"250-stub\r\n250 AUTH PLAIN LOGIN\r\n")
                .await?;
        } else if upper.starts_with("AUTH") {
            reader
                .get_mut()
                .write_all(b"235 2.7.0 Authentication successful\r\n")
                .await?;
        } else if upper.starts_with("MAIL FROM") || upper.starts_with("RCPT TO") {
            if upper.contains("REJECT@EXAMPLE.COM") {
                reject_data = true;
                reader
                    .get_mut()
                    .write_all(b"550 5.1.1 Recipient rejected\r\n")
                    .await?;
            } else {
                reader.get_mut().write_all(b"250 OK\r\n").await?;
            }
        } else if upper.starts_with("DATA") {
            reader
                .get_mut()
                .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                .await?;
            let mut data = Vec::new();
            loop {
                let mut dline = String::new();
                if reader.read_line(&mut dline).await? == 0 {
                    return Ok(());
                }
                if dline.trim_end_matches(['\r', '\n']) == "." {
                    break;
                }
                data.extend_from_slice(dline.as_bytes());
            }
            if data
                .windows(15)
                .any(|w| w.eq_ignore_ascii_case(b"unknown@example"))
            {
                // 模拟网络中断，不返回响应码 -> unknown。
                return Ok(());
            }
            if reject_data {
                reader
                    .get_mut()
                    .write_all(b"550 5.1.1 Message rejected\r\n")
                    .await?;
            } else {
                reader
                    .get_mut()
                    .write_all(b"250 2.0.0 Accepted\r\n")
                    .await?;
            }
            reject_data = false;
        } else if upper.starts_with("QUIT") {
            reader.get_mut().write_all(b"221 Bye\r\n").await?;
            break;
        } else {
            reader.get_mut().write_all(b"250 OK\r\n").await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn contract_passes_on_fixture_and_real_imap_smtp_stubs() {
    let imap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let smtp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let imap_port = imap_listener.local_addr().unwrap().port();
    let smtp_port = smtp_listener.local_addr().unwrap().port();
    tokio::spawn(imap_stub(imap_listener));
    tokio::spawn(smtp_stub(smtp_listener));

    let secrets = SecretStore::from_hex(&hex::encode([9u8; 32])).unwrap();
    let password_enc = secrets.encrypt("app-password").unwrap();
    let real_account = account_row(imap_port, smtp_port, password_enc);
    let real_backend = RealBackend::new(secrets);

    let case = ContractFixture {
        account: real_account,
        inbox: FolderInfo {
            name: "INBOX".into(),
            special_use: "inbox".into(),
            uidvalidity: 1001,
            uidnext: 10,
        },
        plain_uid: 7,
        html_only_uid: 8,
        accepted_recipient: "team@example.com".into(),
        rejected_recipient: "reject@example.com".into(),
    };
    contract::run_contract(&real_backend, &case).await;

    let fixture_backend = fixtures::FixtureBackend::new();
    fixture_backend.reset();
    let (input, _) = fixtures::fixture_account_inputs().remove(0);
    let account = fixtures::seeded_account_row(&input, 1, "");
    let fixture_case = ContractFixture {
        account,
        inbox: FolderInfo {
            name: "INBOX".into(),
            special_use: "inbox".into(),
            uidvalidity: 1001,
            uidnext: 100,
        },
        plain_uid: 10,
        html_only_uid: 33,
        accepted_recipient: "team@example.com".into(),
        rejected_recipient: "reject@example.com".into(),
    };
    contract::run_contract(&fixture_backend, &fixture_case).await;
}

#[tokio::test]
async fn upload_canonicalization_and_download_roundtrip() {
    use crate::{
        db::Db,
        mailagg::{
            model::{DraftInput, SendInput},
            outbox,
            store::MailStore,
        },
    };
    let dir = std::env::temp_dir().join(format!("zaook-upload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("panel.db");
    let db = Db::open(&path).unwrap();
    let store = MailStore::new(db.clone(), dir.clone());
    let secrets = SecretStore::from_hex(&hex::encode([3u8; 32])).unwrap();
    let backend = std::sync::Arc::new(fixtures::FixtureBackend::new());
    let service = super::MailService {
        db: db.clone(),
        store: store.clone(),
        secrets,
        backend,
        data_dir: dir.clone(),
        fixtures: true,
    };
    let data = b"%PDF-1.4\nattachment test\n";
    let meta = store
        .save_upload("../../report.pdf", "application/pdf", data)
        .await
        .unwrap();
    assert_eq!(meta.filename, "report.pdf");
    let refs = serde_json::to_string(&std::slice::from_ref(&meta)).unwrap();
    let canonical = store.canonicalize_attachment_refs(&refs).await.unwrap();
    assert_eq!(canonical, refs);
    let (_, downloaded) = store.get_upload(&meta.token).await.unwrap().unwrap();
    assert_eq!(downloaded, data);
    let loaded = store.load_upload_attachments(&canonical).await.unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].data, data);

    let (mut input, _) = fixtures::fixture_account_inputs().remove(0);
    input.validate().unwrap();
    let acc = store.create_account(&input, "").await.unwrap();
    let draft = store
        .create_draft(&DraftInput {
            account_id: acc.id,
            to_addrs: "team@example.com".into(),
            subject: "带附件".into(),
            body_text: "正文".into(),
            attachments_json: canonical.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    let item = outbox::enqueue(
        &service,
        &SendInput {
            account_id: acc.id,
            draft_id: Some(draft.id),
            idempotency_key: "upload-idem".into(),
            to_addrs: "team@example.com".into(),
            subject: "带附件".into(),
            body_text: "正文".into(),
            attachments_json: canonical.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(item.attachments_json, canonical);
    outbox::process_once(&service, item.id).await.unwrap();
    let final_item = store.get_outbox_item(item.id).await.unwrap().unwrap();
    assert_eq!(final_item.status, "accepted");
    assert_eq!(final_item.attachments_json, canonical);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn fixtures_disabled_in_release_and_controlled_by_env() {
    let enabled = super::fixtures_enabled();
    assert_eq!(
        enabled,
        cfg!(debug_assertions) && std::env::var("ZAOOK_MAIL_FIXTURES").as_deref() == Ok("1")
    );
    if !enabled {
        assert!(super::fixture_backend().is_none());
    }
}
