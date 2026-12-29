//! 确定性虚拟邮箱后端（仅 dev + `ZAOOK_MAIL_FIXTURES=1` 启用，生产构建拒绝）。
//!
//! 提供 3 个账号、多语言/长线程/带附件/HTML-only 降级/同步失败/空文件夹/草稿/队列样例，
//! 通过 `MailBackend` 与真实实现共享契约。

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;

use crate::auth::now_unix;

use super::{
    UNDO_WINDOW_SEC,
    backend::{MailBackend, MailError, MailErrorKind},
    model::{
        AccountInput, AccountRow, DraftInput, FolderInfo, HeaderInfo, OutgoingMessage,
        ParsedMessage, SendOutcome, TestResult, sanitize_filename,
    },
    store::MailStore,
};

/// 固定基准时间（确定性），避免每次重置后时间漂移导致测试不稳定。
pub const FIXTURE_BASE_TS: i64 = 1_767_084_000; // 2026-01-01 00:00:00 UTC

#[derive(Clone, Debug)]
struct FixtureMessage {
    account_id: i64,
    folder: String,
    uid: u32,
    raw: Vec<u8>,
    flags: String,
}

#[derive(Default)]
pub struct FixtureState {
    messages: BTreeMap<(i64, String, u32), FixtureMessage>,
    sent: Vec<OutgoingMessage>,
}

#[derive(Clone, Default)]
pub struct FixtureBackend {
    state: Arc<Mutex<FixtureState>>,
}

impl FixtureBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FixtureState::default())),
        }
    }

    pub fn reset(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.messages.clear();
        state.sent.clear();
        for msg in fixture_messages() {
            state
                .messages
                .insert((msg.account_id, msg.folder.clone(), msg.uid), msg);
        }
    }

    pub fn sent_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sent
            .len()
    }
}

pub fn fixture_account_inputs() -> Vec<(AccountInput, &'static str)> {
    vec![
        (
            AccountInput {
                name: "工作邮箱".into(),
                email: "alice.work@example.com".into(),
                provider: "qq".into(),
                imap_host: "imap.qq.com".into(),
                imap_port: Some(993),
                imap_tls: "tls".into(),
                smtp_host: "smtp.qq.com".into(),
                smtp_port: Some(465),
                smtp_tls: "tls".into(),
                pop3_host: "pop.qq.com".into(),
                pop3_port: Some(995),
                username: "alice.work@example.com".into(),
                enabled: true,
                sync_interval_sec: Some(60),
                cache_limit_mb: Some(200),
                ..Default::default()
            },
            "工作邮箱（演示数据）",
        ),
        (
            AccountInput {
                name: "个人邮箱".into(),
                email: "alice.personal@gmail.com".into(),
                provider: "gmail".into(),
                imap_host: "imap.gmail.com".into(),
                imap_port: Some(993),
                imap_tls: "tls".into(),
                smtp_host: "smtp.gmail.com".into(),
                smtp_port: Some(465),
                smtp_tls: "tls".into(),
                username: "alice.personal@gmail.com".into(),
                enabled: true,
                sync_interval_sec: Some(60),
                cache_limit_mb: Some(100),
                ..Default::default()
            },
            "个人邮箱（演示数据）",
        ),
        (
            AccountInput {
                name: "同步异常账号".into(),
                email: "broken@163.com".into(),
                provider: "163".into(),
                imap_host: "imap.163.com".into(),
                imap_port: Some(993),
                imap_tls: "tls".into(),
                smtp_host: "smtp.163.com".into(),
                smtp_port: Some(465),
                smtp_tls: "tls".into(),
                username: "broken@163.com".into(),
                enabled: true,
                sync_interval_sec: Some(60),
                ..Default::default()
            },
            "同步失败：授权码已过期，请在账号设置中重新填写（演示数据）",
        ),
    ]
}

