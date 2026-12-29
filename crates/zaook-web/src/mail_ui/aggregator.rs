//! 聚合邮箱前端：账号 + 文件夹树、邮件列表与搜索、纯文本读信、写信/草稿/发送队列。

use std::{rc::Rc, time::Duration};

use nsh_base::theme;
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::icons::Icon;
use crate::ui::{
    ModalFrame, Tone, button_danger, button_primary_state, button_secondary,
    button_secondary_state, field_group, filter_chip, icon_button, inline_alert, modal_frame,
    password_field, status_badge, text_field,
};
use crate::ui_layout::{
    SECTION_GAP, action_group, chip_group, empty_state, error_state, loading_state, toolbar,
};

const API: &str = "/api/v1/mail";

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProviderPreset {
    pub id: String,
    pub label: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: String,
    pub pop3_host: String,
    pub pop3_port: u16,
    pub note: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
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
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub special_use: String,
    pub unread: i64,
    pub total: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MessageItem {
    pub id: i64,
    pub account_id: i64,
    pub folder_id: i64,
    pub folder_name: String,
    pub uid: i64,
    pub subject: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub date_ts: i64,
    pub snippet: String,
    pub flags: String,
    pub has_attachments: bool,
    pub body_state: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Attachment {
    pub id: i64,
    pub filename: String,
    pub mime: String,
    pub size: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MessageDetail {
    #[serde(flatten)]
    pub item: MessageItem,
    pub body_text: String,
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Draft {
    pub id: i64,
    pub account_id: i64,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub subject: String,
    pub body_text: String,
    pub attachments_json: String,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct AttachmentRef {
    pub token: String,
    pub filename: String,
    pub mime: String,
    pub size: i64,
}

#[derive(Deserialize)]
struct UploadsData {
    items: Vec<AttachmentRef>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OutboxItem {
    pub id: i64,
    pub account_id: i64,
    pub account_name: String,
    #[serde(default)]
    pub attachments_json: String,
    pub status: String,
    pub attempts: i64,
    pub can_cancel: bool,
    pub last_error: String,
    pub to_addrs: String,
    pub subject: String,
    pub undo_window_sec: i64,
}

#[derive(Deserialize)]
struct ProvidersData {
    items: Vec<ProviderPreset>,
    #[serde(default)]
    fixtures: bool,
}

#[derive(Deserialize)]
struct AccountsData {
    items: Vec<Account>,
    #[serde(default)]
    fixtures: bool,
}

#[derive(Deserialize)]
struct FoldersData {
    items: Vec<Folder>,
}

#[derive(Deserialize)]
struct PagedData {
    items: Vec<MessageItem>,
    #[serde(default)]
    total: i64,
}

#[derive(Deserialize)]
struct DraftsData {
    items: Vec<Draft>,
}

#[derive(Deserialize)]
struct OutboxData {
    items: Vec<OutboxItem>,
}

#[derive(Deserialize)]
struct TestResult {
    #[serde(default)]
    imap_ok: bool,
    #[serde(default)]
    smtp_ok: bool,
    #[serde(default)]
    imap_error: String,
    #[serde(default)]
    smtp_error: String,
}

type Message = Signal<Option<SharedString>>;

fn read_only() -> bool {
    crate::auth_signals()
        .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
}

fn t(key: &str) -> String {
    nsh_core::t!(key)
}

#[derive(Clone, PartialEq)]
pub enum AggDialog {
    Account(AccountEditor),
    Compose(ComposeEditor),
    Drafts,
    Outbox,
    DeleteAccount(i64, String),
}

#[derive(Clone, Copy, PartialEq)]
pub struct AccountEditor {
    pub id: Option<i64>,
    pub name: Signal<String>,
    pub email: Signal<String>,
    pub provider: Signal<String>,
    pub username: Signal<String>,
    pub password: Signal<String>,
    pub imap_host: Signal<String>,
    pub imap_port: Signal<String>,
    pub smtp_host: Signal<String>,
    pub smtp_port: Signal<String>,
    pub pop3_host: Signal<String>,
    pub tls: Signal<String>,
    pub sync_interval: Signal<String>,
    pub error: Message,
}

impl AccountEditor {
    fn new(item: Option<&Account>, providers: &[ProviderPreset]) -> Self {
        let (
            id,
            name,
            email,
            provider,
            username,
            imap_host,
            imap_port,
            smtp_host,
            smtp_port,
            pop3_host,
            tls,
            sync_interval,
        ) = if let Some(a) = item {
            (
                Some(a.id),
                a.name.clone(),
                a.email.clone(),
                a.provider.clone(),
                a.username.clone(),
                a.imap_host.clone(),
                a.imap_port.to_string(),
                a.smtp_host.clone(),
                a.smtp_port.to_string(),
                a.pop3_host.clone(),
                a.imap_tls.clone(),
                a.sync_interval_sec.to_string(),
            )
        } else {
            let p = providers.first().cloned().unwrap_or_default();
            (
                None,
                String::new(),
                String::new(),
                p.id,
                String::new(),
                p.imap_host,
                p.imap_port.to_string(),
                p.smtp_host,
                p.smtp_port.to_string(),
                p.pop3_host,
                p.imap_tls,
                "60".into(),
            )
        };
        Self {
            id,
            name: signal(name),
            email: signal(email),
            provider: signal(provider),
            username: signal(username),
            password: signal(String::new()),
            imap_host: signal(imap_host),
            imap_port: signal(imap_port),
            smtp_host: signal(smtp_host),
            smtp_port: signal(smtp_port),
            pop3_host: signal(pop3_host),
            tls: signal(tls),
            sync_interval: signal(sync_interval),
            error: signal(None),
        }
    }

    fn apply_provider(&self, id: &str, providers: &[ProviderPreset]) {
        self.provider.set(id.to_string());
        if let Some(preset) = providers.iter().find(|p| p.id == id) {
            self.imap_host.set(preset.imap_host.clone());
            self.imap_port.set(preset.imap_port.to_string());
            self.smtp_host.set(preset.smtp_host.clone());
            self.smtp_port.set(preset.smtp_port.to_string());
            self.pop3_host.set(preset.pop3_host.clone());
            self.tls.set(preset.imap_tls.clone());
        }
    }

    fn payload(&self) -> Result<Value, String> {
        let name = self.name.get().trim().to_string();
        let email = self.email.get().trim().to_string();
        let username = self.username.get().trim().to_string();
        let imap_host = self.imap_host.get().trim().to_string();
        let smtp_host = self.smtp_host.get().trim().to_string();
        if name.is_empty() || !email.contains('@') || (imap_host.is_empty() && smtp_host.is_empty())
        {
            return Err(t("mailagg_ui.invalid_account"));
        }
        let imap_port = self.imap_port.get().trim().parse::<u16>().unwrap_or(993);
        let smtp_port = self.smtp_port.get().trim().parse::<u16>().unwrap_or(465);
        let sync_interval = self
            .sync_interval
            .get()
            .trim()
            .parse::<i64>()
            .unwrap_or(60)
            .clamp(30, 86400);
        Ok(json!({
            "name": name,
            "email": email,
            "provider": self.provider.get(),
            "username": if username.is_empty() { email.clone() } else { username },
            "password": self.password.get(),
            "imap_host": imap_host,
            "imap_port": imap_port,
            "smtp_host": smtp_host,
            "smtp_port": smtp_port,
            "pop3_host": self.pop3_host.get().trim(),
            "imap_tls": self.tls.get(),
            "smtp_tls": if self.smtp_port.get().trim() == "587" {
                "starttls".to_string()
            } else {
                self.tls.get()
            },
            "enabled": true,
            "sync_interval_sec": sync_interval,
        }))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct ComposeEditor {
    pub account_id: Signal<i64>,
    pub draft_id: Signal<Option<i64>>,
    pub to_addrs: Signal<String>,
    pub cc_addrs: Signal<String>,
    pub subject: Signal<String>,
    pub body_text: Signal<String>,
    pub attachments: Signal<Vec<AttachmentRef>>,
    pub autosave_gen: Signal<u64>,
    pub error: Message,
}

impl ComposeEditor {
    fn new(account_id: i64, draft: Option<&Draft>, reply_to: Option<&MessageItem>) -> Self {
        let (draft_id, to, cc, subject, body) = if let Some(d) = draft {
            (
                Some(d.id),
                d.to_addrs.clone(),
                d.cc_addrs.clone(),
                d.subject.clone(),
                d.body_text.clone(),
            )
        } else if let Some(msg) = reply_to {
            (
                None,
                msg.from_addr.clone(),
                String::new(),
                if msg.subject.starts_with("Re:") {
                    msg.subject.clone()
                } else {
                    format!("Re: {}", msg.subject)
                },
                String::new(),
            )
        } else {
            (
                None,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            )
        };
        let attachments = draft
            .and_then(|d| serde_json::from_str::<Vec<AttachmentRef>>(&d.attachments_json).ok())
            .unwrap_or_default();
        Self {
            account_id: signal(account_id),
            draft_id: signal(draft_id),
            to_addrs: signal(to),
            cc_addrs: signal(cc),
            subject: signal(subject),
            body_text: signal(body),
            attachments: signal(attachments),
            autosave_gen: signal(0),
            error: signal(None),
        }
    }

    fn schedule_autosave(&self, state: AggState) {
        let generation = self.autosave_gen.get_untracked().wrapping_add(1);
        self.autosave_gen.set(generation);
        let ed = *self;
        set_timeout(Duration::from_secs(2), move || {
            if ed.autosave_gen.get_untracked() == generation {
                state.save_draft_inner(ed, true);
            }
        });
    }

    fn edit(&self, state: AggState, apply: impl FnOnce(&ComposeEditor)) {
        apply(self);
        self.schedule_autosave(state);
    }

    fn cancel_autosave(&self) {
        self.autosave_gen
            .set(self.autosave_gen.get_untracked().wrapping_add(1));
    }

    fn attachments_json(&self) -> String {
        serde_json::to_string(&self.attachments.get_untracked()).unwrap_or_else(|_| "[]".into())
    }

    fn payload(&self) -> Result<Value, String> {
        let to = self.to_addrs.get().trim().to_string();
        if !to.contains('@') {
            return Err(t("mailagg_ui.invalid_recipient"));
        }
        Ok(json!({
            "account_id": self.account_id.get(),
            "draft_id": self.draft_id.get(),
            "to_addrs": to,
            "cc_addrs": self.cc_addrs.get().trim(),
            "subject": self.subject.get(),
            "body_text": self.body_text.get(),
            "attachments_json": self.attachments_json()
        }))
    }
}

#[derive(Clone, Copy)]
pub struct AggState {
    pub accounts: Signal<Vec<Account>>,
    pub folders: Signal<Vec<Folder>>,
    pub providers: Signal<Vec<ProviderPreset>>,
    pub messages: Signal<Vec<MessageItem>>,
    pub drafts: Signal<Vec<Draft>>,
    pub outbox: Signal<Vec<OutboxItem>>,
    pub account_id: Signal<i64>,
    pub folder_id: Signal<i64>,
    pub search: Signal<String>,
    pub unread_only: Signal<bool>,
    pub page: Signal<i64>,
    pub total: Signal<i64>,
    pub selected: Signal<Option<MessageDetail>>,
    pub fixtures: Signal<bool>,
    pub loading: Signal<bool>,
    pub busy: Signal<bool>,
    pub error: Message,
    pub notice: Message,
    pub dialog: Signal<Option<AggDialog>>,
}

impl AggState {
    pub fn new() -> Self {
        Self {
            accounts: signal(Vec::new()),
            folders: signal(Vec::new()),
            providers: signal(Vec::new()),
            messages: signal(Vec::new()),
            drafts: signal(Vec::new()),
            outbox: signal(Vec::new()),
            account_id: signal(0),
            folder_id: signal(0),
            search: signal(String::new()),
            unread_only: signal(false),
            page: signal(1),
            total: signal(0),
            selected: signal(None),
            fixtures: signal(false),
            loading: signal(false),
            busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
        }
    }

    pub fn load(self) {
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            let providers: Result<ProvidersData, String> =
                crate::api_get_authed(&format!("{API}/providers")).await;
            let accounts: Result<AccountsData, String> =
                crate::api_get_authed(&format!("{API}/accounts")).await;
            let fixtures = accounts
                .as_ref()
                .ok()
                .map(|d| d.fixtures)
                .or_else(|| providers.as_ref().ok().map(|d| d.fixtures))
                .unwrap_or(false);
            self.fixtures.set(fixtures);
            if let Ok(data) = providers {
                self.providers.set(data.items);
            } else if let Err(e) = providers {
                self.error.set(Some(e.into()));
            }
            if let Ok(data) = accounts {
                let items = data.items;
                let current = self.account_id.get_untracked();
                if current == 0 || !items.iter().any(|a| a.id == current) {
                    self.account_id
                        .set(items.first().map(|a| a.id).unwrap_or(0));
                    self.folder_id.set(0);
                }
                self.accounts.set(items);
            } else if let Err(e) = accounts {
                self.error.set(Some(e.into()));
            }
            self.load_secondary().await;
            self.loading.set(false);
        });
    }

    async fn load_secondary(self) {
        let account_id = self.account_id.get_untracked();
        let folder_id = self.folder_id.get_untracked();
        let search = self.search.get_untracked();
        let unread = self.unread_only.get_untracked();
        let page = self.page.get_untracked();
        let mut query = format!("page={page}&page_size=30");
        if account_id > 0 {
            query.push_str(&format!("&account_id={account_id}"));
        }
        if folder_id > 0 {
            query.push_str(&format!("&folder_id={folder_id}"));
        }
        if unread {
            query.push_str("&unread=true");
        }
        if !search.trim().is_empty() {
            query.push_str(&format!("&search={}", url_encode(search.trim())));
        }
        let folders: Result<FoldersData, String> =
            crate::api_get_authed(&format!("{API}/folders?account_id={account_id}")).await;
        let messages: Result<PagedData, String> =
            crate::api_get_authed(&format!("{API}/messages?{query}")).await;
        let drafts: Result<DraftsData, String> =
            crate::api_get_authed(&format!("{API}/drafts")).await;
        let outbox: Result<OutboxData, String> =
            crate::api_get_authed(&format!("{API}/outbox")).await;
        if let Ok(data) = folders {
            self.folders.set(data.items);
        }
        if let Ok(data) = messages {
            self.total.set(data.total);
            self.messages.set(data.items);
        } else if let Err(e) = messages {
            self.error.set(Some(e.into()));
        }
        if let Ok(data) = drafts {
            self.drafts.set(data.items);
        }
        if let Ok(data) = outbox {
            self.outbox.set(data.items);
        }
    }

    fn select_account(self, id: i64) {
        self.account_id.set(id);
        self.folder_id.set(0);
        self.page.set(1);
        self.selected.set(None);
        self.refresh();
    }

    fn select_folder(self, id: i64) {
        self.folder_id.set(id);
        self.page.set(1);
        self.selected.set(None);
        self.refresh();
    }

    fn refresh(self) {
        // 二次刷新只更新 busy 态，避免与初始 load() 争用 loading 导致列表卡在加载中。
        self.busy.set(true);
        spawn(async move {
            self.load_secondary().await;
            self.busy.set(false);
        });
    }

    fn open_message(self, id: i64) {
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<MessageDetail>(&format!("{API}/messages/{id}")).await {
                Ok(detail) => {
                    let was_unread = !detail.item.flags.contains("\\Seen");
                    self.selected.set(Some(detail));
                    if was_unread {
                        let _ = crate::api_post_ok_authed(
                            &format!("{API}/messages/{id}/flags"),
                            &json!({"seen": true}),
                        )
                        .await;
                        self.refresh();
                    }
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn set_flags(self, id: i64, seen: Option<bool>, flagged: Option<bool>) {
        if read_only() {
            return;
        }
        spawn(async move {
            match crate::api_post_ok_authed(
                &format!("{API}/messages/{id}/flags"),
                &json!({"seen": seen, "flagged": flagged}),
            )
            .await
            {
                Ok(()) => {
                    self.notice
                        .set(Some(SharedString::from(t("mailagg_ui.mark_read_done"))));
                    if let Some(mut detail) = self.selected.get_untracked()
                        && detail.item.id == id
                    {
                        if let Some(seen) = seen {
                            if seen {
                                detail.item.flags = "\\Seen".into();
                            } else {
                                detail.item.flags.clear();
                            }
                        }
                        if let Some(flagged) = flagged {
                            if flagged && !detail.item.flags.contains("\\Flagged") {
                                detail.item.flags.push_str(" \\Flagged");
                            } else if !flagged {
                                detail.item.flags = detail
                                    .item
                                    .flags
                                    .split_whitespace()
                                    .filter(|f| *f != "\\Flagged")
                                    .collect::<Vec<_>>()
                                    .join(" ");
                            }
                        }
                        self.selected.set(Some(detail));
                    }
                    self.refresh();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn delete_message(self, id: i64) {
        if read_only() {
            return;
        }
        spawn(async move {
            match crate::api_delete_ok_authed(&format!("{API}/messages/{id}")).await {
                Ok(()) => {
                    self.selected.set(None);
                    self.notice
                        .set(Some(SharedString::from(t("mailagg_ui.delete_done"))));
                    self.refresh();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn sync(self, id: i64) {
        if read_only() {
            return;
        }
        self.busy.set(true);
        spawn(async move {
            let result =
                crate::api_post_ok_authed(&format!("{API}/accounts/{id}/sync"), &json!({})).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.notice
                        .set(Some(SharedString::from(t("mailagg_ui.sync_ok"))));
                    self.error.set(None);
                    self.refresh();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn test_connection(self, id: i64) {
        spawn(async move {
            match crate::api_post_authed::<TestResult>(
                &format!("{API}/accounts/{id}/test"),
                &json!({}),
            )
            .await
            {
                Ok(r) => {
                    let msg = format!(
                        "{}: {} / {}: {}",
                        t("mailagg_ui.imap_ok"),
                        if r.imap_ok { "OK" } else { &r.imap_error },
                        t("mailagg_ui.smtp_ok"),
                        if r.smtp_ok { "OK" } else { &r.smtp_error }
                    );
                    self.notice.set(Some(SharedString::from(msg)));
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn submit_account(self, ed: AccountEditor) {
        if read_only() {
            return;
        }
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        spawn(async move {
            let result = match ed.id {
                Some(id) => {
                    crate::api_put_authed::<Value>(&format!("{API}/accounts/{id}"), &body).await
                }
                None => crate::api_post_authed::<Value>(&format!("{API}/accounts"), &body).await,
            };
            self.busy.set(false);
            match result {
                Ok(_) => {
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(if ed.id.is_some() {
                        t("mailagg_ui.account_updated")
                    } else {
                        t("mailagg_ui.account_created")
                    })));
                    self.load();
                }
                Err(e) => ed.error.set(Some(e.into())),
            }
        });
    }

    fn delete_account(self, id: i64) {
        if read_only() {
            return;
        }
        self.busy.set(true);
        spawn(async move {
            let result = crate::api_delete_ok_authed(&format!("{API}/accounts/{id}")).await;
            self.busy.set(false);
            self.dialog.set(None);
            match result {
                Ok(()) => {
                    self.account_id.set(0);
                    self.selected.set(None);
                    self.notice
                        .set(Some(SharedString::from(t("mailagg_ui.account_deleted"))));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn save_draft(self, ed: ComposeEditor) {
        ed.cancel_autosave();
        self.save_draft_inner(ed, false);
    }

    fn save_draft_inner(self, ed: ComposeEditor, quiet: bool) {
        if read_only() {
            return;
        }
        // 尚未填写收件人或主题时仅缓存正文，不强制报错打断输入。
        if quiet
            && ed.to_addrs.get_untracked().trim().is_empty()
            && ed.body_text.get_untracked().trim().is_empty()
        {
            return;
        }
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                if !quiet {
                    ed.error.set(Some(e.into()));
                }
                return;
            }
        };
        spawn(async move {
            let result = match ed.draft_id.get_untracked() {
                Some(id) => {
                    crate::api_put_authed::<Value>(&format!("{API}/drafts/{id}"), &body).await
                }
                None => crate::api_post_authed::<Value>(&format!("{API}/drafts"), &body).await,
            };
            match result {
                Ok(v) => {
                    if let Some(id) = v
                        .get("data")
                        .and_then(|d| d.get("id"))
                        .and_then(|i| i.as_i64())
                    {
                        ed.draft_id.set(Some(id));
                    }
                    if !quiet {
                        self.notice
                            .set(Some(SharedString::from(t("mailagg_ui.draft_saved"))));
                    }
                    self.refresh();
                }
                Err(e) => ed.error.set(Some(
                    format!("{}{}", t("mailagg_ui.error_prefix"), e).into(),
                )),
            }
        });
    }

    /// 选择本地文件并以 base64 JSON 上传，返回附件引用写入写信器状态。
    fn upload_attachments(self, ed: ComposeEditor) {
        if read_only() {
            return;
        }
        spawn(async move {
            let picked = match super::attachment_picker::pick_attachments().await {
                Ok(files) => files,
                Err(e) => {
                    ed.error.set(Some(
                        format!("{}{}", t("mailagg_ui.attachment_upload_failed"), e).into(),
                    ));
                    return;
                }
            };
            if picked.is_empty() {
                return;
            }
            let files: Vec<Value> = picked
                .iter()
                .map(|f| {
                    json!({
                        "filename": f.filename,
                        "mime": if f.mime.is_empty() { "application/octet-stream" } else { &f.mime },
                        "data_base64": super::attachment_picker::base64_encode(&f.bytes),
                    })
                })
                .collect();
            match crate::api_post_authed::<UploadsData>(
                &format!("{API}/uploads"),
                &json!({"files": files}),
            )
            .await
            {
                Ok(data) => {
                    let mut items = ed.attachments.get_untracked();
                    items.extend(data.items);
                    items.truncate(10);
                    ed.attachments.set(items);
                    ed.schedule_autosave(self);
                }
                Err(e) => ed.error.set(Some(
                    format!("{}{}", t("mailagg_ui.attachment_upload_failed"), e).into(),
                )),
            }
        });
    }

    fn send(self, ed: ComposeEditor) {
        if read_only() {
            return;
        }
        ed.cancel_autosave();
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        spawn(async move {
            let result = crate::api_post_authed::<Value>(&format!("{API}/send"), &body).await;
            self.busy.set(false);
            match result {
                Ok(_) => {
                    self.dialog.set(None);
                    self.notice
                        .set(Some(SharedString::from(t("mailagg_ui.sent_ok"))));
                    self.refresh();
                }
                Err(e) => ed.error.set(Some(e.into())),
            }
        });
    }

    fn cancel_outbox(self, id: i64) {
        spawn(async move {
            match crate::api_post_ok_authed(&format!("{API}/outbox/{id}/cancel"), &json!({})).await
            {
                Ok(()) => {
                    self.notice
                        .set(Some(SharedString::from(t("mailagg_ui.canceled"))));
                    self.refresh();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn retry_outbox(self, id: i64) {
        spawn(async move {
            match crate::api_post_ok_authed(&format!("{API}/outbox/{id}/retry"), &json!({})).await {
                Ok(()) => self.refresh(),
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn reset_demo(self) {
        if !self.fixtures.get_untracked() || read_only() {
            return;
        }
        spawn(async move {
            match crate::api_post_ok_authed(&format!("{API}/fixtures/reset"), &json!({})).await {
                Ok(()) => {
                    self.selected.set(None);
                    self.account_id.set(0);
                    self.folder_id.set(0);
                    self.page.set(1);
                    self.notice
                        .set(Some(SharedString::from(t("mailagg_ui.demo_reset_done"))));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }
}

fn url_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn input(
    placeholder: &str,
    value: Signal<String>,
    on_change: impl Fn(String) + 'static,
) -> nsh_base::Input {
    text_field(placeholder.to_string(), value, on_change)
}

fn label(caption: String) -> View {
    view().child(
        text(SharedString::from(caption))
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
    )
}

fn unread_dot(unread: i64) -> impl IntoElement {
    status_badge(unread.to_string(), move || {
        if unread > 0 {
            Tone::Warning
        } else {
            Tone::Info
        }
    })
}

fn alerts(error: Message, notice: Message) -> impl IntoElement {
    dynamic(move || {
        if let Some(e) = error.get() {
            Some(error_state(e))
        } else {
            notice.get().map(|msg| inline_alert(msg, || Tone::Success))
        }
    })
}

pub fn aggregator_view(state: AggState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            dynamic(move || {
                action_group()
                    .child(status_badge(t("mailagg_ui.tab_aggregated"), || Tone::Info))
                    .child(dynamic(move || {
                        state
                            .fixtures
                            .get()
                            .then(|| status_badge(t("mailagg_ui.demo_badge"), || Tone::Warning))
                    }))
            }),
            action_group()
                .child(icon_button(
                    Icon::Refresh,
                    nsh_core::t!("common.refresh"),
                    || false,
                    move || state.loading.get() || state.busy.get(),
                    move || state.load(),
                ))
                .child(button_secondary_state(
                    t("mailagg_ui.manage_accounts"),
                    read_only,
                    move || {
                        let providers = state.providers.get_untracked();
                        state.dialog.set(Some(AggDialog::Account(AccountEditor::new(
                            None, &providers,
                        ))));
                    },
                ))
                .child(button_secondary_state(
                    t("mailagg_ui.drafts"),
                    read_only,
                    move || state.dialog.set(Some(AggDialog::Drafts)),
                ))
                .child(button_secondary_state(
                    t("mailagg_ui.outbox"),
                    || false,
                    move || state.dialog.set(Some(AggDialog::Outbox)),
                ))
                .child(button_primary_state(
                    t("mailagg_ui.compose"),
                    move || read_only() || state.accounts.get().is_empty(),
                    move || {
                        let account_id = state.account_id.get_untracked();
                        state.dialog.set(Some(AggDialog::Compose(ComposeEditor::new(
                            account_id, None, None,
                        ))));
                    },
                )),
        ))
        .child(alerts(state.error, state.notice))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .gap(px(10.0))
                .child(sidebar(state))
                .child(message_list(state))
                .child(reader(state)),
        )
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| match dialog {
                AggDialog::Account(ed) => account_modal(state, ed).into_element(),
                AggDialog::Compose(ed) => compose_modal(state, ed).into_element(),
                AggDialog::Drafts => drafts_modal(state).into_element(),
                AggDialog::Outbox => outbox_modal(state).into_element(),
                AggDialog::DeleteAccount(id, name) => {
                    delete_account_modal(state, id, name).into_element()
                }
            })
        }))
}

fn sidebar(state: AggState) -> View {
    view()
        .w(px(210.0))
        .flex_none()
        .min_h(px(420.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .child(label(t("mailagg_ui.accounts")))
                .child(dynamic(move || {
                    let items = state.accounts.get();
                    if items.is_empty() {
                        return empty_state(
                            t("mailagg_ui.no_accounts"),
                            Some(t("mailagg_ui.no_accounts_desc")),
                            None,
                        );
                    }
                    chip_group().children(items.into_iter().map(|acc| {
                        let id = acc.id;
                        let err = acc.last_error.clone();
                        let selected = state.account_id.get_untracked() == id;
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(3.0))
                            .child(filter_chip(
                                acc.name.clone(),
                                move || state.account_id.get() == id,
                                move || state.select_account(id),
                            ))
                            .child(dynamic(move || {
                                if err.is_empty() {
                                    return view();
                                }
                                view().child(
                                    text(SharedString::from(format!(
                                        "{}: {}",
                                        t("mailagg_ui.sync_error"),
                                        err
                                    )))
                                    .text_size(px(10.0))
                                    .text_color(move || theme().destructive),
                                )
                            }))
                            .child(dynamic(move || {
                                if !selected {
                                    return view();
                                }
                                action_group()
                                    .child(button_secondary(t("mailagg_ui.sync_now"), move || {
                                        state.sync(id)
                                    }))
                                    .child(button_secondary(
                                        t("mailagg_ui.test_connection"),
                                        move || state.test_connection(id),
                                    ))
                            }))
                    }))
                })),
        )
        .child(
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .child(label(t("mailagg_ui.folders")))
                .child(dynamic(move || {
                    let items = state.folders.get();
                    if items.is_empty() {
                        return view();
                    }
                    view()
                        .w_full()
                        .flex_col()
                        .child(filter_chip(
                            t("mailagg_ui.all_mail"),
                            move || state.folder_id.get() == 0,
                            move || state.select_folder(0),
                        ))
                        .children(items.into_iter().map(|f| {
                            let id = f.id;
                            let unread = f.unread;
                            let title = format!("{} ({})", f.name, f.total);
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(filter_chip(
                                    title,
                                    move || state.folder_id.get() == id,
                                    move || state.select_folder(id),
                                ))
                                .child(unread_dot(unread))
                        }))
                })),
        )
        .child(dynamic(move || {
            if !state.fixtures.get() {
                return view();
            }
            view().child(button_secondary(t("mailagg_ui.reset_demo"), move || {
                state.reset_demo()
            }))
        }))
}

fn message_list(state: AggState) -> View {
    view()
        .w_full()
        .flex_1()
        .min_w(px(260.0))
        .min_h(px(420.0))
        .flex_col()
        .gap(px(8.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .gap(px(6.0))
                .child(
                    input(&t("mailagg_ui.search_hint"), state.search, move |v| {
                        state.search.set(v)
                    })
                    .on_submit(move |_: &str| {
                        state.page.set(1);
                        state.refresh();
                    }),
                )
                .child(button_secondary(t("common.search"), move || {
                    state.page.set(1);
                    state.refresh();
                })),
        )
        .child(
            chip_group()
                .child(filter_chip(
                    t("mailagg_ui.unread_only"),
                    move || state.unread_only.get(),
                    move || {
                        state.unread_only.set(!state.unread_only.get_untracked());
                        state.page.set(1);
                        state.refresh();
                    },
                ))
                .child(dynamic(move || {
                    status_badge(
                        format!("{} / {}", state.page.get(), state.total.get()),
                        || Tone::Info,
                    )
                })),
        )
        .child(dynamic(move || {
            if state.loading.get() {
                return loading_state(t("mailagg_ui.loading"));
            }
            let items = state.messages.get();
            if items.is_empty() {
                return empty_state(
                    t("mailagg_ui.messages_empty"),
                    Some(t("mailagg_ui.messages_empty_desc")),
                    None,
                );
            }
            view()
                .w_full()
                .flex_col()
                .gap(px(4.0))
                .children(items.into_iter().map(|m| {
                    let id = m.id;
                    let unread = !m.flags.contains("\\Seen");
                    let starred = m.flags.contains("\\Flagged");
                    let raw_subject = m.subject.trim();
                    let short_subject: String = if raw_subject.is_empty() {
                        "(无主题)".into()
                    } else if raw_subject.chars().count() > 64 {
                        let head: String = raw_subject.chars().take(60).collect();
                        format!("{head}…")
                    } else {
                        raw_subject.to_string()
                    };
                    let subject = short_subject.as_str();
                    nsh_base::button()
                        .w_full()
                        .flex_col()
                        .gap(px(2.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(move || theme().card)
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(dynamic(move || {
                                    if unread {
                                        status_badge("●", || Tone::Warning)
                                    } else {
                                        view()
                                    }
                                }))
                                .child(
                                    text(SharedString::from(subject.to_string()))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().foreground),
                                )
                                .child(dynamic(move || {
                                    if starred {
                                        status_badge("★", || Tone::Warning)
                                    } else {
                                        view()
                                    }
                                }))
                                .child(dynamic(move || {
                                    if m.has_attachments {
                                        status_badge("📎", || Tone::Info)
                                    } else {
                                        view()
                                    }
                                })),
                        )
                        .child(label(m.from_addr.clone()))
                        .child(label(m.snippet.clone()))
                        .on_press(move || state.open_message(id))
                }))
        }))
        .child(
            view()
                .w_full()
                .flex_row()
                .justify_between()
                .child(button_secondary(t("mailagg_ui.page_prev"), move || {
                    if state.page.get_untracked() > 1 {
                        state.page.set(state.page.get_untracked() - 1);
                        state.refresh();
                    }
                }))
                .child(button_secondary(t("mailagg_ui.page_next"), move || {
                    if state.page.get_untracked() * 30 < state.total.get_untracked() {
                        state.page.set(state.page.get_untracked() + 1);
                        state.refresh();
                    }
                })),
        )
}

fn reader(state: AggState) -> View {
    view()
        .w_full()
        .flex_1()
        .min_w(px(280.0))
        .min_h(px(420.0))
        .flex_col()
        .gap(px(8.0))
        .child(dynamic(move || {
            let Some(detail) = state.selected.get() else {
                return empty_state(
                    t("mailagg_ui.select_message"),
                    Some(t("mailagg_ui.plain_only_hint")),
                    None,
                );
            };
            let id = detail.item.id;
            let seen = detail.item.flags.contains("\\Seen");
            let starred = detail.item.flags.contains("\\Flagged");
            let subject = detail.item.subject.clone();
            let from = detail.item.from_addr.clone();
            let to = detail.item.to_addrs.clone();
            let body = detail.body_text.clone();
            let attachments = detail.attachments.clone();
            view()
                .w_full()
                .flex_col()
                .gap(px(8.0))
                .child(
                    text(SharedString::from(subject))
                        .w_full()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(label(format!(
                    "{}: {}",
                    t("mailagg_ui.account_email"),
                    from
                )))
                .child(label(to))
                .child(
                    action_group()
                        .child(button_secondary(
                            if seen {
                                t("mailagg_ui.mark_unread")
                            } else {
                                t("mailagg_ui.mark_read")
                            },
                            move || state.set_flags(id, Some(!seen), None),
                        ))
                        .child(button_secondary(
                            if starred {
                                t("mailagg_ui.unstar")
                            } else {
                                t("mailagg_ui.star")
                            },
                            move || state.set_flags(id, None, Some(!starred)),
                        ))
                        .child(button_secondary(t("mailagg_ui.reply"), move || {
                            let item = state.selected.get_untracked().map(|d| d.item);
                            let account_id = state.account_id.get_untracked();
                            state.dialog.set(Some(AggDialog::Compose(ComposeEditor::new(
                                account_id,
                                None,
                                item.as_ref(),
                            ))));
                        }))
                        .child(button_secondary(
                            t("mailagg_ui.delete_message"),
                            move || state.delete_message(id),
                        )),
                )
                .child(label(t("mailagg_ui.plain_only_hint")))
                .child(
                    view()
                        .w_full()
                        .flex_1()
                        .min_h(px(160.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(6.0))
                        .bg(move || theme().background)
                        .child(
                            text(SharedString::from(body))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        ),
                )
                .child(dynamic(move || {
                    if attachments.is_empty() {
                        return view();
                    }
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(4.0))
                        .child(label(t("mailagg_ui.attachments")))
                        .children(attachments.iter().map(|att| {
                            let url =
                                format!("{}/api/v1/mail/attachments/{}", crate::api_base(), att.id);
                            let name = att.filename.clone();
                            button_secondary(
                                format!(
                                    "{} ({} B) · {}",
                                    name,
                                    att.size,
                                    t("mailagg_ui.attachment_download")
                                ),
                                move || open_url(&url),
                            )
                        }))
                }))
        }))
}

fn modal_shell(
    state: AggState,
    title: String,
    width: f32,
    body: View,
    footer: View,
) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(None);
        }
    });
    modal_frame(ModalFrame::new(title, width, on_close, body).footer(footer))
}

fn account_modal(state: AggState, ed: AccountEditor) -> impl IntoElement {
    let providers = state.providers.get_untracked();
    let items = providers
        .iter()
        .map(|p| nsh_base::SelectItem::new(p.id.clone(), p.label.clone()))
        .collect();
    let provider_note = providers
        .iter()
        .find(|p| p.id == ed.provider.get_untracked())
        .map(|p| p.note.clone())
        .unwrap_or_default();
    let title = if ed.id.is_some() {
        t("mailagg_ui.edit_account")
    } else {
        t("mailagg_ui.add_account")
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(field_group(
            t("mailagg_ui.provider"),
            crate::ui::choice_field(
                t("mailagg_ui.provider"),
                ed.provider,
                items,
                move || state.busy.get(),
                move |id| ed.apply_provider(&id, &providers),
            ),
            Some(provider_note),
        ))
        .child(
            crate::ui_layout::form_grid()
                .child(form_cell(field_group(
                    t("mailagg_ui.account_name"),
                    input("", ed.name, move |v| ed.name.set(v)),
                    None,
                )))
                .child(form_cell(field_group(
                    t("mailagg_ui.account_email"),
                    input("alice@example.com", ed.email, move |v| ed.email.set(v)),
                    None,
                ))),
        )
        .child(
            crate::ui_layout::form_grid()
                .child(form_cell(field_group(
                    t("mailagg_ui.imap_host"),
                    input("imap.example.com", ed.imap_host, move |v| {
                        ed.imap_host.set(v)
                    }),
                    None,
                )))
                .child(form_cell(field_group(
                    t("mailagg_ui.imap_port"),
                    input("993", ed.imap_port, move |v| ed.imap_port.set(v)),
                    None,
                ))),
        )
        .child(
            crate::ui_layout::form_grid()
                .child(form_cell(field_group(
                    t("mailagg_ui.smtp_host"),
                    input("smtp.example.com", ed.smtp_host, move |v| {
                        ed.smtp_host.set(v)
                    }),
                    None,
                )))
                .child(form_cell(field_group(
                    t("mailagg_ui.smtp_port"),
                    input("465", ed.smtp_port, move |v| ed.smtp_port.set(v)),
                    None,
                ))),
        )
        .child(
            crate::ui_layout::form_grid()
                .child(form_cell(field_group(
                    t("mailagg_ui.username"),
                    input("", ed.username, move |v| ed.username.set(v)),
                    None,
                )))
                .child(form_cell(field_group(
                    t("mailagg_ui.password"),
                    password_field(t("mailagg_ui.password_hint"), ed.password, move |v| {
                        ed.password.set(v)
                    }),
                    None,
                ))),
        )
        .child(
            crate::ui_layout::form_grid()
                .child(form_cell(field_group(
                    t("mailagg_ui.tls_mode"),
                    crate::ui::choice_field(
                        t("mailagg_ui.tls_mode"),
                        ed.tls,
                        vec![
                            nsh_base::SelectItem::new("tls", t("mailagg_ui.tls_tls")),
                            nsh_base::SelectItem::new("starttls", t("mailagg_ui.tls_starttls")),
                            nsh_base::SelectItem::new("none", t("mailagg_ui.tls_none")),
                        ],
                        move || state.busy.get(),
                        move |v| ed.tls.set(v),
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    t("mailagg_ui.sync_interval"),
                    input("60", ed.sync_interval, move |v| ed.sync_interval.set(v)),
                    None,
                ))),
        )
        .child(dynamic(move || {
            ed.error.get().map(|msg| inline_alert(msg, || Tone::Danger))
        }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary(nsh_core::t!("common.cancel"), move || {
            state.dialog.set(None)
        }))
        .child(button_primary_state(
            move || {
                if state.busy.get() {
                    nsh_core::t!("common.saving")
                } else {
                    nsh_core::t!("common.save")
                }
            },
            move || state.busy.get() || read_only(),
            move || state.submit_account(ed),
        ));
    if let Some(id) = ed.id {
        let footer = footer.child(button_danger(nsh_core::t!("common.delete"), move || {
            let name = state
                .accounts
                .get_untracked()
                .into_iter()
                .find(|a| a.id == id)
                .map(|a| a.name)
                .unwrap_or_default();
            state.dialog.set(Some(AggDialog::DeleteAccount(id, name)));
        }));
        modal_shell(state, title, 620.0, body, footer)
    } else {
        modal_shell(state, title, 620.0, body, footer)
    }
}

fn compose_modal(state: AggState, ed: ComposeEditor) -> impl IntoElement {
    let accounts = state.accounts.get_untracked();
    let account_items = accounts
        .iter()
        .map(|a| nsh_base::SelectItem::new(a.id.to_string(), format!("{} <{}>", a.name, a.email)))
        .collect();
    let attach_list = dynamic(move || {
        let items = ed.attachments.get();
        if items.is_empty() {
            return view();
        }
        view()
            .w_full()
            .flex_col()
            .gap(px(4.0))
            .child(label(t("mailagg_ui.attached")))
            .children(items.into_iter().map(|att| {
                let token = att.token.clone();
                let remove_ed = ed;
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(label(format!("{} ({} B)", att.filename, att.size)))
                    .child(button_secondary(t("mailagg_ui.remove"), move || {
                        let mut current = remove_ed.attachments.get_untracked();
                        current.retain(|a| a.token != token);
                        remove_ed.attachments.set(current);
                        remove_ed.schedule_autosave(state);
                    }))
            }))
    });
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(field_group(
            t("mailagg_ui.accounts"),
            crate::ui::choice_field(
                t("mailagg_ui.accounts"),
                signal(ed.account_id.get_untracked().to_string()),
                account_items,
                move || false,
                move |v| {
                    if let Ok(id) = v.parse::<i64>() {
                        ed.edit(state, move |e| e.account_id.set(id));
                    }
                },
            ),
            None,
        ))
        .child(field_group(
            t("mailagg_ui.to"),
            input("alice@example.com", ed.to_addrs, move |v| {
                ed.edit(state, move |e| e.to_addrs.set(v));
            }),
            None,
        ))
        .child(field_group(
            t("mailagg_ui.cc"),
            input("", ed.cc_addrs, move |v| {
                ed.edit(state, move |e| e.cc_addrs.set(v))
            }),
            None,
        ))
        .child(field_group(
            t("mailagg_ui.subject"),
            input("", ed.subject, move |v| {
                ed.edit(state, move |e| e.subject.set(v))
            }),
            None,
        ))
        .child(field_group(
            t("mailagg_ui.body_plain"),
            input(&t("mailagg_ui.plain_only_hint"), ed.body_text, move |v| {
                ed.edit(state, move |e| e.body_text.set(v));
            }),
            Some(t("mailagg_ui.autosave_hint")),
        ))
        .child(attach_list)
        .child(button_secondary(t("mailagg_ui.attach_file"), move || {
            state.upload_attachments(ed)
        }))
        .child(dynamic(move || {
            ed.error.get().map(|msg| inline_alert(msg, || Tone::Danger))
        }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary(nsh_core::t!("common.cancel"), move || {
            ed.cancel_autosave();
            state.dialog.set(None)
        }))
        .child(button_secondary_state(
            t("mailagg_ui.save_draft"),
            move || state.busy.get() || read_only(),
            move || state.save_draft(ed),
        ))
        .child(button_primary_state(
            t("mailagg_ui.compose"),
            move || state.busy.get() || read_only(),
            move || state.send(ed),
        ));
    modal_shell(state, t("mailagg_ui.compose"), 600.0, body, footer)
}

fn attachment_downloads(raw: &str) -> View {
    let Ok(refs) = serde_json::from_str::<Vec<AttachmentRef>>(raw) else {
        return view();
    };
    if refs.is_empty() {
        return view();
    }
    view()
        .w_full()
        .flex_row()
        .gap(px(4.0))
        .children(refs.into_iter().map(|att| {
            let url = format!("{}/api/v1/mail/uploads/{}", crate::api_base(), att.token);
            button_secondary(
                format!("📎 {} ({} B)", att.filename, att.size),
                move || open_url(&url),
            )
        }))
}

fn drafts_modal(state: AggState) -> impl IntoElement {
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(dynamic(move || {
            let items = state.drafts.get();
            if items.is_empty() {
                return empty_state(t("mailagg_ui.drafts_empty"), None, None);
            }
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .children(items.into_iter().map(|d| {
                    let id = d.id;
                    let downloads = attachment_downloads(&d.attachments_json);
                    let title = format!(
                        "{} → {}",
                        if d.subject.is_empty() {
                            "(无主题)"
                        } else {
                            &d.subject
                        },
                        d.to_addrs
                    );
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(button_secondary(title, move || {
                                    let ed = ComposeEditor::new(d.account_id, Some(&d), None);
                                    state.dialog.set(Some(AggDialog::Compose(ed)));
                                }))
                                .child(icon_button(
                                    Icon::Trash2,
                                    t("mailagg_ui.delete_draft"),
                                    || false,
                                    read_only,
                                    move || {
                                        spawn(async move {
                                            let _ = crate::api_delete_ok_authed(&format!(
                                                "{API}/drafts/{id}"
                                            ))
                                            .await;
                                            state.refresh();
                                        });
                                    },
                                )),
                        )
                        .child(downloads)
                }))
        }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary(nsh_core::t!("common.close"), move || {
            state.dialog.set(None)
        }));
    modal_shell(state, t("mailagg_ui.drafts"), 560.0, body, footer)
}

fn outbox_modal(state: AggState) -> impl IntoElement {
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(label(t("mailagg_ui.undo_window")))
        .child(dynamic(move || {
            let items = state.outbox.get();
            if items.is_empty() {
                return empty_state(t("mailagg_ui.outbox_empty"), None, None);
            }
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .children(items.into_iter().map(|item| {
                    let id = item.id;
                    let is_failed = item.status == "failed";
                    let status = match item.status.as_str() {
                        "queued" => t("mailagg_ui.status_queued"),
                        "sending" => t("mailagg_ui.status_sending"),
                        "accepted" => t("mailagg_ui.status_accepted"),
                        "failed" => t("mailagg_ui.status_failed"),
                        "unknown" => t("mailagg_ui.status_unknown"),
                        _ => t("mailagg_ui.status_canceled"),
                    };
                    let title = format!("{} → {} [{}]", item.subject, item.to_addrs, status);
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(label(title))
                                .child(icon_button(
                                    Icon::Refresh,
                                    t("mailagg_ui.retry_send"),
                                    || false,
                                    move || !is_failed,
                                    move || state.retry_outbox(id),
                                )),
                        )
                        .child(
                            action_group()
                                .child(button_secondary(t("mailagg_ui.cancel_send"), move || {
                                    state.cancel_outbox(id)
                                })),
                        )
                        .child(attachment_downloads(&item.attachments_json))
                        .child(dynamic(move || {
                            if item.last_error.is_empty() {
                                return view();
                            }
                            label(item.last_error.clone())
                        }))
                }))
        }));
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary(nsh_core::t!("common.close"), move || {
            state.dialog.set(None)
        }));
    modal_shell(state, t("mailagg_ui.outbox"), 560.0, body, footer)
}

fn delete_account_modal(state: AggState, id: i64, name: String) -> impl IntoElement {
    let body = view().w_full().child(
        text(SharedString::from(nsh_core::t!(
            "mailagg_ui.delete_account_desc",
            name = name.clone()
        )))
        .text_size(px(13.0))
        .text_color(move || theme().foreground),
    );
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary(nsh_core::t!("common.cancel"), move || {
            state.dialog.set(None)
        }))
        .child(button_danger(nsh_core::t!("common.delete"), move || {
            state.delete_account(id)
        }));
    modal_shell(
        state,
        t("mailagg_ui.delete_account_title"),
        440.0,
        body,
        footer,
    )
}

fn form_cell(control: impl IntoElement) -> View {
    crate::ui_layout::form_cell(control)
}

fn open_url(url: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(url, "_blank");
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = url;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_payloads_validate_and_apply_provider() {
        crate::with_page_owner(|| {
            let providers = vec![ProviderPreset {
                id: "qq".into(),
                label: "QQ 邮箱".into(),
                imap_host: "imap.qq.com".into(),
                imap_port: 993,
                imap_tls: "tls".into(),
                smtp_host: "smtp.qq.com".into(),
                smtp_port: 465,
                ..Default::default()
            }];
            let ed = AccountEditor::new(None, &providers);
            assert!(ed.payload().is_err());
            ed.apply_provider("qq", &providers);
            ed.name.set("工作".into());
            ed.email.set("alice@qq.com".into());
            let payload = ed.payload().unwrap();
            assert_eq!(payload["imap_host"], "imap.qq.com");
            assert_eq!(payload["smtp_port"], 465);
            assert_eq!(payload["username"], "alice@qq.com");
            let compose = ComposeEditor::new(1, None, None);
            assert!(compose.payload().is_err());
            compose.to_addrs.set("bob@example.com".into());
            assert_eq!(compose.payload().unwrap()["to_addrs"], "bob@example.com");
        });
    }

    #[test]
    fn url_encode_escapes_special_chars() {
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
        assert_eq!(url_encode("中文"), "%E4%B8%AD%E6%96%87");
    }
}
