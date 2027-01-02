//! 聚合邮箱前端：邮件列表与搜索、纯文本读信、草稿、发送队列与账号管理。

use std::{rc::Rc, time::Duration};

use nsh_base::{
    ColumnVisibility, SplitColumnWidth, alert_dialog, nav_page, nav_stack, split_view, tab, table,
    table_body, table_cell, table_head, table_header, tabs, theme,
};
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::hub_ui::{copyable_value, working_label};
use crate::icons::{Icon, ui_icon};
use crate::monitor::fmt_bytes;
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
    button_secondary_state, field_group, icon_button, inline_alert, modal_frame, password_field,
    status_badge, text_field,
};
use crate::ui_layout::{
    PAGE_GAP, PAGE_PAD_X, PAGE_PAD_Y, SECTION_GAP, SUBTITLE_SIZE, TITLE_SIZE, action_group,
    empty_state, error_state, loading_state, page_shell, table_panel, td, td_muted, text_tooltip,
    th, toolbar,
};
use crate::website_ui::feedback::{data_row, head_row, toggle_chip};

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

/// `true` when the permission list grants `permission` (or the admin wildcard).
fn grants(perms: &[String], permission: &str) -> bool {
    perms.iter().any(|p| p == "*" || p == permission)
}

/// `true` when the signed-in account holds `permission` (or admin wildcard).
fn has(permission: &str) -> bool {
    crate::auth_signals()
        .is_none_or(|auth| auth.permissions.with(|perms| grants(perms, permission)))
}

fn can_write() -> bool {
    has("mail.write")
}

fn can_send() -> bool {
    has("mail.send")
}

fn can_manage() -> bool {
    has("mail.manage")
}

fn can_compose() -> bool {
    can_write() || can_send()
}

fn t(key: &str) -> String {
    nsh_core::t!(key)
}

#[derive(Clone, PartialEq)]
pub enum AggDialog {
    Account(AccountEditor),
    Compose(ComposeEditor),
}

#[derive(Clone, PartialEq)]
pub enum MailAction {
    DeleteAccount(i64, String),
    DeleteMessage(i64, String),
    DeleteDraft(i64, String),
    CancelOutbox(i64, String),
    ResetDemo,
}

