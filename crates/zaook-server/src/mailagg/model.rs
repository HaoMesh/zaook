//! 聚合邮箱领域模型、DTO 与输入校验。

use serde::{Deserialize, Serialize};

use crate::error::AppError;
use axum::http::StatusCode;

use super::{
    DEFAULT_CACHE_LIMIT_MB, DEFAULT_SYNC_INTERVAL_SEC, MAX_CACHE_LIMIT_MB, UNDO_WINDOW_SEC,
};

pub fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

pub fn not_found(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::NOT_FOUND, code, message)
}

pub fn forbidden(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::forbidden(code, message.into())
}

// ---------------------------------------------------------------------------
// 服务商预设
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub imap_host: &'static str,
    pub imap_port: u16,
    pub imap_tls: &'static str,
    pub smtp_host: &'static str,
    pub smtp_port: u16,
    pub smtp_tls: &'static str,
    pub pop3_host: &'static str,
    pub pop3_port: u16,
    pub note: &'static str,
}

// ---------------------------------------------------------------------------
// 账号
// ---------------------------------------------------------------------------

/// 数据库行形态；`password_enc` 与 `password` 永远不进入 API 响应。
#[derive(Clone, Debug)]
pub struct AccountRow {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub provider: String,
    pub imap_host: String,
    pub imap_port: i64,
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: i64,
    pub smtp_tls: String,
    pub pop3_host: String,
    pub pop3_port: i64,
    pub username: String,
    pub password_enc: String,
    pub enabled: bool,
    pub sync_interval_sec: i64,
    pub cache_limit_mb: i64,
    pub last_sync_at: Option<i64>,
    pub last_error: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl AccountRow {
    pub fn has_password(&self) -> bool {
        !self.password_enc.is_empty()
    }

    pub fn to_dto(&self) -> Account {
        Account {
            id: self.id,
            name: self.name.clone(),
            email: self.email.clone(),
            provider: self.provider.clone(),
            imap_host: self.imap_host.clone(),
            imap_port: self.imap_port,
            imap_tls: self.imap_tls.clone(),
            smtp_host: self.smtp_host.clone(),
            smtp_port: self.smtp_port,
            smtp_tls: self.smtp_tls.clone(),
            pop3_host: self.pop3_host.clone(),
            pop3_port: self.pop3_port,
            username: self.username.clone(),
            has_password: self.has_password(),
            enabled: self.enabled,
            sync_interval_sec: self.sync_interval_sec,
            cache_limit_mb: self.cache_limit_mb,
            last_sync_at: self.last_sync_at,
            last_error: self.last_error.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub provider: String,
    pub imap_host: String,
    pub imap_port: i64,
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: i64,
    pub smtp_tls: String,
    pub pop3_host: String,
    pub pop3_port: i64,
    pub username: String,
    pub has_password: bool,
    pub enabled: bool,
    pub sync_interval_sec: i64,
    pub cache_limit_mb: i64,
    pub last_sync_at: Option<i64>,
    pub last_error: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AccountInput {
    pub name: String,
    pub email: String,
    pub provider: String,
    pub imap_host: String,
    pub imap_port: Option<u16>,
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: Option<u16>,
    pub smtp_tls: String,
    pub pop3_host: String,
    pub pop3_port: Option<u16>,
    pub username: String,
    pub password: String,
    pub enabled: bool,
    pub sync_interval_sec: Option<i64>,
    pub cache_limit_mb: Option<i64>,
}

impl AccountInput {
    /// 规范化并校验账号输入；密码留空在编辑时保留原密文。
    pub fn validate(&mut self) -> Result<(), AppError> {
        self.name = self.name.trim().to_string();
        self.email = self.email.trim().to_string();
        self.provider = self.provider.trim().to_string();
        self.imap_host = self.imap_host.trim().to_string();
        self.smtp_host = self.smtp_host.trim().to_string();
        self.pop3_host = self.pop3_host.trim().to_string();
        self.username = self.username.trim().to_string();
        self.imap_tls = normalize_tls(&self.imap_tls)?;
        self.smtp_tls = normalize_tls(&self.smtp_tls)?;

        if self.name.is_empty() || self.name.chars().count() > 64 {
            return Err(invalid("mail_invalid_name", "账号名称需为 1-64 个字符"));
        }
        if !valid_email(&self.email) {
            return Err(invalid("mail_invalid_email", "邮箱地址格式不正确"));
        }
        if self.imap_host.is_empty() && self.smtp_host.is_empty() {
            return Err(invalid(
                "mail_invalid_host",
                "至少配置一个 IMAP 或 SMTP 主机",
            ));
        }
        if !self.imap_host.is_empty() && !valid_host(&self.imap_host) {
            return Err(invalid("mail_invalid_host", "IMAP 主机格式不正确"));
        }
        if !self.smtp_host.is_empty() && !valid_host(&self.smtp_host) {
            return Err(invalid("mail_invalid_host", "SMTP 主机格式不正确"));
        }
        if !self.pop3_host.is_empty() && !valid_host(&self.pop3_host) {
            return Err(invalid("mail_invalid_host", "POP3 主机格式不正确"));
        }
        if self.username.is_empty() || self.username.len() > 254 {
            return Err(invalid("mail_invalid_username", "登录用户名不能为空"));
        }
        if !self.password.is_empty()
            && (self.password.len() > 512 || self.password.chars().any(char::is_control))
        {
            return Err(invalid("mail_invalid_password", "凭据长度或字符不合法"));
        }
        if let Some(sec) = self.sync_interval_sec
            && !(30..=86400).contains(&sec)
        {
            return Err(invalid("mail_invalid_interval", "同步间隔需为 30-86400 秒"));
        }
        if let Some(mb) = self.cache_limit_mb
            && !(10..=MAX_CACHE_LIMIT_MB).contains(&mb)
        {
            return Err(invalid("mail_invalid_cache_limit", "缓存上限超出允许范围"));
        }
        for port in [self.imap_port, self.smtp_port, self.pop3_port] {
            if let Some(p) = port
                && p == 0
            {
                return Err(invalid("mail_invalid_port", "端口号需在 1-65535 之间"));
            }
        }
        Ok(())
    }
}

pub fn normalize_tls(value: &str) -> Result<String, AppError> {
    let v = value.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "tls" => Ok("tls".into()),
        "starttls" => Ok("starttls".into()),
        "none" => Ok("none".into()),
        _ => Err(invalid(
            "mail_invalid_tls",
            "TLS 模式仅支持 tls / starttls / none",
        )),
    }
}

pub fn valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !local.contains(char::is_whitespace)
        && valid_host(domain)
}

pub fn valid_host(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    let host = value.trim_end_matches('.');
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// 清洗附件文件名，阻断路径穿越与控制字符。
pub fn sanitize_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("attachment");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.');
    if cleaned.is_empty() {
        "attachment".to_string()
    } else {
        cleaned.chars().take(160).collect()
    }
}

/// 将逗号/分号分隔的地址列表拆成规范字符串。
pub fn parse_addr_list(raw: &str) -> Vec<String> {
    raw.split([',', ';'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

pub fn validate_addr_list(raw: &str) -> Result<String, AppError> {
    let parts = parse_addr_list(raw);
    if parts.len() > 50 {
        return Err(invalid(
            "mail_too_many_recipients",
            "收件人数量不能超过 50 个",
        ));
    }
    for part in &parts {
        let addr = extract_addr(part);
        if !valid_email(&addr) {
            return Err(invalid("mail_invalid_recipient", "收件人地址格式不正确"));
        }
    }
    Ok(parts.join(", "))
}

fn extract_addr(raw: &str) -> String {
    if let Some(start) = raw.find('<')
        && let Some(end) = raw[start..].find('>')
    {
        return raw[start + 1..start + end].trim().to_string();
    }
    raw.trim().to_string()
}

// ---------------------------------------------------------------------------
// 文件夹 / 邮件 / 附件
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub special_use: String,
    pub uidvalidity: i64,
    pub uidnext: i64,
    pub unread: i64,
    pub total: i64,
    pub last_synced_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachmentMeta {
    pub id: i64,
    pub message_id: i64,
    pub filename: String,
    pub mime: String,
    pub size: i64,
    pub cid: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageItem {
    pub id: i64,
    pub account_id: i64,
    pub folder_id: i64,
    pub folder_name: String,
    pub uid: i64,
    pub message_id: String,
    pub subject: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub date_ts: i64,
    pub size: i64,
    pub snippet: String,
    pub flags: String,
    pub has_attachments: bool,
    pub body_state: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageDetail {
    #[serde(flatten)]
    pub item: MessageItem,
    pub body_text: String,
    pub attachments: Vec<AttachmentMeta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct MessageQuery {
    pub account_id: Option<i64>,
    pub folder_id: Option<i64>,
    pub unread: Option<bool>,
    pub search: Option<String>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

impl MessageQuery {
    pub fn normalized(&self) -> (i64, i64) {
        let page = self.page.unwrap_or(1).clamp(1, 10_000);
        let size = self.page_size.unwrap_or(30).clamp(1, 100);
        (page, size)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct FlagsInput {
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachmentRef {
    pub token: String,
    pub filename: String,
    pub mime: String,
    pub size: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UploadItem {
    pub filename: String,
    #[serde(default)]
    pub mime: String,
    pub data_base64: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UploadsInput {
    pub files: Vec<UploadItem>,
}

/// 解析并校验草稿/队列中的附件引用列表（最多 10 个附件）。
pub fn parse_attachment_refs(raw: &str) -> Result<Vec<AttachmentRef>, AppError> {
    if raw.trim().is_empty() || raw.trim() == "[]" {
        return Ok(Vec::new());
    }
    let refs: Vec<AttachmentRef> = serde_json::from_str(raw)
        .map_err(|_| invalid("mail_invalid_attachments", "附件列表格式不正确"))?;
    if refs.len() > 10 {
        return Err(invalid(
            "mail_too_many_attachments",
            "单封邮件最多 10 个附件",
        ));
    }
    for r in &refs {
        if r.token.is_empty() || r.token.len() > 128 {
            return Err(invalid("mail_invalid_attachments", "附件引用无效"));
        }
    }
    Ok(refs)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct DraftInput {
    pub account_id: i64,
    pub in_reply_to: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub bcc_addrs: String,
    pub subject: String,
    pub body_text: String,
    pub attachments_json: String,
}

impl DraftInput {
    pub fn validate(&self) -> Result<(), AppError> {
        if self.account_id <= 0 {
            return Err(invalid("mail_invalid_account", "请选择发件账号"));
        }
        validate_addr_list(&self.to_addrs)?;
        if !self.cc_addrs.trim().is_empty() {
            validate_addr_list(&self.cc_addrs)?;
        }
        if !self.bcc_addrs.trim().is_empty() {
            validate_addr_list(&self.bcc_addrs)?;
        }
        if self.subject.chars().count() > 512 {
            return Err(invalid("mail_invalid_subject", "主题过长"));
        }
        if self.body_text.len() > 2 * 1024 * 1024 {
            return Err(invalid("mail_invalid_body", "正文超过 2 MiB 上限"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Draft {
    pub id: i64,
    pub account_id: i64,
    pub in_reply_to: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub bcc_addrs: String,
    pub subject: String,
    pub body_text: String,
    pub body_html: String,
    pub attachments_json: String,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutboxItem {
    pub id: i64,
    pub draft_id: Option<i64>,
    pub account_id: i64,
    pub account_name: String,
    pub idempotency_key: String,
    #[serde(default)]
    pub attachments_json: String,
    pub status: String,
    pub attempts: i64,
    pub scheduled_at: i64,
    pub can_cancel: bool,
    pub last_error: String,
    pub sent_at: Option<i64>,
    pub created_at: i64,
    pub to_addrs: String,
    pub subject: String,
    pub body_text: String,
    pub undo_window_sec: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SendInput {
    pub account_id: i64,
    pub draft_id: Option<i64>,
    pub idempotency_key: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub bcc_addrs: String,
    pub subject: String,
    pub body_text: String,
    pub attachments_json: String,
    pub undo_window_sec: Option<i64>,
}

impl SendInput {
    pub fn validate(&self) -> Result<(), AppError> {
        DraftInput {
            account_id: self.account_id,
            in_reply_to: String::new(),
            to_addrs: self.to_addrs.clone(),
            cc_addrs: self.cc_addrs.clone(),
            bcc_addrs: self.bcc_addrs.clone(),
            subject: self.subject.clone(),
            body_text: self.body_text.clone(),
            attachments_json: self.attachments_json.clone(),
        }
        .validate()?;
        if parse_addr_list(&self.to_addrs).is_empty() {
            return Err(invalid("mail_invalid_recipient", "请填写收件人"));
        }
        if self.idempotency_key.len() > 128 {
            return Err(invalid("mail_invalid_idempotency", "幂等键过长"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestResult {
    pub imap_ok: bool,
    pub smtp_ok: bool,
    pub imap_error: String,
    pub smtp_error: String,
}

// ---------------------------------------------------------------------------
// MailBackend 契约用中性结构
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct FolderInfo {
    pub name: String,
    pub special_use: String,
    pub uidvalidity: i64,
    pub uidnext: i64,
}

#[derive(Clone, Debug, Default)]
pub struct HeaderInfo {
    pub uid: u32,
    pub message_id: String,
    pub subject: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub date_ts: i64,
    pub size: i64,
    pub snippet: String,
    pub flags: String,
    pub has_attachments: bool,
    pub headers_json: String,
}

#[derive(Clone, Debug)]
pub struct ParsedAttachment {
    pub filename: String,
    pub mime: String,
    pub size: i64,
    pub cid: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct ParsedMessage {
    pub body_text: String,
    pub attachments: Vec<ParsedAttachment>,
}

#[derive(Clone, Debug, Default)]
pub struct OutgoingMessage {
    pub from: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub bcc_addrs: String,
    pub subject: String,
    pub body_text: String,
    pub attachments: Vec<ParsedAttachment>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Accepted,
    Failed(String),
    Unknown(String),
}

pub fn default_sync_interval() -> i64 {
    DEFAULT_SYNC_INTERVAL_SEC
}

pub fn default_cache_limit() -> i64 {
    DEFAULT_CACHE_LIMIT_MB
}

pub fn default_undo_window() -> i64 {
    UNDO_WINDOW_SEC
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_input_validates_hosts_tls_and_limits() {
        let mut input = AccountInput {
            name: " 工作 ".into(),
            email: "alice@example.com".into(),
            provider: "qq".into(),
            imap_host: " imap.qq.com ".into(),
            imap_tls: "TLS".into(),
            smtp_host: "smtp.qq.com".into(),
            smtp_tls: "starttls".into(),
            username: "alice@example.com".into(),
            enabled: true,
            ..Default::default()
        };
        input.validate().unwrap();
        assert_eq!(input.name, "工作");
        assert_eq!(input.imap_host, "imap.qq.com");
        assert_eq!(input.imap_tls, "tls");
        assert_eq!(input.smtp_tls, "starttls");
        assert_eq!(input.sync_interval_sec, None);

        input.imap_host = "file:///etc/passwd".into();
        assert!(input.validate().is_err());
        input.imap_host = "imap.qq.com".into();
        input.imap_tls = "ssl".into();
        assert!(input.validate().is_err());
        input.imap_tls = "tls".into();
        input.email = "bad@".into();
        assert!(input.validate().is_err());
        input.email = "alice@example.com".into();
        input.sync_interval_sec = Some(5);
        assert!(input.validate().is_err());
        input.sync_interval_sec = Some(60);
        input.cache_limit_mb = Some(MAX_CACHE_LIMIT_MB + 1);
        assert!(input.validate().is_err());
    }

    #[test]
    fn sanitize_filename_blocks_traversal_and_control_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("C:\\docs\\report.pdf"), "report.pdf");
        assert_eq!(sanitize_filename(".."), "attachment");
        assert_eq!(sanitize_filename("a\0b:c.txt"), "abc.txt");
        assert_eq!(sanitize_filename("..hidden"), "hidden");
    }

    #[test]
    fn addr_list_validation_and_extraction() {
        assert_eq!(
            parse_addr_list("a@x.com, \"Bob\" <b@y.com>; c@z.com").len(),
            3
        );
        assert!(validate_addr_list("a@x.com, Bob <b@y.com>").is_ok());
        assert!(validate_addr_list("a@x.com, not-an-email").is_err());
    }
}
