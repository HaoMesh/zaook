//! 虚拟后端与真实 IMAP/SMTP 后端共享的领域契约。

use async_trait::async_trait;

use crate::error::AppError;

use super::model::{
    AccountRow, FolderInfo, HeaderInfo, OutgoingMessage, ParsedMessage, SendOutcome, TestResult,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailError {
    pub message: String,
    pub kind: MailErrorKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailErrorKind {
    Auth,
    Network,
    Protocol,
    NotFound,
}

impl MailError {
    pub fn new(kind: MailErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MailError {}

impl From<async_imap::error::Error> for MailError {
    fn from(err: async_imap::error::Error) -> Self {
        MailError::new(MailErrorKind::Protocol, sanitize_error(&err))
    }
}

impl From<MailError> for AppError {
    fn from(err: MailError) -> Self {
        AppError::api(
            axum::http::StatusCode::BAD_GATEWAY,
            "mail_backend_error",
            err.message,
        )
    }
}

/// 将底层协议/网络错误脱敏，避免把凭据或主机细节写进日志/界面。
pub fn sanitize_error(err: &impl std::fmt::Display) -> String {
    let text = crate::audit::sanitize_text(&err.to_string());
    text.chars().take(240).collect()
}

#[async_trait]
pub trait MailBackend: Send + Sync {
    /// 列出远程文件夹（含 UIDVALIDITY / UIDNEXT）。
    async fn list_folders(&self, account: &AccountRow) -> Result<Vec<FolderInfo>, MailError>;

    /// 按 UID 游标增量拉取邮件头；UIDVALIDITY 变化时调用方会重置游标。
    async fn sync_headers(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        since_uid: u32,
    ) -> Result<Vec<HeaderInfo>, MailError>;

    /// 按 UID 拉取原始 MIME 并抽取纯文本正文与附件（`BODY.PEEK`）。
    async fn fetch_body(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
    ) -> Result<ParsedMessage, MailError>;

    /// 写回已读/星标标记。
    async fn set_flags(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
        flags: &str,
    ) -> Result<(), MailError>;

    /// 移动/删除邮件到目标文件夹。
    async fn move_message(
        &self,
        account: &AccountRow,
        folder: &FolderInfo,
        uid: u32,
        target: &str,
    ) -> Result<(), MailError>;

    /// 发送纯文本邮件，明确区分 accepted / failed / unknown。
    async fn send(
        &self,
        account: &AccountRow,
        message: &OutgoingMessage,
    ) -> Result<SendOutcome, MailError>;

    /// 尽力写入已发送文件夹，失败不阻断发件流程。
    async fn append_sent(&self, account: &AccountRow, raw: &[u8]) -> Result<(), MailError>;

    /// 测试 IMAP / SMTP 连接，返回脱敏结果。
    async fn test_connection(&self, account: &AccountRow) -> Result<TestResult, MailError>;
}
