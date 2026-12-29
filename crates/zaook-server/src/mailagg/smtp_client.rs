//! 真实 SMTP 发件：基于 `lettre`（rustls），仅纯文本正文 + 附件，明确区分 accepted / failed / unknown。

use std::time::Duration;

use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
};
use tokio::time::timeout;

use super::{
    backend::{MailBackend, MailError, MailErrorKind, sanitize_error},
    model::{AccountRow, OutgoingMessage, SendOutcome},
};

const SMTP_TIMEOUT: Duration = Duration::from_secs(20);

fn parse_mailbox(raw: &str) -> Result<Mailbox, MailError> {
    raw.parse::<Mailbox>().map_err(|e| {
        MailError::new(
            MailErrorKind::Protocol,
            format!("收件人地址格式错误：{}", sanitize_error(&e)),
        )
    })
}

fn parse_mailboxes(raw: &str) -> Result<Vec<Mailbox>, MailError> {
    super::model::parse_addr_list(raw)
        .iter()
        .map(|s| parse_mailbox(s))
        .collect()
}

/// 构建纯文本 MIME 邮件（附件以 base64 编码，不生成 HTML 部分）。
pub fn build_message(msg: &OutgoingMessage) -> Result<Message, MailError> {
    let from = if msg.from.trim().is_empty() {
        parse_mailbox(
            msg.to_addrs
                .split(',')
                .next()
                .unwrap_or("unknown@localhost"),
        )
    } else {
        parse_mailbox(msg.from.trim())
    }?;
    let mut builder = Message::builder().from(from);
    for to in parse_mailboxes(&msg.to_addrs)? {
        builder = builder.to(to);
    }
    for cc in parse_mailboxes(&msg.cc_addrs)? {
        builder = builder.cc(cc);
    }
    for bcc in parse_mailboxes(&msg.bcc_addrs)? {
        builder = builder.bcc(bcc);
    }
    builder = builder.subject(if msg.subject.trim().is_empty() {
        "(无主题)".to_string()
    } else {
        msg.subject.clone()
    });
    if !msg.idempotency_key.is_empty() {
        builder = builder.message_id(Some(format!("<{}@zaook.local>", msg.idempotency_key)));
    }

    let plain = SinglePart::plain(msg.body_text.clone());
    let body = if msg.attachments.is_empty() {
        MultiPart::alternative().singlepart(plain)
    } else {
        let mut mixed = MultiPart::mixed().multipart(MultiPart::alternative().singlepart(plain));
        for att in &msg.attachments {
            let mime = att
                .mime
                .parse::<ContentType>()
                .unwrap_or_else(|_| ContentType::parse("application/octet-stream").unwrap());
            mixed = mixed.singlepart(
                Attachment::new(super::model::sanitize_filename(&att.filename))
                    .body(att.data.clone(), mime),
            );
        }
        mixed
    };
    builder.multipart(body).map_err(|e| {
        MailError::new(
            MailErrorKind::Protocol,
            format!("构造邮件失败：{}", sanitize_error(&e)),
        )
    })
}

fn transport_for(
    account: &AccountRow,
    password: &str,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, MailError> {
    if account.smtp_host.is_empty() {
        return Err(MailError::new(MailErrorKind::Protocol, "未配置 SMTP 主机"));
    }
    let tls_params = || -> Result<TlsParameters, MailError> {
        TlsParameters::builder(account.smtp_host.clone())
            .build()
            .map_err(|e| MailError::new(MailErrorKind::Network, sanitize_error(&e)))
    };
    let tls = match account.smtp_tls.as_str() {
        "tls" => Tls::Wrapper(tls_params()?),
        "starttls" => Tls::Required(tls_params()?),
        _ => Tls::None,
    };
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&account.smtp_host)
        .port(account.smtp_port.clamp(1, 65535) as u16)
        .timeout(Some(SMTP_TIMEOUT))
        .tls(tls);
    if !password.is_empty() {
        builder = builder.credentials(Credentials::new(
            account.username.clone(),
            password.to_string(),
        ));
    }
    Ok(builder.build::<Tokio1Executor>())
}