fn fixture_folders(account_id: i64) -> Vec<FolderInfo> {
    let mut folders = vec![
        FolderInfo {
            name: "INBOX".into(),
            special_use: "inbox".into(),
            uidvalidity: 1001,
            uidnext: 100,
        },
        FolderInfo {
            name: "Sent".into(),
            special_use: "sent".into(),
            uidvalidity: 1002,
            uidnext: 10,
        },
        FolderInfo {
            name: "Drafts".into(),
            special_use: "drafts".into(),
            uidvalidity: 1003,
            uidnext: 10,
        },
        FolderInfo {
            name: "Trash".into(),
            special_use: "trash".into(),
            uidvalidity: 1004,
            uidnext: 10,
        },
        FolderInfo {
            name: "Archive/2026".into(),
            special_use: "archive".into(),
            uidvalidity: 1005,
            uidnext: 10,
        },
        FolderInfo {
            name: "空文件夹".into(),
            special_use: String::new(),
            uidvalidity: 1006,
            uidnext: 1,
        },
    ];
    if account_id == 2 {
        folders[1].name = "[Gmail]/已发送".into();
        folders.push(FolderInfo {
            name: "待分类".into(),
            special_use: String::new(),
            uidvalidity: 1007,
            uidnext: 1,
        });
    }
    if account_id == 3 {
        folders = vec![FolderInfo {
            name: "INBOX".into(),
            special_use: "inbox".into(),
            uidvalidity: 2001,
            uidnext: 1,
        }];
    }
    folders
}

/// 构造确定性 RFC822 邮件（纯文本或 HTML-only，可带附件）。
fn mime_message(
    from: &str,
    to: &str,
    subject: &str,
    plain: Option<&str>,
    html: Option<&str>,
    attachment: Option<(&str, &str, &[u8])>,
) -> Vec<u8> {
    let mut raw = format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: Thu, 01 Jan 2026 00:00:00 +0000\r\n\
         Message-ID: <fixture-{}-{}-{}-@zaook.local>\r\nMIME-Version: 1.0\r\n",
        subject.len(),
        from.len(),
        to.len()
    )
    .into_bytes();
    if let Some((filename, mime, data)) = attachment {
        let boundary = "zaook-fixture-boundary";
        raw.extend_from_slice(
            format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n").as_bytes(),
        );
        raw.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        raw.extend_from_slice(b"Content-Type: text/plain; charset=utf-8\r\n\r\n");
        raw.extend_from_slice(plain.unwrap_or("请查收附件。").as_bytes());
        raw.extend_from_slice(b"\r\n");
        raw.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        raw.extend_from_slice(
            format!(
                "Content-Type: {mime}; name=\"{}\"\r\nContent-Disposition: attachment; filename=\"{}\"\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\n",
                sanitize_filename(filename),
                sanitize_filename(filename)
            )
            .as_bytes(),
        );
        raw.extend_from_slice(
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, data).as_bytes(),
        );
        raw.extend_from_slice(b"\r\n");
        if let Some(html) = html {
            raw.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            raw.extend_from_slice(b"Content-Type: text/html; charset=utf-8\r\n\r\n");
            raw.extend_from_slice(html.as_bytes());
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    } else if let Some(html) = html {
        raw.extend_from_slice(b"Content-Type: text/html; charset=utf-8\r\n\r\n");
        raw.extend_from_slice(html.as_bytes());
    } else {
        raw.extend_from_slice(b"Content-Type: text/plain; charset=utf-8\r\n\r\n");
        raw.extend_from_slice(plain.unwrap_or_default().as_bytes());
    }
    raw
}