impl MailAction {
    fn allowed(&self, state: AggState) -> bool {
        match self {
            Self::DeleteAccount(..) => can_manage(),
            Self::DeleteMessage(..) | Self::DeleteDraft(..) => can_write(),
            Self::CancelOutbox(..) => can_send(),
            Self::ResetDemo => can_manage() && state.fixtures.get_untracked(),
        }
    }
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
    pub enabled: bool,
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
            enabled,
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
                a.enabled,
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
                true,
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
            enabled,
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
        if name.is_empty()
            || !valid_email_address(&email)
            || (imap_host.is_empty() && smtp_host.is_empty())
        {
            return Err(t("mailagg_ui.invalid_account"));
        }
        let invalid = t("mailagg_ui.invalid_account");
        let imap_port = self
            .imap_port
            .get()
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| invalid.clone())?;
        let smtp_port = self
            .smtp_port
            .get()
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| invalid.clone())?;
        let sync_interval = self
            .sync_interval
            .get()
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|sec| (30..=86400).contains(sec))
            .ok_or(invalid)?;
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
            "smtp_tls": if smtp_port == 587 {
                "starttls".to_string()
            } else {
                self.tls.get()
            },
            "enabled": self.enabled,
            "sync_interval_sec": sync_interval,
        }))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct ComposeEditor {
    pub account_id: Signal<i64>,
    pub account_key: Signal<String>,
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
            account_key: signal(account_id.to_string()),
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

    fn set_account(&self, state: AggState, id: i64) {
        self.edit(state, move |e| {
            e.account_id.set(id);
            e.account_key.set(id.to_string());
        });
    }

    fn attachments_json(&self) -> String {
        serde_json::to_string(&self.attachments.get_untracked()).unwrap_or_else(|_| "[]".into())
    }

    fn payload(&self) -> Result<Value, String> {
        let to = self.to_addrs.get().trim().to_string();
        let cc = self.cc_addrs.get().trim().to_string();
        if !valid_addr_list(&to) || (!cc.is_empty() && !valid_addr_list(&cc)) {
            return Err(t("mailagg_ui.invalid_recipient"));
        }
        Ok(json!({
            "account_id": self.account_id.get(),
            "draft_id": self.draft_id.get(),
            "to_addrs": to,
            "cc_addrs": cc,
            "subject": self.subject.get(),
            "body_text": self.body_text.get(),
            "attachments_json": self.attachments_json()
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggScope {
    Mail,
    Drafts,
    Outbox,
    Accounts,
}

#[derive(Clone, Copy)]
pub struct AggState {
    pub scope: AggScope,
    pub special_use: &'static str,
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
    pub confirm: Signal<Option<DialogCloser>>,
    pub confirm_seq: Signal<u64>,
    load_seq: Signal<u64>,
}

impl AggState {
    pub fn new(scope: AggScope, special_use: &'static str) -> Self {
        Self {
            scope,
            special_use,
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
            confirm: signal_with(None, SignalEquals::Never),
            confirm_seq: signal(0),
            load_seq: signal(0),
        }
    }

    fn next_load_seq(self) -> u64 {
        let seq = self.load_seq.get_untracked().wrapping_add(1);
        self.load_seq.set(seq);
        seq
    }

    fn is_current_load(self, seq: u64) -> bool {
        self.load_seq.get_untracked() == seq
    }

    fn drop_confirm(self) {
        if let Some(closer) = self.confirm.get_untracked() {
            self.confirm.set(None);
            self.confirm_seq.set(self.confirm_seq.get_untracked() + 1);
            closer.close();
        }
    }

    pub fn load(self) {
        let seq = self.next_load_seq();
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            let providers: Result<ProvidersData, String> =
                crate::api_get_authed(&format!("{API}/providers")).await;
            let accounts: Result<AccountsData, String> =
                crate::api_get_authed(&format!("{API}/accounts")).await;
            if !self.is_current_load(seq) {
                return;
            }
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
            self.load_secondary(seq).await;
            if self.is_current_load(seq) {
                self.loading.set(false);
            }
        });
    }

    async fn load_secondary(self, seq: u64) {
        let account_query = account_query(self.account_id.get_untracked());
        match self.scope {
            AggScope::Mail => self.load_mail(seq).await,
            AggScope::Drafts => {
                let result =
                    crate::api_get_authed::<DraftsData>(&format!("{API}/drafts{account_query}"))
                        .await;
                if !self.is_current_load(seq) {
                    return;
                }
                match result {
                    Ok(data) => self.drafts.set(data.items),
                    Err(e) => self.error.set(Some(e.into())),
                }
            }
            AggScope::Outbox => {
                let result =
                    crate::api_get_authed::<OutboxData>(&format!("{API}/outbox{account_query}"))
                        .await;
                if !self.is_current_load(seq) {
                    return;
                }
                match result {
                    Ok(data) => self.outbox.set(data.items),
                    Err(e) => self.error.set(Some(e.into())),
                }
            }
            AggScope::Accounts => {}
        }
    }

    fn apply_messages(self, seq: u64, result: Result<PagedData, String>) {
        if !self.is_current_load(seq) {
            return;
        }
        match result {
            Ok(data) => {
                self.error.set(None);
                self.total.set(data.total);
                self.messages.set(data.items);
            }
            Err(e) => {
                self.messages.set(Vec::new());
                self.total.set(0);
                self.error.set(Some(e.into()));
            }
        }
    }

    async fn load_mail(self, seq: u64) {
        let account_id = self.account_id.get_untracked();
        let search = self.search.get_untracked();
        let unread = self.unread_only.get_untracked();
        let page = self.page.get_untracked();
        let special_use = self.special_use;
        let folders: Result<FoldersData, String> =
            crate::api_get_authed(&format!("{API}/folders?account_id={account_id}")).await;
        if !self.is_current_load(seq) {
            return;
        }
        let mut folder_id = self.folder_id.get_untracked();
        let mut missing_special = false;
        match folders {
            Ok(data) => {
                if !special_use.is_empty() {
                    match resolve_special_folder(&data.items, special_use) {
                        Some(id) => {
                            folder_id = id;
                            self.folder_id.set(id);
                        }
                        None => {
                            folder_id = 0;
                            self.folder_id.set(0);
                            missing_special = true;
                        }
                    }
                }
                self.folders.set(data.items);
            }
            Err(e) => {
                self.error.set(Some(e.into()));
                if !special_use.is_empty() {
                    self.messages.set(Vec::new());
                    self.total.set(0);
                    return;
                }
            }
        }
        if missing_special {
            self.messages.set(Vec::new());
            self.total.set(0);
            return;
        }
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
        let messages = crate::api_get_authed::<PagedData>(&format!("{API}/messages?{query}")).await;
        self.apply_messages(seq, messages);
    }

    fn select_account(self, id: i64) {
        self.account_id.set(id);
        self.folder_id.set(0);
        self.page.set(1);
        self.selected.set(None);
        self.refresh();
    }

    fn refresh(self) {
        // 二次刷新只更新 busy 态，避免与初始 load() 争用 loading 导致列表卡在加载中。
        let seq = self.next_load_seq();
        self.busy.set(true);
        spawn(async move {
            self.load_secondary(seq).await;
            if self.is_current_load(seq) {
                self.busy.set(false);
            }
        });
    }

    fn open_message(self, id: i64) {
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<MessageDetail>(&format!("{API}/messages/{id}")).await {
                Ok(detail) => {
                    let was_unread = !detail.item.flags.contains("\\Seen");
                    self.selected.set(Some(detail));
                    if was_unread && can_write() {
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
        if self.busy.get_untracked() || !can_write() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            match crate::api_post_ok_authed(
                &format!("{API}/messages/{id}/flags"),
                &json!({"seen": seen, "flagged": flagged}),
            )
            .await
            {
                Ok(()) => {
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "platform5_mail_flags_saved"
                    ))));
                    if let Some(mut detail) = self.selected.get_untracked()
                        && detail.item.id == id
                    {
                        detail.item.flags = apply_flag_tokens(&detail.item.flags, seen, flagged);
                        self.selected.set(Some(detail));
                    }
                    self.refresh();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
            self.busy.set(false);
        });
    }

    /// 纯确认的原生 alert_dialog：权限与忙碌判定保持不变，仅确认后才执行动作。
    fn open_confirmation(self, action: MailAction) {
        if self.busy.get_untracked() || !action.allowed(self) {
            return;
        }
        self.drop_confirm();
        let (title, target, scope) = match &action {
            MailAction::DeleteAccount(_, name) => (
                t("mailagg_ui.delete_account_title"),
                nsh_core::t!("mailagg_ui.delete_account_desc", name = name.as_str()),
                t("platform3_mailagg_delete_account_subtitle"),
            ),
            MailAction::DeleteMessage(_, subject) => (
                t("mailagg_ui.delete_message"),
                subject.clone(),
                nsh_core::t!("platform5_mail_message_scope"),
            ),
            MailAction::DeleteDraft(_, subject) => (
                t("mailagg_ui.delete_draft"),
                subject.clone(),
                nsh_core::t!("platform5_mail_draft_scope"),
            ),
            MailAction::CancelOutbox(_, subject) => (
                t("mailagg_ui.cancel_send"),
                subject.clone(),
                nsh_core::t!("platform5_mail_cancel_scope"),
            ),
            MailAction::ResetDemo => (
                t("mailagg_ui.reset_demo"),
                String::new(),
                nsh_core::t!("platform5_mail_demo_scope"),
            ),
        };
        let description = if target.is_empty() {
            scope
        } else {
            format!("{target}\n{scope}")
        };
        self.error.set(None);
        self.notice.set(None);
        let shown = alert_dialog()
            .title(title.clone())
            .description(description)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("confirm", title)
            .close_on_escape(true)
            .show();
        let Some(closer) = shown.closer() else {
            return;
        };
        let seq = self.confirm_seq.get_untracked() + 1;
        self.confirm_seq.set(seq);
        self.confirm.set(Some(closer));
        spawn(async move {
            let reply = shown.await;
            if self.confirm_seq.get_untracked() != seq {
                return;
            }
            self.confirm.set(None);
            if reply.is_ok_and(|answer| answer.action.as_deref() == Some("confirm")) {
                self.confirm(action);
            }
        });
    }

    fn confirm(self, action: MailAction) {
        if self.busy.get_untracked() || !action.allowed(self) {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        spawn(async move {
            let (path, delete, notice) = match &action {
                MailAction::DeleteAccount(id, _) => (
                    format!("{API}/accounts/{id}"),
                    true,
                    t("mailagg_ui.account_deleted"),
                ),
                MailAction::DeleteMessage(id, _) => (
                    format!("{API}/messages/{id}"),
                    true,
                    t("mailagg_ui.delete_done"),
                ),
                MailAction::DeleteDraft(id, _) => (
                    format!("{API}/drafts/{id}"),
                    true,
                    nsh_core::t!("platform6_mail_draft_deleted"),
                ),
                MailAction::CancelOutbox(id, _) => (
                    format!("{API}/outbox/{id}/cancel"),
                    false,
                    t("mailagg_ui.canceled"),
                ),
                MailAction::ResetDemo => (
                    format!("{API}/fixtures/reset"),
                    false,
                    t("mailagg_ui.demo_reset_done"),
                ),
            };
            let result = if delete {
                crate::api_delete_ok_authed(&path).await
            } else {
                crate::api_post_ok_authed(&path, &json!({})).await
            };
            self.busy.set(false);
            if let Err(message) = result {
                self.error.set(Some(message.into()));
                return;
            }
            self.dialog.set(None);
            self.notice.set(Some(notice.into()));
            match action {
                MailAction::ResetDemo => {
                    self.selected.set(None);
                    self.account_id.set(0);
                    self.folder_id.set(0);
                    self.page.set(1);
                    self.load();
                }
                MailAction::DeleteAccount(..) => {
                    self.account_id.set(0);
                    self.selected.set(None);
                    self.load();
                }
                MailAction::DeleteMessage(..) => {
                    self.selected.set(None);
                    self.refresh();
                }
                MailAction::DeleteDraft(..) | MailAction::CancelOutbox(..) => self.refresh(),
            }
        });
    }

    fn sync(self, id: i64) {
        if self.busy.get_untracked() || !can_manage() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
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
        if self.busy.get_untracked() || !can_manage() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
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
                    if r.imap_ok && r.smtp_ok {
                        self.notice.set(Some(msg.into()));
                    } else {
                        self.error.set(Some(msg.into()));
                    }
                }
                Err(e) => self.error.set(Some(e.into())),
            }
            self.busy.set(false);
        });
    }

    fn submit_account(self, ed: AccountEditor) {
        if self.busy.get_untracked() || !can_manage() {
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
        ed.error.set(None);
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

    fn save_draft(self, ed: ComposeEditor) {
        ed.cancel_autosave();
        self.save_draft_inner(ed, false);
    }

    fn save_draft_inner(self, ed: ComposeEditor, quiet: bool) {
        if !can_write() {
            return;
        }
        // 静默自动保存只在收件人已有效时写草稿，避免输入正文过程中弹出后端校验错误。
        if quiet && !valid_addr_list(&ed.to_addrs.get_untracked()) {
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
                    if let Some(id) = draft_id_from_response(&v) {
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
        if !can_manage() {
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
            if ed.attachments.get_untracked().len() + picked.len() > 10 {
                ed.error
                    .set(Some(t("mailagg_ui.too_many_attachments").into()));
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
        if self.busy.get_untracked() || !can_send() {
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
        ed.error.set(None);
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

    fn retry_outbox(self, id: i64) {
        if self.busy.get_untracked() || !can_send() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let result =
                crate::api_post_ok_authed(&format!("{API}/outbox/{id}/retry"), &json!({})).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.notice
                        .set(Some(nsh_core::t!("platform5_mail_requeued").into()));
                    self.refresh();
                }
                Err(message) => self.error.set(Some(message.into())),
            }
        });
    }
}

fn resolve_special_folder(items: &[Folder], special_use: &str) -> Option<i64> {
    if special_use.is_empty() {
        return None;
    }
    items
        .iter()
        .find(|folder| folder.special_use == special_use)
        .map(|folder| folder.id)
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

/// 与后端 `model::valid_email` / `validate_addr_list` 保持一致的前端地址校验。
fn valid_email_address(raw: &str) -> bool {
    let Some((local, domain)) = raw.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !local.contains(char::is_whitespace)
        && valid_host(domain)
}

fn valid_host(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 253 {
        return false;
    }
    let host = raw.trim_end_matches('.');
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

fn valid_addr_list(raw: &str) -> bool {
    let parts: Vec<&str> = raw
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    !parts.is_empty()
        && parts.len() <= 50
        && parts.iter().all(|part| {
            let addr = match (part.find('<'), part.find('>')) {
                (Some(start), Some(end)) if end > start => part[start + 1..end].trim(),
                _ => part.trim(),
            };
            valid_email_address(addr)
        })
}

/// `api_post_authed` / `api_put_authed` 返回已解包的 `data`（Draft 对象）。
fn draft_id_from_response(value: &Value) -> Option<i64> {
    value.get("id").and_then(Value::as_i64)
}

/// 与后端 `sync::update_message_flags` 一致地按标记词更新，避免清除星标。
fn apply_flag_tokens(current: &str, seen: Option<bool>, flagged: Option<bool>) -> String {
    let mut flags: Vec<&str> = current.split_whitespace().collect();
    if let Some(seen) = seen {
        let marker = "\\Seen";
        if seen && !flags.contains(&marker) {
            flags.push(marker);
        } else if !seen {
            flags.retain(|f| *f != marker);
        }
    }
    if let Some(flagged) = flagged {
        let marker = "\\Flagged";
        if flagged && !flags.contains(&marker) {
            flags.push(marker);
        } else if !flagged {
            flags.retain(|f| *f != marker);
        }
    }
    flags.join(" ")
}

fn account_query(account_id: i64) -> String {
    if account_id > 0 {
        format!("?account_id={account_id}")
    } else {
        String::new()
    }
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

fn alerts(error: Message, notice: Message) -> impl IntoElement {
    crate::command_ui::bridge_plain(notice, crate::ui::Tone::Success);
    dynamic(move || error.get().map(error_state))
}

pub fn mailbox_page(special_use: &'static str) -> View {
    let state = AggState::new(AggScope::Mail, special_use);
    state.load();
    let title = match special_use {
        "sent" => nsh_core::t!("nav.mail_sent"),
        "trash" => nsh_core::t!("nav.mail_trash"),
        _ => nsh_core::t!("nav.mail_inbox"),
    };
    mailbox_shell(state, title, mailbox_body(state, AggScope::Mail))
}

pub fn drafts_page() -> View {
    let state = AggState::new(AggScope::Drafts, "");
    state.load();
    subpage_shell(state, drafts_body(state))
}

pub fn outbox_page() -> View {
    let state = AggState::new(AggScope::Outbox, "");
    state.load();
    subpage_shell(state, outbox_body(state))
}

pub fn accounts_page() -> View {
    let state = AggState::new(AggScope::Accounts, "");
    state.load();
    subpage_shell(state, accounts_body(state))
}

fn subpage_shell(state: AggState, body: View) -> View {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| match dialog {
                AggDialog::Account(ed) => account_modal(state, ed).into_element(),
                AggDialog::Compose(ed) => compose_modal(state, ed).into_element(),
            })
        }))
}

fn mailbox_shell(state: AggState, title: String, body: View) -> View {
    let heading = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(
            text(title)
                .text_size(px(TITLE_SIZE))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(nsh_core::t!("pages.mail.subtitle"))
                .text_size(px(SUBTITLE_SIZE))
                .text_color(move || theme().muted_foreground),
        );
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_1()
                .min_h(px(0.0))
                .flex_col()
                .gap(px(PAGE_GAP))
                .px(px(PAGE_PAD_X))
                .py(px(PAGE_PAD_Y))
                .child(heading)
                .child(body),
        )
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| match dialog {
                AggDialog::Account(ed) => account_modal(state, ed).into_element(),
                AggDialog::Compose(ed) => compose_modal(state, ed).into_element(),
            })
        }))
}