fn classify_error(err: lettre::transport::smtp::Error) -> SendOutcome {
    let detail = sanitize_error(&err);
    if err.status().is_some() || err.is_permanent() || err.is_transient() {
        let code = err.status().map(|c| c.to_string()).unwrap_or_default();
        SendOutcome::Failed(format!("SMTP 拒绝（{code}）：{detail}"))
    } else {
        SendOutcome::Unknown(format!("SMTP 连接中断或超时（未自动重发）：{detail}"))
    }
}

pub async fn test_smtp(account: &AccountRow, password: &str) -> Result<(), String> {
    let transport = transport_for(account, password).map_err(|e| e.message)?;
    let result = timeout(SMTP_TIMEOUT, transport.test_connection()).await;
    match result {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err("SMTP 连接测试失败".into()),
        Ok(Err(e)) => Err(sanitize_error(&e)),
        Err(_) => Err("SMTP 连接超时".into()),
    }
}

pub async fn send_with_password(
    account: &AccountRow,
    password: &str,
    msg: &OutgoingMessage,
) -> Result<SendOutcome, MailError> {
    let mail = build_message(msg)?;
    let transport = transport_for(account, password)?;
    match timeout(SMTP_TIMEOUT, transport.send(mail)).await {
        Ok(Ok(_)) => Ok(SendOutcome::Accepted),
        Ok(Err(e)) => Ok(classify_error(e)),
        Err(_) => Ok(SendOutcome::Unknown("SMTP 发送超时（未自动重发）".into())),
    }
}

pub struct SmtpBackend {
    pub secrets: crate::secret::SecretStore,
}

impl SmtpBackend {
    fn password(&self, account: &AccountRow) -> Result<String, MailError> {
        if account.password_enc.is_empty() {
            return Err(MailError::new(
                MailErrorKind::Auth,
                "尚未保存邮箱凭据，请在账号设置中填写授权码",
            ));
        }
        self.secrets
            .decrypt(&account.password_enc)
            .map_err(|e| MailError::new(MailErrorKind::Auth, sanitize_error(&e)))
    }
}

#[async_trait::async_trait]
impl MailBackend for SmtpBackend {
    async fn list_folders(
        &self,
        _account: &AccountRow,
    ) -> Result<Vec<super::model::FolderInfo>, MailError> {
        Err(MailError::new(
            MailErrorKind::Protocol,
            "SMTP 后端不支持文件夹同步，请配置 IMAP",
        ))
    }

    async fn sync_headers(
        &self,
        _account: &AccountRow,
        _folder: &super::model::FolderInfo,
        _since_uid: u32,
    ) -> Result<Vec<super::model::HeaderInfo>, MailError> {
        Err(MailError::new(
            MailErrorKind::Protocol,
            "SMTP 后端不支持收信，请配置 IMAP",
        ))
    }

    async fn fetch_body(
        &self,
        _account: &AccountRow,
        _folder: &super::model::FolderInfo,
        _uid: u32,
    ) -> Result<super::model::ParsedMessage, MailError> {
        Err(MailError::new(
            MailErrorKind::Protocol,
            "SMTP 后端不支持读信，请配置 IMAP",
        ))
    }

    async fn set_flags(
        &self,
        _account: &AccountRow,
        _folder: &super::model::FolderInfo,
        _uid: u32,
        _flags: &str,
    ) -> Result<(), MailError> {
        Ok(())
    }

    async fn move_message(
        &self,
        _account: &AccountRow,
        _folder: &super::model::FolderInfo,
        _uid: u32,
        _target: &str,
    ) -> Result<(), MailError> {
        Ok(())
    }

    async fn send(
        &self,
        account: &AccountRow,
        message: &OutgoingMessage,
    ) -> Result<SendOutcome, MailError> {
        let password = self.password(account)?;
        send_with_password(account, &password, message).await
    }

    async fn append_sent(&self, _account: &AccountRow, _raw: &[u8]) -> Result<(), MailError> {
        Ok(())
    }

    async fn test_connection(
        &self,
        account: &AccountRow,
    ) -> Result<super::model::TestResult, MailError> {
        let password = self.password(account)?;
        let smtp = match test_smtp(account, &password).await {
            Ok(()) => (true, String::new()),
            Err(e) => (false, e),
        };
        Ok(super::model::TestResult {
            imap_ok: false,
            smtp_ok: smtp.0,
            imap_error: "未配置 IMAP".into(),
            smtp_error: smtp.1,
        })
    }
}