fn fixture_messages() -> Vec<FixtureMessage> {
    let mut out = Vec::new();
    let mut push = |account_id: i64,
                    folder: &str,
                    uid: u32,
                    subject: &str,
                    from: &str,
                    plain: Option<&str>,
                    html: Option<&str>,
                    attachment: Option<(&str, &str, &[u8])>,
                    flags: &str| {
        let to = if account_id == 1 {
            "alice.work@example.com"
        } else {
            "alice.personal@gmail.com"
        };
        let raw = mime_message(from, to, subject, plain, html, attachment);
        out.push(FixtureMessage {
            account_id,
            folder: folder.into(),
            uid,
            raw,
            flags: flags.into(),
        });
    };
    let cover_attachment = b"%PDF-1.4\nzaook demo budget\n";

    // 账号 1：12 封长线程
    for i in 0..12u32 {
        let flags = if i == 3 || i == 7 { "" } else { "\\Seen" };
        let flagged = if i == 0 { "\\Seen \\Flagged" } else { flags };
        let subject = if i == 0 {
            "Q4 产品路线图讨论".to_string()
        } else {
            format!("Re: Q4 产品路线图讨论（第 {i} 轮）")
        };
        let body = format!(
            "第 {i} 封讨论：请确认本周里程碑与交付范围。\n上下文：我们在上一轮确定了本地优先缓存、纯文本读信与 10 秒撤销窗口。\n本轮重点：同步游标与 UIDVALIDITY 边界处理。"
        );
        push(
            1,
            "INBOX",
            10 + i,
            &subject,
            "team@example.com",
            Some(&body),
            None,
            None,
            flagged,
        );
    }
    // 中文 + 附件
    push(
        1,
        "INBOX",
        30,
        "2026 季度预算表（含附件）",
        "财务处 <finance@example.com>",
        Some("你好，附件为季度预算摘要。\n请于本周五前反馈。"),
        None,
        Some(("季度预算.pdf", "application/pdf", cover_attachment)),
        "",
    );
    // 英文
    push(
        1,
        "INBOX",
        31,
        "Release notes v0.1.2",
        "release@example.org",
        Some("Plain text release notes.\n- Mail aggregator foundation\n- AES-256-GCM secret store"),
        None,
        None,
        "\\Seen",
    );
    // 日文
    push(
        1,
        "INBOX",
        32,
        "日本語のテストメール",
        "jp@example.jp",
        Some("こんにちは。これは日本語のプレーンテキストメールです。"),
        None,
        None,
        "",
    );
    // HTML-only 降级纯文本（含恶意脚本与远程图片，必须不渲染）
    push(
        1,
        "INBOX",
        33,
        "安全通知（HTML-only 降级）",
        "security@example.com",
        None,
        Some(concat!(
            "<html><body><script>alert('xss')</script><h1>安全提醒</h1>",
            "<p>请勿点击陌生链接：<a href=\"https://phish.example\">立即验证</a></p>",
            "<img src=\"https://tracker.example/pixel.gif\">",
            "</body></html>"
        )),
        None,
        "",
    );
    // 超长主题
    let long_subject = "长主题压力测试：".repeat(24);
    push(
        1,
        "INBOX",
        34,
        &long_subject,
        "ops@example.com",
        Some("用于验证列表与读信面板对超长主题的换行/截断表现。"),
        None,
        None,
        "\\Seen",
    );
    // 已发送样例
    push(
        1,
        "Sent",
        1,
        "Re: 会议纪要",
        "alice.work@example.com",
        Some("已收到，下午三点同步。"),
        None,
        None,
        "\\Seen",
    );

    // 账号 2：多语言与附件
    push(
        2,
        "INBOX",
        50,
        "Weekly Digest — 中文与 English 混合",
        "digest@example.net",
        Some("本周摘要 / Weekly digest:\n1. 聚合邮箱上线\n2. 纯文本优先"),
        None,
        None,
        "",
    );
    push(
        2,
        "INBOX",
        51,
        "프로젝트 업데이트 (한국어)",
        "kr@example.kr",
        Some("안녕하세요. 한국어 평문 메일입니다."),
        None,
        None,
        "\\Seen",
    );
    push(
        2,
        "INBOX",
        52,
        "Photo archive",
        "photos@example.net",
        Some("See attached notes.txt"),
        None,
        Some(("notes.txt", "text/plain", b"fixture attachment body")),
        "",
    );
    out
}