/// 原生 tab：选中态、键盘行为与读屏语义由 `tab()` / `tabs()` 提供。
fn account_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    tab()
        .selected(selected)
        .on_press(move |_: &()| on_press())
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if selected() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn account_switcher(state: AggState) -> View {
    let accounts = dynamic(move || {
        let items = state.accounts.get();
        if items.is_empty() {
            if state.loading.get() {
                return view().child(label(t("platform3_mailagg_loading_accounts")));
            }
            return view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(status_badge(t("mailagg_ui.no_accounts"), || Tone::Muted))
                .child(button_secondary(
                    t("mailagg_ui.manage_accounts"),
                    move || crate::navigate("mail/accounts"),
                ));
        }
        view().child(
            tabs()
                .orientation(Some(nsh_core::geometry::Axis::Horizontal))
                .accessibility_label(t("mailagg_ui.accounts"))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .children(items.into_iter().map(|acc| {
                    let id = acc.id;
                    let selected = move || state.account_id.get() == id;
                    account_tab(acc.name.clone(), selected, move || state.select_account(id))
                })),
        )
    });
    let selected_actions = dynamic(move || {
        let id = state.account_id.get();
        if id <= 0 {
            return view();
        }
        action_group()
            .child(button_secondary_state(
                t("mailagg_ui.sync_now"),
                move || state.busy.get() || !can_manage(),
                move || state.sync(id),
            ))
            .child(button_secondary_state(
                t("mailagg_ui.test_connection"),
                move || !can_manage(),
                move || state.test_connection(id),
            ))
    });
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(label(t("mailagg_ui.accounts")))
        .child(accounts)
        .child(selected_actions)
        .child(dynamic(move || {
            state
                .fixtures
                .get()
                .then(|| status_badge(t("mailagg_ui.demo_badge"), || Tone::Warning))
        }))
}

fn list_filters(state: AggState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    view().flex_1().min_w(px(0.0)).child(
                        input(&t("mailagg_ui.search_hint"), state.search, move |v| {
                            state.search.set(v)
                        })
                        .on_submit(move |_: &str| {
                            state.page.set(1);
                            state.refresh();
                        }),
                    ),
                )
                .child(
                    icon_button(
                        Icon::Search,
                        t("common.search"),
                        || false,
                        || false,
                        move || {
                            state.page.set(1);
                            state.refresh();
                        },
                    )
                    .tooltip(text_tooltip(t("common.search"))),
                ),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(toggle_chip(
                    t("mailagg_ui.unread_only"),
                    move || state.unread_only.get(),
                    move |next| {
                        state.unread_only.set(next);
                        state.page.set(1);
                        state.refresh();
                    },
                ))
                .child(dynamic(move || {
                    let page = state.page.get().max(1);
                    let total = state.total.get().max(0);
                    let pages = ((total + 29) / 30).max(1);
                    status_badge(
                        nsh_core::t!(
                            "platform3_mailagg_page_summary",
                            page = page,
                            pages = pages,
                            total = total
                        ),
                        || Tone::Info,
                    )
                })),
        )
}

fn refresh_button(state: AggState) -> nsh_base::ButtonElement {
    icon_button(
        Icon::Refresh,
        nsh_core::t!("common.refresh"),
        || false,
        move || state.loading.get() || state.busy.get(),
        move || state.load(),
    )
    .disabled(move || state.loading.get() || state.busy.get())
    .tooltip(text_tooltip(nsh_core::t!("common.refresh")))
}

fn open_compose(state: AggState) {
    if state.busy.get_untracked() || !can_compose() || state.accounts.get_untracked().is_empty() {
        return;
    }
    let account_id = state.account_id.get_untracked();
    state.dialog.set(Some(AggDialog::Compose(ComposeEditor::new(
        account_id, None, None,
    ))));
}

fn compose_button(state: AggState) -> nsh_base::ButtonElement {
    button_primary_state(
        t("mailagg_ui.compose"),
        move || state.busy.get() || !can_compose() || state.accounts.get().is_empty(),
        move || open_compose(state),
    )
}

fn mail_visibility(compact: bool, selected: bool) -> ColumnVisibility {
    if compact && selected {
        ColumnVisibility::DetailOnly
    } else {
        ColumnVisibility::All
    }
}

