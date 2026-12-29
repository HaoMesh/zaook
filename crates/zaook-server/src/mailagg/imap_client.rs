//! 真实 IMAP 客户端：基于 `async-imap` + `tokio-rustls`，实现 `MailBackend` 契约。
//!
//! 仅做增量邮件头同步与按需 `BODY.PEEK` 正文拉取，事务内不执行网络 I/O。

use std::{
    fmt, io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use async_imap::Client;
use async_trait::async_trait;
use futures_util::{TryStreamExt, pin_mut};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

use crate::error::AppError;

use super::{
    MAX_HEADERS_PER_FOLDER, SYNC_LOOKBACK_DAYS,
    backend::{MailBackend, MailError, MailErrorKind, sanitize_error},
    model::{
        AccountRow, FolderInfo, HeaderInfo, OutgoingMessage, ParsedMessage, SendOutcome, TestResult,
    },
};

const IMAP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum ImapStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for ImapStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut *self {
            ImapStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            ImapStream::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ImapStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut *self {
            ImapStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            ImapStream::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            ImapStream::Plain(s) => Pin::new(s).poll_flush(cx),
            ImapStream::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            ImapStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            ImapStream::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub struct ImapBackend {
    pub secrets: crate::secret::SecretStore,
}

impl ImapBackend {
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

fn tls_error(msg: impl fmt::Display) -> MailError {
    MailError::new(MailErrorKind::Network, sanitize_error(&msg))
}

#[allow(deprecated)] // rustls 0.23 仍提供 ring 默认 provider，避免额外 PQ 依赖
fn tls_connector() -> Result<TlsConnector, MailError> {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(tls_error)?
            .with_root_certificates(Arc::new(roots))
            .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn wrap_tls(stream: TcpStream, host: &str) -> Result<TlsStream<TcpStream>, MailError> {
    let name = ServerName::try_from(host.to_string())
        .map_err(|e| MailError::new(MailErrorKind::Network, format!("invalid TLS host: {e}")))?;
    let connector = tls_connector()?;
    connector.connect(name, stream).await.map_err(tls_error)
}

/// 建立并登录 IMAP 会话；超时与认证错误均脱敏。
async fn session_for(
    account: &AccountRow,
    password: &str,
) -> Result<async_imap::Session<ImapStream>, MailError> {
    if account.imap_host.is_empty() {
        return Err(MailError::new(MailErrorKind::Protocol, "未配置 IMAP 主机"));
    }
    let host = account.imap_host.clone();
    let port = account.imap_port.clamp(1, 65535) as u16;
    let tls_mode = account.imap_tls.as_str();
    let username = account.username.clone();

    let addr = format!("{host}:{port}");
    let tcp = timeout(IMAP_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 连接超时"))?
        .map_err(tls_error)?;
    let _ = tcp.set_nodelay(true);

    let client = match tls_mode {
        "tls" => {
            let tls = timeout(IMAP_TIMEOUT, wrap_tls(tcp, &host))
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP TLS 握手超时"))??;
            let mut client = Client::new(ImapStream::Tls(Box::new(tls)));
            timeout(IMAP_TIMEOUT, client.read_response())
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 服务问候超时"))?
                .map_err(tls_error)?;
            client
        }
        "starttls" => {
            let mut client = Client::new(ImapStream::Plain(tcp));
            timeout(IMAP_TIMEOUT, client.read_response())
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 服务问候超时"))?
                .map_err(tls_error)?;
            timeout(
                IMAP_TIMEOUT,
                client.run_command_and_check_ok("STARTTLS", None),
            )
            .await
            .map_err(|_| MailError::new(MailErrorKind::Network, "STARTTLS 超时"))?
            .map_err(tls_error)?;
            let plain = client.into_inner();
            let ImapStream::Plain(tcp) = plain else {
                return Err(MailError::new(MailErrorKind::Protocol, "STARTTLS 状态异常"));
            };
            let tls = timeout(IMAP_TIMEOUT, wrap_tls(tcp, &host))
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "STARTTLS 握手超时"))??;
            Client::new(ImapStream::Tls(Box::new(tls)))
        }
        _ => {
            let mut client = Client::new(ImapStream::Plain(tcp));
            timeout(IMAP_TIMEOUT, client.read_response())
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 服务问候超时"))?
                .map_err(tls_error)?;
            client
        }
    };

    timeout(IMAP_TIMEOUT, client.login(&username, password))
        .await
        .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 登录超时"))?
        .map_err(|(e, _)| {
            let msg = sanitize_error(&e);
            if msg.to_ascii_lowercase().contains("auth")
                || msg.to_ascii_lowercase().contains("login")
                || msg.to_ascii_lowercase().contains("bad")
            {
                MailError::new(MailErrorKind::Auth, format!("IMAP 认证失败：{msg}"))
            } else {
                MailError::new(MailErrorKind::Network, format!("IMAP 登录失败：{msg}"))
            }
        })
}

fn special_use(name: &str, attrs: &[async_imap::types::NameAttribute<'_>]) -> &'static str {
    use async_imap::types::NameAttribute;
    for attr in attrs {
        match attr {
            NameAttribute::All => return "inbox",
            NameAttribute::Sent => return "sent",
            NameAttribute::Drafts => return "drafts",
            NameAttribute::Trash => return "trash",
            NameAttribute::Archive => return "archive",
            NameAttribute::Junk => return "junk",
            _ => {}
        }
    }
    let lower = name.to_ascii_lowercase();
    if lower == "inbox" {
        "inbox"
    } else if lower.contains("sent") || lower.contains("已发送") {
        "sent"
    } else if lower.contains("draft") || lower.contains("草稿") {
        "drafts"
    } else if lower.contains("trash") || lower.contains("deleted") || lower.contains("已删除") {
        "trash"
    } else if lower.contains("archive") || lower.contains("归档") {
        "archive"
    } else if lower.contains("junk") || lower.contains("spam") {
        "junk"
    } else {
        ""
    }
}

fn flags_string<'a>(flags: impl Iterator<Item = async_imap::types::Flag<'a>>) -> String {
    use async_imap::types::Flag;
    let mut items: Vec<String> = Vec::new();
    for flag in flags {
        let text = match flag {
            Flag::Seen => "\\Seen",
            Flag::Answered => "\\Answered",
            Flag::Flagged => "\\Flagged",
            Flag::Deleted => "\\Deleted",
            Flag::Draft => "\\Draft",
            Flag::Recent => "\\Recent",
            Flag::MayCreate => "\\*",
            Flag::Custom(_) => "custom",
        };
        let text = text.to_string();
        if !items.contains(&text) {
            items.push(text);
        }
    }
    items.join(" ")
}

fn imap_err(e: impl fmt::Display) -> MailError {
    MailError::new(MailErrorKind::Protocol, sanitize_error(&e))
}

#[async_trait]
impl MailBackend for ImapBackend {
    async fn list_folders(&self, account: &AccountRow) -> Result<Vec<FolderInfo>, MailError> {
        let mut session = session_for(account, &self.password(account)?).await?;
        async {
            let names: Vec<async_imap::types::Name> = timeout(IMAP_TIMEOUT, async {
                let stream = session.list(Some(""), Some("*")).await?;
                pin_mut!(stream);
                stream.try_collect().await
            })
            .await
            .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 文件夹列表超时"))??;
            let mut folders = Vec::new();
            for name in names {
                use async_imap::types::NameAttribute;
                if name
                    .attributes()
                    .iter()
                    .any(|attr| matches!(attr, NameAttribute::NoSelect))
                {
                    continue;
                }
                let folder_name = name.name().to_string();
                if folder_name.is_empty() {
                    continue;
                }
                let special = special_use(&folder_name, name.attributes());
                let (uidvalidity, uidnext) = timeout(IMAP_TIMEOUT, session.select(&folder_name))
                    .await
                    .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP SELECT 超时"))?
                    .map(|m| {
                        (
                            m.uid_validity.unwrap_or(0) as i64,
                            m.uid_next.unwrap_or(0) as i64,
                        )
                    })
                    .unwrap_or((0, 0));
                folders.push(FolderInfo {
                    name: folder_name,
                    special_use: special.into(),
                    uidvalidity,
                    uidnext,
                });
            }
            let _ = timeout(IMAP_TIMEOUT, session.logout()).await;
            Ok(folders)
        }
        .await
    }

    async fn sync_headers(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        since_uid: u32,
    ) -> Result<Vec<HeaderInfo>, MailError> {
        let mut session = session_for(account, &self.password(account)?).await?;
        let folder_name = folder.name.clone();
        let start_uid = since_uid.max(1);
        let query = format!("{start_uid}:*");
        let fields = "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])";
        async {
            timeout(IMAP_TIMEOUT, session.select(&folder_name))
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP SELECT 超时"))?
                .map_err(imap_err)?;
            let fetches = timeout(IMAP_TIMEOUT, async {
                let stream = session.uid_fetch(query.as_str(), fields).await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await
            .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 邮件头同步超时"))??;
            let cutoff = now_unix() - SYNC_LOOKBACK_DAYS * 86400;
            let mut headers = Vec::new();
            for fetch in fetches {
                let Some(uid) = fetch.uid else { continue };
                if uid <= since_uid {
                    continue;
                }
                let mut info = match fetch.header() {
                    Some(raw) => super::mime::parse_header_info(raw, uid),
                    None => HeaderInfo {
                        uid,
                        ..Default::default()
                    },
                };
                info.size = fetch.size.unwrap_or(info.size as u32) as i64;
                info.flags = flags_string(fetch.flags());
                if let Some(date) = fetch.internal_date() {
                    info.date_ts = date.timestamp();
                }
                if info.date_ts == 0 {
                    info.date_ts = now_unix();
                }
                if info.date_ts < cutoff {
                    continue;
                }
                if let Some(raw) = fetch.header() {
                    let lower = String::from_utf8_lossy(raw).to_ascii_lowercase();
                    info.has_attachments = lower.contains("content-disposition: attachment")
                        || (lower.contains("multipart/")
                            && !lower.contains("multipart/alternative"));
                }
                headers.push(info);
                if headers.len() >= MAX_HEADERS_PER_FOLDER {
                    break;
                }
            }
            headers.sort_by_key(|h| h.uid);
            headers.truncate(super::SYNC_BATCH_SIZE * 5);
            let _ = timeout(IMAP_TIMEOUT, session.logout()).await;
            Ok(headers)
        }
        .await
    }

    async fn fetch_body(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
    ) -> Result<ParsedMessage, MailError> {
        let mut session = session_for(account, &self.password(account)?).await?;
        let folder_name = folder.name.clone();
        let uid_set = uid.to_string();
        async {
            timeout(IMAP_TIMEOUT, session.select(&folder_name))
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP SELECT 超时"))?
                .map_err(imap_err)?;
            let fetches = timeout(IMAP_TIMEOUT, async {
                let stream = session.uid_fetch(uid_set.as_str(), "(BODY.PEEK[])").await?;
                stream.try_collect::<Vec<_>>().await
            })
            .await
            .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 正文拉取超时"))??;
            let raw = fetches
                .iter()
                .find_map(|f| f.body())
                .ok_or_else(|| MailError::new(MailErrorKind::NotFound, "邮件正文不存在"))?;
            let _ = timeout(IMAP_TIMEOUT, session.logout()).await;
            Ok(super::mime::parse_raw(raw))
        }
        .await
    }

    async fn set_flags(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
        flags: &str,
    ) -> Result<(), MailError> {
        let mut session = session_for(account, &self.password(account)?).await?;
        let folder_name = folder.name.clone();
        let uid_set = uid.to_string();
        let query = match flags {
            "\\Seen" => "+FLAGS.SILENT (\\Seen)".to_string(),
            "" => "-FLAGS.SILENT (\\Seen)".to_string(),
            "\\Flagged" => "+FLAGS.SILENT (\\Flagged)".to_string(),
            other => format!("FLAGS.SILENT ({other})"),
        };
        async {
            timeout(IMAP_TIMEOUT, session.select(&folder_name))
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP SELECT 超时"))?
                .map_err(imap_err)?;
            timeout(IMAP_TIMEOUT, async {
                let stream = session.uid_store(uid_set.as_str(), query.as_str()).await?;
                pin_mut!(stream);
                stream.try_collect::<Vec<_>>().await
            })
            .await
            .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 标记写回超时"))??;
            let _ = timeout(IMAP_TIMEOUT, session.logout()).await;
            Ok(())
        }
        .await
    }

    async fn move_message(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
        target: &str,
    ) -> Result<(), MailError> {
        let mut session = session_for(account, &self.password(account)?).await?;
        let folder_name = folder.name.clone();
        let target = target.to_string();
        let uid_set = uid.to_string();
        async {
            timeout(IMAP_TIMEOUT, session.select(&folder_name))
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP SELECT 超时"))?
                .map_err(imap_err)?;
            let caps = timeout(IMAP_TIMEOUT, session.capabilities())
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP CAPABILITY 超时"))?
                .map_err(imap_err)?;
            if caps.has_str("MOVE") {
                timeout(
                    IMAP_TIMEOUT,
                    session.uid_mv(uid_set.as_str(), target.as_str()),
                )
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP MOVE 超时"))?
                .map_err(imap_err)?;
            } else {
                timeout(
                    IMAP_TIMEOUT,
                    session.uid_copy(uid_set.as_str(), target.as_str()),
                )
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP COPY 超时"))?
                .map_err(imap_err)?;
                timeout(IMAP_TIMEOUT, async {
                    let stream = session
                        .uid_store(uid_set.as_str(), "+FLAGS.SILENT (\\Deleted)")
                        .await?;
                    pin_mut!(stream);
                    stream.try_collect::<Vec<_>>().await
                })
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP 删除标记超时"))??;
                timeout(IMAP_TIMEOUT, async {
                    let stream = session.expunge().await?;
                    pin_mut!(stream);
                    stream.try_collect::<Vec<_>>().await
                })
                .await
                .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP EXPUNGE 超时"))??;
            }
            let _ = timeout(IMAP_TIMEOUT, session.logout()).await;
            Ok(())
        }
        .await
    }

    async fn send(
        &self,
        account: &AccountRow,
        message: &OutgoingMessage,
    ) -> Result<SendOutcome, MailError> {
        let password = self.password(account)?;
        super::smtp_client::send_with_password(account, &password, message).await
    }

    async fn append_sent(&self, account: &AccountRow, raw: &[u8]) -> Result<(), MailError> {
        if account.smtp_host.is_empty() {
            return Ok(());
        }
        let mut session = session_for(account, &self.password(account)?).await?;
        let raw = raw.to_vec();
        async {
            let _ = timeout(IMAP_TIMEOUT, session.select("Sent")).await;
            timeout(
                IMAP_TIMEOUT,
                session.append("Sent", Some("(\\Seen)"), None, &raw),
            )
            .await
            .map_err(|_| MailError::new(MailErrorKind::Network, "IMAP APPEND 超时"))?
            .map_err(imap_err)?;
            let _ = timeout(IMAP_TIMEOUT, session.logout()).await;
            Ok(())
        }
        .await
    }

    async fn test_connection(&self, account: &AccountRow) -> Result<TestResult, MailError> {
        let imap = match session_for(account, &self.password(account)?).await {
            Ok(mut session) => {
                let _ = timeout(IMAP_TIMEOUT, session.logout()).await;
                (true, String::new())
            }
            Err(e) => (false, e.message.clone()),
        };
        let smtp = match super::smtp_client::test_smtp(account, &self.password(account)?).await {
            Ok(()) => (true, String::new()),
            Err(e) => (false, e),
        };
        Ok(TestResult {
            imap_ok: imap.0,
            smtp_ok: smtp.0,
            imap_error: imap.1,
            smtp_error: smtp.1,
        })
    }
}

/// 便捷入口：供 API 层把后端错误转为 `AppError`。
pub fn map_backend_error(err: MailError) -> AppError {
    err.into()
}

pub fn now_unix() -> i64 {
    crate::auth::now_unix()
}