pub(crate) fn seeded_account_row(input: &AccountInput, id: i64, error: &str) -> AccountRow {
    AccountRow {
        id,
        name: input.name.clone(),
        email: input.email.clone(),
        provider: input.provider.clone(),
        imap_host: input.imap_host.clone(),
        imap_port: input.imap_port.unwrap_or(993) as i64,
        imap_tls: input.imap_tls.clone(),
        smtp_host: input.smtp_host.clone(),
        smtp_port: input.smtp_port.unwrap_or(465) as i64,
        smtp_tls: input.smtp_tls.clone(),
        pop3_host: input.pop3_host.clone(),
        pop3_port: input.pop3_port.unwrap_or(995) as i64,
        username: input.username.clone(),
        password_enc: String::new(),
        enabled: true,
        sync_interval_sec: input.sync_interval_sec.unwrap_or(60),
        cache_limit_mb: input.cache_limit_mb.unwrap_or(200),
        last_sync_at: if error.is_empty() {
            Some(FIXTURE_BASE_TS)
        } else {
            None
        },
        last_error: error.into(),
        created_at: FIXTURE_BASE_TS,
        updated_at: FIXTURE_BASE_TS,
    }
}

/// 将确定性虚拟数据注入 SQLite，供 UI / REST 在无真实授权码时完整演练。
pub async fn seed_fixtures(
    store: &MailStore,
    backend: &FixtureBackend,
) -> Result<(), crate::error::AppError> {
    store.clear_mailagg_tables().await?;
    backend.reset();
    let now = now_unix();
    let inputs = fixture_account_inputs();
    for (idx, (input, error)) in inputs.iter().enumerate() {
        let id = (idx + 1) as i64;
        let row = seeded_account_row(input, id, error);
        store
            .db
            .with_conn(move |conn| {
                conn.execute(
                    "INSERT INTO mail_accounts
                     (id, name, email, provider, imap_host, imap_port, imap_tls,
                      smtp_host, smtp_port, smtp_tls, pop3_host, pop3_port,
                      username, password_enc, enabled, sync_interval_sec, cache_limit_mb,
                      last_sync_at, last_error, created_at, updated_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
                    rusqlite::params![
                        row.id, row.name, row.email, row.provider, row.imap_host, row.imap_port,
                        row.imap_tls, row.smtp_host, row.smtp_port, row.smtp_tls, row.pop3_host,
                        row.pop3_port, row.username, row.password_enc, row.enabled as i64,
                        row.sync_interval_sec, row.cache_limit_mb, row.last_sync_at, row.last_error,
                        row.created_at, row.updated_at
                    ],
                )?;
                Ok(())
            })
            .await?;
        for folder in fixture_folders(id) {
            let fid = store.upsert_folder(id, &folder, 0, 0).await?;
            let messages: Vec<FixtureMessage> = backend
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .messages
                .values()
                .filter(|m| m.account_id == id && m.folder == folder.name)
                .cloned()
                .collect();
            for msg in messages {
                let parsed = super::mime::parse_raw(&msg.raw);
                let info = super::mime::parse_header_info(&msg.raw, msg.uid);
                let body_text = parsed.body_text.clone();
                let snippet = super::mime::snippet(&body_text, 180);
                let mid = store
                    .upsert_header(
                        id,
                        fid,
                        &HeaderInfo {
                            uid: msg.uid,
                            message_id: info.message_id,
                            subject: info.subject,
                            from_addr: info.from_addr,
                            to_addrs: info.to_addrs,
                            cc_addrs: info.cc_addrs,
                            date_ts: FIXTURE_BASE_TS + msg.uid as i64 * 3600,
                            size: msg.raw.len() as i64,
                            snippet,
                            flags: msg.flags.clone(),
                            has_attachments: !parsed.attachments.is_empty(),
                            headers_json: info.headers_json,
                        },
                    )
                    .await?;
                store
                    .set_message_body_cache(mid, id, &body_text, &parsed.attachments)
                    .await?;
            }
            store.update_folder_counts(fid).await?;
        }
    }

    // 草稿样例
    let drafts = vec![
        DraftInput {
            account_id: 1,
            in_reply_to: "<thread@example.com>".into(),
            to_addrs: "team@example.com".into(),
            cc_addrs: "finance@example.com".into(),
            bcc_addrs: String::new(),
            subject: "Re: Q4 产品路线图讨论".into(),
            body_text: "我同意先完成纯文本读信，再考虑富文本。\n（草稿自动保存示例）".into(),
            attachments_json: "[]".into(),
        },
        DraftInput {
            account_id: 2,
            to_addrs: "friend@example.net".into(),
            subject: "周末计划".into(),
            body_text: "周六一起爬山吗？".into(),
            ..Default::default()
        },
    ];
    for draft in drafts {
        store.create_draft(&draft).await?;
    }

    // 发送队列样例：撤销窗口内、已接受、失败、unknown
    let samples = [
        (
            "fixture-queued-undo",
            "queued",
            0,
            now + UNDO_WINDOW_SEC,
            "团队同步",
            "team@example.com",
            "10 秒撤销窗口内示例",
        ),
        (
            "fixture-accepted",
            "accepted",
            1,
            now - 3600,
            "已发送通知",
            "ops@example.com",
            "已投递示例",
        ),
        (
            "fixture-failed",
            "failed",
            2,
            now - 7200,
            "被拒邮件",
            "reject@example.com",
            "SMTP 拒绝（550）：邮箱不存在",
        ),
        (
            "fixture-unknown",
            "unknown",
            1,
            now - 10800,
            "不确定投递",
            "unknown@example.com",
            "SMTP 连接中断（未自动重发）",
        ),
    ];
    for (key, status, attempts, scheduled_at, subject, to, body) in samples {
        let draft = store
            .create_draft(&DraftInput {
                account_id: 1,
                to_addrs: to.into(),
                subject: subject.into(),
                body_text: body.into(),
                ..Default::default()
            })
            .await?;
        let item = store
            .create_outbox(Some(draft.id), 1, key, scheduled_at, "[]")
            .await?;
        let sent_at = if status == "accepted" {
            Some(scheduled_at)
        } else {
            None
        };
        let error = if status == "failed" || status == "unknown" {
            body
        } else {
            ""
        };
        store
            .update_outbox(item.id, status, attempts, error, sent_at)
            .await?;
    }
    Ok(())
}

#[async_trait]
impl MailBackend for FixtureBackend {
    async fn list_folders(&self, account: &AccountRow) -> Result<Vec<FolderInfo>, MailError> {
        Ok(fixture_folders(account.id))
    }

    async fn sync_headers(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        since_uid: u32,
    ) -> Result<Vec<HeaderInfo>, MailError> {
        if account.id == 3 {
            return Err(MailError::new(
                MailErrorKind::Auth,
                "同步失败：授权码已过期，请重新配置（演示数据）",
            ));
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut headers: Vec<HeaderInfo> = state
            .messages
            .values()
            .filter(|m| m.account_id == account.id && m.folder == folder.name && m.uid > since_uid)
            .map(|m| {
                let mut info = super::mime::parse_header_info(&m.raw, m.uid);
                let parsed = super::mime::parse_raw(&m.raw);
                info.date_ts = FIXTURE_BASE_TS + m.uid as i64 * 3600;
                info.flags = m.flags.clone();
                info.has_attachments = !parsed.attachments.is_empty();
                info.snippet = super::mime::snippet(&parsed.body_text, 180);
                info
            })
            .collect();
        headers.sort_by_key(|h| h.uid);
        Ok(headers)
    }

    async fn fetch_body(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
    ) -> Result<ParsedMessage, MailError> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let msg = state
            .messages
            .get(&(account.id, folder.name.clone(), uid))
            .ok_or_else(|| MailError::new(MailErrorKind::NotFound, "虚拟邮件不存在"))?;
        Ok(super::mime::parse_raw(&msg.raw))
    }

    async fn set_flags(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
        flags: &str,
    ) -> Result<(), MailError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (account.id, folder.name.clone(), uid);
        let msg = state
            .messages
            .get_mut(&key)
            .ok_or_else(|| MailError::new(MailErrorKind::NotFound, "虚拟邮件不存在"))?;
        msg.flags = flags.to_string();
        Ok(())
    }

    async fn move_message(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
        target: &str,
    ) -> Result<(), MailError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (account.id, folder.name.clone(), uid);
        let mut msg = state
            .messages
            .remove(&key)
            .ok_or_else(|| MailError::new(MailErrorKind::NotFound, "虚拟邮件不存在"))?;
        msg.folder = target.to_string();
        let new_uid = msg.uid;
        state
            .messages
            .insert((account.id, target.to_string(), new_uid), msg);
        Ok(())
    }

    async fn send(
        &self,
        account: &AccountRow,
        message: &OutgoingMessage,
    ) -> Result<SendOutcome, MailError> {
        if account.id == 3 || message.to_addrs.contains("unknown@example.com") {
            return Ok(SendOutcome::Unknown(
                "虚拟 SMTP 连接中断（未自动重发）".into(),
            ));
        }
        if message.to_addrs.contains("reject@example.com") {
            return Ok(SendOutcome::Failed(
                "虚拟 SMTP 拒绝（550）：收件人不存在".into(),
            ));
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sent.push(message.clone());
        Ok(SendOutcome::Accepted)
    }

    async fn append_sent(&self, _account: &AccountRow, raw: &[u8]) -> Result<(), MailError> {
        let text = String::from_utf8_lossy(raw);
        if text.is_empty() {
            return Err(MailError::new(MailErrorKind::Protocol, "空邮件"));
        }
        Ok(())
    }

    async fn test_connection(&self, account: &AccountRow) -> Result<TestResult, MailError> {
        Ok(TestResult {
            imap_ok: account.id != 3,
            smtp_ok: account.id != 3,
            imap_error: if account.id == 3 {
                "授权码已过期（演示数据）".into()
            } else {
                String::new()
            },
            smtp_error: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_dataset_covers_required_edge_cases() {
        let msgs = fixture_messages();
        assert_eq!(fixture_account_inputs().len(), 3);
        assert!(
            msgs.iter()
                .any(|m| m.folder == "INBOX" && m.uid >= 10 && m.uid < 22)
        );
        assert!(
            msgs.iter()
                .any(|m| m.raw.windows(16).any(|w| w == "季度预算.pdf".as_bytes()))
        );
        assert!(
            msgs.iter()
                .any(|m| m.raw.windows(7).any(|w| w == b"<script"))
        );
        assert!(msgs.iter().any(|m| {
            m.raw
                .windows(9)
                .any(|w| w == b"\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e")
        }));
        assert!(fixture_folders(1).iter().any(|f| f.name == "空文件夹"));
    }

    #[tokio::test]
    async fn fixture_backend_contract_smoke() {
        let backend = FixtureBackend::new();
        backend.reset();
        let (input, _) = fixture_account_inputs().remove(0);
        let account = seeded_account_row(&input, 1, "");
        let folders = backend.list_folders(&account).await.unwrap();
        assert!(!folders.is_empty());
        let inbox = folders.iter().find(|f| f.special_use == "inbox").unwrap();
        let headers = backend.sync_headers(&account, inbox, 0).await.unwrap();
        assert!(headers.len() >= 10);
        let html_only = headers
            .iter()
            .find(|h| h.subject.contains("HTML-only"))
            .unwrap();
        let parsed = backend
            .fetch_body(&account, inbox, html_only.uid)
            .await
            .unwrap();
        assert!(parsed.body_text.contains("安全提醒"));
        assert!(!parsed.body_text.contains("alert"));
        let outcome = backend
            .send(
                &account,
                &OutgoingMessage {
                    to_addrs: "team@example.com".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome, SendOutcome::Accepted);
        assert_eq!(backend.sent_count(), 1);
    }
}