fn summary_badges(state: AggState, scope: AggScope) -> AnyElement {
    dynamic(move || {
        let mut row = view().flex_row().flex_wrap().items_center().gap(px(6.0));
        match scope {
            AggScope::Drafts => {
                let count = state.drafts.with(Vec::len);
                row = row.child(status_badge(
                    format!("{} {}", t("platform2_ui.mail_draft"), count),
                    || Tone::Warning,
                ));
            }
            AggScope::Outbox => {
                let items = state.outbox.get();
                let total = items.len();
                let pending = items
                    .iter()
                    .filter(|item| matches!(item.status.as_str(), "queued" | "sending"))
                    .count();
                let failed = items.iter().filter(|item| item.status == "failed").count();
                row = row.child(status_badge(
                    format!("{} {}", t("mailagg_ui.outbox"), total),
                    || Tone::Info,
                ));
                if pending > 0 {
                    row = row.child(status_badge(
                        format!("{} {}", t("mailagg_ui.status_queued"), pending),
                        || Tone::Warning,
                    ));
                }
                if failed > 0 {
                    row = row.child(status_badge(
                        format!("{} {}", t("mailagg_ui.status_failed"), failed),
                        || Tone::Danger,
                    ));
                }
            }
            AggScope::Accounts => {
                let items = state.accounts.get();
                let total = items.len();
                let enabled = items.iter().filter(|account| account.enabled).count();
                row = row.child(status_badge(
                    format!("{} {}", t("mailagg_ui.accounts"), total),
                    || Tone::Info,
                ));
                row = row.child(status_badge(
                    format!("{} {}", t("mailagg_ui.enabled"), enabled),
                    || Tone::Success,
                ));
            }
            AggScope::Mail => {
                let total = state.total.get();
                let unread = state
                    .messages
                    .with(|items| items.iter().filter(|m| !m.flags.contains("\\Seen")).count());
                row = row.child(status_badge(
                    nsh_core::t!("platform3_mailagg_total", count = total),
                    || Tone::Info,
                ));
                if unread > 0 {
                    row = row.child(status_badge(
                        format!("{} {}", t("platform2_ui.mail_unread"), unread),
                        || Tone::Info,
                    ));
                }
            }
        }
        row
    })
}

fn toolbar_left(state: AggState, scope: AggScope) -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(account_switcher(state))
        .child(summary_badges(state, scope))
}

fn mailbox_body(state: AggState, scope: AggScope) -> View {
    let compact = computed(|| horizontal_size_class() == SizeClass::Compact);
    view()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_1()
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            let left = toolbar_left(state, scope);
            let right = action_group()
                .flex_none()
                .child(refresh_button(state))
                .child(compose_button(state));
            if compact.get() {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .child(left)
                    .child(view().w_full().flex_row().justify_end().child(right))
                    .into_element()
            } else {
                toolbar(left, right).into_element()
            }
        }))
        .child(alerts(state.error, state.notice))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex_1()
                .flex_col()
                .overflow_hidden()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .child(
                    split_view()
                        .w_full()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .column_visibility(move || {
                            Some(mail_visibility(
                                compact.get(),
                                state.selected.with(Option::is_some),
                            ))
                        })
                        .on_column_visibility_change(move |next: &ColumnVisibility| {
                            if compact.get_untracked() && *next != ColumnVisibility::DetailOnly {
                                state.selected.set(None);
                            }
                        })
                        .sidebar_width(
                            SplitColumnWidth::new()
                                .min(px(240.0))
                                .ideal(px(340.0))
                                .max(px(420.0)),
                        )
                        .sidebar(
                            nav_stack().child(
                                nav_page()
                                    .key("mail-list")
                                    .child(message_list(state, compact)),
                            ),
                        )
                        .detail(
                            nav_stack().child(
                                nav_page()
                                    .key("mail-reader")
                                    .on_dismiss(move |_: &()| state.selected.set(None))
                                    .child(reader(state, compact)),
                            ),
                        ),
                ),
        )
}

fn format_mail_time(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let secs = if ts > 100_000_000_000 { ts / 1000 } else { ts };
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

fn truncated_line(content: String, size: f32, weight: FontWeight, muted: bool) -> View {
    view().w_full().min_w(px(0.0)).overflow_hidden().child(
        text(SharedString::from(content))
            .w_full()
            .truncate()
            .text_size(px(size))
            .font_weight(weight)
            .text_color(move || {
                if muted {
                    theme().muted_foreground
                } else {
                    theme().foreground
                }
            }),
    )
}

fn message_list(state: AggState, compact: Memo<bool>) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_1()
        .h_full()
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .border_r_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(list_filters(state)),
        )
        .child(
            scroll()
                .flex_1()
                .w_full()
                .min_h(px(0.0))
                .child(dynamic(move || {
                    let compact = compact.get();
                    if state.loading.get() {
                        return loading_state(t("mailagg_ui.loading"));
                    }
                    let items = state.messages.get();
                    if items.is_empty() {
                        let accounts_empty = state.accounts.with(Vec::is_empty);
                        let has_filter =
                            state.search.with(|v| !v.trim().is_empty()) || state.unread_only.get();
                        let action = if accounts_empty {
                            button_secondary(t("mailagg_ui.manage_accounts"), move || {
                                crate::navigate("mail/accounts")
                            })
                            .into_element()
                        } else if has_filter {
                            button_secondary(t("platform3_mailagg_clear_filters"), move || {
                                state.search.set(String::new());
                                state.unread_only.set(false);
                                state.page.set(1);
                                state.refresh();
                            })
                            .into_element()
                        } else {
                            button_secondary(t("common.refresh"), move || state.refresh())
                                .into_element()
                        };
                        return empty_state(
                            t("mailagg_ui.messages_empty"),
                            Some(t("mailagg_ui.messages_empty_desc")),
                            Some(action),
                        );
                    }
                    let selected_id = state.selected.with(|d| d.as_ref().map(|d| d.item.id));
                    view()
                        .w_full()
                        .flex_col()
                        .children(items.into_iter().map(|m| {
                            let id = m.id;
                            let unread = !m.flags.contains("\\Seen");
                            let starred = m.flags.contains("\\Flagged");
                            let active = selected_id == Some(id);
                            let raw_subject = m.subject.trim();
                            let subject = if raw_subject.is_empty() {
                                nsh_core::t!("platform6_mail_no_subject")
                            } else {
                                raw_subject.to_string()
                            };
                            let weight = if unread {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            };
                            let mut marks: Vec<String> = Vec::new();
                            if m.has_attachments {
                                marks.push(nsh_core::t!("platform6_mail_attachment"));
                            }
                            if compact {
                                if !marks.is_empty() || starred {
                                    marks.push("·".to_string());
                                }
                                marks.push(t("mailagg_ui.read_message"));
                            }
                            let mut row = nsh_base::button()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_col()
                                .items_start()
                                .gap(px(3.0))
                                .px(px(12.0))
                                .py(px(10.0))
                                .border_b_1()
                                .border_color(move || theme().border)
                                .bg(move || {
                                    if active {
                                        theme().accent
                                    } else {
                                        theme().background
                                    }
                                })
                                .hover(move |s| s.bg(move || theme().accent.opacity(0.6)))
                                .child(
                                    view()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            view()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .flex_none()
                                                .rounded(px(999.0))
                                                .bg(move || {
                                                    if unread {
                                                        theme().primary
                                                    } else {
                                                        theme().primary.opacity(0.0)
                                                    }
                                                }),
                                        )
                                        .child(view().flex_1().min_w(px(0.0)).child(
                                            truncated_line(
                                                m.from_addr.clone(),
                                                13.0,
                                                weight,
                                                false,
                                            ),
                                        ))
                                        .child(
                                            text(SharedString::from(format_mail_time(m.date_ts)))
                                                .flex_none()
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                )
                                .child(truncated_line(subject, 12.0, weight, false))
                                .child(truncated_line(
                                    m.snippet.clone(),
                                    12.0,
                                    FontWeight::NORMAL,
                                    true,
                                ));
                            if starred || !marks.is_empty() {
                                let mut meta = view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0));
                                if starred {
                                    meta = meta.child(
                                        ui_icon(Icon::Star, 12.0)
                                            .text_color(move || theme().muted_foreground),
                                    );
                                }
                                row = row.child(meta.children(marks.into_iter().map(|mark| {
                                    text(SharedString::from(mark))
                                        .max_w_full()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(move || theme().muted_foreground)
                                })));
                            }
                            row.on_press(move || state.open_message(id))
                        }))
                })),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .justify_between()
                .px(px(10.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(move || theme().border)
                .child(button_secondary_state(
                    t("mailagg_ui.page_prev"),
                    move || state.loading.get() || state.page.get() <= 1,
                    move || {
                        if state.page.get_untracked() > 1 {
                            state.page.set(state.page.get_untracked() - 1);
                            state.refresh();
                        }
                    },
                ))
                .child(button_secondary_state(
                    t("mailagg_ui.page_next"),
                    move || {
                        state.loading.get()
                            || state.page.get_untracked() * 30 >= state.total.get_untracked()
                    },
                    move || {
                        if state.page.get_untracked() * 30 < state.total.get_untracked() {
                            state.page.set(state.page.get_untracked() + 1);
                            state.refresh();
                        }
                    },
                )),
        )
}