/// 统一后端：同时支持 IMAP 与 SMTP；接口层持有 `Arc<dyn MailBackend>`。
pub struct RealBackend {
    pub imap: super::imap_client::ImapBackend,
    pub smtp: SmtpBackend,
}

impl RealBackend {
    pub fn new(secrets: crate::secret::SecretStore) -> Self {
        Self {
            imap: super::imap_client::ImapBackend {
                secrets: secrets.clone(),
            },
            smtp: SmtpBackend { secrets },
        }
    }
}

#[async_trait::async_trait]
impl MailBackend for RealBackend {
    async fn list_folders(
        &self,
        account: &AccountRow,
    ) -> Result<Vec<super::model::FolderInfo>, MailError> {
        self.imap.list_folders(account).await
    }

    async fn sync_headers(
        &self,
        account: &AccountRow,
        folder: &super::model::FolderInfo,
        since_uid: u32,
    ) -> Result<Vec<super::model::HeaderInfo>, MailError> {
        self.imap.sync_headers(account, folder, since_uid).await
    }

    async fn fetch_body(
        &self,
        account: &AccountRow,
        folder: &super::model::FolderInfo,
        uid: u32,
    ) -> Result<super::model::ParsedMessage, MailError> {
        self.imap.fetch_body(account, folder, uid).await
    }

    async fn set_flags(
        &self,
        account: &AccountRow,
        folder: &super::model::FolderInfo,
        uid: u32,
        flags: &str,
    ) -> Result<(), MailError> {
        self.imap.set_flags(account, folder, uid, flags).await
    }

    async fn move_message(
        &self,
        account: &AccountRow,
        folder: &super::model::FolderInfo,
        uid: u32,
        target: &str,
    ) -> Result<(), MailError> {
        self.imap.move_message(account, folder, uid, target).await
    }

    async fn send(
        &self,
        account: &AccountRow,
        message: &OutgoingMessage,
    ) -> Result<SendOutcome, MailError> {
        self.smtp.send(account, message).await
    }

    async fn append_sent(&self, account: &AccountRow, raw: &[u8]) -> Result<(), MailError> {
        self.imap.append_sent(account, raw).await
    }

    async fn test_connection(
        &self,
        account: &AccountRow,
    ) -> Result<super::model::TestResult, MailError> {
        let password = self.smtp.password(account)?;
        let imap = if account.imap_host.is_empty() {
            (false, "未配置 IMAP".to_string())
        } else {
            match super::imap_client::ImapBackend::test_connection(&self.imap, account).await {
                Ok(r) => (r.imap_ok, r.imap_error),
                Err(e) => (false, e.message),
            }
        };
        let smtp = if account.smtp_host.is_empty() {
            (false, "未配置 SMTP".to_string())
        } else {
            match test_smtp(account, &password).await {
                Ok(()) => (true, String::new()),
                Err(e) => (false, e),
            }
        };
        Ok(super::model::TestResult {
            imap_ok: imap.0,
            smtp_ok: smtp.0,
            imap_error: imap.1,
            smtp_error: smtp.1,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_plain_text_mime_with_attachment() {
        let msg = OutgoingMessage {
            from: "alice@example.com".into(),
            to_addrs: "Bob <bob@example.com>, carol@example.com".into(),
            subject: "中文主题".into(),
            body_text: "纯文本正文，不含 HTML。".into(),
            attachments: vec![super::super::model::ParsedAttachment {
                filename: "notes.txt".into(),
                mime: "text/plain".into(),
                size: 4,
                cid: String::new(),
                data: b"test".to_vec(),
            }],
            ..Default::default()
        };
        let mail = build_message(&msg).unwrap();
        let raw = mail.formatted();
        let text = String::from_utf8(raw.clone()).unwrap();
        assert!(text.contains("notes.txt"));
        assert!(!text.contains("text/html"));
        let parsed = super::super::mime::parse_raw(&raw);
        assert!(parsed.body_text.contains("纯文本正文"));
        assert_eq!(parsed.body_text.trim(), "纯文本正文，不含 HTML。");
        assert_eq!(parsed.attachments.len(), 1);
    }
}