fn reader(state: AggState, compact: Memo<bool>) -> View {
    view()
        .w_full()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .h_full()
        .flex_col()
        .overflow_hidden()
        .child(dynamic(move || {
            let Some(detail) = state.selected.get() else {
                return view()
                    .w_full()
                    .h_full()
                    .flex_1()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .child(empty_state(
                        t("mailagg_ui.select_message"),
                        Some(t("mailagg_ui.plain_only_hint")),
                        None,
                    ));
            };
            let id = detail.item.id;
            let seen = detail.item.flags.contains("\\Seen");
            let starred = detail.item.flags.contains("\\Flagged");
            let subject = detail.item.subject.clone();
            let delete_subject = subject.clone();
            let from = detail.item.from_addr.clone();
            let to = detail.item.to_addrs.clone();
            let sent_at = format_mail_time(detail.item.date_ts);
            let body = detail.body_text;
            let attachments = detail.attachments;
            view()
                .w_full()
                .h_full()
                .flex_1()
                .min_h(px(0.0))
                .flex_col()
                .child(
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(6.0))
                        .px(px(16.0))
                        .py(px(12.0))
                        .border_b_1()
                        .border_color(move || theme().border)
                        .child(
                            text(SharedString::from(subject.clone()))
                                .w_full()
                                .truncate()
                                .text_size(px(16.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground)
                                .tooltip(text_tooltip(subject)),
                        )
                        .child(
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_start()
                                .gap(px(12.0))
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(
                                            view()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    text(t("mailagg_ui.from"))
                                                        .flex_none()
                                                        .text_size(px(11.0))
                                                        .text_color(move || {
                                                            theme().muted_foreground
                                                        }),
                                                )
                                                .child(view().flex_1().min_w(px(0.0)).child(
                                                    truncated_line(
                                                        from,
                                                        12.0,
                                                        FontWeight::SEMIBOLD,
                                                        false,
                                                    ),
                                                )),
                                        )
                                        .child(
                                            view()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    text(t("mailagg_ui.to"))
                                                        .flex_none()
                                                        .text_size(px(11.0))
                                                        .text_color(move || {
                                                            theme().muted_foreground
                                                        }),
                                                )
                                                .child(view().flex_1().min_w(px(0.0)).child(
                                                    truncated_line(
                                                        to,
                                                        12.0,
                                                        FontWeight::NORMAL,
                                                        true,
                                                    ),
                                                )),
                                        ),
                                )
                                .child(
                                    view()
                                        .flex_none()
                                        .flex_col()
                                        .items_end()
                                        .gap(px(2.0))
                                        .child(
                                            text(t("mailagg_ui.time"))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        )
                                        .child(
                                            text(SharedString::from(sent_at))
                                                .text_size(px(11.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                ),
                        )
                        .child(
                            action_group()
                                .w_full()
                                .min_w(px(0.0))
                                .child(when(
                                    move || compact.get(),
                                    move || {
                                        button_secondary(t("mailagg_ui.back_to_list"), move || {
                                            state.selected.set(None)
                                        })
                                    },
                                ))
                                .child(button_secondary_state(
                                    if seen {
                                        t("mailagg_ui.mark_unread")
                                    } else {
                                        t("mailagg_ui.mark_read")
                                    },
                                    move || state.busy.get() || !can_write(),
                                    move || state.set_flags(id, Some(!seen), None),
                                ))
                                .child(button_secondary_state(
                                    if starred {
                                        t("mailagg_ui.unstar")
                                    } else {
                                        t("mailagg_ui.star")
                                    },
                                    move || state.busy.get() || !can_write(),
                                    move || state.set_flags(id, None, Some(!starred)),
                                ))
                                .child(button_secondary(t("mailagg_ui.reply"), move || {
                                    let account_id = state.account_id.get_untracked();
                                    if !can_compose() || account_id <= 0 {
                                        return;
                                    }
                                    let item = state.selected.get_untracked().map(|d| d.item);
                                    state.dialog.set(Some(AggDialog::Compose(ComposeEditor::new(
                                        account_id,
                                        None,
                                        item.as_ref(),
                                    ))));
                                }))
                                .child(button_danger_outline(
                                    t("mailagg_ui.delete_message"),
                                    move || state.busy.get() || !can_write(),
                                    move || {
                                        state.open_confirmation(MailAction::DeleteMessage(
                                            id,
                                            delete_subject.clone(),
                                        ))
                                    },
                                ))
                                .child(when(
                                    move || state.busy.get() && state.dialog.with(Option::is_none),
                                    || {
                                        status_badge(nsh_core::t!("infra4_processing"), || {
                                            Tone::Info
                                        })
                                    },
                                )),
                        ),
                )
                .child(
                    scroll().flex_1().w_full().min_h(px(0.0)).child(
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(10.0))
                            .px(px(16.0))
                            .py(px(12.0))
                            .child(
                                text(SharedString::from(body))
                                    .w_full()
                                    .max_w(px(760.0))
                                    .text_size(px(13.0))
                                    .line_height(px(21.0))
                                    .text_color(move || theme().foreground),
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
                                        let url = format!(
                                            "{}/api/v1/mail/attachments/{}",
                                            crate::api_base(),
                                            att.id
                                        );
                                        view()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .child(view().flex_1().min_w(px(0.0)).child(
                                                truncated_line(
                                                    format!(
                                                        "{} ({})",
                                                        att.filename,
                                                        fmt_bytes(att.size.max(0) as u64)
                                                    ),
                                                    12.0,
                                                    FontWeight::NORMAL,
                                                    false,
                                                ),
                                            ))
                                            .child(button_secondary(
                                                t("mailagg_ui.attachment_download"),
                                                move || open_url(&url),
                                            ))
                                    }))
                            })),
                    ),
                )
        }))
}

fn drafts_body(state: AggState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            toolbar_left(state, AggScope::Drafts),
            action_group()
                .flex_none()
                .child(refresh_button(state))
                .child(compose_button(state)),
        ))
        .child(alerts(state.error, state.notice))
        .child(
            table_panel().child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    table()
                        .w_full()
                        .min_w(px(760.0))
                        .accessibility_label(t("platform2_ui.mail_draft"))
                        .child(
                            table_header().child(
                                head_row()
                                    .child(
                                        table_head()
                                            .flex_1()
                                            .min_w(px(200.0))
                                            .child(th(t("mailagg_ui.subject"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(240.0))
                                            .flex_none()
                                            .child(th(t("mailagg_ui.to"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(148.0))
                                            .flex_none()
                                            .child(th(t("mailagg_ui.updated_at"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(168.0))
                                            .flex_none()
                                            .justify_end()
                                            .child(th(nsh_core::t!("mail.actions"))),
                                    ),
                            ),
                        )
                        .child(dynamic(move || {
                            if state.loading.get() {
                                return loading_state(t("mailagg_ui.loading")).into_element();
                            }
                            let items = state.drafts.get();
                            if items.is_empty() {
                                return empty_state(
                                    t("mailagg_ui.drafts_empty"),
                                    Some(nsh_core::t!("platform6_mail_drafts_empty_desc")),
                                    Some(compose_button(state).into_element()),
                                )
                                .into_element();
                            }
                            table_body()
                                .children(items.into_iter().map(|d| draft_row(state, d)))
                                .into_element()
                        })),
                ),
            ),
        )
}

fn draft_row(state: AggState, d: Draft) -> nsh_base::TableRowElement {
    let id = d.id;
    let subject = if d.subject.trim().is_empty() {
        nsh_core::t!("platform6_mail_no_subject")
    } else {
        d.subject.clone()
    };
    let to = d.to_addrs.clone();
    let delete_subject = subject.clone();
    let downloads = attachment_downloads(&d.attachments_json);
    data_row()
        .child(
            table_cell()
                .flex_1()
                .min_w(px(200.0))
                .flex_col()
                .items_start()
                .gap(px(4.0))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(status_badge(t("platform2_ui.mail_draft"), || Tone::Warning))
                        .child(
                            text(subject.clone())
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground)
                                .tooltip(text(subject)),
                        ),
                )
                .child(downloads),
        )
        .child(table_cell().w(px(240.0)).flex_none().child(td_muted(to)))
        .child(
            table_cell()
                .w(px(148.0))
                .flex_none()
                .child(td_muted(format_mail_time(d.updated_at))),
        )
        .child(
            table_cell().w(px(168.0)).flex_none().justify_end().child(
                action_group()
                    .justify_end()
                    .child(button_secondary_state(
                        t("mailagg_ui.open_draft"),
                        move || state.busy.get() || !can_compose(),
                        move || {
                            let ed = ComposeEditor::new(d.account_id, Some(&d), None);
                            state.dialog.set(Some(AggDialog::Compose(ed)));
                        },
                    ))
                    .child(button_danger_outline(
                        t("mailagg_ui.delete_draft"),
                        move || state.busy.get() || !can_write(),
                        move || {
                            state.open_confirmation(MailAction::DeleteDraft(
                                id,
                                delete_subject.clone(),
                            ))
                        },
                    )),
            ),
        )
}

fn outbox_body(state: AggState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            toolbar_left(state, AggScope::Outbox),
            action_group()
                .flex_none()
                .child(refresh_button(state))
                .child(compose_button(state)),
        ))
        .child(alerts(state.error, state.notice))
        .child(label(t("mailagg_ui.undo_window")))
        .child(
            table_panel().child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    table()
                        .w_full()
                        .min_w(px(740.0))
                        .accessibility_label(t("mailagg_ui.outbox"))
                        .child(
                            table_header().child(
                                head_row()
                                    .child(
                                        table_head()
                                            .w(px(220.0))
                                            .flex_none()
                                            .child(th(t("mailagg_ui.to"))),
                                    )
                                    .child(
                                        table_head()
                                            .flex_1()
                                            .min_w(px(220.0))
                                            .child(th(t("mailagg_ui.subject"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(108.0))
                                            .flex_none()
                                            .child(th(nsh_core::t!("mail.status"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(176.0))
                                            .flex_none()
                                            .justify_end()
                                            .child(th(nsh_core::t!("mail.actions"))),
                                    ),
                            ),
                        )
                        .child(dynamic(move || {
                            if state.loading.get() {
                                return loading_state(t("mailagg_ui.loading")).into_element();
                            }
                            let items = state.outbox.get();
                            if items.is_empty() {
                                return empty_state(
                                    t("mailagg_ui.outbox_empty"),
                                    Some(t("platform3_mailagg_outbox_empty_desc")),
                                    Some(compose_button(state).into_element()),
                                )
                                .into_element();
                            }
                            table_body()
                                .children(items.into_iter().map(|item| outbox_row(state, item)))
                                .into_element()
                        })),
                ),
            ),
        )
}

fn outbox_row(state: AggState, item: OutboxItem) -> nsh_base::TableRowElement {
    let id = item.id;
    let is_failed = item.status == "failed";
    let can_cancel = item.can_cancel;
    let (status, tone) = match item.status.as_str() {
        "queued" => (t("mailagg_ui.status_queued"), Tone::Warning),
        "sending" => (t("mailagg_ui.status_sending"), Tone::Info),
        "accepted" => (t("mailagg_ui.status_accepted"), Tone::Success),
        "failed" => (t("mailagg_ui.status_failed"), Tone::Danger),
        "unknown" => (t("mailagg_ui.status_unknown"), Tone::Warning),
        "canceled" => (t("mailagg_ui.status_canceled"), Tone::Muted),
        _ => (nsh_core::t!("platform6_unknown"), Tone::Muted),
    };
    let subject = if item.subject.trim().is_empty() {
        nsh_core::t!("platform6_mail_no_subject")
    } else {
        item.subject.clone()
    };
    let to = item.to_addrs.clone();
    let cancel_subject = subject.clone();
    let last_error = item.last_error.clone();
    let downloads = attachment_downloads(&item.attachments_json);
    let mut subject_cell = table_cell()
        .flex_1()
        .min_w(px(220.0))
        .flex_col()
        .items_start()
        .gap(px(4.0))
        .child(
            text(subject.clone())
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().foreground)
                .tooltip(text(subject)),
        )
        .child(downloads);
    if !last_error.is_empty() {
        subject_cell = subject_cell.child(label(last_error));
    }
    data_row()
        .child(table_cell().w(px(220.0)).flex_none().child(td(to)))
        .child(subject_cell)
        .child(
            table_cell()
                .w(px(108.0))
                .flex_none()
                .child(status_badge(status, move || tone)),
        )
        .child(
            table_cell().w(px(176.0)).flex_none().justify_end().child(
                action_group()
                    .justify_end()
                    .child(button_secondary_state(
                        working_label(t("mailagg_ui.retry_send"), move || {
                            state.busy.get() && state.dialog.with(Option::is_none)
                        }),
                        move || state.busy.get() || !is_failed || !can_send(),
                        move || state.retry_outbox(id),
                    ))
                    .child(button_danger_outline(
                        t("mailagg_ui.cancel_send"),
                        move || state.busy.get() || !can_cancel || !can_send(),
                        move || {
                            state.open_confirmation(MailAction::CancelOutbox(
                                id,
                                cancel_subject.clone(),
                            ))
                        },
                    )),
            ),
        )
}

fn add_account_button(state: AggState) -> nsh_base::ButtonElement {
    button_secondary_state(
        t("mailagg_ui.add_account"),
        move || state.busy.get() || !can_manage(),
        move || {
            let providers = state.providers.get_untracked();
            state.dialog.set(Some(AggDialog::Account(AccountEditor::new(
                None, &providers,
            ))));
        },
    )
}

fn accounts_body(state: AggState) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            toolbar_left(state, AggScope::Accounts),
            action_group()
                .flex_none()
                .child(refresh_button(state))
                .child(add_account_button(state))
                .child(dynamic(move || {
                    state.fixtures.get().then(|| {
                        button_danger_outline(
                            t("mailagg_ui.reset_demo"),
                            move || state.busy.get() || !can_manage(),
                            move || state.open_confirmation(MailAction::ResetDemo),
                        )
                    })
                }))
                .child(compose_button(state)),
        ))
        .child(alerts(state.error, state.notice))
        .child(
            table_panel().child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    table()
                        .w_full()
                        .min_w(px(840.0))
                        .accessibility_label(t("mailagg_ui.accounts"))
                        .child(
                            table_header().child(
                                head_row()
                                    .child(
                                        table_head()
                                            .flex_1()
                                            .min_w(px(240.0))
                                            .child(th(t("mailagg_ui.account_name"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(110.0))
                                            .flex_none()
                                            .child(th(t("mailagg_ui.provider"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(220.0))
                                            .flex_none()
                                            .child(th(nsh_core::t!("platform6_mail_sync_status"))),
                                    )
                                    .child(
                                        table_head()
                                            .w(px(260.0))
                                            .flex_none()
                                            .justify_end()
                                            .child(th(nsh_core::t!("mail.actions"))),
                                    ),
                            ),
                        )
                        .child(dynamic(move || {
                            if state.loading.get() {
                                return loading_state(t("mailagg_ui.loading")).into_element();
                            }
                            let items = state.accounts.get();
                            if items.is_empty() {
                                return empty_state(
                                    t("mailagg_ui.no_accounts"),
                                    Some(t("mailagg_ui.no_accounts_desc")),
                                    Some(add_account_button(state).into_element()),
                                )
                                .into_element();
                            }
                            table_body()
                                .children(items.into_iter().map(|acc| account_row(state, acc)))
                                .into_element()
                        })),
                ),
            ),
        )
}

fn account_row(state: AggState, acc: Account) -> nsh_base::TableRowElement {
    let id = acc.id;
    let name = acc.name.clone();
    let email = acc.email.clone();
    let provider = acc.provider.clone();
    let last_error = acc.last_error.clone();
    let synced = acc.last_sync_at.is_some();
    let enabled = acc.enabled;
    let edit_acc = acc.clone();
    let delete_name = acc.name.clone();
    let title = name;
    let mut sync_cell = view().w_full().min_w(px(0.0)).flex_col().gap(px(3.0));
    if !last_error.is_empty() {
        sync_cell = sync_cell
            .child(status_badge(t("mailagg_ui.sync_error"), || Tone::Danger))
            .child(label(last_error));
    } else if synced {
        sync_cell = sync_cell.child(status_badge(t("mailagg_ui.sync_ok"), || Tone::Success));
    } else {
        sync_cell = sync_cell.child(status_badge(
            nsh_core::t!("platform6_mail_never_synced"),
            || Tone::Muted,
        ));
    }
    let provider_empty = provider.is_empty();
    data_row()
        .child(
            table_cell()
                .flex_1()
                .min_w(px(240.0))
                .flex_col()
                .items_start()
                .gap(px(4.0))
                .child(
                    text(title.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground)
                        .tooltip(text(title)),
                )
                .child(copyable_value(
                    email,
                    &nsh_core::t!("platform5_email_address"),
                )),
        )
        .child(table_cell().w(px(110.0)).flex_none().child(status_badge(
            if provider_empty {
                "-".to_string()
            } else {
                provider
            },
            move || {
                if provider_empty {
                    Tone::Muted
                } else {
                    Tone::Info
                }
            },
        )))
        .child(
            table_cell()
                .w(px(220.0))
                .flex_none()
                .child(sync_cell.child(view().child(if enabled {
                    status_badge(t("mailagg_ui.enabled"), || Tone::Success)
                } else {
                    status_badge(t("mailagg_ui.disabled"), || Tone::Danger)
                }))),
        )
        .child(
            table_cell().w(px(260.0)).flex_none().justify_end().child(
                action_group()
                    .justify_end()
                    .child(button_secondary_state(
                        t("mailagg_ui.edit_account"),
                        move || state.busy.get() || !can_manage(),
                        move || {
                            state.dialog.set(Some(AggDialog::Account(AccountEditor::new(
                                Some(&edit_acc),
                                &[],
                            ))));
                        },
                    ))
                    .child(button_secondary_state(
                        working_label(t("mailagg_ui.sync_now"), move || {
                            state.busy.get() && state.dialog.with(Option::is_none)
                        }),
                        move || state.busy.get() || !can_manage(),
                        move || state.sync(id),
                    ))
                    .child(button_secondary_state(
                        t("mailagg_ui.test_connection"),
                        move || state.busy.get() || !can_manage(),
                        move || state.test_connection(id),
                    ))
                    .child(button_danger_outline(
                        nsh_core::t!("common.delete"),
                        move || state.busy.get() || !can_manage(),
                        move || {
                            state.open_confirmation(MailAction::DeleteAccount(
                                id,
                                delete_name.clone(),
                            ))
                        },
                    )),
            ),
        )
}

fn modal_shell(
    state: AggState,
    title: String,
    subtitle: Option<String>,
    badge: (String, Tone),
    width: f32,
    body: View,
    footer: View,
) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(None);
        }
    });
    let mut modal = ModalFrame::new(title, width, on_close, body).footer(footer);
    modal = modal.badge(badge.0, badge.1);
    if let Some(subtitle) = subtitle {
        modal = modal.subtitle(subtitle);
    }
    modal_frame(modal)
}

fn account_modal(state: AggState, ed: AccountEditor) -> impl IntoElement {
    let providers = state.providers.get_untracked();
    let items = providers
        .iter()
        .map(|p| nsh_base::SelectItem::new(p.id.clone(), p.label.clone()))
        .collect();
    let note_providers = providers.clone();
    let provider_note = dynamic(move || {
        let id = ed.provider.get();
        let note = note_providers
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.note.clone())
            .unwrap_or_default();
        (!note.is_empty()).then(|| label(note))
    });
    let title = if ed.id.is_some() {
        t("mailagg_ui.edit_account")
    } else {
        t("mailagg_ui.add_account")
    };
    let (badge_label, badge_tone) = if ed.id.is_some() {
        (t("dlginfra_badge_edit"), Tone::Info)
    } else {
        (t("dlginfra_badge_create"), Tone::Info)
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            ed.error.get().map(|msg| inline_alert(msg, || Tone::Danger))
        }))
        .child(crate::ui::choice_field(
            t("mailagg_ui.provider"),
            ed.provider,
            items,
            move || state.busy.get(),
            move |id| ed.apply_provider(&id, &providers),
        ))
        .child(provider_note)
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
                .child(form_cell(crate::ui::choice_field(
                    t("mailagg_ui.tls_mode"),
                    ed.tls,
                    vec![
                        nsh_base::SelectItem::new("tls", t("mailagg_ui.tls_tls")),
                        nsh_base::SelectItem::new("starttls", t("mailagg_ui.tls_starttls")),
                        nsh_base::SelectItem::new("none", t("mailagg_ui.tls_none")),
                    ],
                    move || state.busy.get(),
                    move |v| ed.tls.set(v),
                )))
                .child(form_cell(field_group(
                    t("mailagg_ui.sync_interval"),
                    input("60", ed.sync_interval, move |v| ed.sync_interval.set(v)),
                    None,
                ))),
        );
    let mut footer = action_group().w_full().justify_end();
    if let Some(id) = ed.id {
        footer = footer.child(button_danger_outline(
            nsh_core::t!("common.delete"),
            move || state.busy.get() || !can_manage(),
            move || {
                let name = state
                    .accounts
                    .get_untracked()
                    .into_iter()
                    .find(|a| a.id == id)
                    .map(|a| a.name)
                    .unwrap_or_default();
                state.open_confirmation(MailAction::DeleteAccount(id, name));
            },
        ));
    }
    let footer = footer
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || state.dialog.set(None),
        ))
        .child(button_primary_state(
            move || {
                if state.busy.get() {
                    nsh_core::t!("common.saving")
                } else {
                    nsh_core::t!("common.save")
                }
            },
            move || state.busy.get() || !can_manage(),
            move || state.submit_account(ed),
        ));
    modal_shell(
        state,
        title,
        Some(t("platform3_mailagg_account_dialog_desc")),
        (badge_label, badge_tone),
        620.0,
        body,
        footer,
    )
}

fn compose_modal(state: AggState, ed: ComposeEditor) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !state.busy.get_untracked() {
            ed.cancel_autosave();
            state.dialog.set(None);
        }
    });
    let accounts = state.accounts.get_untracked();
    let account_items = accounts
        .iter()
        .map(|a| nsh_base::SelectItem::new(a.id.to_string(), format!("{} <{}>", a.name, a.email)))
        .collect();
    let attach_list = dynamic(move || {
        let count = ed.attachments.with(Vec::len);
        if count == 0 {
            return view();
        }
        view()
            .w_full()
            .flex_col()
            .gap(px(4.0))
            .child(label(t("mailagg_ui.attached")))
            .child(
                nsh_core::element::list(
                    move || ed.attachments.with(Vec::len),
                    move |at| {
                        let att = ed.attachments.with(|items| items.get(at.index()).cloned());
                        let Some(att) = att else {
                            return view();
                        };
                        let token = att.token.clone();
                        let remove_ed = ed;
                        view()
                            .w_full()
                            .h(px(30.0))
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(truncated_line(
                                format!("{} ({})", att.filename, fmt_bytes(att.size.max(0) as u64)),
                                12.0,
                                FontWeight::NORMAL,
                                true,
                            ))
                            .child(button_secondary(t("mailagg_ui.remove"), move || {
                                let mut current = remove_ed.attachments.get_untracked();
                                current.retain(|a| a.token != token);
                                remove_ed.attachments.set(current);
                                remove_ed.schedule_autosave(state);
                            }))
                    },
                )
                .estimated_item_size(px(30.0))
                .keys(move || {
                    ed.attachments
                        .get()
                        .into_iter()
                        .map(|a| a.token.clone())
                        .collect::<Vec<_>>()
                })
                .h(px((count.min(5) as f32) * 30.0))
                .flex_none(),
            )
    });
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            ed.error.get().map(|msg| inline_alert(msg, || Tone::Danger))
        }))
        .child(crate::ui::choice_field(
            t("mailagg_ui.accounts"),
            ed.account_key,
            account_items,
            move || false,
            move |v| {
                if let Ok(id) = v.parse::<i64>() {
                    ed.set_account(state, id);
                }
            },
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
            text_field(t("mailagg_ui.plain_only_hint"), ed.body_text, move |v| {
                ed.edit(state, move |e| e.body_text.set(v));
            })
            .multiline(true)
            .h(px(200.0)),
            Some(t("mailagg_ui.autosave_hint")),
        ))
        .child(attach_list)
        .child(button_secondary(t("mailagg_ui.attach_file"), move || {
            state.upload_attachments(ed)
        }));
    let cancel_close = on_close.clone();
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || state.busy.get(),
            move || cancel_close(),
        ))
        .child(button_secondary_state(
            working_label(t("mailagg_ui.save_draft"), move || state.busy.get()),
            move || state.busy.get() || !can_write(),
            move || state.save_draft(ed),
        ))
        .child(button_primary_state(
            working_label(t("mailagg_ui.compose"), move || state.busy.get()),
            move || state.busy.get() || !can_send(),
            move || state.send(ed),
        ));
    modal_frame(
        ModalFrame::new(t("mailagg_ui.compose"), 680.0, on_close, body)
            .subtitle(t("platform3_mailagg_compose_desc"))
            .footer(footer),
    )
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
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .gap(px(4.0))
        .children(refs.into_iter().map(|att| {
            let url = format!("{}/api/v1/mail/uploads/{}", crate::api_base(), att.token);
            button_secondary(
                format!(
                    "📎 {} ({})",
                    att.filename,
                    fmt_bytes(att.size.max(0) as u64)
                ),
                move || open_url(&url),
            )
        }))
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
    fn compact_mailbox_switches_between_list_and_reader() {
        assert_eq!(mail_visibility(true, false), ColumnVisibility::All);
        assert_eq!(mail_visibility(true, true), ColumnVisibility::DetailOnly);
        assert_eq!(mail_visibility(false, false), ColumnVisibility::All);
        assert_eq!(mail_visibility(false, true), ColumnVisibility::All);
    }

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
            compose.cc_addrs.set("not-an-email".into());
            assert!(compose.payload().is_err());
            compose.cc_addrs.set(String::new());
            compose
                .to_addrs
                .set("Bob <bob@example.com>, carol@example.com".into());
            assert_eq!(
                compose.payload().unwrap()["to_addrs"],
                "Bob <bob@example.com>, carol@example.com"
            );

            let disabled = Account {
                id: 7,
                name: "停用账号".into(),
                email: "alice@example.com".into(),
                imap_host: "imap.example.com".into(),
                smtp_host: "smtp.example.com".into(),
                imap_port: 993,
                smtp_port: 465,
                enabled: false,
                sync_interval_sec: 60,
                ..Default::default()
            };
            let ed = AccountEditor::new(Some(&disabled), &[]);
            assert_eq!(ed.payload().unwrap()["enabled"], false);
            for port in ["0", "70000", "abc"] {
                ed.imap_port.set(port.into());
                assert!(ed.payload().is_err(), "imap port {port}");
            }
            ed.imap_port.set("993".into());
            ed.smtp_port.set("587".into());
            assert_eq!(ed.payload().unwrap()["smtp_tls"], "starttls");
            for interval in ["0", "29", "86401", "abc"] {
                ed.sync_interval.set(interval.into());
                assert!(ed.payload().is_err(), "sync interval {interval}");
            }
            ed.sync_interval.set("120".into());
            assert_eq!(ed.payload().unwrap()["sync_interval_sec"], 120);
        });
    }

    #[test]
    fn permission_grants_match_backend_mail_scopes() {
        let perms = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert!(grants(&perms(&["*"]), "mail.manage"));
        assert!(grants(&perms(&["mail.read", "mail.send"]), "mail.send"));
        assert!(!grants(&perms(&["mail.read", "mail.send"]), "mail.manage"));
        assert!(!grants(&perms(&["mail.read"]), "mail.write"));
        assert!(!grants(&[], "mail.write"));
    }

    #[test]
    fn draft_autosave_tracks_unwrapped_id_and_flag_updates_preserve_star() {
        assert_eq!(
            draft_id_from_response(&json!({"id": 42, "subject": "草稿"})),
            Some(42)
        );
        assert_eq!(draft_id_from_response(&json!({"data": {"id": 42}})), None);
        assert_eq!(
            apply_flag_tokens("\\Seen \\Flagged", Some(false), None),
            "\\Flagged"
        );
        assert_eq!(
            apply_flag_tokens("\\Flagged", Some(true), None),
            "\\Flagged \\Seen"
        );
        assert_eq!(
            apply_flag_tokens("\\Seen \\Flagged", None, Some(false)),
            "\\Seen"
        );
    }

    #[test]
    fn account_query_filters_drafts_and_outbox_by_selected_account() {
        assert_eq!(account_query(0), "");
        assert_eq!(account_query(-1), "");
        assert_eq!(account_query(7), "?account_id=7");
    }

    #[test]
    fn compose_account_selection_keeps_selector_signal_in_sync() {
        crate::with_page_owner(|| {
            let state = AggState::new(AggScope::Drafts, "");
            let ed = ComposeEditor::new(3, None, None);
            assert_eq!(ed.account_key.get_untracked(), "3");
            ed.set_account(state, 8);
            assert_eq!(ed.account_id.get_untracked(), 8);
            assert_eq!(ed.account_key.get_untracked(), "8");

            let mail = AggState::new(AggScope::Mail, "");
            let stale = mail.next_load_seq();
            let current = mail.next_load_seq();
            mail.apply_messages(stale, Err("old account failed".into()));
            assert_eq!(mail.error.get_untracked(), None);
            assert!(mail.messages.with(Vec::is_empty));
            mail.apply_messages(current, Err("offline".into()));
            assert_eq!(
                mail.error.get_untracked().map(|v| v.to_string()),
                Some("offline".to_string())
            );
            mail.apply_messages(
                current,
                Ok(PagedData {
                    items: Vec::new(),
                    total: 0,
                }),
            );
            assert_eq!(mail.error.get_untracked(), None);
            assert_eq!(mail.total.get_untracked(), 0);
        });
    }

    #[test]
    fn url_encode_escapes_special_chars() {
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
        assert_eq!(url_encode("中文"), "%E4%B8%AD%E6%96%87");
    }

    #[component]
    fn AggSurface() -> impl IntoElement {
        let state = AggState::new(AggScope::Accounts, "");
        state.accounts.set(vec![Account {
            id: 1,
            name: "工作".into(),
            email: "alice@example.com".into(),
            ..Default::default()
        }]);
        state.drafts.set(vec![Draft {
            id: 2,
            account_id: 1,
            subject: "草稿主题".into(),
            to_addrs: "bob@example.com".into(),
            ..Default::default()
        }]);
        state.outbox.set(vec![OutboxItem {
            id: 3,
            account_id: 1,
            status: "queued".into(),
            can_cancel: true,
            ..Default::default()
        }]);
        view()
            .flex_col()
            .child(accounts_body(state))
            .child(drafts_body(state))
            .child(outbox_body(state))
    }

    #[test]
    fn rendered_aggregator_rows_show_account_draft_and_outbox_actions() {
        use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};
        let size = Size::new(Points(420.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<AggSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        let has = |key: &str| {
            mounted.iter().any(
                |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
            )
        };
        assert!(has("mailagg_ui.edit_account"));
        assert!(has("mailagg_ui.open_draft"));
        assert!(has("mailagg_ui.cancel_send"));
        assert!(has("mailagg_ui.status_queued"));
    }

    #[test]
    fn special_use_selects_matching_folder() {
        let folders = vec![
            Folder {
                id: 1,
                special_use: "inbox".into(),
                ..Default::default()
            },
            Folder {
                id: 2,
                special_use: "sent".into(),
                ..Default::default()
            },
            Folder {
                id: 3,
                special_use: String::new(),
                ..Default::default()
            },
        ];
        assert_eq!(resolve_special_folder(&folders, "sent"), Some(2));
        assert_eq!(resolve_special_folder(&folders, "trash"), None);
        assert_eq!(resolve_special_folder(&folders, ""), None);
    }
}
